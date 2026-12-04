// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The commands of an install: fixed words, chosen by the package manager, with the manager's
//! own path as the only host-derived word. The words are the plan. What the dialog shows and
//! what runs are made from the same list by [`display`] and [`request`], and the digest the
//! claim compares is taken over that list.

use crate::ports::ExecRequest;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::time::Duration;
use tauminus_domain::host_install::PackageManager;

/// What a step is for. A failure of a `SudoCheck` step is the missing-permission case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StepRole {
    SudoCheck,
    Install,
}

/// One command of a plan: the words that run, in order. No shell reads them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Step {
    pub(super) words: Vec<String>,
    pub(super) role: StepRole,
}

/// The fixed script of every step: stderr joins the output so the log shows the manager's
/// own messages, then the words run as they are, with no shell between. One line, no host text.
pub(super) const STEP_SCRIPT: &str = r#"exec 2>&1; echo "tauminus-pid $$"; exec "$@""#;

/// The fixed script a step of `role` runs. A writing step looks for a manual tmux first, in the
/// same remote action ([`super::facts::guarded_step_script`]).
pub(super) fn step_script(role: StepRole) -> String {
    match role {
        StepRole::SudoCheck => STEP_SCRIPT.to_owned(),
        StepRole::Install => super::facts::guarded_step_script(),
    }
}

/// `env` and `sudo` are named by absolute path: a bare word would be looked up through PATH, which
/// a user who can write an early directory controls.
const ENV: &str = "/usr/bin/env";
/// `needrestart` on Debian and Ubuntu restarts services after an install; these two make it list
/// what it would restart and take no action, so the run changes tmux and its dependencies only.
const NEEDRESTART_LIST: &str = "NEEDRESTART_MODE=l";
const NEEDRESTART_SUSPEND: &str = "NEEDRESTART_SUSPEND=1";

/// Where sudo is, which is the same place the facts read checked.
fn sudo_program(manager: PackageManager) -> &'static str {
    if manager == PackageManager::Pkg {
        "/usr/local/bin/sudo"
    } else {
        "/usr/bin/sudo"
    }
}

fn words(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| (*p).to_owned()).collect()
}

/// The steps for installing tmux with `manager` found at `program`. With `sudo`, a visible
/// `sudo -n true` comes first and every command is prefixed `sudo -n`, so the missing
/// permission is its own step and never a guess from the manager's text.
pub(super) fn tmux_steps(manager: PackageManager, program: &str, sudo: bool) -> Vec<Step> {
    let commands: Vec<Vec<String>> = match manager {
        PackageManager::Apt => vec![
            words(&[
                ENV,
                "DEBIAN_FRONTEND=noninteractive",
                NEEDRESTART_LIST,
                NEEDRESTART_SUSPEND,
                program,
                "update",
            ]),
            words(&[
                ENV,
                "DEBIAN_FRONTEND=noninteractive",
                NEEDRESTART_LIST,
                NEEDRESTART_SUSPEND,
                program,
                "install",
                "-y",
                "tmux",
            ]),
        ],
        PackageManager::Dnf | PackageManager::Yum => {
            vec![words(&[program, "install", "-y", "tmux"])]
        }
        PackageManager::Zypper => {
            vec![words(&[program, "--non-interactive", "install", "tmux"])]
        }
        PackageManager::Apk => vec![words(&[program, "add", "tmux"])],
        PackageManager::Pacman => {
            vec![words(&[program, "-S", "--noconfirm", "--needed", "tmux"])]
        }
        PackageManager::Pkg => vec![words(&[program, "install", "-y", "tmux"])],
        PackageManager::Port => vec![words(&[program, "install", "tmux"])],
    };
    let mut steps = Vec::new();
    if sudo {
        steps.push(Step {
            words: words(&[sudo_program(manager), "-n", "true"]),
            role: StepRole::SudoCheck,
        });
    }
    for mut command in commands {
        if sudo {
            let mut prefixed = words(&[sudo_program(manager), "-n"]);
            prefixed.append(&mut command);
            command = prefixed;
        }
        steps.push(Step {
            words: command,
            role: StepRole::Install,
        });
    }
    steps
}

