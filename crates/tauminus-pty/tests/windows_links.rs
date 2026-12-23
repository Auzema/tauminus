// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

#![cfg(windows)]

//! Open local projects through real Windows links, as `bind_root` callers
//! do, and check that the handle walk in `local_fs/windows.rs` resolves them
//! as `std::fs::canonicalize` does and refuses a link to a network share
//! before anything contacts that server.
//!
//! Junctions are created without privileges. Directory symbolic links need
//! Developer Mode or an elevated shell; without either, the cases that need
//! one print a `SKIP` line and pass. Run with `-- --nocapture` to see it.

use std::ffi::c_void;
use std::fs::{self, OpenOptions};
use std::future::Future;
use std::io;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::{AsRawHandle as _, RawHandle};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use tauminus_app::ports::{EntryKind, FsError, ProjectFs};
use tauminus_pty::LocalProjectFs;
use tauminus_pty::share_links::{reaches_network, reparse_target};

const GENERIC_WRITE: u32 = 0x4000_0000;
const FILE_READ_ATTRIBUTES: u32 = 0x80;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;
const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
const MAXIMUM_REPARSE_DATA_BUFFER_SIZE: usize = 16 * 1024;
const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;

/// A share on this machine that does not exist: following a link to it
/// fails with a network error, not with the walk's refusal.
const SHARE: &str = r"\\127.0.0.1\nonexistent-share";
const SHARE_NT: &str = r"\??\UNC\127.0.0.1\nonexistent-share";
/// The walk reads links without touching a server, so it answers at once.
/// Following one to a share can stall on SMB timeouts instead.
const LIMIT: Duration = Duration::from_secs(20);

#[allow(
    unsafe_code,
    reason = "set and read reparse points on an open handle, as the code under test does"
)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn DeviceIoControl(
        device: RawHandle,
        code: u32,
        input: *const c_void,
        input_len: u32,
        output: *mut c_void,
        output_len: u32,
        returned: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
}

#[expect(
    clippy::print_stderr,
    reason = "a skipped case says why on the test output"
)]
fn skip(case: &str, why: &str) {
    eprintln!("SKIP {case}: {why}");
}

/// Runs `work` on its own runtime and thread, and fails the test when it
/// takes longer than [`LIMIT`] instead of hanging on a server.
fn within<T: Send + 'static>(what: &str, work: impl Future<Output = T> + Send + 'static) -> T {
    let (done, result) = mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("test runtime");
        let _ = done.send(runtime.block_on(work));
    });
    match result.recv_timeout(LIMIT) {
        Ok(value) => value,
        Err(mpsc::RecvTimeoutError::Timeout) => panic!(
            "{what} took more than {LIMIT:?}: it is probably waiting on a server a link leads to"
        ),
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!("{what} panicked"),
    }
}

fn text(path: &Path) -> String {
    path.to_str().expect("test paths are Unicode").to_owned()
}

fn std_canonical(path: &Path) -> String {
    text(&fs::canonicalize(path).expect("std::fs::canonicalize"))
}

