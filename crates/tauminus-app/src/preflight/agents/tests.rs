// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use tauminus_domain::agent_inventory::{Evidence, Identity, VersionFrom};
use tauminus_domain::agent_product::{Fact, InstallSource};

fn record(fields: [&str; 8]) -> String {
    format!("agent\t{}\n", fields.join("\t"))
}

/// A new, empty fixture folder for `label`, spelled as the scripts report it. A temporary folder
/// can have another spelling: a POSIX `TMPDIR` alias (`/var` to `/private/var` on macOS) or a
/// Windows `TEMP` with 8.3 short names (`C:\Users\RUNNER~1\...` on CI runners), which the
/// scripts resolve.
fn fixture_root(label: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("tauminus-agents-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let canonical = root.canonicalize().unwrap();
    #[cfg(windows)]
    {
        let text = canonical.to_str().unwrap();
        if let Some(local) = text
            .strip_prefix(r"\\?\")
            .filter(|rest| rest.as_bytes().get(1) == Some(&b':'))
        {
            return std::path::PathBuf::from(local);
        }
    }
    canonical
}

const CLAUDE_PACKAGE: &str = r#"{ "name": "@anthropic-ai/claude-code", "version": "2.1.100", "bin": { "claude": "cli.js" } }"#;

#[test]
fn records_read_into_path_matches_with_their_metadata() {
    let text = [
        record([
            "claude",
            r"C:\npm\claude.cmd",
            "ok",
            r"C:\npm\node_modules\@anthropic-ai\claude-code\cli.js",
            "script",
            CLAUDE_PACKAGE,
            "",
            "",
        ]),
        record([
            "claude",
            r"C:\Users\PC\.local\bin\claude.exe",
            "self",
            r"C:\Users\PC\.local\bin\claude.exe",
            "native",
            "-",
            "Claude Code",
            "2.1.355.0",
        ]),
        record(["codex", r"C:\b\codex.cmd", "unknown", "", "-", "-", "", ""]),
    ]
    .concat();
    let found = parse(text.as_bytes(), OsFamily::Windows).unwrap();
    assert_eq!(found.len(), 3);
    assert_eq!(found[0].state, TargetState::Resolved);
    assert_eq!(found[0].runner, Some(EntryKind::Script));
    assert_eq!(
        found[0].package,
        Some(PackageMeta {
            name: "@anthropic-ai/claude-code".into(),
            version: Some("2.1.100".into())
        })
    );
    assert_eq!(
        found[1].file,
        Some(FileMeta {
            product: "Claude Code".into(),
            version: Some("2.1.355.0".into())
        })
    );
    assert_eq!(found[1].state, TargetState::Itself);
    assert_eq!(found[2].target, None);
    assert_eq!(found[2].state, TargetState::Unknown);
    // Nothing listed is a conclusive empty listing.
    assert_eq!(parse(b"", OsFamily::Posix).unwrap(), Vec::new());
}

#[test]
fn a_record_out_of_shape_fails_the_whole_read() {
    let good = [
        "claude",
        "/usr/bin/claude",
        "ok",
        "/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js",
        "script",
        "-",
        "",
        "",
    ];
    assert!(parse(record(good).as_bytes(), OsFamily::Posix).is_ok());
    let cases: [(usize, &str); 6] = [
        // A command the catalog does not have.
        (0, "bash"),
        // A relative path, or one that names another file.
        (1, "claude"),
        (1, "/usr/bin/codex"),
        (1, "/usr/bin/claude.exe"),
        (2, "fine"),
        (4, "perl"),
    ];
    for (at, value) in cases {
        let mut fields = good;
        fields[at] = value;
        assert_eq!(
            parse(record(fields).as_bytes(), OsFamily::Posix),
            Err(Reason::BadRecord),
            "{at}: {value}"
        );
    }
    // A target the check refuses costs only its own match, which keeps no target and nothing
    // read from it; the other records are still read.
    for target in ["/usr/lib/a\u{7}b", "relative/cli.js", "/usr/lib/a\u{200b}b"] {
        let mut odd = good;
        odd[3] = target;
        let found = parse(
            format!("{}{}", record(odd), record(good)).as_bytes(),
            OsFamily::Posix,
        )
        .unwrap();
        assert_eq!(found.len(), 2, "{target:?}");
        assert_eq!(found[0].state, TargetState::Unknown, "{target:?}");
        assert_eq!(found[0].target, None, "{target:?}");
        assert_eq!(found[0].runner, None, "{target:?}");
        assert_eq!(found[1].state, TargetState::Resolved, "{target:?}");
    }
    assert_eq!(
        parse(b"agent\tclaude\t/usr/bin/claude\n", OsFamily::Posix),
        Err(Reason::BadRecord)
    );
    assert_eq!(
        parse(b"found\tclaude\n", OsFamily::Posix),
        Err(Reason::BadRecord)
    );
    assert_eq!(parse(&[0xff, 0xfe], OsFamily::Posix), Err(Reason::NotUtf8));
    let late = format!("{}late\n", record(good));
    assert_eq!(
        parse(late.as_bytes(), OsFamily::Posix),
        Err(Reason::AgentScanLate)
    );
    let long = format!("{}toomany\n", record(good));
    assert_eq!(
        parse(long.as_bytes(), OsFamily::Posix),
        Err(Reason::TooManyAgentPaths)
    );
    let many = record(good).repeat(MAX_MATCHES + 1);
    assert_eq!(
        parse(many.as_bytes(), OsFamily::Posix),
        Err(Reason::TooManyAgentPaths)
    );
    assert_eq!(
        parse(record(good).repeat(MAX_MATCHES).as_bytes(), OsFamily::Posix)
            .unwrap()
            .len(),
        MAX_MATCHES
    );
}

/// Metadata the inventory cannot use leaves that fact unknown; it never fails the read and
/// never reaches the inventory as text.
#[test]
fn unreadable_or_hostile_metadata_is_dropped_not_kept() {
    let with = |package: &str, product: &str, version: &str| {
        let text = record([
            "claude",
            "/usr/bin/claude",
            "ok",
            "/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js",
            "script",
            package,
            product,
            version,
        ]);
        parse(text.as_bytes(), OsFamily::Posix).unwrap().remove(0)
    };
    for package in [
        "-",
        "big",
        "denied",
        "{ not json",
        "[1, 2]",
        r#"{"version": "1.0.0"}"#,
        r#"{"name": "Evil Name", "version": "1.0.0"}"#,
        r#"{"name": "@scope", "version": "1.0.0"}"#,
        r#"{"name": "../../etc", "version": "1.0.0"}"#,
        r#"{"name": 7}"#,
    ] {
        assert_eq!(with(package, "", "").package, None, "{package}");
    }
    let odd = with(
        r#"{"name": "@anthropic-ai/claude-code", "version": "2.1.0; rm -rf /"}"#,
        "",
        "",
    );
    assert_eq!(
        odd.package,
        Some(PackageMeta {
            name: "@anthropic-ai/claude-code".into(),
            version: None
        })
    );
    let big = format!(
        r#"{{"name": "@anthropic-ai/claude-code", "version": "1.0.0", "x": "{}"}}"#,
        "a".repeat(scripts::PACKAGE_CAP)
    );
    assert_eq!(with(&big, "", "").package, None);
    assert_eq!(with("-", "Evil\u{202e}Name", "1.0").file, None);
    assert_eq!(
        with(
            "-",
            "Microsoft\u{ae} Windows\u{ae} Operating System",
            "10.0"
        )
        .file,
        None
    );
    assert_eq!(
        with("-", "Claude Code", "banner 1.0").file,
        Some(FileMeta {
            product: "Claude Code".into(),
            version: None
        })
    );
}

fn install(product: Option<AgentProduct>, at: i64) -> AgentInstall {
    AgentInstall {
        identity: product.map_or_else(
            || Identity::Inconclusive {
                candidates: vec![AgentProduct::Goose],
            },
            |product| Identity::Confirmed {
                product,
                by: Evidence::EntryPoint,
            },
        ),
        target: Some("/t".into()),
        state: TargetState::Resolved,
        paths: vec!["/usr/bin/x".into()],
        entry_targets: vec![Some("/t".into())],
        source: Fact::Known(InstallSource::Npm("@openai/codex")),
        version: Some(agent_inventory::Versioned {
            version: "1.0.0".into(),
            from: VersionFrom::PackageMetadata,
        }),
        observed_ms: Some(at),
    }
}

/// The merge table of the inventory: a listing replaces, an empty listing proves absence, a
/// failure keeps the last listing with its own old times.
#[test]
fn the_merge_table_keeps_stale_installs_only_through_failures() {
    let earlier = merge(None, Ok(vec![install(Some(AgentProduct::Codex), 0)]), 10);
    assert_eq!(earlier.status, CheckStatus::Found);
    assert_eq!(earlier.installs[0].observed_ms, Some(10));
    assert!(!earlier.is_stale(&earlier.installs[0]));

    let failed = merge(Some(earlier.clone()), Err(Reason::Timeout), 20);
    assert_eq!(failed.status, CheckStatus::Failed);
    assert_eq!(failed.reason.as_deref(), Some(Reason::Timeout.message()));
    assert_eq!(failed.checked_ms, 20);
    assert_eq!(failed.observed_ms, Some(10));
    assert_eq!(failed.installs, earlier.installs);
    assert!(failed.is_stale(&failed.installs[0]));

    let gone = merge(Some(failed), Ok(Vec::new()), 30);
    assert_eq!(gone.status, CheckStatus::NotFound);
    assert_eq!(gone.reason.as_deref(), Some(Reason::NotInstalled.message()));
    assert_eq!(gone.installs, Vec::<AgentInstall>::new());
    assert_eq!(gone.observed_ms, Some(30));

    let first_failure = merge(None, Err(Reason::BadRecord), 40);
    assert_eq!(first_failure.observed_ms, None);
    assert_eq!(first_failure.installs, Vec::<AgentInstall>::new());

    let mut host = HostInventory {
        agents: Some(earlier.clone()),
        ..HostInventory::default()
    };
    failed_scan(&mut host);
    let agents = host.agents.unwrap();
    assert_eq!(agents.status, CheckStatus::Failed);
    assert_eq!(agents.installs, earlier.installs);
}

fn failed_scan(host: &mut HostInventory) {
    failed(host, Reason::Unreachable, 50);
}

/// Windows only: the exact inventory script over fixture directories of npm shims. It must
/// follow the shims without starting them, keep alternate paths to one package together,
/// keep two versions apart, and mark a target that is gone or unreadable.
#[cfg(windows)]
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture host, one listing and the table of what it must show"
)]
async fn the_windows_script_resolves_npm_shims_without_running_them() {
    let fixture = WindowsFixture::new("npm");
    let root = fixture.root.clone();
    let npm = root.join("npm");
    fixture.package(&npm, "@anthropic-ai/claude-code", "cli.js", "2.1.100");
    fixture.package(&npm, "@openai/codex", r"bin\codex.js", "0.179.0");
    fixture.cmd_shim(
        &npm,
        "claude",
        r"node_modules\@anthropic-ai\claude-code\cli.js",
        true,
    );
    fixture.ps1_shim(
        &npm,
        "claude",
        "node_modules/@anthropic-ai/claude-code/cli.js",
        true,
    );
    fixture.cmd_shim(
        &npm,
        "codex",
        r"node_modules\@openai\codex\bin\codex.js",
        true,
    );
    // A second, independent install with its own version, in a directory whose name holds
    // the `PATH` separator: its entry is quoted.
    let other = root.join("semi;colon");
    fixture.package(&other, "@anthropic-ai/claude-code", "cli.js", "1.0.30");
    fixture.cmd_shim(
        &other,
        "claude",
        r"node_modules\@anthropic-ai\claude-code\cli.js",
        true,
    );
    // Another directory whose shim leads into the first install.
    let alias = root.join("alias");
    fixture.cmd_shim(
        &alias,
        "claude",
        r"..\npm\node_modules\@anthropic-ai\claude-code\cli.js",
        true,
    );
    // A shim whose package was removed.
    let broken = root.join("broken");
    fixture.cmd_shim(
        &broken,
        "codex",
        r"node_modules\@openai\codex\bin\codex.js",
        true,
    );
    // A native npm bin (Claude Code 2.1.113 and later), started without Node.
    let native = root.join("native");
    fixture.package(
        &native,
        "@anthropic-ai/claude-code",
        r"bin\claude.exe",
        "2.1.355",
    );
    fixture.cmd_shim(
        &native,
        "claude",
        r"node_modules\@anthropic-ai\claude-code\bin\claude.exe",
        false,
    );
    // A program that only shares a name.
    let tools = root.join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    std::fs::write(tools.join("goose.exe"), b"MZ not a real program").unwrap();
    let path = [&npm, &npm, &other, &alias, &broken, &native, &tools]
        .map(|d| {
            let dir = d.display().to_string();
            if dir.contains(';') {
                format!("\"{dir}\"")
            } else {
                dir
            }
        })
        .join(";");
    let output = fixture.run(&path).await;
    let found = parse(&output, OsFamily::Windows).unwrap();
    let installs = agent_inventory::resolve(&found, &[], OsFamily::Windows);
    let summary: Vec<_> = installs
        .iter()
        .map(|i| {
            (
                i.identity.product(),
                i.state,
                i.paths.len(),
                i.version.as_ref().map(|v| (v.version.as_str(), v.from)),
            )
        })
        .collect();
    let from_package = VersionFrom::PackageMetadata;
    assert_eq!(
        summary,
        [
            (
                Some(AgentProduct::ClaudeCode),
                TargetState::Resolved,
                3,
                Some(("2.1.100", from_package))
            ),
            (
                Some(AgentProduct::Codex),
                TargetState::Resolved,
                1,
                Some(("0.179.0", from_package))
            ),
            (
                Some(AgentProduct::ClaudeCode),
                TargetState::Resolved,
                1,
                Some(("1.0.30", from_package))
            ),
            (None, TargetState::Missing, 1, None),
            (
                Some(AgentProduct::ClaudeCode),
                TargetState::Resolved,
                1,
                Some(("2.1.355", from_package))
            ),
            (None, TargetState::Itself, 1, None),
        ],
        "{installs:#?}"
    );
    let first = &installs[0];
    let expected: Vec<_> = [
        npm.join("claude.cmd"),
        npm.join("claude.ps1"),
        alias.join("claude.cmd"),
    ]
    .iter()
    .map(|p| p.display().to_string())
    .collect();
    assert_eq!(first.paths, expected);
    assert_eq!(
        first.source,
        Fact::Known(InstallSource::Npm("@anthropic-ai/claude-code"))
    );
    assert_eq!(
        installs[4].identity,
        Identity::Confirmed {
            product: AgentProduct::ClaudeCode,
            by: Evidence::EntryPoint
        }
    );
    assert_eq!(
        installs[5].identity,
        Identity::Inconclusive {
            candidates: vec![AgentProduct::Goose]
        }
    );
    fixture.assert_nothing_ran();
}

