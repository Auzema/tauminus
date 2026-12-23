// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! How each agent CLI of a host was installed, read without running it.
//!
//! The read is one fixed script with no host-supplied text. It changes nothing: it finds each CLI
//! on the account's `PATH`, follows its links to the file and names that file.
//! Its output is a closed set of tab-separated records; a line that is not one of them fails the
//! whole read.

use crate::host_access::{ENV_LAUNCHER, SH_LAUNCHER};
use std::collections::BTreeMap;
use tauminus_domain::agent_product::{AgentProduct, Key};

/// Output of the read, in bytes. A longer answer is a failed read.
pub(super) const FACTS_CAP: usize = 64 * 1024;
/// Records one read may hold: two for each CLI, and one for the bootstrap.
const MAX_LINES: usize = 16;

/// The first statements of the script: a fixed `PATH`, nothing a shell reads at start, no alias,
/// and every program the script uses found at a fixed absolute location, as a real file (no link),
/// never through the inherited `PATH`. `tl NAME args` runs one of them.
///
/// The candidates are the system directories only: never `/usr/local`, `/opt`, a home directory or
/// `PATH`, since a directory several accounts may write is not one the read starts from. The
/// programs are themselves checked, by two utilities that do not rest on each other's answer:
/// `find` is read through `ls` (its owner, its mode, and that of every directory above it) and
/// everything else through `find`. A program that exists as a separate file in more than one system
/// directory is accepted only when the copies are the same file (`-ef`, as on a merged `/usr`) or
/// each passes the check. A host where a check fails, or whose tools are multicall applets, answers
/// `bootstrap bad` and nothing else.
#[cfg(test)]
const BOOT_DIRS: &str = "BD='/usr/bin /bin /usr/sbin /sbin'";

