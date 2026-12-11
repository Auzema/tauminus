// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `tauminus-guard`: the helper that guards agent tool calls on a host
//! (ADR 0045), and writes and streams the hook journal of agent status
//! (ADR 0037).
//!
//! - `broker --socket <path>`: started by the desktop over SSH, holds the
//!   policy snapshot and answers checks on a Unix socket.
//! - `check --socket <path> --spool <path> [--probe]`: what a pre-tool hook
//!   runs. Exit 0 allows and prints nothing; exit 2 denies and prints
//!   `<code>: <sentence>` on stderr.
//! - `codex --socket P --spool P --codex P [-- ARGS]`: mediates the
//!   guarded Codex session through its app server.
//! - `status`: what the status hook runs on each agent event. It appends one
//!   line to the journal, always exits 0 and prints nothing.
//! - `journal [--generation <n> --offset <n>]`: started by the desktop over
//!   SSH, streams the journal from the stored position and follows it.
//! - `version`: prints the helper version and the protocol number.
//! - `worker-processes PID...`: observes up to 64 Linux worker PIDs for quota recovery.
//! - An authorized Linux agent uses the installed `tauminus worker <agent> [mode]`
//!   and `tauminus worktree <name> <setup|skip-setup>` commands.
//!
//! No mode prints a caller's command, working directory or frame.

#[cfg(unix)]
mod broker;
#[cfg(unix)]
mod check;
#[cfg(any(unix, windows))]
mod codex;
#[cfg(all(unix, feature = "fuzzing"))]
pub mod fuzz;
#[cfg(unix)]
mod journal;
#[cfg_attr(
    not(unix),
    allow(
        dead_code,
        reason = "off Unix the helper only denies; the rest of the reasons are unused"
    )
)]
mod reason;
#[cfg(target_os = "linux")]
mod run_receiver;
#[cfg(unix)]
mod spool;
#[cfg(unix)]
mod status;
#[cfg(unix)]
mod sys;
#[cfg(unix)]
mod tail;
#[cfg(all(test, unix))]
mod testdir;
#[cfg(windows)]
pub mod windows_image;
#[cfg(unix)]
mod wire;

use std::ffi::OsString;
use std::fmt;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use tauminus_domain::agent_journal::Position;

/// Exit code of a denied check, which hooks read as "block".
const DENY: u8 = 2;
/// Exit code of a usage error.
const USAGE: u8 = 64;

#[derive(Debug, PartialEq, Eq)]
enum Mode {
    Broker {
        socket: PathBuf,
    },
    Check {
        socket: PathBuf,
        spool: PathBuf,
        probe: bool,
    },
    Codex {
        socket: PathBuf,
        spool: PathBuf,
        executable: PathBuf,
        args: Vec<OsString>,
    },
    SupervisedCodex {
        executable: PathBuf,
        args: Vec<OsString>,
    },
    #[cfg(target_os = "linux")]
    RunParent {
        commitment: String,
        executable: PathBuf,
        args: Vec<OsString>,
    },
    #[cfg(target_os = "linux")]
    RunReceiver,
    #[cfg(target_os = "linux")]
    RunRequest(Vec<u8>),
    Status,
    /// `from` is the reader's stored position, `None` to read from the start.
    Journal {
        from: Option<Position>,
    },
    Version,
}

