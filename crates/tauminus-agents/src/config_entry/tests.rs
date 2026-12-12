// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Mutex;

use tauminus_app::ports::{BoxFuture, ExecOutput};
use tauminus_domain::HostId;

use super::*;

/// Records every command; answers with `code`.
struct FakeExec {
    calls: Mutex<Vec<(HostRef, Vec<String>)>>,
    code: Option<i32>,
}

impl FakeExec {
    fn new(code: Option<i32>) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            code,
        })
    }

    fn calls(&self) -> Vec<(HostRef, Vec<String>)> {
        self.calls.lock().unwrap().clone()
    }
}

impl HostExec for FakeExec {
    fn run<'a>(
        &'a self,
        host: &'a HostRef,
        request: ExecRequest,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        self.calls
            .lock()
            .unwrap()
            .push((host.clone(), request.argv.clone()));
        let code = self.code;
        Box::pin(async move {
            Ok(ExecOutput {
                post_pin_error: None,
                code,
                stdout: Vec::new(),
                stderr: Vec::new(),
                stopped_at_cap: false,
                truncated: false,
            })
        })
    }
}

struct TestLeases(Arc<FakeExec>, Mutex<String>);
impl tauminus_app::host_install::InstallLeases for TestLeases {
    fn lease<'a>(
        &'a self,
        _: &'a HostRef,
    ) -> BoxFuture<
        'a,
        Result<tauminus_app::host_install::InstallLease, tauminus_domain::host_install::Refusal>,
    > {
        Box::pin(async {
            Ok(tauminus_app::host_install::InstallLease {
                exec: self.0.clone(),
                family: tauminus_domain::OsFamily::Posix,
                binding: Some(self.1.lock().unwrap().clone()),
                endpoint: "test".into(),
            })
        })
    }
}
fn entries_for_test(exec: Arc<FakeExec>) -> ConfigEntries {
    ConfigEntries::new(
        Arc::new(TestLeases(exec, Mutex::new("test".into()))),
        std::env::temp_dir().join(format!("tauminus-receipts-{:032x}", rand::random::<u128>())),
    )
}

/// Whether this machine grants the exclusive write lease that every hook
/// write holds. macOS keeps leases for Apple-entitled callers (see lease.py),
/// so there the scripts must refuse with 9 and leave the file untouched.
#[cfg(unix)]
const LEASES: bool = cfg!(target_os = "linux");

fn host(name: &str) -> HostRef {
    HostRef::Saved(HostId::parse(name).unwrap())
}

fn entry() -> ConfigEntry {
    ConfigEntry {
        cli: AgentCli::GeminiCli,
        file: "/home/me/.config/agent/hooks".into(),
        line: "status = '/home/me/.local/share/tauminus/tauminus-guard' 'status'".into(),
    }
}

fn consent(host: HostRef, entry: ConfigEntry, answer: Answer) -> Consent {
    Consent {
        host,
        entry,
        answer,
        change: Change::Add,
        at_ms: 1_700_000_000_000,
    }
}

#[tokio::test]
async fn no_user_config_changes_without_a_yes_to_that_entry_on_that_host() {
    let exec = FakeExec::new(Some(0));
    let entries = entries_for_test(exec.clone());
    let web = host("web-1");
    let mut other_line = entry();
    other_line.line.push_str(" --x");
    let mut other_file = entry();
    other_file.file = "/home/me/.bashrc".into();
    let refused = [
        None,
        Some(consent(web.clone(), entry(), Answer::No)),
        Some(consent(host("db-1"), entry(), Answer::Yes)),
        Some(consent(web.clone(), other_line, Answer::Yes)),
        Some(consent(web.clone(), other_file, Answer::Yes)),
    ];
    for consent in &refused {
        assert_eq!(
            entries.add(&web, &entry(), consent.as_ref()).await,
            Err(EntryError::NoConsent),
            "{consent:?}"
        );
    }
    assert_eq!(exec.calls(), []);
}

