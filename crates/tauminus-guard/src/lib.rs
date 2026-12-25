// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `tauminus-guard`: the helper the desktop installs on a host (ADR 0045).
//! It writes and streams the hook journal of agent status (ADR 0037),
//! supervises Codex sessions and carries the agent's run requests.
//!
//! - `codex-supervised --codex P [-- ARGS]`: runs Codex behind a private app
//!   server that releases only human approvals on a verified read-only thread.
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

#[cfg(any(unix, windows))]
mod codex;
#[cfg(unix)]
mod hold;
#[cfg(unix)]
mod journal;
#[cfg(target_os = "linux")]
mod run_receiver;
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

use std::ffi::OsString;
use std::fmt;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use tauminus_domain::agent_journal::{HELPER_PROTOCOL, Position};

/// Exit code of a refused supervised start or run request.
const DENY: u8 = 2;
/// Exit code of a usage error.
const USAGE: u8 = 64;

#[derive(Debug, PartialEq, Eq)]
enum Mode {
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
    #[cfg(unix)]
    Hold(hold::Task),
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
    #[cfg(unix)]
    if hold::Task::knows(mode.to_str()?) {
        return hold::Task::parse(mode.to_str()?, args).map(Mode::Hold);
    }
    let codex = mode == "codex-supervised";
    let mut executable = None;
    let mut codex_args = Vec::new();
    let mut generation = None;
    let mut offset = None;
    while let Some(flag) = args.next() {
        match flag.to_str()? {
            "--codex" if codex && executable.is_none() => {
                executable = Some(PathBuf::from(args.next()?));
            }
            "--" if codex => {
                codex_args.extend(args);
                break;
            }
            "--generation" if generation.is_none() => generation = Some(number(&args.next()?)?),
            "--offset" if offset.is_none() => offset = Some(number(&args.next()?)?),
            _ => return None,
        }
    }
    let position = generation.is_some() || offset.is_some();
    match mode.to_str()? {
        "codex-supervised" if !position => Some(Mode::SupervisedCodex {
            executable: executable?,
            args: codex_args,
        }),
        "status" if !position => Some(Mode::Status),
        "journal" => Some(Mode::Journal {
            from: match (generation, offset) {
                (Some(generation), Some(offset)) => Some(Position { generation, offset }),
                (None, None) => None,
                _ => return None,
            },
        }),
        "version" if !position => Some(Mode::Version),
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
    // A panic message may quote a value; print a fixed line instead.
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
                "usage: tauminus-guard <codex-supervised --codex P [-- ARGS] | status | journal [--generation N --offset N] | hold | hold-list [--folder P] | hold-forget [--folder P] ID | hold-stop [--folder P] ID | hold-connect [--folder P] ID | version>"
            ),
        );
        return ExitCode::from(USAGE);
    };
    run(mode)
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

#[cfg(any(unix, windows))]
fn run_supervised(executable: &std::path::Path, args: &[OsString]) -> ExitCode {
    codex::supervised(executable, args).unwrap_or_else(|reason| {
        say(io::stderr(), format_args!("{reason}"));
        ExitCode::from(DENY)
    })
}

#[cfg(unix)]
fn run(mode: Mode) -> ExitCode {
    match mode {
        #[cfg(target_os = "linux")]
        Mode::RunParent {
            commitment,
            executable,
            args,
        } => run_exit(run_receiver::parent(&commitment, &executable, &args).is_ok()),
        #[cfg(target_os = "linux")]
        Mode::RunReceiver => run_exit(run_receiver::receiver().is_ok()),
        #[cfg(target_os = "linux")]
        Mode::RunRequest(packet) => run_receiver::request_exit(&packet),
        Mode::Hold(task) => task.run(),
        Mode::Version => {
            say(
                io::stdout(),
                format_args!(
                    "tauminus-guard {} protocol {HELPER_PROTOCOL}",
                    env!("CARGO_PKG_VERSION"),
                ),
            );
            ExitCode::SUCCESS
        }
        Mode::SupervisedCodex { executable, args } => run_supervised(&executable, &args),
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

/// Windows also supports local supervised Codex.
#[cfg(not(unix))]
#[cfg_attr(
    not(windows),
    expect(
        clippy::needless_pass_by_value,
        reason = "platform implementations share this signature"
    )
)]
fn run(mode: Mode) -> ExitCode {
    match mode {
        Mode::Version => {
            say(
                io::stdout(),
                format_args!(
                    "tauminus-guard {} protocol {HELPER_PROTOCOL}",
                    env!("CARGO_PKG_VERSION"),
                ),
            );
            ExitCode::SUCCESS
        }
        #[cfg(windows)]
        Mode::SupervisedCodex { executable, args } => run_supervised(&executable, &args),
        #[cfg(not(windows))]
        Mode::SupervisedCodex { .. } => {
            say(
                io::stderr(),
                format_args!(
                    "platform-unsupported: supervised Codex requires Linux, macOS or Windows"
                ),
            );
            ExitCode::from(1)
        }
        Mode::Journal { .. } => {
            say(
                io::stderr(),
                format_args!("platform-unsupported: the journal requires Linux or macOS"),
            );
            ExitCode::from(1)
        }
        // The status hook never fails a CLI, also where it cannot write.
        Mode::Status => ExitCode::SUCCESS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Option<Mode> {
        parse(list.iter().map(OsString::from))
    }

    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "the test runs its own binary as a child process and waits on it"
    )]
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
        assert!(args(&["codex-supervised", "--probe", "--codex", "/bin/codex"]).is_none());
        assert!(args(&["codex-supervised"]).is_none());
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
            &["journal", "--codex", "/bin/codex"],
            &["status", "--", "x"],
            &["version", "--socket", "/s"],
            &["version", "--probe"],
            // The guard modes left the helper with the prod guard (#815).
            &["broker", "--socket", "/s"],
            &["check", "--socket", "/s", "--spool", "/p"],
            &["codex", "--codex", "/bin/codex"],
            &["other"],
        ] {
            assert_eq!(args(bad), None, "{bad:?}");
        }
    }
}
