// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `tauminus-guard hold`: one small process that owns one terminal session,
//! so the program keeps running while the app is closed or the network is
//! gone (ADR 0053).

mod account;
mod carry;
mod history;
mod list;
mod model;
mod modes;
mod pace;
mod place;
mod pty;
mod ring;
mod server;
mod signals;
mod start;
mod stay;
mod stream;
#[cfg(test)]
mod testing;
mod upgrade;

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use tauminus_domain::hold::HeldId;

use crate::say;

/// What the helper does for sessions that outlive the app.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Task {
    /// Starts a holder from the launch on standard input.
    Launch,
    /// Is the holder.
    Run,
    /// Tries the state of an older holder.
    Check,
    /// Is the holder, after an older release.
    Resume,
    /// Becomes the program in the terminal.
    Child(Vec<OsString>),
    List(Option<PathBuf>),
    Forget(Option<PathBuf>, HeldId),
    Stop(Option<PathBuf>, HeldId),
    Connect(Option<PathBuf>, HeldId),
}

impl Task {
    /// Whether `mode` is one of these.
    pub(crate) fn knows(mode: &str) -> bool {
        matches!(
            mode,
            pty::CHILD
                | "hold"
                | start::RUN
                | upgrade::CHECK
                | upgrade::RESUME
                | "hold-list"
                | "hold-forget"
                | "hold-stop"
                | "hold-connect"
        )
    }

    /// Parses the arguments after a `mode` this [`knows`](Self::knows).
    pub(crate) fn parse(mode: &str, mut args: impl Iterator<Item = OsString>) -> Option<Self> {
        if mode == pty::CHILD {
            return Some(Self::Child(args.collect()));
        }
        let (mut folder, mut id) = (None, None);
        while let Some(arg) = args.next() {
            if arg == "--folder" && folder.is_none() {
                folder = Some(PathBuf::from(args.next()?));
                if folder.as_ref().is_some_and(|path| !path.is_absolute()) {
                    return None;
                }
            } else if let Some(named) = arg.to_str().and_then(|text| text.parse().ok())
                && id.is_none()
            {
                id = Some(named);
            } else {
                return None;
            }
        }
        match (mode, id) {
            ("hold", None) if folder.is_none() => Some(Self::Launch),
            (start::RUN, None) if folder.is_none() => Some(Self::Run),
            (upgrade::CHECK, None) if folder.is_none() => Some(Self::Check),
            (upgrade::RESUME, None) if folder.is_none() => Some(Self::Resume),
            ("hold-list", None) => Some(Self::List(folder)),
            ("hold-forget", Some(id)) => Some(Self::Forget(folder, id)),
            ("hold-stop", Some(id)) => Some(Self::Stop(folder, id)),
            ("hold-connect", Some(id)) => Some(Self::Connect(folder, id)),
            _ => None,
        }
    }

    pub(crate) fn run(self) -> ExitCode {
        let within = |folder: Option<PathBuf>, task: &dyn Fn(PathBuf) -> io::Result<()>| {
            let Some(folder) = folder.or_else(start::own_folder) else {
                say(io::stderr(), format_args!("hold-failed: HOME is not set"));
                return ExitCode::FAILURE;
            };
            let named = folder.display().to_string();
            match task(folder) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    say(io::stderr(), format_args!("hold-failed: {named}: {error}"));
                    ExitCode::FAILURE
                }
            }
        };
        match self {
            Self::Launch => start::launch(),
            Self::Run => start::run(),
            Self::Check => upgrade::checker(),
            Self::Resume => start::resume(),
            Self::Child(args) => pty::child(&args),
            Self::List(folder) => within(folder, &|folder| list::list(&folder)),
            Self::Forget(folder, id) => within(folder, &|folder| list::drop_record(&folder, id)),
            Self::Stop(folder, id) => within(folder, &|folder| list::stop(&folder, id)),
            Self::Connect(folder, id) => within(folder, &|folder| list::connect(&folder, id)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_take_only_their_arguments() {
        let parse = |list: &[&str]| {
            assert!(Task::knows(list[0]), "{list:?}");
            Task::parse(list[0], list[1..].iter().map(OsString::from))
        };
        let id = "00112233445566778899aabbccddeeff";
        let held: HeldId = id.parse().unwrap();
        assert_eq!(parse(&["hold"]), Some(Task::Launch));
        assert_eq!(parse(&["hold-run"]), Some(Task::Run));
        assert_eq!(parse(&["hold-list"]), Some(Task::List(None)));
        assert_eq!(
            parse(&["hold-forget", "--folder", "/a", id]),
            Some(Task::Forget(Some("/a".into()), held))
        );
        assert_eq!(
            parse(&["hold-connect", id]),
            Some(Task::Connect(None, held))
        );
        for bad in [
            &["hold", id][..],
            &["hold", "--folder", "/a"],
            &["hold-run", "x"],
            &["hold-list", id],
            &["hold-list", "--folder"],
            &["hold-list", "--folder", "a"],
            &["hold-list", "--folder", "/a", "--folder", "/b"],
            &["hold-forget"],
            &["hold-forget", "../../x"],
            &["hold-connect", id, id],
        ] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
        assert!(!Task::knows("holder") && !Task::knows("status"));
    }
}
