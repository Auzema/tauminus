// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{env, fs, process::Command};

use super::*;
use tauminus_domain::agent_launch::SUPERVISED_CODEX_VERSIONS;

#[test]
fn an_executable_without_inventory_cannot_supply_a_supervised_codex_policy() {
    let result = plan("/vendor/codex", &request(AgentCli::Codex, &[]));
    assert!(matches!(
        result,
        Err(LaunchError::UnsupportedCodexApproval(_))
    ));
}

#[tokio::test]
async fn fresh_and_refreshed_inventory_require_the_same_verified_supervised_policy() {
    let inventory = Arc::new(Inventory::default());
    let helper = Arc::new(Helpers::at("/verified/tauminus-guard"));
    let launcher = Launcher::new(inventory.clone()).with_helper(helper.clone());
    let request = request(AgentCli::Codex, &["--model", "o3", "resume", "--last"]);
    for version in [
        Some("0.148.9"),
        Some("0.148.9-pre.1"),
        Some("0.148.9+local"),
        Some("0.149.0"),
        Some("0.153.4"),
        Some("0.172.0"),
        Some("0.174.0"),
        Some("0.174.1"),
        Some("0.175.1"),
        Some("1.0.0"),
        Some("0.174.0-alpha.1"),
        Some("0.174.0+custom"),
        Some("unknown"),
        None,
    ]
    .into_iter()
    .chain(SUPERVISED_CODEX_VERSIONS.iter().copied().map(Some))
    {
        let agent = FoundAgent {
            executable: "/new/codex".into(),
            version: version.map(str::to_owned),
        };
        inventory
            .found
            .lock()
            .unwrap()
            .insert(AgentCli::Codex, Some(agent.clone()));
        inventory
            .refreshed
            .lock()
            .unwrap()
            .insert(AgentCli::Codex, Ok(Some(agent)));
        let fresh = launcher.plan(&host(), "web-1", &request).await;
        let refreshed = launcher
            .recheck(&host(), "web-1", &request, "/old/codex")
            .await;
        let mut expected = if version == Some("0.148.9") {
            vec![
                "/new/codex",
                "--ask-for-approval",
                "untrusted",
                "--sandbox",
                "workspace-write",
            ]
        } else if version.is_some_and(|v| SUPERVISED_CODEX_VERSIONS.contains(&v)) {
            vec![
                "/verified/tauminus-guard",
                "codex-supervised",
                "--codex",
                "/new/codex",
                "--",
            ]
        } else {
            let error = fresh.unwrap_err();
            assert!(
                matches!(error, LaunchError::UnsupportedCodexApproval(_)),
                "{version:?}: {error}"
            );
            assert!(matches!(refreshed, Recheck::Refused { error: why, .. } if why == error));
            continue;
        };
        expected.extend(["--model", "o3", "resume", "--last"]);
        let plan = fresh.unwrap();
        assert_eq!(argv(&plan), expected, "{version:?}");
        assert_eq!(plan.mode, Some(AgentMode::Supervised));
        assert!(
            matches!(refreshed, Recheck::Ready { plan: again, moved: true, .. } if again == plan)
        );
    }
}

struct Helpers {
    installed: Mutex<Option<String>>,
    cached: Mutex<Option<String>>,
}

impl Helpers {
    fn at(path: &str) -> Self {
        Self {
            installed: Mutex::new(Some(path.into())),
            cached: Mutex::new(None),
        }
    }
}

impl HelperLocator for Helpers {
    fn path<'a>(&'a self, _: &'a HostRef) -> BoxFuture<'a, Option<String>> {
        let mut cached = self.cached.lock().unwrap();
        if cached.is_none() {
            *cached = self.installed.lock().unwrap().clone();
        }
        let path = cached.clone();
        Box::pin(async move { path })
    }

