// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Foreground activity in a local terminal, sampled only when asked.
//! Windows inspects descendants' executable names. Linux and macOS inspect the
//! foreground group leader's executable and, for known interpreters only,
//! its script entry point. Only the closed set of badge identifiers leaves here.

#[cfg(any(target_os = "linux", test))]
pub(crate) mod group;
#[cfg(any(windows, target_os = "linux", test))]
pub(crate) mod identity;
#[cfg(target_os = "linux")]
pub(crate) mod linux;
#[cfg(target_os = "macos")]
pub(crate) mod macos;
#[cfg(any(windows, test))]
pub(crate) mod probe;
#[cfg(any(windows, target_os = "linux", test))]
pub(crate) mod roots;
#[cfg(windows)]
pub(crate) mod windows;

#[cfg(any(windows, test))]
use std::collections::{HashMap, HashSet, VecDeque};
#[cfg(any(target_os = "linux", target_os = "macos", test))]
use std::io::{BufRead, BufReader, Read};
#[cfg(any(target_os = "linux", target_os = "macos", test))]
use std::path::Path;
#[cfg(any(windows, target_os = "linux", target_os = "macos", test))]
use tauminus_app::ports::{Foreground, ForegroundAgent};

#[cfg(any(windows, target_os = "linux", target_os = "macos", test))]
fn agent(name: &str) -> Option<ForegroundAgent> {
    use ForegroundAgent::{ClaudeCode, Codex, Cursor, GeminiCli, Hermes, Omp, OpenCode, Pi};
    Some(match name {
        "claude" => ClaudeCode,
        "codex" => Codex,
        "opencode" => OpenCode,
        "gemini" => GeminiCli,
        "hermes" => Hermes,
        "omp" => Omp,
        "pi" => Pi,
        "cursor-agent" => Cursor,
        _ => return None,
    })
}

#[cfg(windows)]
pub(crate) fn below(shell: u32) -> Foreground {
    descendants(&processes().unwrap_or_default(), shell)
}

#[cfg(target_os = "linux")]
pub(crate) fn in_front(leader: Option<i32>, shell: Option<i32>) -> Foreground {
    let Some(pid) = leader.filter(|&pid| pid > 0 && Some(pid) != shell) else {
        return Foreground::Idle;
    };
    let dir = std::path::PathBuf::from(format!("/proc/{pid}"));
    let Ok(exe) = std::fs::read_link(dir.join("exe")) else {
        return Foreground::Running;
    };
    classify_executable(&exe, || std::fs::File::open(dir.join("cmdline")).ok())
}

/// The same for the shell `shell` alone, whose terminal another process holds.
#[cfg(target_os = "linux")]
pub(crate) fn of_shell(shell: i32) -> Foreground {
    let stat = std::fs::read_to_string(format!("/proc/{shell}/stat")).unwrap_or_default();
    in_front(terminal_group(&stat), Some(shell))
}

/// The foreground group in a process's `stat` line. The program's name is in
/// parentheses and may hold anything.
#[cfg(any(target_os = "linux", test))]
fn terminal_group(stat: &str) -> Option<i32> {
    let (_, after) = stat.rsplit_once(')')?;
    after.split_whitespace().nth(5)?.parse().ok()
}

#[cfg(target_os = "macos")]
pub(crate) use macos::of_shell;

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub(crate) fn of_shell(_shell: i32) -> tauminus_app::ports::Foreground {
    tauminus_app::ports::Foreground::Idle
}

/// Classifies a process by its resolved executable path. Claude Code's own
/// installer runs a binary named after its version, reached through a
/// `claude` symlink, so the name alone would miss it.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn classify_executable<R: Read>(exe: &Path, cmdline: impl FnOnce() -> Option<R>) -> Foreground {
    if native_claude(exe) {
        return Foreground::Agent(ForegroundAgent::ClaudeCode);
    }
    let name = exe.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    classify(name, cmdline)
}

/// `~/.local/share/claude/versions/<version>`, where the native installer
/// keeps each release.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn native_claude(exe: &Path) -> bool {
    let version = exe.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let mut parts = version.split('.');
    let numeric = parts
        .by_ref()
        .take(3)
        .filter(|part| !part.is_empty() && part.bytes().all(|c| c.is_ascii_digit()));
    numeric.count() == 3
        && parts.next().is_none()
        && exe
            .parent()
            .is_some_and(|dir| dir.ends_with(".local/share/claude/versions"))
}

