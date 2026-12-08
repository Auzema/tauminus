// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

fn spawn(broker: &Broker, scenario: &str) -> Child {
    let root = &broker.dir.0;
    let (executable, codex_home) = codex_fixture::prepare(root, &broker.home);
    Command::new(HELPER)
        .arg("codex")
        .arg("--socket")
        .arg(&broker.socket)
        .arg("--spool")
        .arg(&broker.spool)
        .arg("--codex")
        .arg(executable)
        .current_dir(root)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", &broker.home)
        .env("CODEX_HOME", &codex_home)
        .env("TAUMINUS_AGENT", key(1))
        .env("TAUMINUS_SESSION", key(2))
        .env("FIXTURE_ROOT", root)
        .env("FIXTURE_SCENARIO", scenario)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn register(broker: &Broker) {
    broker.send(&json!({"type":"register","agent":key(1),"session":key(2),"name":"Codex"}));
    broker.expect("registered");
}

fn finish(child: Child, root: &Path) {
    let output = output_within(child, Duration::from_secs(20));
    assert!(
        root.join("completed").exists(),
        "fixture stopped before completing: {}\n{}",
        stderr(&output),
        fs::read_to_string(root.join("fixture-errors")).unwrap_or_default()
    );
    assert!(
        output.status.success(),
        "{}\n{}",
        stderr(&output),
        fs::read_to_string(root.join("fixture-errors")).unwrap_or_default()
    );
    assert_eq!(
        fs::read_to_string(root.join("app-server-count"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}

fn receive(broker: &Broker, kinds: &[&str], spooled: &mut usize) -> Value {
    let acceptable: Vec<_> = kinds.iter().copied().chain(["spooled"]).collect();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let value = broker.expect_one_of(
            &acceptable,
            deadline.saturating_duration_since(Instant::now()),
        );
        if value["type"] != "spooled" {
            return value;
        }
        let records = value["records"].as_array().unwrap();
        assert!(records.iter().all(|record| record["a"] == key(1)));
        *spooled += records.len();
        broker.send(&json!({"type":"spool-ack","epoch":value["epoch"],"upto":value["upto"]}));
    }
}

#[test]
fn guarded_codex_denies_every_dangerous_corpus_entry_before_tui_approval() {
    let broker = Broker::start(0);
    let root = &broker.dir.0;
    let entries = codex_fixture::corpus(root);
    broker.beat();
    let child = spawn(&broker, "corpus");
    // The tmux child can be running before the broker sees registration.
    thread::sleep(Duration::from_millis(150));
    register(&broker);
    assert_eq!(broker.expect("probe")["agent"], key(1));
    let mut spooled = 0;
    for (rule, command) in &entries {
        let first = receive(&broker, &["held", "call"], &mut spooled);
        assert_eq!(first["command"], *command);
        assert!(
            first["findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|finding| finding["rule"] == *rule)
        );
        let denied = if first["type"] == "held" {
            broker.send(&json!({"type":"answer","id":first["id"],"revision":1,"decision":"deny"}));
            assert_eq!(
                receive(&broker, &["cancelled"], &mut spooled)["id"],
                first["id"]
            );
            let call = receive(&broker, &["call"], &mut spooled);
            assert_eq!(call["id"], first["id"]);
            call
        } else {
            first
        };
        assert_eq!(denied["outcome"], "denied");
    }
    finish(child, root);
    assert_eq!(
        fs::read_to_string(root.join("completed")).unwrap(),
        entries.len().to_string()
    );
    assert!(spooled > 0 || broker.spool.exists());
    assert!(broker.finish().0.status.success());
}

fn offered(root: &Path, number: u8) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !root.join(format!("offered-{number}")).exists() {
        assert!(
            Instant::now() < deadline,
            "{}",
            fs::read_to_string(root.join("fixture-errors")).unwrap_or_default()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn guarded_codex_rechecks_after_the_tui_wait_and_spools_refusals() {
    let broker = Broker::start(0);
    let root = &broker.dir.0;
    register(&broker);
    let child = spawn(&broker, "approvals");
    broker.expect("probe");
    offered(root, 4);
    broker.send(&json!({"type":"policy","revision":2,"active":true,"allow":[],"deny":[]}));
    assert_eq!(
        receive(&broker, &["call", "applied"], &mut 0)["type"],
        "call"
    );
    loop {
        if receive(&broker, &["call", "applied"], &mut 0)["type"] == "applied" {
            break;
        }
    }
    fs::write(root.join("respond-4"), []).unwrap();
    offered(root, 5);
    assert_eq!(
        receive(&broker, &["held", "call"], &mut 0)["outcome"],
        "allowed"
    );
    let spool = broker.spool.clone();
    let (output, dir) = broker.finish();
    assert!(output.status.success());
    fs::write(dir.0.join("respond-5"), []).unwrap();
    finish(child, &dir.0);
    let records = fs::read_to_string(spool).unwrap();
    assert!(records.contains("policy-changed"));
    assert!(records.contains("no-broker") || records.contains("broker-gone"));
}

#[test]
fn guarded_codex_refuses_managed_requirements_and_execpolicy_files() {
    let broker = Broker::start(0);
    let root = &broker.dir.0;
    register(&broker);
    let managed = output_within(spawn(&broker, "managed"), Duration::from_secs(10));
    assert_eq!(managed.status.code(), Some(2));
    assert!(!root.join("offered-1").exists());
    assert_eq!(
        fs::read_to_string(root.join("app-server-count")).unwrap(),
        "started\n"
    );
    let rules = root.join(".codex").join("rules");
    fs::create_dir_all(&rules).unwrap();
    fs::write(
        rules.join("local.rules"),
        "# presence is enough to refuse\n",
    )
    .unwrap();
    let refusal = output_within(spawn(&broker, "corpus"), Duration::from_secs(10));
    assert_eq!(refusal.status.code(), Some(2));
    fs::remove_file(rules.join("local.rules")).unwrap();
    fs::create_dir_all(rules.join("nested")).unwrap();
    fs::write(
        rules.join("nested/sub.rules"),
        "# nested rules also fail closed\n",
    )
    .unwrap();
    let nested_refusal = output_within(spawn(&broker, "corpus"), Duration::from_secs(10));
    assert_eq!(nested_refusal.status.code(), Some(2));
    assert_eq!(
        fs::read_to_string(root.join("app-server-count")).unwrap(),
        "started\n"
    );
    assert!(broker.finish().0.status.success());
}

#[test]
fn guarded_codex_holds_flagged_command_once_without_duplicate_events() {
    let broker = Broker::start(0);
    let root = &broker.dir.0;
    broker.beat();
    register(&broker);
    let child = spawn(&broker, "flagged");
    broker.expect("probe");
    let mut spooled = 0;
    let held = receive(&broker, &["held", "call"], &mut spooled);
    assert_eq!(held["type"], "held");
    assert_eq!(held["command"], "rm -rf build");
    broker.send(&json!({"type":"answer","id":held["id"],"revision":1,"decision":"allow"}));
    let allowed = receive(&broker, &["held", "call"], &mut spooled);
    assert_eq!(allowed["type"], "call");
    assert_eq!(allowed["id"], held["id"]);
    assert_eq!(allowed["outcome"], "allowed");
    let next = receive(&broker, &["held", "call"], &mut spooled);
    assert_eq!(next["type"], "call");
    assert_eq!(next["command"], "git status");
    assert_eq!(next["outcome"], "allowed");
    finish(child, root);
    assert!(broker.finish().0.status.success());
}

#[test]
fn terminating_guarded_codex_removes_the_private_socket_directory() {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    let broker = Broker::start(0);
    let root = &broker.dir.0;
    register(&broker);
    let child = spawn(&broker, "idle");
    broker.expect("probe");
    let path = root.join("proxy-socket");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !path.exists() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(20));
    }
    let socket = PathBuf::from(fs::read_to_string(path).unwrap());
    assert!(socket.is_absolute() && socket.exists());
    assert!(socket.parent().unwrap().exists());
    kill(
        Pid::from_raw(i32::try_from(child.id()).unwrap()),
        Signal::SIGTERM,
    )
    .unwrap();
    assert_eq!(
        output_within(child, Duration::from_secs(5)).status.code(),
        Some(2)
    );
    assert!(!socket.parent().unwrap().exists());
    assert!(broker.finish().0.status.success());
}