/// A uv console-script trampoline: a program, then the interpreter path, its length as a
/// little-endian u32, and `UVSC`, as uv writes them.
#[cfg(windows)]
fn trampoline(file: &std::path::Path, python: &str, magic: [u8; 4]) {
    let mut bytes = b"MZ not a real program, then a zip of __main__.py".to_vec();
    bytes.extend_from_slice(python.as_bytes());
    bytes.extend_from_slice(&u32::try_from(python.len()).unwrap().to_le_bytes());
    bytes.extend_from_slice(&magic);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, bytes).unwrap();
}

/// Windows only: Cursor's launchers in its own folder are one Cursor CLI install, and a uv
/// trampoline is followed to its tool environment's interpreter, which names Aider's `PyPI`
/// package, all without running either. A trampoline whose interpreter is gone is missing and
/// names nothing, and one that names a share, or is not a trampoline, stays a program of that
/// name.
#[cfg(windows)]
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture host, one listing and the table of what it must show"
)]
async fn the_windows_script_reads_vendor_launchers_and_uv_trampolines() {
    let fixture = WindowsFixture::new("vendor");
    let root = fixture.root.clone();
    let cursor = root.join(r"AppData\Local\cursor-agent");
    std::fs::create_dir_all(&cursor).unwrap();
    let mark = fixture.mark().display().to_string();
    for name in ["cursor-agent", "agent"] {
        // As Cursor's own: the `.cmd` starts PowerShell on the `.ps1`, which picks a release.
        std::fs::write(
            cursor.join(format!("{name}.cmd")),
            format!(
                "@echo off\r\necho ran> \"{mark}\"\r\nset \"SCRIPT_DIR=%~dp0\"\r\n\
                 %SystemRoot%\\System32\\WindowsPowerShell\\v1.0\\powershell.exe -NoProfile \
                 -File \"%SCRIPT_DIR%\\cursor-agent.ps1\" %*\r\n"
            ),
        )
        .unwrap();
        std::fs::write(
            cursor.join(format!("{name}.ps1")),
            format!(
                "Set-Content -LiteralPath '{mark}' ran\r\n$scriptPath = Split-Path -parent \
                 $MyInvocation.MyCommand.Definition\r\n& \"$scriptPath\\versions\\x\\node.exe\" \
                 \"$scriptPath\\versions\\x\\index.js\" $args\r\n"
            ),
        )
        .unwrap();
    }
    let python = root.join(r"AppData\Roaming\uv\tools\aider-chat\Scripts\python.exe");
    std::fs::create_dir_all(python.parent().unwrap()).unwrap();
    std::fs::write(&python, b"MZ not a real interpreter").unwrap();
    let bin = root.join("bin");
    trampoline(
        &bin.join("aider.exe"),
        &python.display().to_string(),
        *b"UVSC",
    );
    let gone = root.join("gone");
    trampoline(
        &gone.join("aider.exe"),
        &root
            .join(r"removed\uv\tools\aider-chat\Scripts\python.exe")
            .display()
            .to_string(),
        *b"UVSC",
    );
    let share = root.join("share");
    trampoline(
        &share.join("aider.exe"),
        r"\\share.invalid\s\uv\tools\aider-chat\Scripts\python.exe",
        *b"UVSC",
    );
    let other = root.join("other");
    trampoline(
        &other.join("aider.exe"),
        &python.display().to_string(),
        *b"UVPX",
    );
    let path = [&cursor, &bin, &gone, &share, &other]
        .map(|d| d.display().to_string())
        .join(";");
    let output = fixture.run(&path).await;
    let found = parse(&output, OsFamily::Windows).unwrap();
    let installs = agent_inventory::resolve(&found, &[], OsFamily::Windows);
    let summary: Vec<_> = installs
        .iter()
        .map(|i| (i.identity.clone(), i.state, i.paths.len(), i.source))
        .collect();
    let aider = Identity::Confirmed {
        product: AgentProduct::Aider,
        by: Evidence::InstallPath,
    };
    let name_only = Identity::Inconclusive {
        candidates: vec![AgentProduct::Aider],
    };
    assert_eq!(
        summary,
        [
            (
                Identity::Confirmed {
                    product: AgentProduct::CursorCli,
                    by: Evidence::EntryPoint
                },
                TargetState::Unknown,
                4,
                Fact::Known(InstallSource::Vendor)
            ),
            (
                aider,
                TargetState::Resolved,
                1,
                Fact::Known(InstallSource::PyPi("aider-chat"))
            ),
            // A target that is gone proves nothing, as a removed npm package's does.
            (name_only.clone(), TargetState::Missing, 1, Fact::Unknown),
            (name_only.clone(), TargetState::Itself, 1, Fact::Unknown),
            (name_only, TargetState::Itself, 1, Fact::Unknown),
        ],
        "{installs:#?}"
    );
    assert_eq!(
        installs[1].target.as_deref(),
        Some(python.display().to_string().as_str())
    );
    fixture.assert_nothing_ran();
}

