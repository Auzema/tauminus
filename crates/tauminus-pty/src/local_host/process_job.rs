// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};

use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use tokio::fs::File;
use tokio::task::JoinHandle;

use super::{DirIdentity, ExecError, ExecRequest, ProcessGroup, Spawned, removes, verify_pins};

#[repr(C)]
struct BasicLimit {
    per_process_user_time: i64,
    per_job_user_time: i64,
    flags: u32,
    min_working_set: usize,
    max_working_set: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[repr(C)]
struct ExtendedLimit {
    basic: BasicLimit,
    io_counters: [u64; 6],
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory: usize,
    peak_job_memory: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> RawHandle;
    fn SetInformationJobObject(
        job: RawHandle,
        class: i32,
        information: *const c_void,
        length: u32,
    ) -> i32;
    fn AssignProcessToJobObject(job: RawHandle, process: RawHandle) -> i32;
    fn TerminateJobObject(job: RawHandle, exit_code: u32) -> i32;
}

pub(super) struct ProcessJob(OwnedHandle);

impl ProcessJob {
    pub(super) fn new() -> io::Result<Self> {
        // SAFETY: Null attributes and name create an unnamed, non-inheritable job.
        let raw = unsafe { CreateJobObjectW(null(), null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: The successful call returned a new owned kernel handle, closed on Drop.
        let job = Self(unsafe { OwnedHandle::from_raw_handle(raw) });
        // SAFETY: These ABI structs contain only integers, for which zero is valid.
        let mut limits: ExtendedLimit = unsafe { std::mem::zeroed() };
        limits.basic.flags = 0x2000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        let length = u32::try_from(size_of_val(&limits)).expect("Job Object ABI");
        // SAFETY: The handle is live and class 9 takes this exact extended-limit layout.
        let ok =
            unsafe { SetInformationJobObject(raw, 9, std::ptr::from_ref(&limits).cast(), length) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }

    fn assign(&self, process: RawHandle) -> io::Result<()> {
        // SAFETY: Both handles remain owned by the job and child for this call.
        if unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn terminate(&self) {
        // SAFETY: The owned job handle is valid for the duration of the call.
        unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) };
    }
}

#[repr(C)]
struct FileInfo {
    attributes: u32,
    creation: [u32; 2],
    access: [u32; 2],
    write: [u32; 2],
    volume: u32,
    size_high: u32,
    size_low: u32,
    links: u32,
    index_high: u32,
    index_low: u32,
}

#[repr(C)]
struct SecurityAttributes {
    size: u32,
    descriptor: *const c_void,
    inherit: i32,
}

#[repr(C)]
struct StartupInfo {
    size: u32,
    reserved: *mut u16,
    desktop: *mut u16,
    title: *mut u16,
    position: [u32; 2],
    dimensions: [u32; 2],
    characters: [u32; 2],
    fill: u32,
    flags: u32,
    show: u16,
    reserved_bytes: u16,
    reserved_pointer: *mut u8,
    stdin: RawHandle,
    stdout: RawHandle,
    stderr: RawHandle,
}

#[repr(C)]
struct StartupInfoEx {
    startup: StartupInfo,
    attributes: *mut c_void,
}

#[repr(C)]
struct ProcessInfo {
    process: RawHandle,
    thread: RawHandle,
    process_id: u32,
    thread_id: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *const SecurityAttributes,
        disposition: u32,
        flags: u32,
        template: RawHandle,
    ) -> RawHandle;
    fn DeviceIoControl(
        device: RawHandle,
        code: u32,
        input: *const c_void,
        input_size: u32,
        output: *mut c_void,
        output_size: u32,
        returned: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn GetFileInformationByHandle(handle: RawHandle, info: *mut FileInfo) -> i32;
    fn SearchPathW(
        path: *const u16,
        name: *const u16,
        extension: *const u16,
        size: u32,
        output: *mut u16,
        file_part: *mut *mut u16,
    ) -> u32;
    fn CreatePipe(
        read: *mut RawHandle,
        write: *mut RawHandle,
        security: *const SecurityAttributes,
        size: u32,
    ) -> i32;
    fn SetHandleInformation(handle: RawHandle, mask: u32, flags: u32) -> i32;
    fn InitializeProcThreadAttributeList(
        list: *mut c_void,
        count: u32,
        flags: u32,
        size: *mut usize,
    ) -> i32;
    fn UpdateProcThreadAttribute(
        list: *mut c_void,
        flags: u32,
        attribute: usize,
        value: *const c_void,
        size: usize,
        previous: *mut c_void,
        returned: *mut usize,
    ) -> i32;
    fn DeleteProcThreadAttributeList(list: *mut c_void);
    fn CreateProcessW(
        program: *const u16,
        command_line: *mut u16,
        process_security: *const c_void,
        thread_security: *const c_void,
        inherit: i32,
        flags: u32,
        environment: *const c_void,
        directory: *const u16,
        startup: *const StartupInfo,
        process: *mut ProcessInfo,
    ) -> i32;
    fn TerminateProcess(process: RawHandle, code: u32) -> i32;
    fn ResumeThread(thread: RawHandle) -> u32;
    fn WaitForSingleObject(handle: RawHandle, timeout: u32) -> u32;
    fn GetExitCodeProcess(process: RawHandle, code: *mut u32) -> i32;
}

pub(super) fn create_junction(source: &Path, destination: &Path) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt as _;
    const VERBATIM_PREFIX: [u16; 4] = [92, 92, 63, 92]; // \\?\
    const NT_PREFIX: [u16; 4] = [92, 63, 63, 92]; // \??\
    let canonical = std::fs::canonicalize(source)?;
    let path = canonical.as_os_str().encode_wide().collect::<Vec<_>>();
    let target = path
        .strip_prefix(&VERBATIM_PREFIX)
        .filter(|path| path.get(1..3) == Some(&[58, 92])) // Drive root
        .ok_or_else(|| io::Error::other("junction target is not on a local drive"))?;
    let name_len = (NT_PREFIX.len() + target.len()) * 2;
    let print_len = target.len() * 2;
    let data_len = 8 + name_len + 2 + print_len + 2;
    if data_len + 8 > 16 * 1024 {
        return Err(io::Error::other("junction target is too long"));
    }
    // REPARSE_DATA_BUFFER with the MountPointReparseBuffer union member.
    let mut data = Vec::with_capacity(data_len + 8);
    data.extend(0xA000_0003u32.to_le_bytes()); // IO_REPARSE_TAG_MOUNT_POINT
    for field in [data_len, 0, 0, name_len, name_len + 2, print_len] {
        data.extend(
            u16::try_from(field)
                .expect("reparse buffer bounded")
                .to_le_bytes(),
        );
    }
    for unit in NT_PREFIX
        .into_iter()
        .chain(target.iter().copied())
        .chain([0])
        .chain(target.iter().copied())
        .chain([0])
    {
        data.extend(unit.to_le_bytes());
    }
    std::fs::create_dir(destination)?;
    let directory = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(0x0220_0000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
        .open(destination)?;
    let mut returned = 0;
    // SAFETY: The open directory and complete mount-point buffer are live
    // through the synchronous call. This control code has no output buffer.
    let ok = unsafe {
        DeviceIoControl(
            directory.as_raw_handle(),
            0x0009_00A4, // FSCTL_SET_REPARSE_POINT
            data.as_ptr().cast(),
            u32::try_from(data.len()).expect("reparse buffer bounded"),
            null_mut(),
            0,
            &raw mut returned,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn directory_identity(path: &Path) -> io::Result<DirIdentity> {
    let name = terminated(path.as_os_str())?;
    // SAFETY: The path is NUL-terminated. Backup semantics opens a directory and follows junctions.
    let raw = unsafe { CreateFileW(name.as_ptr(), 0x80, 7, null(), 3, 0x0200_0000, null_mut()) };
    if raw == INVALID_HANDLE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateFileW returned a new, owned handle.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    let (info, id) = file_identity(handle.as_raw_handle())?;
    if info.attributes & 0x10 == 0 {
        return Err(io::Error::other("expected a directory"));
    }
    Ok(id)
}

// Keep the canonical directory and its ancestors from being replaced until the
// suspended process has inherited its working directory.
fn setup_directory(
    path: &Path,
    identity: DirIdentity,
) -> io::Result<(Vec<u16>, Vec<std::fs::File>)> {
    use std::os::windows::fs::OpenOptionsExt as _;
    let path = std::fs::canonicalize(path)?;
    let mut guards = Vec::new();
    for ancestor in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let guard = std::fs::OpenOptions::new()
            .access_mode(0x80)
            .share_mode(1)
            .custom_flags(0x0200_0000 | 0x0020_0000)
            .open(ancestor)?;
        let (info, id) = file_identity(guard.as_raw_handle())?;
        if info.attributes & 0x410 != 0x10 || (ancestor == path && id != identity) {
            return Err(io::Error::other("The selected worktree directory changed."));
        }
        guards.push(guard);
    }
    Ok((terminated(path.as_os_str())?, guards))
}

/// Hold the inherited cwd, its Git registration and symbolic HEAD across native PTY spawn.
pub fn hold_task_agent_directory(
    path: &Path,
    pin: &tauminus_app::ports::TaskAgentPin,
) -> io::Result<(std::path::PathBuf, Vec<std::fs::File>)> {
    use std::io::Read as _;
    use std::os::windows::ffi::OsStringExt as _;
    use std::os::windows::fs::OpenOptionsExt as _;
    use tauminus_app::ports::{MAX_PINNED_FILE_BYTES, PathPin, sha256_hex};
    let changed = || io::Error::other("The selected Git worktree or branch changed.");
    let (wide, mut guards) = setup_directory(path, pin.directory)?;
    for item in &pin.registration {
        match item {
            PathPin::Dir { path, id } => {
                let (_, held) = setup_directory(Path::new(path), *id)?;
                guards.extend(held);
            }
            PathPin::FileSnapshot { path, id, sha256 } => {
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(1)
                    .custom_flags(0x0020_0000)
                    .open(path)?;
                let (info, actual) = file_identity(file.as_raw_handle())?;
                if info.attributes & 0x410 != 0 || actual != *id {
                    return Err(changed());
                }
                let mut bytes = Vec::new();
                (&file)
                    .take(MAX_PINNED_FILE_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)?;
                if bytes.len() > MAX_PINNED_FILE_BYTES || sha256_hex(&bytes) != *sha256 {
                    return Err(changed());
                }
                guards.push(file);
            }
            PathPin::Absent { .. } | PathPin::RemoteGitConfig { .. } => return Err(changed()),
        }
    }
    let path = std::ffi::OsString::from_wide(&wide[..wide.len() - 1]);
    Ok((path.into(), guards))
}

pub(super) fn open_pinned_file(
    path: &Path,
    update: bool,
) -> io::Result<(std::fs::File, DirIdentity)> {
    use std::os::windows::fs::OpenOptionsExt as _;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const DIRECTORY_OR_REPARSE_POINT: u32 = 0x10 | 0x400;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(update)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path)?;
    let (info, id) = file_identity(file.as_raw_handle())?;
    if info.attributes & DIRECTORY_OR_REPARSE_POINT != 0 || !file.metadata()?.is_file() {
        return Err(io::Error::other("expected a regular file"));
    }
    if update && info.links != 1 {
        return Err(io::Error::other("The transfer part has another name"));
    }
    Ok((file, id))
}

fn file_identity(handle: RawHandle) -> io::Result<(FileInfo, DirIdentity)> {
    // SAFETY: FileInfo is the ABI-sized output buffer and contains only integers.
    let mut info: FileInfo = unsafe { std::mem::zeroed() };
    // SAFETY: The caller keeps the handle valid for the call.
    if unsafe { GetFileInformationByHandle(handle, &raw mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let id = DirIdentity {
        device: u64::from(info.volume),
        inode: (u64::from(info.index_high) << 32) | u64::from(info.index_low),
    };
    Ok((info, id))
}

const INVALID_HANDLE: RawHandle = -1_isize as RawHandle;

fn terminated(text: &std::ffi::OsStr) -> io::Result<Vec<u16>> {
    let mut wide: Vec<_> = text.encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "embedded NUL"));
    }
    wide.push(0);
    Ok(wide)
}

fn executable(program: &str, search: Option<&std::ffi::OsStr>) -> io::Result<Vec<u16>> {
    let program = terminated(program.as_ref())?;
    let extension = terminated(".exe".as_ref())?;
    let search = search.map(terminated).transpose()?;
    let mut output = vec![0; 32768];
    // SAFETY: Input strings are NUL-terminated and the output buffer has exactly the given capacity.
    let length = unsafe {
        SearchPathW(
            search.as_ref().map_or(null(), Vec::as_ptr),
            program.as_ptr(),
            extension.as_ptr(),
            32768,
            output.as_mut_ptr(),
            null_mut(),
        )
    } as usize;
    if length == 0 {
        return Err(io::Error::last_os_error());
    }
    if length >= output.len() {
        return Err(io::Error::other("Windows executable path is too long"));
    }
    output.truncate(length + 1);
    Ok(output)
}

fn command_line(argv: &[String]) -> io::Result<Vec<u16>> {
    let mut line = String::new();
    for arg in argv {
        if !line.is_empty() {
            line.push(' ');
        }
        line.push('"');
        let mut slashes = 0;
        for ch in arg.chars() {
            if ch == '\\' {
                slashes += 1;
                continue;
            }
            line.extend(std::iter::repeat_n(
                '\\',
                if ch == '"' { 2 * slashes + 1 } else { slashes },
            ));
            slashes = 0;
            line.push(ch);
        }
        line.extend(std::iter::repeat_n('\\', 2 * slashes));
        line.push('"');
    }
    terminated(line.as_ref())
}

fn environment(request: &ExecRequest) -> io::Result<(Vec<u16>, Option<std::ffi::OsString>)> {
    let mut vars = std::collections::BTreeMap::new();
    for (key, value) in std::env::vars_os() {
        let upper = key.to_string_lossy().to_uppercase();
        if !request
            .env_remove
            .iter()
            .any(|rule| removes(&rule.to_uppercase(), &upper))
        {
            vars.insert(upper, (key, value));
        }
    }
    for (key, value) in &request.env {
        if key.is_empty() || key.contains('=') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid environment name",
            ));
        }
        vars.insert(key.to_uppercase(), (key.into(), value.into()));
    }
    let search = vars.get("PATH").map(|(_, value)| value.clone());
    let mut block = Vec::new();
    for (key, value) in vars.into_values() {
        let mut key = terminated(&key)?;
        *key.last_mut().expect("terminated") = u16::from(b'=');
        block.extend(key);
        block.extend(terminated(&value)?);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok((block, search))
}

fn pipe(
    parent_reads: bool,
    security: &SecurityAttributes,
) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let (mut read, mut write) = (null_mut(), null_mut());
    // SAFETY: Both output parameters point at writable handle slots; security has the documented ABI.
    if unsafe { CreatePipe(&raw mut read, &raw mut write, security, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The successful API call returned distinct owned handles.
    let (read, write) = unsafe {
        (
            OwnedHandle::from_raw_handle(read),
            OwnedHandle::from_raw_handle(write),
        )
    };
    let (parent, child) = if parent_reads {
        (read, write)
    } else {
        (write, read)
    };
    // SAFETY: The handle is live and only its inherit bit is modified.
    if unsafe { SetHandleInformation(parent.as_raw_handle(), 1, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((parent, child))
}

/// A pipe when the parent uses the stream, otherwise no parent end and the null device for
/// the child.
fn optional_pipe(
    wanted: bool,
    parent_reads: bool,
    security: &SecurityAttributes,
) -> io::Result<(Option<OwnedHandle>, OwnedHandle)> {
    if wanted {
        let (parent, child) = pipe(parent_reads, security)?;
        Ok((Some(parent), child))
    } else {
        Ok((None, null_device(!parent_reads, security)?))
    }
}

fn null_device(read: bool, security: &SecurityAttributes) -> io::Result<OwnedHandle> {
    let name = [u16::from(b'N'), u16::from(b'U'), u16::from(b'L'), 0];
    let access = if read { 0x8000_0000 } else { 0x4000_0000 };
    // SAFETY: The device name is NUL-terminated and the inheritable security attributes remain live.
    let handle = unsafe { CreateFileW(name.as_ptr(), access, 7, security, 3, 0, null_mut()) };
    if handle == INVALID_HANDLE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The successful call returned a new owned handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

struct AttributeList {
    buffer: Vec<usize>,
    handles: Box<[RawHandle; 3]>,
}

impl AttributeList {
    fn new(handles: [RawHandle; 3]) -> io::Result<Self> {
        let handles = Box::new(handles);
        let mut bytes = 0;
        // SAFETY: A null list queries the required size into this writable output slot.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &raw mut bytes) };
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        let list = buffer.as_mut_ptr().cast();
        // SAFETY: The aligned buffer is sized by the preceding OS query and remains allocated.
        if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &raw mut bytes) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let list = Self { buffer, handles };
        // SAFETY: The boxed handle array and the three handles inside it stay
        // live until after DeleteProcThreadAttributeList runs on Drop.
        let ok = unsafe {
            UpdateProcThreadAttribute(
                list.pointer(),
                0,
                0x0002_0002,
                list.handles.as_ptr().cast(),
                size_of::<[RawHandle; 3]>(),
                null_mut(),
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(list)
    }

    fn pointer(&self) -> *mut c_void {
        self.buffer.as_ptr().cast_mut().cast()
    }
}

impl Drop for AttributeList {
    fn drop(&mut self) {
        // SAFETY: This pointer comes from a successfully initialized, still-allocated list.
        unsafe { DeleteProcThreadAttributeList(self.pointer()) };
    }
}

pub(super) struct Child {
    wait: Option<JoinHandle<io::Result<i32>>>,
    status: Option<i32>,
}

impl Child {
    pub(super) async fn wait(&mut self) -> io::Result<Option<i32>> {
        if let Some(status) = self.status {
            return Ok(Some(status));
        }
        let result = self
            .wait
            .as_mut()
            .ok_or_else(|| io::Error::other("process wait failed"))?
            .await;
        self.wait = None;
        let status = result??;
        self.status = Some(status);
        Ok(Some(status))
    }
}

fn wait_process(process: &OwnedHandle) -> io::Result<i32> {
    let mut code = 0;
    // SAFETY: The process handle stays owned until the wait and exit-code read finish.
    let ok = unsafe {
        WaitForSingleObject(process.as_raw_handle(), u32::MAX) == 0
            && GetExitCodeProcess(process.as_raw_handle(), &raw mut code) != 0
    };
    if !ok {
        return Err(io::Error::last_os_error());
    }
    Ok(i32::from_ne_bytes(code.to_ne_bytes()))
}

pub(super) fn spawn(
    request: &ExecRequest,
    directory: Option<(&str, DirIdentity)>,
    permit: Option<&tauminus_app::agents::OrchestrationPermit>,
) -> Result<Spawned, ExecError> {
    let program = request
        .argv
        .first()
        .ok_or_else(|| ExecError::Spawn("no command".into()))?;
    launch(request, program, directory, permit).map_err(|error| match error {
        LaunchError::Io(error) => ExecError::Spawn(format!("{program}: {error}")),
        LaunchError::Pin(error) => error,
    })
}

enum LaunchError {
    Io(io::Error),
    Pin(ExecError),
}

impl From<io::Error> for LaunchError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

fn launch(
    request: &ExecRequest,
    program: &str,
    directory: Option<(&str, DirIdentity)>,
    permit: Option<&tauminus_app::agents::OrchestrationPermit>,
) -> Result<Spawned, LaunchError> {
    // Serialize the brief period during which this adapter owns inheritable handles.
    static INHERITANCE: Mutex<()> = Mutex::new(());
    let cwd = directory
        .map(|(path, identity)| setup_directory(Path::new(path), identity))
        .transpose()?;
    let (env, path) = environment(request)?;
    let program = executable(program, path.as_deref())?;
    let mut line = command_line(&request.argv)?;
    let job = ProcessJob::new()?;
    let inheritance = INHERITANCE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let security = SecurityAttributes {
        size: u32::try_from(size_of::<SecurityAttributes>()).expect("SECURITY_ATTRIBUTES ABI"),
        descriptor: null(),
        inherit: 1,
    };
    let (stdout, child_stdout) = pipe(true, &security)?;
    let (stdin, child_stdin) = optional_pipe(request.stdin.is_some(), false, &security)?;
    let (stderr, child_stderr) = optional_pipe(request.max_stderr > 0, true, &security)?;
    let handles = [
        child_stdin.as_raw_handle(),
        child_stdout.as_raw_handle(),
        child_stderr.as_raw_handle(),
    ];
    let attributes = AttributeList::new(handles)?;
    // SAFETY: Both structures use the kernel32 ABI and contain integers and nullable pointers.
    let (mut startup, mut process) = unsafe {
        (
            std::mem::zeroed::<StartupInfoEx>(),
            std::mem::zeroed::<ProcessInfo>(),
        )
    };
    startup.startup.size = u32::try_from(size_of::<StartupInfoEx>()).expect("STARTUPINFOEXW ABI");
    startup.startup.flags = 0x100; // STARTF_USESTDHANDLES
    [
        startup.startup.stdin,
        startup.startup.stdout,
        startup.startup.stderr,
    ] = handles;
    startup.attributes = attributes.pointer();
    verify_pins(&request.pins).map_err(LaunchError::Pin)?;
    verify_pins(&request.dispatch_pins).map_err(LaunchError::Pin)?;
    // SAFETY: Every string is NUL-terminated, the UTF-16 environment is double-NUL terminated,
    // and the attribute list restricts inheritance to the three live standard handles.
    let created = super::dispatch_for_run(permit, || unsafe {
        CreateProcessW(
            program.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            1,
            0x0800_0000 | 0x4 | 0x400 | 0x0008_0000, // NO_WINDOW, SUSPENDED, UNICODE_ENVIRONMENT, STARTUPINFOEX
            env.as_ptr().cast(),
            cwd.as_ref().map_or(null(), |(path, _)| path.as_ptr()),
            &raw const startup.startup,
            &raw mut process,
        )
    })
    .map_err(LaunchError::Pin)?;
    drop(attributes);
    if created == 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: The successful call returned distinct owned process and initial thread handles.
    let (process, thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(process.process),
            OwnedHandle::from_raw_handle(process.thread),
        )
    };
    drop((child_stdin, child_stdout, child_stderr));
    drop(inheritance);
    let assigned = assign(&job, &process, request);
    if let Err(error) = assigned {
        // SAFETY: The process is still suspended and this handle has terminate and wait access.
        unsafe {
            TerminateProcess(process.as_raw_handle(), 1);
            WaitForSingleObject(process.as_raw_handle(), u32::MAX);
        }
        return Err(error.into());
    }
    // SAFETY: This is the live initial thread; the process is contained in the job before resume.
    if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
        let error = io::Error::last_os_error();
        job.terminate();
        let _ = wait_process(&process);
        return Err(error.into());
    }
    let child = Child {
        wait: Some(tokio::task::spawn_blocking(move || wait_process(&process))),
        status: None,
    };
    let file = |handle| File::from_std(std::fs::File::from(handle));
    Ok((
        child,
        stdin.map(file),
        file(stdout),
        stderr.map(file),
        ProcessGroup { job },
    ))
}

fn assign(job: &ProcessJob, process: &OwnedHandle, request: &ExecRequest) -> io::Result<()> {
    #[cfg(test)]
    if request
        .env
        .iter()
        .any(|(name, value)| name == "TAUMINUS_TEST_FAIL_JOB_ASSIGN" && value == "1")
    {
        return Err(io::Error::other("injected job assignment failure"));
    }
    let _ = request;
    job.assign(process.as_raw_handle())
}