#[tokio::test]
async fn a_yes_adds_the_entry_once_through_a_fixed_script_and_remove_takes_it_out() {
    let exec = FakeExec::new(Some(0));
    let entries = entries_for_test(exec.clone());
    let web = host("web-1");
    let yes = consent(web.clone(), entry(), Answer::Yes);
    let added = entries.add(&web, &entry(), Some(&yes)).await.unwrap();
    let id = entries.list(&web).unwrap().pop().unwrap().id;
    assert_eq!(
        added,
        AddedEntry {
            host: web.clone(),
            entry: entry(),
            consented_at_ms: yes.at_ms,
        }
    );
    assert_eq!(
        entries.remove(&web, &id, None).await,
        Err(EntryError::NoConsent)
    );
    let wrong = consent(host("other"), entry(), Answer::Yes);
    assert_eq!(
        entries.remove(&web, &id, Some(&wrong)).await,
        Err(EntryError::NoConsent)
    );
    assert_eq!(
        entries.remove(&web, &id, Some(&yes)).await,
        Err(EntryError::NoConsent)
    );
    let confirmed = Consent {
        change: Change::Remove,
        ..consent(web.clone(), entry(), Answer::Yes)
    };
    entries.remove(&web, &id, Some(&confirmed)).await.unwrap();
    let calls = exec.calls();
    assert_eq!(calls.len(), 2);
    for ((on, argv), script) in calls.iter().zip([ADD, REMOVE]) {
        assert_eq!(on, &web);
        // The path and the line are arguments, never script text.
        let mut expected = vec![
            "sh".to_owned(),
            "-c".into(),
            script.into(),
            "sh".into(),
            entry().file,
            entry().line,
        ];
        if script == REMOVE {
            expected.push(id.clone());
        }
        assert_eq!(argv, &expected);
    }
}

