// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A holder that becomes another release while its program runs.
//!
//! The process stays the same, so the program keeps its parent, and the
//! terminal, the lock and the socket stay open. Everything that can fail is
//! tried before: the new release runs once beside this one, reads the whole
//! state and keeps it in its memory. Only then does this process become it,
//! and gets the state back from there. Nothing is written to a disk.
//!
//! The descriptors go on the three standard streams, which are the ones a
//! process can take without being told their numbers. The first is a socket
//! with a message to itself, and that message carries the rest.

use std::ffi::{CString, OsStr};
use std::fs::{File, OpenOptions};
use std::io::{self, IoSlice, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
use nix::sys::socket::{setsockopt, sockopt};
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tauminus_domain::hold::Upgrade;

use super::carry::{Core, MOST, Parts};
use super::start::{leave_streams, protect};
use crate::sys;

/// Reads the state and keeps it until it is asked for.
pub(super) const CHECK: &str = "hold-check";
/// Is the holder, from the release before.
pub(super) const RESUME: &str = "hold-resume";

/// How long the other side may take for one step.
const PATIENCE: Duration = Duration::from_secs(5);
/// More than any helper.
const PROGRAM: u64 = 64 * 1024 * 1024;
/// The descriptors in the message.
const HANDS: usize = 3;
/// More than any [`Core`].
const CORE: usize = 64 * 1024;

/// The release to become.
#[derive(Debug)]
pub(super) struct Next {
    path: PathBuf,
    file: File,
}

/// Finds the release in the folder this one was installed in. The request
/// never names a file.
pub(super) fn find(wanted: &Upgrade) -> Result<Next, String> {
    let ours = release(env!("CARGO_PKG_VERSION"));
    let theirs = release(&wanted.version).ok_or("the version is not one")?;
    if Some(theirs) < ours {
        return Err(format!(
            "this session runs {}, which is newer",
            env!("CARGO_PKG_VERSION")
        ));
    }
    let own = std::env::current_exe().map_err(|error| format!("where this runs from: {error}"))?;
    find_beside(&own, wanted)
}

fn find_beside(own: &Path, wanted: &Upgrade) -> Result<Next, String> {
    let name = own.file_name().unwrap_or_default().as_bytes();
    // Linux says this of a program whose file was replaced.
    let name = OsStr::from_bytes(name.strip_suffix(b" (deleted)").unwrap_or(name));
    let root = own.parent().and_then(Path::parent).unwrap_or(own);
    let digest = sys::hex(&wanted.sha256);
    // On a host each release has a folder, in the app's data each build.
    let mut reason = "the new version is not installed".to_owned();
    for folder in [&digest[..16], &wanted.version] {
        let path = root.join(folder).join(name);
        match open(&path, &wanted.sha256) {
            Ok(file) => return Ok(Next { path, file }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => reason = format!("the new version: {error}"),
        }
    }
    Err(reason)
}

/// Opens the file once and checks what was opened.
fn open(path: &Path, sha256: &[u8; 32]) -> io::Result<File> {
    let flags = OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits())
        .open(path)?;
    let meta = file.metadata()?;
    let owned = [0, sys::euid()].contains(&meta.uid()) && meta.mode() & 0o022 == 0;
    if !meta.is_file() || meta.len() > PROGRAM || !owned {
        return Err(io::Error::other("its file is not a private program"));
    }
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match file.read(&mut buffer)? {
            0 => break,
            n => hash.update(&buffer[..n]),
        }
    }
    if hash.finalize().as_slice() != sha256 {
        return Err(io::Error::other(
            "its file is not the one that was asked for",
        ));
    }
    Ok(file)
}

/// The three numbers of a release.
fn release(version: &str) -> Option<[u32; 3]> {
    let mut numbers = version.split('.').map(|part| {
        let digits = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| part.parse().ok())?
    });
    let release = [numbers.next()??, numbers.next()??, numbers.next()??];
    numbers.next().is_none().then_some(release)
}

impl Next {
    /// What starts exactly the file that was checked.
    #[cfg(target_os = "linux")]
    #[expect(clippy::unnecessary_wraps, reason = "it can fail on other systems")]
    fn program(&self) -> io::Result<PathBuf> {
        use std::os::fd::AsRawFd as _;
        Ok(format!("/proc/self/fd/{}", self.file.as_raw_fd()).into())
    }

