// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the helper asks of the OS: who it runs as, who is at the other end
//! of a socket, the folder rule of ADR 0045 ("The socket and its folder"),
//! private files and `flock(2)` with a deadline. Every call goes
//! through `std` or `nix`'s safe wrappers.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use nix::fcntl::{Flock, FlockArg, OFlag};
use nix::sys::stat::{Mode, umask};

/// The effective uid of this process.
pub(crate) fn euid() -> u32 {
    nix::unistd::geteuid().as_raw()
}

/// The uid of the process at the other end of `stream`: `SO_PEERCRED` on
/// Linux, `getpeereid` (`LOCAL_PEERCRED`) on macOS and the BSDs.
pub(crate) fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use nix::sys::socket::{getsockopt, sockopt::PeerCredentials};
        let credentials = getsockopt(stream, PeerCredentials).map_err(io::Error::from)?;
        Ok(credentials.uid())
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let (uid, _) = nix::unistd::getpeereid(stream).map_err(io::Error::from)?;
        Ok(uid.as_raw())
    }
}

/// The process that listens at the other end of `stream`, a connection made
/// here.
pub(crate) fn peer_pid(stream: &UnixStream) -> io::Result<i32> {
    use nix::sys::socket::{getsockopt, sockopt};
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let pid = getsockopt(stream, sockopt::PeerCredentials).map(|peer| peer.pid());
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let pid = getsockopt(stream, sockopt::LocalPeerPid);
    pid.map_err(io::Error::from)
}

/// When `pid` started, as it is noted while it runs, to know it again: a
/// number is used for another process later.
pub(crate) fn noted_start(pid: u32) -> Option<u64> {
    if cfg!(target_os = "linux") {
        return start_ticks(pid);
    }
    let _ = pid;
    now_seconds()
}

/// Whether the process that has the number `pid` now is the one whose start
/// was noted. False when nobody can tell.
pub(crate) fn is_same(pid: u32, noted: Option<u64>) -> bool {
    let Some(noted) = noted else { return false };
    if cfg!(target_os = "linux") {
        return start_ticks(pid) == Some(noted);
    }
    // Asked twice, for one failure must not make it another process.
    let started = now_seconds().zip(age_seconds(pid).or_else(|| age_seconds(pid)));
    started.is_some_and(|(now, age)| started_near(now.saturating_sub(age), noted))
}

/// Whether a process that started at `started` is the one that was noted soon
/// after its start. The system keeps the clock's time of the start, in whole
/// seconds, so it stays the same when the clock is set. One that seems to be
/// older got the number after the clock was set back.
fn started_near(started: u64, noted: u64) -> bool {
    (noted.saturating_sub(60)..=noted + 1).contains(&started)
}

/// Ticks from the start of the machine to that of the process.
fn start_ticks(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name before the third field may hold any character.
    let rest = stat.rsplit_once(") ")?.1;
    rest.split(' ').nth(19)?.trim().parse().ok()
}

fn now_seconds() -> Option<u64> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.ok().map(|now| now.as_secs())
}

/// How long the process has run. There is no safe call for it.
fn age_seconds(pid: u32) -> Option<u64> {
    #[expect(clippy::disallowed_methods, reason = "no async runtime in the helper")]
    let out = std::process::Command::new("/bin/ps")
        .args(["-o", "etime=", "-p", &pid.to_string()])
        .env_clear()
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    age(std::str::from_utf8(&out.stdout).ok()?.trim())
}

/// `[[days-]hours:]minutes:seconds`.
fn age(text: &str) -> Option<u64> {
    let (days, time) = text.split_once('-').unwrap_or(("0", text));
    let parts = time.split(':').collect::<Vec<_>>();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let time = parts.iter().try_fold(0_u64, |sum, part| {
        sum.checked_mul(60)?.checked_add(part.parse().ok()?)
    })?;
    let days = days.parse::<u64>().ok()?.checked_mul(24 * 60 * 60)?;
    days.checked_add(time)
}

/// Why a folder or a socket fails its rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unsafe {
    Missing,
    /// A symbolic link, or not a folder.
    WrongType,
    WrongOwner,
    /// A group or other permission bit.
    WrongMode,
}

/// The folder rule: `path` itself (not what a link points to) is a folder
/// owned by `uid` with no group or other permission bit.
pub(crate) fn check_folder(path: &Path, uid: u32) -> Result<(), Unsafe> {
    let meta = fs::symlink_metadata(path).map_err(|_| Unsafe::Missing)?;
    if !meta.file_type().is_dir() {
        return Err(Unsafe::WrongType);
    }
    if meta.uid() != uid {
        return Err(Unsafe::WrongOwner);
    }
    if meta.mode() & 0o077 != 0 {
        return Err(Unsafe::WrongMode);
    }
    Ok(())
}

/// Held while the umask differs from the process's own, so no folder is
/// created under the socket's mask of 0177 (which would leave it 0600).
static UMASK: Mutex<()> = Mutex::new(());

/// Creates `path` and any missing parent with mode 0700. A folder that
/// exists keeps its mode.
pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
    let _umask = UMASK.lock().unwrap_or_else(PoisonError::into_inner);
    DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// Opens `path` for reading and writing, created with mode 0600 when
/// missing, never through a symbolic link.
pub(crate) fn open_private(path: &Path, append: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .create(true)
        .mode(0o600)
        .custom_flags(OFlag::O_NOFOLLOW.bits() | OFlag::O_CLOEXEC.bits());
    if append {
        options.append(true);
    } else {
        options.write(true);
    }
    options.open(path)
}

