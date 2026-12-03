// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::{Path, PathBuf};

use portable_pty::CommandBuilder;

#[cfg(unix)]
const KNOWN_SHELLS: &[&str] = &[
    "bash", "sh", "zsh", "fish", "dash", "ksh", "tcsh", "nu", "pwsh",
];
#[cfg(windows)]
const KNOWN_SHELLS: &[&str] = &[
    "pwsh.exe",
    "powershell.exe",
    "cmd.exe",
    "bash.exe",
    "nu.exe",
];

/// The login shell first, then the known executable shells on PATH.
/// The login shell has no override so it keeps the platform's launch semantics.
pub fn local_shells() -> Vec<(String, Option<String>)> {
    let default = CommandBuilder::new_default_prog().get_shell();
    let name = Path::new(&default)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Login shell");
    let dirs = std::env::var_os("PATH").map_or_else(Vec::new, |path| {
        std::env::split_paths(&path)
            .filter(|dir| dir.is_absolute())
            .collect()
    });
    shells_on_path(name, &dirs)
}

fn shells_on_path(default: &str, dirs: &[PathBuf]) -> Vec<(String, Option<String>)> {
    let mut shells = vec![(default.to_owned(), None)];
    for name in KNOWN_SHELLS {
        if *name == default || (cfg!(windows) && name.eq_ignore_ascii_case(default)) {
            continue;
        }
        let found = dirs.iter().map(|dir| dir.join(name)).find_map(|path| {
            if path.is_file() && executable(&path) {
                path.into_os_string().into_string().ok()
            } else {
                None
            }
        });
        if found.is_some() {
            shells.push(((*name).to_owned(), found));
        }
    }
    shells
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    nix::unistd::access(path, nix::unistd::AccessFlags::X_OK).is_ok()
}

#[cfg(windows)]
fn executable(_path: &Path) -> bool {
    true
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn a_shell_must_be_executable_and_the_first_path_match_wins() {
        let dir = std::env::temp_dir().join(format!("tauminus-shells-{}", std::process::id()));
        let first = dir.join("first");
        let second = dir.join("second");
        for path in [&first, &second] {
            std::fs::create_dir_all(path).unwrap();
            std::fs::write(path.join("fish"), "").unwrap();
            std::fs::set_permissions(path.join("fish"), std::fs::Permissions::from_mode(0o700))
                .unwrap();
            std::fs::write(path.join("bash"), "").unwrap();
        }
        assert_eq!(
            shells_on_path("zsh", &[first.clone(), second]),
            vec![
                ("zsh".to_owned(), None),
                (
                    "fish".to_owned(),
                    Some(first.join("fish").display().to_string())
                ),
            ]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
