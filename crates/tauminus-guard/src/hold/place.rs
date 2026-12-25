// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Where holders are found: a private folder with three files for each. The
//! holder keeps a `flock` on `<id>.lock` for as long as it lives, listens on
//! `<id>.sock`, and writes what may be known about it to `<id>.json`.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
use nix::sys::socket::{self, AddressFamily, SockFlag, SockType, UnixAddr};
use nix::time::{ClockId, clock_gettime};
use serde::{Deserialize, Serialize};
use tauminus_domain::hold::{HeldId, MAX_HOLDERS, MAX_SOCKET_PATH};

use crate::sys::{self, Lock};

/// What `<id>.json` holds. No secret, and nothing the terminal showed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Record {
    /// The holder. Only while it has the lock.
    pub(super) holder: u32,
    /// The program, once it runs. It leads a session of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pid: Option<u32>,
    /// The starts of those two, by which they are known again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) holder_start: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pid_start: Option<u64>,
    /// Milliseconds since 1970.
    pub(super) started: u64,
    /// Which start of the machine this belongs to.
    pub(super) boot: String,
    pub(super) version: String,
    pub(super) full_access: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) exit: Option<Ending>,
    /// The holder was told to stop, as when the machine shuts down.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) stopped: bool,
    /// Where the holder failed: a place in its source, never a message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) fault: Option<String>,
    /// When the holder was first found gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) lost: Option<u64>,
}

/// A record on disk is filled up to this, so the end of a session can still be
/// written over it when the disk is full.
const RECORD: usize = 1024;
/// More than any record. A file longer than this is not one.
const LONGEST: u64 = 16 * 1024;

/// What is known of a session from its file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Known {
    /// It never ran.
    Nothing,
    /// There is a file, and it cannot be read.
    Broken,
    Record(Box<Record>),
}

impl Known {
    pub(super) fn record(self) -> Option<Record> {
        match self {
            Self::Record(record) => Some(*record),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Ending {
    pub(super) code: Option<i32>,
    pub(super) signal: Option<i32>,
    pub(super) at: u64,
}

/// Why a holder did not start. The text goes to the user.
#[derive(Debug)]
pub(super) enum Refusal {
    /// This id has a holder, or had one: nothing runs twice.
    Used,
    TooMany,
    /// The folder is not private.
    Folder(PathBuf),
    /// Longer than a socket's address can be.
    LongPath(PathBuf),
    Io(PathBuf, io::Error),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Used => write!(f, "this session was started before"),
            Self::TooMany => write!(f, "{MAX_HOLDERS} sessions are already kept here"),
            Self::Folder(path) => write!(
                f,
                "{} must be a folder only its owner can open",
                path.display()
            ),
            Self::LongPath(path) => write!(
                f,
                "{} is longer than the {MAX_SOCKET_PATH} bytes a socket's path may have",
                path.display()
            ),
            Self::Io(path, error) => write!(f, "{}: {error}", path.display()),
        }
    }
}

pub(super) fn now_ms() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |t| u64::try_from(t.as_millis()).unwrap_or(u64::MAX))
}

/// The system's own folder for holders.
pub(super) fn default_folder(home: &Path) -> PathBuf {
    let folder = home.join(tauminus_domain::hold::FOLDER);
    #[cfg(not(target_os = "macos"))]
    let folder = folder.join(machine());
    folder
}

/// Tells machines that share a home folder apart.
#[cfg(not(target_os = "macos"))]
fn machine() -> String {
    use tauminus_domain::hold::{MACHINE_IDS, machine_folder, machine_id};
    let ids = MACHINE_IDS.iter().filter_map(|path| fs::read(path).ok());
    machine_folder(&machine_id(ids))
}

