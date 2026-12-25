// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Starting a holder. The app runs `hold`, which starts `hold-run`, passes on
//! its answer and ends, so the holder is nobody's child that would need
//! collecting. `hold-run` leaves the caller's session, reads its [`Launch`]
//! and says on standard output whether it listens.
//!
//! `hold` stays for the answer because an SSH server closes the input of a
//! command as soon as that ends, whatever is still on its way.

use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd as _};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Mutex, PoisonError};

use nix::poll::{PollFd, PollFlags, poll};
use nix::sys::resource::{Resource, getrlimit, setrlimit};
use nix::sys::signal::{SigSet, Signal};
use nix::unistd::Pid;
use tauminus_domain::hold::{Launch, Launched};

use super::place::{self, Files, Record};
use super::pty::own_program;
use super::server::{self, Waits};
use super::signals::Signals;
use super::stay::{self, Stay};
use super::upgrade;
use crate::sys;

/// The argument that selects [`run`].
pub(super) const RUN: &str = "hold-run";

/// How long the user's service manager may take for a scope, in
/// milliseconds. The app gives up on the whole start after 10 s.
const MANAGER: u16 = 3000;

/// What `hold-run` writes before it reads the launch. Without this the launch
/// is still there for another holder.
const HERE: u8 = 1;

/// Starts the holder with this process's standard input, and passes on what it
/// says about itself.
pub(crate) fn launch() -> ExitCode {
    close_inherited();
    let stay = stay::look();
    if stay == Stay::Nowhere {
        answer(&Launched::Refused(stay::NOWHERE.into()));
        return ExitCode::FAILURE;
    }
    let answered = match stay {
        Stay::Scope => start(true, None),
        // The manager may have no answer. An error says that no holder came
        // to read the launch, so this one can have it.
        Stay::Apart => start(true, Some(MANAGER)).or_else(|_| start(false, None)),
        Stay::Here | Stay::Nowhere => start(false, None),
    };
    match answered {
        Ok(answer) => {
            say(&answer);
            ExitCode::SUCCESS
        }
        Err(error) => {
            answer(&Launched::Refused(format!("the holder: {error}")));
            ExitCode::FAILURE
        }
    }
}

/// Starts the holder and gives its answer, as [`hear`] does.
fn start(scope: bool, patience: Option<u16>) -> io::Result<Vec<u8>> {
    // A link to the program that follows it would be `systemd-run`'s own.
    let program = if scope {
        std::env::current_exe()
    } else {
        own_program()
    };
    let (pid, said) = start_clean(&program?, scope)?;
    hear(pid, said, patience)
}

/// Gives the answer of the holder that `pid` is or becomes. Ends it if no
/// holder is [`HERE`] after `patience` milliseconds. An error means that none
/// came, so the launch is unread. Once one did, every failure is an answer,
/// or a second holder would find half a launch or none.
fn hear(pid: Pid, mut said: impl Read + AsFd, patience: Option<u16>) -> io::Result<Vec<u8>> {
    let late = patience.is_some_and(|patience| {
        let mut one = [PollFd::new(said.as_fd(), PollFlags::POLLIN)];
        // A wait that fails is over too: the child must not stay.
        !matches!(poll(&mut one, patience), Ok(1..))
    });
    if late {
        // The read below waits for its end whatever these say, and finds out
        // whether the holder came just before that.
        let _ = nix::sys::signal::kill(pid, Signal::SIGKILL);
        let _ = nix::sys::wait::waitpid(pid, None);
    }
    let silent = "it ended without a word";
    said.read_exact(&mut [0])
        .map_err(|_| io::Error::other(silent))?;
    let mut answer = Vec::new();
    if !late {
        // Ends once the holder leaves its streams, or is gone.
        let most = 4 + Launched::MAX as u64;
        let _ = said.take(most).read_to_end(&mut answer);
    }
    if answer.is_empty() {
        return Ok(Launched::Refused(format!("the holder: {silent}")).encode());
    }
    Ok(answer)
}