    fn forget(&self, _: &HostRef) {
        *self.cached.lock().unwrap() = None;
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[tokio::test]
async fn local_windows_0175_fresh_and_resume_require_the_verified_helper() {
    let inventory = Arc::new(Inventory::default());
    let helper = r"D:\Program Files\Tauminus\guard-helper\tauminus-guard-x86_64-pc-windows.exe";
    let vendor = r"C:\Users\QA User\AppData\Roaming\npm\codex.cmd";
    inventory.found.lock().unwrap().insert(
        AgentCli::Codex,
        Some(FoundAgent {
            executable: vendor.into(),
            version: Some("0.175.0".into()),
        }),
    );
    let launcher = Launcher::new(inventory.clone()).with_helper(Arc::new(Helpers::at(helper)));
    for args in [&[][..], &["resume", "--last"][..]] {
        let mut req = request(AgentCli::Codex, args);
        req.family = OsFamily::Windows;
        let plan = launcher
            .plan(&HostRef::Local, "This computer", &req)
            .await
            .unwrap();
        let mut expected = vec![helper, "codex-supervised", "--codex", vendor, "--"];
        expected.extend_from_slice(args);
        assert_eq!(plan.argv, expected);
        assert!(matches!(
            launcher.plan(&host(), "web-1", &req).await,
            Err(LaunchError::NotPosixSupervisedCodex)
        ));
        assert!(
            Launcher::new(inventory.clone())
                .plan(&HostRef::Local, "This computer", &req)
                .await
                .is_err()
        );
    }
}

#[test]
fn modern_supervised_codex_refuses_native_windows_and_unusable_vendor_paths() {
    let mut agent = FoundAgent {
        executable: "/vendor/codex".into(),
        version: Some("0.174.0".into()),
    };
    let mut req = request(AgentCli::Codex, &[]);
    req.family = OsFamily::Windows;
    assert_eq!(
        plan_supervised_codex(&agent, &req, "/verified/helper"),
        Err(LaunchError::NotPosixSupervisedCodex)
    );
    req.family = OsFamily::Posix;
    for path in ["codex", "~/bin/codex", "/a/../codex", "/a=b/codex", "/"] {
        agent.executable = path.into();
        assert_eq!(
            plan_supervised_codex(&agent, &req, "/verified/helper"),
            Err(LaunchError::BadCodexExecutable),
            "{path}"
        );
    }
}

#[test]
fn guarded_codex_matches_only_the_two_verified_releases() {
    let req = request(AgentCli::Codex, &[]);
    for (version, admitted) in [
        ("0.172.0", true),
        ("0.173.0", false),
        ("0.174.0", true),
        ("0.174.0-rc.1", false),
        ("0.174.1", false),
        ("0.175.0", false),
    ] {
        let agent = FoundAgent {
            executable: "/vendor/codex".into(),
            version: Some(version.into()),
        };
        let plan = plan_guarded_codex(
            &agent,
            &req,
            "/guard/helper",
            "/guard/socket",
            "/guard/spool",
        );
        if admitted {
            assert_eq!(&plan.unwrap().argv[..2], ["/guard/helper", "codex"]);
        } else {
            assert_eq!(plan, Err(LaunchError::UnsupportedCodexVersion), "{version}");
        }
    }
}

#[tokio::test]
async fn the_modern_supervised_route_cannot_grant_full_access_on_a_saved_host() {
    let agent = FoundAgent {
        executable: "/vendor/codex".into(),
        version: Some("0.174.0".into()),
    };
    let mut req = request(AgentCli::Codex, &[]);
    req.mode = AgentMode::FullAccess;
    assert_eq!(
        plan_supervised_codex(&agent, &req, "/verified/helper"),
        Err(LaunchError::NoRevocableMode)
    );
    let inventory = Arc::new(Inventory::default());
    inventory
        .found
        .lock()
        .unwrap()
        .insert(AgentCli::Codex, Some(agent));
    let launcher = Launcher::new(inventory);
    assert_eq!(
        launcher.plan(&host(), "web-1", &req).await,
        Err(LaunchError::NoRevocableMode)
    );
    assert_eq!(
        argv(&launcher.plan(&HostRef::Local, "local", &req).await.unwrap()),
        [
            "/vendor/codex",
            "--dangerously-bypass-approvals-and-sandbox"
        ]
    );
}

#[tokio::test]
async fn supervised_recheck_resolves_the_new_helper_and_refuses_an_unknown_one() {
    let inventory = Arc::new(Inventory::default());
    let helper = Arc::new(Helpers::at("/first/helper"));
    let launcher = Launcher::new(inventory.clone()).with_helper(helper.clone());
    let request = request(AgentCli::Codex, &[]);
    let agent = FoundAgent {
        executable: "/vendor/codex".into(),
        version: Some("0.174.0".into()),
    };
    inventory
        .found
        .lock()
        .unwrap()
        .insert(AgentCli::Codex, Some(agent.clone()));
    inventory
        .refreshed
        .lock()
        .unwrap()
        .insert(AgentCli::Codex, Ok(Some(agent)));
    assert_eq!(
        launcher
            .plan(&host(), "web-1", &request)
            .await
            .unwrap()
            .argv[0],
        "/first/helper"
    );
    *helper.installed.lock().unwrap() = Some("/second/helper".into());
    let updated = launcher
        .recheck(&host(), "web-1", &request, "/vendor/codex")
        .await;
    assert!(
        matches!(updated, Recheck::Ready { plan, moved: false, .. } if plan.argv[0] == "/second/helper")
    );
    let retried_helper = launcher
        .recheck(&host(), "web-1", &request, "/second/helper")
        .await;
    assert!(matches!(
        retried_helper,
        Recheck::Ready { moved: false, .. }
    ));
    for missing in [None, Some("relative/helper"), Some("/unsafe/../helper")] {
        *helper.installed.lock().unwrap() = missing.map(str::to_owned);
        let refused = launcher
            .recheck(&host(), "web-1", &request, "/vendor/codex")
            .await;
        assert!(matches!(
            refused,
            Recheck::Refused {
                error: LaunchError::SupervisedCodexHelper,
                ..
            }
        ));
    }
}

// TAUMINUS_CODEX_CLI=/path/to/codex cargo test -p tauminus-agents
// --lib codex_0_174_rejects_the_legacy_flags -- --ignored
#[test]
#[ignore = "requires the official Codex CLI 0.174.0 executable"]
#[expect(
    clippy::disallowed_methods,
    reason = "this synchronous test observes the external CLI parser"
)]
fn codex_0_174_rejects_the_legacy_flags() {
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
    let candidate =
        direct_plan(executable.to_str().unwrap(), &request(AgentCli::Codex, &[])).unwrap();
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
#[tokio::test]
#[ignore = "requires official Codex 0.174.0 in a disposable Linux container with the read-only managed fixture"]
#[expect(
    clippy::disallowed_methods,
    reason = "the offline control reads the installed CLI's effective managed requirements"
)]
async fn a_managed_codex_profile_cannot_authorize_an_ordinary_supervised_start() {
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
    let launcher = Launcher::new(Arc::new(Inventory::default()));
    for args in [&[][..], &["--no-daemon"][..]] {
        let result = launcher
            .plan_installed(&host(), &found, &request(AgentCli::Codex, args), false)
            .await;
        assert!(matches!(result, Err(LaunchError::SupervisedCodexHelper)));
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
#[tokio::test]
#[ignore = "requires the official Linux x86-64 musl Codex 0.143.0 binary and Python 3.11+"]
#[expect(
    clippy::disallowed_methods,
    reason = "the offline vendor fixture runs a synchronous PTY driver"
)]
async fn codex_0_143_keeps_supervised_approval_over_the_user_file() {
    let executable = fs::canonicalize(
        env::var_os("TAUMINUS_CODEX_CLI").expect("set the path to Codex CLI 0.143.0"),
    )
    .unwrap();
    let found = FoundAgent {
        executable: executable.to_str().unwrap().to_owned(),
        version: Some("0.143.0".to_owned()),
    };
    let inventory = Arc::new(Inventory::default());
    inventory
        .found
        .lock()
        .unwrap()
        .insert(AgentCli::Codex, Some(found));
    let plan = Launcher::new(inventory)
        .plan(&HostRef::Local, "fixture", &request(AgentCli::Codex, &[]))
        .await
        .unwrap();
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
