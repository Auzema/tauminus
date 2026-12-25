// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The program that gets a tool's YOLO flags (#1144).
//!
//! A tool's path is often not that program: an npm shim starts `node`, which
//! runs a script, and Codex's script starts a native binary. A YOLO launch
//! starts the last of these itself, so nothing on the way is looked up again,
//! and a grant binds that program and every file that led to it.
//!
//! Not bound: what the program loads after it starts. That is the modules a
//! script imports, the libraries and helpers beside a native binary, and the
//! program a compiled wrapper of another installer starts.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauminus_domain::agent_launch::AgentCli;
use tauminus_pty::{HeldFile, hold_file};

/// What a YOLO launch starts, and the files it depends on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Program {
    /// The program, then the words before the flags: none, or an
    /// interpreter's options and the script.
    pub(super) argv: Vec<String>,
    /// The [`HeldFile::stamp`] of each file, by the path it is at: the file
    /// the tool's path opens, the one the scan read it leads to, and those in
    /// `argv`.
    files: BTreeMap<String, String>,
}

impl Program {
    /// Whether an interpreter opens a script by name after it has started.
    #[cfg(windows)]
    pub(super) fn is_script(&self) -> bool {
        self.argv.len() > 1
    }

    /// Opens every file and checks it is the one that was granted, or gives
    /// `None`. On Windows none of them can change while the result is kept.
    /// Blocking.
    pub(super) fn hold(&self) -> Option<Vec<HeldFile>> {
        self.files
            .iter()
            .map(|(path, stamp)| {
                let held = hold_file(path).ok()?;
                // The launch opens it by name once more: that name must still
                // be the file's own, not a link someone can move.
                (held.path == *path && held.stamp == *stamp).then_some(held)
            })
            .collect()
    }
}

/// The program the tool `cli` at `entry` runs, whose file the scan read to be
/// `target`, with the stamps of the files as they are now. `None` when it
/// cannot be told or read: a wrapper script, a version manager's shim, an
/// interpreter that is not `node`. Blocking.
pub(super) fn resolve(cli: AgentCli, entry: &str, target: &str) -> Option<Program> {
    let mut files = BTreeMap::new();
    let mut hold = |path: &str| {
        let held = hold_file(path).ok()?;
        files.insert(held.path.clone(), held.stamp.clone());
        Some(held)
    };
    let real = hold(target)?;
    // Large programs are read once: a link in the entry's place opens `target`.
    let linked =
        cfg!(unix) && std::fs::canonicalize(entry).is_ok_and(|at| at == Path::new(&real.path));
    if entry != target && !linked {
        hold(entry)?;
    }
    let argv = if cli == AgentCli::Codex && is_codex_script(Path::new(&real.path)) {
        let native = hold(codex_binary(Path::new(&real.path))?.to_str()?)?;
        vec![native.path]
    } else if let Some((node, options)) = shebang(&real.head) {
        // Any other script of Codex or Claude Code starts a native binary
        // this does not know the place of.
        let whole = match cli {
            AgentCli::ClaudeCode => Path::new(&real.path).ends_with("cli.js"),
            _ => cli == AgentCli::GeminiCli,
        };
        if !whole {
            return None;
        }
        let node = hold(find_node(&node, Path::new(entry))?.to_str()?)?;
        // A version manager puts its own launcher or a script at that name.
        if !matches!(stem(&node.path).as_str(), "node" | "nodejs") || !is_native(&node) {
            return None;
        }
        let mut argv = vec![node.path];
        argv.extend(options);
        argv.push(real.path);
        argv
    } else if is_native(&real) && is_tool(cli, &real.path) {
        vec![real.path]
    } else {
        return None;
    };
    Some(Program { argv, files })
}

/// The variables Codex's script sets for the binary it starts, which tell it
/// how to update itself. None for any other program.
pub(super) fn env(program: &Program) -> Vec<(&'static str, String)> {
    let script = program.files.keys().map(Path::new);
    let Some((script, root)) = script
        .filter(|path| program.argv.len() == 1 && is_codex_script(path))
        .find_map(|path| Some((path, path.ancestors().nth(2)?.to_str()?)))
    else {
        return Vec::new();
    };
    let within = |name: &str| script.components().any(|part| part.as_os_str() == name);
    // shortcut: by the folders pnpm and Bun install into, npm for any other
    // (Vite+ too), when Codex's update hint must name another installer.
    let manager = if within(".pnpm") {
        "CODEX_MANAGED_BY_PNPM"
    } else if within(".bun") {
        "CODEX_MANAGED_BY_BUN"
    } else {
        "CODEX_MANAGED_BY_NPM"
    };
    vec![
        ("CODEX_MANAGED_PACKAGE_ROOT", root.to_owned()),
        (manager, "1".to_owned()),
    ]
}