/// Windows only: a `PATH` with more directories than the scan reads fails the scan rather
/// than listing part of it as if it were all.
#[cfg(windows)]
#[tokio::test]
async fn the_windows_script_refuses_a_path_longer_than_it_reads() {
    let fixture = WindowsFixture::new("long");
    let path = (0..=256)
        .map(|n| format!(r"{}\d{n}", fixture.root.display()))
        .collect::<Vec<_>>()
        .join(";");
    let output = fixture.run(&path).await;
    assert_eq!(
        parse(&output, OsFamily::Windows),
        Err(Reason::TooManyAgentPaths)
    );
    // 253 and the three system directories the fixture adds: exactly what the scan reads.
    let path = (0..253)
        .map(|n| format!(r"{}\d{n}", fixture.root.display()))
        .collect::<Vec<_>>()
        .join(";");
    assert_eq!(
        parse(&fixture.run(&path).await, OsFamily::Windows),
        Ok(Vec::new())
    );
}

/// Windows only: a stray quote in `PATH` leaves its entries separate, so the scan still
/// lists every directory around it.
#[cfg(windows)]
#[tokio::test]
async fn the_windows_script_reads_a_path_with_a_stray_quote() {
    let fixture = WindowsFixture::new("quote");
    let npm = fixture.root.join("npm");
    fixture.package(&npm, "@anthropic-ai/claude-code", "cli.js", "2.1.100");
    fixture.cmd_shim(
        &npm,
        "claude",
        r"node_modules\@anthropic-ai\claude-code\cli.js",
        true,
    );
    let path = format!(r#"{};C:\Program Files\stray"quote"#, npm.display());
    let found = parse(&fixture.run(&path).await, OsFamily::Windows).unwrap();
    assert_eq!(
        found.iter().map(|m| m.path.as_str()).collect::<Vec<_>>(),
        [npm.join("claude.cmd").display().to_string()]
    );
    fixture.assert_nothing_ran();
}

/// Windows only: a target the account may not read is reported as denied, not as missing, and
/// names no product.
#[cfg(windows)]
#[tokio::test]
async fn the_windows_script_reports_an_unreadable_target() {
    let fixture = WindowsFixture::new("denied");
    let npm = fixture.root.join("npm");
    fixture.package(&npm, "@openai/codex", r"bin\codex.js", "0.179.0");
    fixture.cmd_shim(
        &npm,
        "codex",
        r"node_modules\@openai\codex\bin\codex.js",
        true,
    );
    let target = npm.join(r"node_modules\@openai\codex\bin\codex.js");
    let deny = tokio::process::Command::new("icacls")
        .arg(&target)
        .args(["/deny", "*S-1-1-0:(R)"])
        .output()
        .await
        .unwrap();
    assert!(deny.status.success(), "{deny:?}");
    let output = fixture.run(&npm.display().to_string()).await;
    let restore = tokio::process::Command::new("icacls")
        .arg(&target)
        .args(["/remove:d", "*S-1-1-0"])
        .output()
        .await
        .unwrap();
    assert!(restore.status.success(), "{restore:?}");
    let found = parse(&output, OsFamily::Windows).unwrap();
    assert_eq!(found.len(), 1, "{found:#?}");
    assert_eq!(found[0].state, TargetState::Denied);
    let installs = agent_inventory::resolve(&found, &[], OsFamily::Windows);
    assert_eq!(installs[0].identity.product(), None);
    assert_eq!(installs[0].version, None);
}

#[cfg(windows)]
struct WindowsFixture {
    root: std::path::PathBuf,
}

#[cfg(windows)]
impl WindowsFixture {
    fn new(label: &str) -> Self {
        Self {
            root: fixture_root(label),
        }
    }

    /// An npm package under `prefix\node_modules` with its entry file and `package.json`. The
    /// entry file, if anything ran it, would leave a mark.
    fn package(&self, prefix: &std::path::Path, name: &str, entry: &str, version: &str) {
        let home = prefix.join("node_modules").join(name.replace('/', "\\"));
        let file = home.join(entry);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            &file,
            format!(
                "require('fs').writeFileSync('{}', 'x')\n",
                self.mark().display().to_string().replace('\\', "/")
            ),
        )
        .unwrap();
        std::fs::write(
            home.join("package.json"),
            format!("{{\n  \"name\": \"{name}\",\n  \"version\": \"{version}\"\n}}\n"),
        )
        .unwrap();
    }

    /// An npm `cmd-shim` `.cmd`, the way npm 7 and later write it; `node` says whether it
    /// starts the target with Node. Its first command leaves a mark if anything runs it.
    fn cmd_shim(&self, dir: &std::path::Path, name: &str, target: &str, node: bool) {
        std::fs::create_dir_all(dir).unwrap();
        let start = if node {
            format!(
                "IF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n  SET PATHEXT=%PATHEXT:;.JS;=;%\r\n)\r\n\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \"%dp0%\\{target}\" %*\r\n"
            )
        } else {
            format!("\"%dp0%\\{target}\"   %*\r\n")
        };
        let text = format!(
            "@ECHO off\r\necho ran> \"{}\"\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\r\n{start}",
            self.mark().display()
        );
        std::fs::write(dir.join(format!("{name}.cmd")), text).unwrap();
    }

    /// An npm `cmd-shim` `.ps1`.
    fn ps1_shim(&self, dir: &std::path::Path, name: &str, target: &str, node: bool) {
        std::fs::create_dir_all(dir).unwrap();
        let run = if node {
            format!("& \"$basedir/node$exe\"  \"$basedir/{target}\" $args")
        } else {
            format!("& \"$basedir/{target}\" $args")
        };
        let text = format!(
            "#!/usr/bin/env pwsh\n[IO.File]::WriteAllText('{}', 'x')\n$basedir=Split-Path $MyInvocation.MyCommand.Definition -Parent\n\n$exe=\"\"\nif ($PSVersionTable.PSVersion -lt \"6.0\" -or $IsWindows) {{\n  $exe=\".exe\"\n}}\n{run}\nexit $LASTEXITCODE\n",
            self.mark().display()
        );
        std::fs::write(dir.join(format!("{name}.ps1")), text).unwrap();
    }

    fn mark(&self) -> std::path::PathBuf {
        self.root.join("ran.txt")
    }

    /// Runs the exact inventory script with only `path` and the system directories on `PATH`.
    async fn run(&self, path: &str) -> Vec<u8> {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_owned());
        let system32 = format!("{root}\\System32");
        let powershell = format!("{system32}\\WindowsPowerShell\\v1.0");
        let argv = scripts::agents_argv(OsFamily::Windows);
        let output = tokio::process::Command::new(format!("{powershell}\\powershell.exe"))
            .args(&argv[1..])
            .env_clear()
            .env("SystemRoot", &root)
            .env("ComSpec", format!("{system32}\\cmd.exe"))
            .env("PATH", format!("{path};{system32};{root};{powershell}"))
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn assert_nothing_ran(&self) {
        assert!(!self.mark().exists(), "a shim or entry point was started");
    }
}