/// The command as the dialog shows it: the same quoting the SSH channel applies to the same
/// words.
pub(super) fn display(step: &Step) -> String {
    step.words
        .iter()
        .map(|w| crate::host_access::sh_quote(w))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The request that runs a step. Its tail is [`display`]'s text; the words are not changed.
pub(super) fn request(step: &Step, timeout: Duration) -> ExecRequest {
    let mut argv = vec![
        "sh".to_owned(),
        "-c".to_owned(),
        step_script(step.role),
        "tauminus".to_owned(),
    ];
    argv.extend(step.words.iter().cloned());
    let mut request = ExecRequest::new(argv);
    request.timeout = timeout;
    request.live_only = true;
    request
}

/// SHA-256 of the ordered words, as hex. Words are separated by NUL and steps by a newline,
/// so no two plans share a digest by shifting a boundary.
pub(super) fn digest(steps: &[Step]) -> String {
    let mut hasher = Sha256::new();
    for step in steps {
        for word in &step.words {
            hasher.update(word.as_bytes());
            hasher.update([0]);
        }
        hasher.update(b"\n");
    }
    hasher
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut text, byte| {
            write!(text, "{byte:02x}").expect("formatting a String cannot fail");
            text
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_manager_runs_a_non_interactive_command_with_its_own_path() {
        for manager in PackageManager::ALL {
            for sudo in [false, true] {
                let steps = tmux_steps(manager, "/x/pm", sudo);
                let installs: Vec<_> = steps
                    .iter()
                    .filter(|s| s.role == StepRole::Install)
                    .collect();
                assert!(!installs.is_empty(), "{manager:?}");
                for step in &installs {
                    assert!(step.words.iter().any(|w| w == "/x/pm"), "{:?}", step.words);
                    assert!(
                        matches!(
                            step.words.last().map(String::as_str),
                            Some("tmux" | "update")
                        ),
                        "{:?}",
                        step.words
                    );
                    // Nothing before the manager's own word can read a password or ask.
                    let at = step.words.iter().position(|w| w == "/x/pm").unwrap();
                    for banned in [
                        "-S",
                        "--stdin",
                        "-A",
                        "-i",
                        "--interactive",
                        "su",
                        "sh",
                        "bash",
                    ] {
                        assert!(
                            !step.words[..at].iter().any(|w| w == banned),
                            "{:?}",
                            step.words
                        );
                    }
                    assert_eq!(
                        step.words.first().is_some_and(|w| w.ends_with("/bin/sudo")),
                        sudo,
                        "{:?}",
                        step.words
                    );
                    if sudo {
                        assert_eq!(step.words[1], "-n");
                    }
                }
                assert_eq!(
                    steps.first().map(|s| s.role),
                    Some(if sudo {
                        StepRole::SudoCheck
                    } else {
                        StepRole::Install
                    })
                );
            }
        }
    }

    #[test]
    fn apt_refreshes_the_index_first_and_sets_a_non_interactive_front_end() {
        let steps = tmux_steps(PackageManager::Apt, "/usr/bin/apt-get", true);
        let shown: Vec<_> = steps.iter().map(display).collect();
        assert_eq!(
            shown,
            [
                "'/usr/bin/sudo' '-n' 'true'",
                "'/usr/bin/sudo' '-n' '/usr/bin/env' 'DEBIAN_FRONTEND=noninteractive' 'NEEDRESTART_MODE=l' 'NEEDRESTART_SUSPEND=1' '/usr/bin/apt-get' 'update'",
                "'/usr/bin/sudo' '-n' '/usr/bin/env' 'DEBIAN_FRONTEND=noninteractive' 'NEEDRESTART_MODE=l' 'NEEDRESTART_SUSPEND=1' '/usr/bin/apt-get' 'install' '-y' 'tmux'",
            ]
        );
    }

    #[test]
    fn the_request_carries_the_shown_words_after_one_fixed_line() {
        let step = &tmux_steps(PackageManager::Apk, "/sbin/apk", false)[0];
        let request = request(step, Duration::from_secs(9));
        assert_eq!(
            request.argv[..4],
            ["sh", "-c", &step_script(StepRole::Install), "tauminus"]
        );
        assert_eq!(request.argv[4..], step.words[..]);
        assert!(!STEP_SCRIPT.contains('\n'));
        // The sudo check carries no guard: it writes nothing.
        let check = super::request(
            &Step {
                words: vec!["/usr/bin/sudo".into(), "-n".into(), "true".into()],
                role: StepRole::SudoCheck,
            },
            Duration::from_secs(1),
        );
        assert_eq!(check.argv[2], STEP_SCRIPT);
        assert!(request.live_only);
        assert_eq!(request.timeout, Duration::from_secs(9));
        assert_eq!(request.env.len(), 0);
    }

    #[test]
    fn the_digest_follows_the_words_and_their_boundaries() {
        let a = vec![Step {
            words: vec!["a".into(), "bc".into()],
            role: StepRole::Install,
        }];
        let b = vec![Step {
            words: vec!["ab".into(), "c".into()],
            role: StepRole::Install,
        }];
        assert_ne!(digest(&a), digest(&b));
        assert_eq!(digest(&a), digest(&a.clone()));
        assert_eq!(digest(&a).len(), 64);
    }
}