/// The Node package entry points host installation inventory uses, matched
/// on whole trailing components of the script a Node runtime runs.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
const NODE_ENTRY_POINTS: [(&str, ForegroundAgent); 4] = [
    (
        "node_modules/@anthropic-ai/claude-code/cli.js",
        ForegroundAgent::ClaudeCode,
    ),
    (
        "node_modules/@openai/codex/bin/codex.js",
        ForegroundAgent::Codex,
    ),
    (
        "node_modules/opencode-ai/bin/opencode",
        ForegroundAgent::OpenCode,
    ),
    (
        "node_modules/@google/gemini-cli/dist/index.js",
        ForegroundAgent::GeminiCli,
    ),
];

/// The console scripts a Python interpreter may run, matched the same way.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
const PYTHON_ENTRY_POINTS: [(&str, ForegroundAgent); 1] = [("bin/hermes", ForegroundAgent::Hermes)];

/// The agent whose entry point ends `path`, if any.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn entry_point(table: &[(&str, ForegroundAgent)], path: &Path) -> Option<ForegroundAgent> {
    table
        .iter()
        .find_map(|&(suffix, id)| path.ends_with(suffix).then_some(id))
}

/// Only a supported interpreter may use its first script argument to identify an agent.
/// An ordinary executable's operands are never read, even if one happens to name an agent.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn classify<R: Read>(name: &str, cmdline: impl FnOnce() -> Option<R>) -> Foreground {
    if let Some(found) = agent(name) {
        return Foreground::Agent(found);
    }
    let python = name == "python"
        || name == "python3"
        || name
            .strip_prefix("python3.")
            .is_some_and(|v| !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit()));
    if !matches!(name, "node" | "nodejs" | "bun") && !python {
        return Foreground::Running;
    }
    let Some(input) = cmdline() else {
        return Foreground::Running;
    };
    // Two paths at Linux's PATH_MAX, which exceeds macOS's, plus their delimiters. A missing or truncated script isn't a match.
    let mut input = BufReader::new(input.take(2 * 4096 + 2));
    let mut script = Vec::new();
    if input.skip_until(0).is_err()
        || input.read_until(0, &mut script).is_err()
        || script.pop() != Some(0)
    {
        return Foreground::Running;
    }
    let Some(path) = std::str::from_utf8(&script)
        .ok()
        .filter(|s| !s.starts_with('-'))
        .map(Path::new)
    else {
        return Foreground::Running;
    };
    let found = if python {
        entry_point(&PYTHON_ENTRY_POINTS, path)
    } else {
        entry_point(&NODE_ENTRY_POINTS, path).or_else(|| {
            let parent = path.parent()?;
            if !parent.ends_with("bin") && !parent.ends_with("node_modules/.bin") {
                return None;
            }
            let id = agent(path.file_name()?.to_str()?)?;
            (id != ForegroundAgent::Hermes).then_some(id)
        })
    };
    found.map_or(Foreground::Running, Foreground::Agent)
}

/// The nearest recognized descendant wins. Ordinary children keep the watch running.
#[cfg(any(windows, test))]
fn descendants(processes: &[(u32, u32, String)], root: u32) -> Foreground {
    let mut children: HashMap<u32, Vec<usize>> = HashMap::new();
    for (at, &(pid, parent, _)) in processes.iter().enumerate() {
        if pid != parent {
            children.entry(parent).or_default().push(at);
        }
    }
    let mut seen = HashSet::from([root]);
    let mut queue = VecDeque::from([root]);
    let mut state = Foreground::Idle;
    while let Some(pid) = queue.pop_front() {
        for &at in children.get(&pid).map_or(&[][..], Vec::as_slice) {
            let (child, _, name) = &processes[at];
            if seen.insert(*child) {
                let name = name
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(name)
                    .to_ascii_lowercase();
                let name = name.strip_suffix(".exe").unwrap_or(&name);
                if let Some(found) = agent(name) {
                    return Foreground::Agent(found);
                }
                if name != "conhost" {
                    state = Foreground::Running;
                }
                queue.push_back(*child);
            }
        }
    }
    state
}

