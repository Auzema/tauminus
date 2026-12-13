// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Windows-only transport for the ordinary local supervisor. The server still
//! speaks private stdio. Only the exact TUI child may enter the admission proxy.
#![allow(
    unsafe_code,
    reason = "Win32 security descriptors, socket peer identity and job lifetime require Win32 handle APIs"
)]

use super::{Process, Reason, invalid};
use crate::windows_image::{PinnedImage, local_disk, pin_directories};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::fs::MetadataExt as _;
use std::os::windows::io::{AsRawHandle as _, AsRawSocket as _, FromRawHandle as _, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::ptr;
use std::sync::{Arc, OnceLock, atomic::AtomicBool, mpsc};
use std::time::Instant;
use uds_windows::{UnixListener, UnixStream};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Networking::WinSock::{SIO_AF_UNIX_GETPEERPID, SOCKET_ERROR, WSAGetLastError, WSAIoctl},
    Security::{self as security, Authorization as auth},
    Storage::FileSystem::{CreateDirectoryW, FILE_ALL_ACCESS, FILE_ATTRIBUTE_REPARSE_POINT},
    System::{
        JobObjects as jobs,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

mod standalone;

const VENDOR_SHA256: &str = "69d0b85808aac67e80670ac1ef90f608957f8fb0460ecbb3c88c16d100c39403";

pub(super) fn vendor_image(executable: &Path) -> io::Result<PinnedImage> {
    if !local_disk(executable) {
        return Err(invalid());
    }
    let name = executable
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(invalid)?;
    if name.eq_ignore_ascii_case("codex.exe") {
        return standalone::verify(executable, VENDOR_SHA256);
    }
    if !name.eq_ignore_ascii_case("codex.cmd") && !name.eq_ignore_ascii_case("codex.ps1") {
        return Err(invalid());
    }
    let modules = executable
        .parent()
        .ok_or_else(invalid)?
        .join("node_modules");
    // Resolve the official npm distribution without interpreting shim text or
    // executing node from PATH. A present but unverified candidate is terminal.
    for root in [modules.join("@openai/codex/node_modules"), modules] {
        let path = root.join("@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc/bin/codex.exe");
        match fs::symlink_metadata(&path) {
            Ok(_) => return PinnedImage::verify(&path, VENDOR_SHA256, 512 << 20),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

pub(super) fn is_reparse(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

pub(super) fn check_system_rules() -> io::Result<()> {
    use std::os::windows::ffi::OsStringExt as _;
    use windows_sys::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{FOLDERID_ProgramData, SHGetKnownFolderPath},
    };
    let mut pointer = ptr::null_mut();
    // SAFETY: success returns a NUL-terminated, CoTaskMem-allocated wide string.
    let hr = unsafe {
        SHGetKnownFolderPath(&FOLDERID_ProgramData, 0, ptr::null_mut(), &raw mut pointer)
    };
    if hr < 0 || pointer.is_null() {
        return Err(invalid());
    }
    // SAFETY: the successful call returned a non-null, NUL-terminated string owned by this caller.
    let root = unsafe {
        let mut len = 0;
        while *pointer.add(len) != 0 {
            len += 1;
        }
        let path = PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(
            pointer, len,
        )));
        CoTaskMemFree(pointer.cast());
        path
    };
    if !local_disk(&root) {
        return Err(invalid());
    }
    super::rules_absent(&root.join("OpenAI/Codex/rules"))
}

pub(super) struct ServerInput(mpsc::SyncSender<(Vec<u8>, mpsc::SyncSender<io::Result<()>>)>);

pub(super) fn spawn_server(cmd: &mut Command) -> io::Result<(ServerInput, Process)> {
    let mut proc = Process(cmd.stdin(Stdio::piped()).spawn()?);
    let mut stdin = proc.0.stdin.take().ok_or_else(invalid)?;
    let (tx, rx) = mpsc::sync_channel::<(Vec<u8>, mpsc::SyncSender<io::Result<()>>)>(1);
    std::thread::Builder::new().spawn(move || {
        for (bytes, ack) in rx {
            let result = stdin.write_all(&bytes);
            let failed = result.is_err();
            if ack.send(result).is_err() || failed {
                break;
            }
        }
    })?;
    Ok((ServerInput(tx), proc))
}

impl ServerInput {
    pub(super) fn write(&self, body: Vec<u8>, deadline: Instant) -> io::Result<()> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.0.try_send((body, tx)).map_err(|_| invalid())?;
        let budget = deadline
            .checked_duration_since(Instant::now())
            .ok_or(io::ErrorKind::TimedOut)?;
        rx.recv_timeout(budget)
            .map_err(|_| io::ErrorKind::TimedOut)?
    }
}

// Assign the helper itself *before* spawning either child. Its descendants
// inherit the job atomically; killing the helper closes the sole job handle.
static JOB: OnceLock<OwnedHandle> = OnceLock::new();
pub(super) fn signal_watcher() -> io::Result<Arc<AtomicBool>> {
    // SAFETY: unnamed, non-inheritable job and an initialized native limits structure.
    unsafe {
        let raw = jobs::CreateJobObjectW(ptr::null(), ptr::null());
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut limits: jobs::JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = jobs::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if jobs::SetInformationJobObject(
            raw,
            jobs::JobObjectExtendedLimitInformation,
            ptr::from_ref(&limits).cast(),
            u32::try_from(size_of_val(&limits)).map_err(|_| invalid())?,
        ) == 0
            || jobs::AssignProcessToJobObject(raw, GetCurrentProcess()) == 0
        {
            return Err(io::Error::last_os_error());
        }
        JOB.set(job).map_err(|_| invalid())?;
    }
    Ok(Arc::new(AtomicBool::new(false)))
}

pub(super) fn peer_matches(socket: &UnixStream, child: &Child) -> io::Result<bool> {
    // The Child's live process handle keeps its PID allocated throughout this check.
    Ok(peer_pid(socket)? == child.id())
}

fn peer_pid(socket: &UnixStream) -> io::Result<u32> {
    let mut pid = 0u32;
    let mut returned = 0;
    let raw_socket = usize::try_from(socket.as_raw_socket()).map_err(|_| invalid())?;
    // SAFETY: the socket stays live and the four-byte output buffer is writable.
    let rc = unsafe {
        WSAIoctl(
            raw_socket,
            SIO_AF_UNIX_GETPEERPID,
            ptr::null(),
            0,
            ptr::from_mut(&mut pid).cast(),
            4,
            &raw mut returned,
            ptr::null_mut(),
            None,
        )
    };
    if rc == SOCKET_ERROR {
        // SAFETY: reads the calling thread's Winsock error immediately after WSAIoctl failed.
        return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
    }
    // The Windows AF_UNIX provider can return the PID with a zero byte count.
    // A zero-initialized PID must still be populated, and the caller matches its child.
    if !matches!(returned, 0 | 4) || pid == 0 {
        return Err(invalid());
    }
    Ok(pid)
}

struct LocalAllocation(*mut std::ffi::c_void);
impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // SAFETY: each allocation is returned by a Win32 API that transfers LocalFree ownership.
        unsafe {
            LocalFree(self.0);
        }
    }
}

