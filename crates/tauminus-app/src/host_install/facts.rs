// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the plan reads of a host before it offers a command, and how it chooses the method.
//!
//! The read is one fixed script with no host-supplied text. It changes nothing: it asks for the
//! account, the OS, the package managers on the host, whether `sudo -n` runs, and every tmux it
//! can find with the manager that owns it. Its output is a closed set of tab-separated records;
//! a line that is not one of them fails the whole read, which refuses the plan.

use tauminus_domain::host_install::{InstallRuntime, MANUAL_HOMEBREW, PackageManager, Refusal};

/// Output of the read, in bytes. A longer answer is a failed read.
pub(super) const FACTS_CAP: usize = 64 * 1024;
/// The most an idle check may answer: the two frame lines with a 32-character token, the answer
/// word and a login banner. The frame alone is about a hundred bytes; the rest is the banner's
/// allowance. A cap below the frame truncates the reply and leaves a held slot held for ever.
pub(super) const IDLE_REPLY_CAP: usize = 4096;
/// Records one read may hold.
const MAX_LINES: usize = 64;

/// Places a tmux may be: where packages put it, and where the login shell may find one that
/// `PATH` of an exec channel does not list. A file there counts whether or not this account can
/// run or read it.
const TMUX_PLACES: &str = r#"/usr/bin/tmux /bin/tmux /usr/local/bin/tmux /opt/homebrew/bin/tmux /home/linuxbrew/.linuxbrew/bin/tmux /snap/bin/tmux /opt/local/bin/tmux /nix/var/nix/profiles/default/bin/tmux "${HOME:-/nonexistent}/.local/bin/tmux" "${HOME:-/nonexistent}/bin/tmux" "${HOME:-/nonexistent}/.nix-profile/bin/tmux" "${HOME:-/nonexistent}/.asdf/shims/tmux" "${HOME:-/nonexistent}/miniconda3/bin/tmux" "${HOME:-/nonexistent}/anaconda3/bin/tmux""#;

/// The shell function `classify PATH`: `owned` only on affirmative evidence that the file is
/// what a package shipped, else `manual`. Shared by the facts read and the guard of a writing
/// step, so the two cannot disagree about a copy.
const CLASSIFY_SH: &str = r#"# A copy is `owned` only on AFFIRMATIVE evidence that the file is what the package shipped: the
# manager's own record of the file's checksum, found for this exact path, and a compare that
# passes. Everything else is `manual`: no output, a tool that is missing or fails, a package
# with no checksum metadata, a path the record does not mention, a file that differs. The
# database naming the package proves where the file came from, never that it is unchanged. A
# manager with no way to produce positive evidence here (apk, MacPorts) never proves it.
#
# The commands that read the file run with the account's own rights and never through sudo: a
# helper found through PATH must not run as root, and a file this account cannot read gives no
# evidence, so it reads as `manual`, which refuses the step. A copy only root can read is refused.
classify() {
  p=$1
  if command -v dpkg >/dev/null 2>&1 && dpkg -S "$p" >/dev/null 2>&1; then
    # The path is listed in the package's md5sums and md5sum confirms the file against it.
    pkg=$(dpkg -S "$p" 2>/dev/null | head -n 1 | cut -d: -f1)
    ms=''
    [ -n "$pkg" ] && ms=$(dpkg-query --control-path "$pkg" md5sums 2>/dev/null | head -n 1)
    sum=''
    [ -n "$ms" ] && [ -r "$ms" ] && sum=$(awk -v r="${p#/}" '$2 == r { print $1; exit }' "$ms" 2>/dev/null)
    if [ -n "$sum" ] && printf '%s  %s\n' "$sum" "$p" | md5sum -c - >/dev/null 2>&1; then echo owned; else echo manual; fi
    return
  fi
  if command -v rpm >/dev/null 2>&1 && rpm -qf "$p" >/dev/null 2>&1; then
    # The header holds a digest for this path, and the verbose verification shows the path with
    # every check passed (nine dots). A missing or unreadable file shows other text.
    digest=$(rpm -qf --qf '[%{FILENAMES}\t%{FILEDIGESTS}\n]' "$p" 2>/dev/null | awk -F '\t' -v p="$p" '$1 == p && $2 != "" { print $2; exit }')
    if [ -n "$digest" ] && rpm -Vvf "$p" 2>/dev/null | awk -v p="$p" '$NF == p && substr($0, 1, 9) ~ /^[.]+$/ { ok = 1 } END { exit !ok }'; then echo owned; else echo manual; fi
    return
  fi
  if command -v pacman >/dev/null 2>&1 && pacman -Qo "$p" >/dev/null 2>&1; then
    # The check ends with the package's summary line and no altered file, and nothing says
    # the package has no mtree to compare against.
    pkg=$(pacman -Qoq "$p" 2>/dev/null | head -n 1)
    out=''
    [ -n "$pkg" ] && out=$(pacman -Qkk "$pkg" 2>&1)
    if [ -n "$out" ] && printf '%s\n' "$out" | awk -v w="$pkg: " 'index($0, w) == 1 && $0 ~ /, 0 altered files$/ { ok = 1 } /mtree/ { bad = 1 } END { exit !(ok && !bad) }'; then echo owned; else echo manual; fi
    return
  fi
  if command -v pkg >/dev/null 2>&1 && pkg which "$p" >/dev/null 2>&1; then
    # The database holds a sha256 for this path and the file hashes to it.
    pkg=$(pkg which -q "$p" 2>/dev/null | head -n 1)
    want=''
    [ -n "$pkg" ] && want=$(pkg query '%Fp %Fs' "$pkg" 2>/dev/null | awk -v p="$p" '$1 == p { print $2; exit }')
    got=$(sha256 -q "$p" 2>/dev/null || sha256sum "$p" 2>/dev/null | cut -d ' ' -f1)
    if [ -n "$want" ] && [ "$want" = "$got" ]; then echo owned; else echo manual; fi
    return
  fi
  echo manual
}
"#;