#[cfg(windows)]
impl Drop for WindowsFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Unix only: the exact POSIX script over symbolic links the way npm installs them, a broken
/// link, a link to a device, a native program that only shares a name, a `PATH` directory
/// that links to another one, an entry with trailing slashes, a `package.json` that is not
/// UTF-8, and the native installer's release link.
#[cfg(unix)]
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture host, one listing and the table of what it must show"
)]
async fn the_posix_script_follows_npm_links_without_running_them() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = fixture_root("posix");
    let mark = root.join("ran");
    let package = |prefix: &str, name: &str, entry: &str, version: &str| {
        let home = root.join(prefix).join("lib/node_modules").join(name);
        let file = home.join(entry);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            &file,
            format!(
                "#!/usr/bin/env node\nrequire('fs').writeFileSync('{}', 'x')\n",
                mark.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(
            home.join("package.json"),
            format!("{{\n\t\"name\": \"{name}\",\n\t\"version\": \"{version}\"\n}}\n"),
        )
        .unwrap();
        file
    };
    let claude = package("a", "@anthropic-ai/claude-code", "cli.js", "2.1.100");
    let older = package("b", "@anthropic-ai/claude-code", "cli.js", "1.0.30");
    let codex = package("a", "@openai/codex", "bin/codex.js", "0.179.0");
    let bins = ["a/bin", "b/bin", "alias", "tools"].map(|d| root.join(d));
    for dir in &bins {
        std::fs::create_dir_all(dir).unwrap();
    }
    symlink(&claude, bins[0].join("claude")).unwrap();
    symlink(&codex, bins[0].join("codex")).unwrap();
    symlink(&older, bins[1].join("claude")).unwrap();
    // A relative link to the first install.
    symlink(
        "../a/lib/node_modules/@anthropic-ai/claude-code/cli.js",
        bins[2].join("claude"),
    )
    .unwrap();
    symlink(root.join("gone/cli.js"), bins[2].join("codex")).unwrap();
    // A command disabled by a link to a device is no program: never read, never listed.
    symlink("/dev/null", bins[2].join("gemini")).unwrap();
    // A byte that is not UTF-8 in a field the inventory does not read leaves the rest.
    std::fs::write(
        older.parent().unwrap().join("package.json"),
        b"{\"name\": \"@anthropic-ai/claude-code\", \"description\": \"caf\xe9\", \"version\": \"1.0.30\"}\n",
    )
    .unwrap();
    let goose = bins[3].join("goose");
    std::fs::write(&goose, b"\x7fELF not a real program").unwrap();
    std::fs::set_permissions(&goose, std::fs::Permissions::from_mode(0o755)).unwrap();
    // The native installer's link to its release file.
    let release = root.join("home/.local/share/claude/versions/2.1.355");
    std::fs::create_dir_all(release.parent().unwrap()).unwrap();
    std::fs::write(&release, b"\x7fELF not a real program").unwrap();
    std::fs::set_permissions(&release, std::fs::Permissions::from_mode(0o755)).unwrap();
    symlink(&release, bins[3].join("claude")).unwrap();
    // A directory that links to another, as /bin to /usr/bin on a merged /usr.
    let linked = root.join("linked");
    symlink(&bins[3], &linked).unwrap();
    let path = bins
        .iter()
        .chain([&linked])
        .map(|d| d.display().to_string())
        .chain(["/usr/bin".into(), "/bin".into()])
        .collect::<Vec<_>>()
        .join(":");
    let argv = scripts::agents_argv(OsFamily::Posix);
    let output = tokio::process::Command::new("/bin/sh")
        .args(&argv[1..])
        .env_clear()
        .env("PATH", format!("{path}:{}//", bins[0].display()))
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let found = parse(&output.stdout, OsFamily::Posix).unwrap();
    let installs = agent_inventory::resolve(&found, &[], OsFamily::Posix);
    let summary: Vec<_> = installs
        .iter()
        .map(|i| {
            (
                i.identity.product(),
                i.state,
                i.paths.len(),
                i.version.as_ref().map(|v| v.version.as_str()),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (
                Some(AgentProduct::ClaudeCode),
                TargetState::Resolved,
                2,
                Some("2.1.100")
            ),
            (
                Some(AgentProduct::Codex),
                TargetState::Resolved,
                1,
                Some("0.179.0")
            ),
            (
                Some(AgentProduct::ClaudeCode),
                TargetState::Resolved,
                1,
                Some("1.0.30")
            ),
            (None, TargetState::Missing, 1, None),
            (
                Some(AgentProduct::ClaudeCode),
                TargetState::Resolved,
                2,
                Some("2.1.355")
            ),
            (None, TargetState::Itself, 2, None),
        ],
        "{installs:#?}"
    );
    assert_eq!(
        installs[0].source,
        Fact::Known(InstallSource::Npm("@anthropic-ai/claude-code"))
    );
    assert!(found.iter().all(|m| m.command != "gemini"), "{found:#?}");
    assert_eq!(installs[4].source, Fact::Known(InstallSource::Vendor));
    assert!(!mark.exists(), "an entry point was started");
    std::fs::remove_dir_all(&root).unwrap();
}

/// What this machine's own `PATH` gives, one line per installation, for the Linux and macOS rows
/// of `docs/testing/agents` (#1130). Starts no agent CLI: no version check runs either, so a
/// version here is from files alone.
#[cfg(unix)]
#[tokio::test]
#[ignore = "reads the agent CLIs installed on this machine; run with --ignored --nocapture"]
#[expect(
    clippy::print_stdout,
    reason = "the inventory is the output, read with --nocapture"
)]
async fn the_installed_agent_clis() {
    let argv = scripts::agents_argv(OsFamily::Posix);
    let output = tokio::process::Command::new(&argv[0])
        .args(&argv[1..])
        .output()
        .await
        .unwrap();
    assert!(output.status.success());
    let found = parse(&output.stdout, OsFamily::Posix).unwrap();
    for install in agent_inventory::resolve(&found, &[], OsFamily::Posix) {
        println!(
            "{:?}; source {:?}; version {:?}; paths {:?}; target {:?}",
            install.identity, install.source, install.version, install.paths, install.target
        );
    }
}