/// Parses the arguments after the program name. Every flag is required at
/// most once; anything unknown is an error.
fn parse(args: impl IntoIterator<Item = OsString>) -> Option<Mode> {
    let mut args = args.into_iter();
    let mode = args.next()?;
    #[cfg(target_os = "linux")]
    match mode.to_str()? {
        "run-parent" => {
            let commitment = args.next()?.into_string().ok()?;
            if args.next()? != "--" {
                return None;
            }
            let executable = PathBuf::from(args.next()?);
            return Some(Mode::RunParent {
                commitment,
                executable,
                args: args.collect(),
            });
        }
        "run-receiver" => return args.next().is_none().then_some(Mode::RunReceiver),
        "worker" | "worktree" => {
            let mut packet = mode.into_string().ok()?;
            for word in args {
                let word = word.to_str()?;
                if word.is_empty()
                    || word.bytes().any(|b| b.is_ascii_whitespace())
                    || packet.len().saturating_add(word.len())
                        >= tauminus_domain::agent_orchestration::request::MAX_RUN_REQUEST
                {
                    return None;
                }
                packet.push(' ');
                packet.push_str(word);
            }
            tauminus_domain::agent_orchestration::request::RunOperation::parse(packet.as_bytes())?;
            return Some(Mode::RunRequest(packet.into_bytes()));
        }
        _ => {}
    }
    let mut socket = None;
    let mut spool = None;
    let mut executable = None;
    let mut codex_args = Vec::new();
    let mut probe = false;
    let mut generation = None;
    let mut offset = None;
    while let Some(flag) = args.next() {
        match flag.to_str()? {
            "--socket" if socket.is_none() => socket = Some(PathBuf::from(args.next()?)),
            "--spool" if spool.is_none() => spool = Some(PathBuf::from(args.next()?)),
            "--codex"
                if (mode == "codex" || mode == "codex-supervised") && executable.is_none() =>
            {
                executable = Some(PathBuf::from(args.next()?));
            }
            "--" if mode == "codex" || mode == "codex-supervised" => {
                codex_args.extend(args);
                break;
            }
            "--probe" if !probe => probe = true,
            "--generation" if generation.is_none() => generation = Some(number(&args.next()?)?),
            "--offset" if offset.is_none() => offset = Some(number(&args.next()?)?),
            _ => return None,
        }
    }
    let position = generation.is_some() || offset.is_some();
    let guard_flags = socket.is_some() || spool.is_some() || probe;
    match mode.to_str()? {
        "codex" if !probe && !position => Some(Mode::Codex {
            socket: socket?,
            spool: spool?,
            executable: executable?,
            args: codex_args,
        }),
        "codex-supervised" if !guard_flags && !position => Some(Mode::SupervisedCodex {
            executable: executable?,
            args: codex_args,
        }),
        "broker" if spool.is_none() && !probe && !position => {
            Some(Mode::Broker { socket: socket? })
        }
        "check" if !position => Some(Mode::Check {
            socket: socket?,
            spool: spool?,
            probe,
        }),
        "status" if !guard_flags && !position => Some(Mode::Status),
        "journal" if !guard_flags => Some(Mode::Journal {
            from: match (generation, offset) {
                (Some(generation), Some(offset)) => Some(Position { generation, offset }),
                (None, None) => None,
                _ => return None,
            },
        }),
        "version" if !guard_flags && !position => Some(Mode::Version),
        _ => None,
    }
}

