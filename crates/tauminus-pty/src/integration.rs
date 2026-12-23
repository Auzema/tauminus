// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Shell integration for local shells that do not mark their prompts on
//! their own (spec 9.1, ADR 0047). bash, zsh, fish 3 and PowerShell start
//! with a script of the app's that reads the user's own startup files first
//! and then marks each prompt and command (OSC 133) and reports the folder
//! (OSC 7). Any other shell, and a shell started with a command or a script
//! of its own, starts exactly as asked.
//!
//! The scripts are written to a folder of the app's on first use, and again
//! whenever a file there differs from this build's.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use portable_pty::CommandBuilder;
use tauminus_domain::LocalShell;
use tracing::warn;

const BASH: &str = include_str!("integration/bash.sh");
const FISH: &str = include_str!("integration/fish.fish");
const POWERSHELL: &str = include_str!("integration/powershell.ps1");
const ZSHENV: &str = include_str!("integration/zsh/zshenv.zsh");
const ZPROFILE: &str = include_str!("integration/zsh/zprofile.zsh");
const ZSHRC: &str = include_str!("integration/zsh/zshrc.zsh");
const ZLOGIN: &str = include_str!("integration/zsh/zlogin.zsh");

/// Every file, by its path under the folder.
const FILES: &[(&str, &str)] = &[
    ("bash.sh", BASH),
    ("fish.fish", FISH),
    ("powershell.ps1", POWERSHELL),
    ("zsh/.zshenv", ZSHENV),
    ("zsh/.zprofile", ZPROFILE),
    ("zsh/.zshrc", ZSHRC),
    ("zsh/.zlogin", ZLOGIN),
];

/// Where the scripts live, and how a shell is started with them.
#[derive(Debug)]
pub struct ShellIntegration {
    folder: PathBuf,
    /// Held while the files are checked, so two shells starting at once do
    /// not both replace them.
    writing: Mutex<()>,
}

impl ShellIntegration {
    /// Scripts kept in `folder`, which only the user can write: a script
    /// there runs in every shell the user opens.
    #[must_use]
    pub fn new(folder: PathBuf) -> Self {
        Self {
            folder,
            writing: Mutex::new(()),
        }
    }

    /// `shell` as it starts with integration, or `None` when it starts as
    /// asked: a shell the app has no script for, arguments the app does
    /// not know, or scripts that could not be written.
    pub(crate) fn apply(&self, shell: &LocalShell) -> Option<LocalShell> {
        let (program, args, login) = match &shell.program {
            Some(program) => (
                PathBuf::from(program),
                shell.args.clone(),
                shell.args.iter().any(|a| a == "-l" || a == "--login"),
            ),
            None if cfg!(windows) => (crate::shells::default_program(), Vec::new(), false),
            // The login shell, which portable-pty would start as `-zsh`.
            None => (
                PathBuf::from(CommandBuilder::new_default_prog().get_shell()),
                Vec::new(),
                true,
            ),
        };
        let family = family(&program)?;
        let user_zdotdir = shell
            .env
            .iter()
            .rev()
            .find(|(name, _)| name == "ZDOTDIR")
            .map(|(_, value)| value.clone())
            .or_else(|| std::env::var("ZDOTDIR").ok());
        let plan = plan(family, &args, login, &self.folder, user_zdotdir)?;
        if let Err(error) = self.install() {
            warn!(%error, folder = %self.folder.display(), "shell integration scripts unavailable");
            return None;
        }
        let mut env = shell.env.clone();
        env.extend(plan.env);
        Some(LocalShell {
            program: Some(program.to_str()?.to_owned()),
            args: plan.args,
            env,
            ..shell.clone()
        })
    }

    /// Writes each file that is missing or differs from this build's. A
    /// file is replaced whole, so a shell starting meanwhile reads either
    /// the old file or the new one. The folders are checked every time: a
    /// script there runs in every shell. O(f) small reads for f files.
    fn install(&self) -> io::Result<()> {
        let _writing = self
            .writing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        create_private_dir(&self.folder)?;
        create_private_dir(&self.folder.join("zsh"))?;
        for (name, text) in FILES {
            let path = self.folder.join(name);
            // Not a link, and the user's own: then it is what it says.
            let kept = fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file() && owned(&meta))
                && fs::read(&path).is_ok_and(|bytes| bytes == text.as_bytes());
            if kept {
                continue;
            }
            let Some(parent) = path.parent() else {
                continue;
            };
            let mut file = tempfile::NamedTempFile::new_in(parent)?;
            file.write_all(text.as_bytes())?;
            file.persist(&path).map_err(|e| e.error)?;
        }
        Ok(())
    }
}

