// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

mod note_batches;
mod raw;
mod raw_notes;

use super::*;
use crate::ipc_tests::Scratch;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::mpsc::Receiver;

struct Handoff<'a> {
    scenario: &'a str,
    app: tauri::App<tauri::test::MockRuntime>,
    scratch: Scratch,
    folder: PathBuf,
    executable: PathBuf,
    project: Value,
    allow: Arc<AtomicBool>,
    raw_output: Receiver<Vec<u8>>,
    events: Receiver<Value>,
}

pub(super) fn run(scenario: &str) {
    let fixture = Handoff::new(scenario);
    if scenario == "cold-read" {
        fixture.check_cold_resume();
        return;
    }
    let raw = fixture.open_plain();
    let old = &raw["key"];
    fixture.acknowledge(&raw["session"], "ready");
    if matches!(scenario, "replay-stop" | "conflicting-replay") {
        fixture.allow.store(true, Ordering::SeqCst);
        if scenario == "conflicting-replay" {
            assert!(fixture.open(old).is_err());
            fixture.acknowledge(&raw["session"], "raw remains writable");
            call(&fixture.app, "session_close", json!({"id":raw["session"]})).unwrap();
        } else {
            let chat = fixture.open(old).unwrap();
            assert_eq!(chat["conversation"], raw["conversation"]);
            fixture
                .send(old, &chat["generation"], "after replay")
                .unwrap();
            fixture.assistant_for(&chat["generation"]);
            call(
                &fixture.app,
                "agent_chat_close",
                json!({"key":old,"generation":chat["generation"]}),
            )
            .unwrap();
        }
        return;
    }
    if !fixture.check_eligibility(&raw) {
        return;
    }
    let transcript = fixture.check_evidence(&raw);
    if scenario.starts_with("large-history") || scenario == "cold-seed" {
        // Seed the baseline before Raw's next ordinary turn and the verified handoff.
        // A saved assistant attachment keeps every fixture row valid JSONL.
        Handoff::seed_large_history(&transcript);
    }
    fixture.acknowledge(&raw["session"], "Xin ch\u{00e0}o Vi\u{1ec7}t Nam");
    let opened = fixture.open(old).unwrap();
    assert_eq!(opened["conversation"], raw["conversation"]);
    let first = &opened["generation"];
    if matches!(
        scenario,
        "multiline-raw"
            | "idle-empty-enter"
            | "idle-feff-enter"
            | "idle-ctrl-u"
            | "idle-ctrl-u-paste"
            | "idle-ctrl-u-exact"
            | "idle-ctrl-u-wide"
            | "idle-ctrl-a"
            | "idle-ctrl-a-refused"
            | "idle-ctrl-u-at-limit"
            | "idle-ctrl-u-clipped"
            | "idle-ctrl-u-second-line"
            | "idle-ctrl-u-second-line-home"
    ) || scenario.starts_with("escaped-enter")
    {
        fixture.check_multiline_turn(old, first);
        return;
    }
    if scenario == "cold-seed" {
        fixture.seed_cold_resume(old, first, &raw["conversation"], &transcript);
        // The next test process reopens this same application data and project.
        std::mem::forget(fixture.scratch);
        return;
    }
    if scenario == "raw-note-size" {
        fixture.check_raw_note_size(old, first);
        return;
    }
    if scenario.starts_with("overlap-") {
        fixture.check_overlapping_turns(old, first);
        return;
    }
    if matches!(
        scenario,
        "notes-pending-stop"
            | "notes-split-paste"
            | "wrapped-ctrl-u-overlap"
            | "wrapped-ctrl-e-overlap"
            | "wrapped-ctrl-e-utf8-overlap"
            | "wrapped-ctrl-a-e-utf8-overlap"
    ) {
        fixture.check_pending_note(old, first);
        return;
    }
    if matches!(scenario, "stale-preview" | "missing-stop") || scenario.starts_with("first-") {
        fixture.check_old_preview(old, first);
        return;
    }
    if scenario.starts_with("large-history") || scenario == "fresh-raw" {
        fixture.check_growing_history(old, first, &transcript);
        return;
    }
    fixture.check_round_trip(&raw, first, &transcript);
}