fn user_token() -> io::Result<Vec<usize>> {
    // SAFETY: OpenProcessToken returns a new owned handle. TOKEN_USER contains
    // an interior SID pointer and requires aligned storage through the ACL operations.
    unsafe {
        let mut token = ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), security::TOKEN_QUERY, &raw mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let _handle = OwnedHandle::from_raw_handle(token);
        let mut size = 0;
        security::GetTokenInformation(
            token,
            security::TokenUser,
            ptr::null_mut(),
            0,
            &raw mut size,
        );
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut user = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
        if security::GetTokenInformation(
            token,
            security::TokenUser,
            user.as_mut_ptr().cast(),
            size,
            &raw mut size,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(user)
    }
}

fn create_directory(path: &Path, user: &[usize]) -> io::Result<()> {
    // SAFETY: user is the aligned live GetTokenInformation buffer. Both
    // Win32-allocated strings/descriptors are freed after CreateDirectoryW.
    unsafe {
        let sid = (*user.as_ptr().cast::<security::TOKEN_USER>()).User.Sid;
        let mut text = ptr::null_mut();
        if auth::ConvertSidToStringSidW(sid, &raw mut text) == 0 {
            return Err(io::Error::last_os_error());
        }
        let _sid_text = LocalAllocation(text.cast());
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        let sid =
            String::from_utf16(std::slice::from_raw_parts(text, len)).map_err(|_| invalid())?;
        let sddl: Vec<u16> = format!("O:{sid}D:P(A;OICI;FA;;;{sid})")
            .encode_utf16()
            .chain([0])
            .collect();
        let mut security = ptr::null_mut();
        if auth::ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &raw mut security,
            ptr::null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let _security = LocalAllocation(security);
        let attr = security::SECURITY_ATTRIBUTES {
            nLength: u32::try_from(size_of::<security::SECURITY_ATTRIBUTES>())
                .map_err(|_| invalid())?,
            lpSecurityDescriptor: security,
            bInheritHandle: 0,
        };
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        if CreateDirectoryW(wide.as_ptr(), &raw const attr) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

fn verify_directory(file: &File, user: &[usize]) -> io::Result<()> {
    // SAFETY: GetSecurityInfo returns pointers into the owned descriptor;
    // inspect the ACE only after checking its type and the owner against TOKEN_USER.
    unsafe {
        let mut owner = ptr::null_mut();
        let mut dacl = ptr::null_mut();
        let mut sd = ptr::null_mut();
        let rc = auth::GetSecurityInfo(
            file.as_raw_handle(),
            auth::SE_FILE_OBJECT,
            security::OWNER_SECURITY_INFORMATION | security::DACL_SECURITY_INFORMATION,
            &raw mut owner,
            ptr::null_mut(),
            &raw mut dacl,
            ptr::null_mut(),
            &raw mut sd,
        );
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc.cast_signed()));
        }
        let _sd = LocalAllocation(sd);
        let sid = (*user.as_ptr().cast::<security::TOKEN_USER>()).User.Sid;
        let mut flags = 0;
        let mut rev = 0;
        let mut ace = ptr::null_mut();
        let ok = !owner.is_null()
            && security::EqualSid(owner, sid) != 0
            && !dacl.is_null()
            && (*dacl).AceCount == 1
            && security::GetSecurityDescriptorControl(sd, &raw mut flags, &raw mut rev) != 0
            && flags & security::SE_DACL_PROTECTED != 0
            && security::GetAce(dacl, 0, &raw mut ace) != 0
            && (*ace.cast::<security::ACE_HEADER>()).AceType == 0
            && (*ace.cast::<security::ACE_HEADER>()).AceFlags == 3
            && (*ace.cast::<security::ACCESS_ALLOWED_ACE>()).Mask == FILE_ALL_ACCESS
            && security::EqualSid(
                ptr::addr_of_mut!((*ace.cast::<security::ACCESS_ALLOWED_ACE>()).SidStart).cast(),
                sid,
            ) != 0;
        if !ok {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    Ok(())
}

pub(super) struct SocketDir {
    path: PathBuf,
    pins: Vec<File>,
}

fn socket_base(leaf: &str, candidates: [Option<PathBuf>; 2]) -> Result<PathBuf, Reason> {
    let mut reason = Reason::CheckFailed;
    for base in candidates
        .into_iter()
        .flatten()
        .filter(|base| local_disk(base))
    {
        // Both Winsock and the vendor prefix the filesystem path into a fixed sockaddr_un.
        let socket = base.join(leaf).join("s");
        if socket.as_os_str().as_encoded_bytes().len() < 103 {
            return Ok(base);
        }
        reason = Reason::SocketPathTooLong;
    }
    Err(reason)
}

impl SocketDir {
    pub(super) fn bind() -> Result<(Self, UnixListener), Reason> {
        let mut salt = [0u8; 8];
        getrandom::fill(&mut salt).map_err(|_| invalid())?;
        let leaf = format!("tm-{:016x}", u64::from_le_bytes(salt));
        let temp = socket_base(&leaf, [Some(std::env::temp_dir()), std::env::home_dir()])?;
        let pins = pin_directories(&temp)?;
        let path = temp.join(leaf);
        let user = user_token()?;
        create_directory(&path, &user)?;
        let mut dir = Self { path, pins };
        dir.pins = pin_directories(&dir.path)?;
        verify_directory(dir.pins.last().ok_or_else(invalid)?, &user)?;
        let listener = UnixListener::bind(dir.socket_path())?;
        listener.set_nonblocking(true)?;
        Ok((dir, listener))
    }
    pub(super) fn socket_path(&self) -> PathBuf {
        self.path.join("s")
    }
}
impl Drop for SocketDir {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.socket_path());
        self.pins.clear();
        let _ = fs::remove_dir(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEAF: &str = "tm-0123456789abcdef";

    fn base_with_socket_bytes(bytes: usize) -> PathBuf {
        let cwd = std::env::current_dir().unwrap();
        let drive = cwd.ancestors().last().unwrap();
        let mut base = drive.join("é").into_os_string();
        let socket = Path::new(&base).join(LEAF).join("s");
        base.push("x".repeat(bytes - socket.as_os_str().as_encoded_bytes().len()));
        base.into()
    }

    #[test]
    fn temp_wins_at_102_socket_bytes_and_home_takes_over_at_103() {
        let fits = base_with_socket_bytes(102);
        let full = base_with_socket_bytes(103);
        let home = base_with_socket_bytes(72);
        assert_eq!(
            socket_base(LEAF, [Some(fits.clone()), Some(home)]),
            Ok(fits.clone())
        );
        assert_eq!(
            socket_base(LEAF, [Some(full), Some(fits.clone())]),
            Ok(fits)
        );
    }

    #[test]
    fn only_overlong_local_candidates_get_length_guidance() {
        let full = base_with_socket_bytes(103);
        let longer = base_with_socket_bytes(154);
        let unsupported = PathBuf::from(r"\\server\share");
        let fallback = base_with_socket_bytes(72);
        let reason = socket_base(LEAF, [Some(full), Some(longer)]).unwrap_err();
        assert_eq!(reason, Reason::SocketPathTooLong);
        assert_eq!(
            reason.to_string(),
            "Cannot start supervised Codex (socket-path-too-long). The private socket path is too long. Use a shorter local temporary directory or Windows user profile and try again."
        );
        assert_eq!(
            socket_base(LEAF, [Some(unsupported.clone()), Some(fallback.clone())]),
            Ok(fallback)
        );
        assert_eq!(
            socket_base(LEAF, [Some(unsupported), None]),
            Err(Reason::CheckFailed)
        );
    }

    #[test]
    fn unrelated_startup_errors_keep_their_diagnostic() {
        let error = super::super::supervised(Path::new("private-invalid-image"), &[]).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Cannot verify supervised Codex startup (check-failed). Check the Codex and helper versions and the host's approval requirements."
        );
    }

    #[test]
    fn private_socket_reports_the_connecting_process_and_removes_its_directory() {
        let (directory, listener) = SocketDir::bind().unwrap();
        let path = directory.path.clone();
        let client = UnixStream::connect(directory.socket_path()).unwrap();
        let (connection, _) = listener.accept().unwrap();
        assert_eq!(peer_pid(&connection).unwrap(), std::process::id());
        drop((connection, client, listener));
        drop(directory);
        assert!(!path.exists());
    }
}