/// A decimal `u64` with no sign or space.
fn number(text: &std::ffi::OsStr) -> Option<u64> {
    let text = text.to_str()?;
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Writes one line and ignores a failed write. A hook runner that closed
/// stderr or stdout must not turn a deny into a panic: `eprintln!` panics
/// on a failed write, and a second panic in the hook aborts.
fn say(mut out: impl Write, line: fmt::Arguments<'_>) {
    let _ = writeln!(out, "{line}");
}

/// Binary entry point for `tauminus-guard`.
pub fn main_entry() -> ExitCode {
    // A panic message may quote a value; print a fixed line instead. In
    // `check` a panic exits non-zero, which the hook reads as a deny.
    std::panic::set_hook(Box::new(|_| {
        say(
            io::stderr(),
            format_args!("check-failed: the guard helper stopped on an internal error"),
        );
    }));
    let Some(mode) = parse(std::env::args_os().skip(1)) else {
        say(
            io::stderr(),
            format_args!(
                "usage: tauminus-guard <broker --socket P | check --socket P --spool P [--probe] | codex --socket P --spool P --codex P [-- ARGS] | codex-supervised --codex P [-- ARGS] | status | journal [--generation N --offset N] | version>"
            ),
        );
        return ExitCode::from(USAGE);
    };
    run(mode)
}

#[cfg(unix)]
fn codex_exit(result: Result<ExitCode, reason::Reason>) -> ExitCode {
    result.unwrap_or_else(|reason| {
        say(
            io::stderr(),
            format_args!("{}: {}", reason.id(), reason.sentence()),
        );
        ExitCode::from(DENY)
    })
}

#[cfg(target_os = "linux")]
fn run_exit(success: bool) -> ExitCode {
    if success {
        ExitCode::SUCCESS
    } else {
        say(
            io::stderr(),
            format_args!("The run channel is unavailable or the request was refused."),
        );
        ExitCode::from(DENY)
    }
}

#[cfg(unix)]
fn run(mode: Mode) -> ExitCode {
    match mode {
        #[cfg(target_os = "linux")]
        Mode::RunParent { commitment, executable, args } => run_exit(run_receiver::parent(&commitment, &executable, &args).is_ok()),
        #[cfg(target_os = "linux")]
        Mode::RunReceiver => run_exit(run_receiver::receiver().is_ok()),
        #[cfg(target_os = "linux")]
        Mode::RunRequest(packet) => run_receiver::request_exit(&packet),
        Mode::Version => {
            say(
                io::stdout(),
                format_args!(
                    "tauminus-guard {} protocol {}",
                    env!("CARGO_PKG_VERSION"),
                    wire::PROTOCOL
                ),
            );
            ExitCode::SUCCESS
        }
        Mode::Broker { socket } => {
            let code = broker::run(&socket);
            ExitCode::from(u8::try_from(code).unwrap_or(1))
        }
        Mode::Codex {
            socket,
            spool,
            executable,
            args,
        } => codex_exit(codex::run(socket, spool, &executable, &args, check_env())),
        Mode::SupervisedCodex { executable, args } => {
            codex::supervised(&executable, &args).unwrap_or_else(|reason| {
                say(io::stderr(), format_args!("Cannot verify supervised Codex startup ({}). Check the Codex and helper versions and the host's approval requirements.", reason.id()));
                ExitCode::from(DENY)
            })
        }
        Mode::Check {
            socket,
            spool,
            probe,
        } => {
            let args = check::Args {
                socket,
                spool,
                probe,
                revision: None,
            };
            match check::run(&args, io::stdin(), &check_env()) {
                check::Outcome::Allow | check::Outcome::AllowAt(_) => ExitCode::SUCCESS,
                check::Outcome::Deny(reason) => {
                    say(
                        io::stderr(),
                        format_args!("{}: {}", reason.id(), reason.sentence()),
                    );
                    ExitCode::from(DENY)
                }
            }
        }
        Mode::Status => {
            let env = status::Env {
                agent: std::env::var_os("TAUMINUS_AGENT").and_then(|v| v.into_string().ok()),
                session: std::env::var_os("TAUMINUS_SESSION").and_then(|v| v.into_string().ok()),
                home: std::env::var_os("HOME").map(PathBuf::from),
            };
            // The hook never blocks or decides anything: exit 0, silent.
            let _ = status::run(&env, io::stdin().lock(), sys::euid(), journal::now_ms);
            ExitCode::SUCCESS
        }
        Mode::Journal { from } => run_journal(from),
    }
}

#[cfg(unix)]
fn check_env() -> check::Env {
    check::Env {
        agent: std::env::var_os("TAUMINUS_AGENT").and_then(|v| v.into_string().ok()),
        session: match std::env::var_os("TAUMINUS_SESSION").map(OsString::into_string) {
            None => check::Session::Unset,
            Some(Ok(text)) => check::Session::Set(text),
            Some(Err(_)) => check::Session::NotText,
        },
    }
}

/// Streams the journal until the desktop closes the channel: stdin reaches
/// its end, or stdout fails.
#[cfg(unix)]
fn run_journal(from: Option<Position>) -> ExitCode {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        say(
            io::stderr(),
            format_args!("journal-refused: HOME is not set"),
        );
        return ExitCode::from(1);
    };
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = Arc::clone(&stop);
    std::thread::spawn(move || {
        // The desktop sends nothing; the end of stdin is the channel closing.
        let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
        watcher.store(true, Ordering::Relaxed);
    });
    let journal = journal::Journal::new(&home, sys::euid());
    let mut out = io::BufWriter::new(io::stdout().lock());
    match tail::run(&journal, from, &mut out, &stop) {
        Ok(()) | Err(tail::Ended::Closed) => ExitCode::SUCCESS,
        Err(tail::Ended::Busy) => {
            say(
                io::stderr(),
                format_args!("journal-busy: the journal lock stayed held; try again"),
            );
            ExitCode::from(1)
        }
        Err(tail::Ended::Refused(refused)) => {
            say(io::stderr(), format_args!("journal-refused: {refused}"));
            ExitCode::from(1)
        }
    }
}