// The parent includes the child's stderr when a scenario fails.
fn witness(message: impl std::fmt::Display) {
    use std::io::Write as _;
    writeln!(std::io::stderr().lock(), "{message}").unwrap();
}

impl<'a> Handoff<'a> {
    fn check_round_trip(&self, raw: &Value, first: &Value, transcript: &Path) {
        let old = &raw["key"];
        self.replace_executable();
        self.check_chat_turns(old, first);
        let notes = self.interrupt_delivery(old, first);

        let replacement = self.resume_raw(old, first).unwrap();
        assert_eq!(replacement["conversation"], raw["conversation"]);
        wait_launches(&self.folder, 3);
        let new_key = &replacement["key"];
        self.acknowledge(&replacement["session"], "resumed ready");
        if let Some(original) = &notes {
            self.check_raw_receipt(&replacement, original);
        }
        let reopened = self.open(new_key).unwrap();
        assert_eq!(reopened["conversation"], raw["conversation"]);
        let second = &reopened["generation"];
        call(
            &self.app,
            "agent_chat_close",
            json!({"key":old,"generation":first}),
        )
        .unwrap();
        if let Some(original) = notes {
            self.retry_notes(new_key, second, &original);
            self.check_note_transcript(transcript, &raw["conversation"]);
            assert!(self.prepare_notes().is_null());
        }

        let resumed = self.resume_after_replay(new_key, second);
        wait_launches(&self.folder, 5);
        self.acknowledge(&resumed["session"], "again ready");
        let fresh = &resumed["key"];
        let opened = self.open(fresh).unwrap();
        let third = &opened["generation"];
        match self.scenario {
            "added" => {
                let channels = Self::channels();
                close_during_raw(&self.app, &self.folder, fresh, third, &channels);
            }
            "idle-close" => {
                self.check_idle_close(fresh, third);
                witness("Idle close refused the next send and kept six launches");
            }
            "oversize" => self.check_oversized_history(fresh, third, transcript),
            _ => {
                self.resume_before_replay(fresh, third);
                self.check_launch_history(&raw["conversation"]);
            }
        }
    }

