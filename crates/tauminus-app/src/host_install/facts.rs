// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the plan reads of a host before it offers a command, and how it chooses the method.
//!
//! The read is one fixed script with no host-supplied text. It changes nothing: it asks for the
//! account, the OS, the package managers on the host, whether `sudo -n` runs, and every tmux it
//! can find with the manager that owns it. Its output is a closed set of tab-separated records;
//! a line that is not one of them fails the whole read, which refuses the plan.

use tauminus_domain::host_install::{InstallRuntime, PackageManager, Refusal};

/// Output of the read, in bytes. A longer answer is a failed read.
pub(super) const FACTS_CAP: usize = 64 * 1024;
/// Records one read may hold.
const MAX_LINES: usize = 64;

/// Places a tmux the login shell may find that `PATH` of an exec channel does not list.
const TMUX_PLACES: &str = r#"/usr/local/bin/tmux /opt/homebrew/bin/tmux /home/linuxbrew/.linuxbrew/bin/tmux /snap/bin/tmux /opt/local/bin/tmux /nix/var/nix/profiles/default/bin/tmux "$HOME/.local/bin/tmux" "$HOME/bin/tmux" "$HOME/.nix-profile/bin/tmux" "$HOME/.asdf/shims/tmux" "$HOME/miniconda3/bin/tmux" "$HOME/anaconda3/bin/tmux""#;

