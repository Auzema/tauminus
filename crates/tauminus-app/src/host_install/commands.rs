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
    /// Homebrew's dry run: it lists what an install would change and changes nothing.
    Scope,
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
pub(super) const STEP_SCRIPT: &str = r#"exec 2>&1; exec "$@""#;

/// The fixed script a step of `role` runs. A writing step looks for a manual tmux first, in the
/// same remote action ([`super::facts::guarded_step_script`]).
pub(super) fn step_script(role: StepRole) -> String {
    match role {
        StepRole::SudoCheck | StepRole::Scope => STEP_SCRIPT.to_owned(),
        StepRole::Install => super::facts::guarded_step_script(),
    }
}

fn words(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| (*p).to_owned()).collect()
}

/// What every Homebrew command of a plan runs with. The first two are the ADR 0043 pair: no
/// upgrade of an installed formula, no upgrade or reinstall of dependents. `NO_AUTO_UPDATE` stops
/// `brew install` from running `brew update` first, which would change the host while a plan is
/// only being built. `NO_INSTALL_CLEANUP` is read by Homebrew 7.0.19 before its periodic cleanup
/// check touches the marker file in the cache and before it prints "Would run `brew cleanup`",
/// so a dry run neither writes the marker nor prints what the scope reader would refuse.
/// Analytics and environment hints would write to the host or into the output the scope is read
/// from. `NO_INSTALL_FROM_API` is not set: nothing here needs it.
pub(super) const BREW_ENV: [&str; 6] = [
    "HOMEBREW_NO_INSTALL_UPGRADE=1",
    "HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK=1",
    "HOMEBREW_NO_AUTO_UPDATE=1",
    "HOMEBREW_NO_INSTALL_CLEANUP=1",
    "HOMEBREW_NO_ANALYTICS=1",
    "HOMEBREW_NO_ENV_HINTS=1",
];

/// A variable removed from the environment of every Homebrew command. With it set, Homebrew 7.0.19
/// updates its package index even when `HOMEBREW_NO_AUTO_UPDATE` is set (`fetch_api_files!` in
/// `api.rb`); without it, a cached index of any age is used as it is. It may be in the account's
/// own environment, so it is removed, not just left unset here.
pub(super) const BREW_UNSET: &str = "HOMEBREW_FORCE_API_AUTO_UPDATE";

fn brew_words(program: &str, tail: &[&str]) -> Vec<String> {
    let mut all = words(&["env", "-u", BREW_UNSET]);
    all.extend(BREW_ENV.iter().map(|w| (*w).to_owned()));
    all.push(program.to_owned());
    all.extend(tail.iter().map(|w| (*w).to_owned()));
    all
}

/// `brew install --dry-run --force-bottle tmux`: its list of formulae is the approved scope.
pub(super) fn brew_dry_run(program: &str) -> Step {
    Step {
        words: brew_words(program, &["install", "--dry-run", "--force-bottle", "tmux"]),
        role: StepRole::Scope,
    }
}

/// `brew install --force-bottle tmux`, as the owner of the prefix, never through `sudo`.
pub(super) fn brew_install(program: &str) -> Step {
    Step {
        words: brew_words(program, &["install", "--force-bottle", "tmux"]),
        role: StepRole::Install,
    }
}

/// The formulae Homebrew has installed, one per line. Read while a plan is built.
pub(super) fn brew_installed(program: &str) -> Step {
    Step {
        words: brew_words(program, &["list", "--formula"]),
        role: StepRole::Scope,
    }
}

/// The steps for installing tmux with `manager` found at `program`. With `sudo`, a visible
/// `sudo -n true` comes first and every command is prefixed `sudo -n`, so the missing
/// permission is its own step and never a guess from the manager's text.
pub(super) fn tmux_steps(manager: PackageManager, program: &str, sudo: bool) -> Vec<Step> {
    if manager == PackageManager::Brew {
        return vec![brew_dry_run(program), brew_install(program)];
    }
    let commands: Vec<Vec<String>> = match manager {
        PackageManager::Apt => vec![
            words(&["env", "DEBIAN_FRONTEND=noninteractive", program, "update"]),
            words(&[
                "env",
                "DEBIAN_FRONTEND=noninteractive",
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
        // Homebrew has its own steps, returned above.
        PackageManager::Brew => Vec::new(),
    };
    let mut steps = Vec::new();
    if sudo {
        steps.push(Step {
            words: words(&["sudo", "-n", "true"]),
            role: StepRole::SudoCheck,
        });
    }
    for mut command in commands {
        if sudo {
            let mut prefixed = words(&["sudo", "-n"]);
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
        // Homebrew has its own shape (a dry run first, no sudo): see the Homebrew tests.
        for manager in PackageManager::ALL
            .into_iter()
            .filter(|m| *m != PackageManager::Brew)
        {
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
                        step.words.first().map(String::as_str) == Some("sudo"),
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
    fn every_homebrew_command_runs_with_the_same_environment_and_no_auto_update() {
        let program = "/opt/homebrew/bin/brew";
        let mut all = vec![
            brew_dry_run(program),
            brew_install(program),
            brew_installed(program),
        ];
        all.extend(tmux_steps(PackageManager::Brew, program, false));
        for step in &all {
            // `env`, then exactly the variables in order, then the program: the planning checks
            // and the install command see one environment.
            assert_eq!(
                step.words[..3],
                ["env", "-u", BREW_UNSET],
                "{:?}",
                step.words
            );
            assert_eq!(
                step.words[3..3 + BREW_ENV.len()],
                BREW_ENV[..],
                "{:?}",
                step.words
            );
            assert_eq!(step.words[BREW_ENV.len() + 3], program);
            assert!(step.words.iter().any(|w| w == "HOMEBREW_NO_AUTO_UPDATE=1"));
            assert!(
                !step
                    .words
                    .iter()
                    .any(|w| w.starts_with("HOMEBREW_NO_INSTALL_FROM_API"))
            );
            assert!(!step.words.iter().any(|w| w == "sudo"));
        }
    }

    #[test]
    fn apt_refreshes_the_index_first_and_sets_a_non_interactive_front_end() {
        let steps = tmux_steps(PackageManager::Apt, "/usr/bin/apt-get", true);
        let shown: Vec<_> = steps.iter().map(display).collect();
        assert_eq!(
            shown,
            [
                "'sudo' '-n' 'true'",
                "'sudo' '-n' 'env' 'DEBIAN_FRONTEND=noninteractive' '/usr/bin/apt-get' 'update'",
                "'sudo' '-n' 'env' 'DEBIAN_FRONTEND=noninteractive' '/usr/bin/apt-get' 'install' '-y' 'tmux'",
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
                words: vec!["sudo".into(), "-n".into(), "true".into()],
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