/// Starts `hold-run` with every signal as the system has it at first. What a
/// caller ignores stays ignored across an exec: Ctrl+C would do nothing in
/// the terminal, and the holder would not hear that its program ended. Gives
/// what it writes to its standard output. With `scope`, the user's service
/// manager looks after it, and not the sign-in.
fn start_clean(program: &Path, scope: bool) -> io::Result<(Pid, io::PipeReader)> {
    use nix::spawn::{PosixSpawnAttr, PosixSpawnFileActions, PosixSpawnFlags, posix_spawnp};
    let text = |bytes: &[u8]| CString::new(bytes).map_err(io::Error::other);
    let signals: SigSet = Signal::iterator()
        .filter(|signal| !matches!(signal, Signal::SIGKILL | Signal::SIGSTOP))
        .collect();
    let mut attributes = PosixSpawnAttr::init()?;
    attributes.set_sigdefault(&signals)?;
    attributes.set_sigmask(&SigSet::empty())?;
    attributes.set_flags(
        PosixSpawnFlags::POSIX_SPAWN_SETSIGDEF | PosixSpawnFlags::POSIX_SPAWN_SETSIGMASK,
    )?;
    let mut env = std::env::vars_os()
        .map(|(name, value)| text(&[name.as_bytes(), b"=", value.as_bytes()].concat()))
        .collect::<io::Result<Vec<_>>>()?;
    let mut args = Vec::new();
    if scope {
        // It becomes the holder once it has made the scope.
        for word in [
            "systemd-run",
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            "--",
        ] {
            args.push(text(word.as_bytes())?);
        }
        if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
            let folder = stay::runtime_folder();
            env.push(text(
                &[b"XDG_RUNTIME_DIR=", folder.as_os_str().as_bytes()].concat(),
            )?);
        }
    }
    args.push(text(program.as_os_str().as_bytes())?);
    args.push(text(RUN.as_bytes())?);
    let (said, says) = io::pipe()?;
    let mut actions = PosixSpawnFileActions::init()?;
    actions.add_dup2(says.as_raw_fd(), io::stdout().as_raw_fd())?;
    let pid = posix_spawnp(&args[0], &actions, &attributes, &args, &env)?;
    Ok((pid, said))
}

/// Closes what the caller left open. The holder would keep it for as long as
/// the session lives, such as the lock of an app that wants to start again.
fn close_inherited() {
    let Ok(open) = std::fs::read_dir("/dev/fd") else {
        return;
    };
    let open: Vec<i32> = open
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|&fd| fd > 2)
        .collect();
    // The folder's own is among them and closed by now.
    for fd in open {
        let _ = nix::unistd::close(fd);
    }
}

fn answer(launched: &Launched) {
    say(&launched.encode());
}

fn say(bytes: &[u8]) {
    // Nobody reads it when the app has gone. The holder then ends by itself.
    let mut out = io::stdout().lock();
    let _ = out.write_all(bytes).and_then(|()| out.flush());
}

/// Holds one session until it is over.
pub(crate) fn run() -> ExitCode {
    say(&[HERE]);
    match prepare() {
        Ok((launch, place, signals, record, core)) => {
            answer(&Launched::Ready {
                pid: std::process::id(),
                socket: place.files.socket().as_os_str().as_bytes().to_vec(),
            });
            // The app waits for the end of these, and a closed terminal
            // would fail every write.
            if leave_streams().is_err() {
                place.files.remove(place.lock, false);
                return ExitCode::FAILURE;
            }
            let files = place.files.clone();
            hold(&files, || {
                server::run(launch, place, signals, record, core, Waits::default());
            })
        }
        Err(reason) => {
            answer(&Launched::Refused(reason));
            ExitCode::FAILURE
        }
    }
}

/// Runs a holder to its end.
fn hold(files: &Files, held: impl FnOnce()) -> ExitCode {
    note_faults();
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(held)).is_ok() {
        return ExitCode::SUCCESS;
    }
    // The program ended with its terminal. Say where this failed.
    if let Some(mut record) = files.known().record() {
        record.fault = last_fault();
        let _ = files.write_record(&record);
    }
    ExitCode::FAILURE
}

/// Goes on as the holder of a session after the release before this one
/// became it.
pub(crate) fn resume() -> ExitCode {
    protect();
    // Without these there is nothing to go on with. The terminal closes with
    // this process, and the record tells the app that the session was lost.
    let Ok(mut hands) = upgrade::receive() else {
        return ExitCode::FAILURE;
    };
    let _ = leave_streams();
    let Some(session) = hands.core.session() else {
        return ExitCode::FAILURE;
    };
    let files = Files::new(&session.folder, session.id);
    hold(&files.clone(), || {
        let parts = hands.parts();
        if let Err(error) = server::go_on(hands, session, files.clone(), parts) {
            // Its text names no secret and nothing the terminal showed.
            if let Some(mut record) = files.known().record() {
                record.fault = Some(format!("after an update: {error}"));
                let _ = files.write_record(&record);
            }
        }
    })
}

static FAULT: Mutex<Option<String>> = Mutex::new(None);

/// Keeps the place of a panic. Its message may quote what the terminal shows.
fn note_faults() {
    std::panic::set_hook(Box::new(|panic| {
        let place = panic.location().map(ToString::to_string);
        *FAULT.lock().unwrap_or_else(PoisonError::into_inner) = place;
    }));
}