/// The file name of `path` in lower case, without `.exe`.
fn stem(path: &str) -> String {
    let name = Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    name.strip_suffix(".exe").unwrap_or(&name).to_owned()
}

/// Whether `file` is a program the OS loads itself: a PE, ELF or Mach-O file.
fn is_native(file: &HeldFile) -> bool {
    let magics: &[&[u8]] = if cfg!(windows) {
        &[b"MZ"]
    } else {
        &[
            b"\x7fELF",
            b"\xcf\xfa\xed\xfe",
            b"\xce\xfa\xed\xfe",
            b"\xca\xfe\xba\xbe",
        ]
    };
    magics.iter().any(|magic| file.head.starts_with(magic))
}

/// Whether the native program at `path` is the tool, and not a launcher that
/// finds it by the name it was started as (Volta, mise, Scoop).
fn is_tool(cli: AgentCli, path: &str) -> bool {
    let path = Path::new(path);
    // Claude Code's own installer names the file by its version.
    let versioned = cli == AgentCli::ClaudeCode
        && path
            .parent()
            .is_some_and(|folder| folder.ends_with("claude/versions"));
    let named = cli
        .command()
        .is_some_and(|name| stem(&path.to_string_lossy()).starts_with(name));
    (named || versioned) && !(cfg!(windows) && path.with_extension("shim").exists())
}

/// Whether `path` is the script of Codex's npm package.
fn is_codex_script(path: &Path) -> bool {
    path.ends_with("@openai/codex/bin/codex.js")
}

/// The native binary `script`, Codex's `bin/codex.js` with its links
/// followed, starts: in the platform package Node finds from there, else in
/// the package itself. Every release in `YOLO_CODEX_VERSIONS` keeps it at
/// `vendor/<target>/bin`.
fn codex_binary(script: &Path) -> Option<PathBuf> {
    let (os, vendor) = match std::env::consts::OS {
        "windows" => ("win32", "pc-windows-msvc"),
        "macos" => ("darwin", "apple-darwin"),
        "linux" => ("linux", "unknown-linux-musl"),
        _ => return None,
    };
    let name = if cfg!(windows) { "codex.exe" } else { "codex" };
    // Node's architecture decides, and can differ from this app's under
    // emulation. npm installs the package of one.
    let mut arches = [("x64", "x86_64"), ("arm64", "aarch64")];
    if cfg!(target_arch = "aarch64") {
        arches.reverse();
    }
    arches.into_iter().find_map(|(node, arch)| {
        let package = script
            .ancestors()
            .skip(1)
            .map(|folder| folder.join(format!("node_modules/@openai/codex-{os}-{node}")))
            .find(|package| package.join("package.json").is_file())
            .or_else(|| script.ancestors().nth(2).map(Path::to_owned))?;
        let binary = package
            .join("vendor")
            .join(format!("{arch}-{vendor}"))
            .join("bin")
            .join(name);
        binary.is_file().then_some(binary)
    })
}

/// The interpreter a script's first line names and its options, or `None`
/// when there is no such line, or one this cannot follow exactly: `env` with
/// options other than `-S`, or with variables.
fn shebang(head: &[u8]) -> Option<(String, Vec<String>)> {
    let line = head.strip_prefix(b"#!")?;
    let end = line.iter().position(|&byte| byte == b'\n')?;
    let line = std::str::from_utf8(&line[..end]).ok()?;
    // `env -S` reads quotes, escapes and variables.
    if line.contains(['"', '\'', '\\', '$', '#']) {
        return None;
    }
    let mut words = line.split_ascii_whitespace().map(str::to_owned).peekable();
    let mut program = words.next()?;
    if program.ends_with("/env") {
        words.next_if(|word| word == "-S");
        program = words.next()?;
        if program.starts_with('-') || program.contains('=') {
            return None;
        }
    }
    Some((program, words.collect()))
}

