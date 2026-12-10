// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use std::os::unix::fs::PermissionsExt as _;
use tauminus_cloud::digitalocean::{DropletLaunch, DropletScope};

const TEAM: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

fn fixture(dir: &Path) -> Machines {
    let machines = aws_launch_fixture(dir);
    let program = dir.join("doctl");
    std::fs::write(&program, include_str!("doctl.py")).unwrap();
    std::fs::set_permissions(program, std::fs::Permissions::from_mode(0o700)).unwrap();
    for (name, value) in [
        ("do-mode", "ok"),
        ("context-token", "fixture-approved"),
        ("droplets.json", "[]"),
        ("mode", "success"),
    ] {
        std::fs::write(dir.join(name), value).unwrap();
    }
    machines
}

fn request() -> CloudMachineAsk {
    serde_json::from_value(serde_json::json!({
        "scope":{"team": TEAM, "context":"review", "region":"nyc3"}, "worktree":"project-do",
        "dropletSize":"s-1vcpu-1gb","sshKeyId":"77","ttlHours":1
    }))
    .unwrap()
}

#[test]
fn main_webview_discovers_each_installed_provider_through_the_shipped_capability() {
    use serde_json::json;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let clis = Clis::in_dirs(vec![dir.to_owned()], std::time::Duration::from_secs(5));
    let app = tauri::test::mock_builder()
        .manage(Machines::new(dir, clis))
        .invoke_handler(crate::invoke_handler())
        .build(tauri::generate_context!(test = true))
        .unwrap();
    let providers = || crate::ipc_tests::call(&app, "cloud_machine_providers", json!({})).unwrap();
    let install = |name: &str| {
        let path = dir.join(name);
        std::fs::write(&path, []).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    };
    assert_eq!(providers(), json!([]));
    install("doctl");
    assert_eq!(providers(), json!(["digitalocean"]));
    install("aws");
    install("gcloud");
    assert_eq!(providers(), json!(["ec2", "google", "digitalocean"]));
    std::fs::remove_file(dir.join("doctl")).unwrap();
    assert_eq!(providers(), json!(["ec2", "google"]));
}