/// `C:\…`, the canonical form of `path` without its verbatim prefix.
fn plain(path: &Path) -> String {
    let canonical = std_canonical(path);
    canonical
        .strip_prefix(r"\\?\")
        .filter(|rest| !rest.starts_with("UNC\\"))
        .expect("the temporary folder is on a local drive")
        .to_owned()
}

fn bind(root: &Path) -> Result<Arc<dyn ProjectFs>, FsError> {
    let root = text(root);
    within("bind_root", async move {
        Arc::new(LocalProjectFs::new()).bind_root(&root).await
    })
}

fn canonicalize(fs: &Arc<dyn ProjectFs>, path: &Path) -> Result<String, FsError> {
    let (fs, path) = (Arc::clone(fs), text(path));
    within("canonicalize", async move { fs.canonicalize(&path).await })
}

fn stat_kind(fs: &Arc<dyn ProjectFs>, path: &Path, follow: bool) -> Result<EntryKind, FsError> {
    let (fs, path) = (Arc::clone(fs), text(path));
    within("stat", async move {
        let stat = if follow {
            fs.stat(&path).await
        } else {
            fs.lstat(&path).await
        };
        stat.map(|stat| stat.entry.kind)
    })
}

fn list(fs: &Arc<dyn ProjectFs>, dir: &Path) -> Result<Vec<(String, EntryKind)>, FsError> {
    let (fs, dir) = (Arc::clone(fs), text(dir));
    within("list", async move {
        let entries = fs.list(&dir).await?;
        let mut entries: Vec<_> = entries.into_iter().map(|e| (e.name, e.kind)).collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(entries)
    })
}

fn assert_share_refused(result: Result<impl std::fmt::Debug, FsError>, what: &str) {
    match result {
        Err(FsError::PermissionDenied(message)) if message.contains("leads to a network share") => {
        }
        other => panic!("{what}: expected the network-share refusal, got {other:?}"),
    }
}

/// A temporary folder holding `project\real\file.txt` and `outside\file.txt`.
struct Fixture {
    _temp: tempfile::TempDir,
    base: PathBuf,
    project: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("temporary folder");
        let base = temp.path().to_owned();
        let project = base.join("project");
        for dir in [project.join("real"), base.join("outside")] {
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("file.txt"), b"text").unwrap();
        }
        Self {
            _temp: temp,
            base,
            project,
        }
    }
}

/// Writes a mount-point reparse buffer (a junction) onto the empty folder
/// `link`, as `mklink /J` does; no privilege is needed.
#[allow(
    unsafe_code,
    reason = "FSCTL_SET_REPARSE_POINT on the open link folder"
)]
fn set_mount_point(link: &Path, substitute: &str, print: &str) -> io::Result<()> {
    let substitute: Vec<u16> = substitute.encode_utf16().collect();
    let print: Vec<u16> = print.encode_utf16().collect();
    let substitute_bytes = u16::try_from(substitute.len() * 2).map_err(io::Error::other)?;
    let print_bytes = u16::try_from(print.len() * 2).map_err(io::Error::other)?;
    let names: Vec<u16> = substitute
        .iter()
        .chain([&0])
        .chain(print.iter())
        .chain([&0])
        .copied()
        .collect();
    // Four lengths and offsets, then the two names, each ending in a NUL.
    let data_len = u16::try_from(8 + names.len() * 2).map_err(io::Error::other)?;
    let mut buffer = Vec::with_capacity(8 + usize::from(data_len));
    buffer.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    buffer.extend_from_slice(&data_len.to_le_bytes());
    buffer.extend_from_slice(&0_u16.to_le_bytes());
    buffer.extend_from_slice(&0_u16.to_le_bytes());
    buffer.extend_from_slice(&substitute_bytes.to_le_bytes());
    buffer.extend_from_slice(&(substitute_bytes + 2).to_le_bytes());
    buffer.extend_from_slice(&print_bytes.to_le_bytes());
    for unit in names {
        buffer.extend_from_slice(&unit.to_le_bytes());
    }
    let file = OpenOptions::new()
        .access_mode(GENERIC_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(link)?;
    let len = u32::try_from(buffer.len()).map_err(io::Error::other)?;
    let mut returned = 0;
    // SAFETY: the handle is live, the input buffer holds `len` bytes, and
    // there is no output.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            buffer.as_ptr().cast(),
            len,
            std::ptr::null_mut(),
            0,
            &raw mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Creates the junction `link` with the NT target `substitute`.
fn junction(link: &Path, substitute: &str, print: &str) -> io::Result<()> {
    fs::create_dir(link)?;
    let result = set_mount_point(link, substitute, print);
    if result.is_err() {
        let _ = fs::remove_dir(link);
    }
    result
}

/// A junction `link` to the local folder `target`.
fn local_junction(link: &Path, target: &Path) {
    let print = plain(target);
    junction(link, &format!(r"\??\{print}"), &print)
        .unwrap_or_else(|error| panic!("junction {} -> {print}: {error}", link.display()));
}

/// A directory symbolic link, or `false` after a `SKIP` line when this
/// session may not create one.
fn dir_symlink(case: &str, link: &Path, target: &Path) -> bool {
    match std::os::windows::fs::symlink_dir(target, link) {
        Ok(()) => true,
        Err(error) if error.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) => {
            skip(
                case,
                "creating a directory symlink needs Developer Mode or an elevated shell \
                 (ERROR_PRIVILEGE_NOT_HELD); enable Developer Mode and run again",
            );
            false
        }
        Err(error) => panic!(
            "symlink {} -> {}: {error}",
            link.display(),
            target.display()
        ),
    }
}

/// The reparse buffer stored on `link`, read without following it.
#[allow(
    unsafe_code,
    reason = "FSCTL_GET_REPARSE_POINT on the open link, as the code under test does"
)]
fn reparse_data(link: &Path) -> Vec<u8> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(link)
        .unwrap_or_else(|error| panic!("open {} unfollowed: {error}", link.display()));
    let mut buffer = vec![0_u8; MAXIMUM_REPARSE_DATA_BUFFER_SIZE];
    let len = u32::try_from(buffer.len()).unwrap();
    let mut returned = 0;
    // SAFETY: the handle is live, there is no input, and the output buffer
    // holds `len` bytes.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_GET_REPARSE_POINT,
            std::ptr::null(),
            0,
            buffer.as_mut_ptr().cast(),
            len,
            &raw mut returned,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(
        ok,
        0,
        "FSCTL_GET_REPARSE_POINT on {}: {}",
        link.display(),
        io::Error::last_os_error()
    );
    buffer.truncate(returned as usize);
    buffer
}

