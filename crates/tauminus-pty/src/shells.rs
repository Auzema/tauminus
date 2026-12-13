// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The shells This computer offers a new terminal (spec 7.2-R2): the one a
//! terminal starts by default, then each known shell found on `PATH`. The
//! inventory of M3-04 replaces this list. Nothing is run to find a shell:
//! an executable file of its name in a `PATH` folder counts. Folders that
//! are not absolute are skipped, so a shell is never found in whatever
//! folder the app was started from.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use portable_pty::CommandBuilder;
use tauminus_app::ports::{FoundShell, ShellFinder};

/// Shells by the file name a user knows them by, in the order listed.
#[cfg(unix)]
const KNOWN: &[&str] = &[
    "bash", "zsh", "fish", "nu", "pwsh", "ksh", "tcsh", "dash", "sh",
];
#[cfg(windows)]
const KNOWN: &[&str] = &["pwsh.exe", "powershell.exe", "cmd.exe", "nu.exe"];

/// Finds This computer's shells on `PATH`, with the default shell first.
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeShellFinder;

impl ShellFinder for NativeShellFinder {
    /// O(k * d) file checks for k known shells and d `PATH` folders.
    fn shells(&self) -> Vec<FoundShell> {
        let mut result = Vec::new();
        self.visit_shells(&mut |shell| result.push(shell));
        result
    }

    fn visit_shells(&self, found: &mut dyn FnMut(FoundShell)) {
        visit_shells_in(
            std::env::var_os("PATH").as_deref(),
            &default_program(),
            is_program,
            found,
        );
    }
}

/// The program a terminal starts when no shell is chosen (spec 4.5): the
/// login shell (`$SHELL` or the passwd entry) on Unix, so the user's own
/// profile runs; on Windows PowerShell, `pwsh` on `PATH` first, then
/// Windows PowerShell, and `%ComSpec%` only when neither is there.
pub(crate) fn default_program() -> PathBuf {
    let system = PathBuf::from(CommandBuilder::new_default_prog().get_shell());
    if cfg!(windows) {
        return powershell_in(
            std::env::var_os("PATH").as_deref(),
            std::env::var_os("SystemRoot").as_deref(),
            is_program,
        )
        .unwrap_or(system);
    }
    system
}

/// PowerShell on Windows: `pwsh.exe` in an absolute `PATH` folder, then
/// `powershell.exe` there, then Windows PowerShell under `system_root`.
/// O(d) file checks for d `PATH` folders.
fn powershell_in(
    path: Option<&OsStr>,
    system_root: Option<&OsStr>,
    runs: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let folders: Vec<PathBuf> = path
        .map(|path| {
            std::env::split_paths(path)
                .filter(|folder| folder.is_absolute())
                .collect()
        })
        .unwrap_or_default();
    for name in ["pwsh.exe", "powershell.exe"] {
        if let Some(at) = folders
            .iter()
            .map(|folder| folder.join(name))
            .find(|at| runs(at))
        {
            return Some(at);
        }
    }
    let at = Path::new(system_root?)
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    runs(&at).then_some(at)
}

/// The default shell, then each known shell found in a folder of `path`,
/// first folder first. A shell with the default's name is the default.
fn visit_shells_in(
    path: Option<&OsStr>,
    default: &Path,
    runs: impl Fn(&Path) -> bool,
    found: &mut dyn FnMut(FoundShell),
) {
    let default_name = shell(default, true).map(|profile| {
        let name = profile.name.clone();
        found(profile);
        name
    });
    let folders: Vec<PathBuf> = path
        .map(|path| {
            std::env::split_paths(path)
                .filter(|folder| folder.is_absolute())
                .collect()
        })
        .unwrap_or_default();
    for known in KNOWN {
        let name = name_of(Path::new(known));
        if default_name.as_deref() == Some(name.as_str()) {
            continue;
        }
        let at = folders
            .iter()
            .map(|folder| folder.join(known))
            .find(|at| runs(at));
        if let Some(listed) = at.as_deref().and_then(|at| shell(at, false)) {
            found(listed);
        }
    }
}

/// A shell at `path`, or `None` for a path the view cannot carry (not
/// UTF-8).
fn shell(path: &Path, default: bool) -> Option<FoundShell> {
    Some(FoundShell {
        path: path.to_str()?.to_owned(),
        name: name_of(path),
        default,
        args: login_args(),
    })
}

/// The file name without `.exe`, lower case on Windows where names ignore
/// case.
fn name_of(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map_or_else(String::new, |stem| stem.to_string_lossy().into_owned());
    if cfg!(windows) {
        stem.to_ascii_lowercase()
    } else {
        stem
    }
}

/// A picked shell starts as a login shell, as the default shell does on
/// Unix; every shell listed there takes `-l`. Windows has no such mode.
fn login_args() -> Vec<String> {
    if cfg!(unix) {
        vec!["-l".to_owned()]
    } else {
        Vec::new()
    }
}