/// Unix only: a link whose target's directory is gone is missing, one behind a directory the
/// account cannot search is denied, a loop is unknown, and what runs a file is told by the
/// program its first line names, not by text anywhere in that line.
#[cfg(unix)]
#[tokio::test]
async fn the_posix_script_tells_missing_denied_and_runners_apart() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = fixture_root("states");
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = |path: &std::path::Path, first: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("{first}\nexit 0\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    // A package directory removed with its launcher link left behind.
    symlink(root.join("gone/pkg/bin/codex.js"), bin.join("codex")).unwrap();
    // Only the file itself is gone.
    std::fs::create_dir_all(root.join("left")).unwrap();
    symlink(root.join("left/cli.js"), bin.join("opencode")).unwrap();
    // A target behind a directory the account cannot search.
    let locked = root.join("locked");
    script(&locked.join("pkg/cli.js"), "#!/usr/bin/env node");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    symlink(locked.join("pkg/cli.js"), bin.join("claude")).unwrap();
    // A link to itself.
    symlink(bin.join("gemini"), bin.join("gemini")).unwrap();
    // An interpreter under /home/ubuntu holds `bun` in its path: it is still Python.
    script(
        &root.join("venv/bin/hermes"),
        "#!/home/ubuntu/.hermes/hermes-agent/venv/bin/python3",
    );
    symlink(root.join("venv/bin/hermes"), bin.join("hermes")).unwrap();
    // `env` with an option before the program.
    script(
        &root.join("amp/cli.js"),
        "#!/usr/bin/env -S node --no-warnings",
    );
    symlink(root.join("amp/cli.js"), bin.join("amp")).unwrap();
    let argv = scripts::agents_argv(OsFamily::Posix);
    let output = tokio::process::Command::new("/bin/sh")
        .args(&argv[1..])
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .output()
        .await
        .unwrap();
    // The superuser searches any directory: the locked target is then simply read.
    let privileged = std::fs::metadata(locked.join("pkg/cli.js")).is_ok();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let found = parse(&output.stdout, OsFamily::Posix).unwrap();
    let of = |command: &str| {
        found
            .iter()
            .find(|m| m.command == command)
            .unwrap_or_else(|| panic!("{command}: {found:#?}"))
    };
    assert_eq!(of("codex").state, TargetState::Missing);
    assert_eq!(
        of("codex").target.as_deref(),
        Some(root.join("gone/pkg/bin/codex.js").to_str().unwrap())
    );
    assert_eq!(of("opencode").state, TargetState::Missing);
    let denied = if privileged {
        TargetState::Resolved
    } else {
        TargetState::Denied
    };
    assert_eq!(of("claude").state, denied);
    assert_eq!(of("gemini").state, TargetState::Unknown);
    assert_eq!(of("gemini").target, None);
    assert_eq!(of("hermes").runner, Some(EntryKind::Python));
    assert_eq!(of("amp").runner, Some(EntryKind::Script));
    std::fs::remove_dir_all(&root).unwrap();
}