const BOOTSTRAP_SH: &str = r#"# The account's own `PATH`, as data for finding a CLI's file (never to run or look up anything). It
# is unset at once, so no child ever sees it.
OLDPATH=${TAUMINUS_OLDPATH:-$PATH}
unset TAUMINUS_OLDPATH
PATH=/usr/bin:/bin:/usr/sbin:/sbin; export PATH
unset ENV BASH_ENV CDPATH IFS
unalias -a 2>/dev/null
hash -r 2>/dev/null
# `T` is a root prefix and `U` the owner a file must have. They are fixed here and replaced only by
# a test that runs the script in a sandbox.
T=''
U=0
# The fixed directories the programs are looked for in. A test that runs the script in a sandbox
# replaces this line with the directory of its tools.
BD='/usr/bin /bin /usr/sbin /sbin'
# A newline, for taking exactly one off the end of a captured path.
NL='
'
# `bt NAME` sets `P_NAME` to the first real file (no link) of that name in the fixed directories,
# else to nothing.
bt() {
  for _d in $BD; do
    _f=$T$_d/$1
    if [ -f "$_f" ] && [ ! -L "$_f" ] && [ -x "$_f" ]; then eval "P_$1=\$_f"; return 0; fi
  done
  eval "P_$1="
}
tl() {
  _t=$1; shift
  eval "_p=\$P_$_t"
  [ -n "$_p" ] || return 127
  "$_p" "$@"
}
# `resolve PATH` sets `RES` to the canonical path of PATH, with no link left in it: `readlink -f`, and
# `realpath` when there is no `readlink -f`. It fails when neither answers. `readlink` is asked for no
# newline at all (`-n`): a BSD one adds its newline only when the path does not already end in one,
# so taking one off could take the name's own. `realpath` always adds exactly one, which is taken
# off. The answer counts only when it is the very file that was asked about (`-ef`).
resolve() {
  if _rv=$(tl readlink -n -f -- "$1" 2>/dev/null && printf x); then
    _rv=${_rv%x}
  else
    _rv=$(tl realpath -- "$1" 2>/dev/null && printf x) || return 1
    _rv=${_rv%x}
    case "$_rv" in *"$NL") _rv=${_rv%"$NL"};; *) return 1;; esac
  fi
  [ "$_rv" -ef "$1" ] || return 1
  RES=$_rv
}
# `closed` and `lsclosed` succeed when `$1` is `$U`'s and closed to a group and to anyone: the first
# asks `find`, the second `ls`. `chain` and `lschain` ask the same of every directory above it.
closed() {
  [ -n "$(tl find "$1" -maxdepth 0 -user "$U" ! -perm -020 ! -perm -002 2>/dev/null)" ]
}
lsclosed() {
  _o=$(tl ls -ldn "$1" 2>/dev/null) || return 1
  set -- $_o
  [ "${3:-}" = "$U" ] || return 1
  case ${1:-} in ?????w*|????????w*) return 1;; esac
}
chain() {
  closed "$1" || return 1
  d=${1%/*}
  while :; do
    closed "${d:-/}" || return 1
    if [ "$d" = "$T" ] || [ -z "$d" ]; then return 0; fi
    d=${d%/*}
  done
}
lschain() {
  lsclosed "$1" || return 1
  d=${1%/*}
  while :; do
    lsclosed "${d:-/}" || return 1
    if [ "$d" = "$T" ] || [ -z "$d" ]; then return 0; fi
    d=${d%/*}
  done
}
bootstrap_ok() {
  bt find; bt ls; bt readlink; bt realpath
  [ -n "$P_find" ] && [ -n "$P_ls" ] || return 1
  [ -n "$P_readlink" ] || [ -n "$P_realpath" ] || return 1
  lschain "$P_find" || return 1
  chain "$P_ls" || return 1
  # A copy of `find` or `ls` in another system directory is the same file or passes the check too.
  for _x in find ls; do
    eval "_p=\$P_$_x"
    for _d in $BD; do
      _o=$T$_d/$_x
      [ -f "$_o" ] && [ ! -L "$_o" ] || continue
      [ "$_o" -ef "$_p" ] || { if [ "$_x" = find ]; then lschain "$_o"; else chain "$_o"; fi; } || return 1
    done
  done
  for _x in readlink realpath; do
    eval "_p=\$P_$_x"
    [ -z "$_p" ] || chain "$_p" || return 1
  done
}
"#;

const AGENTS_SH: &str = r#"# The login's PATH is only data. Resolve the executable to its file without starting it.
for agent in claude codex opencode gemini; do
  rest=$OLDPATH
  while :; do
    dir=${rest%%:*}
    case "$rest" in *:*) rest=${rest#*:}; more=yes;; *) more='';; esac
    case "$dir" in /*)
      p=$dir/$agent
      if [ -f "$p" ] && [ -x "$p" ]; then
        case "$p" in *[[:space:][:cntrl:]]*) break;; esac
        if resolve "$p"; then
          # Read to its file. The checker names its layout from the target, by the same rule
          # the update advice follows, so the script holds no list of layouts of its own.
          rec inspected "$agent" "$p"
          # A target the record cannot hold (a tab, a newline) is left out: the CLI then goes
          # uncompared and unlabelled, and the other records stay readable.
          case $RES in *[[:cntrl:]]*) ;; *) rec target "$agent" "$RES";; esac
        fi
        break
      fi;;
    esac
    [ -n "$more" ] || break
  done
done
"#;

/// The request of the facts read: `/usr/bin/env -i PATH=<fixed> TAUMINUS_OLDPATH=<the account's PATH>
/// /bin/sh -c <script> tauminus <token>`. The account's `PATH` is data for finding the CLIs only.
/// The environment is emptied and `PATH` fixed before the interpreter starts, so no `ENV`,
/// `BASH_ENV`, `CDPATH` or `PATH` of the account reaches the script, and no word of the command is a
/// bare name. A host without `/usr/bin/env` or `/bin/sh` fails the read closed (exit 126 or 127).
pub(super) fn probe_request(token: &str) -> crate::ports::ExecRequest {
    let mut request = crate::ports::ExecRequest::new(vec![
        ENV_LAUNCHER.to_owned(),
        "-i".to_owned(),
        "PATH=/usr/bin:/bin:/usr/sbin:/sbin".to_owned(),
        crate::ports::FORWARD_PATH_WORD.to_owned(),
        SH_LAUNCHER.to_owned(),
        "-c".to_owned(),
        script(),
        "tauminus".to_owned(),
        token.to_owned(),
    ]);
    request.max_output = FACTS_CAP;
    request.live_only = true;
    request.trusted_launch = true;
    request.forward_path = true;
    request
}

/// The read-only script. The only variable text is the shell's own `$1` and the paths it finds,
/// each printed as a field of one record.
pub(super) fn script() -> String {
    format!(
        r#"set -u
export LC_ALL=C
{BOOTSTRAP_SH}# The read is framed by two lines carrying the token of this run (the first word after the script):
# whatever the shell printed before or after, a login banner for one, is outside them.
printf 'tauminus-begin %s\n' "${{1:-}}"
rec() {{ printf '%s\t%s\t%s\n' "$1" "$2" "$3"; }}
if ! bootstrap_ok; then
  rec bootstrap bad ''
  printf 'tauminus-end %s\n' "${{1:-}}"
  exit 0
fi
{AGENTS_SH}printf 'tauminus-end %s\n' "${{1:-}}"
"#
    )
}

#[derive(Debug, Default)]
pub(super) struct HostFacts {
    /// The layout of each inspected copy whose target was kept and is known
    /// ([`agent_layout`]), with the path of that copy.
    pub(super) agent_sources: BTreeMap<String, (String, String)>,
    /// The agent CLIs whose copy the read resolved to its file, with the path of that copy.
    /// A CLI missing here was skipped (a space in its path, a link that would not resolve)
    /// or not found: its layout is unknown, not merely unlisted.
    pub(super) agent_inspected: BTreeMap<String, String>,
    /// Where each inspected copy's link led when it was read, to check later that it still
    /// leads there.
    pub(super) agent_targets: BTreeMap<String, String>,
    /// The programs the read itself used were not all found at their fixed locations and closed to
    /// others: the read says nothing else.
    pub(super) bootstrap_bad: bool,
}

/// Whether `name` is an agent CLI the read looks for: one of the catalog's probe groups.
fn agent_cli(name: &str) -> bool {
    AgentProduct::from_key(Key::ProbeGroup, name).is_some()
}

/// The layout shown as an agent CLI's source.
pub(super) const NODE_PACKAGE: &str = "Node package";
pub(super) const NIX_STORE: &str = "Nix store";
pub(super) const HOMEBREW_CELLAR: &str = "Homebrew Cellar";

/// How the copy of `product` whose link led to `target` is managed: the one rule behind
/// both the source its row shows and whether its update advice compares it with npm.
///
/// Which store manages a copy is the domain's rule (`agent_inventory::managing_store`),
/// the one the host inventory follows: a copy inside the Nix store, or in a Homebrew keg
/// under any prefix (Linuxbrew's older `~/.linuxbrew`, a custom one), follows its store
/// even where it wraps a Node package, and Node's own keg (`Cellar/node/...`,
/// `Cellar/node@22/...`) is no such store. A Homebrew cask's copy has no layout the row
/// names. Any other copy is a Node package only when `agent_release::npm_source_at`
/// names its npm source: the file its link led to is one of the product's npm entry
/// points in the catalog, in a package not nested in another one. A native installer's
/// copy, or a file the catalog does not name, has no known layout.
pub(super) fn agent_layout(product: AgentProduct, target: &str) -> Option<&'static str> {
    use tauminus_domain::agent_inventory::{Store, managing_store};
    match managing_store(target) {
        Some(Store::Nix) => Some(NIX_STORE),
        Some(Store::HomebrewKeg) => Some(HOMEBREW_CELLAR),
        Some(Store::HomebrewCask) => None,
        None => matches!(
            tauminus_domain::agent_release::npm_source_at(product, target),
            tauminus_domain::agent_product::Fact::Known(_)
        )
        .then_some(NODE_PACKAGE),
    }
}

/// The layout of each inspected copy whose target the read kept, by [`agent_layout`],
/// keyed by CLI with the path of that copy. A copy with no known layout is left out.
fn agent_layouts(
    inspected: &BTreeMap<String, String>,
    targets: &BTreeMap<String, String>,
) -> BTreeMap<String, (String, String)> {
    inspected
        .iter()
        .filter_map(|(cli, path)| {
            let product = AgentProduct::from_key(Key::ProbeGroup, cli)?;
            let layout = agent_layout(product, targets.get(cli)?)?;
            Some((cli.clone(), (path.clone(), layout.to_owned())))
        })
        .collect()
}

/// Characters that reorder, hide or fake text: bidirectional controls, zero-width and invisible
/// marks, the line and paragraph separators, the soft hyphen, the interlinear annotation marks,
/// the tag characters and the filler characters that draw as blanks.
fn hides_text(c: char) -> bool {
    matches!(
        c,
        '\u{00ad}'
            | '\u{061c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{e0000}'..='\u{e007f}'
    )
}

/// The path of a CLI found on the host. It is never run or shown as a command: no control,
/// bidirectional or zero-width character, no space, 512 characters at most.
fn found_path(text: &str) -> Option<String> {
    let ok = text.starts_with('/')
        && text.chars().count() <= 512
        && !text
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || hides_text(c));
    ok.then(|| text.to_owned())
}

impl HostFacts {
    /// Takes one record. A path [`found_path`] refuses leaves its CLI without that record; it
    /// never costs the rest of the read.
    fn take(&mut self, kind: &str, a: &str, b: &str) -> Option<()> {
        let repeated = match kind {
            "bootstrap" if a == "bad" && b.is_empty() => {
                self.bootstrap_bad = true;
                false
            }
            "inspected" if agent_cli(a) => found_path(b)
                .and_then(|path| self.agent_inspected.insert(a.to_owned(), path))
                .is_some(),
            "target" if agent_cli(a) => found_path(b)
                .and_then(|path| self.agent_targets.insert(a.to_owned(), path))
                .is_some(),
            _ => return None,
        };
        (!repeated).then_some(())
    }
}

/// The lines of `text` between the begin line and the end line that carry `token`: what the
/// shell printed before the first or after the second is not part of the read. `None` when the
/// frame is not there, or is there twice.
fn framed<'a>(text: &'a str, token: &str) -> Option<impl Iterator<Item = &'a str>> {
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

/// The read's text, decoded a line at a time. A line that is not UTF-8 fails the read,
/// except a record of an agent CLI (its path or link target on a file system that
/// allows any bytes): that line is left out, and its CLI just goes without it.
fn readable(bytes: &[u8]) -> Option<String> {
    let optional = |line: &[u8]| line.starts_with(b"inspected\t") || line.starts_with(b"target\t");
    let mut text = String::with_capacity(bytes.len());
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        match std::str::from_utf8(line) {
            Ok(line) => text.push_str(line),
            Err(_) if optional(line) => {}
            Err(_) => return None,
        }
    }
    Some(text)
}

/// Reads the output of [`script`]. Any line outside the records above or a repeated fact fails the
/// read (`None`).
pub(super) fn parse(bytes: &[u8], token: &str) -> Option<HostFacts> {
    if bytes.len() > FACTS_CAP {
        return None;
    }
    let text = readable(bytes)?;
    let mut facts = HostFacts::default();
    for (i, line) in framed(&text, token)?.enumerate() {
        if i >= MAX_LINES {
            return None;
        }
        let fields: Vec<_> = line.split('\t').collect();
        let [kind, a, b] = fields[..] else {
            return None;
        };
        facts.take(kind, a, b)?;
    }
    facts.agent_sources = agent_layouts(&facts.agent_inspected, &facts.agent_targets);
    Some(facts)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The read of hand-written records, framed here so each test can say only what it is about.
    fn parse(records: &str) -> Option<HostFacts> {
        super::parse(
            format!("tauminus-begin \n{records}tauminus-end \n").as_bytes(),
            "",
        )
    }

    fn write_in_probe(script: &str) -> Option<&str> {
        for line in script
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
        {
            let mut words = line.split(|c: char| !c.is_ascii_alphanumeric() && c != '_');
            if let Some(word) = words.find(|word| {
                matches!(*word, "add" | "tee" | "sudo")
                    || ["install", "update", "upgrade"]
                        .iter()
                        .any(|verb| word.ends_with(verb))
            }) {
                return Some(word);
            }
            if let Some(write) = ["rm -f", "> /", ">>"]
                .into_iter()
                .find(|s| line.contains(s))
            {
                return Some(write);
            }
        }
        None
    }

    #[test]
    fn the_script_changes_nothing() {
        assert_eq!(write_in_probe(&script()), None);
        for (command, word) in [
            ("npm install codex", "install"),
            ("apt-get dist-upgrade", "upgrade"),
            ("/usr/bin/tee log", "tee"),
            ("echo x >> log", ">>"),
        ] {
            assert_eq!(write_in_probe(command), Some(word), "{command}");
        }
    }

    #[test]
    fn a_well_formed_read_parses() {
        let facts = parse(
            "inspected\tcodex\t/usr/local/bin/codex\n\
             target\tcodex\t/usr/lib/node_modules/@openai/codex/bin/codex.js\n\
             inspected\tclaude\t/usr/bin/claude\n",
        )
        .unwrap();
        assert!(!facts.bootstrap_bad);
        assert_eq!(facts.agent_inspected["codex"], "/usr/local/bin/codex");
        assert_eq!(facts.agent_inspected["claude"], "/usr/bin/claude");
        assert_eq!(
            facts.agent_targets["codex"],
            "/usr/lib/node_modules/@openai/codex/bin/codex.js"
        );
        assert!(!facts.agent_sources.contains_key("claude"));
        assert_eq!(
            facts.agent_sources["codex"],
            ("/usr/local/bin/codex".to_owned(), "Node package".to_owned())
        );
        assert!(parse("bootstrap\tbad\t\n").unwrap().bootstrap_bad);
    }

    #[test]
    fn hostile_or_malformed_reads_fail_closed() {
        let one = "inspected\tcodex\t/usr/bin/codex\n";
        for case in [
            "extra\tx\ty\n".to_owned(),
            "inspected\tcodex\n".to_owned(),
            "inspected\tcodex\t/usr/bin/codex\tmore\n".to_owned(),
            // The layout is worked out here: a read that names one is refused.
            "codex\t/usr/bin/codex\tNode package\n".to_owned(),
            "inspected\tevil\t/usr/bin/evil\n".to_owned(),
            "bootstrap\tgood\t\n".to_owned(),
            format!("{one}{one}"),
            "bootstrap\tbad\t\n".repeat(MAX_LINES + 1),
        ] {
            assert!(parse(&case).is_none(), "{}", case.escape_debug());
        }
        assert!(super::parse(b"", "").is_none());
        assert!(super::parse(&vec![b'x'; FACTS_CAP + 1], "").is_none());
        assert!(super::parse(b"tauminus-begin \n\xff\xfe\ntauminus-end \n", "").is_none());
    }

    #[test]
    fn a_path_the_record_cannot_keep_leaves_out_only_its_cli() {
        for odd in [
            "relative/codex",
            "/a b/codex",
            "/usr/bin/c\u{202e}odex",
            "/usr/bin/c\u{200b}odex",
            "/usr/bin/c\u{1b}odex",
            &format!("/{}", "a".repeat(512)),
        ] {
            let facts = parse(&format!(
                "inspected\tcodex\t{odd}\ntarget\tcodex\t{odd}\ninspected\tclaude\t/usr/bin/claude\n"
            ))
            .unwrap();
            assert!(!facts.agent_inspected.contains_key("codex"), "{odd:?}");
            assert!(!facts.agent_sources.contains_key("codex"), "{odd:?}");
            assert!(facts.agent_inspected.contains_key("claude"), "{odd:?}");
        }
    }

    #[test]
    fn a_cli_record_that_is_not_utf8_is_left_out_and_the_rest_read() {
        // `/opt/caf\xe9/claude`: one Latin-1 byte, a name Linux allows.
        let mut bytes = b"tauminus-begin \n".to_vec();
        bytes.extend_from_slice(b"inspected\tclaude\t/usr/local/bin/claude\n");
        bytes.extend_from_slice(b"target\tclaude\t/opt/caf\xe9/claude\n");
        bytes.extend_from_slice(b"tauminus-end \n");
        let facts = super::parse(&bytes, "").expect("the other records are still read");
        assert_eq!(facts.agent_inspected["claude"], "/usr/local/bin/claude");
        assert!(!facts.agent_targets.contains_key("claude"));
        assert!(!facts.agent_sources.contains_key("claude"));
    }

    #[test]
    fn only_what_is_between_the_frame_lines_of_this_run_is_read() {
        let records = "inspected\tcodex\t/usr/bin/codex\n";
        let read = |text: &str, token: &str| super::parse(text.as_bytes(), token);
        // A login banner before and after is outside the frame.
        let noisy = format!(
            "Welcome to host\nLast login: now\ntauminus-begin t1\n{records}tauminus-end t1\nlogout\n"
        );
        assert_eq!(read(&noisy, "t1").unwrap().agent_inspected.len(), 1);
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
        let forged = format!("bootstrap\tbad\t\ntauminus-begin t1\n{records}tauminus-end t1\n");
        assert!(!read(&forged, "t1").unwrap().bootstrap_bad);
    }

    #[test]
    fn a_full_reply_fits_its_limit_with_room_for_a_banner() {
        // The worst read: every line the parser allows, each with the longest path (four bytes a
        // character).
        const { assert!(MAX_LINES * (512 * 4 + 32) + 2 * (32 + 20) + 2048 <= FACTS_CAP) };
    }

    /// Runs the real script against copies of a few plain tools, under a root prefix of its own.
    #[cfg(unix)]
    struct Sandbox {
        dir: std::path::PathBuf,
    }

    #[cfg(unix)]
    impl Sandbox {
        fn new(name: &str) -> Self {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let unique = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            // Canonical: macOS's temporary directory is below the `/var` link.
            let dir = std::env::temp_dir().canonicalize().unwrap().join(format!(
                "tauminus-facts-{}-{unique}-{name}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            for sub in ["usr/bin", "path"] {
                std::fs::create_dir_all(dir.join(sub)).unwrap();
            }
            for tool in ["find", "readlink", "ls"] {
                let real = ["/usr/bin", "/bin"]
                    .iter()
                    .map(|d| std::path::Path::new(d).join(tool))
                    .find(|p| p.exists())
                    .unwrap_or_else(|| panic!("{tool} is missing on this machine"));
                // A copy, not a link: the read takes a tool only as a real file in a fixed place.
                std::fs::copy(real, dir.join("usr/bin").join(tool)).unwrap();
            }
            Self { dir }
        }

        #[expect(
            clippy::disallowed_methods,
            reason = "a test runs a fixed script once, with no async runtime to block"
        )]
        fn run(&self, script: &str) -> String {
            use std::os::unix::fs::MetadataExt;
            // The read trusts files owned by the account that made them: the sandbox is not root's.
            let owner = std::fs::metadata(&self.dir).unwrap().uid();
            let script = script
                .replacen("T=''", &format!("T='{}'", self.dir.display()), 1)
                .replacen("U=0", &format!("U={owner}"), 1);
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(script)
                .env_clear()
                .env("PATH", self.dir.join("path"))
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap()
        }

        fn read(&self) -> HostFacts {
            let output = self.run(&script());
            super::parse(output.as_bytes(), "").unwrap_or_else(|| panic!("unreadable: {output:?}"))
        }
    }

    #[cfg(unix)]
    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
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

    /// A catalog product the host check probes is looked for by the facts read too.
    #[test]
    fn the_read_looks_for_every_probed_agent_cli() {
        let line = AGENTS_SH
            .lines()
            .find(|line| line.starts_with("for agent in "))
            .unwrap();
        let listed: Vec<_> = line
            .trim_start_matches("for agent in ")
            .trim_end_matches("; do")
            .split(' ')
            .collect();
        let probed: Vec<_> = tauminus_domain::agent_release::probed_clis()
            .map(|(_, cli)| cli)
            .collect();
        assert_eq!(listed, probed);
    }

    #[cfg(unix)]
    #[test]
    fn a_target_the_record_cannot_hold_is_left_out() {
        let line = AGENTS_SH
            .lines()
            .find(|line| line.contains("case $RES in *[[:cntrl:]]*)"))
            .unwrap();
        for (res, kept) in [
            ("/opt/claude/bin/claude", true),
            ("/opt/a\tb/claude", false),
        ] {
            let script = format!(
                "rec() {{ printf '%s|%s|%s' \"$1\" \"$2\" \"$3\"; }}\nagent=claude\nRES=$(printf '{res}')\n{line}\n"
            );
            let out = Sandbox::new("agent-target").run(&script);
            assert_eq!(out.contains("target|claude|"), kept, "{res:?}: {out:?}");
        }
    }

    #[test]
    fn a_copy_s_layout_follows_its_store_before_its_npm_entry_point() {
        use tauminus_domain::agent_product::AgentProduct::{ClaudeCode, GeminiCli, OpenCode};
        let node = "lib/node_modules/@google/gemini-cli/dist/index.js";
        for (product, target, layout) in [
            (
                GeminiCli,
                format!("/opt/homebrew/Cellar/gemini-cli/0.73.0/libexec/{node}"),
                Some(HOMEBREW_CELLAR),
            ),
            (
                GeminiCli,
                format!("/home/linuxbrew/.linuxbrew/Cellar/gemini-cli/1/libexec/{node}"),
                Some(HOMEBREW_CELLAR),
            ),
            // A keg under a prefix the script never listed is still Homebrew's.
            (
                GeminiCli,
                format!("/home/me/.linuxbrew/Cellar/gemini-cli/0.35.3/libexec/{node}"),
                Some(HOMEBREW_CELLAR),
            ),
            (
                GeminiCli,
                format!("/nix/store/abc-gemini-cli-0.73.0/{node}"),
                Some(NIX_STORE),
            ),
            (GeminiCli, format!("/usr/{node}"), Some(NODE_PACKAGE)),
            (
                GeminiCli,
                format!("/opt/homebrew/{node}"),
                Some(NODE_PACKAGE),
            ),
            // npm installed into Node's own keg: npm's, not a formula's.
            (
                GeminiCli,
                format!("/usr/local/Cellar/node@22/22.1.0/{node}"),
                Some(NODE_PACKAGE),
            ),
            // The entry points of the current npm releases, from the catalog.
            (
                GeminiCli,
                "/usr/lib/node_modules/@google/gemini-cli/bundle/gemini.js".to_owned(),
                Some(NODE_PACKAGE),
            ),
            (
                ClaudeCode,
                "/usr/lib/node_modules/@anthropic-ai/claude-code/bin/claude.exe".to_owned(),
                Some(NODE_PACKAGE),
            ),
            (
                OpenCode,
                "/usr/lib/node_modules/opencode-ai/bin/opencode.exe".to_owned(),
                Some(NODE_PACKAGE),
            ),
            // Another product's package, a native install, a cask: no known layout.
            (ClaudeCode, format!("/usr/{node}"), None),
            (
                ClaudeCode,
                "/home/me/.local/share/claude/versions/2.1.4".to_owned(),
                None,
            ),
            (
                GeminiCli,
                "/opt/homebrew/Caskroom/gemini/1/gemini".to_owned(),
                None,
            ),
            // A cask that wraps the npm package is the cask's, not npm's, as the inventory
            // says.
            (
                GeminiCli,
                format!("/opt/homebrew/Caskroom/gemini/1/libexec/{node}"),
                None,
            ),
            // So is a package nested in another package's `node_modules`.
            (
                GeminiCli,
                "/usr/lib/node_modules/wrapper/node_modules/@google/gemini-cli/dist/index.js"
                    .to_owned(),
                None,
            ),
        ] {
            assert_eq!(agent_layout(product, &target), layout, "{target}");
        }
    }

    /// A program planted in a directory several accounts may write (`/usr/local/bin`, `/opt/bin`, a
    /// home directory, the first directory of `PATH`) under the name of each bootstrap tool, logging
    /// when it runs.
    #[cfg(unix)]
    fn plant_fakes(box_: &Sandbox) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let log = box_.dir.join("fake-ran");
        for dir in [
            "usr/local/bin",
            "usr/local/sbin",
            "opt/bin",
            "home/bin",
            "path",
        ] {
            let d = box_.dir.join(dir);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o777)).unwrap();
            for name in [
                "find", "ls", "id", "uname", "readlink", "realpath", "awk", "cut", "head", "true",
                "env",
            ] {
                let file = d.join(name);
                std::fs::write(
                    &file,
                    format!(
                        "#!/bin/sh\necho {dir}/{name} >> {}\nexit 0\n",
                        log.display()
                    ),
                )
                .unwrap();
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        log
    }

    /// The facts command has no bare name in it: `/usr/bin/env -i PATH=<fixed> /bin/sh -c <script>`,
    /// and the SSH wrapper that carries it is `/bin/sh -c 'exec "$@"' sh /usr/bin/env ...`.
    #[test]
    fn the_facts_command_and_its_wrapper_name_no_program_by_a_bare_word() {
        let request = probe_request("tok");
        assert_eq!(
            request.argv[..6],
            [
                "/usr/bin/env",
                "-i",
                "PATH=/usr/bin:/bin:/usr/sbin:/sbin",
                crate::ports::FORWARD_PATH_WORD,
                "/bin/sh",
                "-c"
            ]
        );
        assert!(request.trusted_launch && request.forward_path);
        assert_eq!(request.argv[6], script());
        let wired = crate::preflight::wire_argv(&request.argv);
        assert_eq!(wired[..6], request.argv[..6]);
        assert!(wired[6].starts_with("eval \"$(printf %b '"));
        let mut request = request;
        request.argv = wired;
        let command = crate::host_access::remote_command(&request).unwrap();
        assert!(
            command.starts_with(
                "/bin/sh -c 'exec \"$@\" 2>/dev/null' sh '/usr/bin/env' '/usr/bin/env' '-i' "
            ),
            "{command}"
        );
        // The words of every launcher are absolute paths.
        let words: Vec<&str> = command.split(' ').take(8).collect();
        for at in [0, 6, 7] {
            assert!(words[at].trim_matches('\'').starts_with('/'), "{words:?}");
        }
        // The account's `PATH` is one word the login shell expands, in double quotes, as data.
        assert!(
            command.contains(
                " 'PATH=/usr/bin:/bin:/usr/sbin:/sbin' TAUMINUS_OLDPATH=\"$PATH\" '/bin/sh' "
            ),
            "{command}"
        );
    }

    /// A hostile directory first on `PATH`, with a fake of `sh`, `env`, `ls`, `find`, `readlink` and
    /// the rest of the read's tools: the facts command through the local dispatch (the argv run as
    /// it is) and through the SSH one (the wrapper's command text run by a login shell) runs none.
    #[cfg(target_os = "linux")]
    #[expect(
        clippy::disallowed_methods,
        reason = "a test runs the read-only facts command on this machine, with no async runtime to block"
    )]
    #[test]
    fn a_hostile_first_directory_of_path_runs_nothing_for_the_facts_read_locally_or_over_ssh() {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("tauminus-facts-launch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("ran");
        for name in [
            "sh", "env", "ls", "find", "readlink", "realpath", "id", "uname", "awk", "cut", "head",
            "bash", "dash", "true", "sudo", "printf", "cat",
        ] {
            let file = dir.join(name);
            std::fs::write(
                &file,
                format!("#!/bin/sh\necho {name} >> {}\nexit 1\n", log.display()),
            )
            .unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let hostile = format!("{}:/usr/bin:/bin", dir.display());
        let startup = dir.join("startup.sh");
        std::fs::write(&startup, format!("echo startup >> {}\n", log.display())).unwrap();
        let token = "launch-token";
        let request = probe_request(token);
        // Local: the argv is spawned as it is.
        let argv: Vec<String> = request
            .argv
            .iter()
            .map(|w| {
                if w == crate::ports::FORWARD_PATH_WORD {
                    crate::ports::forwarded_path_word(std::ffi::OsStr::new(&hostile))
                } else {
                    w.clone()
                }
            })
            .collect();
        let local = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .env_clear()
            .env("PATH", &hostile)
            .env("ENV", &startup)
            .env("BASH_ENV", &startup)
            .output()
            .unwrap();
        // SSH: the wrapper's text is what the login shell gets.
        let mut wired = probe_request(token);
        wired.argv = crate::preflight::wire_argv(&request.argv);
        let command = crate::host_access::remote_command(&wired).unwrap();
        let ssh = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(&command)
            .env_clear()
            .env("PATH", &hostile)
            .env("ENV", &startup)
            .env("BASH_ENV", &startup)
            .output()
            .unwrap();
        for (path, out) in [("local", local), ("ssh", ssh)] {
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(
                text.contains(&format!("tauminus-begin {token}")),
                "{path}: {text} {:?}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let ran = std::fs::read_to_string(&log).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(ran, "", "a program of the hostile directory ran");
    }

    /// Each of `find` and `ls` vouches for the other and neither is taken on its own word: a `find`
    /// that says every directory is closed does not hide a directory `ls` shows writable, and an
    /// `ls` that shows every directory closed does not hide one `find` finds writable.
    #[cfg(unix)]
    #[test]
    fn find_and_ls_check_each_other_and_a_liar_among_them_does_not_pass() {
        use std::os::unix::fs::PermissionsExt;
        for (liar, body) in [
            ("find", "echo \"$1\""),
            ("ls", "echo \"drwxr-xr-x 2 $(id -u) 0 0 Jan 1 00:00 $2\""),
        ] {
            let box_ = Sandbox::new(&format!("liar-{liar}"));
            // The directory of the tools is writable by a group.
            std::fs::set_permissions(
                box_.dir.join("usr/bin"),
                std::fs::Permissions::from_mode(0o775),
            )
            .unwrap();
            // The liar answers "closed" about everything.
            let path = box_.dir.join("usr/bin").join(liar);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(box_.read().bootstrap_bad, "a lying {liar} passed");
        }
    }

    /// The same tool in two system directories is accepted when it is one file (a merged `/usr`) or
    /// when each copy passes the check, and refused when the other copy fails it.
    #[cfg(unix)]
    #[test]
    fn a_second_copy_of_a_bootstrap_tool_must_be_the_same_file_or_pass_too() {
        use std::os::unix::fs::PermissionsExt;
        // Merged /usr: /bin is a link to usr/bin, one file.
        let box_ = Sandbox::new("merged-bootstrap");
        std::os::unix::fs::symlink(box_.dir.join("usr/bin"), box_.dir.join("bin")).unwrap();
        assert!(!box_.read().bootstrap_bad);
        // A different `find` in /bin, in a directory a group can write: refused.
        let box_ = Sandbox::new("second-copy");
        std::fs::create_dir_all(box_.dir.join("bin")).unwrap();
        std::fs::copy(box_.dir.join("usr/bin/find"), box_.dir.join("bin/find")).unwrap();
        std::fs::set_permissions(box_.dir.join("bin"), std::fs::Permissions::from_mode(0o775))
            .unwrap();
        assert!(box_.read().bootstrap_bad);
        // The same copy in a closed directory passes.
        std::fs::set_permissions(box_.dir.join("bin"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        assert!(!box_.read().bootstrap_bad);
    }

    /// Every bootstrap tool is a regular file: a link in a system directory is not taken.
    #[cfg(unix)]
    #[test]
    fn a_bootstrap_tool_that_is_a_link_is_not_taken() {
        let box_ = Sandbox::new("link-tool");
        let real = box_.dir.join("usr/bin/find");
        let moved = box_.dir.join("usr/find-real");
        std::fs::rename(&real, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &real).unwrap();
        assert!(box_.read().bootstrap_bad);
    }

    /// The directories the read looks for its own tools in are four, the system's: never
    /// `/usr/local`, `/opt`, a home directory or the inherited `PATH`.
    #[test]
    fn the_bootstrap_looks_in_the_four_system_directories_and_nowhere_else() {
        assert_eq!(BOOTSTRAP_SH.matches("BD='").count(), 1);
        assert!(BOOTSTRAP_SH.contains(BOOT_DIRS));
        for place in ["/usr/local", "/opt", "$HOME", "$OLDPATH", "command -v"] {
            assert!(!BOOTSTRAP_SH.contains(place), "{place}");
        }
        assert_eq!(
            BOOTSTRAP_SH.matches("$PATH").count(),
            1,
            "only `OLDPATH=$PATH`"
        );
    }

    /// The account's `PATH` the read is given names candidates and nothing else.
    #[test]
    fn the_forwarded_path_is_data_for_discovery_only() {
        let text = script();
        assert!(text.contains("OLDPATH=${TAUMINUS_OLDPATH:-$PATH}\nunset TAUMINUS_OLDPATH"));
        assert_eq!(text.matches("$OLDPATH").count(), 1);
        assert!(text.contains("rest=$OLDPATH"));
        assert!(!text.contains("export OLDPATH"));
    }

    /// The programs that check the others are themselves checked: one that someone but its owner
    /// can change, or a directory above one, stops the read.
    #[cfg(unix)]
    #[test]
    fn a_bootstrap_tool_or_its_directory_that_others_can_change_stops_the_read() {
        use std::os::unix::fs::PermissionsExt;
        assert!(!Sandbox::new("bootstrap-ok").read().bootstrap_bad);
        for (name, mode) in [
            ("usr/bin/find", 0o777),
            ("usr/bin/ls", 0o777),
            ("usr/bin/readlink", 0o777),
            ("usr/bin", 0o775),
            ("usr", 0o757),
        ] {
            let box_ = Sandbox::new("bootstrap-open");
            let path = box_.dir.join(name);
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            assert!(box_.read().bootstrap_bad, "{name}");
        }
    }

    /// Fakes in writable directories never run and never vouch: with the real tools in place the
    /// read runs none of them, and without one it is not served by a fake.
    #[cfg(unix)]
    #[test]
    fn a_fake_bootstrap_tool_in_a_writable_directory_never_runs_and_never_vouches() {
        for gone in [None, Some("ls"), Some("find")] {
            let box_ = Sandbox::new("fakes");
            let log = plant_fakes(&box_);
            if let Some(gone) = gone {
                std::fs::remove_file(box_.dir.join("usr/bin").join(gone)).unwrap();
            }
            assert_eq!(box_.read().bootstrap_bad, gone.is_some(), "{gone:?}");
            assert_eq!(
                std::fs::read_to_string(&log).unwrap_or_default(),
                "",
                "{gone:?}"
            );
        }
    }

    /// The first copy on the account's `PATH` is followed to its file and never started.
    #[cfg(unix)]
    #[test]
    fn a_cli_on_path_is_read_through_its_link_and_not_run() {
        let box_ = Sandbox::new("agent");
        place(
            &box_,
            "/x/node_modules/@openai/codex/bin/codex.js",
            0o755,
            0o755,
        );
        let target = box_.dir.join("x/node_modules/@openai/codex/bin/codex.js");
        let ran = box_.dir.join("ran");
        std::fs::write(
            &target,
            format!("#!/bin/sh\necho ran > {}\n", ran.display()),
        )
        .unwrap();
        let entry = box_.dir.join("path/codex");
        std::os::unix::fs::symlink(&target, &entry).unwrap();
        let facts = box_.read();
        let entry = entry.display().to_string();
        assert_eq!(facts.agent_inspected["codex"], entry);
        assert_eq!(facts.agent_targets["codex"], target.display().to_string());
        assert_eq!(
            facts.agent_sources["codex"],
            (entry, "Node package".to_owned())
        );
        assert!(!ran.exists());
    }
}