#[tokio::test]
async fn digitalocean_lost_create_follows_the_approved_directory_after_a_move() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let service = fixture(dir);
    let original = dir.join("checkout");
    let moved = dir.join("moved");
    std::fs::create_dir(&original).unwrap();
    std::fs::write(dir.join("do-mode"), "lost").unwrap();
    assert!(service.create(&request(), &original).await.is_err());
    std::fs::rename(&original, &moved).unwrap();
    std::fs::create_dir(&original).unwrap();

    let restarted = Machines::new(dir, service.clis.clone());
    assert!(restarted.create(&request(), &original).await.is_err());
    let mut retry = request();
    retry.worktree = "renamed-project".into();
    let receipt = restarted.create(&retry, &moved).await.unwrap();
    assert_eq!(receipt.instance_id, "8001");
    assert!(receipt.cleanup_reason.is_some());
    assert_eq!(
        std::fs::read_to_string(dir.join("droplet-creates"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    approved_termination(&restarted, &receipt, async |_| Ok(()))
        .await
        .unwrap();
    assert_eq!(
        restarted.list(&retry.scope).await.unwrap().machines.len(),
        0
    );
}

#[tokio::test]
async fn digitalocean_pins_only_the_confirmed_console_line_and_can_clean_up_without_ssh() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let machines = fixture(dir);
    let scope = request().scope;
    let folder = dir.join("checkout");
    let m = machines.create(&request(), &folder).await.unwrap();
    assert!(m.expires_at > now().unwrap());
    assert_eq!(m.instance_id, "8001");
    assert_eq!(m.original_instance_id.as_deref(), Some("8001"));
    let line = format!(
        "TAUMINUS_DO_HOST_KEY_V1 {TEAM} {} {} {KEY}",
        m.instance_id, m.client_token
    );
    assert_edited_expiry_blocks_the_pin(dir, &machines, &scope, &m, &line).await;
    assert_refused_pins_write_nothing(dir, &machines, &m, &line).await;
    assert_confirmed_pin_is_strict(&machines, &m, &line).await;
    assert_cleanup_needs_no_ssh(dir, &machines, &scope, &m, &folder).await;
}

// Mutable expiry tags cannot extend the deadline approved on this desktop.
async fn assert_edited_expiry_blocks_the_pin(
    dir: &Path,
    machines: &Machines,
    scope: &CloudMachineScope,
    m: &CloudMachineView,
    line: &str,
) {
    let path = dir.join("droplets.json");
    let saved = std::fs::read_to_string(&path).unwrap();
    let later = saved.replace(
        &format!("tauminus-expires:{}", m.expires_at),
        &format!("tauminus-expires:{}", m.expires_at + 3600),
    );
    assert_ne!(later, saved);
    std::fs::write(&path, later).unwrap();
    let edited = machines.list(scope).await.unwrap().machines.pop().unwrap();
    assert!(edited.cleanup_reason.is_some());
    assert!(
        import_droplet_pin(machines, &edited, Some(line), async |_| panic!(
            "expiry differs"
        ))
        .await
        .is_err()
    );
    std::fs::write(&path, &saved).unwrap();
}

async fn assert_refused_pins_write_nothing(
    dir: &Path,
    machines: &Machines,
    m: &CloudMachineView,
    line: &str,
) {
    let yes = async |_: String| Ok(());
    let no = async |_: String| Err(CommandError::new(ErrorCode::Cancelled, "Cancelled"));
    for invalid in [
        None,
        Some(KEY),
        Some(&line.replace("8001", "8002")),
        Some(&line.replace("ssh-ed25519", "ssh-rsa")),
        Some(&line.replace(&m.client_token, "other")),
    ] {
        assert!(import_droplet_pin(machines, m, invalid, yes).await.is_err());
    }
    assert!(
        import_droplet_pin(machines, m, Some(line), no)
            .await
            .is_err()
    );
    assert!(!machines.directories.cli.join("pins").exists());
    let credential = dir.join("context-token");
    assert!(
        import_droplet_pin(machines, m, Some(line), async |_| {
            std::fs::write(&credential, "fixture-replaced").unwrap();
            Ok(())
        })
        .await
        .is_err()
    );
    assert!(!machines.directories.cli.join("pins").exists());
    std::fs::write(&credential, "fixture-approved").unwrap();
}

async fn assert_confirmed_pin_is_strict(machines: &Machines, m: &CloudMachineView, line: &str) {
    let yes = async |_: String| Ok(());
    let accepted = import_droplet_pin(machines, m, Some(line), async |question| {
        assert!(
            question.contains(TEAM)
                && question.contains("8001")
                && question.contains(&m.client_token)
        );
        Ok(())
    })
    .await
    .unwrap();
    let config = std::fs::read_to_string(accepted.config_path).unwrap();
    assert!(config.contains("StrictHostKeyChecking yes") && config.contains("192.0.2.8"));
    let changed = line.replace("AAAAIAAAAA", "AAAAIBAAAA");
    assert_ne!(line, changed);
    assert!(
        import_droplet_pin(machines, m, Some(&changed), yes)
            .await
            .is_err()
    );
}

async fn assert_cleanup_needs_no_ssh(
    dir: &Path,
    machines: &Machines,
    scope: &CloudMachineScope,
    m: &CloudMachineView,
    folder: &Path,
) {
    let yes = async |_: String| Ok(());
    let no = async |_: String| Err(CommandError::new(ErrorCode::Cancelled, "Cancelled"));
    let reopened = Machines::new(dir, machines.clis.clone());
    assert_eq!(reopened.list(scope).await.unwrap().machines.len(), 1);
    assert!(
        reopened
            .create(&ask("other-project"), folder)
            .await
            .is_err()
    );
    approved_termination(&reopened, m, no).await.unwrap_err();
    assert_eq!(reopened.list(scope).await.unwrap().machines.len(), 1);
    std::fs::write(dir.join("do-mode"), "deleting").unwrap();
    approved_termination(&reopened, m, yes).await.unwrap_err();
    assert!(
        reopened
            .create(&ask("other-project"), folder)
            .await
            .is_err()
    );
    std::fs::write(dir.join("do-mode"), "ok").unwrap();
    approved_termination(&reopened, m, yes).await.unwrap();
    assert_eq!(reopened.list(scope).await.unwrap().machines, []);
    assert!(reopened.create(&ask("other-project"), folder).await.is_ok());
}

#[tokio::test]
async fn digitalocean_keeps_an_ambiguous_create_reserved_after_restart() {
    use serde_json::json;
    let create_denied =
        "POST https://api.digitalocean.com/v2/droplets: 429 private-fixture-diagnostic";
    for (error, mode) in [
        (json!({"detail": create_denied}), "stderr-exit-two"),
        (json!({"detail": create_denied}), "stderr-signaled"),
        (
            json!({"detail": format!("{create_denied}\nlookup failed")}),
            "stderr-multiline",
        ),
        (
            json!({"detail": format!("{create_denied}\nretry later")}),
            "mixed-error",
        ),
        (
            json!({"status": 403, "detail": format!("{create_denied}\nretry later")}),
            "ok",
        ),
        (
            json!({"detail": format!("lookup failed\n{create_denied}")}),
            "ok",
        ),
        (
            json!({"detail": "POST https://api.digitalocean.com/v2/droplets: 429"}),
            "ok",
        ),
        (
            json!({"detail": "POST https://other.example/v2/droplets: 429 refused"}),
            "ok",
        ),
        (
            json!({"detail": "GET https://api.digitalocean.com/v2/droplets: 429 refused"}),
            "ok",
        ),
        (
            json!({"detail": "POST https://api.digitalocean.com/v2/droplets/8001: 429 refused"}),
            "ok",
        ),
        (
            json!({"status": 503, "detail": "POST https://api.digitalocean.com/v2/droplets: 503 provider unavailable"}),
            "ok",
        ),
        (
            json!({"status": 429, "detail": "GET https://api.digitalocean.com/v2/droplets/8001: 429 API rate limit exceeded"}),
            "ok",
        ),
        (
            json!({"status": 429, "detail": "API rate limit exceeded"}),
            "ok",
        ),
        (
            json!({"status": 429, "detail": create_denied}),
            "unexpected-exit",
        ),
        (json!({"status": 422, "detail": create_denied}), "ok"),
        (
            json!({"status": 429, "detail": create_denied}),
            "mixed-error",
        ),
        (json!({"status": null, "detail": create_denied}), "ok"),
        (json!({"status": "429", "detail": create_denied}), "ok"),
        (
            json!({"detail": "POST https://api.digitalocean.com/v2/droplets: 503 unavailable"}),
            "ok",
        ),
        (json!({"detail": "API rate limit exceeded"}), "ok"),
        (json!({"detail": create_denied}), "mixed-error"),
        (json!({"detail": create_denied}), "unexpected-exit"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let machines = fixture(dir);
        let folder = dir.join("checkout");
        let response = dir.join("create-error.json");
        std::fs::write(dir.join("do-mode"), mode).unwrap();
        std::fs::write(&response, json!({"errors": [error]}).to_string()).unwrap();
        let failure = machines.create(&request(), &folder).await.unwrap_err();
        let ledger =
            std::fs::read_to_string(machines.directories.cli.join("reservations.json")).unwrap();
        for value in [&failure.message, &ledger] {
            assert!(!value.contains("private-fixture-diagnostic"));
            assert!(!value.contains("fixture-approved"));
        }
        let saved: serde_json::Value = serde_json::from_str(&ledger).unwrap();
        assert_eq!(saved["reservations"].as_array().unwrap().len(), 1, "{mode}");
        let reopened = Machines::new(dir, machines.clis.clone());
        std::fs::remove_file(response).unwrap();
        assert!(reopened.create(&request(), &folder).await.is_err());
        assert!(!dir.join("droplet-creates").exists());
        assert_eq!(
            std::fs::read_to_string(dir.join("droplet-attempts"))
                .unwrap()
                .lines()
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn digitalocean_rejects_wrong_team_and_preserves_the_slot_after_a_lost_ack() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let machines = fixture(dir);
    let folder = dir.join("checkout");
    std::fs::create_dir(&folder).unwrap();
    let wrong = dir.join("context-token");
    std::fs::write(&wrong, "fixture-replaced").unwrap();
    assert!(
        machines
            .create(&request(), &folder)
            .await
            .unwrap_err()
            .message
            .contains("team")
    );
    assert!(!dir.join("droplet-creates").exists());
    std::fs::write(wrong, "fixture-approved").unwrap();
    std::fs::write(dir.join("do-mode"), "lost").unwrap();
    assert!(machines.create(&request(), &folder).await.is_err());
    let reopened = Machines::new(dir, machines.clis.clone());
    let found = reopened.create(&request(), &folder).await.unwrap();
    assert!(found.cleanup_reason.is_some());
    assert_eq!(
        std::fs::read_to_string(dir.join("droplet-creates"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert!(
        reopened
            .create(&ask("other-project"), &folder)
            .await
            .is_err()
    );
    let line = format!(
        "TAUMINUS_DO_HOST_KEY_V1 {TEAM} {} {} {KEY}",
        found.instance_id, found.client_token
    );
    assert!(
        import_droplet_pin(&reopened, &found, Some(&line), async |_| panic!(
            "unconfirmed launch"
        ))
        .await
        .is_err()
    );
    let path = dir.join("droplets.json");
    let saved = std::fs::read(&path).unwrap();
    std::fs::write(&path, "[]").unwrap();
    // Even after seeing a matching inventory row and waiting past the grace period,
    // absence cannot settle a create for which DigitalOcean never returned an ID.
    let mut book = Book::open(&reopened.directories.cli).unwrap();
    let directory = Checkout::fixture(&folder).persistent_directory().unwrap();
    assert!(
        book.check_other_provider(&reopened.clis, Some(&directory), u32::MAX)
            .await
            .is_err()
    );
    drop(book);
    // Only this checkout and one quota slot stay occupied.
    std::fs::write(dir.join("do-mode"), "ok").unwrap();
    let mut sibling = request();
    sibling.worktree = "sibling".into();
    let other = reopened
        .create(&sibling, &dir.join("sibling"))
        .await
        .unwrap();
    approved_termination(&reopened, &other, async |_| Ok(()))
        .await
        .unwrap();
    std::fs::write(&path, &saved).unwrap();
    approved_termination(&reopened, &found, async |question| {
        assert!(question.contains("no original create receipt"));
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn digitalocean_create_keeps_verified_token_even_if_the_context_changes_before_dispatch() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let machines = fixture(dir);
    std::fs::write(dir.join("do-mode"), "switch").unwrap();
    let r = DropletLaunch {
        scope: DropletScope {
            team: TEAM.into(),
            context: "review".into(),
            region: "nyc3".into(),
        },
        size: "s-1vcpu-1gb".into(),
        ssh_key_id: "77".into(),
        worktree: "task-a".into(),
        client_token: "0".repeat(32),
        expires_at: 1_900_000_000,
    };
    machines
        .clis
        .create_droplet(&r, async { Ok(()) })
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("context-token")).unwrap(),
        "fixture-replaced"
    );
    assert!(
        machines
            .clis
            .create_droplet(&r, async { Ok(()) })
            .await
            .is_err()
    );
}

#[tokio::test]
async fn doctl_can_omit_empty_tags_on_an_unrelated_gpu() {
    use serde_json::json;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let desktop = fixture(dir);
    let ask = request();
    // The JSON object emitted by doctl 2.16.0 for an untagged GPU in the loopback fixture.
    let gpu = json!({
        "id": 8001, "name": "renamed", "region": {"slug": "nyc3"},
        "size_slug": "gpu-fixture", "status": "off", "volume_ids": null
    });
    let write_rows = |rows: serde_json::Value| {
        std::fs::write(dir.join("droplets.json"), rows.to_string()).unwrap();
    };
    let checkout = dir.join("checkout");
    for (field, value) in [
        ("id", json!(0)),
        ("name", json!("")),
        ("name", json!(" ")),
        ("region", json!({})),
        ("region", json!({"slug": "New York"})),
        ("tags", json!(null)),
        ("tags", json!("broken")),
        ("tags", json!([7])),
    ] {
        let mut malformed = gpu.clone();
        malformed["id"] = 8000.into();
        malformed[field] = value;
        write_rows(json!([malformed, gpu]));
        assert!(
            desktop.list(&ask.scope).await.unwrap().incomplete,
            "unexpectedly accepted malformed {field}"
        );
        assert!(
            desktop.create(&ask, &checkout).await.is_err(),
            "dispatched for malformed {field}"
        );
    }
    let mut missing_id = gpu.clone();
    missing_id.as_object_mut().unwrap().remove("id");
    missing_id["tags"] = json!([]);
    write_rows(json!([missing_id]));
    assert!(desktop.create(&ask, &checkout).await.is_err());
    write_rows(json!([gpu]));
    std::fs::write(dir.join("do-mode"), "gpu-list-failed").unwrap();
    assert!(desktop.create(&ask, &checkout).await.is_err());
    assert!(!dir.join("droplet-attempts").exists());

    for tags in [None, Some(json!([]))] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let desktop = fixture(dir);
        let path = dir.join("droplets.json");
        let mut unrelated = gpu.clone();
        if let Some(tags) = tags {
            unrelated["tags"] = tags;
        }
        std::fs::write(&path, json!([unrelated]).to_string()).unwrap();
        let inventory = desktop.list(&ask.scope).await.unwrap();
        assert!(!inventory.incomplete && inventory.machines.is_empty());
        let receipt = desktop.create(&ask, &dir.join("checkout")).await.unwrap();
        assert_eq!(receipt.instance_id, "8002");
        let expected = format!("tauminus-{}\n", receipt.client_token);
        for log in ["droplet-creates", "droplet-attempts"] {
            assert_eq!(std::fs::read_to_string(dir.join(log)).unwrap(), expected);
        }
        assert!(!dir.join("droplet-gets").exists() && !dir.join("droplet-deletes").exists());
        let rows: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], unrelated);
    }
}

#[tokio::test]
async fn untagged_gpu_remains_visible_after_restart_until_complete_team_inventory_confirms_absence()
{
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let folder = dir.join("checkout");
    let machines = fixture(dir);
    let scope = request().scope;
    let target = machines.create(&request(), &folder).await.unwrap();
    let path = dir.join("droplets.json");
    let mut rows: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    rows[0]["gpu"] = true.into();
    rows[0]["status"] = "off".into();
    std::fs::write(&path, rows.to_string()).unwrap();
    let reopened = Machines::new(dir, machines.clis.clone());
    let tagged = reopened.list(&scope).await.unwrap();
    assert!(!tagged.incomplete);
    assert_eq!(tagged.machines, std::slice::from_ref(&target));
    rows[0].as_object_mut().unwrap().remove("tags");
    rows[0]["name"] = "renamed".into();
    std::fs::write(&path, rows.to_string()).unwrap();
    for mode in ["ok", "gpu-list-failed"] {
        std::fs::write(dir.join("do-mode"), mode).unwrap();
        Machines::expire_droplets(&reopened.directories.cli, &reopened.clis, u32::MAX).await;
        let inventory = reopened.list(&scope).await.unwrap();
        assert!(inventory.incomplete);
        let [manual] = inventory.machines.as_slice() else {
            panic!("expected original receipt")
        };
        assert_eq!(
            (&manual.scope, &manual.instance_id),
            (&target.scope, &target.instance_id)
        );
        assert!(
            manual.local_receipt_only
                && manual.cleanup_reason.is_some()
                && manual.address.is_none()
        );
        assert!(
            approved_termination(&reopened, manual, async |_| panic!("unverified ID"))
                .await
                .is_err()
        );
        assert!(
            import_droplet_pin(&reopened, manual, None, async |_| panic!("unverified ID"))
                .await
                .is_err()
        );
        assert!(reopened.create(&ask("other"), &folder).await.is_err());
        assert!(!dir.join("droplet-deletes").exists());
    }
    std::fs::write(&path, "[]").unwrap();
    Machines::expire_droplets(&reopened.directories.cli, &reopened.clis, u32::MAX).await;
    assert_eq!(
        Book::open(&reopened.directories.cli)
            .unwrap()
            .expired_droplets(u32::MAX)
            .len(),
        1
    );
    std::fs::write(dir.join("do-mode"), "ok").unwrap();
    Machines::expire_droplets(&reopened.directories.cli, &reopened.clis, u32::MAX).await;
    assert_eq!(reopened.list(&scope).await.unwrap().machines, []);
    reopened.create(&ask("other"), &folder).await.unwrap();
    assert!(!dir.join("droplet-deletes").exists());
}

async fn start_droplet_receiver(dir: &Path, mode: &str, ledger: &Path) -> tokio::process::Child {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let script = dir.join("droplet_receiver.py");
    std::fs::write(&script, include_str!("droplet_receiver.py")).unwrap();
    let mut receiver = tokio::process::Command::new("python3")
        .arg(script)
        .arg(mode)
        .arg(ledger)
        .current_dir(dir)
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut output = BufReader::new(receiver.stdout.take().unwrap()).lines();
    let port = tokio::time::timeout(std::time::Duration::from_secs(10), output.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .parse::<u16>()
        .unwrap();
    std::fs::write(dir.join("receiver-port"), port.to_string()).unwrap();
    receiver
}

#[tokio::test]
async fn denied_droplet_create_releases_only_a_verified_refusal_after_restart() {
    check_create_after_restart(&[
        ("rate-limited", true),
        ("rate-limited-json", true),
        ("rate-limited-detail-only", true),
        ("bodyless-post", true),
        ("forbidden-json", true),
        ("followup-denied", false),
        ("followup-denied-json", false),
        ("followup-detail-only", false),
        ("bodyless-followup", false),
    ])
    .await;
}

#[tokio::test]
async fn multiline_droplet_refusals_reconcile_only_the_matching_post_after_restart() {
    check_create_after_restart(&[
        ("loopback-detail", true),
        ("loopback-status", true),
        ("loopback-followup", false),
    ])
    .await;
}

async fn check_create_after_restart(cases: &[(&str, bool)]) {
    for &(mode, refused) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let folder = dir.join("checkout");
        let service = fixture(dir);
        std::fs::write(dir.join("do-mode"), mode).unwrap();
        let ledger = service.directories.cli.join("reservations.json");
        let receiver = if mode.starts_with("loopback-") {
            Some(start_droplet_receiver(dir, mode, &ledger).await)
        } else {
            None
        };
        let error = service.create(&request(), &folder).await.unwrap_err();
        let persisted = std::fs::read_to_string(&ledger).unwrap();
        for private in [
            "private-fixture-diagnostic",
            "fixture-approved",
            "5ec05149-b85f-48f7-8a01-0b12b56f47e3",
        ] {
            assert!(!error.message.contains(private));
            assert!(!persisted.contains(private));
        }
        let saved: serde_json::Value = serde_json::from_str(&persisted).unwrap();
        assert_eq!(
            saved["reservations"].as_array().unwrap().len(),
            usize::from(!refused),
            "{mode}"
        );
        assert_eq!(dir.join("droplet-creates").exists(), !refused);

        std::fs::write(dir.join("do-mode"), "ok").unwrap();
        let restarted = Machines::new(dir, service.clis.clone());
        let result = restarted.create(&request(), &folder).await.unwrap();
        let retry = restarted.create(&request(), &folder).await.unwrap();
        assert_eq!(result.instance_id, "8001", "{mode}");
        assert_eq!(result.instance_id, retry.instance_id);
        assert_eq!(result.client_token, retry.client_token);
        assert_eq!(result.original_instance_id.is_some(), refused);
        if let Some(mut receiver) = receiver {
            receiver.kill().await.unwrap();
            let events: Vec<serde_json::Value> =
                std::fs::read_to_string(dir.join("receiver-events"))
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
            let name = format!("tauminus-{}", result.client_token);
            let accepted = serde_json::json!(["POST", "/v2/droplets", 202, name]);
            assert_eq!(events.len(), 2, "{mode}");
            if refused {
                assert_eq!(events[0][0], "POST");
                assert_eq!(events[0][1], "/v2/droplets");
                assert_eq!(events[0][2], 429);
                assert_ne!(events[0][3], name);
                assert_eq!(events[1], accepted);
            } else {
                assert_eq!(events[0], accepted);
                assert_eq!(
                    events[1],
                    serde_json::json!(["GET", "/v2/droplets/8001", 429, null])
                );
            }
        }
        assert_eq!(
            std::fs::read_to_string(dir.join("droplet-attempts"))
                .unwrap()
                .lines()
                .count(),
            if refused { 2 } else { 1 }
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("droplet-creates"))
                .unwrap()
                .lines()
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn failed_manual_delete_keeps_original_droplet_eligible_for_expiry() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let service = fixture(dir);
    let row = service
        .create(&request(), &dir.join("checkout"))
        .await
        .unwrap();
    let credential = dir.join("context-token");
    assert!(
        approved_termination(&service, &row, async |question| {
            assert!(question.contains(TEAM) && question.contains("8001"));
            std::fs::write(&credential, "fixture-replaced").unwrap();
            Ok(())
        })
        .await
        .is_err()
    );
    assert!(!dir.join("droplet-deletes").exists());
    let restarted = Machines::new(dir, service.clis.clone());
    std::fs::write(&credential, "fixture-approved").unwrap();
    Machines::expire_droplets(&restarted.directories.cli, &restarted.clis, 0).await;
    assert!(!dir.join("droplet-deletes").exists());
    let path = dir.join("droplets.json");
    let mut rows: Vec<serde_json::Value> =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut replacement = rows[0].clone();
    replacement["id"] = 8002.into();
    replacement["name"] = "replacement".into();
    replacement["tags"] = serde_json::json!([]);
    rows.push(replacement.clone());
    std::fs::write(&path, serde_json::to_vec(&rows).unwrap()).unwrap();
    Machines::expire_droplets(&restarted.directories.cli, &restarted.clis, row.expires_at).await;
    assert_eq!(
        std::fs::read_to_string(dir.join("droplet-deletes")).unwrap(),
        "8001\n"
    );
    assert_eq!(
        serde_json::from_slice::<Vec<serde_json::Value>>(&std::fs::read(&path).unwrap()).unwrap(),
        [replacement]
    );
    assert_eq!(
        Book::open(&restarted.directories.cli)
            .unwrap()
            .expired_droplets(u32::MAX),
        []
    );
}

#[tokio::test]
async fn confirmed_manual_cleanup_of_lost_create_survives_a_lost_deletion_proof() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let folder = dir.join("checkout");
    let machines = fixture(dir);
    std::fs::write(dir.join("do-mode"), "lost").unwrap();
    assert!(machines.create(&request(), &folder).await.is_err());
    let receipt = machines
        .list(&request().scope)
        .await
        .unwrap()
        .machines
        .pop()
        .unwrap();
    let path = dir.join("droplets.json");
    let mut replacement: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    std::fs::write(dir.join("do-mode"), "lost-delete-proof").unwrap();
    assert!(
        approved_termination(&machines, &receipt, async |question| {
            assert!(
                question.contains(TEAM)
                    && question.contains("8001")
                    && question.contains("no original create receipt")
            );
            Ok(())
        })
        .await
        .is_err()
    );
    let reopened = Machines::new(dir, machines.clis.clone());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "[]");
    Machines::expire_droplets(&reopened.directories.cli, &reopened.clis, u32::MAX).await;
    let pending = reopened.list(&receipt.scope).await.unwrap();
    assert!(pending.incomplete && pending.machines[0].local_receipt_only);
    assert!(reopened.create(&ask("other"), &folder).await.is_err());
    replacement[0]["id"] = 8002.into();
    std::fs::write(&path, replacement.to_string()).unwrap();
    std::fs::write(dir.join("do-mode"), "ok").unwrap();
    Machines::expire_droplets(&reopened.directories.cli, &reopened.clis, u32::MAX).await;
    assert_eq!(
        Book::open(&reopened.directories.cli)
            .unwrap()
            .manual_droplet_cleanups(u32::MAX)
            .len(),
        1
    );
    assert!(reopened.create(&ask("other"), &folder).await.is_err());
    replacement[0]["name"] = "unrelated".into();
    replacement[0]["tags"] = serde_json::json!([]);
    std::fs::write(&path, replacement.to_string()).unwrap();
    Machines::expire_droplets(&reopened.directories.cli, &reopened.clis, u32::MAX).await;
    reopened.create(&ask("other"), &folder).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        replacement.to_string()
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("droplet-deletes")).unwrap(),
        "8001\n"
    );
}

#[tokio::test]
async fn digitalocean_expiry_finishes_a_previously_accepted_deletion_after_restart() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let folder = dir.join("checkout");
    let machines = fixture(dir);
    let original = machines.create(&request(), &folder).await.unwrap();
    std::fs::write(dir.join("do-mode"), "deleting").unwrap();
    Machines::expire_droplets(&machines.directories.cli, &machines.clis, u32::MAX).await;
    assert_eq!(
        machines
            .list(&request().scope)
            .await
            .unwrap()
            .machines
            .len(),
        1
    );

    // The provider finishes the accepted deletion while the desktop is closed.
    std::fs::write(dir.join("droplets.json"), "[]").unwrap();
    std::fs::write(dir.join("do-mode"), "ok").unwrap();
    let reopened = Machines::new(dir, machines.clis.clone());
    std::fs::write(dir.join("context-token"), "fixture-replaced").unwrap();
    Machines::expire_droplets(&reopened.directories.cli, &reopened.clis, u32::MAX).await;
    assert_eq!(
        Book::open(&reopened.directories.cli)
            .unwrap()
            .expired_droplets(u32::MAX)
            .len(),
        1
    );
    std::fs::write(dir.join("context-token"), "fixture-approved").unwrap();
    Machines::expire_droplets(&reopened.directories.cli, &reopened.clis, u32::MAX).await;
    assert_eq!(
        Book::open(&reopened.directories.cli)
            .unwrap()
            .expired_droplets(u32::MAX)
            .len(),
        0
    );
    let next = reopened.create(&request(), &folder).await.unwrap();
    assert_ne!(original.client_token, next.client_token);
    assert_eq!(
        std::fs::read_to_string(dir.join("droplet-creates"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}

#[tokio::test]
async fn digitalocean_shares_ec2_checkouts_and_deletes_only_verified_expired_droplets() {
    let tmp = tempfile::tempdir().unwrap();
    let directory = tmp.path();
    let service = fixture(directory);
    let shared = directory.join("same");
    service.create(&ask("ec2-project"), &shared).await.unwrap();
    assert!(service.create(&request(), &shared).await.is_err());
    assert!(!directory.join("droplet-creates").exists());

    let mut rows = Vec::new();
    for index in 0..4 {
        let mut r = request();
        r.worktree = format!("do-{index}");
        rows.push(
            service
                .create(&r, &directory.join(&r.worktree))
                .await
                .unwrap(),
        );
    }
    let restarted = Machines::new(directory, service.clis.clone());
    assert!(
        restarted
            .create(&request(), &directory.join("fifth"))
            .await
            .is_err()
    );
    let scope = request().scope;
    Machines::expire_droplets(&restarted.directories.cli, &restarted.clis, 0).await;
    assert_eq!(restarted.list(&scope).await.unwrap().machines.len(), 4);
    // A changed launch token and a different team must both survive an expiry pass.
    let path = directory.join("droplets.json");
    let mut data: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    data[0]["name"] = "different-launch".into();
    std::fs::write(&path, serde_json::to_vec(&data).unwrap()).unwrap();
    std::fs::write(directory.join("context-token"), "fixture-replaced").unwrap();
    Machines::expire_droplets(&restarted.directories.cli, &restarted.clis, u32::MAX).await;
    assert_eq!(
        std::fs::read(&path).unwrap(),
        serde_json::to_vec(&data).unwrap()
    );
    std::fs::write(directory.join("context-token"), "fixture-approved").unwrap();
    Machines::expire_droplets(&restarted.directories.cli, &restarted.clis, u32::MAX).await;
    let remaining: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(remaining.as_array().unwrap().len(), 1);
    assert_eq!(
        remaining[0]["id"].as_u64().unwrap().to_string(),
        rows[0].instance_id
    );
}