/// Creates `path` for the user alone. One there already must be a folder of
/// the user's own, not a link, and is closed to others if it was open to
/// their writes; otherwise no script is trusted to it.
#[cfg(unix)]
fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || !owned(&meta) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the shell integration folder is not the user's own",
        ));
    }
    if meta.mode() & 0o022 != 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Windows: the folder takes the user's local app data permissions.
#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)
}

#[cfg(unix)]
fn owned(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.uid() == nix::unistd::geteuid().as_raw()
}

#[cfg(not(unix))]
fn owned(_: &fs::Metadata) -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Family {
    Bash,
    Zsh,
    Fish,
    PowerShell,
}

/// The shell a program is, by its file name. Windows' own `bash.exe` starts
/// WSL, whose bash cannot read a script at a Windows path.
fn family(program: &Path) -> Option<Family> {
    let stem = program.file_stem()?.to_str()?.to_ascii_lowercase();
    let family = match stem.as_str() {
        "bash" => Family::Bash,
        "zsh" => Family::Zsh,
        "fish" => Family::Fish,
        "pwsh" | "powershell" => Family::PowerShell,
        _ => return None,
    };
    if family == Family::Bash && cfg!(windows) && starts_wsl(program) {
        return None;
    }
    Some(family)
}

fn starts_wsl(program: &Path) -> bool {
    wsl_bash(&program.to_string_lossy())
}

/// Whether `program`, a `bash` on Windows, is the one Windows ships, which
/// starts WSL: in a system folder or `WindowsApps`, or the bare name, which
/// `PATH` resolves to it. Read as text, so it holds on every platform.
pub(crate) fn wsl_bash(program: &str) -> bool {
    let text = program.to_ascii_lowercase().replace('/', "\\");
    [
        "\\system32\\",
        "\\syswow64\\",
        "\\sysnative\\",
        "\\windowsapps\\",
    ]
    .iter()
    .any(|folder| text.contains(folder))
        || !text.contains(['\\', ':'])
}

/// What a shell starts with in place of its own arguments, and what it adds
/// to its environment.
#[derive(Debug, PartialEq, Eq)]
struct Plan {
    args: Vec<String>,
    env: Vec<(String, String)>,
}

/// The arguments the app itself gives shells: a login shell and an
/// interactive one. Any other argument (a command, a script) is the
/// user's, and that shell starts as asked.
fn plain(args: &[String], known: &[&str]) -> bool {
    args.iter().all(|arg| known.contains(&arg.as_str()))
}

/// [`plain`] for PowerShell, whose parameters ignore case.
fn plain_ignoring_case(args: &[String], known: &[&str]) -> bool {
    args.iter()
        .all(|arg| known.iter().any(|k| k.eq_ignore_ascii_case(arg)))
}

