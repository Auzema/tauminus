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