/// The `node` that `name` in a script's first line starts: on Windows, as an
/// npm shim finds it, beside the tool's path and then on `PATH`.
fn find_node(name: &str, entry: &Path) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    find_node_on(name, entry, &path)
}

fn find_node_on(name: &str, entry: &Path, path: &std::ffi::OsStr) -> Option<PathBuf> {
    if !cfg!(windows) && name.starts_with('/') {
        return Some(name.into());
    }
    if name != "node" {
        return None;
    }
    let (file, beside) = if cfg!(windows) {
        ("node.exe", entry.parent().map(Path::to_owned))
    } else {
        ("node", None)
    };
    beside
        .into_iter()
        .chain(std::env::split_paths(path))
        // A relative entry would be read from the project folder.
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(file))
        .find(|node| node.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NATIVE: &[u8] = if cfg!(windows) { b"MZ" } else { b"\x7fELF" };

    /// `name` below `dir` with `text`, in folders of its own, as the path it
    /// is at with no link on the way.
    fn put(dir: &Path, name: &str, text: impl AsRef<[u8]>) -> String {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        hold_file(path.to_str().unwrap()).unwrap().path
    }

    /// Codex's npm package below `dir`: its script and its native binary.
    fn codex_package(dir: &Path) -> (String, String) {
        let script = put(
            dir,
            "node_modules/@openai/codex/bin/codex.js",
            "#!/usr/bin/env node\n",
        );
        let (os, vendor, name) = if cfg!(windows) {
            ("win32", "pc-windows-msvc", "codex.exe")
        } else if cfg!(target_os = "macos") {
            ("darwin", "apple-darwin", "codex")
        } else {
            ("linux", "unknown-linux-musl", "codex")
        };
        let package = format!("node_modules/@openai/codex/node_modules/@openai/codex-{os}-x64");
        put(dir, &format!("{package}/package.json"), "{}");
        let native = put(
            dir,
            &format!("{package}/vendor/x86_64-{vendor}/bin/{name}"),
            NATIVE,
        );
        (script, native)
    }

    /// Codex's shim, script and native binary are all bound, the binary is
    /// what starts, and a change to any of them ends the grant.
    #[test]
    fn codex_starts_its_native_binary_and_binds_every_file_on_the_way() {
        let dir = tempfile::tempdir().unwrap();
        let entry = put(dir.path(), "codex.cmd", "shim");
        let (script, native) = codex_package(dir.path());
        let program = resolve(AgentCli::Codex, &entry, &script).unwrap();
        assert_eq!(program.argv, [native.as_str()]);
        assert_eq!(program.files.len(), 3);
        for file in [&entry, &script, &native] {
            assert!(program.files.contains_key(file), "{file}");
        }
        let root = Path::new(&script).ancestors().nth(2).unwrap();
        assert_eq!(
            env(&program),
            [
                (
                    "CODEX_MANAGED_PACKAGE_ROOT",
                    root.to_str().unwrap().to_owned()
                ),
                ("CODEX_MANAGED_BY_NPM", "1".to_owned())
            ]
        );
        for file in [&entry, &script, &native] {
            let before = std::fs::read(file).unwrap();
            assert!(program.hold().is_some());
            std::fs::write(file, [&before[..], b"!"].concat()).unwrap();
            assert!(program.hold().is_none(), "{file}");
            assert_ne!(
                resolve(AgentCli::Codex, &entry, &script).as_ref(),
                Some(&program)
            );
            std::fs::write(file, before).unwrap();
        }
        // Without its binary there is nothing to grant: never its script.
        std::fs::remove_file(&native).unwrap();
        assert_eq!(resolve(AgentCli::Codex, &entry, &script), None);
    }

    /// The path of a grant that now leads through a link to the very file is
    /// refused: that link can move after the check.
    #[cfg(unix)]
    #[test]
    fn a_granted_path_that_became_a_link_does_not_hold() {
        let dir = tempfile::tempdir().unwrap();
        let native = put(dir.path(), "codex", NATIVE);
        let program = resolve(AgentCli::Codex, &native, &native).unwrap();
        assert!(program.hold().is_some());
        let moved = dir.path().join("moved");
        std::fs::rename(&native, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &native).unwrap();
        assert!(program.hold().is_none());
    }

    #[test]
    fn only_a_native_program_that_is_the_tool_starts_by_itself() {
        let dir = tempfile::tempdir().unwrap();
        let claude = put(dir.path(), "bin/claude.exe", NATIVE);
        let found = resolve(AgentCli::ClaudeCode, &claude, &claude).unwrap();
        assert_eq!(found.argv, [claude.as_str()]);
        assert_eq!(env(&found), []);
        // Claude Code's own installer names the program by its version.
        let versioned = put(dir.path(), "claude/versions/2.1.300", NATIVE);
        assert!(resolve(AgentCli::ClaudeCode, &versioned, &versioned).is_some());
        // Version managers start another program by the name they are run as,
        // and a wrapper script starts anything.
        for (name, text) in [
            ("volta-shim", NATIVE),
            ("mise", NATIVE),
            ("claude-wrapper", b"#!/bin/sh\nexec claude-real\n"),
            ("claude.txt", b"claude"),
        ] {
            let other = put(dir.path(), name, text);
            assert_eq!(
                resolve(AgentCli::ClaudeCode, &other, &other),
                None,
                "{name}"
            );
        }
        if cfg!(windows) {
            // Scoop's `claude.exe` starts what the `.shim` beside it names.
            put(dir.path(), "bin/claude.shim", "path = elsewhere");
            assert_eq!(resolve(AgentCli::ClaudeCode, &claude, &claude), None);
        }
    }

    /// A script that starts a native binary from a place this does not know
    /// would pass the flags to a program nothing bound.
    #[test]
    fn a_script_that_starts_an_unknown_binary_is_not_granted() {
        let dir = tempfile::tempdir().unwrap();
        for (cli, name) in [
            (AgentCli::Codex, "fork/bin/codex.js"),
            (AgentCli::ClaudeCode, "claude-code/cli-wrapper.cjs"),
        ] {
            let script = put(dir.path(), name, "#!/usr/bin/env node\n");
            assert_eq!(resolve(cli, &script, &script), None, "{name}");
        }
    }

    #[test]
    fn a_first_line_names_node_and_its_options_exactly_or_not_at_all() {
        let read = |line: &str| shebang(format!("{line}\nrest").as_bytes());
        let node = |options: &[&str]| {
            let options = options.iter().map(|&word| word.to_owned()).collect();
            Some(("node".to_owned(), options))
        };
        assert_eq!(read("#!/usr/bin/env node"), node(&[]));
        assert_eq!(read("#!/usr/bin/env node\r"), node(&[]));
        assert_eq!(
            read("#!/usr/bin/env -S node --no-warnings=DEP0040"),
            node(&["--no-warnings=DEP0040"])
        );
        assert_eq!(
            read("#!/opt/node/bin/node"),
            Some(("/opt/node/bin/node".to_owned(), vec![]))
        );
        for line in [
            "#!/usr/bin/env -S NODE_ENV=x node",
            "#!/usr/bin/env -i node",
            "#!/usr/bin/env -S node '--title=a b'",
            "#!/usr/bin/env -S node ${ARGS}",
            "#!",
            "node",
        ] {
            assert_eq!(read(line), None, "{line}");
        }
        // Cut off before its end.
        assert_eq!(shebang(b"#!/usr/bin/env node"), None);
    }

    /// Node is the one beside the shim on Windows, then the first on `PATH`,
    /// never one a relative entry finds in the project folder.
    #[test]
    fn node_is_found_as_the_shim_finds_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = if cfg!(windows) { "node.exe" } else { "node" };
        let entry = dir.path().join("npm").join("gemini");
        put(dir.path(), &format!("tools/{file}"), NATIVE);
        let on_path = dir.path().join("tools").join(file);
        let path = std::env::join_paths([
            Path::new("."),
            Path::new("tools"),
            &dir.path().join("empty"),
            &dir.path().join("tools"),
        ])
        .unwrap();
        assert_eq!(find_node_on("node", &entry, &path), Some(on_path.clone()));
        put(dir.path(), &format!("npm/{file}"), NATIVE);
        let beside = dir.path().join("npm").join(file);
        let expected = if cfg!(windows) { beside } else { on_path };
        assert_eq!(find_node_on("node", &entry, &path), Some(expected));
        assert_eq!(find_node_on("bun", &entry, &path), None);
    }
}
