// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{env, fs, process::Command};

use super::*;

#[tokio::test]
async fn rechecking_codex_uses_the_new_executable_version() {
    let inventory = Arc::new(Inventory::default());
    let launcher = Launcher::new(inventory.clone());
    let request = request(AgentCli::Codex, &[]);
    for (version, refused) in [
        (Some("0.148.0"), false),
        (Some("0.149.0"), true),
        (Some("0.153.4"), true),
        (Some("0.172.0"), true),
        (Some("0.173.0"), true),
        (Some("0.174.0"), true),
        (Some("0.175.0"), false),
        (Some("0.173.99"), false),
        (Some("0.173.0-alpha.1"), false),
        (Some("0.173.0+custom"), false),
        (Some("unknown"), false),
        (None, false),
    ] {
        let agent = FoundAgent {
            executable: "/new/codex".into(),
            version: version.map(str::to_owned),
        };
        inventory
            .refreshed
            .lock()
            .unwrap()
            .insert(AgentCli::Codex, Ok(Some(agent)));
        let result = launcher
            .recheck(&host(), "web-1", &request, "/old/codex")
            .await;
        if refused {
            assert!(
                matches!(result, Recheck::Refused { .. }),
                "{version:?}: {result:?}"
            );
        } else {
            let Recheck::Ready {
                plan, moved: true, ..
            } = result
            else {
                panic!("{version:?}: {result:?}")
            };
            assert_eq!(
                argv(&plan),
                [
                    "/new/codex",
                    "--ask-for-approval",
                    "untrusted",
                    "--sandbox",
                    "workspace-write"
                ]
            );
        }
    }
}

// TAUMINUS_CODEX_CLI=/path/to/codex cargo test -p tauminus-agents
// --lib codex_0_174_rejects_the_supervised_plan -- --ignored
#[test]
#[ignore = "requires the official Codex CLI 0.174.0 executable"]
#[expect(
    clippy::disallowed_methods,
    reason = "this synchronous test observes the external CLI parser"
)]
fn codex_0_174_rejects_the_supervised_plan() {
    let executable = fs::canonicalize(
        env::var_os("TAUMINUS_CODEX_CLI").expect("set the path to Codex CLI 0.174.0"),
    )
    .unwrap();
    let dir = env::temp_dir().join(format!("tauminus-codex-test-{:x}", rand::random::<u64>()));
    fs::create_dir(&dir).unwrap();
    let cli = || {
        let mut command = Command::new(&executable);
        command
            .env_clear()
            .current_dir(&dir)
            .env("CODEX_HOME", &dir)
            .env("HOME", &dir)
            .env("USERPROFILE", &dir)
            .envs(env::var_os("SystemRoot").map(|root| ("SystemRoot", root)));
        command
    };
    let version = cli().arg("--version").output();
    let control = cli().arg("--help").output();
    let candidate = plan(executable.to_str().unwrap(), &request(AgentCli::Codex, &[])).unwrap();
    let supervised = cli().args(&candidate.argv[1..]).arg("--help").output();
    fs::remove_dir_all(dir).unwrap();
    let version = version.unwrap();
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8_lossy(&version.stdout).trim(),
        "codex-cli 0.174.0"
    );
    let control = control.unwrap();
    assert!(control.status.success());
    assert!(String::from_utf8_lossy(&control.stdout).contains("--ask-for-approval"));
    let supervised = supervised.unwrap();
    assert_eq!(supervised.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&supervised.stderr);
    assert!(
        stderr.contains("invalid value 'untrusted' for '--ask-for-approval"),
        "{stderr}"
    );
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires official Codex 0.174.0 in a disposable Linux container with the read-only managed fixture"]
#[expect(
    clippy::disallowed_methods,
    reason = "the offline control reads the installed CLI's effective managed requirements"
)]
fn a_managed_codex_profile_cannot_authorize_an_ordinary_supervised_start() {
    let executable = fs::canonicalize(env::var_os("TAUMINUS_CODEX_CLI").unwrap()).unwrap();
    let managed = Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/codex_managed_policy.py"
        ))
        .arg(&executable)
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap_or_default())
        .status()
        .expect("read the real CLI's managed requirements");
    assert!(managed.success(), "managed Codex fixture: {managed}");
    let found = FoundAgent {
        executable: executable.to_str().unwrap().to_owned(),
        version: Some("0.174.0".to_owned()),
    };
    for args in [&[][..], &["--no-daemon"][..]] {
        assert_eq!(
            plan_installed(&found, &request(AgentCli::Codex, args)),
            Err(LaunchError::UnsupportedCodexApproval("0.174.0".to_owned()))
        );
    }
}