/// The read-only script. The only variable text is the shell's own: `$HOME`, `$1`, the
/// outputs of `id`, `uname` and `command -v`, each printed as a field of one record.
pub(super) fn script() -> String {
    format!(
        r#"set -u
export LC_ALL=C
rec() {{ printf '%s\t%s\t%s\n' "$1" "$2" "$3"; }}
owned() {{
  p=$1
  if command -v dpkg >/dev/null 2>&1 && dpkg -S "$p" >/dev/null 2>&1; then return 0; fi
  if command -v rpm >/dev/null 2>&1 && rpm -qf "$p" >/dev/null 2>&1; then return 0; fi
  if command -v apk >/dev/null 2>&1 && apk info -W "$p" 2>/dev/null | grep -q 'is owned by'; then return 0; fi
  if command -v pacman >/dev/null 2>&1 && pacman -Qo "$p" >/dev/null 2>&1; then return 0; fi
  if command -v pkg >/dev/null 2>&1 && pkg which "$p" >/dev/null 2>&1; then return 0; fi
  if command -v port >/dev/null 2>&1 && port provides "$p" 2>/dev/null | grep -q 'is provided by'; then return 0; fi
  return 1
}}
rec uid "$(id -u)" ''
rec user "$(id -un)" ''
rec os "$(uname -s)" ''
for m in apt-get dnf yum zypper apk pacman pkg port brew; do
  p=$(command -v "$m" 2>/dev/null) || continue
  case "$p" in /*) rec manager "$m" "$p";; esac
done
if [ "$(id -u)" = 0 ]; then rec sudo none ''
elif command -v sudo >/dev/null 2>&1; then
  if sudo -n true >/dev/null 2>&1; then rec sudo yes ''; else rec sudo no ''; fi
else rec sudo none ''; fi
seen=' '
for p in "$(command -v tmux 2>/dev/null)" {TMUX_PLACES}; do
  case "$p" in /*) ;; *) continue;; esac
  [ -f "$p" ] && [ -x "$p" ] || continue
  case "$seen" in *" $p "*) continue;; esac
  seen="$seen$p "
  if owned "$p"; then rec tmux "$p" owned; else rec tmux "$p" manual; fi
done
"#
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Os {
    Linux,
    FreeBsd,
    Darwin,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Sudo {
    /// Already root, or no sudo on the host.
    None,
    Passwordless,
    NeedsPassword,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TmuxCopy {
    pub(super) path: String,
    pub(super) owned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HostFacts {
    pub(super) uid: u32,
    pub(super) user: String,
    pub(super) os: Os,
    /// Each manager found, with its absolute path.
    pub(super) managers: Vec<(PackageManager, String)>,
    pub(super) homebrew: bool,
    pub(super) sudo: Sudo,
    pub(super) tmux: Vec<TmuxCopy>,
}

/// A short label: letters, digits, dot, underscore and hyphen, 64 characters at most.
fn label(text: &str) -> Option<String> {
    let ok = !text.is_empty()
        && text.chars().count() <= 64
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    ok.then(|| text.to_owned())
}

/// Characters that reorder or hide text: bidirectional controls and zero-width marks.
fn hides_text(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}' | '\u{061c}')
}

/// The path of a package manager, which becomes a word of a command shown and run as it is:
/// absolute, ASCII letters, digits and `/ . _ + -` only, 512 characters at most. Nothing that
/// can hide text, break a word or be read by a shell passes.
fn program_path(text: &str) -> Option<String> {
    let ok = text.starts_with('/')
        && text.len() <= 512
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'+' | b'-'));
    ok.then(|| text.to_owned())
}

/// The path of a tmux found on the host. It is never run or shown as a command: no control,
/// bidirectional or zero-width character, no space, 512 characters at most.
fn found_path(text: &str) -> Option<String> {
    let ok = text.starts_with('/')
        && text.chars().count() <= 512
        && !text
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || hides_text(c));
    ok.then(|| text.to_owned())
}

#[derive(Default)]
struct Draft {
    uid: Option<u32>,
    user: Option<String>,
    os: Option<Os>,
    managers: Vec<(PackageManager, String)>,
    homebrew: bool,
    sudo: Option<Sudo>,
    tmux: Vec<TmuxCopy>,
}

impl Draft {
    fn take(&mut self, kind: &str, a: &str, b: &str) -> Option<()> {
        match kind {
            "uid" if self.uid.is_none() && b.is_empty() => self.uid = Some(a.parse().ok()?),
            "user" if self.user.is_none() && b.is_empty() => self.user = Some(label(a)?),
            "os" if self.os.is_none() && b.is_empty() => {
                self.os = Some(match a {
                    "Linux" => Os::Linux,
                    "FreeBSD" => Os::FreeBsd,
                    "Darwin" => Os::Darwin,
                    _ => {
                        label(a)?;
                        Os::Other
                    }
                });
            }
            "manager" => {
                let path = program_path(b)?;
                if a == "brew" {
                    self.homebrew = true;
                } else {
                    let manager = PackageManager::from_program(a)?;
                    if self.managers.iter().any(|(m, _)| *m == manager) {
                        return None;
                    }
                    self.managers.push((manager, path));
                }
            }
            "sudo" if self.sudo.is_none() && b.is_empty() => {
                self.sudo = Some(match a {
                    "none" => Sudo::None,
                    "yes" => Sudo::Passwordless,
                    "no" => Sudo::NeedsPassword,
                    _ => return None,
                });
            }
            "tmux" => {
                let path = found_path(a)?;
                let owned = match b {
                    "owned" => true,
                    "manual" => false,
                    _ => return None,
                };
                if self.tmux.iter().any(|t| t.path == path) {
                    return None;
                }
                self.tmux.push(TmuxCopy { path, owned });
            }
            _ => return None,
        }
        Some(())
    }
}

/// Reads the output of [`script`]. Any line outside the records above, a repeated fact, or a
/// missing account fails the read (`None`).
pub(super) fn parse(bytes: &[u8]) -> Option<HostFacts> {
    if bytes.len() > FACTS_CAP {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let mut draft = Draft::default();
    for (i, line) in text.lines().enumerate() {
        if i >= MAX_LINES {
            return None;
        }
        let fields: Vec<_> = line.split('\t').collect();
        let [kind, a, b] = fields[..] else {
            return None;
        };
        draft.take(kind, a, b)?;
    }
    Some(HostFacts {
        uid: draft.uid?,
        user: draft.user?,
        os: draft.os?,
        managers: draft.managers,
        homebrew: draft.homebrew,
        sudo: draft.sudo?,
        tmux: draft.tmux,
    })
}

/// How the commands get root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Privilege {
    Root,
    Sudo,
}

/// The method for `runtime` on a host with `facts`, or why there is none. Pure. The order is
/// the order of the refusal table of ADR 0043: nothing is offered next to a tmux that is
/// already there, and no second manager is guessed.
///
/// A packaged tmux on the host that the inventory does not list (`known` false) does not refuse
/// the plan: it may be a half-installed package that an earlier run left, and the same install
/// command completes it. A tmux the inventory lists, or any copy no manager owns, refuses it.
pub(super) fn decide(
    facts: &HostFacts,
    runtime: InstallRuntime,
    known: bool,
) -> Result<(PackageManager, String, Privilege), Refusal> {
    if runtime == InstallRuntime::HerdrCore {
        return Err(Refusal::HerdrUnsupported);
    }
    if facts.tmux.iter().any(|t| !t.owned) {
        return Err(Refusal::ManagedOutside);
    }
    if !facts.tmux.is_empty() && known {
        return Err(Refusal::AlreadyInstalled);
    }
    let (manager, path) = pick_manager(facts)?;
    let privilege = if facts.uid == 0 {
        Privilege::Root
    } else {
        match facts.sudo {
            Sudo::Passwordless => Privilege::Sudo,
            Sudo::NeedsPassword | Sudo::None => return Err(Refusal::NeedsRoot),
        }
    };
    Ok((manager, path, privilege))
}

fn pick_manager(facts: &HostFacts) -> Result<(PackageManager, String), Refusal> {
    let find = |manager: PackageManager| {
        facts
            .managers
            .iter()
            .find(|(m, _)| *m == manager)
            .map(|(m, p)| (*m, p.clone()))
    };
    match facts.os {
        Os::Linux => {
            // yum is dnf's older name: with dnf present it is the same family.
            let mut found: Vec<(PackageManager, String)> = Vec::new();
            for manager in [
                PackageManager::Apt,
                PackageManager::Dnf,
                PackageManager::Yum,
                PackageManager::Zypper,
                PackageManager::Apk,
                PackageManager::Pacman,
            ] {
                let skip = manager == PackageManager::Yum
                    && found.iter().any(|(m, _)| *m == PackageManager::Dnf);
                if let Some(hit) = find(manager).filter(|_| !skip) {
                    found.push(hit);
                }
            }
            match found.len() {
                0 => Err(Refusal::NoMethod),
                1 => Ok(found.remove(0)),
                _ => Err(Refusal::AmbiguousManager),
            }
        }
        Os::FreeBsd => find(PackageManager::Pkg).ok_or(Refusal::NoMethod),
        Os::Darwin => match (find(PackageManager::Port), facts.homebrew) {
            (Some(_), true) => Err(Refusal::AmbiguousManager),
            (Some(port), false) => Ok(port),
            (None, true) => Err(Refusal::HomebrewNotOffered),
            (None, false) => Err(Refusal::NoMethod),
        },
        Os::Other => Err(Refusal::NoMethod),
    }
}

/// The instructions of the manager that would own this system, when one is clear.
pub(super) fn manual_for(facts: &HostFacts) -> Option<&'static str> {
    pick_manager(facts)
        .ok()
        .map(|(manager, _)| manager.manual())
}

/// The read-only check that no package manager is running, used to confirm that a stopped
/// install is gone. Process names are matched whole, by name only, and nothing is signalled.
pub(super) fn idle_script() -> String {
    let mut names: Vec<&str> = PackageManager::ALL.iter().map(|m| m.program()).collect();
    names.extend(["apt", "dpkg", "rpm"]);
    format!(
        r"export LC_ALL=C
if ! ps -A -o comm= >/dev/null 2>&1; then echo unknown; exit 0; fi
if ps -A -o comm= 2>/dev/null | awk -F/ '{{print $NF}}' | grep -q -x -E '{}'; then echo busy; else echo idle; fi
",
        names.join("|")
    )
}

/// `Some(true)` when no package manager runs, `Some(false)` when one does, `None` when the
/// answer is not one of the three words.
pub(super) fn parse_idle(bytes: &[u8]) -> Option<bool> {
    match std::str::from_utf8(bytes).ok()?.trim() {
        "idle" => Some(true),
        "busy" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    type Chosen = Result<(PackageManager, Privilege), Refusal>;

    fn facts(os: Os, uid: u32, sudo: Sudo, managers: &[(PackageManager, &str)]) -> HostFacts {
        HostFacts {
            uid,
            user: "deploy".into(),
            os,
            managers: managers
                .iter()
                .map(|(m, p)| (*m, (*p).to_owned()))
                .collect(),
            homebrew: false,
            sudo,
            tmux: Vec::new(),
        }
    }

    #[test]
    fn the_idle_check_names_only_managers_and_signals_nothing() {
        let text = idle_script();
        assert!(!text.contains("kill") && !text.contains("sudo"));
        assert!(text.contains("apt-get|dnf|yum"));
        assert_eq!(parse_idle(b"idle\n"), Some(true));
        assert_eq!(parse_idle(b"busy\n"), Some(false));
        for odd in ["unknown\n", "", "idle busy", "\u{1b}idle"] {
            assert_eq!(parse_idle(odd.as_bytes()), None, "{odd:?}");
        }
    }

    #[test]
    fn the_script_holds_no_host_text_and_changes_nothing() {
        let text = script();
        for banned in [
            "install", "update", "upgrade", " add ", "rm ", "> /", ">>", "tee",
        ] {
            assert!(!text.contains(banned), "{banned}");
        }
        // The one command that asks the host to act is `sudo -n true`, which runs nothing.
        assert_eq!(text.matches("sudo -n").count(), 1);
        assert!(text.contains("sudo -n true"));
    }

    #[test]
    fn a_well_formed_read_parses() {
        let text = "uid\t1000\t\nuser\tdeploy\t\nos\tLinux\t\nmanager\tapt-get\t/usr/bin/apt-get\n\
            manager\tbrew\t/home/linuxbrew/.linuxbrew/bin/brew\nsudo\tyes\t\ntmux\t/usr/local/bin/tmux\tmanual\n";
        let parsed = parse(text.as_bytes()).unwrap();
        assert_eq!(parsed.uid, 1000);
        assert_eq!(parsed.os, Os::Linux);
        assert_eq!(
            parsed.managers,
            [(PackageManager::Apt, "/usr/bin/apt-get".to_owned())]
        );
        assert!(parsed.homebrew);
        assert_eq!(parsed.sudo, Sudo::Passwordless);
        assert_eq!(
            parsed.tmux,
            [TmuxCopy {
                path: "/usr/local/bin/tmux".into(),
                owned: false
            }]
        );
    }

    #[test]
    fn hostile_or_malformed_reads_fail_closed() {
        let ten_kib = "a".repeat(10 * 1024);
        let base = "uid\t1\t\nuser\tme\t\nos\tLinux\t\nsudo\tno\t\n";
        let cases = [
            String::new(),
            format!("{base}extra\tx\ty\n"),
            format!("{base}uid\t2\t\n"),
            format!("{base}manager\tapt-get\trelative/path\n"),
            format!("{base}manager\tapt-get\t/a b/apt-get\n"),
            format!("{base}manager\tapt-get\t/usr/bin/apt\u{202e}-get\n"),
            format!("{base}manager\tapt-get\t/usr/bin/apt-g\u{e9}t\n"),
            format!("{base}manager\tapt-get\t/usr/bin/$(id)\n"),
            format!("{base}manager\tapt-get\t/usr/bin/a'b\n"),
            format!("{base}tmux\t/usr/bin/tm\u{200b}ux\towned\n"),
            format!("{base}manager\tevil\t/usr/bin/evil\n"),
            format!("{base}tmux\t/usr/bin/tmux\tmaybe\n"),
            format!("{base}tmux\t/usr/bin/tm\u{1b}ux\towned\n"),
            format!("{base}tmux\t/usr/bin/{ten_kib}\towned\n"),
            format!("{base}tmux\t/usr/bin/tmux\towned\ntmux\t/usr/bin/tmux\towned\n"),
            "uid\tnot-a-number\t\nuser\tme\t\nos\tLinux\t\nsudo\tno\t\n".to_owned(),
            "user\tme\t\nos\tLinux\t\nsudo\tno\t\n".to_owned(),
            "uid\t1\t\nuser\tme;rm -rf\t\nos\tLinux\t\nsudo\tno\t\n".to_owned(),
        ];
        for case in cases {
            assert!(parse(case.as_bytes()).is_none(), "{}", case.escape_debug());
        }
        let many = (0..70).fold(String::new(), |mut text, i| {
            let _ = writeln!(text, "tmux\t/p/{i}\towned");
            text
        });
        assert!(parse(format!("{base}{many}").as_bytes()).is_none());
        assert!(parse(&vec![b'x'; FACTS_CAP + 1]).is_none());
        assert!(parse(b"\xff\xfe").is_none());
    }

    #[test]
    fn the_method_follows_the_os_and_the_privilege() {
        use PackageManager::{Apk, Apt, Dnf, Pacman, Pkg, Port, Yum, Zypper};
        let apt = [(Apt, "/usr/bin/apt-get")];
        let table: Vec<(HostFacts, Chosen)> = vec![
            (
                facts(Os::Linux, 0, Sudo::None, &apt),
                Ok((Apt, Privilege::Root)),
            ),
            (
                facts(Os::Linux, 1000, Sudo::Passwordless, &apt),
                Ok((Apt, Privilege::Sudo)),
            ),
            (
                facts(Os::Linux, 1000, Sudo::NeedsPassword, &apt),
                Err(Refusal::NeedsRoot),
            ),
            (
                facts(Os::Linux, 1000, Sudo::None, &apt),
                Err(Refusal::NeedsRoot),
            ),
            (
                facts(
                    Os::Linux,
                    0,
                    Sudo::None,
                    &[(Dnf, "/usr/bin/dnf"), (Yum, "/usr/bin/yum")],
                ),
                Ok((Dnf, Privilege::Root)),
            ),
            (
                facts(Os::Linux, 0, Sudo::None, &[(Yum, "/usr/bin/yum")]),
                Ok((Yum, Privilege::Root)),
            ),
            (
                facts(Os::Linux, 0, Sudo::None, &[(Zypper, "/usr/bin/zypper")]),
                Ok((Zypper, Privilege::Root)),
            ),
            (
                facts(Os::Linux, 0, Sudo::None, &[(Apk, "/sbin/apk")]),
                Ok((Apk, Privilege::Root)),
            ),
            (
                facts(Os::Linux, 0, Sudo::None, &[(Pacman, "/usr/bin/pacman")]),
                Ok((Pacman, Privilege::Root)),
            ),
            (
                facts(Os::Linux, 0, Sudo::None, &[(Apt, "/a"), (Apk, "/b")]),
                Err(Refusal::AmbiguousManager),
            ),
            (facts(Os::Linux, 0, Sudo::None, &[]), Err(Refusal::NoMethod)),
            (
                facts(Os::FreeBsd, 0, Sudo::None, &[(Pkg, "/usr/sbin/pkg")]),
                Ok((Pkg, Privilege::Root)),
            ),
            (
                facts(Os::FreeBsd, 0, Sudo::None, &[]),
                Err(Refusal::NoMethod),
            ),
            (
                facts(Os::Darwin, 0, Sudo::None, &[(Port, "/opt/local/bin/port")]),
                Ok((Port, Privilege::Root)),
            ),
            (
                facts(Os::Darwin, 0, Sudo::None, &[]),
                Err(Refusal::NoMethod),
            ),
            (
                facts(Os::Other, 0, Sudo::None, &apt),
                Err(Refusal::NoMethod),
            ),
        ];
        for (host, expected) in table {
            let got = decide(&host, InstallRuntime::Tmux, false).map(|(m, _, p)| (m, p));
            assert_eq!(got, expected, "{host:?}");
        }
    }

    #[test]
    fn homebrew_is_refused_and_never_chosen_next_to_macports() {
        let mut host = facts(Os::Darwin, 501, Sudo::NeedsPassword, &[]);
        host.homebrew = true;
        assert_eq!(
            decide(&host, InstallRuntime::Tmux, false).unwrap_err(),
            Refusal::HomebrewNotOffered
        );
        host.managers
            .push((PackageManager::Port, "/opt/local/bin/port".into()));
        assert_eq!(
            decide(&host, InstallRuntime::Tmux, false).unwrap_err(),
            Refusal::AmbiguousManager
        );
    }

    #[test]
    fn a_tmux_on_the_host_is_never_installed_beside() {
        let mut host = facts(
            Os::Linux,
            0,
            Sudo::None,
            &[(PackageManager::Apt, "/usr/bin/apt-get")],
        );
        host.tmux.push(TmuxCopy {
            path: "/home/u/.local/bin/tmux".into(),
            owned: false,
        });
        assert_eq!(
            decide(&host, InstallRuntime::Tmux, false).unwrap_err(),
            Refusal::ManagedOutside
        );
        host.tmux[0].owned = true;
        assert_eq!(
            decide(&host, InstallRuntime::Tmux, true).unwrap_err(),
            Refusal::AlreadyInstalled
        );
        // A packaged tmux the inventory does not list is a half-installed package to complete.
        assert!(decide(&host, InstallRuntime::Tmux, false).is_ok());
        // One manual copy among packaged ones still counts as manual.
        host.tmux.push(TmuxCopy {
            path: "/usr/local/bin/tmux".into(),
            owned: false,
        });
        assert_eq!(
            decide(&host, InstallRuntime::Tmux, false).unwrap_err(),
            Refusal::ManagedOutside
        );
    }

    #[test]
    fn herdr_core_has_no_method_on_any_host() {
        let host = facts(
            Os::Linux,
            0,
            Sudo::None,
            &[(PackageManager::Apt, "/usr/bin/apt-get")],
        );
        assert_eq!(
            decide(&host, InstallRuntime::HerdrCore, false).unwrap_err(),
            Refusal::HerdrUnsupported
        );
    }
}