/// The shell loop over every tmux the host has, one record or check each file.
///
/// A file can have more than one spelling: on a merged-/usr host `/bin` is a link to `usr/bin`, so
/// `/bin/tmux` and `/usr/bin/tmux` are one packaged file, and a package database records only the
/// spelling it was installed under. The spellings of one file (`-ef`: the same device and inode)
/// are one entry, named by the first spelling found, and it is `owned` when ANY of its spellings
/// is recorded and verified (`verdict`). Two different files are two entries, and a manual one
/// beside a packaged one still refuses.
///
/// The loop reads from a here-document, so `each` runs in the shell itself: an `exit` in it ends
/// the script.
fn tmux_loop(each: &str, skipped: &str) -> String {
    format!(
        r#"# The distinct paths that exist, kept in numbered variables `cand_1` .. `cand_N`. Every
# comparison below is an exact test of two whole values, so a path that contains another as text
# (a space, a glob character, a quote, a newline) is never taken for it.
n=0
for q in "$(command -v tmux 2>/dev/null)" {TMUX_PLACES}; do
  case "$q" in /*) ;; *) continue;; esac
  # A path with a control character, a tab or a space could forge a record: it is never printed.
  # It could also be a manual copy, so the read says it skipped one and the plan is refused.
  case "$q" in *[[:cntrl:][:space:]]*) {skipped}; continue;; esac
  # Whether the path exists needs no permission on the file: a copy this account cannot run or
  # read (mode 0700 owned by root) is still a copy that a package step would overwrite.
  [ -e "$q" ] || [ -L "$q" ] || continue
  [ -d "$q" ] && continue
  i=1
  dupe=''
  while [ "$i" -le "$n" ]; do
    eval "o=\$cand_$i"
    [ "$o" = "$q" ] && dupe=1
    i=$((i + 1))
  done
  [ -z "$dupe" ] || continue
  n=$((n + 1))
  eval "cand_$n=\$q"
done
# Sets `idx` to the number of the first candidate that is the file `$1` names: the same string,
# or the same device and inode.
first_spelling() {{
  idx=0
  i=1
  while [ "$i" -le "$n" ]; do
    eval "o=\$cand_$i"
    if [ "$o" = "$1" ] || [ "$o" -ef "$1" ]; then idx=$i; return; fi
    i=$((i + 1))
  done
}}
# Sets `v` to `owned` when any spelling of the file `$1` names is recorded by a package manager and
# verified, else `manual`.
verdict() {{
  v=$(classify "$1")
  [ "$v" = owned ] && return
  i=1
  while [ "$i" -le "$n" ]; do
    eval "o=\$cand_$i"
    if [ "$o" != "$1" ] && [ "$o" -ef "$1" ] && [ "$(classify "$o")" = owned ]; then v=owned; return; fi
    i=$((i + 1))
  done
  v=manual
}}
k=1
while [ "$k" -le "$n" ]; do
  eval "p=\$cand_$k"
  k=$((k + 1))
  first_spelling "$p"
  [ "$idx" = "$((k - 1))" ] || continue
  verdict "$p"
  {each}
done
"#
    )
}

/// The exit status of a writing step that found a tmux no package manager owns.
pub(super) const MANAGED_OUTSIDE_EXIT: i32 = 97;

/// The script of a writing step. It looks at every tmux the host has, with the same check as the
/// facts read, and runs the step only if none is a manual copy: the check and the act are one
/// remote action, so a binary that appeared since the plan was built (during an index refresh)
/// is seen at the last moment. Fixed text: the words of the step come as `"$@"`.
pub(super) fn guarded_step_script() -> String {
    let each = format!(
        r#"[ "$v" = owned ] || {{ echo tauminus-managed-outside; exit {MANAGED_OUTSIDE_EXIT}; }}"#
    );
    let refused = format!("echo tauminus-managed-outside; exit {MANAGED_OUTSIDE_EXIT}");
    format!(
        "exec 2>&1\necho \"tauminus-pid $$\"\n{CLASSIFY_SH}\n{}exec \"$@\"",
        tmux_loop(&each, &refused)
    )
}

/// The read-only script. The only variable text is the shell's own: `$HOME`, `$1`, the
/// outputs of `id`, `uname` and `command -v`, each printed as a field of one record.
pub(super) fn script() -> String {
    format!(
        r#"set -u
export LC_ALL=C
# The read is framed by two lines carrying the token of this run (the first word after the script):
# whatever the shell printed before or after, a login banner for one, is outside them.
printf 'tauminus-begin %s\n' "${{1:-}}"
rec() {{ printf '%s\t%s\t%s\n' "$1" "$2" "$3"; }}
# `T` is a root prefix and `U` the owner a file must have. They are fixed here and replaced only by
# a test that runs the script in a sandbox.
T=''
U=0
# Succeeds when `$1` and its directory are owned by `$U` and writable by nobody but the owner.
# It applies to the executable itself, the file the path resolves to, and to its directory.
trusted() {{
  t=$(readlink -f "$1" 2>/dev/null) || t=$1
  [ -n "$t" ] || t=$1
  d=${{t%/*}}
  [ -n "$d" ] || d=/
  [ -n "$(find -L "$t" -maxdepth 0 -user "$U" ! -perm -020 ! -perm -002 2>/dev/null)" ] &&
    [ -n "$(find -L "$d" -maxdepth 0 -user "$U" ! -perm -020 ! -perm -002 2>/dev/null)" ]
}}
{classify}
rec uid "$(id -u)" ''
rec user "$(id -un)" ''
rec os "$(uname -s)" ''
# The package manager and sudo come from fixed locations only, never from PATH: a directory the
# account can write, early in PATH, must not supply a program that runs as root. A file there
# counts only when root owns it and neither it nor its directory is writable by a group or by
# anyone; else it is reported as untrusted and refused.
#
# A merged-/usr host (Alpine with merge-usr, Debian after usrmerge) names one executable by two of
# these locations, /sbin/apk and /usr/sbin/apk for one. Spellings of the same file (`-ef`) are one
# manager, named by the first found; only two different files are two candidates, which the plan
# refuses as ambiguous.
for spec in apt-get:/usr/bin/apt-get apt-get:/bin/apt-get dnf:/usr/bin/dnf dnf:/bin/dnf \
  yum:/usr/bin/yum yum:/bin/yum zypper:/usr/bin/zypper zypper:/bin/zypper \
  apk:/sbin/apk apk:/usr/sbin/apk pacman:/usr/bin/pacman pacman:/bin/pacman \
  pkg:/usr/sbin/pkg pkg:/sbin/pkg port:/opt/local/bin/port; do
  m=${{spec%%:*}}
  p=${{spec#*:}}
  [ -f "$T$p" ] || continue
  key=${{m%-get}}
  eval "first=\${{first_$key:-}}"
  if [ -n "$first" ] && [ "$T$p" -ef "$T$first" ]; then continue; fi
  [ -n "$first" ] || eval "first_$key=\$p"
  if trusted "$T$p"; then rec manager "$m" "$p"; else rec untrusted "$m" "$p"; fi
done
for p in /opt/homebrew/bin/brew /usr/local/bin/brew /home/linuxbrew/.linuxbrew/bin/brew; do
  [ -f "$T$p" ] && rec manager brew "$p"
done
S=/usr/bin/sudo
[ "$(uname -s)" = FreeBSD ] && S=/usr/local/bin/sudo
if [ "$(id -u)" = 0 ]; then rec sudo none ''
elif [ -f "$T$S" ] && trusted "$T$S"; then
  if "$T$S" -n true >/dev/null 2>&1; then rec sudo yes ''; else rec sudo no ''; fi
else rec sudo none ''; fi
{tmux_loop}printf 'tauminus-end %s\n' "${{1:-}}"
"#,
        classify = CLASSIFY_SH,
        tmux_loop = tmux_loop(r#"rec tmux "$p" "$v""#, "rec bad '' ''"),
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
    /// The package database owns the file and the manager's checksum compare passes. A file the
    /// database names but that no longer matches the package counts as not owned.
    pub(super) owned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HostFacts {
    pub(super) uid: u32,
    pub(super) user: String,
    pub(super) os: Os,
    /// Each manager found, with its absolute path.
    pub(super) managers: Vec<(PackageManager, String)>,
    /// `brew` was found. Tauminus does not install through it: a Mac with Homebrew and no tmux
    /// gets the manual way (ADR 0043, amended).
    pub(super) homebrew: bool,
    /// Managers found at their fixed location that someone other than root can change.
    pub(super) untrusted: Vec<PackageManager>,
    /// Managers found as two different executables.
    pub(super) ambiguous: Vec<PackageManager>,
    /// A candidate tmux path held a control character or a space and was skipped, so a copy may
    /// be hidden: the install is refused as for a copy no manager owns.
    pub(super) bad_path: bool,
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

use super::log::hides_text;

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

/// Where a package manager may be: the fixed locations of its distribution, and nowhere else.
fn fixed_location(manager: PackageManager, path: &str) -> Option<()> {
    let allowed: &[&str] = match manager {
        PackageManager::Apt => &["/usr/bin/apt-get", "/bin/apt-get"],
        PackageManager::Dnf => &["/usr/bin/dnf", "/bin/dnf"],
        PackageManager::Yum => &["/usr/bin/yum", "/bin/yum"],
        PackageManager::Zypper => &["/usr/bin/zypper", "/bin/zypper"],
        PackageManager::Apk => &["/sbin/apk", "/usr/sbin/apk"],
        PackageManager::Pacman => &["/usr/bin/pacman", "/bin/pacman"],
        PackageManager::Pkg => &["/usr/sbin/pkg", "/sbin/pkg"],
        PackageManager::Port => &["/opt/local/bin/port"],
    };
    allowed.contains(&path).then_some(())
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
    untrusted: Vec<PackageManager>,
    ambiguous: Vec<PackageManager>,
    bad_path: bool,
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
            "bad" if a.is_empty() && b.is_empty() => self.bad_path = true,
            "untrusted" => {
                let manager = PackageManager::from_program(a)?;
                fixed_location(manager, b)?;
                self.untrusted.push(manager);
            }
            "manager" => {
                let path = program_path(b)?;
                if a == "brew" {
                    if self.homebrew {
                        return None;
                    }
                    self.homebrew = true;
                } else {
                    let manager = PackageManager::from_program(a)?;
                    fixed_location(manager, &path)?;
                    match self.managers.iter().find(|(m, _)| *m == manager) {
                        // The same record twice says nothing new.
                        Some((_, known)) if *known == path => {}
                        // Two different executables for one manager: which one owns the system
                        // is not known, and the plan says so.
                        Some(_) => {
                            if !self.ambiguous.contains(&manager) {
                                self.ambiguous.push(manager);
                            }
                        }
                        None => self.managers.push((manager, path)),
                    }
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
                match self.tmux.iter().find(|t| t.path == path) {
                    // The same fact twice says nothing new. Two facts that disagree about a
                    // path are not a read to trust.
                    Some(known) if known.owned == owned => {}
                    Some(_) => return None,
                    None => self.tmux.push(TmuxCopy { path, owned }),
                }
            }
            _ => return None,
        }
        Some(())
    }
}

/// The lines of `text` between the begin line and the end line that carry `token`: what the
/// shell printed before the first or after the second is not part of the read. `None` when the
/// frame is not there, or is there twice.
pub(super) fn framed<'a>(text: &'a str, token: &str) -> Option<impl Iterator<Item = &'a str>> {
    let begin = format!("tauminus-begin {token}");
    let end = format!("tauminus-end {token}");
    let mut lines = text.lines();
    lines.find(|l| *l == begin)?;
    let mut inside = Vec::new();
    let mut closed = false;
    for line in lines.by_ref() {
        if line == end {
            closed = true;
            break;
        }
        inside.push(line);
    }
    (closed && !inside.contains(&begin.as_str())).then(|| inside.into_iter())
}

/// Reads the output of [`script`]. Any line outside the records above, a repeated fact, or a
/// missing account fails the read (`None`).
pub(super) fn parse(bytes: &[u8], token: &str) -> Option<HostFacts> {
    if bytes.len() > FACTS_CAP {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let mut draft = Draft::default();
    for (i, line) in framed(text, token)?.enumerate() {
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
        untrusted: draft.untrusted,
        ambiguous: draft.ambiguous,
        bad_path: draft.bad_path,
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
    if facts.bad_path || facts.tmux.iter().any(|t| !t.owned) {
        return Err(Refusal::ManagedOutside);
    }
    if !facts.tmux.is_empty() && known {
        return Err(Refusal::AlreadyInstalled);
    }
    let (manager, path) = match pick_manager(facts) {
        Err(Refusal::NoMethod) if !facts.untrusted.is_empty() => {
            return Err(Refusal::UntrustedProgram);
        }
        picked => picked?,
    };
    if facts.ambiguous.contains(&manager) {
        return Err(Refusal::AmbiguousManager);
    }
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
            // Homebrew is the only manager: Tauminus offers its manual way and runs nothing.
            (None, true) => Err(Refusal::HomebrewManual),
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
        // A Mac whose only manager is Homebrew names how to install with it, by hand.
        .or_else(|| {
            (facts.os == Os::Darwin
                && facts.homebrew
                && !facts
                    .managers
                    .iter()
                    .any(|(m, _)| *m == PackageManager::Port))
            .then_some(MANUAL_HOMEBREW)
        })
}

/// The read-only check that no package manager is running, used to confirm that a stopped
/// install is gone. Process names are matched whole, by name only, and nothing is signalled.
///
/// `root` is the privilege the installer ran with. The listing is read once, with the owner of
/// each process, and it must show a process of that privilege with a command name before it is
/// believed: a root installer needs a root-owned process in view, and an installer that ran as
/// the account needs one of the account's own. A view that shows only other privileges (hidepid
/// leaves the account its own processes, a user-owned init shows process 1) cannot see the
/// installer, so the answer is unknown. Any shape or matcher failure is unknown too.
pub(super) fn idle_script(root: bool) -> String {
    let mut names: Vec<&str> = PackageManager::ALL.iter().map(|m| m.program()).collect();
    names.extend(["apt", "dpkg", "rpm"]);
    let proof = if root {
        r#"$1 == "root" && NF >= 3"#
    } else {
        // The account's own name, as `ps` prints it: cut at eight characters with a `+`.
        r#"{ u = $1; sub(/[+]$/, "", u) } u != "" && NF >= 3 && index(me, u) == 1 && u != "root""#
    };
    format!(
        r#"export LC_ALL=C
# The first word after the script is the token of this check, and the second the pid of the
# installer when the run recorded it (digits only, else it is ignored).
tok=${{1:-}}
pid=${{2:-}}
case $pid in ''|*[!0-9]*) pid='';; esac
printf 'tauminus-begin %s\n' "$tok"
say() {{ printf '%s\ntauminus-end %s\n' "$1" "$tok"; exit 0; }}
# With the pid, the answer is the pid's: a process of that number exists or it does not, whatever
# any process is named and whoever owns it. Only a ps that can show pid 1 is believed. The listing
# below is then a check that can hold the slot and never free it.
only_holds=''
if [ -n "$pid" ]; then
  only_holds=1
  p1=$(ps -p 1 -o pid= 2>/dev/null)
  set -- $p1
  if [ "$#" = 1 ] && [ "$1" = 1 ]; then
    got=$(ps -p "$pid" -o pid= 2>/dev/null)
    set -- $got
    case "$#:${{1:-}}" in "1:$pid") say busy;; "0:") say idle;; *) say unknown;; esac
  fi
fi
me=$(id -un 2>/dev/null) || me=''
# One listing of every process with its owner, pid and command name, read once. It is both the
# proof that the view reaches the installer's privilege and the text the manager names are
# matched against. The columns are separate headerless `-o` options: a BSD ps reads the comma
# form as one column with a custom header. A ps that lacks `-A` or the headerless form
# (BusyBox) is read through its plain form.
list=$(ps -A -o user= -o pid= -o comm= 2>/dev/null) || list=''
if [ -z "$list" ]; then list=$(ps -o user,pid,comm 2>/dev/null | awk 'NR > 1') || list=''; fi
if [ -z "$list" ]; then say unknown; fi
# Every line must be an owner, a numeric pid and a name; anything else is not a listing we read.
if ! printf '%s
' "$list" | awk 'NF < 3 || $2 !~ /^[0-9]+$/ {{ bad = 1 }} END {{ exit bad }}'; then say unknown; fi
if ! printf '%s
' "$list" | awk -v me="$me" '{proof} {{ ok = 1 }} END {{ exit !ok }}'; then say unknown; fi
names=$(printf '%s
' "$list" | awk '{{ $1 = ""; $2 = ""; sub(/^ +/, ""); n = split($0, a, "/"); print a[n] }}') || {{ say unknown; }}
printf '%s
' "$names" | grep -q -x -E '{names}'
case $? in 0) say busy;; 1) if [ -n "$only_holds" ]; then say unknown; else say idle; fi;; *) say unknown;; esac
"#,
        proof = proof,
        names = names.join("|"),
    )
}

/// `Some(true)` when no package manager runs, `Some(false)` when one does, `None` when the
/// answer is not one of the three words.
pub(super) fn parse_idle(bytes: &[u8], token: &str) -> Option<bool> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut inside = framed(text, token)?;
    let answer = inside.next()?;
    if inside.next().is_some() {
        return None;
    }
    match answer {
        "idle" => Some(true),
        "busy" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    /// The answer of the idle script, framed like [`parse`] frames hand-written records.
    fn parse_idle(bytes: &[u8]) -> Option<bool> {
        let text = String::from_utf8_lossy(bytes);
        if text.starts_with("tauminus-begin ") {
            super::parse_idle(bytes, "")
        } else {
            super::parse_idle(
                format!(
                    "tauminus-begin \n{}\ntauminus-end \n",
                    text.trim_end_matches('\n')
                )
                .as_bytes(),
                "",
            )
        }
    }

    /// The read of a script that ran with no token, or of hand-written records, which are framed
    /// here so each test can say only what it is about.
    fn parse(bytes: &[u8]) -> Option<HostFacts> {
        let text = String::from_utf8_lossy(bytes);
        if text.starts_with("tauminus-begin ") {
            super::parse(bytes, "")
        } else {
            super::parse(
                format!("tauminus-begin \n{text}tauminus-end \n").as_bytes(),
                "",
            )
        }
    }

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
            untrusted: Vec::new(),
            ambiguous: Vec::new(),
            bad_path: false,
            sudo,
            tmux: Vec::new(),
        }
    }

    #[test]
    fn the_idle_check_names_only_managers_and_signals_nothing() {
        let text = idle_script(true);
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
            "install", "update", "upgrade", " add ", " rm ", "> /", ">>", "tee",
        ] {
            assert!(!text.contains(banned), "{banned}");
        }
        // The one command that asks the host to act is `sudo -n true`, which runs nothing.
        assert_eq!(text.matches("-n true").count(), 1);
        assert!(text.contains("\"$T$S\" -n true"));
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
            format!("{base}tmux\t/usr/bin/tmux\towned\ntmux\t/usr/bin/tmux\tmanual\n"),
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
    fn a_mac_with_only_homebrew_gets_the_manual_way_and_never_a_method() {
        let mut host = facts(Os::Darwin, 501, Sudo::NeedsPassword, &[]);
        host.homebrew = true;
        // Whoever the account is, nothing is installed through Homebrew by Tauminus.
        for uid in [501, 0] {
            host.uid = uid;
            assert_eq!(
                decide(&host, InstallRuntime::Tmux, false).unwrap_err(),
                Refusal::HomebrewManual,
                "uid {uid}"
            );
        }
        assert_eq!(manual_for(&host), Some("brew install tmux"));
        // MacPorts beside it is the same ambiguity as before, and MacPorts alone is a method.
        host.managers
            .push((PackageManager::Port, "/opt/local/bin/port".into()));
        assert_eq!(
            decide(&host, InstallRuntime::Tmux, false).unwrap_err(),
            Refusal::AmbiguousManager
        );
        host.homebrew = false;
        host.uid = 0;
        assert!(decide(&host, InstallRuntime::Tmux, false).is_ok());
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

    /// Runs the real scripts against stub programs, with only the stubs and a few plain tools
    /// on `PATH`. Nothing here reads or changes the machine's own package database.
    #[cfg(unix)]
    struct Sandbox {
        dir: std::path::PathBuf,
    }

    #[cfg(unix)]
    impl Sandbox {
        fn new(name: &str) -> Self {
            use std::os::unix::fs::symlink;
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let unique = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let dir = std::env::temp_dir().join(format!(
                "tauminus-facts-{}-{unique}-{name}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("path")).unwrap();
            std::fs::create_dir_all(dir.join("home")).unwrap();
            for tool in [
                "id",
                "uname",
                "grep",
                "awk",
                "cut",
                "sed",
                "head",
                "md5sum",
                "sha256sum",
                "find",
                "readlink",
            ] {
                let found = ["/usr/bin", "/bin"]
                    .iter()
                    .map(|d| std::path::Path::new(d).join(tool))
                    .find(|p| p.exists())
                    .unwrap_or_else(|| panic!("{tool} is missing on this machine"));
                symlink(found, dir.join("path").join(tool)).unwrap();
            }
            Self { dir }
        }

        fn stub(&self, name: &str, body: &str) -> String {
            use std::os::unix::fs::PermissionsExt;
            let path = self.dir.join("path").join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path.to_str().unwrap().to_owned()
        }

        fn run(&self, script: &str) -> String {
            self.run_with(script, &[])
        }

        #[expect(
            clippy::disallowed_methods,
            reason = "a test runs a fixed script once, with no async runtime to block"
        )]
        fn run_with(&self, script: &str, args: &[&str]) -> String {
            use std::os::unix::fs::MetadataExt;
            // The read looks for the manager and sudo under a root prefix, and trusts files owned
            // by the account that made them: the sandbox is not root's.
            let owner = std::fs::metadata(&self.dir).unwrap().uid();
            let script = script
                .replacen("T=''", &format!("T='{}'", self.dir.display()), 1)
                .replacen("U=0", &format!("U={owner}"), 1);
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(script)
                .args(args)
                .env_clear()
                .env("PATH", self.dir.join("path"))
                .env("HOME", self.dir.join("home"))
                .output()
                .unwrap();
            // The pid a step announces is the run's business, not what the tests compare.
            String::from_utf8(out.stdout)
                .unwrap()
                .split_inclusive('\n')
                .filter(|line| !line.starts_with("tauminus-pid "))
                .collect()
        }

        /// The answer of an idle check: what is between its frame lines.
        fn idle(&self, script: &str) -> String {
            self.idle_of(script, &[])
        }

        /// The same, for an installer whose pid the run recorded.
        fn idle_pid(&self, script: &str, pid: &str) -> String {
            self.idle_of(script, &["tauminus", "tok", pid])
        }

        fn idle_of(&self, script: &str, args: &[&str]) -> String {
            let out = self.run_with(script, args);
            let lines: Vec<&str> = out.lines().collect();
            let end = lines
                .iter()
                .position(|l| l.starts_with("tauminus-end "))
                .unwrap_or(0);
            lines
                .get(1..end)
                .map(|inside| inside.join("\n"))
                .unwrap_or_default()
        }
    }

    #[cfg(unix)]
    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// What a manager's records and checks say about the tmux path.
    #[cfg(unix)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Evidence {
        /// A recorded checksum for the path, and the file matches it.
        Positive,
        /// A recorded checksum for the path, and the file differs: it was replaced.
        Replaced,
        /// The package carries no checksum record at all, though the file is its own.
        NoRecord,
        /// The record exists but does not mention this path.
        PathNotListed,
        /// The tools print nothing and fail.
        ToolsFail,
    }

    #[cfg(unix)]
    const EVIDENCE: [Evidence; 5] = [
        Evidence::Positive,
        Evidence::Replaced,
        Evidence::NoRecord,
        Evidence::PathNotListed,
        Evidence::ToolsFail,
    ];

    /// The digest `tool` prints for `file`, through the sandbox's own tools.
    #[cfg(unix)]
    fn digest_of(box_: &Sandbox, tool: &str, file: &str) -> String {
        box_.run(&format!("{tool} {file} | cut -d ' ' -f1"))
            .trim()
            .to_owned()
    }

    /// Installs the stubs of `manager` that claim `tmux`, answering as `evidence` says. A
    /// manager the code has no positive check for (apk, port) answers as a database that names
    /// the package and a verification that passes, which still never proves the file.
    #[cfg(unix)]
    #[expect(clippy::too_many_lines, reason = "one stub per manager, side by side")]
    fn install_manager(box_: &Sandbox, manager: &str, tmux: &str, evidence: Evidence) {
        let other = "/some/other/file";
        let wrong = "0".repeat(32);
        match manager {
            "dpkg" => {
                box_.stub(
                    "dpkg",
                    "case \"$1\" in -S) echo \"tmux: $2\";; esac; exit 0",
                );
                let good = digest_of(box_, "md5sum", tmux);
                let listed = match evidence {
                    Evidence::Positive => format!("{good}  {}", tmux.trim_start_matches('/')),
                    Evidence::Replaced => format!("{wrong}  {}", tmux.trim_start_matches('/')),
                    _ => format!("{good}  {}", other.trim_start_matches('/')),
                };
                let file = box_.dir.join("md5sums");
                std::fs::write(&file, format!("{listed}\n")).unwrap();
                let control = match evidence {
                    Evidence::NoRecord => String::new(),
                    Evidence::ToolsFail => "exit 1".to_owned(),
                    _ => format!("echo {}", file.display()),
                };
                box_.stub(
                    "dpkg-query",
                    &format!("case \"$1\" in --control-path) {control};; esac; exit 0"),
                );
            }
            "rpm" => {
                let (header, verify) = match evidence {
                    Evidence::Positive => {
                        (format!("{tmux}\\t3f2a"), format!(".........    {tmux}"))
                    }
                    Evidence::Replaced => {
                        (format!("{tmux}\\t3f2a"), format!("S.5....T.    {tmux}"))
                    }
                    // Nothing recorded for the path, though the verification shows it clean.
                    Evidence::NoRecord => (format!("{tmux}\\t"), format!(".........    {tmux}")),
                    Evidence::PathNotListed => {
                        (format!("{other}\\t3f2a"), format!(".........    {other}"))
                    }
                    Evidence::ToolsFail => (String::new(), String::new()),
                };
                let fail = if evidence == Evidence::ToolsFail {
                    "exit 1"
                } else {
                    "true"
                };
                box_.stub(
                    "rpm",
                    &format!(
                        "case \"$1\" in -qf) if [ \"$2\" = --qf ]; then {fail}; printf '{header}\\n'; fi;; -Vvf) {fail}; printf '{verify}\\n';; esac; exit 0"
                    ),
                );
            }
            "pacman" => {
                let (out, code) = match evidence {
                    Evidence::Positive => ("tmux: 100 total files, 0 altered files".to_owned(), 0),
                    Evidence::Replaced => ("tmux: 100 total files, 1 altered files".to_owned(), 1),
                    Evidence::NoRecord => (
                        "warning: tmux: no mtree file\\ntmux: 100 total files, 0 altered files"
                            .to_owned(),
                        0,
                    ),
                    Evidence::PathNotListed => (String::new(), 0),
                    Evidence::ToolsFail => (String::new(), 1),
                };
                box_.stub(
                    "pacman",
                    &format!(
                        "case \"$1\" in -Qo) echo \"$2 is owned by tmux 3.3\";; -Qoq) echo tmux;; -Qkk) printf '{out}\\n'; exit {code};; esac; exit 0"
                    ),
                );
            }
            "pkg" => {
                let good = digest_of(box_, "sha256sum", tmux);
                let listed = match evidence {
                    Evidence::Positive => format!("{tmux} {good}"),
                    Evidence::Replaced => format!("{tmux} {}", "0".repeat(64)),
                    Evidence::NoRecord => format!("{tmux} "),
                    Evidence::PathNotListed => format!("{other} {good}"),
                    Evidence::ToolsFail => String::new(),
                };
                let fail = if evidence == Evidence::ToolsFail {
                    "exit 1"
                } else {
                    "true"
                };
                box_.stub("sha256", "sha256sum \"$2\" | cut -d ' ' -f1");
                box_.stub(
                    "pkg",
                    &format!(
                        "case \"$1\" in which) if [ \"$2\" = -q ]; then echo tmux-3.3a; else echo \"$2 was installed by package tmux-3.3a\"; fi;; query) {fail}; printf '{listed}\\n';; esac; exit 0"
                    ),
                );
            }
            "apk" => {
                box_.stub(
                    "apk",
                    "case \"$1\" in info) echo \"$3 is owned by tmux-3.3a-r0\";; esac; exit 0",
                );
            }
            "port" => {
                box_.stub(
                    "port",
                    "case \"$1\" in provides) echo \"$2 is provided by: tmux\";; esac; exit 0",
                );
            }
            other => panic!("{other}"),
        }
    }

    #[cfg(unix)]
    fn tmux_record(manager: &str, evidence: Evidence) -> (Option<HostFacts>, String) {
        let box_ = Sandbox::new(&format!("{manager}-{evidence:?}"));
        let tmux = box_.stub("tmux", "exit 0");
        install_manager(&box_, manager, &tmux, evidence);
        let output = box_.run(&sandboxed(&script()));
        let record = output
            .lines()
            .find(|l| l.starts_with("tmux\t") && l.contains(&tmux))
            .unwrap_or_else(|| panic!("no tmux record in {output:?}"))
            .rsplit('\t')
            .next()
            .unwrap()
            .to_owned();
        (parse(output.as_bytes()), record)
    }

    /// The managers with a positive check. The others (apk, port) have none here.
    #[cfg(unix)]
    const CHECKED: [&str; 4] = ["dpkg", "rpm", "pacman", "pkg"];

    #[cfg(unix)]
    #[test]
    fn only_affirmative_checksum_evidence_for_the_path_makes_a_package_copy_owned() {
        for manager in CHECKED {
            for evidence in EVIDENCE {
                let (_, record) = tmux_record(manager, evidence);
                let want = if evidence == Evidence::Positive {
                    "owned"
                } else {
                    "manual"
                };
                assert_eq!(record, want, "{manager} {evidence:?}");
            }
        }
        // A manager with no way to produce positive evidence never owns a copy.
        for manager in ["apk", "port"] {
            let (_, record) = tmux_record(manager, Evidence::Positive);
            assert_eq!(record, "manual", "{manager}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_package_path_without_affirmative_evidence_is_never_offered_a_repair() {
        for manager in CHECKED.into_iter().chain(["apk", "port"]) {
            for evidence in EVIDENCE {
                let (facts, _) = tmux_record(manager, evidence);
                let mut facts = facts
                    .unwrap_or_else(|| panic!("{manager} {evidence:?}: the read did not parse"));
                // The managers that are stubs by name were found by the read; the others (dpkg and
                // rpm) need the front-end manager of their family.
                if facts.managers.is_empty() {
                    facts
                        .managers
                        .push((PackageManager::Apt, "/usr/bin/apt-get".into()));
                }
                facts.sudo = Sudo::Passwordless;
                // The sandbox reports this machine's OS; `pkg` is the method of FreeBSD only.
                if manager == "pkg" {
                    facts.os = Os::FreeBsd;
                    facts.managers = vec![(PackageManager::Pkg, "/usr/sbin/pkg".into())];
                }
                // The inventory does not list a tmux (`known` false): the stale case, where a
                // repair is offered only for a copy the manager owns and the file still matches.
                let decided = decide(&facts, InstallRuntime::Tmux, false);
                if evidence == Evidence::Positive && CHECKED.contains(&manager) {
                    assert!(
                        decided.is_ok(),
                        "{manager}: a clean file offers the repair: {decided:?}"
                    );
                } else {
                    assert_eq!(
                        decided.unwrap_err(),
                        Refusal::ManagedOutside,
                        "{manager} {evidence:?}"
                    );
                }
            }
        }
    }

    /// A `ps` stub. `procps` answers the headerless forms (separate `-o user= -o pid= -o comm=`
    /// and the comma form) with `listing`, one `user pid name` row per line, and the older
    /// pid-only and name-only forms with a view that still shows process 1. `freebsd` answers
    /// the separate form the same way and reads the comma form as ONE column with a custom
    /// header, as a BSD `ps` does. `busybox` refuses the headerless forms and answers the plain
    /// one (a header, then `listing`). `fails` exits 1 with no output.
    #[cfg(unix)]
    fn ps_stub(box_: &Sandbox, kind: &str, listing: &str) {
        let rows = listing.replace('\n', "\\n");
        let first_column = listing
            .lines()
            .filter_map(|l| l.split_whitespace().next())
            .collect::<Vec<_>>()
            .join("\\n");
        let separate = "*user=\\ -o\\ pid=\\ -o\\ comm=*";
        let body = match kind {
            "procps" => format!(
                "case \"$*\" in {separate}|*user=,pid=,comm=*) printf '{rows}\\n';; *pid=*) printf '    1\\n  500\\n';; *comm=*) printf 'sh\\nps\\n';; *) exit 1;; esac"
            ),
            "freebsd" => format!(
                "case \"$*\" in {separate}) printf '{rows}\\n';; *user=,pid=,comm=*) printf ',pid=,comm=\\n{first_column}\\n';; *) exit 1;; esac"
            ),
            "busybox" => format!(
                "case \"$*\" in *user,pid,comm*) printf 'USER  PID COMMAND\\n{rows}\\n';; *) exit 1;; esac"
            ),
            "fails" => "exit 1".to_owned(),
            other => panic!("{other}"),
        };
        box_.stub("ps", &body);
    }

    /// The name of the account the sandbox runs as.
    #[cfg(unix)]
    fn account(box_: &Sandbox) -> String {
        box_.run("id -un").trim().to_owned()
    }

    #[cfg(unix)]
    #[test]
    fn a_stop_check_reads_idle_or_busy_only_from_a_listing_that_reaches_the_installer() {
        for kind in ["procps", "freebsd", "busybox"] {
            // A root installer: root's processes are in view.
            let seen = "root 1 init\nroot 20 sh\nweb 500 sh";
            let busy = "root 1 init\nroot 20 /sbin/apk\nweb 500 sh";
            for (listing, want) in [(seen, "idle"), (busy, "busy")] {
                let b = Sandbox::new(&format!("ps-{kind}-root-{want}"));
                ps_stub(&b, kind, listing);
                assert_eq!(
                    b.idle(&idle_script(true)).trim(),
                    want,
                    "{kind} root {want}"
                );
            }
            // An installer that ran as the account: the account's own processes are in view.
            for (name, want) in [("sh", "idle"), ("make", "idle"), ("apk", "busy")] {
                let b = Sandbox::new(&format!("ps-{kind}-own-{name}"));
                let me = account(&b);
                ps_stub(
                    &b,
                    kind,
                    &format!("root 1 init\n{me} 500 {name}\n{me} 501 ps"),
                );
                assert_eq!(
                    b.idle(&idle_script(false)).trim(),
                    want,
                    "{kind} own {name}"
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_freebsd_listing_reads_idle_and_busy_for_pkg() {
        // The BSD `ps` reads the comma form as one column, so only separate `-o` options work.
        for (listing, want) in [
            ("root 1 init\nroot 20 sh\nweb 500 sh", "idle"),
            ("root 1 init\nroot 20 pkg\nweb 500 sh", "busy"),
        ] {
            let b = Sandbox::new(&format!("ps-freebsd-pkg-{want}"));
            ps_stub(&b, "freebsd", listing);
            assert_eq!(b.idle(&idle_script(true)).trim(), want, "{listing}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_stop_check_that_cannot_see_the_installers_privilege_reads_unknown() {
        for kind in ["procps", "freebsd", "busybox"] {
            // The account owns process 1 (a container with a user-owned init) and hidepid hides
            // every root process: the listing shows process 1 and could not show a root apk.
            let b = Sandbox::new(&format!("ps-{kind}-userinit"));
            let me = account(&b);
            ps_stub(&b, kind, &format!("{me} 1 init\n{me} 500 sh\n{me} 501 ps"));
            let answer = b.idle(&idle_script(true));
            assert_eq!(
                answer.trim(),
                "unknown",
                "{kind} user-owned init: {answer:?}"
            );
            assert_eq!(parse_idle(answer.as_bytes()), None);
            // Root only in view, for an installer that ran as the account.
            let b = Sandbox::new(&format!("ps-{kind}-rootonly"));
            ps_stub(&b, kind, "root 1 init\nroot 20 sh");
            assert_eq!(
                b.idle(&idle_script(false)).trim(),
                "unknown",
                "{kind} root only"
            );
            // Shapes that are not a listing: a nameless row, a pid that is not a number, no rows.
            for (name, rows) in [
                ("nameless", "root 1\nroot 20 sh"),
                ("pid", "root one init"),
                ("empty", ""),
            ] {
                let b = Sandbox::new(&format!("ps-{kind}-{name}"));
                ps_stub(&b, kind, rows);
                assert_eq!(
                    b.idle(&idle_script(true)).trim(),
                    "unknown",
                    "{kind} {name}"
                );
            }
        }
        // A ps that errors, and no ps at all.
        let fails = Sandbox::new("ps-fails");
        ps_stub(&fails, "fails", "");
        assert_eq!(fails.idle(&idle_script(true)).trim(), "unknown");
        let none = Sandbox::new("ps-none");
        assert_eq!(none.idle(&idle_script(true)).trim(), "unknown");
    }

    /// The script without the two absolute places packages put tmux in (`/usr/bin`, `/bin`): a
    /// sandbox test must not see the tmux of the machine it runs on. The place list is checked
    /// on its own, so the production text still names them.
    #[cfg(unix)]
    fn sandboxed(script: &str) -> String {
        assert!(script.contains("/usr/bin/tmux /bin/tmux "));
        script.replacen("/usr/bin/tmux /bin/tmux ", "", 1)
    }

    /// Runs the guarded step script with `words` as the step, in a subshell, and answers what it
    /// printed and its exit status.
    #[cfg(unix)]
    fn guarded_run(box_: &Sandbox, words: &str) -> (String, i32) {
        let script = sandboxed(&guarded_step_script());
        let out = box_.run(&format!("( set -- {words}; {script} ); echo rc=$?"));
        let (text, rc) = out.rsplit_once("rc=").unwrap();
        (text.to_owned(), rc.trim().parse().unwrap())
    }

    #[cfg(unix)]
    #[test]
    fn a_writing_step_runs_only_when_no_tmux_on_the_host_is_a_manual_copy() {
        // No tmux at all: the step runs.
        let none = Sandbox::new("guard-none");
        none.stub("ran", "echo ran");
        assert_eq!(guarded_run(&none, "ran"), ("ran\n".to_owned(), 0));
        // A tmux the package manager owns and whose file matches: the step runs.
        for manager in CHECKED {
            let owned = Sandbox::new(&format!("guard-owned-{manager}"));
            owned.stub("ran", "echo ran");
            let tmux = owned.stub("tmux", "exit 0");
            install_manager(&owned, manager, &tmux, Evidence::Positive);
            assert_eq!(
                guarded_run(&owned, "ran"),
                ("ran\n".to_owned(), 0),
                "{manager}"
            );
        }
        // A tmux that appeared outside any manager, or that replaced the packaged file, or whose
        // evidence is missing: the step does not run and the exit says why.
        for manager in CHECKED {
            for evidence in EVIDENCE {
                if evidence == Evidence::Positive {
                    continue;
                }
                let box_ = Sandbox::new(&format!("guard-{manager}-{evidence:?}"));
                box_.stub("ran", "echo ran");
                let tmux = box_.stub("tmux", "exit 0");
                install_manager(&box_, manager, &tmux, evidence);
                let (text, rc) = guarded_run(&box_, "ran");
                assert_eq!(rc, MANAGED_OUTSIDE_EXIT, "{manager} {evidence:?}");
                assert!(!text.contains("ran\n") && text.contains("tauminus-managed-outside"));
            }
        }
        let manual = Sandbox::new("guard-manual");
        manual.stub("ran", "echo ran");
        std::fs::create_dir_all(manual.dir.join("home/.local/bin")).unwrap();
        let path = manual.dir.join("home/.local/bin/tmux");
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        std::os::unix::fs::PermissionsExt::set_mode(
            &mut std::fs::metadata(&path).unwrap().permissions(),
            0o755,
        );
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let (text, rc) = guarded_run(&manual, "ran");
        assert_eq!(rc, MANAGED_OUTSIDE_EXIT);
        assert!(!text.contains("ran\n"));
    }

    /// A file at `$HOME/.local/bin/tmux` with `mode`, which this account may or may not be able to
    /// run or read.
    #[cfg(unix)]
    fn tmux_with_mode(box_: &Sandbox, mode: u32) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = box_.dir.join("home/.local/bin");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tmux");
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn a_tmux_this_account_cannot_run_or_read_still_stops_a_writing_step() {
        // Root-only files (0700, 0600, 0000) that a login account cannot execute: they exist, so
        // the step does not run and nothing is overwritten.
        for mode in [0o700, 0o600, 0o000] {
            let b = Sandbox::new(&format!("guard-mode-{mode:o}"));
            b.stub("ran", "echo ran");
            let path = tmux_with_mode(&b, mode);
            let (text, rc) = guarded_run(&b, "ran");
            assert_eq!(rc, MANAGED_OUTSIDE_EXIT, "mode {mode:o}: {text:?}");
            assert!(!text.contains("ran\n"), "mode {mode:o}");
            // A symlink that points nowhere is a path a package would replace as well.
            std::fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(b.dir.join("missing"), &path).unwrap();
            let dangling = guarded_run(&b, "ran");
            assert_eq!(
                dangling.1, MANAGED_OUTSIDE_EXIT,
                "dangling link {dangling:?}"
            );
        }
        // The facts read lists it as a manual copy too, so no plan is offered.
        let b = Sandbox::new("facts-mode-0700");
        tmux_with_mode(&b, 0o700);
        let output = b.run(&sandboxed(&script()));
        let facts = parse(output.as_bytes()).unwrap_or_else(|| panic!("{output:?}"));
        assert_eq!(facts.tmux.len(), 1);
        assert!(!facts.tmux[0].owned);
    }

    /// A packaged tmux under two spellings, the way merged-/usr Debian has `/bin/tmux` and
    /// `/usr/bin/tmux` (here `$HOME/bin` and `$HOME/.local/bin`, two of the places the scripts
    /// look in). `real` is the directory that holds the file, and `link` the other spelling of it:
    /// a link to `real`. `recorded` is the one spelling the package database knows.
    #[cfg(unix)]
    fn aliased_tmux(name: &str, real: &str, link: &str, recorded: &str) -> Sandbox {
        let b = Sandbox::new(name);
        b.stub("ran", "echo ran");
        let home = b.dir.join("home");
        std::fs::create_dir_all(home.join(real)).unwrap();
        std::fs::create_dir_all(home.join(link).parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(home.join(real), home.join(link)).unwrap();
        let file = home.join(real).join("tmux");
        std::fs::write(&file, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        // The database lists only `recorded`: it answers `dpkg -S` for that spelling alone.
        let recorded_path = home.join(recorded).join("tmux");
        let good = digest_of(&b, "md5sum", file.to_str().unwrap());
        let md5s = b.dir.join("md5sums");
        std::fs::write(
            &md5s,
            format!(
                "{good}  {}\n",
                recorded_path.to_str().unwrap().trim_start_matches('/')
            ),
        )
        .unwrap();
        b.stub(
            "dpkg",
            &format!(
                "case \"$1\" in -S) [ \"$2\" = {p} ] && {{ echo \"tmux: $2\"; exit 0; }}; exit 1;; esac; exit 0",
                p = recorded_path.display()
            ),
        );
        b.stub(
            "dpkg-query",
            &format!(
                "case \"$1\" in --control-path) echo {};; esac; exit 0",
                md5s.display()
            ),
        );
        b
    }

    #[cfg(unix)]
    #[test]
    fn a_packaged_tmux_with_two_directory_spellings_is_one_owned_file() {
        // Merged /usr: `bin` is a link to `.local/bin`, or the other way round, and the database
        // knows one spelling. Whichever the scripts meet first, the one file is owned.
        for (real, link, recorded, name) in [
            (".local/bin", "bin", ".local/bin", "recorded-real"),
            (".local/bin", "bin", "bin", "recorded-link"),
            ("bin", ".local/bin", "bin", "recorded-real-2"),
            ("bin", ".local/bin", ".local/bin", "recorded-link-2"),
        ] {
            let b = aliased_tmux(&format!("alias-{name}"), real, link, recorded);
            let (text, rc) = guarded_run(&b, "ran");
            assert_eq!(
                (text.as_str(), rc),
                ("ran\n", 0),
                "{name}: a retry after a partial install"
            );
            // The read lists the one file once, as owned, so a repair is offered.
            let output = b.run(&sandboxed(&script()));
            let facts = parse(output.as_bytes()).unwrap_or_else(|| panic!("{output:?}"));
            assert_eq!(facts.tmux.len(), 1, "{name}: {output:?}");
            assert!(facts.tmux[0].owned, "{name}");
        }
    }

    /// Runs the facts script with `$HOME/.local/bin` on `PATH`, so `command -v tmux` finds the
    /// same path that the fixed list names too.
    #[cfg(unix)]
    fn facts_with_home_bin_on_path(b: &Sandbox) -> (String, Option<HostFacts>) {
        let script = format!("PATH=\"$PATH:$HOME/.local/bin\"; {}", sandboxed(&script()));
        let output = b.run(&script);
        let parsed = parse(output.as_bytes());
        (output, parsed)
    }

    #[cfg(unix)]
    #[test]
    fn a_packaged_path_the_shell_and_the_fixed_list_both_name_is_one_fact() {
        // Merged layout: the file has two spellings and the shell finds one of them.
        let b = aliased_tmux("dup-merged", ".local/bin", "bin", ".local/bin");
        let (output, facts) = facts_with_home_bin_on_path(&b);
        let facts = facts.unwrap_or_else(|| panic!("merged: {output:?}"));
        assert_eq!(facts.tmux.len(), 1, "{output:?}");
        assert!(facts.tmux[0].owned);
        assert_eq!(
            output.lines().filter(|l| l.starts_with("tmux\t")).count(),
            1,
            "{output:?}"
        );
        // Split layout: one file at one path, found by the shell and named by the list.
        let b = Sandbox::new("dup-split");
        let home = b.dir.join("home");
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        let file = home.join(".local/bin/tmux");
        std::fs::write(&file, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let good = digest_of(&b, "md5sum", file.to_str().unwrap());
        let md5s = b.dir.join("md5sums");
        std::fs::write(
            &md5s,
            format!(
                "{good}  {}\n",
                file.to_str().unwrap().trim_start_matches('/')
            ),
        )
        .unwrap();
        b.stub(
            "dpkg",
            &format!(
                "case \"$1\" in -S) [ \"$2\" = {p} ] && {{ echo \"tmux: $2\"; exit 0; }}; exit 1;; esac; exit 0",
                p = file.display()
            ),
        );
        b.stub(
            "dpkg-query",
            &format!(
                "case \"$1\" in --control-path) echo {};; esac; exit 0",
                md5s.display()
            ),
        );
        let (output, facts) = facts_with_home_bin_on_path(&b);
        let facts = facts.unwrap_or_else(|| panic!("split: {output:?}"));
        assert_eq!(facts.tmux.len(), 1, "{output:?}");
        assert!(facts.tmux[0].owned);
        assert_eq!(
            output.lines().filter(|l| l.starts_with("tmux\t")).count(),
            1,
            "{output:?}"
        );
    }

    #[test]
    fn an_identical_duplicate_fact_collapses_and_a_conflicting_one_fails_the_read() {
        let base = "uid\t1000\t\nuser\tdeploy\t\nos\tLinux\t\nsudo\tyes\t\n";
        let same = format!("{base}tmux\t/usr/bin/tmux\towned\ntmux\t/usr/bin/tmux\towned\n");
        let parsed = parse(same.as_bytes()).expect("an identical duplicate is tolerated");
        assert_eq!(parsed.tmux.len(), 1);
        assert!(parsed.tmux[0].owned);
        // The same path with two verdicts is not a read to trust, either order.
        for pair in [("owned", "manual"), ("manual", "owned")] {
            let text = format!(
                "{base}tmux\t/usr/bin/tmux\t{}\ntmux\t/usr/bin/tmux\t{}\n",
                pair.0, pair.1
            );
            assert!(parse(text.as_bytes()).is_none(), "{pair:?}");
        }
        // Two different paths stay two facts.
        let two = format!("{base}tmux\t/usr/bin/tmux\towned\ntmux\t/bin/tmux\towned\n");
        assert_eq!(parse(two.as_bytes()).unwrap().tmux.len(), 2);
    }

    /// A packaged tmux at `$HOME/.local/bin/tmux`, found first through a `PATH` directory whose
    /// name holds the text of another place as a whole word (a link to it), and a different,
    /// manual tmux at that other place. `other` names the manual copy's file, which the place
    /// `/usr/local/bin/tmux` of the scripts is moved to. Returns the sandbox, the `PATH` directory
    /// and the manual copy's path.
    #[cfg(unix)]
    fn packaged_alias_beside_a_manual_copy(name: &str, other: &str) -> (Sandbox, String, String) {
        let b = Sandbox::new(name);
        b.stub("ran", "echo ran");
        let manual = format!("{}/{other}", b.dir.display());
        std::fs::create_dir_all(std::path::Path::new(&manual).parent().unwrap()).unwrap();
        std::fs::write(&manual, "#!/bin/sh\n# manual\n").unwrap();
        std::fs::set_permissions(&manual, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        // The packaged file, recorded by the package manager under its own spelling.
        let home = b.dir.join("home/.local/bin");
        std::fs::create_dir_all(&home).unwrap();
        let packaged = home.join("tmux");
        std::fs::write(&packaged, "#!/bin/sh\n# packaged\n").unwrap();
        std::fs::set_permissions(
            &packaged,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let good = digest_of(&b, "md5sum", packaged.to_str().unwrap());
        let md5s = b.dir.join("md5sums");
        std::fs::write(
            &md5s,
            format!(
                "{good}  {}\n",
                packaged.to_str().unwrap().trim_start_matches('/')
            ),
        )
        .unwrap();
        b.stub(
            "dpkg",
            &format!(
                "case \"$1\" in -S) [ \"$2\" = {p} ] && {{ echo \"tmux: $2\"; exit 0; }}; exit 1;; esac; exit 0",
                p = packaged.display()
            ),
        );
        b.stub(
            "dpkg-query",
            &format!(
                "case \"$1\" in --control-path) echo {};; esac; exit 0",
                md5s.display()
            ),
        );
        // A link to it from a directory called `p <manual path> q`: its path holds ` <manual
        // path> ` between two spaces, and the shell finds it first.
        let dir = format!("{}/p {manual} q", b.dir.display());
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(&packaged, format!("{dir}/tmux")).unwrap();
        (b, dir, manual)
    }

    #[cfg(unix)]
    #[test]
    fn a_path_that_holds_another_as_text_never_hides_a_distinct_manual_copy() {
        for (name, other) in [("plain", "m/tmux"), ("glob", "m/t*x"), ("quote", "m/it's")] {
            let (b, dir, manual) =
                packaged_alias_beside_a_manual_copy(&format!("substring-{name}"), other);
            // The guard, with one fixed place moved to the manual copy and the link's directory
            // on `PATH`.
            let quoted = format!("'{}'", manual.replace('\'', "'\\''"));
            let guard =
                sandboxed(&guarded_step_script()).replacen("/usr/local/bin/tmux", &quoted, 1);
            let out = b.run(&format!(
                "PATH=\"$PATH:{dir}\"; ( set -- ran; {guard} ); echo rc=$?"
            ));
            let (text, rc) = out.rsplit_once("rc=").unwrap();
            assert_eq!(
                rc.trim(),
                MANAGED_OUTSIDE_EXIT.to_string(),
                "{name}: {text:?}"
            );
            assert!(!text.contains("ran\n"), "{name}");
            // Without the manual copy the link's path still has spaces in it: a path that could
            // forge a record is never printed or compared, and the host is refused as for a copy
            // no manager owns, for the packaged file and the manual one alike.
            std::fs::remove_file(&manual).unwrap();
            let out = b.run(&format!(
                "PATH=\"$PATH:{dir}\"; ( set -- ran; {guard} ); echo rc=$?"
            ));
            let (text, rc) = out.rsplit_once("rc=").unwrap();
            assert_eq!(
                (text, rc.trim()),
                ("tauminus-managed-outside\n", "97"),
                "{name}: a path with spaces is refused"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_manual_copy_is_still_refused_on_a_merged_or_a_split_usr_host() {
        // Merged: the same file under two spellings, and no package knows either.
        let b = aliased_tmux("alias-manual", ".local/bin", "bin", ".local/bin");
        b.stub("dpkg", "exit 1");
        let (text, rc) = guarded_run(&b, "ran");
        assert_eq!(rc, MANAGED_OUTSIDE_EXIT, "{text:?}");
        assert!(!text.contains("ran\n"));
        // Split: two different files in two real directories. The package owns the first, and a
        // manual copy sits in the second: it is refused.
        let b = Sandbox::new("split-manual");
        b.stub("ran", "echo ran");
        let home = b.dir.join("home");
        for dir in [".local/bin", "bin"] {
            std::fs::create_dir_all(home.join(dir)).unwrap();
            let file = home.join(dir).join("tmux");
            std::fs::write(&file, format!("#!/bin/sh\n# {dir}\n")).unwrap();
            std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                .unwrap();
        }
        let recorded = home.join(".local/bin/tmux");
        let good = digest_of(&b, "md5sum", recorded.to_str().unwrap());
        let md5s = b.dir.join("md5sums");
        std::fs::write(
            &md5s,
            format!(
                "{good}  {}\n",
                recorded.to_str().unwrap().trim_start_matches('/')
            ),
        )
        .unwrap();
        b.stub(
            "dpkg",
            &format!(
                "case \"$1\" in -S) [ \"$2\" = {p} ] && {{ echo \"tmux: $2\"; exit 0; }}; exit 1;; esac; exit 0",
                p = recorded.display()
            ),
        );
        b.stub(
            "dpkg-query",
            &format!(
                "case \"$1\" in --control-path) echo {};; esac; exit 0",
                md5s.display()
            ),
        );
        let (text, rc) = guarded_run(&b, "ran");
        assert_eq!(rc, MANAGED_OUTSIDE_EXIT, "{text:?}");
        let output = b.run(&sandboxed(&script()));
        let facts = parse(output.as_bytes()).unwrap_or_else(|| panic!("{output:?}"));
        assert_eq!(facts.tmux.len(), 2);
        assert_eq!(facts.tmux.iter().filter(|t| t.owned).count(), 1);
        // And the packaged file alone, on the same split host, runs the step.
        std::fs::remove_file(home.join("bin/tmux")).unwrap();
        assert_eq!(guarded_run(&b, "ran"), ("ran\n".to_owned(), 0));
    }

    #[cfg(unix)]
    #[test]
    fn a_privileged_step_runs_no_command_of_its_own_as_root() {
        // `md5sum` stands for a file only root can read: it refuses unless `sudo` ran it.
        let real = ["/usr/bin/md5sum", "/bin/md5sum"]
            .into_iter()
            .find(|p| std::path::Path::new(p).exists())
            .unwrap();
        let build = |name: &str, root_only: bool| {
            let b = Sandbox::new(name);
            b.stub("ran", "echo ran");
            let tmux = b.stub("tmux", "exit 0");
            install_manager(&b, "dpkg", &tmux, Evidence::Positive);
            if root_only {
                std::fs::remove_file(b.dir.join("path/md5sum")).unwrap();
                b.stub(
                    "md5sum",
                    &format!("[ \"${{AS_ROOT:-}}\" = 1 ] || {{ echo denied >&2; exit 1; }}; exec {real} \"$@\""),
                );
            }
            let log = b.dir.join("sudo.log");
            b.stub(
                "sudo",
                &format!(
                    "echo \"$*\" >> {}; shift; AS_ROOT=1 exec \"$@\"",
                    log.display()
                ),
            );
            (b, log)
        };
        // A copy the account can read and that checks out: the step runs, and the only command
        // that went through sudo is the planned one.
        let (b, log) = build("guard-readable", false);
        let (text, rc) = guarded_run(&b, "sudo -n ran");
        assert_eq!((text.as_str(), rc), ("ran\n", 0), "readable");
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "-n ran\n");
        // A copy only root can read gives no evidence without privilege and is refused: no
        // helper ran as root to look at it, and nothing went through sudo at all.
        let (b, log) = build("guard-root-only", true);
        let (text, rc) = guarded_run(&b, "sudo -n ran");
        assert_eq!(rc, MANAGED_OUTSIDE_EXIT, "{text:?}");
        assert_eq!(std::fs::read_to_string(&log).unwrap_or_default(), "");
    }

    #[cfg(unix)]
    #[test]
    fn a_matcher_that_fails_reads_unknown_never_idle() {
        // `grep` that errors (exit 2) must not read as "no manager found".
        let b = Sandbox::new("grep-fails");
        ps_stub(&b, "procps", "root 1 init\nroot 20 sh");
        std::fs::remove_file(b.dir.join("path").join("grep")).unwrap();
        b.stub("grep", "exit 2");
        assert_eq!(b.idle(&idle_script(true)).trim(), "unknown");
    }

    /// A shell with no HOME at all (a service account, a bare `env -i`) still reads the host: the
    /// script does not abort on an unset variable.
    #[cfg(unix)]
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "a test runs a fixed script once, with no async runtime to block"
    )]
    fn a_host_with_no_home_is_still_read() {
        let box_ = Sandbox::new("no-home");
        box_.stub("tmux", "exit 0");
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(sandboxed(&script()))
            .env_clear()
            .env("PATH", box_.dir.join("path"))
            .output()
            .unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        let facts = parse(text.as_bytes()).unwrap_or_else(|| panic!("unreadable: {text:?}"));
        // The loop over the tmux places ran to its end: the stub on PATH was found.
        assert_eq!(facts.tmux.len(), 1, "{text:?}");
    }

    /// Puts an executable at `path` under the sandbox's root, in a directory of mode `dir_mode`.
    #[cfg(unix)]
    fn place(box_: &Sandbox, path: &str, mode: u32, dir_mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        let file = box_.dir.join(path.trim_start_matches('/'));
        let dir = file.parent().unwrap();
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(&file, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(dir_mode)).unwrap();
    }

    #[cfg(unix)]
    fn read_of(box_: &Sandbox) -> HostFacts {
        let output = box_.run(&sandboxed(&script()));
        parse(output.as_bytes()).unwrap_or_else(|| panic!("unreadable: {output:?}"))
    }

    #[cfg(unix)]
    #[test]
    fn each_manager_is_found_at_its_fixed_location_and_nowhere_else() {
        let fixed = [
            (PackageManager::Apt, "/usr/bin/apt-get"),
            (PackageManager::Dnf, "/usr/bin/dnf"),
            (PackageManager::Yum, "/usr/bin/yum"),
            (PackageManager::Zypper, "/usr/bin/zypper"),
            (PackageManager::Apk, "/sbin/apk"),
            (PackageManager::Apk, "/usr/sbin/apk"),
            (PackageManager::Pacman, "/usr/bin/pacman"),
            (PackageManager::Pkg, "/usr/sbin/pkg"),
            (PackageManager::Port, "/opt/local/bin/port"),
        ];
        for (manager, path) in fixed {
            let box_ = Sandbox::new("fixed-manager");
            place(&box_, path, 0o755, 0o755);
            assert_eq!(read_of(&box_).managers, vec![(manager, path.to_owned())]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_manager_planted_early_on_path_is_ignored() {
        // The account can write /usr/local/bin and a directory early in PATH: a program named
        // apt-get there is not a package manager the host has, and is never run as root.
        let box_ = Sandbox::new("planted");
        box_.stub("apt-get", "exit 0");
        place(&box_, "/usr/local/bin/apt-get", 0o755, 0o775);
        let facts = read_of(&box_);
        assert_eq!(facts.managers, Vec::new());
        assert_eq!(facts.untrusted, Vec::new());
        // With nothing else to use, the host has no method, and the manual way is shown.
        let chosen = decide(&facts, InstallRuntime::Tmux, false);
        assert_eq!(chosen.unwrap_err(), Refusal::NoMethod);
    }

    #[cfg(unix)]
    #[test]
    fn a_manager_that_someone_but_root_can_change_is_refused() {
        // A group-writable file, a world-writable file and a file in a writable directory.
        for (mode, dir_mode) in [
            (0o775, 0o755),
            (0o757, 0o755),
            (0o755, 0o775),
            (0o755, 0o757),
        ] {
            let box_ = Sandbox::new("writable");
            place(&box_, "/usr/bin/apt-get", mode, dir_mode);
            let facts = read_of(&box_);
            assert_eq!(facts.managers, Vec::new(), "{mode:o} {dir_mode:o}");
            assert_eq!(facts.untrusted, vec![PackageManager::Apt]);
            assert_eq!(
                decide(&facts, InstallRuntime::Tmux, false).unwrap_err(),
                Refusal::UntrustedProgram
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_path_directory_named_like_records_forges_none() {
        // The directory's own name carries a tab and a line break: printed raw, its tmux path
        // would read as an owned copy and a manager record.
        let box_ = Sandbox::new("forged");
        let dir = box_.dir.join("q\towned\nmanager\tzypper\t/h/z\ntmux\t/x");
        std::fs::create_dir_all(&dir).unwrap();
        let tmux = dir.join("tmux");
        std::fs::write(&tmux, "#!/bin/sh\nexit 0\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let out = box_.run(&format!(
            "PATH=\"$PATH:{}\"; {}",
            dir.display(),
            sandboxed(&script())
        ));
        // Nothing of the directory's name reaches the output but the fixed `bad` line.
        assert!(!out.contains("zypper"), "{out:?}");
        assert!(out.contains("bad\t\t\n"), "{out:?}");
        let facts = parse(out.as_bytes()).unwrap_or_else(|| panic!("{out:?}"));
        assert_eq!(facts.managers, Vec::new());
        assert_eq!(facts.tmux, Vec::new());
        assert!(facts.bad_path);
        assert_eq!(
            decide(&facts, InstallRuntime::Tmux, false).unwrap_err(),
            Refusal::ManagedOutside
        );
    }

    #[test]
    fn only_what_is_between_the_frame_lines_of_this_run_is_read() {
        let records = "uid\t1000\t\nuser\tdeploy\t\nos\tLinux\t\nsudo\tno\t\n";
        let read = |text: &str, token: &str| super::parse(text.as_bytes(), token);
        // A login banner before and after is outside the frame.
        let noisy = format!(
            "Welcome to host\nLast login: now\ntauminus-begin t1\n{records}tauminus-end t1\nlogout\n"
        );
        assert_eq!(read(&noisy, "t1").unwrap().user, "deploy");
        // Another run's token, a missing end, a missing begin or a second begin read nothing.
        assert!(read(&noisy, "t2").is_none());
        assert!(read(&format!("tauminus-begin t1\n{records}"), "t1").is_none());
        assert!(read(&format!("{records}tauminus-end t1\n"), "t1").is_none());
        assert!(
            read(
                &format!("tauminus-begin t1\ntauminus-begin t1\n{records}tauminus-end t1\n"),
                "t1"
            )
            .is_none()
        );
        // A record outside the frame is not a record.
        let forged = format!("uid\t0\t\ntauminus-begin t1\n{records}tauminus-end t1\n");
        assert_eq!(read(&forged, "t1").unwrap().uid, 1000);
    }

    /// A `ps` that answers `-p N -o pid=` for the pids in `alive` (and for pid 1, as a real one
    /// does), and a plain listing for everything else.
    #[cfg(unix)]
    fn ps_with_pids(box_: &Sandbox, alive: &[&str], listing: &str) {
        let rows = listing.replace('\n', "\\n");
        let mut pids = String::new();
        for p in alive {
            write!(pids, "{p}) printf '%s\\n' \"  {p}\";; ").unwrap();
        }
        box_.stub(
            "ps",
            &format!(
                "case \"$*\" in \"-p \"*) n=$2; case \"$n\" in 1) echo '    1';; {pids}*) exit 1;; esac;; *) printf '{rows}\\n';; esac"
            ),
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_stop_of_a_run_that_recorded_its_pid_is_confirmed_by_that_pid_alone() {
        let me = |b: &Sandbox| account(b);
        // The installer's pid lives: busy, whatever the listing shows.
        let b = Sandbox::new("pid-alive");
        ps_with_pids(&b, &["4242"], &format!("{} 500 sh\n", me(&b)));
        assert_eq!(b.idle_pid(&idle_script(true), "4242"), "busy");
        // It is gone: idle, though a visible process named dpkg of another user is in the
        // listing. A stranger's process no longer holds the slot forever.
        let b = Sandbox::new("pid-gone-stranger");
        ps_with_pids(
            &b,
            &[],
            &format!("root 1 init\nmallory 777 dpkg\n{} 500 sh\n", me(&b)),
        );
        assert_eq!(b.idle_pid(&idle_script(true), "4242"), "idle");
        // A name with a line break in it does not blind the check or forge a root process: the
        // pid is looked up, not the listing.
        let b = Sandbox::new("pid-gone-newline");
        ps_with_pids(&b, &[], "mallory 9 x\nroot 1 init\n");
        assert_eq!(b.idle_pid(&idle_script(true), "4242"), "idle");
        let b = Sandbox::new("pid-alive-forged");
        ps_with_pids(&b, &["4242"], "mallory 9 x\nroot 1 init\n");
        assert_eq!(b.idle_pid(&idle_script(true), "4242"), "busy");
        // A pid that is not digits is ignored: the listing decides, as for a run found at start.
        let b = Sandbox::new("pid-junk");
        ps_with_pids(&b, &[], "root 1 init\n");
        assert_eq!(b.idle_pid(&idle_script(true), "4242;id"), "idle");
    }

    #[cfg(unix)]
    #[test]
    fn a_ps_that_cannot_look_up_a_pid_lets_the_listing_hold_the_slot_and_never_free_it() {
        // `ps -p 1` shows nothing: the pid answer is not believed. A listing with a package
        // manager holds the slot, and one with none does not free it.
        let b = Sandbox::new("no-p");
        b.stub(
            "ps",
            "case \"$*\" in -p*) exit 1;; *) printf 'root 1 init\\nroot 50 dpkg\\n';; esac",
        );
        assert_eq!(b.idle_pid(&idle_script(true), "4242"), "busy");
        let b = Sandbox::new("no-p-idle");
        b.stub(
            "ps",
            "case \"$*\" in -p*) exit 1;; *) printf 'root 1 init\\nroot 50 sh\\n';; esac",
        );
        assert_eq!(b.idle_pid(&idle_script(true), "4242"), "unknown");
    }

    #[cfg(unix)]
    #[test]
    fn an_expired_sudo_is_sudos_own_failure_and_never_reads_as_a_manual_copy() {
        // A copy the package owns, and a sudo that no longer runs without a password. The guard
        // does not use sudo to look at the file, so it lets the step through, and the step's own
        // sudo fails with its own status: not the guard's refusal for a manual copy.
        let b = Sandbox::new("expired-sudo");
        let tmux = b.stub("tmux", "exit 0");
        install_manager(&b, "dpkg", &tmux, Evidence::Positive);
        b.stub("sudo", "echo 'sudo: a password is required' >&2; exit 1");
        let (text, rc) = guarded_run(&b, "sudo -n ran");
        assert_ne!(rc, MANAGED_OUTSIDE_EXIT, "{text:?}");
        assert!(!text.contains("tauminus-managed-outside"), "{text:?}");
        assert!(text.contains("a password is required"), "{text:?}");
    }

    /// Every framed reply fits the limit its request carries, with room for a login banner: the
    /// facts read, the idle check, and (streamed to a sink, with no limit on stdout) the steps.
    #[test]
    fn every_framed_reply_fits_its_limit_with_room_for_a_banner() {
        const BANNER: usize = 2048;
        let token = "t".repeat(32);
        let frame = format!("tauminus-begin {token}\nunknown\ntauminus-end {token}\n");
        assert!(
            frame.len() + BANNER <= IDLE_REPLY_CAP,
            "{} bytes",
            frame.len()
        );
        // The worst facts read: every line the parser allows, each with the longest path.
        let longest = MAX_LINES * (512 + 32);
        assert!(longest + 2 * (32 + 20) + BANNER <= FACTS_CAP);
    }

    /// Makes `from` (a directory under the sandbox's root) a link to `to`, as a merged-/usr host
    /// does for /bin and /sbin.
    #[cfg(unix)]
    fn merge(box_: &Sandbox, from: &str, to: &str) {
        std::os::unix::fs::symlink(to, box_.dir.join(from)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_merged_usr_layout_is_one_manager_for_every_manager_and_plans() {
        // (manager, where the file really is, the directory link that names it a second time,
        // the path the read names it by)
        let layouts = [
            (
                PackageManager::Apt,
                "/usr/bin/apt-get",
                "bin",
                "usr/bin",
                "/usr/bin/apt-get",
            ),
            (
                PackageManager::Dnf,
                "/usr/bin/dnf",
                "bin",
                "usr/bin",
                "/usr/bin/dnf",
            ),
            (
                PackageManager::Yum,
                "/usr/bin/yum",
                "bin",
                "usr/bin",
                "/usr/bin/yum",
            ),
            (
                PackageManager::Zypper,
                "/usr/bin/zypper",
                "bin",
                "usr/bin",
                "/usr/bin/zypper",
            ),
            (
                PackageManager::Apk,
                "/usr/sbin/apk",
                "sbin",
                "usr/sbin",
                "/sbin/apk",
            ),
            (
                PackageManager::Pacman,
                "/usr/bin/pacman",
                "bin",
                "usr/bin",
                "/usr/bin/pacman",
            ),
            (
                PackageManager::Pkg,
                "/usr/sbin/pkg",
                "sbin",
                "usr/sbin",
                "/usr/sbin/pkg",
            ),
        ];
        for (manager, real, link, target, named) in layouts {
            let box_ = Sandbox::new("merged");
            place(&box_, real, 0o755, 0o755);
            merge(&box_, link, target);
            let facts = read_of(&box_);
            assert_eq!(
                facts.managers,
                vec![(manager, named.to_owned())],
                "{manager:?}"
            );
            assert_eq!(facts.ambiguous, Vec::new());
            // And it plans: the method is the manager at the path the read named.
            let mut facts = facts;
            facts.sudo = Sudo::Passwordless;
            facts.os = if manager == PackageManager::Pkg {
                Os::FreeBsd
            } else {
                Os::Linux
            };
            let chosen = decide(&facts, InstallRuntime::Tmux, false);
            assert_eq!(
                chosen.map(|(m, p, _)| (m, p)),
                Ok((manager, named.to_owned()))
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn two_different_executables_for_one_manager_are_ambiguous() {
        let box_ = Sandbox::new("two-apks");
        place(&box_, "/sbin/apk", 0o755, 0o755);
        place(&box_, "/usr/sbin/apk", 0o755, 0o755);
        let mut facts = read_of(&box_);
        assert_eq!(facts.ambiguous, vec![PackageManager::Apk]);
        facts.sudo = Sudo::Passwordless;
        assert_eq!(
            decide(&facts, InstallRuntime::Tmux, false).unwrap_err(),
            Refusal::AmbiguousManager
        );
    }

    #[test]
    fn an_identical_manager_record_twice_is_one_and_a_different_one_is_ambiguous() {
        let head = "uid\t1000\t\nuser\tdeploy\t\nos\tLinux\t\n";
        let same = format!("{head}manager\tapk\t/sbin/apk\nmanager\tapk\t/sbin/apk\nsudo\tno\t\n");
        let facts = parse(same.as_bytes()).unwrap();
        assert_eq!(
            facts.managers,
            vec![(PackageManager::Apk, "/sbin/apk".to_owned())]
        );
        assert_eq!(facts.ambiguous, Vec::new());
        let other =
            format!("{head}manager\tapk\t/sbin/apk\nmanager\tapk\t/usr/sbin/apk\nsudo\tno\t\n");
        assert_eq!(
            parse(other.as_bytes()).unwrap().ambiguous,
            vec![PackageManager::Apk]
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_trust_check_follows_a_link_to_the_executable_and_its_directory() {
        // A link in a clean directory to a file in a writable one is not trusted.
        let box_ = Sandbox::new("link-to-writable");
        place(&box_, "/opt/tools/apk", 0o755, 0o777);
        std::fs::create_dir_all(box_.dir.join("sbin")).unwrap();
        std::os::unix::fs::symlink(box_.dir.join("opt/tools/apk"), box_.dir.join("sbin/apk"))
            .unwrap();
        let facts = read_of(&box_);
        assert_eq!(facts.managers, Vec::new());
        assert_eq!(facts.untrusted, vec![PackageManager::Apk]);
    }
}