#[test]
fn guarded_codex_refuses_no_daemon_and_preserves_the_same_prompt_text() {
    let found = FoundAgent {
        executable: "/bin/codex".into(),
        version: Some("0.172.0".into()),
    };
    let launch = request(AgentCli::Codex, &["--no-daemon", "--", "--no-daemon"]);
    let error =
        plan_guarded_codex(&found, &launch, "/bin/guard", "/tmp/socket", "/tmp/spool").unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("--no-daemon") && message.contains("--remote"),
        "{message}"
    );
    assert!(message.contains("preset"), "{message}");

    let prompt = request(AgentCli::Codex, &["--no-alt-screen", "--", "--no-daemon"]);
    let plan =
        plan_guarded_codex(&found, &prompt, "/bin/guard", "/tmp/socket", "/tmp/spool").unwrap();
    assert!(
        plan.argv
            .ends_with(&["--", "--no-alt-screen", "--", "--no-daemon"].map(str::to_owned))
    );
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires the official Linux x86-64 musl Codex 0.143.0 binary and Python 3.11+"]
#[expect(
    clippy::disallowed_methods,
    reason = "the offline vendor fixture runs a synchronous PTY driver"
)]
fn codex_0_143_keeps_supervised_approval_over_the_user_file() {
    let executable = fs::canonicalize(
        env::var_os("TAUMINUS_CODEX_CLI").expect("set the path to Codex CLI 0.143.0"),
    )
    .unwrap();
    let found = FoundAgent {
        executable: executable.to_str().unwrap().to_owned(),
        version: Some("0.143.0".to_owned()),
    };
    let plan = plan_installed(&found, &request(AgentCli::Codex, &[])).unwrap();
    let result = Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/codex_policy.py"
        ))
        .args(plan.argv)
        .env_clear()
        .envs(plan.env)
        .env("PATH", env::var_os("PATH").unwrap_or_default())
        .status()
        .expect("run the Codex TUI policy fixture");
    assert!(result.success(), "Codex policy fixture: {result}");
}

#[test]
fn guarded_codex_refuses_full_access_mode() {
    let agent = FoundAgent {
        executable: "/bin/codex".into(),
        version: Some("0.172.0".into()),
    };
    let mut launch = request(AgentCli::Codex, &[]);
    launch.mode = AgentMode::FullAccess;
    assert_eq!(
        plan_guarded_codex(&agent, &launch, "/bin/guard", "/tmp/socket", "/tmp/spool"),
        Err(LaunchError::NoRevocableMode)
    );
}

#[test]
fn guarded_codex_refuses_unallowlisted_args_at_plan_time() {
    let agent = FoundAgent {
        executable: "/bin/codex".into(),
        version: Some("0.172.0".into()),
    };
    let launch = request(AgentCli::Codex, &["--add-dir", "/srv"]);
    assert_eq!(
        plan_guarded_codex(&agent, &launch, "/bin/guard", "/tmp/socket", "/tmp/spool"),
        Err(LaunchError::Reserved {
            cli: AgentCli::Codex,
            flag: "--add-dir".into(),
        })
    );
    let allowed = request(
        AgentCli::Codex,
        &["--no-alt-screen", "--", "--add-dir", "/srv"],
    );
    assert!(
        plan_guarded_codex(&agent, &allowed, "/bin/guard", "/tmp/socket", "/tmp/spool").is_ok()
    );
}