    /// There is no way to start an open file here, so this looks whether the
    /// name still means it.
    #[cfg(not(target_os = "linux"))]
    fn program(&self) -> io::Result<PathBuf> {
        let (named, open) = (self.path.symlink_metadata()?, self.file.metadata()?);
        let identity = |m: &std::fs::Metadata| (m.dev(), m.ino(), m.len(), m.ctime());
        if identity(&named) != identity(&open) {
            return Err(io::Error::other("its file was replaced"));
        }
        Ok(self.path.clone())
    }
}

/// What the new release says of a state.
#[derive(Debug, Serialize, Deserialize)]
struct Verdict {
    version: String,
    refused: Option<String>,
}

/// Runs the new release on `whole`, a state. Gives the way to get it back.
pub(super) fn check(next: &Next, version: &str, whole: &[u8]) -> Result<UnixStream, String> {
    let said = |error: io::Error| format!("the new version did not take the session: {error}");
    let (mut ours, theirs) = UnixStream::pair().map_err(said)?;
    let until = Instant::now() + PATIENCE;
    let mut child = Command::new(next.program().map_err(said)?)
        .arg(CHECK)
        .stdin(OwnedFd::from(theirs))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(said)?;
    // The session stands still meanwhile, so this is for all of it.
    let mut within = Within {
        stream: &mut ours,
        until,
    };
    // It keeps others out before it gets anything.
    let verdict = within
        .read_exact(&mut [0])
        .and_then(|()| put(&mut within, whole))
        .and_then(|()| take(&mut within, 4096))
        .and_then(|answer| Ok(serde_json::from_slice::<Verdict>(&answer)?));
    let reason = match verdict {
        Ok(verdict) if verdict.version != version => {
            format!("the new version says it is {}", verdict.version)
        }
        Ok(Verdict { refused: None, .. }) => return Ok(ours),
        Ok(Verdict { refused, .. }) => refused.unwrap_or_default(),
        Err(error) => said(error),
    };
    // Collected with the other children.
    let _ = child.kill();
    Err(reason)
}

/// Is the new release beside the old one.
pub(crate) fn checker() -> ExitCode {
    protect();
    let Ok(mut old) = own_input() else {
        return ExitCode::FAILURE;
    };
    let Ok(whole) = old.write_all(&[1]).and_then(|()| take(&mut old, MOST)) else {
        return ExitCode::FAILURE;
    };
    let read = std::panic::catch_unwind(|| super::server::try_load(&whole));
    let refused = match read {
        Ok(Ok(())) => None,
        Ok(Err(reason)) => Some(reason.to_owned()),
        Err(_) => Some("the new version fails on this session".to_owned()),
    };
    let ok = refused.is_none();
    let verdict = Verdict {
        version: env!("CARGO_PKG_VERSION").into(),
        refused,
    };
    let told = serde_json::to_vec(&verdict)
        .map_err(io::Error::from)
        .and_then(|bytes| put(&mut old, &bytes));
    // Until the old one asks as the new one, or changes its mind.
    if told.is_ok() && ok && old.read_exact(&mut [0]).is_ok() {
        let _ = put(&mut old, &whole);
    }
    ExitCode::SUCCESS
}

/// What the holder holds, for the next release.
pub(super) struct Given<'a> {
    /// The two ends of the terminal, and the lock.
    pub(super) files: [BorrowedFd<'a>; HANDS],
    /// Where clients connect.
    pub(super) listener: BorrowedFd<'a>,
    /// Who has the state.
    pub(super) keeper: BorrowedFd<'a>,
}