pub(super) fn last_fault() -> Option<String> {
    FAULT.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

type Prepared = (Launch, place::Place, Signals, Record, u64);

fn prepare() -> Result<Prepared, String> {
    let failed = |what: &'static str| move |error: io::Error| format!("{what}: {error}");
    nix::unistd::setsid().map_err(|error| format!("a new session: {error}"))?;
    let core = core_limit();
    protect();
    let launch = read_launch().ok_or("the launch could not be read")?;
    // A mounted folder must not stay busy because of this process.
    std::env::set_current_dir("/").map_err(failed("the root folder"))?;
    let signals = Signals::new().map_err(failed("signals"))?;
    let folder = if launch.folder.is_empty() {
        own_folder().ok_or("HOME is not set")?
    } else {
        PathBuf::from(std::ffi::OsStr::from_bytes(&launch.folder))
    };
    let place = place::claim(&folder, launch.session).map_err(|refusal| refusal.to_string())?;
    let record = Record {
        holder: std::process::id(),
        pid: None,
        holder_start: sys::noted_start(std::process::id()),
        pid_start: None,
        started: place::now_ms(),
        boot: place::boot(),
        version: env!("CARGO_PKG_VERSION").into(),
        full_access: launch.full_access,
        exit: None,
        stopped: false,
        fault: None,
        lost: None,
    };
    Ok((launch, place, signals, record, core))
}

/// The folder a holder uses unless it is told another.
pub(super) fn own_folder() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|home| Path::new(home).is_absolute())?;
    Some(place::default_folder(Path::new(&home)))
}

fn read_launch() -> Option<Launch> {
    let mut input = io::stdin().lock();
    let mut len = [0; 4];
    input.read_exact(&mut len).ok()?;
    let len = usize::try_from(u32::from_be_bytes(len)).ok()?;
    if len > Launch::MAX {
        return None;
    }
    let mut bytes = vec![0; len];
    input.read_exact(&mut bytes).ok()?;
    let launch = Launch::decode(&bytes).ok();
    // It held the secret and the program's environment.
    bytes.fill(0);
    std::hint::black_box(&bytes);
    launch
}

/// Keeps what the terminal showed out of core files and other processes.
pub(super) fn protect() {
    // Best effort: a system that refuses this still runs the session.
    if let Ok((_, hard)) = getrlimit(Resource::RLIMIT_CORE) {
        let _ = setrlimit(Resource::RLIMIT_CORE, 0, hard);
    }
    #[cfg(target_os = "linux")]
    {
        let _ = nix::sys::prctl::set_dumpable(false);
        // Processes the program leaves behind come to the holder, so they
        // are collected also where init does not do it.
        let _ = nix::sys::prctl::set_child_subreaper(true);
    }
}

/// The caller's limit for core files, for the program.
fn core_limit() -> u64 {
    getrlimit(Resource::RLIMIT_CORE).map_or(0, |(soft, _)| soft)
}

pub(super) fn set_core_limit(soft: u64) {
    if let Ok((_, hard)) = getrlimit(Resource::RLIMIT_CORE) {
        let _ = setrlimit(Resource::RLIMIT_CORE, soft.min(hard), hard);
    }
}

pub(super) fn leave_streams() -> io::Result<()> {
    let null = File::options().read(true).write(true).open("/dev/null")?;
    nix::unistd::dup2_stdin(&null)?;
    nix::unistd::dup2_stdout(&null)?;
    nix::unistd::dup2_stderr(&null)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    fn heard(script: &str, patience: u16) -> io::Result<Vec<u8>> {
        let mut child = Command::new("sh")
            .args(["-c", script])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = Pid::from_raw(child.id().cast_signed());
        let said = child.stdout.take().unwrap();
        let heard = hear(pid, said, Some(patience));
        // Fails if it was collected already.
        let _ = child.wait();
        heard
    }

    #[test]
    fn another_holder_may_start_only_if_none_came_to_read_the_launch() {
        // A manager that hangs, and one that cannot be reached.
        assert!(heard("exec sleep 1000", 200).is_err());
        assert!(heard("exit 1", MANAGER).is_err());
        // A holder that came takes as long as it needs.
        let slow = r"printf '\001'; sleep 2; printf word";
        assert_eq!(heard(slow, 1000).unwrap(), b"word");
        // One that came and ended had the launch.
        let refused = heard(r"printf '\001'", MANAGER).unwrap();
        assert!(matches!(
            Launched::decode(&refused[4..]),
            Ok(Launched::Refused(_))
        ));
    }
}
