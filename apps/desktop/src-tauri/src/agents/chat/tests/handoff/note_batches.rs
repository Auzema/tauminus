// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

impl Handoff<'_> {
    pub(super) fn seed_large_history(transcript: &Path) {
        // Ignored transcript metadata can grow the file close to the handoff limit.
        use std::io::Write as _;
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(transcript)
            .unwrap();
        let size =
            16 * 1024 * 1024 - 16384 - usize::try_from(file.metadata().unwrap().len()).unwrap();
        writeln!(
            file,
            "{}",
            json!({"type":"progress","padding":"x".repeat(size)})
        )
        .unwrap();
    }

    pub(super) fn check_growing_history(&self, key: &Value, generation: &Value, transcript: &Path) {
        assert!(fs::metadata(transcript).unwrap().len() < 16 * 1024 * 1024);
        if self.scenario.starts_with("large-history") {
            self.send(key, generation, "grow saved transcript").unwrap();
            self.assistant_for(generation);
            assert!(fs::metadata(transcript).unwrap().len() > 16 * 1024 * 1024);
        }
        self.save_note(None, 1, "review-note-marker-large");
        let prepared = self.prepare_notes();
        assert!(
            self.batch(key, generation, &prepared["notes"], &prepared["payload"])
                .unwrap()
                .is_null()
        );
        self.assistant_for(generation);
        assert_eq!(
            fs::read_to_string(self.folder.join("batch-wire"))
                .unwrap()
                .lines()
                .count(),
            1
        );
        let confirmed = self
            .batch(key, generation, &prepared["notes"], &prepared["payload"])
            .unwrap();
        assert_eq!(confirmed, prepared["notes"]);
        assert_eq!(self.consume_notes(&confirmed), 1);
        assert_eq!(
            fs::read_to_string(self.folder.join("batch-wire"))
                .unwrap()
                .lines()
                .count(),
            1
        );
        if self.scenario != "large-history-replaced" {
            let raw = self.resume_raw(key, generation).unwrap();
            assert_eq!(
                raw["conversation"],
                transcript.file_stem().unwrap().to_str().unwrap()
            );
            self.check_successive_pastes(&raw, transcript, &prepared);
            return;
        }
        let saved = fs::read(transcript).unwrap();
        fs::rename(transcript, transcript.with_extension("old")).unwrap();
        fs::write(transcript, &saved).unwrap();
        for _ in 0..2 {
            assert!(
                self.batch(key, generation, &prepared["notes"], &prepared["payload"])
                    .is_err()
            );
        }
        assert_eq!(
            fs::read_to_string(self.folder.join("batch-wire"))
                .unwrap()
                .lines()
                .count(),
            1
        );
        call(
            &self.app,
            "agent_chat_close",
            json!({"key":key,"generation":generation}),
        )
        .unwrap();
    }

    fn raw_receipt(&self, raw: &Value, prepared: &Value) -> Result<Value, Value> {
        call(
            &self.app,
            "agent_chat_raw_note_receipt",
            json!({
                "target":{"key":raw["key"],"session":raw["session"],"conversation":raw["conversation"],"project":self.project},
                "text":prepared["payload"],"noteVersions":prepared["notes"]
            }),
        )
    }

    fn check_successive_pastes(&self, raw: &Value, transcript: &Path, recorded: &Value) {
        use std::io::Write as _;
        let session = &raw["session"];
        fs::write(self.folder.join("capture-pastes"), []).unwrap();
        call(
            &self.app,
            "session_write",
            json!({"id":session,"data":"correctedx\u{7f}\r"}),
        )
        .unwrap();
        let mut output = Vec::new();
        while !String::from_utf8_lossy(&output).contains("RAW-ACK:corrected") {
            output.extend(
                self.raw_output
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap(),
            );
        }
        self.report_prompt(raw, 1, tauminus_domain::agent_status::HookReport::Idle);
        assert_eq!(self.raw_receipt(raw, recorded).unwrap(), recorded["notes"]);
        let mut expected = String::new();
        for line in [1, 2] {
            if line == 2 {
                expected.push_str("\x1b[D");
                call(
                    &self.app,
                    "session_write",
                    json!({"id":session,"data":"\u{1b}[D"}),
                )
                .unwrap();
            }
            let saved = self.save_note(None, line, &format!("fresh Raw note {line}"));
            let prepared = self.prepare_notes();
            assert_eq!(
                prepared["notes"],
                json!([{"id":saved["id"],"revision":saved["revision"]}])
            );
            if line == 2 {
                self.check_changed_registration(raw, &prepared);
            }
            self.check_appending_row(raw, &prepared, transcript, line == 2);
            assert_eq!(self.raw_receipt(raw, recorded).unwrap(), recorded["notes"]);
            assert!(self.raw_receipt(raw, &prepared).unwrap().is_null());
            let confirmation = if line == 2 {
                use tauminus_domain::agent_status::{HookReport, InputKind};
                self.report_prompt(raw, 2, HookReport::NeedsInput(Some(InputKind::Permission)));
                let gate = call(
                    &self.app,
                    "agent_gate_user_send",
                    json!({"session":session,"offerConfirmation":true}),
                )
                .unwrap();
                assert_eq!(gate["kind"], "skipped");
                assert!(gate["confirmation"].is_object());
                gate["confirmation"].clone()
            } else {
                Value::Null
            };
            self.verify_guarded_paste(session, &prepared, &mut expected, &confirmation);
            assert_eq!(self.consume_notes(&prepared["notes"]), 1);
            assert!(self.prepare_notes().is_null());
        }
        assert_eq!(
            call(&self.app, "agent_chat_state", json!({"key":raw["key"]})).unwrap()["available"],
            false
        );
        fs::OpenOptions::new()
            .append(true)
            .open(transcript)
            .unwrap()
            .write_all(b"broken complete row\n")
            .unwrap();
        for _ in 0..2 {
            assert!(self.raw_receipt(raw, recorded).is_err());
        }
        call(&self.app, "session_close", json!({"id":session})).unwrap();
    }

    fn report_prompt(
        &self,
        raw: &Value,
        seq: u64,
        report: tauminus_domain::agent_status::HookReport,
    ) {
        use tauminus_app::ports::JournalItem;
        use tauminus_domain::agent_journal::Position;
        use tauminus_domain::agent_status::{Evidence, HostTime, Stamp};
        let agents = self.app.state::<AgentsState>();
        let key: AgentKeyView = serde_json::from_value(raw["key"].clone()).unwrap();
        let row = agents.sessions.row(&key.try_into().unwrap()).unwrap();
        agents.sessions.journal(
            &HostRef::Local,
            JournalItem::Evidence {
                agent: row.agent.unwrap(),
                evidence: Evidence::Hook(
                    Stamp {
                        seq,
                        at: HostTime(seq),
                    },
                    report,
                ),
                position: Position {
                    generation: 1,
                    offset: seq * 100,
                },
                restart: 0,
            },
        );
    }

    fn check_appending_row(
        &self,
        raw: &Value,
        prepared: &Value,
        transcript: &Path,
        concurrent: bool,
    ) {
        use std::io::Write as _;
        let mut tail = fs::OpenOptions::new()
            .append(true)
            .open(transcript)
            .unwrap();
        if concurrent {
            tail.write_all(b"{\"type\":\"progress\"}\n").unwrap();
            let agents = self.app.state::<AgentsState>();
            let key: AgentKeyView = serde_json::from_value(raw["key"].clone()).unwrap();
            let slot = agents.chats.slot(&key.try_into().unwrap()).unwrap();
            let mut writer = tail.try_clone().unwrap();
            *slot.context.config.after_scan.lock().unwrap() = Some(Box::new(move || {
                writer.write_all(b"{\"type\":\"progress\"}\n").unwrap();
            }));
        } else {
            tail.write_all(b"{\"type\":").unwrap();
        }
        assert!(self.raw_receipt(raw, prepared).is_err());
        if !concurrent {
            assert!(self.raw_receipt(raw, prepared).is_err());
            tail.write_all(b"\"progress\"}\n").unwrap();
        }
    }

    fn check_changed_registration(&self, raw: &Value, prepared: &Value) {
        let index: Value =
            serde_json::from_slice(&fs::read(self.folder.join("fixture-index")).unwrap()).unwrap();
        let registration = PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").unwrap())
            .join("sessions")
            .join(index["record"].as_str().unwrap());
        let bytes = fs::read(&registration).unwrap();
        let mut changed: Value = serde_json::from_slice(&bytes).unwrap();
        changed["sessionId"] = json!("aa123456-bbbb-4ccc-8ddd-eeeeeeeeeee1");
        fs::write(&registration, serde_json::to_vec(&changed).unwrap()).unwrap();
        assert!(self.raw_receipt(raw, prepared).is_err());
        fs::write(&registration, &bytes).unwrap();
    }

    fn verify_guarded_paste(
        &self,
        session: &Value,
        prepared: &Value,
        expected: &mut String,
        confirmation: &Value,
    ) {
        let paste = format!(
            "\x1b[200~{}\x1b[201~",
            prepared["payload"]
                .as_str()
                .unwrap()
                .trim_end_matches(['\r', '\n'])
        );
        let verdict = call(
            &self.app,
            "agent_write_user_send",
            json!({
                "session":session,"data":paste,"guards":[{"session":session,"epoch":0,"seen":null}],
                "confirmed":confirmation,"offerConfirmation":true
            }),
        )
        .unwrap();
        assert_eq!(verdict["kind"], "allowed", "{verdict}");
        expected.push_str(&paste);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let bytes = fs::read(self.folder.join("raw-pastes")).unwrap_or_default();
            assert!(expected.as_bytes().starts_with(&bytes));
            if bytes == expected.as_bytes() {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "missing Raw paste");
            std::thread::yield_now();
        }
    }

    pub(super) fn check_raw_receipt(&self, raw: &Value, original: &Value) {
        let receipt = |prepared: &Value, session: &Value| {
            call(
                &self.app,
                "agent_chat_raw_note_receipt",
                json!({
                    "target":{"key":raw["key"],"session":session,"conversation":raw["conversation"],"project":self.project},
                    "text":prepared["payload"],"noteVersions":prepared["notes"]
                }),
            )
        };
        assert!(receipt(original, &json!(u32::MAX)).is_err());
        let actual = receipt(original, &raw["session"]).unwrap();
        if self.scenario == "resume" {
            assert!(actual.is_null());
        } else {
            let rows = original["notes"].as_array().unwrap();
            assert!(
                actual
                    .as_array()
                    .is_some_and(|v| v.len() == rows.len() && v.iter().all(|n| rows.contains(n)))
            );
            assert_eq!(
                receipt(&self.prepare_notes(), &raw["session"]).unwrap(),
                actual
            );
        }
        assert_eq!(
            fs::read_to_string(self.folder.join("batch-wire"))
                .unwrap()
                .lines()
                .count(),
            1
        );
    }

    fn save_note(&self, id: Option<&Value>, line: u32, body: &str) -> Value {
        call(
            &self.app,
            "git_diff_notes_save",
            json!({"note":{
                "id":id,"projectId":self.project,"path":"src/main.rs","side":"new",
                "startLine":line,"endLine":line,"quoted":"line","body":body
            }}),
        )
        .unwrap()
    }

    pub(super) fn prepare_notes(&self) -> Value {
        call(
            &self.app,
            "git_diff_notes_prepare_send",
            json!({"projectId":self.project}),
        )
        .unwrap()
    }

    fn consume_notes(&self, versions: &Value) -> Value {
        call(
            &self.app,
            "git_diff_notes_consume",
            json!({"projectId":self.project,"notes":versions}),
        )
        .unwrap()
    }

    fn batch(
        &self,
        key: &Value,
        generation: &Value,
        versions: &Value,
        text: &Value,
    ) -> Result<Value, Value> {
        call(
            &self.app,
            "agent_chat_send",
            json!({"key":key,"generation":generation,"text":text,"noteVersions":versions}),
        )
    }

    pub(super) fn interrupt_delivery(&self, old: &Value, first: &Value) -> Option<Value> {
        let scenario = self.scenario;
        if !matches!(scenario, "new" | "added" | "resume") {
            assert!(self.send(old, first, "exit before receipt").is_err());
            return None;
        }
        self.save_note(None, 1, "review-note-marker-A1");
        let b = self.save_note(None, 2, "review-note-marker-B1");
        let original = self.prepare_notes();
        assert!(
            self.batch(old, first, &original["notes"], &original["payload"])
                .is_err()
        );
        assert_eq!(
            fs::read_to_string(self.folder.join("batch-wire"))
                .unwrap()
                .lines()
                .count(),
            1
        );
        if scenario != "resume" {
            self.save_note(None, 3, "review-note-marker-C1");
            if scenario == "new" {
                self.save_note(Some(&b["id"]), 2, "review-note-marker-B2");
            }
        }
        Some(original)
    }

    pub(super) fn retry_notes(&self, new_key: &Value, second: &Value, original: &Value) {
        let scenario = self.scenario;
        if scenario == "resume" {
            let mut reordered = original["notes"].as_array().unwrap().clone();
            reordered.reverse();
            assert!(
                self.batch(new_key, second, &json!(reordered), &original["payload"])
                    .unwrap()
                    .is_null()
            );
            assert!(self.assistant_for(second)["text"].as_str().is_some());
            assert_eq!(self.consume_notes(&original["notes"]), 2);
        } else {
            assert!(
                self.batch(
                    new_key,
                    second,
                    &original["notes"],
                    &json!("wrong content for the same revisions")
                )
                .is_err()
            );
            let recorded = self
                .batch(new_key, second, &original["notes"], &original["payload"])
                .unwrap();
            let recorded = recorded.as_array().unwrap();
            let earlier = original["notes"].as_array().unwrap();
            assert!(
                recorded.len() == earlier.len()
                    && earlier.iter().all(|note| recorded.contains(note))
            );
            let changed = self.prepare_notes();
            let prior = self
                .batch(new_key, second, &changed["notes"], &changed["payload"])
                .unwrap();
            let earlier = original["notes"].as_array().unwrap();
            assert!(prior.as_array().is_some_and(
                |list| list.len() == 2 && earlier.iter().all(|version| list.contains(version))
            ));
            assert_eq!(
                fs::read_to_string(self.folder.join("batch-wire"))
                    .unwrap()
                    .lines()
                    .count(),
                1
            );
            assert_eq!(
                self.consume_notes(&prior),
                if scenario == "new" { 1 } else { 2 }
            );
            let fresh = self.prepare_notes();
            let payload = fresh["payload"].as_str().unwrap();
            assert!(
                !payload.contains("review-note-marker-A1")
                    && !payload.contains("review-note-marker-B1")
            );
            assert!(payload.contains("review-note-marker-C1"));
            assert_eq!(payload.contains("review-note-marker-B2"), scenario == "new");
            assert!(
                self.batch(new_key, second, &fresh["notes"], &fresh["payload"])
                    .unwrap()
                    .is_null()
            );
            assert!(self.assistant_for(second)["text"].as_str().is_some());
            assert_eq!(
                self.consume_notes(&fresh["notes"]),
                if scenario == "new" { 2 } else { 1 }
            );
        }
    }

    pub(super) fn check_note_transcript(&self, transcript: &Path, conversation: &Value) {
        let scenario = self.scenario;
        let wire = fs::read_to_string(self.folder.join("batch-wire")).unwrap();
        let ids: Vec<_> = wire.lines().collect();
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0] == ids[1], scenario == "resume");
        let history = fs::read_to_string(transcript).unwrap();
        let rows: Vec<Value> = history
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|r| {
                r["type"] == "user"
                    && r["sessionId"] == *conversation
                    && ids.contains(&r["uuid"].as_str().unwrap_or(""))
            })
            .collect();
        assert_eq!(rows.len(), if scenario == "resume" { 1 } else { 2 });
        for (marker, expected) in [
            ("A1", 1),
            ("B1", 1),
            ("B2", usize::from(scenario == "new")),
            ("C1", usize::from(scenario != "resume")),
        ] {
            assert_eq!(
                rows.iter()
                    .filter(|r| r["message"]["content"]
                        .as_str()
                        .unwrap()
                        .contains(&format!("review-note-marker-{marker}")))
                    .count(),
                expected
            );
        }
    }
}