/// A name for this start of the machine.
pub(super) fn boot() -> String {
    #[cfg(target_os = "macos")]
    if let Some(id) = boot_session() {
        return id;
    }
    if let Ok(id) = fs::read_to_string("/proc/sys/kernel/random/boot_id") {
        return id.trim().into();
    }
    // Elsewhere, the time it started, in seconds.
    let seconds = |clock| clock_gettime(clock).map_or(0, |t| t.tv_sec());
    format!(
        "at {}",
        seconds(ClockId::CLOCK_REALTIME) - seconds(ClockId::CLOCK_MONOTONIC)
    )
}

#[cfg(target_os = "macos")]
fn boot_session() -> Option<String> {
    #[expect(clippy::disallowed_methods, reason = "no async runtime in the helper")]
    let out = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "kern.bootsessionuuid"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let id = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (out.status.success() && !id.is_empty()).then_some(id)
}

/// Whether two [`boot`] names mean the same start. A clock that is set moves
/// the time a little.
pub(super) fn same_boot(a: &str, b: &str) -> bool {
    let time = |name: &str| name.strip_prefix("at ")?.parse::<i64>().ok();
    match (time(a), time(b)) {
        (Some(a), Some(b)) => a.abs_diff(b) <= 120,
        _ => a == b,
    }
}

/// The three files of one holder.
#[derive(Debug, Clone)]
pub(super) struct Files {
    folder: PathBuf,
    id: HeldId,
}

impl Files {
    pub(super) fn folder(&self) -> &Path {
        &self.folder
    }

    pub(super) fn new(folder: &Path, id: HeldId) -> Self {
        Self {
            folder: folder.into(),
            id,
        }
    }

    fn path(&self, extension: &str) -> PathBuf {
        self.folder.join(format!("{}.{extension}", self.id))
    }

    pub(super) fn socket(&self) -> PathBuf {
        self.path("sock")
    }

    pub(super) fn lock(&self) -> PathBuf {
        self.path("lock")
    }