/// Becomes `next`. Returns only when that fails, with everything as it was.
pub(super) fn become_next(
    next: &Next,
    core: &[u8],
    given: &Given<'_>,
) -> io::Result<std::convert::Infallible> {
    let (from, to) = UnixStream::pair()?;
    // Nobody reads before this process is the other one.
    let room = CORE + 4096;
    setsockopt(&from, sockopt::SndBuf, &room)?;
    setsockopt(&to, sockopt::RcvBuf, &room)?;
    from.set_nonblocking(true)?;
    let len = u32::try_from(core.len()).map_err(io::Error::other)?;
    let len = len.to_be_bytes();
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(HANDS))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    control.push(SendAncillaryMessage::ScmRights(&given.files));
    let parts = [IoSlice::new(&len), IoSlice::new(core)];
    let sent = sendmsg(&from, &parts, &mut control, SendFlags::empty())?;
    if sent != 4 + core.len() {
        return Err(io::Error::other("the session is too large to hand over"));
    }

    let text = |bytes: &[u8]| CString::new(bytes).map_err(io::Error::other);
    let args = [
        text(next.path.as_os_str().as_bytes())?,
        text(RESUME.as_bytes())?,
    ];
    let env = std::env::vars_os()
        .map(|(name, value)| text(&[name.as_bytes(), b"=", value.as_bytes()].concat()))
        .collect::<io::Result<Vec<_>>>()?;
    #[cfg(not(target_os = "linux"))]
    let program = text(next.program()?.as_os_str().as_bytes())?;
    // Only these three stay open. The sockets are not in the message: on
    // macOS they come out of it shut down.
    let streams = nix::unistd::dup2_stdin(&to)
        .and_then(|()| nix::unistd::dup2_stdout(given.listener))
        .and_then(|()| nix::unistd::dup2_stderr(given.keeper));
    // `execve` itself and not `exec` of `std`, which would let through every
    // signal that waits.
    #[cfg(target_os = "linux")]
    let failed = streams.and_then(|()| nix::unistd::fexecve(&next.file, &args, &env));
    #[cfg(not(target_os = "linux"))]
    let failed = streams.and_then(|()| nix::unistd::execve(&program, &args, &env));
    leave_streams()?;
    Ok(failed?)
}

/// What the release before left for this one.
pub(super) struct Hands {
    pub(super) core: Core,
    pub(super) master: OwnedFd,
    pub(super) slave: OwnedFd,
    pub(super) lock: OwnedFd,
    pub(super) listener: OwnedFd,
    keeper: UnixStream,
}

/// Takes what [`become_next`] gave. The standard streams still have it.
pub(super) fn receive() -> io::Result<Hands> {
    let mut input = own_input()?;
    let listener = io::stdout().as_fd().try_clone_to_owned()?;
    let keeper = io::stderr().as_fd().try_clone_to_owned()?;
    let mut len = [0; 4];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(HANDS))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let mut parts = [IoSliceMut::new(&mut len)];
    // They come with the first byte.
    let got = recvmsg(&input, &mut parts, &mut control, RecvFlags::empty())?;
    let mut fds = Vec::new();
    for message in control.drain() {
        if let RecvAncillaryMessage::ScmRights(received) = message {
            fds.extend(received);
        }
    }
    for fd in &fds {
        fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
    }
    input.read_exact(&mut len[got.bytes..])?;
    let len = usize::try_from(u32::from_be_bytes(len)).map_err(io::Error::other)?;
    if len > CORE {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; len];
    input.read_exact(&mut bytes)?;
    let core = serde_json::from_slice(&bytes);
    wipe(&mut bytes);
    let wrong = |_| io::Error::other("the wrong descriptors came");
    let [master, slave, lock] = <[OwnedFd; HANDS]>::try_from(fds).map_err(wrong)?;
    let kind = |fd: &OwnedFd| -> io::Result<std::fs::FileType> {
        Ok(File::from(fd.try_clone()?).metadata()?.file_type())
    };
    // When the program ended in between, macOS took its terminal away, and
    // nothing can be asked about this end any more. How it ended still counts.
    let slave_is_right = kind(&slave).map_or(true, |kind| kind.is_char_device());
    let right = kind(&master)?.is_char_device()
        && slave_is_right
        && kind(&lock)?.is_file()
        && kind(&listener)?.is_socket()
        && kind(&keeper)?.is_socket();
    if !right {
        return Err(io::Error::other("the wrong descriptors came"));
    }
    Ok(Hands {
        core: core?,
        master,
        slave,
        lock,
        listener,
        keeper: keeper.into(),
    })
}

impl Hands {
    /// Gets the state back from the one that checked it.
    pub(super) fn parts(&mut self) -> Option<Parts> {
        let keeper = &mut self.keeper;
        keeper.set_write_timeout(Some(PATIENCE)).ok()?;
        keeper.set_read_timeout(Some(PATIENCE)).ok()?;
        keeper.write_all(&[1]).ok()?;
        Parts::decode(&take(keeper, MOST).ok()?)
    }
}