/// Unix only: a broken link is resolved through linked directories as the kernel resolves it.
/// On a merged `/usr`, the same removed package reached from `/usr/bin` and `/bin` is one
/// missing install; a package directory that links into a directory the account cannot search
/// is denied; and `..` after a linked `PATH` directory leaves the real directory, so a file that
/// only the spelled path would name is not taken for the target.
#[cfg(unix)]
#[tokio::test]
async fn the_posix_script_resolves_broken_links_through_linked_directories() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = fixture_root("dirs");
    let mkdir = |dir: &str| std::fs::create_dir_all(root.join(dir)).unwrap();
    // Merged /usr: `bin` links to `usr/bin`, and the codex package directory was removed.
    mkdir("usr/bin");
    mkdir("usr/lib/node_modules/@openai");
    symlink("usr/bin", root.join("bin")).unwrap();
    symlink(
        "../lib/node_modules/@openai/codex/bin/codex.js",
        root.join("usr/bin/codex"),
    )
    .unwrap();
    // `npm link` run as another account: the package directory links into its home.
    let locked = root.join("home-other");
    mkdir("home-other/src/claude-code");
    std::fs::write(
        locked.join("src/claude-code/cli.js"),
        b"#!/usr/bin/env node\n",
    )
    .unwrap();
    mkdir("usr/lib/node_modules/@anthropic-ai");
    symlink(
        locked.join("src/claude-code"),
        root.join("usr/lib/node_modules/@anthropic-ai/claude-code"),
    )
    .unwrap();
    symlink(
        "../lib/node_modules/@anthropic-ai/claude-code/cli.js",
        root.join("usr/bin/claude"),
    )
    .unwrap();
    // `..` out of a directory the account cannot search reads denied below.
    std::fs::write(locked.join("x.js"), b"#!/usr/bin/env node\n").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    // A linked `PATH` directory whose entry names `../lib/x.js`: spelled from the link, that
    // is a file that exists; from the real directory, it is gone.
    mkdir("deep/a/bin");
    mkdir("lib");
    std::fs::write(root.join("lib/x.js"), b"#!/usr/bin/env node\n").unwrap();
    symlink("deep/a/bin", root.join("bin2")).unwrap();
    symlink("../lib/x.js", root.join("deep/a/bin/opencode")).unwrap();
    // `..` after a component that does not exist: the kernel stops at `gone`, so the file
    // beside it is not the target.
    symlink("../lib/gone/../x.js", root.join("usr/bin/gemini")).unwrap();
    // A regular file where a directory should be: missing, not hidden.
    std::fs::write(root.join("usr/lib/qwen"), b"").unwrap();
    symlink("../lib/qwen/bin/qwen", root.join("usr/bin/qwen")).unwrap();
    // `..` out of a directory the account cannot search: denied, as nothing past it is seen.
    symlink(locked.join("src/../x.js"), root.join("usr/bin/crush")).unwrap();
    let path = ["usr/bin", "bin", "bin2"]
        .map(|d| root.join(d).display().to_string())
        .join(":");
    let argv = scripts::agents_argv(OsFamily::Posix);
    let output = tokio::process::Command::new("/bin/sh")
        .args(&argv[1..])
        .env_clear()
        .env("PATH", format!("{path}:/usr/bin:/bin"))
        .output()
        .await
        .unwrap();
    let privileged = std::fs::metadata(locked.join("src")).is_ok();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let found = parse(&output.stdout, OsFamily::Posix).unwrap();
    let installs = agent_inventory::resolve(&found, &[], OsFamily::Posix);
    let codex: Vec<_> = installs
        .iter()
        .filter(|i| i.paths.iter().any(|p| p.ends_with("/codex")))
        .collect();
    assert_eq!(codex.len(), 1, "{installs:#?}");
    assert_eq!(codex[0].state, TargetState::Missing);
    assert_eq!(codex[0].paths.len(), 2, "{installs:#?}");
    assert_eq!(
        codex[0].target.as_deref(),
        root.join("usr/lib/node_modules/@openai/codex/bin/codex.js")
            .to_str()
    );
    let claude: Vec<_> = found.iter().filter(|m| m.command == "claude").collect();
    assert_eq!(claude.len(), 2, "{found:#?}");
    let denied = if privileged {
        TargetState::Resolved
    } else {
        TargetState::Denied
    };
    assert!(claude.iter().all(|m| m.state == denied), "{claude:#?}");
    let state = |command: &str| {
        let all: Vec<_> = found.iter().filter(|m| m.command == command).collect();
        assert!(!all.is_empty(), "{command}: {found:#?}");
        assert!(all.iter().all(|m| m.state == all[0].state), "{all:#?}");
        all[0].state
    };
    assert_eq!(state("gemini"), TargetState::Missing);
    assert_eq!(state("qwen"), TargetState::Missing);
    assert_eq!(state("crush"), denied);
    let opencode = found.iter().find(|m| m.command == "opencode").unwrap();
    assert_eq!(opencode.state, TargetState::Missing, "{opencode:#?}");
    assert_eq!(
        opencode.target.as_deref(),
        root.join("deep/a/lib/x.js").to_str()
    );
    std::fs::remove_dir_all(&root).unwrap();
}

/// Windows only: a shim that names a file on a network share is never followed there. Its
/// record keeps no target, the rest of the inventory is still read, and nothing is opened.
#[cfg(windows)]
#[tokio::test]
async fn the_windows_script_never_follows_a_shim_to_a_network_share() {
    let fixture = WindowsFixture::new("unc");
    let npm = fixture.root.join("npm");
    fixture.package(&npm, "@openai/codex", r"bin\codex.js", "0.179.0");
    fixture.cmd_shim(
        &npm,
        "codex",
        r"node_modules\@openai\codex\bin\codex.js",
        true,
    );
    // `"%dp0%\\\share.invalid\s\cli.js"` and `"$basedir///share.invalid/s/cli.js"`: each
    // pattern reads a rooted UNC path, which `Combine` keeps whole.
    fixture.cmd_shim(&npm, "claude", r"\\share.invalid\s\cli.js", true);
    fixture.ps1_shim(&npm, "claude", "//share.invalid/s/cli.js", true);
    let found = parse(
        &fixture.run(&npm.display().to_string()).await,
        OsFamily::Windows,
    )
    .unwrap();
    let claude: Vec<_> = found.iter().filter(|m| m.command == "claude").collect();
    assert_eq!(claude.len(), 2, "{found:#?}");
    for shim in claude {
        assert_eq!(shim.state, TargetState::Unknown, "{shim:#?}");
        assert_eq!(shim.target, None, "{shim:#?}");
        assert_eq!(shim.runner, None, "{shim:#?}");
    }
    let codex = found.iter().find(|m| m.command == "codex").unwrap();
    assert_eq!(codex.state, TargetState::Resolved);
    fixture.assert_nothing_ran();
}

/// Windows only: each hop of a link is checked before anything looks it up. A path that is not
/// on a drive gives nothing, so it is never opened or expanded.
#[cfg(windows)]
#[tokio::test]
async fn a_windows_link_hop_never_leaves_the_drives() {
    use std::fmt::Write as _;
    let calls = [
        (r"node_modules\x\cli.js", r"C:\npm\node_modules\x\cli.js"),
        (r"..\other\cli.js", r"C:\other\cli.js"),
        (r"D:\tools\cli.js", r"D:\tools\cli.js"),
        (r"\\share.invalid\s\cli.js", ""),
        (r"//share.invalid/s/cli.js", ""),
        (r"\\share~1.invalid\s\cli.js", ""),
        (r"\\?\C:\cli.js", ""),
        (r"\\.\pipe\cli", ""),
        (r"\cli.js", ""),
        // How Windows PowerShell 5.1 spells a link's target on a share or a volume: the
        // stored name with only `\??\` stripped, which is not rooted.
        (r"UNC\share.invalid\s\cli.js", ""),
        (r"GLOBALROOT\Device\Mup\share.invalid\s\cli.js", ""),
        (r"Volume{00000000-0000-0000-0000-000000000000}\cli.js", ""),
    ];
    let mut script = format!(
        "{}\n{}\n",
        scripts::windows_prelude(),
        scripts::windows_agent_functions()
    );
    for (text, _) in &calls {
        let _ = writeln!(
            script,
            "[Console]::WriteLine('<' + (Hop 'C:\\npm' '{text}') + '>')"
        );
    }
    let output = tokio::process::Command::new("powershell.exe")
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &script,
        ])
        .output()
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let got: Vec<_> = text.lines().filter(|l| l.starts_with('<')).collect();
    let want: Vec<_> = calls.iter().map(|(_, full)| format!("<{full}>")).collect();
    assert_eq!(got, want, "{}", String::from_utf8_lossy(&output.stderr));
}