fn assert_target(link: &Path, expected: &str) {
    let target = reparse_target(&reparse_data(link))
        .unwrap_or_else(|error| panic!("parse {}: {error}", link.display()))
        .unwrap_or_else(|| panic!("{} parsed as not a link", link.display()));
    assert!(
        target.eq_ignore_ascii_case(expected),
        "{}: parsed {target:?}, expected {expected:?}",
        link.display()
    );
}

/// Unknowns 1 and 3: `Root::open` opens every name relative to a parent
/// handle that has only `FILE_READ_ATTRIBUTES`, and the path it ends on is
/// the one `std::fs::canonicalize` gives.
#[test]
fn plain_project_opens_through_handles_and_matches_std() {
    let fixture = Fixture::new();
    let project = &fixture.project;
    let file = project.join("real").join("file.txt");
    let fs = bind(project).expect(
        "bind_root on a plain folder; failing here means a relative open from a \
         FILE_READ_ATTRIBUTES parent handle does not work",
    );
    assert_eq!(canonicalize(&fs, project).unwrap(), std_canonical(project));
    assert!(!reaches_network(project.to_str().unwrap()).unwrap());
    assert_eq!(
        canonicalize(&fs, &project.join("real")).unwrap(),
        std_canonical(&project.join("real"))
    );
    assert_eq!(canonicalize(&fs, &file).unwrap(), std_canonical(&file));
    assert_eq!(stat_kind(&fs, &file, true).unwrap(), EntryKind::File);
    assert_eq!(
        list(&fs, project).unwrap(),
        [("real".to_owned(), EntryKind::Dir)]
    );
    assert_eq!(
        list(&fs, &project.join("real")).unwrap(),
        [("file.txt".to_owned(), EntryKind::File)]
    );
}

