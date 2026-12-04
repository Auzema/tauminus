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

/// Places a tmux may be: where packages put it, and where the login shell may find one that
/// `PATH` of an exec channel does not list. A file there counts whether or not this account can
/// run or read it.
const TMUX_PLACES: &str = r#"/usr/bin/tmux /bin/tmux /usr/local/bin/tmux /opt/homebrew/bin/tmux /home/linuxbrew/.linuxbrew/bin/tmux /snap/bin/tmux /opt/local/bin/tmux /nix/var/nix/profiles/default/bin/tmux "$HOME/.local/bin/tmux" "$HOME/bin/tmux" "$HOME/.nix-profile/bin/tmux" "$HOME/.asdf/shims/tmux" "$HOME/miniconda3/bin/tmux" "$HOME/anaconda3/bin/tmux""#;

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
# `$R` runs the commands that read the file: empty for the facts read, set in the guard of a
# privileged step (sudo with no prompt), so the evidence is gathered with the privilege that will write the package
# and a file this account cannot read is not mistaken for a copy nobody owns.
classify() {
  p=$1
  if command -v dpkg >/dev/null 2>&1 && dpkg -S "$p" >/dev/null 2>&1; then
    # The path is listed in the package's md5sums and md5sum confirms the file against it.
    pkg=$(dpkg -S "$p" 2>/dev/null | head -n 1 | cut -d: -f1)
    ms=''
    [ -n "$pkg" ] && ms=$(dpkg-query --control-path "$pkg" md5sums 2>/dev/null | head -n 1)
    sum=''
    [ -n "$ms" ] && [ -r "$ms" ] && sum=$(awk -v r="${p#/}" '$2 == r { print $1; exit }' "$ms" 2>/dev/null)
    if [ -n "$sum" ] && printf '%s  %s\n' "$sum" "$p" | $R md5sum -c - >/dev/null 2>&1; then echo owned; else echo manual; fi
    return
  fi
  if command -v rpm >/dev/null 2>&1 && rpm -qf "$p" >/dev/null 2>&1; then
    # The header holds a digest for this path, and the verbose verification shows the path with
    # every check passed (nine dots). A missing or unreadable file shows other text.
    digest=$(rpm -qf --qf '[%{FILENAMES}\t%{FILEDIGESTS}\n]' "$p" 2>/dev/null | awk -F '\t' -v p="$p" '$1 == p && $2 != "" { print $2; exit }')
    if [ -n "$digest" ] && $R rpm -Vvf "$p" 2>/dev/null | awk -v p="$p" '$NF == p && substr($0, 1, 9) ~ /^[.]+$/ { ok = 1 } END { exit !ok }'; then echo owned; else echo manual; fi
    return
  fi
  if command -v pacman >/dev/null 2>&1 && pacman -Qo "$p" >/dev/null 2>&1; then
    # The check ends with the package's summary line and no altered file, and nothing says
    # the package has no mtree to compare against.
    pkg=$(pacman -Qoq "$p" 2>/dev/null | head -n 1)
    out=''
    [ -n "$pkg" ] && out=$($R pacman -Qkk "$pkg" 2>&1)
    if [ -n "$out" ] && printf '%s\n' "$out" | awk -v w="$pkg: " 'index($0, w) == 1 && $0 ~ /, 0 altered files$/ { ok = 1 } /mtree/ { bad = 1 } END { exit !(ok && !bad) }'; then echo owned; else echo manual; fi
    return
  fi
  if command -v pkg >/dev/null 2>&1 && pkg which "$p" >/dev/null 2>&1; then
    # The database holds a sha256 for this path and the file hashes to it.
    pkg=$(pkg which -q "$p" 2>/dev/null | head -n 1)
    want=''
    [ -n "$pkg" ] && want=$(pkg query '%Fp %Fs' "$pkg" 2>/dev/null | awk -v p="$p" '$1 == p { print $2; exit }')
    got=$($R sha256 -q "$p" 2>/dev/null || $R sha256sum "$p" 2>/dev/null | cut -d ' ' -f1)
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
fn tmux_loop(each: &str) -> String {
    format!(
        r#"cands() {{
  dup=' '
  for q in "$(command -v tmux 2>/dev/null)" {TMUX_PLACES}; do
    case "$q" in /*) ;; *) continue;; esac
    # The path the shell finds is often one of the fixed places: the same string once.
    case "$dup" in *" $q "*) continue;; esac
    dup="$dup$q "
    # Whether the path exists needs no permission on the file: a copy this account cannot run or
    # read (mode 0700 owned by root) is still a copy that a package step would overwrite.
    [ -e "$q" ] || [ -L "$q" ] || continue
    [ -d "$q" ] && continue
    printf '%s\n' "$q"
  done
}}
all=$(cands)
# The first spelling in the list of the file `$1` names.
first_spelling() {{
  printf '%s\n' "$all" | while IFS= read -r q; do
    if [ "$q" = "$1" ] || [ "$q" -ef "$1" ]; then printf '%s\n' "$q"; break; fi
  done
}}
# `owned` when any spelling of the file `$1` names is recorded by a package manager and verified.
verdict() {{
  if [ "$(classify "$1")" = owned ]; then echo owned; return; fi
  r=$(printf '%s\n' "$all" | while IFS= read -r q; do
    if [ "$q" != "$1" ] && [ "$q" -ef "$1" ] && [ "$(classify "$q")" = owned ]; then echo owned; break; fi
  done)
  if [ "$r" = owned ]; then echo owned; else echo manual; fi
}}
while IFS= read -r p; do
  [ -n "$p" ] || continue
  [ "$(first_spelling "$p")" = "$p" ] || continue
  {each}
done <<TAUMINUS_PATHS
$all
TAUMINUS_PATHS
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
        r#"[ "$(verdict "$p")" = owned ] || {{ echo tauminus-managed-outside; exit {MANAGED_OUTSIDE_EXIT}; }}"#
    );
    format!(
        "exec 2>&1\nR=''\nif [ \"${{1:-}}\" = sudo ] && [ \"${{2:-}}\" = -n ]; then R='sudo -n'; fi\n{CLASSIFY_SH}\n{}exec \"$@\"",
        tmux_loop(&each)
    )
}

/// The read-only script. The only variable text is the shell's own: `$HOME`, `$1`, the
/// outputs of `id`, `uname` and `command -v`, each printed as a field of one record.
pub(super) fn script() -> String {
    format!(
        r#"set -u
export LC_ALL=C
rec() {{ printf '%s\t%s\t%s\n' "$1" "$2" "$3"; }}
R=''
{classify}
rec uid "$(id -u)" ''
rec user "$(id -un)" ''
rec os "$(uname -s)" ''
for m in apt-get dnf yum zypper apk pacman pkg port brew; do
  p=$(command -v "$m" 2>/dev/null) || continue
  case "$p" in /*) rec manager "$m" "$p";; esac
done
# Homebrew is run by the owner of its prefix: say whether this account is that owner and can
# write there. `brew --prefix` only reads.
b=$(command -v brew 2>/dev/null) || b=''
case "$b" in /*)
  pfx=$("$b" --prefix 2>/dev/null) || pfx=''
  case "$pfx" in /*)
    if [ -d "$pfx" ] && [ -O "$pfx" ] && [ -w "$pfx" ]; then
      # Homebrew's own preflight check creates the directories it needs when they are missing,
      # and its cache holds what a dry run downloads. Every one of them must already be there,
      # or the dry run would change the host before anyone approved anything.
      state=yes
      cellar=$("$b" --cellar 2>/dev/null) || cellar=''
      cache=$("$b" --cache 2>/dev/null) || cache=''
      for d in "$pfx/bin" "$pfx/etc" "$pfx/include" "$pfx/lib" "$pfx/sbin" "$pfx/share" "$pfx/opt" "$pfx/var/homebrew/linked" "$cellar" "$cache"; do
        case "$d" in /*) ;; *) state=missing; break;; esac
        [ -d "$d" ] || {{ state=missing; break; }}
      done
      [ "$state" = yes ] && {{ [ -w "$cache" ] || state=missing; }}
      # Homebrew 7.0.19 reads its package index from the cache, and fetches and writes it when the
      # file is not there. The file is `api/internal/packages.<tag>.jws.json`, with the tag the
      # bottle tag of this machine (the architecture prefix and the macOS release name), and the
      # two files Homebrew derives from it beside it. All three must already be there, or the dry
      # run would download and write them before anyone approved anything. A release this
      # script has no name for reads as cold: nothing is run.
      if [ "$state" = yes ]; then
        name=''
        case "$(sw_vers -productVersion 2>/dev/null | cut -d. -f1)" in
          26) name=tahoe;; 15) name=sequoia;; 14) name=sonoma;; 13) name=ventura;; 12) name=monterey;; 11) name=big_sur;;
        esac
        tag=$name
        [ "$(uname -m)" = arm64 ] && tag="arm64_$name"
        api="$cache/api/internal/packages.$tag.jws.json"
        if [ -z "$name" ]; then state=cold; else
          for f in "$api" "$api.payload" "$api.payload.index"; do
            [ -s "$f" ] && [ -r "$f" ] || state=cold
          done
        fi
      fi
      rec brewprefix "$pfx" "$state"
    else rec brewprefix "$pfx" no; fi;;
  esac;;
esac
if [ "$(id -u)" = 0 ]; then rec sudo none ''
elif command -v sudo >/dev/null 2>&1; then
  if sudo -n true >/dev/null 2>&1; then rec sudo yes ''; else rec sudo no ''; fi
else rec sudo none ''; fi
{tmux_loop}"#,
        classify = CLASSIFY_SH,
        tmux_loop = tmux_loop(r#"rec tmux "$p" "$(verdict "$p")""#),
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

/// A Homebrew on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Homebrew {
    pub(super) program: String,
    /// The prefix exists, belongs to the account and is writable by it.
    pub(super) usable: bool,
    /// Every directory Homebrew's pre-install check would create, and its cache, already exist.
    pub(super) complete: bool,
    /// The package index Homebrew reads is in its cache, with the files it derives from it, so a
    /// dry run has nothing to download.
    pub(super) warm: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HostFacts {
    pub(super) uid: u32,
    pub(super) user: String,
    pub(super) os: Os,
    /// Each manager found, with its absolute path.
    pub(super) managers: Vec<(PackageManager, String)>,
    /// Homebrew, when `brew` was found.
    pub(super) brew: Option<Homebrew>,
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
    brew: Option<String>,
    /// What the read said of the Homebrew prefix: owned and writable by the account.
    brew_prefix: Option<(bool, bool, bool)>,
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
                    if self.brew.is_some() {
                        return None;
                    }
                    self.brew = Some(path);
                } else {
                    let manager = PackageManager::from_program(a)?;
                    if self.managers.iter().any(|(m, _)| *m == manager) {
                        return None;
                    }
                    self.managers.push((manager, path));
                }
            }
            "brewprefix" if self.brew_prefix.is_none() => {
                program_path(a)?;
                // (usable, complete, warm): owned and writable; nothing missing that a dry run
                // would create; and the package index already in the cache.
                self.brew_prefix = Some(match b {
                    "yes" => (true, true, true),
                    "cold" => (true, true, false),
                    "missing" => (true, false, false),
                    "no" => (false, false, false),
                    _ => return None,
                });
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
        brew: draft.brew.map(|program| Homebrew {
            program,
            usable: draft.brew_prefix.is_some_and(|(usable, _, _)| usable),
            complete: draft.brew_prefix.is_some_and(|(_, complete, _)| complete),
            warm: draft.brew_prefix == Some((true, true, true)),
        }),
        sudo: draft.sudo?,
        tmux: draft.tmux,
    })
}

/// How the commands get root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Privilege {
    Root,
    Sudo,
    /// The owner of a package prefix, never root (Homebrew).
    Owner,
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
    let privilege = if manager == PackageManager::Brew {
        Privilege::Owner
    } else if facts.uid == 0 {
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
        Os::Darwin => match (find(PackageManager::Port), &facts.brew) {
            (Some(_), Some(_)) => Err(Refusal::AmbiguousManager),
            (Some(port), None) => Ok(port),
            // Homebrew is run by the owner of its prefix and never as root.
            (None, Some(brew)) if brew.usable && facts.uid != 0 && brew.complete && brew.warm => {
                Ok((PackageManager::Brew, brew.program.clone()))
            }
            // The package index is not in the cache: a dry run would download and write it.
            (None, Some(brew)) if brew.usable && facts.uid != 0 && brew.complete => {
                Err(Refusal::HomebrewCache)
            }
            // The owner's prefix lacks what a dry run would create: no dry run is run.
            (None, Some(brew)) if brew.usable && facts.uid != 0 => Err(Refusal::HomebrewPrefix),
            (None, Some(_)) => Err(Refusal::NoUsableHomebrew),
            (None, None) => Err(Refusal::NoMethod),
        },
        Os::Other => Err(Refusal::NoMethod),
    }
}

/// The instructions of the manager that would own this system, when one is clear.
pub(super) fn manual_for(facts: &HostFacts) -> Option<&'static str> {
    pick_manager(facts)
        .ok()
        .map(|(manager, _)| manager.manual())
        // Homebrew that cannot be used or run here still names how to install with it.
        .or_else(|| {
            (facts.os == Os::Darwin && facts.brew.is_some())
                .then_some(PackageManager::Brew.manual())
        })
}

/// What Homebrew's dry run said it would do.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum DryRun {
    /// The formulae it would install, sorted.
    Install(Vec<String>),
    /// It would also upgrade, reinstall or otherwise touch something.
    Other,
    /// Not output this reader knows: no list, a name that is not a formula, a count that does
    /// not match.
    Unreadable,
}

fn formula_name(word: &str) -> bool {
    !word.is_empty()
        && word.len() <= 128
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'@' | b'.' | b'_' | b'+' | b'-'))
}

/// What a section of the dry run lists.
enum Section {
    /// `==> Would install N formula(e):` rows of `name version [(size)]`.
    Formulae,
    /// `==> Would install N dependency|dependencies for tmux:` rows of `name version`.
    Dependencies,
    /// `==> N <tap> formula(e) that would build from source` rows of names already listed.
    Source,
}

fn version_word(word: &str) -> bool {
    !word.is_empty()
        && word.len() <= 64
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'~' | b'-'))
}

fn size_word(word: &str) -> bool {
    word.strip_prefix('(')
        .and_then(|w| w.strip_suffix(')'))
        .is_some_and(|w| !w.is_empty() && w.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.'))
}

/// `N noun` where `noun` is `singular` or `plural` and `N` is a number.
fn counted(text: &str, singular: &str, plural: &str) -> Option<usize> {
    let (n, noun) = text.split_once(' ')?;
    (noun == singular || noun == plural)
        .then(|| n.parse().ok())
        .flatten()
}

/// A `==> ` header of the dry run: its section, with its index for the once-only check, and the
/// number of rows it declares. `Err` is what the whole output then reads as.
fn header(rest: &str) -> Result<((Section, usize), usize), DryRun> {
    if let Some(would) = rest.strip_prefix("Would install ") {
        let head = would.strip_suffix(':');
        if let Some(n) = head.and_then(|h| counted(h, "formula", "formulae")) {
            return Ok(((Section::Formulae, 0), n));
        }
        let deps = head
            .and_then(|h| h.strip_suffix(" for tmux"))
            .and_then(|h| counted(h, "dependency", "dependencies"));
        return deps
            .map(|n| ((Section::Dependencies, 1), n))
            .ok_or(DryRun::Unreadable);
    }
    if rest.starts_with("Would ") {
        // Would upgrade, would reinstall, or anything else it would do.
        return Err(DryRun::Other);
    }
    let from_source = rest
        .strip_suffix(" that would build from source")
        .and_then(|r| r.split_once(' '))
        .and_then(|(n, tail)| {
            let (tap, noun) = tail.split_once(' ')?;
            let tap_ok = !tap.is_empty()
                && tap
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'));
            (tap_ok && matches!(noun, "formula" | "formulae"))
                .then(|| n.parse::<usize>().ok())
                .flatten()
        });
    from_source
        .map(|n| ((Section::Source, 2), n))
        .ok_or(DryRun::Unreadable)
}

/// Reads `brew install --dry-run` as Homebrew 7 prints it (the fixtures of its `install_spec`):
/// the requested formulae under `==> Would install N formula(e):` and the ones it still misses
/// under `==> Would install N dependency|dependencies for tmux:`, each row a name and a version
/// (the first row also a size in parentheses), and an optional
/// `==> N <tap> formula(e) that would build from source` section of names already listed.
///
/// Fails closed: any other `==> Would` header (upgrade, reinstall) is [`DryRun::Other`]; any
/// other header, a row of the wrong shape, a count that does not match its rows, a repeated
/// section or text outside a section is [`DryRun::Unreadable`].
pub(super) fn parse_dry_run(bytes: &[u8]) -> DryRun {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return DryRun::Unreadable;
    };
    let mut names: Vec<String> = Vec::new();
    let mut source: Vec<String> = Vec::new();
    let mut seen = [false; 3];
    let mut declared = 0usize;
    let mut rows = 0usize;
    let mut section: Option<Section> = None;
    let close = |section: &Option<Section>, declared: usize, rows: usize| {
        section.is_none() || declared == rows
    };
    for line in text.lines().map(str::trim_end) {
        if let Some(rest) = line.strip_prefix("==> ") {
            if !close(&section, declared, rows) {
                return DryRun::Unreadable;
            }
            rows = 0;
            let kind = match header(rest) {
                Ok((kind, n)) => {
                    declared = n;
                    kind
                }
                Err(found) => return found,
            };
            if std::mem::replace(&mut seen[kind.1], true) {
                return DryRun::Unreadable;
            }
            section = Some(kind.0);
        } else if line.is_empty() || (line.starts_with("Warning:") && section.is_none()) {
            // A blank line, or a warning before the plan: not part of it.
        } else {
            let Some(current) = &section else {
                return DryRun::Unreadable;
            };
            let words: Vec<&str> = line.split_whitespace().collect();
            let Some(name) = words.first().copied().filter(|w| formula_name(w)) else {
                return DryRun::Unreadable;
            };
            let shaped = match current {
                Section::Formulae => match words[1..] {
                    [version] => version_word(version),
                    [version, size] => version_word(version) && size_word(size),
                    _ => false,
                },
                Section::Dependencies => matches!(words[1..], [version] if version_word(version)),
                Section::Source => words.len() == 1,
            };
            if !shaped {
                return DryRun::Unreadable;
            }
            rows += 1;
            match current {
                Section::Source => source.push(name.to_owned()),
                _ => names.push(name.to_owned()),
            }
        }
    }
    if !close(&section, declared, rows) || !seen[0] || names.is_empty() {
        return DryRun::Unreadable;
    }
    // A name built from source was listed to be installed.
    if source.iter().any(|n| !names.contains(n)) {
        return DryRun::Unreadable;
    }
    let total = names.len();
    names.sort();
    names.dedup();
    if names.len() != total {
        return DryRun::Unreadable;
    }
    DryRun::Install(names)
}

/// The names `brew list --formula` printed, or `None` when a line is not a name.
pub(super) fn parse_installed(bytes: &[u8]) -> Option<Vec<String>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut names = Vec::new();
    for word in text.split_whitespace() {
        if !formula_name(word) {
            return None;
        }
        names.push(word.to_owned());
    }
    Some(names)
}

/// Whether the dry run's list is a scope ADR 0043 allows: tmux, and only formulae that are not
/// installed yet. An installed formula in the list is an installed dependency or a dependent
/// that Homebrew would change.
pub(super) fn scope_allowed(list: &[String], installed: &[String]) -> bool {
    list.iter().any(|f| f == "tmux")
        && list
            .iter()
            .all(|f| f == "tmux" || !installed.iter().any(|i| i == f))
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
me=$(id -un 2>/dev/null) || me=''
# One listing of every process with its owner, pid and command name, read once. It is both the
# proof that the view reaches the installer's privilege and the text the manager names are
# matched against. The columns are separate headerless `-o` options: a BSD ps reads the comma
# form as one column with a custom header. A ps that lacks `-A` or the headerless form
# (BusyBox) is read through its plain form.
list=$(ps -A -o user= -o pid= -o comm= 2>/dev/null) || list=''
if [ -z "$list" ]; then list=$(ps -o user,pid,comm 2>/dev/null | awk 'NR > 1') || list=''; fi
if [ -z "$list" ]; then echo unknown; exit 0; fi
# Every line must be an owner, a numeric pid and a name; anything else is not a listing we read.
if ! printf '%s
' "$list" | awk 'NF < 3 || $2 !~ /^[0-9]+$/ {{ bad = 1 }} END {{ exit bad }}'; then echo unknown; exit 0; fi
if ! printf '%s
' "$list" | awk -v me="$me" '{proof} {{ ok = 1 }} END {{ exit !ok }}'; then echo unknown; exit 0; fi
names=$(printf '%s
' "$list" | awk '{{ $1 = ""; $2 = ""; sub(/^ +/, ""); n = split($0, a, "/"); print a[n] }}') || {{ echo unknown; exit 0; }}
printf '%s
' "$names" | grep -q -x -E '{names}'
case $? in 0) echo busy;; 1) echo idle;; *) echo unknown;; esac
"#,
        proof = proof,
        names = names.join("|"),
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
            brew: None,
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
        assert_eq!(
            parsed.brew,
            Some(Homebrew {
                program: "/home/linuxbrew/.linuxbrew/bin/brew".into(),
                usable: false,
                complete: false,
                warm: false,
            })
        );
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
    fn homebrew_is_chosen_as_the_prefix_owner_and_never_next_to_macports_or_as_root() {
        let brew = |usable| {
            Some(Homebrew {
                program: "/opt/homebrew/bin/brew".into(),
                usable,
                complete: usable,
                warm: usable,
            })
        };
        let mut host = facts(Os::Darwin, 501, Sudo::NeedsPassword, &[]);
        host.brew = brew(true);
        // The owner of the prefix, no root, no sudo: the install of the ADR.
        assert_eq!(
            decide(&host, InstallRuntime::Tmux, false).unwrap(),
            (
                PackageManager::Brew,
                "/opt/homebrew/bin/brew".to_owned(),
                Privilege::Owner
            )
        );
        // A prefix the account does not own or cannot write, and root: no usable Homebrew.
        host.brew = brew(false);
        assert_eq!(
            decide(&host, InstallRuntime::Tmux, false).unwrap_err(),
            Refusal::NoUsableHomebrew
        );
        // The owner's prefix lacks what Homebrew's own pre-install check would create: refused
        // before any dry run, with its own reason.
        host.brew = Some(Homebrew {
            program: "/opt/homebrew/bin/brew".into(),
            usable: true,
            complete: false,
            warm: false,
        });
        assert_eq!(
            decide(&host, InstallRuntime::Tmux, false).unwrap_err(),
            Refusal::HomebrewPrefix
        );
        // Complete, but the package index is not in the cache: a dry run would download it.
        host.brew = Some(Homebrew {
            program: "/opt/homebrew/bin/brew".into(),
            usable: true,
            complete: true,
            warm: false,
        });
        assert_eq!(
            decide(&host, InstallRuntime::Tmux, false).unwrap_err(),
            Refusal::HomebrewCache
        );
        host.brew = brew(true);
        host.uid = 0;
        assert_eq!(
            decide(&host, InstallRuntime::Tmux, false).unwrap_err(),
            Refusal::NoUsableHomebrew
        );
        host.uid = 501;
        host.managers
            .push((PackageManager::Port, "/opt/local/bin/port".into()));
        assert_eq!(
            decide(&host, InstallRuntime::Tmux, false).unwrap_err(),
            Refusal::AmbiguousManager
        );
    }

    /// A Homebrew prefix in the sandbox with `dirs` made, and a `brew` stub that answers the three
    /// read-only questions the facts script asks.
    #[cfg(unix)]
    fn brew_prefix(name: &str, make: &[&str], cache: bool) -> (Sandbox, std::path::PathBuf) {
        let b = Sandbox::new(name);
        // An Apple silicon Mac on macOS 15, with the package index of Homebrew in its cache.
        b.stub("sw_vers", "echo 15.2");
        std::fs::remove_file(b.dir.join("bin/uname")).unwrap();
        b.stub(
            "uname",
            "case \"$1\" in -m) echo arm64;; *) echo Darwin;; esac",
        );
        let prefix = b.dir.join("prefix");
        let cache_dir = b.dir.join("cache");
        std::fs::create_dir_all(&prefix).unwrap();
        for dir in make {
            std::fs::create_dir_all(prefix.join(dir)).unwrap();
        }
        if cache {
            std::fs::create_dir_all(&cache_dir).unwrap();
        }
        b.stub(
            "brew",
            &format!(
                "case \"$1\" in --prefix) echo {p};; --cellar) echo {p}/Cellar;; --cache) echo {c};; esac",
                p = prefix.display(),
                c = cache_dir.display()
            ),
        );
        (b, prefix)
    }

    /// Every directory Homebrew 7.0.19's pre-install check creates (`Keg.must_exist_directories`).
    #[cfg(unix)]
    const BREW_DIRS: [&str; 9] = [
        "bin",
        "etc",
        "include",
        "lib",
        "sbin",
        "share",
        "opt",
        "var/homebrew/linked",
        "Cellar",
    ];

    #[cfg(unix)]
    fn brew_facts(b: &Sandbox) -> Homebrew {
        let output = b.run(&sandboxed(&script()));
        parse(output.as_bytes())
            .unwrap_or_else(|| panic!("{output:?}"))
            .brew
            .expect("brew was found")
    }

    #[cfg(unix)]
    #[test]
    fn the_read_says_whether_the_account_owns_and_can_write_the_homebrew_prefix() {
        for (owned, want) in [(true, true), (false, false)] {
            let (b, prefix) = brew_prefix(&format!("brew-{owned}"), &BREW_DIRS, true);
            if !owned {
                // Not writable: the account cannot install there.
                std::fs::set_permissions(
                    &prefix,
                    std::os::unix::fs::PermissionsExt::from_mode(0o555),
                )
                .unwrap();
            }
            let brew = brew_facts(&b);
            assert!(brew.program.ends_with("/bin/brew"));
            // A directory made read-only is still writable to root, so the check follows `-w`.
            let root = b.run("id -u").trim() == "0";
            assert_eq!(brew.usable, want || (root && owned != want), "{owned}");
            // Restore for cleanup.
            std::fs::set_permissions(&prefix, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                .unwrap();
        }
    }

    /// Puts the files of Homebrew 7.0.19's package index for `tag` in the sandbox cache.
    #[cfg(unix)]
    fn index_files(b: &Sandbox, tag: &str, files: &[&str]) {
        let dir = b.dir.join("cache/api/internal");
        std::fs::create_dir_all(&dir).unwrap();
        for suffix in files {
            std::fs::write(dir.join(format!("packages.{tag}.jws.json{suffix}")), "{}").unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_cache_holding_the_package_index_for_this_machine_is_warm_and_any_gap_is_cold() {
        // Apple silicon on macOS 15: `arm64_sequoia`, the file and the two files derived from it.
        let (b, _) = brew_prefix("brew-warm", &BREW_DIRS, true);
        index_files(&b, "arm64_sequoia", &["", ".payload", ".payload.index"]);
        let brew = brew_facts(&b);
        assert!(brew.usable && brew.complete && brew.warm);
        // Each of the three files missing in turn: cold, so no dry run may run.
        for gap in ["", ".payload", ".payload.index"] {
            let (b, _) = brew_prefix(
                &format!("brew-gap{}", gap.replace('.', "-")),
                &BREW_DIRS,
                true,
            );
            let rest: Vec<&str> = ["", ".payload", ".payload.index"]
                .into_iter()
                .filter(|f| *f != gap)
                .collect();
            index_files(&b, "arm64_sequoia", &rest);
            let brew = brew_facts(&b);
            assert!(brew.complete && !brew.warm, "the file {gap:?} is missing");
        }
        // An empty file is not an index.
        let (b, _) = brew_prefix("brew-empty", &BREW_DIRS, true);
        index_files(&b, "arm64_sequoia", &["", ".payload", ".payload.index"]);
        std::fs::write(
            b.dir
                .join("cache/api/internal/packages.arm64_sequoia.jws.json.payload"),
            "",
        )
        .unwrap();
        assert!(!brew_facts(&b).warm);
        // The index of another release or architecture is not the one this machine reads: it
        // would be downloaded.
        for other in ["arm64_sonoma", "sequoia", "arm64_tahoe"] {
            let (b, _) = brew_prefix(&format!("brew-other-{other}"), &BREW_DIRS, true);
            index_files(&b, other, &["", ".payload", ".payload.index"]);
            assert!(!brew_facts(&b).warm, "{other}");
        }
        // A release this reader has no name for is cold, not guessed.
        let (b, _) = brew_prefix("brew-unknown-release", &BREW_DIRS, true);
        b.stub("sw_vers", "echo 99.0");
        index_files(&b, "arm64_sequoia", &["", ".payload", ".payload.index"]);
        assert!(!brew_facts(&b).warm);
    }

    #[cfg(unix)]
    #[test]
    fn a_prefix_or_cache_missing_a_directory_the_install_check_would_create_is_not_complete() {
        // Complete: every directory is there, and the cache.
        let (b, _) = brew_prefix("brew-complete", &BREW_DIRS, true);
        let brew = brew_facts(&b);
        assert!(brew.usable && brew.complete);
        // Each directory missing in turn, and the cache missing: the prefix is usable and
        // incomplete, so no dry run is allowed to run.
        for missing in BREW_DIRS {
            let rest: Vec<&str> = BREW_DIRS.into_iter().filter(|d| *d != missing).collect();
            let (b, _) = brew_prefix(
                &format!("brew-no-{}", missing.replace('/', "-")),
                &rest,
                true,
            );
            let brew = brew_facts(&b);
            assert!(brew.usable && !brew.complete, "{missing} is missing");
        }
        let (b, _) = brew_prefix("brew-no-cache", &BREW_DIRS, false);
        let brew = brew_facts(&b);
        assert!(brew.usable && !brew.complete, "the cache is missing");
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
            std::fs::create_dir_all(dir.join("bin")).unwrap();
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
            ] {
                let found = ["/usr/bin", "/bin"]
                    .iter()
                    .map(|d| std::path::Path::new(d).join(tool))
                    .find(|p| p.exists())
                    .unwrap_or_else(|| panic!("{tool} is missing on this machine"));
                symlink(found, dir.join("bin").join(tool)).unwrap();
            }
            Self { dir }
        }

        fn stub(&self, name: &str, body: &str) -> String {
            use std::os::unix::fs::PermissionsExt;
            let path = self.dir.join("bin").join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path.to_str().unwrap().to_owned()
        }

        #[expect(
            clippy::disallowed_methods,
            reason = "a test runs a fixed script once, with no async runtime to block"
        )]
        fn run(&self, script: &str) -> String {
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(script)
                .env_clear()
                .env("PATH", self.dir.join("bin"))
                .env("HOME", self.dir.join("home"))
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap()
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
                assert_eq!(b.run(&idle_script(true)).trim(), want, "{kind} root {want}");
            }
            // An installer that ran as the account: the account's own processes are in view.
            for (name, want) in [
                ("sh", "idle"),
                ("make", "idle"),
                ("brew", "busy"),
                ("apk", "busy"),
            ] {
                let b = Sandbox::new(&format!("ps-{kind}-own-{name}"));
                let me = account(&b);
                ps_stub(
                    &b,
                    kind,
                    &format!("root 1 init\n{me} 500 {name}\n{me} 501 ps"),
                );
                assert_eq!(b.run(&idle_script(false)).trim(), want, "{kind} own {name}");
            }
        }
    }

    fn names(list: &[&str]) -> DryRun {
        DryRun::Install(list.iter().map(|n| (*n).to_owned()).collect())
    }

    /// Output of `brew install --dry-run` as the released `install_spec` of Homebrew 7.0.19 has it.
    #[test]
    fn the_dry_run_of_homebrew_7_is_read_with_versioned_rows_and_a_dependency_header() {
        // "lists bottle sizes and source builds in the dry-run plan", with tmux as the requested.
        let plan = "==> Would install 1 formula:\ntmux 3.5a (500B)\n\
            ==> Would install 2 dependencies for tmux:\nlibevent    2.1.12\nutf8proc  2.9.0\n\
            ==> 1 homebrew/core formula that would build from source\nutf8proc\n";
        assert_eq!(
            parse_dry_run(plan.as_bytes()),
            names(&["libevent", "tmux", "utf8proc"])
        );
        // The requested formula alone, with and without a size.
        for text in [
            "==> Would install 1 formula:\ntmux 3.5a\n",
            "==> Would install 1 formula:\ntmux 3.5a (500B)\n",
            "==> Would install 1 formula:\ntmux 3.5a\n==> 1 homebrew/core formula that would build from source\ntmux\n",
        ] {
            assert_eq!(parse_dry_run(text.as_bytes()), names(&["tmux"]), "{text}");
        }
        // "only lists dependencies with no version installed", for the dependency header alone
        // beside the requested formula; one dependency uses the singular.
        let one = "==> Would install 1 formula:\ntmux 3.5a\n==> Would install 1 dependency for tmux:\nlibevent 2.1.12\n";
        assert_eq!(parse_dry_run(one.as_bytes()), names(&["libevent", "tmux"]));
        // A warning before the plan is not part of it.
        let warned = "Warning: something\n==> Would install 1 formula:\ntmux 3.5a\n";
        assert_eq!(parse_dry_run(warned.as_bytes()), names(&["tmux"]));
    }

    #[test]
    fn the_periodic_cleanup_output_of_homebrew_is_never_read_as_a_scope() {
        // What 7.0.19 prints when a cleanup is due (`Cleanup.periodic_clean!` in dry-run mode):
        // HOMEBREW_NO_INSTALL_CLEANUP keeps it from being printed, and if it ever is, the reader
        // refuses it instead of ignoring text it does not know.
        let due = "==> Would install 1 formula:\ntmux 3.5a\n\
            ==> Would run `brew cleanup` which has not been run in the last 30 days\n\
            Disable this behaviour by setting `HOMEBREW_NO_INSTALL_CLEANUP=1`.\n\
            Hide these hints with `HOMEBREW_NO_ENV_HINTS=1` (see `man brew`).\n";
        assert_eq!(parse_dry_run(due.as_bytes()), DryRun::Other);
    }

    #[test]
    fn a_dry_run_that_upgrades_or_reinstalls_is_never_a_scope() {
        // The released fixtures for an upgrade and a reinstall, and the same after an install.
        for text in [
            "==> Would upgrade 1 formula:\nkeg-only 1.0 -> 2.0\n==> 1 homebrew/core formula that would build from source\nkeg-only\n",
            "==> Would reinstall 1 formula:\ninstalled 2.0\n",
            "==> Would install 1 formula:\ntmux 3.5a\n==> Would upgrade 1 formula:\nopenssl 3.0 -> 3.1\n",
            "==> Would install 1 formula:\ntmux 3.5a\n==> Would reinstall 1 formula:\nopenssl 3.1\n",
        ] {
            assert_eq!(parse_dry_run(text.as_bytes()), DryRun::Other, "{text}");
        }
    }

    #[test]
    fn hostile_truncated_or_unknown_dry_run_output_reads_as_unreadable() {
        let cases = [
            ("empty", ""),
            (
                "only a warning",
                "Warning: tmux 3.4 is already installed and up-to-date.\n",
            ),
            (
                "count too high",
                "==> Would install 2 formulae:\ntmux 3.5a\n",
            ),
            (
                "count too low",
                "==> Would install 1 formula:\ntmux 3.5a\nlibevent 2.1\n",
            ),
            ("truncated header", "==> Would install 1 formu"),
            ("a bare name", "==> Would install 1 formula:\ntmux\n"),
            (
                "a shell word",
                "==> Would install 1 formula:\ntmux;rm 3.5a\n",
            ),
            (
                "a hostile version",
                "==> Would install 1 formula:\ntmux 3.5a$(x)\n",
            ),
            (
                "three columns",
                "==> Would install 1 formula:\ntmux 3.5a (1B) extra\n",
            ),
            (
                "deps for another formula",
                "==> Would install 1 formula:\ntmux 3.5a\n==> Would install 1 dependency for evil:\nlibevent 2.1\n",
            ),
            (
                "unknown header",
                "==> Would install 1 formula:\ntmux 3.5a\n==> Pouring things\nx\n",
            ),
            (
                "auto update",
                "==> Auto-updating Homebrew...\n==> Would install 1 formula:\ntmux 3.5a\n",
            ),
            (
                "a section twice",
                "==> Would install 1 formula:\ntmux 3.5a\n==> Would install 1 formula:\nlibevent 2.1\n",
            ),
            (
                "text outside",
                "==> Would install 1 formula:\ntmux 3.5a\nsurprise\n\n==> 1 homebrew/core formula that would build from source\nnope\n",
            ),
            (
                "source not listed",
                "==> Would install 1 formula:\ntmux 3.5a\n==> 1 homebrew/core formula that would build from source\nother\n",
            ),
            (
                "no requested formula",
                "==> Would install 1 dependency for tmux:\nlibevent 2.1\n",
            ),
            (
                "duplicate",
                "==> Would install 2 formulae:\ntmux 3.5a\ntmux 3.5a\n",
            ),
            (
                "not utf-8",
                "==> Would install 1 formula:\ntmux 3.5a\n\u{fffd}",
            ),
        ];
        for (name, text) in cases {
            let bytes: Vec<u8> = if name == "not utf-8" {
                b"==> Would install 1 formula:\ntmux 3.5a\n\xff".to_vec()
            } else {
                text.as_bytes().to_vec()
            };
            assert_eq!(parse_dry_run(&bytes), DryRun::Unreadable, "{name}");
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
            assert_eq!(b.run(&idle_script(true)).trim(), want, "{listing}");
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
            let answer = b.run(&idle_script(true));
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
                b.run(&idle_script(false)).trim(),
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
                assert_eq!(b.run(&idle_script(true)).trim(), "unknown", "{kind} {name}");
            }
        }
        // A ps that errors, and no ps at all.
        let fails = Sandbox::new("ps-fails");
        ps_stub(&fails, "fails", "");
        assert_eq!(fails.run(&idle_script(true)).trim(), "unknown");
        let none = Sandbox::new("ps-none");
        assert_eq!(none.run(&idle_script(true)).trim(), "unknown");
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
    fn a_privileged_step_gathers_its_evidence_with_the_privilege_that_writes() {
        // `md5sum` stands for a file only root can read: it refuses unless `sudo` ran it.
        let real = ["/usr/bin/md5sum", "/bin/md5sum"]
            .into_iter()
            .find(|p| std::path::Path::new(p).exists())
            .unwrap();
        let build = |name: &str| {
            let b = Sandbox::new(name);
            b.stub("ran", "echo ran");
            let tmux = b.stub("tmux", "exit 0");
            install_manager(&b, "dpkg", &tmux, Evidence::Positive);
            std::fs::remove_file(b.dir.join("bin/md5sum")).unwrap();
            b.stub(
                "md5sum",
                &format!("[ \"${{AS_ROOT:-}}\" = 1 ] || {{ echo denied >&2; exit 1; }}; exec {real} \"$@\""),
            );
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
        // The step is `sudo -n ran`: the evidence runs through `sudo -n` too, so it can read the
        // file, finds it owned and unchanged, and the step runs.
        let (b, log) = build("guard-privileged");
        let (text, rc) = guarded_run(&b, "sudo -n ran");
        assert_eq!((text.as_str(), rc), ("ran\n", 0), "privileged");
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(calls.contains("-n md5sum -c -"), "{calls}");
        // The same file with an unprivileged step cannot be read: ownership is not established,
        // so the step is refused rather than guessed at.
        let (b, log) = build("guard-unprivileged");
        let (text, rc) = guarded_run(&b, "ran");
        assert_eq!(rc, MANAGED_OUTSIDE_EXIT, "{text:?}");
        assert!(
            !std::fs::read_to_string(&log)
                .unwrap_or_default()
                .contains("md5sum")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_matcher_that_fails_reads_unknown_never_idle() {
        // `grep` that errors (exit 2) must not read as "no manager found".
        let b = Sandbox::new("grep-fails");
        ps_stub(&b, "procps", "root 1 init\nroot 20 sh");
        std::fs::remove_file(b.dir.join("bin").join("grep")).unwrap();
        b.stub("grep", "exit 2");
        assert_eq!(b.run(&idle_script(true)).trim(), "unknown");
    }
}
