// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a program starts with when its launch leaves that to the account, as
//! on a host the app reached over SSH: the login shell, the home folder and
//! the environment of the sign-in that started the holder.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};

use tauminus_domain::hold::Launch;

/// What belongs to the sign-in and not to the session, which outlives it: the
/// agent's socket goes away with it, and the addresses are of a connection
/// that is over.
const OF_THE_SIGN_IN: [&str; 7] = [
    "SSH_AUTH_SOCK",
    "SSH_CLIENT",
    "SSH_CONNECTION",
    "SSH_TTY",
    "SSH_ORIGINAL_COMMAND",
    "SSH_USER_AUTH",
    "XDG_SESSION_ID",
];
/// What the shell that ran the helper made up.
const OF_ITS_SHELL: [&str; 4] = ["OLDPWD", "PWD", "SHLVL", "_"];

/// A program ready to start.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Ready<'a> {
    pub(super) argv: Cow<'a, [Vec<u8>]>,
    /// Its `argv[0]`.
    pub(super) name: Cow<'a, [u8]>,
    pub(super) cwd: Cow<'a, [u8]>,
    pub(super) env: BTreeMap<OsString, OsString>,
}

/// Completes `launch` from `own`, this process's environment.
pub(super) fn ready(
    launch: &Launch,
    own: impl IntoIterator<Item = (OsString, OsString)>,
) -> Ready<'_> {
    let mut env = BTreeMap::new();
    if launch.account {
        let kept = own.into_iter().filter(|(name, _)| {
            !(OF_THE_SIGN_IN.iter().chain(&OF_ITS_SHELL)).any(|dropped| name == dropped)
        });
        env.extend(kept);
        let user = nix::unistd::User::from_uid(nix::unistd::getuid());
        // A static helper reads the local list of accounts only, so what the
        // sign-in said goes first.
        if let Ok(Some(user)) = user {
            env.entry("SHELL".into())
                .or_insert_with(|| user.shell.into());
            env.entry("HOME".into()).or_insert_with(|| user.dir.into());
            env.entry("USER".into())
                .or_insert_with(|| user.name.clone().into());
            env.entry("LOGNAME".into()).or_insert(user.name.into());
        }
    }
    let of = |name: &str, fallback: &str| {
        let value = env.get(std::ffi::OsStr::new(name));
        let value = value.filter(|value| value.as_bytes().starts_with(b"/"));
        value.map_or(fallback.into(), |value| value.as_bytes().to_vec())
    };
    let argv = if launch.argv.is_empty() {
        Cow::Owned(vec![of("SHELL", "/bin/sh")])
    } else {
        Cow::Borrowed(&launch.argv[..])
    };
    let name = match &launch.arg0 {
        Some(name) => Cow::Borrowed(&name[..]),
        // A shell whose name begins with a dash is a login shell.
        None if launch.argv.is_empty() => {
            let file = argv[0].rsplit(|&byte| byte == b'/').next();
            Cow::Owned([b"-", file.unwrap_or_default()].concat())
        }
        None => Cow::Owned(argv[0].clone()),
    };
    let cwd = if launch.cwd.is_empty() {
        Cow::Owned(of("HOME", "/"))
    } else {
        Cow::Borrowed(&launch.cwd[..])
    };
    let text = |bytes: &[u8]| OsString::from_vec(bytes.to_vec());
    env.extend(
        launch
            .env
            .iter()
            .map(|(name, value)| (text(name), text(value))),
    );
    Ready {
        argv,
        name,
        cwd,
        env,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauminus_domain::TerminalSize;
    use tauminus_domain::hold::{HeldId, Profile, Secret};

    fn launch(argv: &[&str]) -> Launch {
        Launch {
            session: HeldId::from_bytes([1; 16]),
            secret: Secret::from_bytes([2; 32]),
            argv: argv.iter().map(|arg| arg.as_bytes().to_vec()).collect(),
            arg0: None,
            cwd: b"/tmp".to_vec(),
            account: false,
            env: Vec::new(),
            size: TerminalSize::default(),
            folder: Vec::new(),
            profile: Profile::default(),
            full_access: false,
            history: Launch::HISTORY,
            note: Vec::new(),
        }
    }

    fn own() -> Vec<(OsString, OsString)> {
        [
            ("HOME", "/home/me"),
            ("SHELL", "/usr/bin/fish"),
            ("LANG", "en_US.UTF-8"),
            ("SSH_AUTH_SOCK", "/tmp/agent"),
            ("SSH_CONNECTION", "1.2.3.4 5 6.7.8.9 22"),
            ("SHLVL", "1"),
        ]
        .map(|(name, value)| (name.into(), value.into()))
        .into()
    }

    #[test]
    fn a_session_on_a_host_starts_as_a_sign_in_does() {
        let mut launch = launch(&[]);
        launch.account = true;
        launch.cwd.clear();
        launch.env = vec![(b"TERM".to_vec(), b"xterm-256color".to_vec())];
        let ready = ready(&launch, own());
        assert_eq!(*ready.argv, [b"/usr/bin/fish".to_vec()]);
        assert_eq!(*ready.name, *b"-fish");
        assert_eq!(*ready.cwd, *b"/home/me");
        assert_eq!(ready.env[&OsString::from("LANG")], "en_US.UTF-8");
        assert_eq!(ready.env[&OsString::from("TERM")], "xterm-256color");
        assert!(ready.env.contains_key(&OsString::from("USER")));
        for gone in ["SSH_AUTH_SOCK", "SSH_CONNECTION", "SHLVL"] {
            assert!(!ready.env.contains_key(&OsString::from(gone)), "{gone}");
        }
    }

    #[test]
    fn a_launch_that_says_everything_gets_nothing_more() {
        let mut launch = launch(&["/bin/sh", "-c", "true"]);
        launch.env = vec![(b"A".to_vec(), b"b".to_vec())];
        let ready = ready(&launch, own());
        assert_eq!(*ready.argv, launch.argv);
        assert_eq!(*ready.name, *b"/bin/sh");
        assert_eq!(*ready.cwd, launch.cwd);
        assert_eq!(ready.env, [("A".into(), "b".into())].into());
    }
}