    fn new(scenario: &'a str) -> Self {
        let allow = Arc::new(AtomicBool::new(false));
        let (stdout, raw_output) = std::sync::mpsc::channel();
        let (tx, rx) = std::sync::mpsc::channel();
        let builder = tauri::test::mock_builder()
            .manage(Arc::new(Approval(Arc::clone(&allow))) as Arc<dyn ChatTrust>)
            .channel_interceptor(move |_, id, _, body| {
                if id.0 == 12
                    && let tauri::ipc::InvokeResponseBody::Raw(bytes) = body
                {
                    let _ = stdout.send(bytes.clone());
                }
                if id.0 == 14
                    && let tauri::ipc::InvokeResponseBody::Json(text) = body
                {
                    tx.send(serde_json::from_str::<Value>(text).unwrap())
                        .unwrap();
                }
                true
            });
        if scenario == "cold-read" {
            let saved = raw_notes::snapshot();
            let folder = PathBuf::from(saved["folder"].as_str().unwrap());
            let root = folder.parent().unwrap();
            let (app, scratch) = crate::ipc_tests::app_with_builder_in(root, |_| {}, builder);
            return Self {
                scenario,
                app,
                scratch,
                executable: root.join("claude"),
                folder,
                project: saved["project"].clone(),
                allow,
                raw_output,
                events: rx,
            };
        }
        let mut root = PathBuf::new();
        let (app, scratch) = app_with_builder(
            "native-chat-handoff",
            |config| config.parent().unwrap().clone_into(&mut root),
            builder,
        );
        let folder = root.join("project");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("peer.py"), PEER).unwrap();
        fs::write(folder.join("record.py"), RECORD).unwrap();
        let original = fixture(&root);
        let executable = root.join("claude");
        std::os::unix::fs::symlink(&original, &executable).unwrap();
        let added = call(
            &app,
            "project_add",
            json!({"input":{"host":null,"path":folder,"name":"Chat"}}),
        )
        .unwrap();
        register_fixture_cli(&app, &executable);
        Self {
            scenario,
            app,
            scratch,
            folder,
            executable,
            project: added["added"]["id"].clone(),
            allow,
            raw_output,
            events: rx,
        }
    }

    fn channels() -> Value {
        json!({"size":{"cols":80,"rows":24},"onOutput":"__CHANNEL__:12","onExit":"__CHANNEL__:13"})
    }

    fn open_plain(&self) -> Value {
        const ORIGIN: &str = "aa123456-bbbb-4ccc-8ddd-eeeeeeeeeee1";
        let mut start = Self::channels();
        start["request"] = json!({"hostId":null,"cli":"claude-code","projectId":self.project,"folder":self.folder,"args":[]});
        if self.scenario == "cold-read" {
            start["request"]["args"] = json!(["--resume", raw_notes::snapshot()["id"]]);
        } else if self.scenario == "resume" {
            start["request"]["args"] = json!(["--resume", ORIGIN]);
        }
        call(&self.app, "agent_open_plain", start).unwrap()
    }

    fn acknowledge(&self, session: &Value, msg: &str) {
        call(
            &self.app,
            "session_write",
            json!({"id":session,"data":format!("{msg}\r")}),
        )
        .unwrap();
        self.wait_for_ack(msg);
    }

    fn wait_for_ack(&self, msg: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let mut output = Vec::new();
        while !String::from_utf8_lossy(&output).contains(&format!("RAW-ACK:{msg}")) {
            output.extend(
                self.raw_output
                    .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                    .unwrap_or_else(|error| {
                        panic!(
                            "original raw child must acknowledge {msg:?} in {}: {error}",
                            self.scenario
                        )
                    }),
            );
        }
    }

    fn open(&self, key: &Value) -> Result<Value, Value> {
        call(
            &self.app,
            "agent_chat_open",
            json!({"key":key,"onEvent":"__CHANNEL__:14"}),
        )
    }

    fn send(&self, key: &Value, generation: &Value, text: &str) -> Result<Value, Value> {
        call(
            &self.app,
            "agent_chat_send",
            json!({"key":key,"generation":generation,"text":text}),
        )
    }

    fn resume_raw(&self, key: &Value, generation: &Value) -> Result<Value, Value> {
        let mut back = Self::channels();
        if self.scenario.starts_with("idle-ctrl-u")
            || matches!(
                self.scenario,
                "wrapped-ctrl-u-overlap"
                    | "wrapped-ctrl-e-overlap"
                    | "wrapped-ctrl-e-utf8-overlap"
                    | "wrapped-ctrl-a-e-utf8-overlap"
                    | "escaped-enter-wrapped-ctrl-e"
                    | "escaped-enter-wrapped-ctrl-e-utf8"
                    | "escaped-enter-wrapped-ctrl-a-e-utf8"
            )
        {
            let cols = if self.scenario == "idle-ctrl-u-wide" {
                160
            } else {
                120
            };
            back["size"] = json!({"cols":cols,"rows":38});
        }
        back["key"] = key.clone();
        back["generation"] = generation.clone();
        call(&self.app, "agent_chat_resume_raw", back)
    }

    fn assistant_for(&self, generation: &Value) -> Value {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let event = self
                .events
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                .unwrap();
            if event["generation"] == *generation && event["kind"] == "assistant" {
                break event;
            }
        }
    }

    fn check_eligibility(&self, raw: &Value) -> bool {
        let old = &raw["key"];
        let scenario = self.scenario;
        if scenario == "skip" {
            assert_eq!(
                call(&self.app, "agent_chat_state", json!({"key":old})).unwrap()["available"],
                false
            );
            assert!(
                call(
                    &self.app,
                    "agent_chat_open",
                    json!({"key":old,"onEvent":"__CHANNEL__:14"})
                )
                .is_err()
            );
            self.acknowledge(&raw["session"], "proof refused");
            call(&self.app, "session_close", json!({"id":raw["session"]})).unwrap();
            return false;
        }
        assert_eq!(
            call(&self.app, "agent_chat_state", json!({"key":old})).unwrap()["available"],
            true
        );
        if scenario == "unproven" {
            assert_eq!(self.open(old).unwrap_err()["code"], "not_allowed");
            self.acknowledge(&raw["session"], "still usable without a stop receipt");
            call(&self.app, "session_close", json!({"id":raw["session"]})).unwrap();
            return false;
        }
        assert_eq!(self.open(old).unwrap_err()["code"], "cancelled");
        assert_eq!(
            call(&self.app, "agent_chat_state", json!({"key":old})).unwrap()["available"],
            true
        );
        self.allow.store(true, Ordering::SeqCst);
        if scenario == "branch" {
            self.acknowledge(&raw["session"], "/branch synthetic");
            assert!(self.open(old).is_err());
            self.acknowledge(&raw["session"], "still usable");
            call(&self.app, "session_close", json!({"id":raw["session"]})).unwrap();
            return false;
        }
        true
    }

    fn check_evidence(&self, raw: &Value) -> PathBuf {
        let old = &raw["key"];
        let config = PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").unwrap());
        let index: Value =
            serde_json::from_slice(&fs::read(self.folder.join("fixture-index")).unwrap()).unwrap();
        let record = config
            .join("sessions")
            .join(index["record"].as_str().unwrap());
        let transcript = config
            .join("projects")
            .join(index["key"].as_str().unwrap())
            .join(format!("{}.jsonl", raw["conversation"].as_str().unwrap()));
        let history = fs::read(&transcript).unwrap();
        fs::remove_file(&transcript).unwrap();
        assert!(self.open(old).is_err());

        fs::write(&transcript, &history).unwrap();
        let original_record: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
        for (key, value) in [
            ("pid", json!(1)),
            ("procStart", json!("0")),
            ("cwd", json!("/wrong")),
            ("status", json!("busy")),
        ] {
            let mut altered = original_record.clone();
            altered[key] = value;
            fs::write(&record, serde_json::to_vec(&altered).unwrap()).unwrap();
            assert!(self.open(old).is_err());
        }
        fs::write(&record, serde_json::to_vec(&original_record).unwrap()).unwrap();
        transcript
    }

    fn replace_executable(&self) {
        let other = self.executable.with_file_name("replacement");
        fs::write(&other, "#!/bin/sh\ntouch replacement-started\nexit 95\n").unwrap();
        fs::set_permissions(&other, fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_file(&self.executable).unwrap();
        std::os::unix::fs::symlink(other, &self.executable).unwrap();
    }

    fn check_chat_turns(&self, old: &Value, first: &Value) {
        assert!(self.send(old, &json!("stale"), "stale").is_err());
        self.send(old, first, "hello").unwrap();
        let event = self.events.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            event,
            json!({"generation":first,"kind":"assistant","text":format!("{}!", "x".repeat(1024))})
        );
        let max = maximum_notes();
        assert_eq!(max.len(), MAX_INPUT_BYTES);
        self.send(old, first, &max).unwrap();
        assert_eq!(
            self.events.recv_timeout(Duration::from_secs(5)).unwrap()["kind"],
            "assistant"
        );
        self.send(old, first, "replay then fail").unwrap();
        let failed_turn = self.events.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(failed_turn["kind"], "turnError");
        assert!(failed_turn["text"].as_str().unwrap().contains("accepted"));
        self.send(old, first, "ordinary follow-up after failed reply")
            .unwrap();
        assert_eq!(
            self.events.recv_timeout(Duration::from_secs(5)).unwrap()["kind"],
            "assistant"
        );
    }
}