/// Windows only: a volume mounted in a folder (a junction whose whole text is the volume's
/// root) and a reparse point that is no link at all, as the synced folders of `OneDrive`
/// are, are walked as ordinary directories, so a `PATH` entry under one is still read. A link to a
/// volume, a share or a device path is still refused as a hop.
/// Windows only, with no administrator right: a link whose kind cannot be read stops the
/// walk before anything under it is looked up, a short name in a link's text is not expanded
/// before the walk checks the folders above it, and a short and a long spelling of one folder
/// give one directory. `C:\Users\All Users` is such a link on every Windows install: it
/// denies reading what it is, yet Windows follows it.
#[cfg(windows)]
#[tokio::test]
#[expect(clippy::print_stderr, reason = "says why the test checked nothing")]
async fn the_windows_walk_stops_at_a_link_it_cannot_read() {
    let all_users = std::path::Path::new(r"C:\Users\All Users");
    if std::fs::symlink_metadata(all_users).is_err() {
        eprintln!("no C:\\Users\\All Users here: the unreadable link is not checked");
        return;
    }
    let short = std::path::Path::new(r"C:\PROGRA~1").exists();
    let script = format!(
        "{}\n{}\n{}",
        scripts::windows_prelude(),
        scripts::windows_agent_functions(),
        r"[Console]::WriteLine('passable<' + (Passable 'C:\Users\All Users') + '>')
[Console]::WriteLine('real<' + (Real 'C:\Users\All Users\Microsoft') + '>')
[Console]::WriteLine('hop<' + (Hop 'C:\x' 'C:\Users\All Users\MICROS~1\x') + '>')
[Console]::WriteLine('short<' + (Real 'C:\PROGRA~1') + '|' + (Real 'C:\Program Files') + '>')"
    );
    let output = tokio::process::Command::new("powershell.exe")
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &script,
        ])
        .output()
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let line = |tag: &str| {
        text.lines()
            .find(|l| l.starts_with(tag))
            .unwrap_or_else(|| panic!("{tag}: {text}{}", String::from_utf8_lossy(&output.stderr)))
            .to_owned()
    };
    assert_eq!(line("passable<"), "passable<False>");
    assert_eq!(line("real<"), "real<>");
    assert_eq!(line("hop<"), r"hop<C:\Users\All Users\MICROS~1\x>");
    if short {
        assert_eq!(line("short<"), r"short<C:\Program Files|C:\Program Files>");
    }
}

/// Windows only: a `PATH` entry spelled with `/` gives the version check and the inventory
/// one spelling of the same file, so the Settings list shows it in one row.
#[cfg(windows)]
#[tokio::test]
async fn the_windows_checks_spell_a_forward_slash_entry_alike() {
    let fixture = WindowsFixture::new("slash");
    let dir = fixture.root.join("tools");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("gemini.cmd"), "@echo off\r\necho gemini 9.9\r\n").unwrap();
    let entry = dir.display().to_string().replace('\\', "/");
    let listing = String::from_utf8(fixture.run(&entry).await).unwrap();
    let listed = listing
        .lines()
        .find_map(|l| l.strip_prefix("agent\tgemini\t"))
        .and_then(|rest| rest.split('\t').next())
        .unwrap_or_else(|| panic!("{listing}"))
        .to_owned();
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_owned());
    let system32 = format!("{root}\\System32");
    let powershell = format!("{system32}\\WindowsPowerShell\\v1.0");
    let argv = scripts::argv(OsFamily::Windows, "gemini");
    let output = tokio::process::Command::new(format!("{powershell}\\powershell.exe"))
        .args(&argv[1..])
        .env_clear()
        .env("SystemRoot", &root)
        .env("ComSpec", format!("{system32}\\cmd.exe"))
        .env("PATH", format!("{entry};{system32};{root};{powershell}"))
        .output()
        .await
        .unwrap();
    let probe = String::from_utf8_lossy(&output.stdout);
    let checked = probe
        .lines()
        .find_map(|l| l.strip_prefix("found\tgemini\t"))
        .and_then(|rest| rest.split('\t').next())
        .unwrap_or_else(|| panic!("{probe}"));
    assert_eq!(checked, listed);
    assert_eq!(listed, dir.join("gemini.cmd").display().to_string());
}