/// Unknown 2: `FSCTL_GET_REPARSE_POINT` on real links returns buffers that
/// `share_links::reparse_target` reads as the stored target.
#[test]
fn reparse_data_from_real_links_reads_as_the_kernel_stores_it() {
    const CASE: &str = "reparse_data_from_real_links_reads_as_the_kernel_stores_it";
    let fixture = Fixture::new();
    let real = fixture.project.join("real");
    let nt_real = format!(r"\??\{}", plain(&real));

    let set = fixture.base.join("junction-set");
    local_junction(&set, &real);
    assert_target(&set, &nt_real);

    // A junction written by Windows itself, not by this test's buffer.
    let mklink = fixture.base.join("junction-mklink");
    #[expect(
        clippy::disallowed_methods,
        reason = "a synchronous test outside any runtime waits for mklink"
    )]
    let made = Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&mklink)
        .arg(plain(&real))
        .output();
    match made {
        Ok(out) if out.status.success() => assert_target(&mklink, &nt_real),
        Ok(out) => skip(
            CASE,
            &format!(
                "mklink /J failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ),
        Err(error) => skip(CASE, &format!("cmd could not start: {error}")),
    }

    let absolute = fixture.base.join("symlink-absolute");
    if dir_symlink(CASE, &absolute, Path::new(&plain(&real))) {
        assert_target(&absolute, &nt_real);
        let relative = fixture.project.join("symlink-relative");
        assert!(dir_symlink(CASE, &relative, Path::new("real")));
        assert_target(&relative, "real");
        let share = fixture.project.join("share");
        assert!(dir_symlink(CASE, &share, Path::new(SHARE)));
        assert_target(&share, SHARE_NT);
        fs::remove_dir(&share).unwrap();
    }
}

/// Unknown 3: a project opened through a junction resolves to its target,
/// as `std::fs::canonicalize` resolves it.
#[test]
fn project_opened_through_a_junction_resolves_like_std() {
    let fixture = Fixture::new();
    let alias = fixture.base.join("alias");
    local_junction(&alias, &fixture.project);
    let fs = bind(&alias).expect("bind_root through a junction");
    assert_eq!(canonicalize(&fs, &alias).unwrap(), std_canonical(&alias));
    assert_eq!(std_canonical(&alias), std_canonical(&fixture.project));
    let file = alias.join("real").join("file.txt");
    assert_eq!(canonicalize(&fs, &file).unwrap(), std_canonical(&file));
    assert_eq!(stat_kind(&fs, &file, true).unwrap(), EntryKind::File);
}

/// Unknown 3: a path through a junction inside the project resolves as
/// `std::fs::canonicalize` resolves it.
#[test]
fn path_through_a_junction_inside_the_project_resolves_like_std() {
    let fixture = Fixture::new();
    let link = fixture.project.join("link");
    local_junction(&link, &fixture.project.join("real"));
    let fs = bind(&fixture.project).unwrap();
    assert_eq!(canonicalize(&fs, &link).unwrap(), std_canonical(&link));
    let file = link.join("file.txt");
    assert_eq!(canonicalize(&fs, &file).unwrap(), std_canonical(&file));
    assert_eq!(stat_kind(&fs, &file, true).unwrap(), EntryKind::File);
    assert_eq!(stat_kind(&fs, &link, false).unwrap(), EntryKind::Link);
    assert_eq!(stat_kind(&fs, &link, true).unwrap(), EntryKind::Dir);
}

/// A junction inside the project that leads out of it is still refused
/// after the walk resolves it.
#[test]
fn junction_out_of_the_project_is_refused() {
    let fixture = Fixture::new();
    let link = fixture.project.join("out");
    local_junction(&link, &fixture.base.join("outside"));
    let fs = bind(&fixture.project).unwrap();
    let result = canonicalize(&fs, &link.join("file.txt"));
    assert!(
        matches!(result, Err(FsError::EscapesRoot)),
        "expected EscapesRoot, got {result:?}"
    );
}

/// Unknown 3: a project opened through a directory symbolic link resolves
/// to its target, as `std::fs::canonicalize` resolves it.
#[test]
fn project_opened_through_a_directory_symlink_resolves_like_std() {
    const CASE: &str = "project_opened_through_a_directory_symlink_resolves_like_std";
    let fixture = Fixture::new();
    let alias = fixture.base.join("alias");
    if !dir_symlink(CASE, &alias, &fixture.project) {
        return;
    }
    let fs = bind(&alias).expect("bind_root through a directory symlink");
    assert_eq!(canonicalize(&fs, &alias).unwrap(), std_canonical(&alias));
    let file = alias.join("real").join("file.txt");
    assert_eq!(canonicalize(&fs, &file).unwrap(), std_canonical(&file));
}

/// Unknown 3: paths through relative and absolute directory symbolic links
/// inside the project resolve as `std::fs::canonicalize` resolves them.
#[test]
fn paths_through_directory_symlinks_inside_the_project_resolve_like_std() {
    const CASE: &str = "paths_through_directory_symlinks_inside_the_project_resolve_like_std";
    let fixture = Fixture::new();
    let relative = fixture.project.join("relative");
    if !dir_symlink(CASE, &relative, Path::new("real")) {
        return;
    }
    let absolute = fixture.project.join("absolute");
    assert!(dir_symlink(CASE, &absolute, &fixture.project.join("real")));
    // A link to a link: the walk follows both hops.
    let chained = fixture.project.join("chained");
    assert!(dir_symlink(CASE, &chained, Path::new("relative")));
    let fs = bind(&fixture.project).unwrap();
    for link in [&relative, &absolute, &chained] {
        let file = link.join("file.txt");
        assert_eq!(canonicalize(&fs, link).unwrap(), std_canonical(link));
        assert_eq!(canonicalize(&fs, &file).unwrap(), std_canonical(&file));
        assert_eq!(stat_kind(&fs, &file, true).unwrap(), EntryKind::File);
        assert_eq!(stat_kind(&fs, link, false).unwrap(), EntryKind::Link);
    }
}

/// Unknown 4: a directory symbolic link to a share inside the project is
/// refused with the network-share error, at once, before anything follows
/// it. Following it would fail with a network error instead, or stall past
/// the time limit. The link itself can still be listed and lstat'd, which
/// never follows it.
#[test]
fn symlink_to_a_share_inside_the_project_is_refused() {
    const CASE: &str = "symlink_to_a_share_inside_the_project_is_refused";
    let fixture = Fixture::new();
    let share = fixture.project.join("share");
    if !dir_symlink(CASE, &share, Path::new(SHARE)) {
        return;
    }
    let hop = fixture.project.join("hop");
    assert!(dir_symlink(CASE, &hop, Path::new("share")));
    let fs = bind(&fixture.project).expect("the project itself is local");
    for path in [&share, &share.join("deeper"), &hop] {
        assert!(
            reaches_network(path.to_str().unwrap()).unwrap(),
            "the inspector's check let {} through",
            path.display()
        );
    }
    assert_share_refused(canonicalize(&fs, &share), "canonicalize the link");
    assert_share_refused(
        canonicalize(&fs, &share.join("deeper")),
        "canonicalize below the link",
    );
    assert_share_refused(canonicalize(&fs, &hop), "canonicalize a link to the link");
    assert_share_refused(stat_kind(&fs, &share, true), "stat the link");
    assert_eq!(stat_kind(&fs, &share, false).unwrap(), EntryKind::Link);
    assert_eq!(
        list(&fs, &fixture.project).unwrap(),
        [
            ("hop".to_owned(), EntryKind::Link),
            ("real".to_owned(), EntryKind::Dir),
            ("share".to_owned(), EntryKind::Link),
        ]
    );
    assert_share_refused(bind(&share).map(drop), "bind_root on the link");
    assert_share_refused(
        bind(&share.join("deeper")).map(drop),
        "bind_root below the link",
    );
    fs::remove_dir(&hop).unwrap();
    fs::remove_dir(&share).unwrap();
}

/// Unknown 4 without a privilege: the same refusal for a junction whose
/// stored target is a share, when NTFS accepts writing one.
#[test]
fn junction_to_a_share_inside_the_project_is_refused() {
    const CASE: &str = "junction_to_a_share_inside_the_project_is_refused";
    let fixture = Fixture::new();
    let share = fixture.project.join("share");
    if let Err(error) = junction(&share, SHARE_NT, SHARE) {
        skip(
            CASE,
            &format!("NTFS would not store a junction to a share: {error}"),
        );
        return;
    }
    let fs = bind(&fixture.project).expect("the project itself is local");
    assert!(reaches_network(share.to_str().unwrap()).unwrap());
    assert_share_refused(canonicalize(&fs, &share), "canonicalize the junction");
    assert_share_refused(
        canonicalize(&fs, &share.join("deeper")),
        "canonicalize below the junction",
    );
    assert_share_refused(bind(&share).map(drop), "bind_root on the junction");
    fs::remove_dir(&share).unwrap();
}