/// Clears what held a secret.
pub(super) fn wipe(bytes: &mut [u8]) {
    bytes.fill(0);
    std::hint::black_box(&bytes);
}

/// Standard input as the socket it is for these two.
fn own_input() -> io::Result<UnixStream> {
    Ok(io::stdin().as_fd().try_clone_to_owned()?.into())
}

/// A stream that fails once its time is over, however much still moves.
struct Within<'a> {
    stream: &'a mut UnixStream,
    until: Instant,
}

impl Within<'_> {
    fn left(&self) -> io::Result<Option<Duration>> {
        let left = self.until.saturating_duration_since(Instant::now());
        // Zero would mean no limit.
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(Some(left))
    }
}

impl Read for Within<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(self.left()?)?;
        self.stream.read(buffer)
    }
}

impl Write for Within<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(self.left()?)?;
        self.stream.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

fn put(to: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    to.write_all(&(bytes.len() as u64).to_be_bytes())?;
    to.write_all(bytes)
}

fn take(from: &mut impl Read, most: usize) -> io::Result<Vec<u8>> {
    let mut len = [0; 8];
    from.read_exact(&mut len)?;
    let len = usize::try_from(u64::from_be_bytes(len)).map_err(io::Error::other)?;
    if len > most {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; len];
    from.read_exact(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;
    use crate::testdir::TestDir;

    #[test]
    fn releases_are_compared_by_their_numbers() {
        assert!(release("0.0.10") > release("0.0.9"));
        assert!(release("1.0.0") > release("0.99.99"));
        for bad in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "1.2.x",
            "1..3",
            "+1.2.3",
            "../../a",
            "1.2.99999999999",
        ] {
            assert_eq!(release(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_the_file_asked_for_is_taken() {
        let dir = TestDir::new();
        let place = |folder: &str, content: &str, mode: u32| {
            let folder = dir.path().join(folder);
            fs::create_dir_all(&folder).unwrap();
            let file = folder.join("tauminus");
            fs::write(&file, content).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
            file
        };
        let own = place("0.0.6", "old", 0o700);
        let wanted = |content: &str, version: &str| Upgrade {
            version: version.into(),
            sha256: Sha256::digest(content).into(),
        };
        let found = |own: &Path, wanted: &Upgrade| match find_beside(own, wanted) {
            Ok(next) => Ok(next.path),
            Err(reason) => Err(reason),
        };
        let new = wanted("new", "0.0.7");
        assert_eq!(
            found(&own, &new).unwrap_err(),
            "the new version is not installed"
        );
        // By its version, as on a host.
        let path = place("0.0.7", "new", 0o700);
        assert_eq!(found(&own, &new), Ok(path.clone()));
        let gone = dir.path().join("0.0.6/tauminus (deleted)");
        assert_eq!(found(&gone, &new), Ok(path.clone()));
        // By what it is, as in the app's data.
        let build = place(&sys::hex(&new.sha256)[..16], "new", 0o700);
        assert_eq!(found(&own, &new), Ok(build.clone()));
        fs::remove_file(&build).unwrap();
        // Another content, one others can write to, a link, a pipe.
        let other = wanted("other", "0.0.7");
        assert!(found(&own, &other).unwrap_err().contains("not the one"));
        place("0.0.7", "new", 0o720);
        assert!(found(&own, &new).unwrap_err().contains("not a private"));
        fs::rename(&path, dir.path().join("real")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("real"), &path).unwrap();
        assert!(found(&own, &new).is_err());
        fs::remove_file(&path).unwrap();
        nix::unistd::mkfifo(&path, nix::sys::stat::Mode::S_IRWXU).unwrap();
        assert!(found(&own, &new).is_err());
    }

    #[test]
    fn an_older_release_or_no_release_is_refused() {
        let ask = |version: &str| {
            find(&Upgrade {
                version: version.into(),
                sha256: [0; 32],
            })
            .unwrap_err()
        };
        assert!(ask("0.0.1").contains("newer"), "{}", ask("0.0.1"));
        assert_eq!(ask("../../../tmp"), "the version is not one");
        assert_eq!(ask("99.0.0"), "the new version is not installed");
    }
}