#[cfg(windows)]
#[tokio::test]
#[expect(
    clippy::print_stderr,
    reason = "says why part of the test checked nothing"
)]
async fn the_windows_walk_enters_mounted_volumes_and_synced_folders() {
    use std::fmt::Write as _;
    const GUID: &str = "0123abcd-0000-4000-8000-00000000abcd";
    let texts = [
        (format!("Volume{{{GUID}}}\\"), true),
        (format!(r"\\?\Volume{{{GUID}}}\"), true),
        (format!("Volume{{{GUID}}}"), false),
        (format!(r"Volume{{{GUID}}}\tools"), false),
        (r"GLOBALROOT\Device\HarddiskVolume3\".to_owned(), false),
        (r"UNC\server\share\".to_owned(), false),
        (r"C:\tools\".to_owned(), false),
    ];
    let mut script = format!(
        "{}\n{}\n",
        scripts::windows_prelude(),
        scripts::windows_agent_functions()
    );
    for (text, _) in &texts {
        let _ = writeln!(
            script,
            "[Console]::WriteLine('<' + (MountedVolume '{text}') + '|' + (Hop 'C:\\x' '{text}') + '>')"
        );
    }
    // A synced folder of this machine's OneDrive, read only, where there is one.
    let synced = std::env::var("OneDrive")
        .ok()
        .map(|root| std::path::Path::new(&root).join("Documents"))
        .filter(|dir| {
            use std::os::windows::fs::MetadataExt as _;
            const REPARSE_POINT: u32 = 0x400;
            std::fs::symlink_metadata(dir)
                .is_ok_and(|m| m.file_attributes() & REPARSE_POINT != 0 && !m.is_symlink())
        });
    if let Some(dir) = &synced {
        // A single-quoted PowerShell string doubles a quote, as in a folder named O'Brien.
        let _ = writeln!(
            script,
            "[Console]::WriteLine('real<' + (Real '{}') + '>')",
            dir.display().to_string().replace('\'', "''")
        );
    } else {
        eprintln!("no synced Documents folder here: its walk is not checked");
    }
    let output = tokio::process::Command::new("powershell.exe")
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &script,
        ])
        .output()
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let got: Vec<_> = text.lines().filter(|l| l.starts_with('<')).collect();
    let want: Vec<_> = texts
        .iter()
        .map(|(text, mounted)| {
            let hop = if text.starts_with("C:") {
                text.as_str()
            } else {
                ""
            };
            format!("<{}|{hop}>", if *mounted { "True" } else { "False" })
        })
        .collect();
    assert_eq!(got, want, "{}", String::from_utf8_lossy(&output.stderr));
    if let Some(dir) = synced {
        let real: Vec<_> = text.lines().filter(|l| l.starts_with("real<")).collect();
        assert_eq!(real, [format!("real<{}>", dir.display())]);
    }
}

/// Windows only: a package directory that is a junction is followed on the drive and its
/// `package.json` read. Where the account may create symbolic links (an administrator, as on
/// CI), a `.cmd` that is itself a link to a share is left unread, an `.exe` whose second hop is
/// a share is unknown, and a `package.json` linked to a share is not read, while the rest of
/// the inventory is still returned.
#[cfg(windows)]
#[tokio::test]
async fn the_windows_script_never_opens_a_link_to_a_network_share() {
    let fixture = WindowsFixture::new("links");
    let npm = fixture.root.join("npm");
    // The codex package lives elsewhere; `node_modules\@openai\codex` is a junction to it.
    let real = fixture.root.join("store");
    fixture.package(&real, "@openai/codex", r"bin\codex.js", "0.179.0");
    std::fs::create_dir_all(npm.join(r"node_modules\@openai")).unwrap();
    let junction = tokio::process::Command::new("cmd.exe")
        .arg("/c")
        .arg("mklink")
        .arg("/J")
        .arg(npm.join(r"node_modules\@openai\codex"))
        .arg(real.join(r"node_modules\@openai\codex"))
        .output()
        .await
        .unwrap();
    assert!(junction.status.success(), "{junction:?}");
    fixture.cmd_shim(
        &npm,
        "codex",
        r"node_modules\@openai\codex\bin\codex.js",
        true,
    );
    let share = |file: &str| format!(r"\\share.invalid\s\{file}");
    let links = (|| -> std::io::Result<()> {
        use std::os::windows::fs::symlink_file;
        symlink_file(share("claude.cmd"), npm.join("claude.cmd"))?;
        symlink_file(share("claude.exe"), npm.join("hop.exe"))?;
        symlink_file(npm.join("hop.exe"), npm.join("claude.exe"))?;
        fixture.package(&npm, "@google/gemini-cli", r"dist\index.js", "0.9.0");
        let json = npm.join(r"node_modules\@google\gemini-cli\package.json");
        std::fs::remove_file(&json)?;
        symlink_file(share("package.json"), &json)?;
        fixture.cmd_shim(
            &npm,
            "gemini",
            r"node_modules\@google\gemini-cli\dist\index.js",
            true,
        );
        // A package directory that is a directory link to a share: the shim's target is
        // under it, and so is an `.exe` link.
        std::fs::create_dir_all(npm.join(r"node_modules\@qwen-code"))?;
        std::os::windows::fs::symlink_dir(
            share("qwen"),
            npm.join(r"node_modules\@qwen-code\qwen-code"),
        )?;
        fixture.cmd_shim(
            &npm,
            "qwen",
            r"node_modules\@qwen-code\qwen-code\cli.js",
            true,
        );
        symlink_file(
            npm.join(r"node_modules\@qwen-code\qwen-code\goose.exe"),
            npm.join("goose.exe"),
        )?;
        Ok(())
    })();
    let linked = match links {
        Ok(()) => true,
        // ERROR_PRIVILEGE_NOT_HELD: this account may not create symbolic links (no
        // administrator rights, no Developer Mode), so only the junction case runs.
        Err(e) if e.raw_os_error() == Some(1314) => false,
        Err(e) => panic!("{e}"),
    };
    let found = parse(
        &fixture.run(&npm.display().to_string()).await,
        OsFamily::Windows,
    )
    .unwrap();
    let codex = found.iter().find(|m| m.command == "codex").unwrap();
    assert_eq!(codex.state, TargetState::Resolved, "{found:#?}");
    assert_eq!(
        codex.package.as_ref().map(|p| p.name.as_str()),
        Some("@openai/codex")
    );
    if linked {
        let claude: Vec<_> = found.iter().filter(|m| m.command == "claude").collect();
        assert_eq!(claude.len(), 2, "{found:#?}");
        for entry in claude {
            assert_eq!(entry.state, TargetState::Unknown, "{entry:#?}");
            assert_eq!(entry.target, None, "{entry:#?}");
        }
        let gemini = found.iter().find(|m| m.command == "gemini").unwrap();
        assert_eq!(gemini.state, TargetState::Resolved, "{gemini:#?}");
        assert_eq!(gemini.package, None, "{gemini:#?}");
        for command in ["qwen", "goose"] {
            let entry = found.iter().find(|m| m.command == command).unwrap();
            assert_eq!(entry.state, TargetState::Unknown, "{entry:#?}");
            assert_eq!(entry.target, None, "{entry:#?}");
        }
    }
    fixture.assert_nothing_ran();
}

/// Windows only: a version manager's `current` junction and the version folder it names, both
/// on `PATH`, give one installation with both paths, for a `.cmd` shim and for an `.exe`. The
/// paths keep their spelling.
#[cfg(windows)]
#[tokio::test]
async fn the_windows_script_counts_a_folder_and_its_junction_as_one() {
    let fixture = WindowsFixture::new("junction");
    let version = fixture.root.join("v22");
    fixture.package(&version, "@anthropic-ai/claude-code", "cli.js", "2.1.355");
    fixture.cmd_shim(
        &version,
        "claude",
        r"node_modules\@anthropic-ai\claude-code\cli.js",
        true,
    );
    std::fs::write(version.join("codex.exe"), b"MZ").unwrap();
    let current = fixture.root.join("current");
    let junction = tokio::process::Command::new("cmd.exe")
        .arg("/c")
        .arg("mklink")
        .arg("/J")
        .arg(&current)
        .arg(&version)
        .output()
        .await
        .unwrap();
    assert!(junction.status.success(), "{junction:?}");
    let path = format!("{};{}", version.display(), current.display());
    let found = parse(&fixture.run(&path).await, OsFamily::Windows).unwrap();
    let installs = agent_inventory::resolve(&found, &[], OsFamily::Windows);
    for (command, file) in [("claude", "claude.cmd"), ("codex", "codex.exe")] {
        let mine: Vec<_> = installs
            .iter()
            .filter(|i| i.paths.iter().any(|p| p.ends_with(file)))
            .collect();
        assert_eq!(mine.len(), 1, "{command}: {installs:#?}");
        assert_eq!(
            mine[0].paths,
            [version.join(file), current.join(file)]
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>(),
            "{command}"
        );
    }
    let claude = installs
        .iter()
        .find(|i| i.paths.iter().any(|p| p.ends_with("claude.cmd")))
        .unwrap();
    assert_eq!(
        claude.target.as_deref(),
        version
            .join(r"node_modules\@anthropic-ai\claude-code\cli.js")
            .to_str()
    );
    fixture.assert_nothing_ran();
}

/// Only a banner that names the product is evidence of identity: a bare version, which the
/// gemini and opencode checks accept, is not.
#[test]
fn only_a_named_banner_is_identity_evidence() {
    for (group, named) in [
        ("claude", true),
        ("codex", true),
        ("gemini", false),
        ("opencode", false),
    ] {
        assert_eq!(outcome::banner_names_tool(group), named, "{group}");
    }
}