    /// Reads the record. The program can write to this folder too, so a file
    /// that is not a plain short one is not waited for or read.
    pub(super) fn known(&self) -> Known {
        let read = || -> io::Result<Vec<u8>> {
            let flags = OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC;
            let file = fs::File::options()
                .read(true)
                .custom_flags(flags.bits())
                .open(self.path("json"))?;
            let meta = file.metadata()?;
            if !meta.is_file() || meta.len() > LONGEST {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut bytes = Vec::new();
            file.take(LONGEST).read_to_end(&mut bytes)?;
            Ok(bytes)
        };
        match read() {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_or(Known::Broken, |record| Known::Record(Box::new(record))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Known::Nothing,
            Err(_) => Known::Broken,
        }
    }

    /// Replaces the record, so a reader never sees half of one, also after a
    /// power cut. With no room for another file it is written over.
    pub(super) fn write_record(&self, record: &Record) -> io::Result<()> {
        self.replace_record(record, true)
    }

    /// The same without waiting for the disk, which can take long when others
    /// write a lot. A power cut may then leave an empty record, which counts as
    /// a lost session: nothing runs twice, only the reason is not known.
    pub(super) fn note_record(&self, record: &Record) -> io::Result<()> {
        self.replace_record(record, false)
    }

    fn replace_record(&self, record: &Record, durable: bool) -> io::Result<()> {
        let keep = |file: &fs::File| if durable { file.sync_data() } else { Ok(()) };
        let mut bytes = serde_json::to_vec(record)?;
        bytes.resize(bytes.len().max(RECORD), b' ');
        let temporary = self.path("new");
        let replace = || -> io::Result<()> {
            let _ = fs::remove_file(&temporary);
            let mut file = sys::open_private(&temporary, false)?;
            file.write_all(&bytes)?;
            keep(&file)?;
            fs::rename(&temporary, self.path("json"))
        };
        replace().or_else(|error| {
            let _ = fs::remove_file(&temporary);
            let file = fs::File::options()
                .write(true)
                .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
                .open(self.path("json"))
                .map_err(|_| error)?;
            file.write_all_at(&bytes, 0)?;
            keep(&file)
        })
    }

    /// Whether anyone listens on the socket. Only a refusal says no.
    pub(super) fn listens(&self) -> bool {
        match dial(&self.socket()) {
            Ok(_) => true,
            Err(error) => !matches!(
                error.kind(),
                io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
            ),
        }
    }

    /// Takes the lock if nobody has it. The file could be removed between
    /// opening and locking it, and a lock on a removed file protects nothing,
    /// so the name is checked again under the lock.
    pub(super) fn try_lock(&self) -> io::Result<Option<Lock>> {
        let path = self.lock();
        loop {
            let Some(lock) = sys::try_lock(sys::open_private(&path, false)?)? else {
                return Ok(None);
            };
            let held = lock.metadata()?;
            match fs::symlink_metadata(&path) {
                Ok(named) if (named.dev(), named.ino()) == (held.dev(), held.ino()) => {
                    return Ok(Some(lock));
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }

    /// Removes the socket, and the record unless it is still to be read. The
    /// lock file goes last, while `lock` is held.
    pub(super) fn remove(&self, lock: Lock, keep_record: bool) {
        let _ = fs::remove_file(self.socket());
        let _ = fs::remove_file(self.path("bind"));
        let _ = fs::remove_file(self.path("new"));
        if !keep_record {
            let _ = fs::remove_file(self.path("json"));
        }
        let _ = fs::remove_file(self.lock());
        drop(lock);
    }
}

/// Connects without waiting: a stopped holder with a full queue would never
/// answer.
pub(super) fn dial(path: &Path) -> io::Result<UnixStream> {
    let kind = SockFlag::empty();
    let fd = socket::socket(AddressFamily::Unix, SockType::Stream, kind, None)?;
    fcntl(&fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
    super::pty::nonblocking(&fd)?;
    socket::connect(fd.as_raw_fd(), &UnixAddr::new(path)?)?;
    Ok(fd.into())
}

/// The sessions with any file in `folder`: those with a lock first, since
/// they may run, and then the newest names of what is over. The flag says
/// that there were more than `most`.
pub(super) fn ids(folder: &Path, most: usize) -> io::Result<(Vec<HeldId>, bool)> {
    let mut found = BTreeMap::new();
    for entry in fs::read_dir(folder)? {
        let name = entry?.file_name();
        let Some((id, kind)) = name.to_str().and_then(|name| name.split_once('.')) else {
            continue;
        };
        if let Ok(id) = id.parse::<HeldId>() {
            *found.entry(id).or_insert(false) |= matches!(kind, "lock" | "sock");
        }
    }
    let more = found.len() > most;
    let mut ids: Vec<(bool, HeldId)> = found.into_iter().map(|(id, live)| (!live, id)).collect();
    ids.sort_unstable();
    ids.truncate(most);
    Ok((ids.into_iter().map(|(_, id)| id).collect(), more))
}

/// Whether a holder of this session may live. It has the lock, or it answers
/// although someone removed its lock file.
fn lives(files: &Files) -> bool {
    (files.lock().exists() && !matches!(files.try_lock(), Ok(Some(_)))) || files.listens()
}

/// The place a new holder took.
#[derive(Debug)]
pub(super) struct Place {
    pub(super) files: Files,
    pub(super) lock: Lock,
    pub(super) listener: UnixListener,
}

impl Place {
    /// The place this process already has, from the release before.
    pub(super) fn from_parts(files: Files, lock: OwnedFd, listener: OwnedFd) -> io::Result<Self> {
        // It is the same open file, so this is the lock it has.
        let lock = sys::try_lock(lock.into())?
            .ok_or_else(|| io::Error::other("another process has the lock"))?;
        Ok(Self {
            files,
            lock,
            listener: listener.into(),
        })
    }
}

/// Takes the lock for `id`, then listens. The socket gets its name when it is
/// ready, so whoever finds it can connect.
pub(super) fn claim(folder: &Path, id: HeldId) -> Result<Place, Refusal> {
    let io_at = |path: &Path| {
        let path = path.to_owned();
        move |error| Refusal::Io(path, error)
    };
    let files = Files::new(folder, id);
    let socket = files.socket();
    if socket.as_os_str().as_bytes().len() > MAX_SOCKET_PATH {
        return Err(Refusal::LongPath(socket));
    }
    sys::create_private_dir(folder).map_err(io_at(folder))?;
    sys::check_folder(folder, sys::euid()).map_err(|_| Refusal::Folder(folder.into()))?;
    let mut lock = None;
    // Someone who only lists the sessions may have it for a moment.
    for _ in 0..10 {
        lock = files.try_lock().map_err(io_at(&files.lock()))?;
        if lock.is_some() {
            break;
        }
        #[expect(clippy::disallowed_methods, reason = "no async runtime in the helper")]
        std::thread::sleep(Duration::from_millis(20));
    }
    let Some(lock) = lock else {
        return Err(Refusal::Used);
    };
    if files.known() != Known::Nothing || files.listens() {
        // It ran, or still does. The lock file is only this attempt's.
        let _ = fs::remove_file(files.lock());
        return Err(Refusal::Used);
    }
    let (others, _) = ids(folder, usize::MAX).map_err(io_at(folder))?;
    let living = others
        .into_iter()
        .filter(|&other| other != id && lives(&Files::new(folder, other)))
        .count();
    if living >= MAX_HOLDERS {
        files.remove(lock, false);
        return Err(Refusal::TooMany);
    }
    // Not longer than the final name, which was checked.
    let temporary = files.path("bind");
    let _ = fs::remove_file(&temporary);
    let listen = || -> io::Result<UnixListener> {
        let listener = sys::with_umask(0o177, || UnixListener::bind(&temporary))?;
        listener.set_nonblocking(true)?;
        fs::rename(&temporary, &socket)?;
        Ok(listener)
    };
    match listen() {
        Ok(listener) => Ok(Place {
            files,
            lock,
            listener,
        }),
        Err(error) => {
            files.remove(lock, false);
            Err(Refusal::Io(socket, error))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::testdir::TestDir;

    fn id(n: u8) -> HeldId {
        HeldId::from_bytes([n; 16])
    }

    fn record() -> Record {
        Record {
            holder: 7,
            pid: None,
            holder_start: None,
            pid_start: None,
            started: 1,
            boot: boot(),
            version: "1".into(),
            full_access: false,
            exit: None,
            stopped: false,
            fault: None,
            lost: None,
        }
    }

    #[test]
    fn a_place_is_private_and_taken_once() {
        let dir = TestDir::new();
        let folder = dir.path().join("a/hold");
        let place = claim(&folder, id(1)).unwrap();
        let mode = |path: &Path| fs::symlink_metadata(path).unwrap().mode() & 0o777;
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(&place.files.socket()), 0o600);
        assert_eq!(mode(&place.files.lock()), 0o600);
        assert!(matches!(claim(&folder, id(1)), Err(Refusal::Used)));
        assert!(claim(&folder, id(2)).is_ok());
        place.files.write_record(&record()).unwrap();
        assert_eq!(place.files.known().record(), Some(record()));
        let files = place.files.clone();
        files.remove(place.lock, true);
        assert_eq!(files.known().record(), Some(record()));
        assert!(!files.lock().exists() && !files.socket().exists());
        // It ended, and its record is not read yet: still not again.
        assert!(matches!(claim(&folder, id(1)), Err(Refusal::Used)));
        assert!(!files.lock().exists());
    }

    #[test]
    fn a_shared_or_long_folder_is_refused() {
        let dir = TestDir::new();
        let folder = dir.path().join("open");
        fs::create_dir(&folder).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(claim(&folder, id(1)), Err(Refusal::Folder(_))));
        let link = dir.path().join("link");
        sys::create_private_dir(&dir.path().join("real")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("real"), &link).unwrap();
        assert!(matches!(claim(&link, id(1)), Err(Refusal::Folder(_))));
        let long = dir.path().join("x".repeat(90));
        assert!(matches!(claim(&long, id(1)), Err(Refusal::LongPath(_))));
        assert!(!long.exists(), "refused before it left anything");
    }

    #[test]
    fn there_is_a_most_of_holders() {
        let dir = TestDir::new();
        let folder = dir.path().join("hold");
        let most = u8::try_from(MAX_HOLDERS).unwrap();
        let places: Vec<Place> = (0..most).map(|n| claim(&folder, id(n)).unwrap()).collect();
        assert!(matches!(claim(&folder, id(200)), Err(Refusal::TooMany)));
        assert!(!Files::new(&folder, id(200)).lock().exists());
        // What dead ones left does not count.
        drop(places);
        assert!(claim(&folder, id(200)).is_ok());
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_an_unused_name() {
        let dir = TestDir::new();
        let folder = dir.path().join("hold");
        sys::create_private_dir(&folder).unwrap();
        let json = |n| Files::new(&folder, id(n)).path("json");
        fs::write(json(1), "").unwrap();
        fs::write(json(2), "x".repeat(100_000)).unwrap();
        std::os::unix::fs::symlink("/dev/zero", json(3)).unwrap();
        nix::unistd::mkfifo(&json(4), nix::sys::stat::Mode::S_IRWXU).unwrap();
        for n in 1..=4 {
            assert_eq!(Files::new(&folder, id(n)).known(), Known::Broken, "{n}");
            assert!(matches!(claim(&folder, id(n)), Err(Refusal::Used)), "{n}");
        }
    }

    #[test]
    fn a_holder_whose_lock_file_was_removed_still_lives() {
        let dir = TestDir::new();
        let folder = dir.path().join("hold");
        let place = claim(&folder, id(1)).unwrap();
        fs::remove_file(place.files.lock()).unwrap();
        assert!(lives(&place.files));
        assert!(matches!(claim(&folder, id(1)), Err(Refusal::Used)));
        assert!(place.files.listens());
    }

    #[test]
    fn those_that_may_run_come_first() {
        let dir = TestDir::new();
        let folder = dir.path().join("hold");
        sys::create_private_dir(&folder).unwrap();
        for n in 0..20 {
            fs::write(Files::new(&folder, id(n)).path("json"), "").unwrap();
        }
        fs::write(Files::new(&folder, id(19)).lock(), "").unwrap();
        let (found, more) = ids(&folder, 5).unwrap();
        assert_eq!((found.len(), found[0], more), (5, id(19), true));
        assert!(!ids(&folder, 20).unwrap().1);
    }

    #[test]
    fn the_usual_homes_are_short_enough() {
        for home in [
            "/Users/a-user-name-of-twenty",
            "/home/corp.example.com/a.person",
        ] {
            let socket = Files::new(&default_folder(Path::new(home)), id(1)).socket();
            assert!(socket.as_os_str().len() <= MAX_SOCKET_PATH, "{socket:?}");
        }
    }

    #[test]
    fn a_lock_on_a_removed_file_is_not_enough() {
        // One side removes the file while others race to lock it: whoever
        // gets a lock holds the file that has the name.
        let dir = TestDir::new();
        let folder = dir.path().join("hold");
        sys::create_private_dir(&folder).unwrap();
        let held = std::sync::atomic::AtomicU32::new(0);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let files = Files::new(&folder, id(1));
                    for _ in 0..500 {
                        if let Some(lock) = files.try_lock().unwrap() {
                            use std::sync::atomic::Ordering::SeqCst;
                            assert_eq!(held.fetch_add(1, SeqCst), 0, "two hold it");
                            held.fetch_sub(1, SeqCst);
                            files.remove(lock, false);
                        }
                    }
                });
            }
        });
    }

    #[test]
    fn the_start_of_the_machine_has_one_name() {
        assert!(same_boot(&boot(), &boot()));
        assert!(same_boot("at 1000", "at 1100"));
        assert!(!same_boot("at 1000", "at 9000"));
        assert!(!same_boot("abc", "at 9000"));
    }
}