/// A `flock(2)`, released on drop.
pub(crate) type Lock = Flock<File>;

/// Takes `flock(2)` exclusive on `file`, retrying every 20 ms until
/// `deadline`. `Err` gives the file back when the deadline passes.
pub(crate) fn lock_until(file: File, deadline: Instant) -> Result<Lock, File> {
    lock_with(file, deadline, FlockArg::LockExclusiveNonblock)
}

/// Takes `flock(2)` shared on `file`, like [`lock_until`].
pub(crate) fn lock_shared_until(file: File, deadline: Instant) -> Result<Lock, File> {
    lock_with(file, deadline, FlockArg::LockSharedNonblock)
}

/// Takes `flock(2)` exclusive on `file` without waiting. `Ok(None)` when
/// another process has it; an error when this file system has no locks.
pub(crate) fn try_lock(file: File) -> io::Result<Option<Lock>> {
    use nix::errno::Errno;
    match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
        Ok(lock) => Ok(Some(lock)),
        Err((_, Errno::EWOULDBLOCK)) => Ok(None),
        Err((_, error)) => Err(error.into()),
    }
}

fn lock_with(mut file: File, deadline: Instant, how: FlockArg) -> Result<Lock, File> {
    loop {
        match Flock::lock(file, how) {
            Ok(lock) => return Ok(lock),
            Err((back, _)) => file = back,
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(file);
        }
        // The helper has no async runtime; this thread only waits.
        #[expect(clippy::disallowed_methods, reason = "no async runtime in the helper")]
        thread::sleep((deadline - now).min(Duration::from_millis(20)));
    }
}

/// Runs `f` with the process umask set to `mask`, then restores it. The
/// umask is process-wide: folders wait for it, and every other file the
/// helper creates gets mode 0600 whatever the mask.
pub(crate) fn with_umask<T>(mask: u16, f: impl FnOnce() -> T) -> T {
    let _umask = UMASK.lock().unwrap_or_else(PoisonError::into_inner);
    // `mode_t` is `u32` on Linux and `u16` on macOS.
    #[cfg_attr(
        not(target_os = "linux"),
        allow(clippy::useless_conversion, reason = "`mode_t` is `u16` here")
    )]
    let old = umask(Mode::from_bits_truncate(mask.into()));
    let result = f();
    umask(old);
    result
}

/// Fills `buffer` from `/dev/urandom`.
pub(crate) fn random(buffer: &mut [u8]) -> io::Result<()> {
    use std::io::Read;
    File::open("/dev/urandom")?.read_exact(buffer)
}

/// `count` random bytes as lower-case hex.
pub(crate) fn random_hex(count: usize) -> io::Result<String> {
    let mut bytes = vec![0_u8; count];
    random(&mut bytes)?;
    Ok(hex(&bytes))
}

/// Lower-case hex of `bytes`. O(n).
pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    use crate::testdir::TestDir;

    #[test]
    fn a_process_is_known_by_its_start() {
        let me = std::process::id();
        let noted = noted_start(me);
        assert!(is_same(me, noted));
        assert!(!is_same(me, None));
        // A tick, or on macOS more than what `ps` rounds away.
        assert!(!is_same(me, Some(1)));
        assert!(started_near(1_000_000, 1_000_000));
        assert!(started_near(1_000_001, 1_000_000));
        // One that got the number later, also when the clock was set back.
        assert!(!started_near(1_000_002, 1_000_000));
        assert!(!started_near(1_000_000 - 3600, 1_000_000));
        assert_eq!(age("00:07"), Some(7));
        assert_eq!(age("01:02:03"), Some(3723));
        assert_eq!(age("2-01:02:03"), Some(2 * 86_400 + 3723));
        for wrong in [
            "",
            "7",
            "a:b",
            "1:2:3:4",
            "x-01:02",
            "99999999999999999999:1",
        ] {
            assert_eq!(age(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn folder_rule_refuses_links_modes_and_other_owners() {
        let dir = TestDir::new();
        let uid = euid();
        let folder = dir.path().join("guard");
        assert_eq!(check_folder(&folder, uid), Err(Unsafe::Missing));
        create_private_dir(&folder).unwrap();
        assert_eq!(check_folder(&folder, uid), Ok(()));
        assert_eq!(check_folder(&folder, uid + 1), Err(Unsafe::WrongOwner));
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o710)).unwrap();
        assert_eq!(check_folder(&folder, uid), Err(Unsafe::WrongMode));
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&folder, &link).unwrap();
        assert_eq!(check_folder(&link, uid), Err(Unsafe::WrongType));
    }

    #[test]
    fn peer_uid_reads_the_other_end() {
        let (a, _b) = UnixStream::pair().unwrap();
        assert_eq!(peer_uid(&a).unwrap(), euid());
    }

    #[test]
    fn lock_waits_until_its_deadline() {
        let dir = TestDir::new();
        let path = dir.path().join("x.lock");
        let held = lock_until(open_private(&path, false).unwrap(), Instant::now()).unwrap();
        let start = Instant::now();
        let second = lock_until(
            open_private(&path, false).unwrap(),
            start + Duration::from_millis(100),
        );
        assert!(second.is_err());
        assert!(start.elapsed() >= Duration::from_millis(100));
        drop(held);
        assert!(lock_until(open_private(&path, false).unwrap(), Instant::now()).is_ok());
    }

    #[test]
    fn private_files_refuse_links_and_get_mode_0600() {
        let dir = TestDir::new();
        let path = dir.path().join("f");
        drop(open_private(&path, true).unwrap());
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        let link = dir.path().join("l");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(open_private(&link, true).is_err());
    }
}