/// Every process on the system, from one Toolhelp snapshot; `None` when
/// the snapshot could not be taken.
#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "Toolhelp has no safe binding in the dependency tree; the calls take a fresh entry and the snapshot's own handle"
)]
fn processes() -> Option<Vec<(u32, u32, String)>> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    // SAFETY: takes plain flags and returns a handle this function owns.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut entry = PROCESSENTRY32W {
        dwSize: u32::try_from(size_of::<PROCESSENTRY32W>()).unwrap_or(u32::MAX),
        ..PROCESSENTRY32W::default()
    };
    let mut found = Vec::new();
    // SAFETY: `snapshot` is valid and `entry` is a live entry with its size set.
    let mut more = unsafe { Process32FirstW(snapshot, &raw mut entry) } != 0;
    while more {
        let len = entry
            .szExeFile
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(entry.szExeFile.len());
        found.push((
            entry.th32ProcessID,
            entry.th32ParentProcessID,
            String::from_utf16_lossy(&entry.szExeFile[..len]),
        ));
        // SAFETY: as for Process32FirstW.
        more = unsafe { Process32NextW(snapshot, &raw mut entry) } != 0;
    }
    // SAFETY: closes the handle opened above, once.
    unsafe { CloseHandle(snapshot) };
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(entries: &[(u32, u32, &str)]) -> Vec<(u32, u32, String)> {
        entries
            .iter()
            .map(|&(pid, parent, name)| (pid, parent, name.to_owned()))
            .collect()
    }

    /// Every name and script entry point recognized here is catalog evidence
    /// for the same product (`tauminus_domain::agent_product`): the test walks
    /// the tables `classify` reads, so a new entry needs a catalog entry.
    #[test]
    fn recognized_names_and_entry_points_are_catalog_evidence() {
        use tauminus_domain::agent_product::{EntryKind, by_entry_point, candidates};
        let commands = [
            "claude",
            "codex",
            "opencode",
            "gemini",
            "hermes",
            "omp",
            "pi",
            "cursor-agent",
        ];
        let agents: Vec<_> = commands.map(|c| agent(c).unwrap()).into();
        assert_eq!(agents, ForegroundAgent::ALL);
        for (command, found) in commands.into_iter().zip(agents) {
            assert!(
                candidates(command).any(|c| c.product == found.candidate()),
                "{command}"
            );
        }
        let tables = [
            ("node", "/lib/", &NODE_ENTRY_POINTS[..], EntryKind::Script),
            (
                "python3",
                "/test/venv/",
                &PYTHON_ENTRY_POINTS[..],
                EntryKind::Python,
            ),
        ];
        for (interpreter, prefix, table, kind) in tables {
            for &(suffix, id) in table {
                let path = format!("{prefix}{suffix}");
                let argv = format!("{interpreter}\0{path}\0");
                assert_eq!(
                    classify(interpreter, || Some(argv.as_bytes())),
                    Foreground::Agent(id),
                    "{path}"
                );
                assert_eq!(
                    by_entry_point(&path, kind).collect::<Vec<_>>(),
                    [id.candidate()],
                    "{path} is not a {kind:?} entry point of the same product"
                );
            }
        }
        // The native installer's versioned binary is the catalog's native entry point.
        let native = "/home/test/.local/share/claude/versions/2.1.354";
        assert!(native_claude(Path::new(native)));
        assert_eq!(
            by_entry_point(native, EntryKind::Native).collect::<Vec<_>>(),
            [ForegroundAgent::ClaudeCode.candidate()]
        );
        // The catalog's generic `agent` alias stays unmatched here.
        assert_eq!(agent("agent"), None);
    }

    #[test]
    fn windows_distinguishes_idle_ordinary_and_nearest_agent() {
        let list = tree(&[
            (10, 1, "pwsh.exe"),
            (11, 10, "ConHost.EXE"),
            (12, 10, "node.exe"),
            (13, 12, r"C:\bin\Codex.EXE"),
            (14, 13, "claude.exe"),
            (20, 1, "other.exe"),
        ]);
        assert_eq!(
            descendants(&list, 10),
            Foreground::Agent(ForegroundAgent::Codex)
        );
        assert_eq!(descendants(&list[..3], 10), Foreground::Running);
        assert_eq!(descendants(&list[..2], 10), Foreground::Idle);
        assert_eq!(
            descendants(&tree(&[(10, 12, "shell.exe"), (12, 10, "other.exe")]), 10),
            Foreground::Running
        );
    }

    #[test]
    fn a_program_name_cannot_forge_its_terminals_group() {
        let line = "7 (a) 1 2 3 4 99 (x) y) S 1 7 7 34816 41 4194304 0";
        assert_eq!(terminal_group(line), Some(41));
        assert_eq!(terminal_group(""), None);
        assert_eq!(terminal_group("7 (sh) S 1"), None);
    }

    #[test]
    fn native_agents_and_ordinary_programs_never_read_operands() {
        for name in [
            "claude",
            "codex",
            "opencode",
            "gemini",
            "hermes",
            "omp",
            "pi",
            "cursor-agent",
        ] {
            assert_eq!(
                classify(name, || -> Option<&[u8]> {
                    panic!("unexpected cmdline read")
                }),
                Foreground::Agent(agent(name).unwrap())
            );
        }
        for name in ["less", "sh", "other", "codex-notes"] {
            assert_eq!(
                classify(name, || -> Option<&[u8]> {
                    panic!("unexpected cmdline read")
                }),
                Foreground::Running
            );
        }
    }

    #[test]
    fn the_native_installers_versioned_binary_is_claude_code() {
        let claude = Foreground::Agent(ForegroundAgent::ClaudeCode);
        let none = || -> Option<&[u8]> { panic!("unexpected cmdline read") };
        for exe in [
            "/Users/test/.local/share/claude/versions/2.1.354",
            "/home/test/.local/share/claude/versions/10.0.1",
            "/usr/local/bin/claude",
        ] {
            assert_eq!(classify_executable(Path::new(exe), none), claude, "{exe}");
        }
        for exe in [
            "/Users/test/.local/share/claude/versions/2.1",
            "/Users/test/.local/share/claude/versions/2.1.354.bak",
            "/Users/test/.local/share/claude/versions/2.1.x",
            "/Users/test/.local/share/other/versions/2.1.354",
            "/Users/test/claude/versions/2.1.354",
            "/opt/bin/2.1.354",
        ] {
            assert_eq!(
                classify_executable(Path::new(exe), none),
                Foreground::Running,
                "{exe}"
            );
        }
    }

    #[test]
    fn interpreter_recognizes_installed_entry_points_only() {
        for (exe, argv, id) in [
            (
                "node",
                "node\0/usr/lib/node_modules/.bin/codex\0exec\0",
                "codex",
            ),
            (
                "node",
                "node\0/lib/node_modules/@openai/codex/bin/codex.js\0",
                "codex",
            ),
            (
                "nodejs",
                "node\0/lib/node_modules/@anthropic-ai/claude-code/cli.js\0",
                "claude",
            ),
            (
                "node",
                "node\0/lib/node_modules/@google/gemini-cli/dist/index.js\0",
                "gemini",
            ),
            (
                "node",
                "node\0/lib/node_modules/opencode-ai/bin/opencode\0",
                "opencode",
            ),
            ("bun", "bun\0/home/test/.local/bin/omp\0", "omp"),
            ("python3.12", "python\0/test/venv/bin/hermes\0", "hermes"),
        ] {
            assert_eq!(
                classify(exe, || Some(argv.as_bytes())),
                Foreground::Agent(agent(id).unwrap())
            );
        }
        for (exe, argv) in [
            ("less", "less\0/private/codex\0"),
            ("node", "node\0-e\0/test/bin/codex\0"),
            ("node", "node\0/work/other.js\0/test/bin/codex\0"),
            ("node", "node\0/work/codex\0"),
            ("node", "node\0/work/node_modules/other/dist/index.js\0"),
            ("node", "node\0/lib/node_modules/.bin/codex"),
            ("python", "python\0/work/bin/codex\0"),
            ("python", "python\0-c\0/test/bin/hermes\0"),
            ("node", "node\0\0/test/bin/codex\0"),
        ] {
            assert_eq!(classify(exe, || Some(argv.as_bytes())), Foreground::Running);
        }
        assert_eq!(classify("node", || None::<&[u8]>), Foreground::Running);
    }
}