#[cfg(unix)]
fn is_program(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(windows)]
fn is_program(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

#[cfg(windows)]
#[test]
fn the_windows_default_is_reported_before_searching_for_nu() {
    let directory = std::env::temp_dir();
    let default = directory.join("pwsh.exe");
    let offered = std::cell::Cell::new(false);
    let checked_nu = std::cell::Cell::new(false);
    visit_shells_in(
        Some(directory.as_os_str()),
        &default,
        |path| {
            if path.ends_with("nu.exe") {
                assert!(
                    offered.get(),
                    "the verified PowerShell must already be available"
                );
                checked_nu.set(true);
            }
            false
        },
        &mut |shell| {
            assert_eq!(Path::new(&shell.path), default);
            assert!(shell.default);
            offered.set(true);
        },
    );
    assert!(checked_nu.get());
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::BTreeSet;
    use std::ffi::OsString;

    use super::*;

    fn shells_in(
        path: Option<&OsStr>,
        default: &Path,
        runs: impl Fn(&Path) -> bool,
    ) -> Vec<FoundShell> {
        let mut result = Vec::new();
        visit_shells_in(path, default, runs, &mut |shell| result.push(shell));
        result
    }

    /// `PATH` of `folders`, where `programs` are the files that run.
    fn find(folders: &[&str], programs: &[&str], default: &str) -> Vec<(String, bool)> {
        let programs: BTreeSet<PathBuf> = programs.iter().map(PathBuf::from).collect();
        let path = std::env::join_paths(folders).unwrap_or_else(|_| OsString::new());
        shells_in(Some(&path), Path::new(default), |at| programs.contains(at))
            .into_iter()
            .map(|shell| (shell.path, shell.default))
            .collect()
    }

    #[test]
    fn lists_the_default_first_then_known_shells_in_path_order() {
        assert_eq!(
            find(
                &["/opt/bin", "/usr/bin", "/bin"],
                &[
                    "/bin/bash",
                    "/usr/bin/bash",
                    "/opt/bin/fish",
                    "/bin/sh",
                    "/bin/python3"
                ],
                "/bin/zsh",
            ),
            [
                ("/bin/zsh".to_owned(), true),
                // The first folder that has it wins.
                ("/usr/bin/bash".to_owned(), false),
                ("/opt/bin/fish".to_owned(), false),
                ("/bin/sh".to_owned(), false),
            ]
        );
    }

    #[test]
    fn the_default_is_listed_once_under_its_own_path() {
        assert_eq!(
            find(&["/usr/bin"], &["/usr/bin/zsh"], "/usr/local/bin/zsh"),
            [("/usr/local/bin/zsh".to_owned(), true)]
        );
    }

    #[test]
    fn a_relative_path_folder_is_never_searched() {
        assert_eq!(
            find(
                &[".", "bin", ""],
                &["./bash", "bin/bash", "bash"],
                "/bin/sh"
            ),
            [("/bin/sh".to_owned(), true)]
        );
    }

    #[test]
    fn picked_shells_start_as_login_shells() {
        let found = shells_in(None, Path::new("/bin/sh"), |_| false);
        assert_eq!(found[0].args, ["-l"]);
        assert_eq!(found[0].name, "sh");
    }

    #[test]
    fn the_real_default_shell_comes_first() {
        let found = NativeShellFinder.shells();
        assert!(
            found.first().is_some_and(|shell| shell.default),
            "{found:?}"
        );
        assert_eq!(found.iter().filter(|shell| shell.default).count(), 1);
    }
}

#[cfg(test)]
mod default_tests {
    use std::collections::BTreeSet;
    use std::ffi::OsString;

    use super::*;

    fn pick(folders: &[&str], root: Option<&str>, programs: &[PathBuf]) -> Option<PathBuf> {
        let programs: BTreeSet<PathBuf> = programs.iter().cloned().collect();
        let path = std::env::join_paths(folders).unwrap_or_else(|_| OsString::new());
        powershell_in(Some(&path), root.map(OsStr::new), |at| {
            programs.contains(at)
        })
    }

    fn abs(folder: &str) -> PathBuf {
        std::env::temp_dir().join(folder)
    }

    #[test]
    fn windows_starts_pwsh_first_then_windows_powershell() {
        let (seven, system) = (abs("ps7"), abs("sys"));
        let folders = [seven.to_str().unwrap_or(""), system.to_str().unwrap_or("")];
        let both = [system.join("powershell.exe"), seven.join("pwsh.exe")];
        assert_eq!(pick(&folders, None, &both), Some(seven.join("pwsh.exe")));
        let old = [system.join("powershell.exe")];
        assert_eq!(
            pick(&folders, None, &old),
            Some(system.join("powershell.exe"))
        );
    }

    #[test]
    fn windows_finds_windows_powershell_off_path_and_else_keeps_comspec() {
        let root = abs("Windows");
        let at = root
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");
        assert_eq!(
            pick(&[], root.to_str(), std::slice::from_ref(&at)),
            Some(at)
        );
        assert_eq!(pick(&[], root.to_str(), &[]), None);
        assert_eq!(
            pick(&["relative"], None, &[PathBuf::from("relative/pwsh.exe")]),
            None
        );
    }
}