#[tokio::test]
async fn a_malformed_entry_or_a_failed_write_is_reported() {
    let web = host("web-1");
    let exec = FakeExec::new(Some(0));
    let entries = entries_for_test(exec.clone());
    let mut two_lines = entry();
    two_lines.line.push_str("\nrm -rf ~");
    let mut relative = entry();
    relative.file = "hooks".into();
    for bad in [two_lines, relative] {
        let yes = consent(web.clone(), bad.clone(), Answer::Yes);
        assert_eq!(
            entries.add(&web, &bad, Some(&yes)).await,
            Err(EntryError::Invalid)
        );
    }
    assert_eq!(exec.calls(), []);

    let existing = entries_for_test(FakeExec::new(Some(3)));
    let yes = consent(web.clone(), entry(), Answer::Yes);
    assert_eq!(
        existing.add(&web, &entry(), Some(&yes)).await,
        Err(EntryError::AlreadyPresent)
    );
    let failing = entries_for_test(FakeExec::new(Some(1)));
    let yes = consent(web.clone(), entry(), Answer::Yes);
    assert_eq!(
        failing.add(&web, &entry(), Some(&yes)).await,
        Err(EntryError::Failed(Some(1)))
    );
    let unsupported = entries_for_test(FakeExec::new(Some(9)));
    assert_eq!(
        unsupported.add(&web, &entry(), Some(&yes)).await,
        Err(EntryError::LeaseUnavailable)
    );
    assert!(unsupported.list(&web).unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn a_host_without_python_neither_installs_a_hook_nor_needs_python_to_confirm_absence() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::Command;
    let scratch = std::env::temp_dir().join(format!(
        "tauminus-hook-no-python-{:032x}",
        rand::random::<u128>()
    ));
    let bin = scratch.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for tool in [
        "grep", "ls", "mktemp", "cp", "ln", "mkdir", "rm", "rmdir", "cmp",
    ] {
        let source = ["/usr/bin", "/bin"]
            .into_iter()
            .map(|prefix| std::path::Path::new(prefix).join(tool))
            .find(|candidate| candidate.is_file())
            .unwrap();
        std::os::unix::fs::symlink(source, bin.join(tool)).unwrap();
    }
    let file = scratch.join("hooks");
    let run = |script: &str| {
        Command::new("/bin/sh")
            .args(["-c", script, "sh"])
            .arg(&file)
            .args(["owned", "test"])
            .env("PATH", &bin)
            .status()
            .unwrap()
            .code()
    };
    assert_eq!(run(ADD), Some(9));
    assert!(!file.exists());
    assert_eq!(run(REMOVE), Some(0));
    std::fs::write(&file, b"original\n").unwrap();
    assert_eq!(run(ADD), Some(9));
    assert_eq!(std::fs::read(&file).unwrap(), b"original\n");
    assert_eq!(run(REMOVE), Some(0));
    let python = ["/usr/bin/python3", "/bin/python3"]
        .into_iter()
        .find(|path| std::path::Path::new(path).is_file())
        .unwrap();
    std::os::unix::fs::symlink(python, bin.join("python3")).unwrap();
    std::fs::remove_file(bin.join("ln")).unwrap();
    std::fs::write(
        bin.join("ln"),
        b"#!/bin/sh\n[ \"$1\" != -P ] || exit 1\nexec /bin/ln \"$@\"\n",
    )
    .unwrap();
    std::fs::set_permissions(bin.join("ln"), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        run(ADD),
        Some(9),
        "the removal utility must support a physical link"
    );
    assert_eq!(std::fs::read(&file).unwrap(), b"original\n");
    std::fs::remove_dir_all(scratch).unwrap();
}

#[cfg(unix)]
#[test]
fn a_preexisting_or_ambiguous_line_stays_in_the_file() {
    use std::process::Command;
    let root = std::env::temp_dir().join(format!(
        "tauminus-entry-{}-{}",
        std::process::id(),
        rand::random::<u64>()
    ));
    std::fs::create_dir(&root).unwrap();
    let file = root.join("config");
    let line = "status = 'fixture'";
    let run = |script| {
        Command::new("sh")
            .args(["-c", script, "sh"])
            .arg(&file)
            .arg(line)
            .status()
            .unwrap()
            .code()
    };
    let original = "first = 1\nstatus = 'fixture-extra'\n";
    std::fs::write(&file, original).unwrap();
    if LEASES {
        assert_eq!(run(ADD), Some(0));
    } else {
        assert_eq!(run(ADD), Some(9));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
        std::fs::write(&file, format!("{original}{line}\n")).unwrap();
    }
    let added = std::fs::read_to_string(&file).unwrap();
    assert_eq!(added, format!("{original}{line}\n"));
    assert_eq!(run(ADD), Some(3));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), added);
    let ambiguous = format!("{added}{line}\n");
    std::fs::write(&file, &ambiguous).unwrap();
    assert_eq!(run(REMOVE), Some(4));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), ambiguous);
    std::fs::write(&file, &added).unwrap();
    if LEASES {
        assert_eq!(run(REMOVE), Some(0));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    } else {
        assert_eq!(run(REMOVE), Some(9));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), added);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
    }
    std::fs::remove_file(file).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn publication_checks_named_acl_entries_even_when_the_mode_is_unchanged() {
    // The fixture models staging and a permission change in a private temporary
    // directory. No account is switched and no permissions on real files change.
    let result = std::process::Command::new("python3")
        .args(["-I", "-c", r#"
import errno, os, pathlib, stat, struct, subprocess, sys, tempfile
policy = "system.posix_acl_access"
def acl(named):
    entries = [(1, 6, -1), (2, named, 65534), (4, 0, -1), (16, 4, -1), (32, 0, -1)]
    return struct.pack("<I", 2) + b"".join(struct.pack("<HHi", *e) for e in entries)
with tempfile.TemporaryDirectory() as root:
    held, base, staged, target = [pathlib.Path(root) / p for p in ("held", "base", "staged", "config")]
    held.write_bytes(b"keep\nowned\n")
    base.write_bytes(held.read_bytes())
    staged.write_bytes(b"keep\n")
    try:
        os.setxattr(held, policy, acl(4))
    except OSError as error:
        if error.errno in (errno.ENOTSUP, errno.ENOSYS):
            sys.exit(77)
        raise
    os.setxattr(staged, policy, os.getxattr(held, policy))
    os.setxattr(held, policy, acl(0))
    assert stat.S_IMODE(held.stat().st_mode) == stat.S_IMODE(staged.stat().st_mode)
    publish = [sys.executable, "-I", "-c", sys.argv[1], held, base, staged, target]
    assert subprocess.run(publish).returncode == 6
    assert not target.exists() and os.getxattr(held, policy) == acl(0)
    os.setxattr(staged, policy, os.getxattr(held, policy))
    assert subprocess.run(publish).returncode == 0
    assert target.read_bytes() == b"keep\n" and os.getxattr(target, policy) == acl(0)
"#, include_str!("lease.py")])
        .status().unwrap();
    assert!(result.success() || result.code() == Some(77));
}

#[cfg(unix)]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one hook removal raced against a save, then retried"
)]
fn removal_preserves_a_concurrent_save_and_can_be_retried() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::Command;
    let dir = std::env::temp_dir().join(format!(
        "tauminus-hook-save-{:032x}",
        rand::random::<u128>()
    ));
    std::fs::create_dir(&dir).unwrap();
    let file = dir.join("hooks");
    let run_as = |receipt: &str| {
        Command::new("sh")
            .args(["-c", REMOVE, "sh"])
            .arg(&file)
            .arg("owned")
            .arg(receipt)
            .env("PATH", format!("{}:/usr/bin:/bin", dir.display()))
            .status()
            .unwrap()
            .code()
    };
    let run = || run_as("12345678123456781234567812345678");
    for (command, behavior) in [
        (
            "cmp",
            "printf 'new setting\\n' >> ./hooks && exec /usr/bin/cmp \"$@\"",
        ),
        (
            "mv",
            "cp ./hooks ./saved && printf 'new setting\\n' >> ./saved && /bin/mv ./saved ./hooks && exec /bin/mv \"$@\"",
        ),
    ] {
        std::fs::write(&file, b"original\nowned\n").unwrap();
        let tool = dir.join(command);
        std::fs::write(&tool, format!("#!/bin/sh\n{behavior}\n")).unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(run(), Some(6));
        assert_eq!(
            std::fs::read(&file).unwrap(),
            b"original\nowned\nnew setting\n"
        );
        std::fs::remove_file(&tool).unwrap();
        if !LEASES {
            assert_eq!(run(), Some(9));
            assert_eq!(
                std::fs::read(&file).unwrap(),
                b"original\nowned\nnew setting\n"
            );
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
            continue;
        }
        assert_eq!(run(), Some(0));
        assert_eq!(std::fs::read(&file).unwrap(), b"original\nnew setting\n");
    }
    if !LEASES {
        // Every step below publishes, which needs the lease.
        std::fs::remove_dir_all(dir).unwrap();
        return;
    }
    let publish = dir.join("mv");
    std::fs::write(&file, b"original\nowned\n").unwrap();
    std::fs::write(
        &publish,
        b"#!/bin/sh\n/bin/mv \"$@\" && printf 'new setting\\n' > ./hooks\n",
    )
    .unwrap();
    std::fs::set_permissions(&publish, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(run(), Some(7));
    std::fs::remove_file(&publish).unwrap();
    assert_eq!(
        run(),
        Some(7),
        "a replacement missing the hook cannot retire this receipt"
    );
    let captured = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path().join("held/hooks"))
        .find(|backup| backup.is_file())
        .unwrap();
    assert_eq!(std::fs::read(&captured).unwrap(), b"original\nowned\n");
    let later = std::fs::read(&file).unwrap();
    assert_eq!(later, b"new setting\n");
    // A user restores the captured file and reconciles the other writer's edit.
    std::fs::remove_file(&file).unwrap();
    std::fs::hard_link(&captured, &file).unwrap();
    let mut restored = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap();
    std::io::Write::write_all(&mut restored, &later).unwrap();
    drop(restored);
    assert_eq!(run(), Some(0));
    assert_eq!(std::fs::read(&file).unwrap(), b"original\nnew setting\n");
    std::fs::write(&file, b"original\nowned\n").unwrap();
    std::fs::write(&publish, b"#!/bin/sh\nkill -KILL \"$PPID\"\n").unwrap();
    std::fs::set_permissions(&publish, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(run(), None);
    assert_eq!(std::fs::read(&file).unwrap(), b"original\nowned\n");
    std::fs::remove_file(&publish).unwrap();
    let edited = dir.join("edited");
    std::fs::write(&edited, b"original\nowned\neditor save\n").unwrap();
    std::fs::rename(&edited, &file).unwrap();
    assert_eq!(
        run(),
        Some(0),
        "a dead owner's unclaimed sentinel permits retry"
    );
    assert_eq!(std::fs::read(&file).unwrap(), b"original\neditor save\n");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    std::fs::write(&file, b"original\nowned\n").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::write(
        &publish,
        b"#!/bin/sh\nchmod 0600 ./hooks && exec /bin/mv \"$@\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&publish, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(run(), Some(6));
    assert_eq!(std::fs::read(&file).unwrap(), b"original\nowned\n");
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    std::fs::remove_file(&publish).unwrap();
    assert_eq!(run(), Some(0));
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    std::fs::write(&file, b"original\nowned\n").unwrap();
    std::fs::write(
        &publish,
        b"#!/bin/sh\n/bin/mv \"$@\" && kill -KILL \"$PPID\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&publish, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(run(), None);
    std::fs::remove_file(publish).unwrap();
    let backup = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path().join("held/hooks"))
        .find(|backup| backup.is_file())
        .unwrap();
    assert_eq!(std::fs::read(backup).unwrap(), b"original\nowned\n");
    assert_eq!(run_as("abcdef0123456789abcdef0123456789"), Some(7));
    assert_eq!(
        run(),
        Some(0),
        "a retry recovers the captured config and removes the hook"
    );
    assert_eq!(std::fs::read(&file).unwrap(), b"original\n");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    std::fs::write(&file, b"original\nowned\n").unwrap();
    let mut writer = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap();
    assert_eq!(
        run(),
        Some(8),
        "a writer retained across the final comparison blocks publication"
    );
    std::io::Write::write_all(&mut writer, b"descriptor save\n").unwrap();
    drop(writer);
    assert_eq!(
        std::fs::read(&file).unwrap(),
        b"original\nowned\ndescriptor save\n"
    );
    assert_eq!(run(), Some(0));
    assert_eq!(
        std::fs::read(&file).unwrap(),
        b"original\ndescriptor save\n"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn reopening_receipts_preserves_host_identity_and_rejects_reassignment() {
    let dir = std::env::temp_dir().join(format!(
        "tauminus-hook-reopen-{:032x}",
        rand::random::<u128>()
    ));
    let exec = FakeExec::new(Some(0));
    let leases = Arc::new(TestLeases(exec.clone(), Mutex::new("account-at-a".into())));
    let origin = host("original");
    let yes = consent(origin.clone(), entry(), Answer::Yes);
    ConfigEntries::new(leases.clone(), dir.clone())
        .add(&origin, &entry(), Some(&yes))
        .await
        .unwrap();
    let entries = ConfigEntries::new(leases.clone(), dir.clone());
    let row = entries.list(&origin).unwrap().pop().unwrap();
    assert!(entries.list(&host("other")).unwrap().is_empty());
    let remove = Consent {
        change: Change::Remove,
        ..yes
    };
    let changed = ConfigEntries::new(
        Arc::new(TestLeases(
            FakeExec::new(Some(6)),
            Mutex::new("account-at-a".into()),
        )),
        dir.clone(),
    );
    assert_eq!(
        changed.remove(&origin, &row.id, Some(&remove)).await,
        Err(EntryError::Changed)
    );
    assert_eq!(changed.list(&origin).unwrap()[0].id, row.id);
    assert_eq!(
        entries.remove(&host("other"), &row.id, Some(&remove)).await,
        Err(EntryError::Unknown)
    );
    *leases.1.lock().unwrap() = "account-at-b".into();
    assert_eq!(
        entries.remove(&origin, &row.id, Some(&remove)).await,
        Err(EntryError::Replaced)
    );
    assert_eq!(exec.calls().len(), 1);
    assert_eq!(entries.list(&origin).unwrap().len(), 1);
    *leases.1.lock().unwrap() = "account-at-a".into();
    entries
        .remove(&origin, &row.id, Some(&remove))
        .await
        .unwrap();
    assert!(entries.list(&origin).unwrap().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn refused_hook_publication_never_truncates_the_original_and_failed_inspection_is_reported() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::Command;
    let dir = std::env::temp_dir().join(format!(
        "tauminus-hook-publish-{:032x}",
        rand::random::<u128>()
    ));
    std::fs::create_dir(&dir).unwrap();
    let file = dir.join("hooks");
    let original = b"alpha\nowned\nomega";
    std::fs::write(&file, original).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
    let run = |path: &std::path::Path| {
        Command::new("sh")
            .args(["-c", REMOVE, "sh"])
            .arg(path)
            .arg("owned")
            .env("PATH", format!("{}:/usr/bin:/bin", dir.display()))
            .status()
            .unwrap()
    };
    let refuse = |name: &str| {
        let tool = dir.join(name);
        std::fs::write(&tool, b"#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700)).unwrap();
    };
    refuse("mv");
    assert!(!run(&file).success());
    assert_eq!(std::fs::read(&file).unwrap(), original);
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o640
    );
    let absent = dir.join("absent");
    refuse("ls");
    assert!(!run(&absent).success());
    std::fs::remove_file(dir.join("ls")).unwrap();
    assert!(run(&absent).success());
    std::fs::remove_file(dir.join("mv")).unwrap();
    if LEASES {
        assert!(run(&file).success());
        assert_eq!(std::fs::read(&file).unwrap(), b"alpha\nomega");
    } else {
        assert_eq!(run(&file).code(), Some(9));
        assert_eq!(std::fs::read(&file).unwrap(), original);
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }
    std::fs::remove_dir_all(dir).unwrap();
}