fn plan(
    family: Family,
    args: &[String],
    login: bool,
    folder: &Path,
    user_zdotdir: Option<String>,
) -> Option<Plan> {
    let script = |name: &str| script_path(&folder.join(name));
    match family {
        Family::Bash => {
            if !plain(args, &["-l", "--login", "-i"]) {
                return None;
            }
            // bash reads --init-file only when it is not a login shell: the
            // script reads the login files itself.
            let mut next = vec!["--init-file".to_owned(), script("bash.sh")?];
            next.extend(args.iter().filter(|a| *a == "-i").cloned());
            // Always set, so a value the app itself inherited is never read.
            let login = if login { "1" } else { "" };
            Some(Plan {
                args: next,
                env: vec![("TAUMINUS_SHELL_LOGIN".to_owned(), login.to_owned())],
            })
        }
        Family::Zsh => {
            if !plain(args, &["-l", "--login", "-i"]) {
                return None;
            }
            let ours = script("zsh")?;
            // Always set, so a value the app itself inherited is never read;
            // never this folder, whose files would read themselves.
            let user = user_zdotdir
                .filter(|user| *user != ours && Path::new(user) != folder.join("zsh"))
                .unwrap_or_default();
            Some(Plan {
                args: with_login(args, login),
                env: vec![
                    ("ZDOTDIR".to_owned(), ours),
                    ("TAUMINUS_USER_ZDOTDIR".to_owned(), user),
                ],
            })
        }
        Family::Fish => {
            if !plain(args, &["-l", "--login", "-i"]) {
                return None;
            }
            let mut next = with_login(args, login);
            next.push("--init-command".to_owned());
            next.push(format!("source {}", fish_quote(&script("fish.fish")?)));
            Some(Plan {
                args: next,
                env: Vec::new(),
            })
        }
        Family::PowerShell => {
            let known = [
                "-NoLogo",
                "-NoProfile",
                "-NoExit",
                "-Login",
                "-l",
                "-Interactive",
                "-i",
            ];
            if !plain_ignoring_case(args, &known) {
                return None;
            }
            let mut next = args.to_vec();
            // pwsh as the login shell starts as one, as portable-pty's
            // `-pwsh` would: -Login must come first. Windows has no login.
            let has_login =
                |a: &String| a.eq_ignore_ascii_case("-Login") || a.eq_ignore_ascii_case("-l");
            if login && cfg!(unix) && !next.iter().any(has_login) {
                next.insert(0, "-Login".to_owned());
            }
            if !next.iter().any(|a| a.eq_ignore_ascii_case("-NoExit")) {
                next.push("-NoExit".to_owned());
            }
            // Read as text and run in the session's own scope, as a profile
            // is: the execution policy only refuses script files. Every quote
            // PowerShell ends a string at is doubled.
            let path = script("powershell.ps1")?;
            let path: String = path
                .chars()
                .flat_map(|c| {
                    let quote =
                        matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}');
                    std::iter::repeat_n(c, if quote { 2 } else { 1 })
                })
                .collect();
            next.push("-Command".to_owned());
            next.push(format!(
                ". ([scriptblock]::Create([IO.File]::ReadAllText('{path}')))"
            ));
            Some(Plan {
                args: next,
                env: Vec::new(),
            })
        }
    }
}

fn with_login(args: &[String], login: bool) -> Vec<String> {
    let mut next = args.to_vec();
    if login && !next.iter().any(|a| a == "-l" || a == "--login") {
        next.insert(0, "-l".to_owned());
    }
    next
}

/// A path as the shell gets it. Git Bash reads `C:/x` as it reads `C:\x`.
fn script_path(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    Some(if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.to_owned()
    })
}