/// Windows also supports local supervised Codex. Guarded modes require Unix.
#[cfg(not(unix))]
#[cfg_attr(
    not(windows),
    expect(
        clippy::needless_pass_by_value,
        reason = "the platform implementations share this signature"
    )
)]
fn run(mode: Mode) -> ExitCode {
    match mode {
        Mode::Version => {
            say(
                io::stdout(),
                format_args!(
                    "tauminus-guard {} protocol {}",
                    env!("CARGO_PKG_VERSION"),
                    tauminus_domain::agent_journal::HELPER_PROTOCOL
                ),
            );
            ExitCode::SUCCESS
        }
        #[cfg(windows)]
        Mode::SupervisedCodex { executable, args } => {
            codex::supervised(&executable, &args).unwrap_or_else(|reason| {
                say(io::stderr(), format_args!("Cannot verify supervised Codex startup ({}). Check the Codex and helper versions and the host's approval requirements.", reason.id()));
                ExitCode::from(DENY)
            })
        }
        #[cfg(not(windows))]
        Mode::SupervisedCodex { .. } => ExitCode::from(1),
        Mode::Broker { .. } | Mode::Journal { .. } | Mode::Codex { .. } => {
            say(io::stderr(), format_args!("platform-unsupported: the guarded helper runs on Linux and macOS"));
            ExitCode::from(1)
        }
        // The status hook never fails a CLI, also where it cannot write.
        Mode::Status => ExitCode::SUCCESS,
        Mode::Check { .. } => {
            let reason = reason::Reason::CheckFailed;
            say(
                io::stderr(),
                format_args!("{}: {}", reason.id(), reason.sentence()),
            );
            ExitCode::from(DENY)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Option<Mode> {
        parse(list.iter().map(OsString::from))
    }

    #[test]
    fn a_guard_panic_keeps_its_payload_out_of_the_process_output() {
        const CHILD: &str = "TAUMINUS_TEST_PANIC_RECEIVER";
        const MARKER: &str = "fixture-228-guard-panic";
        if std::env::var_os(CHILD).is_some() {
            // The test arguments select usage. main_entry still installs the real hook.
            assert_eq!(main_entry(), ExitCode::from(USAGE));
            assert!(std::panic::catch_unwind(|| panic!("{MARKER}")).is_err());
            return;
        }
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::a_guard_panic_keeps_its_payload_out_of_the_process_output",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(child.status.success());
        let stderr = std::str::from_utf8(&child.stderr).unwrap();
        assert!(
            stderr
                .lines()
                .any(|l| l == "check-failed: the guard helper stopped on an internal error")
        );
        for output in [&child.stdout, &child.stderr] {
            assert!(
                !output
                    .windows(MARKER.len())
                    .any(|part| part == MARKER.as_bytes())
            );
        }
    }

    #[test]
    fn modes_parse_with_their_flags_only() {
        assert_eq!(args(&["version"]), Some(Mode::Version));
        assert_eq!(
            args(&["broker", "--socket", "/s"]),
            Some(Mode::Broker {
                socket: "/s".into()
            })
        );
        assert_eq!(
            args(&["check", "--spool", "/p", "--socket", "/s", "--probe"]),
            Some(Mode::Check {
                socket: "/s".into(),
                spool: "/p".into(),
                probe: true
            })
        );
        assert_eq!(
            args(&[
                "codex-supervised",
                "--codex",
                "/bin/codex",
                "--",
                "resume",
                "fixture"
            ]),
            Some(Mode::SupervisedCodex {
                executable: "/bin/codex".into(),
                args: vec!["resume".into(), "fixture".into()],
            })
        );
        assert!(
            args(&[
                "codex-supervised",
                "--socket",
                "/broker",
                "--codex",
                "/bin/codex"
            ])
            .is_none()
        );
        assert!(args(&["codex", "--codex", "/bin/codex"]).is_none());
        assert_eq!(args(&["status"]), Some(Mode::Status));
        assert_eq!(args(&["journal"]), Some(Mode::Journal { from: None }));
        assert_eq!(
            args(&["journal", "--offset", "120", "--generation", "3"]),
            Some(Mode::Journal {
                from: Some(Position {
                    generation: 3,
                    offset: 120
                })
            })
        );
        for bad in [
            &[][..],
            &["status", "--socket", "/s"],
            &["status", "--generation", "1", "--offset", "0"],
            &["journal", "--generation", "1"],
            &["journal", "--offset", "1"],
            &["journal", "--generation", "-1", "--offset", "0"],
            &["journal", "--generation", "+1", "--offset", "0"],
            &["journal", "--generation", "1", "--offset", "x"],
            &["journal", "--socket", "/s"],
            &["check", "--socket", "/s", "--spool", "/p", "--offset", "1"],
            &["broker"],
            &["broker", "--socket"],
            &["broker", "--socket", "/s", "--socket", "/t"],
            &["broker", "--socket", "/s", "--probe"],
            &["check", "--socket", "/s"],
            &[
                "check", "--socket", "/s", "--spool", "/p", "--probe", "--probe",
            ],
            &["check", "--socket", "/s", "--spool", "/p", "-x"],
            &["version", "--socket", "/s"],
            &["other"],
        ] {
            assert_eq!(args(bad), None, "{bad:?}");
        }
    }
}