/// A fish single-quoted string: only `\` and `'` are escaped there.
fn fish_quote(text: &str) -> String {
    format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(ToString::to_string).collect()
    }

    fn folder() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(r"C:\Users\me\AppData\Roaming\tauminus\shell-integration")
        } else {
            PathBuf::from("/home/me/.config/tauminus/shell-integration")
        }
    }

    fn under(name: &str) -> String {
        script_path(&folder().join(name)).unwrap()
    }

    #[test]
    fn the_scripts_have_unix_lines_and_no_text_outside_ascii() {
        for (name, text) in FILES {
            assert!(!text.contains('\r'), "{name} has a CR");
            assert!(text.is_ascii(), "{name} is not ASCII");
        }
    }

    #[test]
    fn shells_are_known_by_their_file_name() {
        for (program, expected) in [
            ("/bin/bash", Some(Family::Bash)),
            ("/usr/local/bin/zsh", Some(Family::Zsh)),
            ("/opt/homebrew/bin/fish", Some(Family::Fish)),
            ("/usr/bin/pwsh", Some(Family::PowerShell)),
            ("/bin/sh", None),
            ("/bin/dash", None),
            ("/usr/bin/nu", None),
            ("/usr/bin/tmux", None),
        ] {
            assert_eq!(family(Path::new(program)), expected, "{program}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_shells_are_known_and_wsl_bash_is_left_alone() {
        for (program, expected) in [
            (r"C:\Program Files\Git\bin\bash.exe", Some(Family::Bash)),
            (
                r"C:\Program Files\PowerShell\7\pwsh.exe",
                Some(Family::PowerShell),
            ),
            (
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
                Some(Family::PowerShell),
            ),
            (r"C:\Windows\System32\bash.exe", None),
            (
                r"C:\Users\me\AppData\Local\Microsoft\WindowsApps\bash.exe",
                None,
            ),
            ("bash.exe", None),
            (r"C:\Windows\System32\cmd.exe", None),
            (r"C:\Windows\System32\wsl.exe", None),
        ] {
            assert_eq!(family(Path::new(program)), expected, "{program}");
        }
    }

    #[test]
    fn bash_reads_the_script_and_learns_it_is_a_login_shell() {
        let login = plan(Family::Bash, &args(&["-l"]), true, &folder(), None).unwrap();
        assert_eq!(login.args, ["--init-file".to_owned(), under("bash.sh")]);
        assert_eq!(
            login.env,
            [("TAUMINUS_SHELL_LOGIN".to_owned(), "1".to_owned())]
        );
        let plain = plan(Family::Bash, &args(&["-i"]), false, &folder(), None).unwrap();
        assert_eq!(
            plain.args,
            ["--init-file".to_owned(), under("bash.sh"), "-i".to_owned()]
        );
        assert_eq!(
            plain.env,
            [("TAUMINUS_SHELL_LOGIN".to_owned(), String::new())]
        );
    }

    #[test]
    fn zsh_reads_the_folder_and_keeps_the_users_zdotdir() {
        let started = plan(
            Family::Zsh,
            &[],
            true,
            &folder(),
            Some("/home/me/.config/zsh".into()),
        )
        .unwrap();
        assert_eq!(started.args, ["-l"]);
        assert_eq!(
            started.env,
            [
                ("ZDOTDIR".to_owned(), under("zsh")),
                (
                    "TAUMINUS_USER_ZDOTDIR".to_owned(),
                    "/home/me/.config/zsh".to_owned()
                ),
            ]
        );
        let without = plan(Family::Zsh, &args(&["-l"]), true, &folder(), None).unwrap();
        assert_eq!(without.args, ["-l"]);
        let none = [
            ("ZDOTDIR".to_owned(), under("zsh")),
            ("TAUMINUS_USER_ZDOTDIR".to_owned(), String::new()),
        ];
        assert_eq!(without.env, none);
        // The app's own folder as the user's would have its files read themselves.
        let own = plan(Family::Zsh, &[], true, &folder(), Some(under("zsh"))).unwrap();
        assert_eq!(own.env, none);
    }

    #[test]
    fn fish_sources_the_script_after_its_own_configuration() {
        let started = plan(Family::Fish, &args(&["-l"]), true, &folder(), None).unwrap();
        assert_eq!(
            started.args,
            [
                "-l".to_owned(),
                "--init-command".to_owned(),
                format!("source {}", fish_quote(&under("fish.fish"))),
            ]
        );
        assert_eq!(fish_quote(r"/a b/it's\x"), r"'/a b/it\'s\\x'");
    }

    #[test]
    fn powershell_stays_open_and_reads_the_script_as_text() {
        // Each quote PowerShell ends a string at, doubled.
        let started = plan(
            Family::PowerShell,
            &args(&["-NoLogo"]),
            false,
            &PathBuf::from("/home/it's \u{2018}a\u{2019} \u{201A}b\u{201B}"),
            None,
        )
        .unwrap();
        let path = script_path(Path::new("/home/it''s \u{2018}\u{2018}a\u{2019}\u{2019} \u{201A}\u{201A}b\u{201B}\u{201B}/powershell.ps1")).unwrap();
        assert_eq!(
            started.args,
            [
                "-NoLogo".to_owned(),
                "-NoExit".to_owned(),
                "-Command".to_owned(),
                format!(". ([scriptblock]::Create([IO.File]::ReadAllText('{path}')))"),
            ]
        );
        assert_eq!(started.env, Vec::<(String, String)>::new());
        // pwsh as the Unix login shell starts as one; Windows has no login.
        let login = plan(Family::PowerShell, &[], true, &folder(), None).unwrap();
        assert_eq!(
            login.args.first().map(String::as_str),
            Some(if cfg!(unix) { "-Login" } else { "-NoExit" })
        );
        let asked = plan(Family::PowerShell, &args(&["-l"]), true, &folder(), None).unwrap();
        assert_eq!(
            asked
                .args
                .iter()
                .filter(|a| *a == "-Login" || *a == "-l")
                .count(),
            1
        );
        let open = plan(
            Family::PowerShell,
            &args(&["-noexit"]),
            false,
            &folder(),
            None,
        )
        .unwrap();
        assert_eq!(
            open.args
                .iter()
                .filter(|a| a.eq_ignore_ascii_case("-NoExit"))
                .count(),
            1
        );
    }

    #[test]
    fn a_shell_started_with_its_own_command_or_script_starts_as_asked() {
        for (family, list) in [
            (Family::Bash, &["-c", "make"][..]),
            (Family::Bash, &["deploy.sh"][..]),
            (Family::Bash, &["--rcfile", "mine"][..]),
            (Family::Zsh, &["-c", "make"][..]),
            (Family::Fish, &["-c", "make"][..]),
            (Family::PowerShell, &["-Command", "Get-Date"][..]),
            (Family::PowerShell, &["-File", "build.ps1"][..]),
            (Family::PowerShell, &["-EncodedCommand", "AAAA"][..]),
        ] {
            assert_eq!(
                plan(family, &args(list), false, &folder(), None),
                None,
                "{list:?}"
            );
        }
    }

    #[test]
    fn apply_leaves_other_shells_and_writes_the_scripts_once() {
        let dir = tempfile::tempdir().unwrap();
        let integration = ShellIntegration::new(dir.path().join("shell-integration"));
        let sh = LocalShell {
            program: Some("/bin/sh".into()),
            integration: true,
            ..LocalShell::default()
        };
        assert_eq!(integration.apply(&sh), None);
        assert!(!dir.path().join("shell-integration").exists());

        let bash = LocalShell {
            program: Some(
                if cfg!(windows) {
                    r"C:\Program Files\Git\bin\bash.exe"
                } else {
                    "/bin/bash"
                }
                .into(),
            ),
            args: args(&["-l"]),
            env: vec![("A".into(), "1".into())],
            cwd: Some(dir.path().to_owned()),
            integration: true,
            typed: true,
        };
        let started = integration.apply(&bash).unwrap();
        assert!(started.typed, "the scripts keep the shell typed in");
        assert_eq!(started.program, bash.program);
        assert_eq!(started.cwd, bash.cwd);
        assert_eq!(started.args[0], "--init-file");
        assert_eq!(
            started.env,
            [
                ("A".to_owned(), "1".to_owned()),
                ("TAUMINUS_SHELL_LOGIN".to_owned(), "1".to_owned()),
            ]
        );
        for (name, text) in FILES {
            let path = dir.path().join("shell-integration").join(name);
            assert_eq!(fs::read_to_string(&path).unwrap(), *text, "{name}");
        }

        // A file someone changed is put back; the others are left as they are.
        let changed = dir.path().join("shell-integration").join("bash.sh");
        fs::write(&changed, "echo changed").unwrap();
        integration.apply(&bash).unwrap();
        assert_eq!(fs::read_to_string(&changed).unwrap(), BASH);
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_reach_the_scripts() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("shell-integration");
        ShellIntegration::new(folder.clone()).install().unwrap();
        for path in [folder.clone(), folder.join("zsh")] {
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{}", path.display());
        }
        let mode = fs::metadata(folder.join("bash.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode & 0o077, 0, "bash.sh is {mode:o}");
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_others_can_write_is_closed_and_a_link_is_refused() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("shell-integration");
        fs::create_dir_all(folder.join("zsh")).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o777)).unwrap();
        // A link with the right text is replaced by a file of the app's.
        let elsewhere = dir.path().join("elsewhere.sh");
        fs::write(&elsewhere, BASH).unwrap();
        symlink(&elsewhere, folder.join("bash.sh")).unwrap();
        ShellIntegration::new(folder.clone()).install().unwrap();
        let mode = fs::metadata(&folder).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        assert!(
            fs::symlink_metadata(folder.join("bash.sh"))
                .unwrap()
                .is_file()
        );

        let linked = dir.path().join("linked");
        symlink(&folder, &linked).unwrap();
        assert!(ShellIntegration::new(linked).install().is_err());
    }
}
