// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use std::io::Write as _;
use tauminus_domain::agent_status::HookReport;

fn snapshot_path() -> PathBuf {
    PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").unwrap()).join("restart-fixture.json")
}

pub(super) fn snapshot() -> Value {
    serde_json::from_slice(&fs::read(snapshot_path()).unwrap()).unwrap()
}

impl Handoff<'_> {
    pub(super) fn write_note(
        &self,
        raw: &Value,
        paste: &str,
        confirmation: &Value,
    ) -> Result<Value, Value> {
        let session = &raw["session"];
        call(
            &self.app,
            "agent_write_user_send",
            json!({
                "session":session,"data":paste,
                "guards":[{"session":session,"epoch":0,"seen":null,"rawNoteConversation":raw["conversation"]}],
                "confirmed":confirmation,"offerConfirmation":true
            }),
        )
    }

    fn recorded_note(&self, key: &Value, generation: &Value) -> Value {
        self.save_note(None, 1, "review-note-marker-recorded");
        let note = self.prepare_notes();
        assert!(
            self.batch(key, generation, &note["notes"], &note["payload"])
                .unwrap()
                .is_null()
        );
        self.assistant_for(generation);
        note
    }

    fn assert_no_note_bytes(&self, raw: &Value) {
        // A subsequent ordinary write proves the fixture read through the refused paste.
        const MARKER: &str = "RAW-READ-BARRIER";
        call(
            &self.app,
            "session_write",
            json!({"id":raw["session"],"data":MARKER}),
        )
        .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let bytes = fs::read(self.folder.join("raw-pastes")).unwrap_or_default();
            if bytes.ends_with(MARKER.as_bytes()) {
                assert_eq!(bytes, MARKER.as_bytes(), "a refused write reached the PTY");
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "PTY did not read the marker"
            );
            std::thread::yield_now();
        }
    }

    pub(super) fn check_old_preview(&self, key: &Value, generation: &Value) {
        let recorded = if self.scenario.starts_with("first-") {
            self.send(key, generation, "ordinary Chat text").unwrap();
            self.assistant_for(generation);
            assert!(!self.folder.join("batch-wire").exists());
            None
        } else {
            let note = self.recorded_note(key, generation);
            assert_eq!(self.consume_notes(&note["notes"]), 1);
            Some(note)
        };
        let raw = self.resume_raw(key, generation).unwrap();
        self.acknowledge(&raw["session"], "turn A");
        self.report_prompt(&raw, 1, HookReport::Idle);
        if recorded.is_none() {
            let paths = self.app.state::<crate::Paths>();
            assert!(
                !delivery::has_journal(
                    &paths.local_data_dir.join("chat-note-deliveries"),
                    &ProjectId::parse(self.project.as_str().unwrap()).unwrap(),
                    raw["conversation"].as_str().unwrap(),
                )
                .unwrap()
            );
        }
        self.save_note(None, 2, "fresh retained revision");
        let preview = self.prepare_notes();
        assert!(self.raw_receipt(&raw, &preview).unwrap().is_null());

        let index: Value =
            serde_json::from_slice(&fs::read(self.folder.join("fixture-index")).unwrap()).unwrap();
        let registration = PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").unwrap())
            .join("sessions")
            .join(index["record"].as_str().unwrap());
        let original = fs::read(&registration).unwrap();
        if self.scenario != "first-current" {
            fs::write(self.folder.join("keep-registration"), []).unwrap();
        }
        if self.scenario == "missing-stop" {
            fs::write(self.folder.join("missing-stop"), []).unwrap();
        }
        fs::write(self.folder.join("capture-pastes"), []).unwrap();
        self.acknowledge(&raw["session"], "turn B");
        assert_eq!(fs::read(&registration).unwrap(), original);
        self.report_prompt(&raw, 2, HookReport::Idle);
        if self.scenario == "first-current" {
            assert!(self.raw_receipt(&raw, &preview).unwrap().is_null());
            self.verify_guarded_paste(&raw, &preview, &mut String::new(), &Value::Null);
            assert_eq!(self.consume_notes(&preview["notes"]), 1);
            assert!(self.prepare_notes().is_null());
            call(&self.app, "session_close", json!({"id":raw["session"]})).unwrap();
            return;
        }
        let paste = format!(
            "\x1b[200~{}\x1b[201~",
            preview["payload"].as_str().unwrap().trim_end()
        );
        let write = self.write_note(&raw, &paste, &Value::Null);
        let receipt = self.raw_receipt(&raw, &preview);
        self.assert_no_note_bytes(&raw);
        assert!(write.is_err(), "stale preview was accepted: {write:?}");
        assert!(receipt.is_err(), "stale receipt was accepted: {receipt:?}");
        if let Some(recorded) = &recorded {
            assert!(self.raw_receipt(&raw, recorded).is_err());
        }
        assert_eq!(self.prepare_notes(), preview);
        call(&self.app, "session_close", json!({"id":raw["session"]})).unwrap();
    }

    pub(super) fn check_multiline_turn(&self, key: &Value, generation: &Value) {
        let raw = self.resume_raw(key, generation).unwrap();
        let session = &raw["session"];
        self.acknowledge(session, "enable multiline input");
        let multiline = "first line\nsecond line";
        if self.scenario == "escaped-enter" {
            let stops = self.folder.join("stopped-prompts");
            let before = fs::read_to_string(&stops).unwrap();
            for keys in ["first line", "\\", "\r", "second line", "\r"] {
                call(
                    &self.app,
                    "session_write",
                    json!({"id":session,"data":keys}),
                )
                .unwrap();
            }
            self.wait_for_ack(multiline);
            let after = fs::read_to_string(stops).unwrap();
            assert_eq!(
                after.strip_prefix(&before).unwrap(),
                format!("{}\n", json!(multiline))
            );
        } else {
            self.acknowledge(session, multiline);
        }
        fs::write(self.folder.join("capture-pastes"), []).unwrap();
        self.acknowledge(session, "subsequent ordinary turn");
        self.report_prompt(&raw, 1, HookReport::Idle);
        self.save_note(None, 1, "fresh note after multiline turn");
        let note = self.prepare_notes();
        assert!(self.raw_receipt(&raw, &note).unwrap().is_null());
        self.verify_guarded_paste(&raw, &note, &mut String::new(), &Value::Null);
        assert_eq!(self.consume_notes(&note["notes"]), 1);
        assert!(self.prepare_notes().is_null());
        call(&self.app, "session_close", json!({"id":session})).unwrap();
    }

    pub(super) fn check_note_during_draft(&self, key: &Value, generation: &Value) {
        let raw = self.resume_raw(key, generation).unwrap();
        let session = &raw["session"];
        let write = |keys: &str| {
            call(
                &self.app,
                "session_write",
                json!({"id":session,"data":keys}),
            )
            .unwrap();
        };
        let wire = self.folder.join("draft-wire");
        fs::write(&wire, []).unwrap();
        write("enable multiline input\r");
        self.wait_for_raw("\x1b[?2004hRAW-ACK:enable multiline input");
        self.report_prompt(&raw, 1, HookReport::Idle);
        let stops = self.folder.join("stopped-prompts");
        let before = fs::read_to_string(&stops).unwrap();

        write("first line");
        let shortcut = if self.scenario == "draft-note-escaped" {
            write("\\");
            write("\r");
            "\\\r"
        } else {
            write("\n");
            "\n"
        };
        self.save_note(None, 1, "fresh draft revision");
        let note = self.prepare_notes();
        let payload = note["payload"]
            .as_str()
            .unwrap()
            .trim_end_matches(['\r', '\n']);
        let paste = format!("\x1b[200~{payload}\x1b[201~");
        let receipt = self.raw_receipt(&raw, &note);
        if receipt.as_ref().is_ok_and(Value::is_null) {
            assert_eq!(
                self.write_note(&raw, &paste, &Value::Null).unwrap()["kind"],
                "allowed"
            );
            assert_eq!(self.consume_notes(&note["notes"]), 1);
            assert!(self.prepare_notes().is_null());
        }
        assert_eq!(fs::read_to_string(&stops).unwrap(), before);
        write("second line");
        write("\r");
        self.wait_for_ack("first line");
        assert_eq!(
            fs::read_to_string(&wire).unwrap(),
            format!("first line{shortcut}{paste}second line\r"),
            "the original PTY must receive one bracketed paste before the submitting Enter"
        );
        let after = fs::read_to_string(stops).unwrap();
        let prompt = format!("first line\n{payload}second line");
        assert_eq!(
            after.strip_prefix(&before).unwrap(),
            format!("{}\n", json!(prompt))
        );
        assert!(receipt.unwrap().is_null());
        call(&self.app, "session_close", json!({"id":session})).unwrap();
    }

    pub(super) fn check_overlapping_turns(&self, key: &Value, generation: &Value) {
        let recorded = self.recorded_note(key, generation);
        assert_eq!(self.consume_notes(&recorded["notes"]), 1);
        let raw = self.resume_raw(key, generation).unwrap();
        self.acknowledge(&raw["session"], "turn A");
        self.report_prompt(&raw, 1, HookReport::Idle);
        self.save_note(None, 2, "fresh overlapping revision");
        let preview = self.prepare_notes();
        assert!(self.raw_receipt(&raw, &preview).unwrap().is_null());

        // The first submitted prompt returns to the fixture without delivering its Stop.
        self.acknowledge(&raw["session"], "hold first Stop");
        assert!(self.raw_receipt(&raw, &preview).is_err());
        assert!(self.write_note(&raw, "unexpected", &Value::Null).is_err());
        fs::write(self.folder.join("capture-pastes"), []).unwrap();
        self.acknowledge(&raw["session"], "release overlapping Stops");
        self.report_prompt(&raw, 2, HookReport::Idle);
        if self.scenario == "overlap-complete" {
            assert!(self.raw_receipt(&raw, &preview).unwrap().is_null());
            self.verify_guarded_paste(&raw, &preview, &mut String::new(), &Value::Null);
            assert_eq!(self.consume_notes(&preview["notes"]), 1);
            assert!(self.prepare_notes().is_null());
        } else {
            assert!(self.raw_receipt(&raw, &preview).is_err());
            let write = self.write_note(&raw, "unexpected", &Value::Null);
            self.assert_no_note_bytes(&raw);
            assert!(write.is_err());
            assert_eq!(self.prepare_notes(), preview);
        }
        call(&self.app, "session_close", json!({"id":raw["session"]})).unwrap();
    }

    pub(super) fn seed_cold_resume(
        &self,
        key: &Value,
        generation: &Value,
        id: &Value,
        transcript: &Path,
    ) {
        self.send(key, generation, "grow saved transcript").unwrap();
        self.assistant_for(generation);
        let note = self.recorded_note(key, generation);
        call(
            &self.app,
            "agent_chat_close",
            json!({"key":key,"generation":generation}),
        )
        .unwrap();
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(transcript)
            .unwrap();
        let row = json!({"type":"progress","padding":"x".repeat(512*1024)}).to_string();
        for _ in 0..35 {
            writeln!(file, "{row}").unwrap();
        }
        assert!(file.metadata().unwrap().len() > 32 * 1024 * 1024);
        fs::write(snapshot_path(), serde_json::to_vec(&json!({
            "transcript":transcript,"folder":self.folder,"project":self.project,"id":id,"recorded":note,"pid":std::process::id()
        })).unwrap()).unwrap();
    }

    fn rebuild_receipt(&self, raw: &Value, batch: &Value) -> (Value, usize) {
        let mut steps = 0;
        loop {
            match self.raw_receipt(raw, batch) {
                Ok(receipt) => return (receipt, steps),
                Err(error) => {
                    assert!(
                        error["message"]
                            .as_str()
                            .unwrap()
                            .contains("remains to be verified"),
                        "{error}"
                    );
                    steps += 1;
                    assert!(steps <= 8, "cold verification failed to advance");
                    assert!(
                        fs::read(self.folder.join("raw-pastes"))
                            .unwrap_or_default()
                            .is_empty()
                    );
                }
            }
        }
    }

    fn check_cold_mutation(&self, raw: &Value, old: &Value, path: &Path) {
        use std::os::unix::fs::FileExt as _;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        let first = self.raw_receipt(raw, old).unwrap_err();
        assert!(
            first["message"]
                .as_str()
                .unwrap()
                .contains("remains to be verified")
        );
        // Change just the case of a byte in a valid JSON string in the checkpoint,
        // then also grow the file. A new size alone cannot establish append-only history.
        let mut row = [0u8; 4096];
        file.read_exact_at(&mut row, 0).unwrap();
        let offset = row.windows(5).position(|word| word == b"ready").unwrap() as u64;
        file.write_all_at(b"R", offset).unwrap();
        let append = || {
            writeln!(
                fs::OpenOptions::new().append(true).open(path).unwrap(),
                "{{\"type\":\"progress\"}}"
            )
            .unwrap()
        };
        append();
        for _ in 0..8 {
            assert!(
                self.raw_receipt(raw, old).is_err(),
                "mutated checkpoint authorized a receipt"
            );
        }
        assert!(
            fs::read(self.folder.join("raw-pastes"))
                .unwrap_or_default()
                .is_empty()
        );
        assert_eq!(self.prepare_notes(), *old);
        file.write_all_at(b"r", offset).unwrap();
        append();
    }

    pub(super) fn check_cold_resume(&self) {
        let saved = snapshot();
        assert_ne!(saved["pid"], json!(std::process::id()));
        let raw = self.open_plain();
        assert_eq!(raw["conversation"], saved["id"]);
        fs::write(self.folder.join("capture-pastes"), []).unwrap();
        self.acknowledge(&raw["session"], "resumed exact conversation");
        self.report_prompt(&raw, 1, HookReport::Idle);
        let old = &saved["recorded"];
        assert_eq!(self.prepare_notes(), *old);
        let path = Path::new(saved["transcript"].as_str().unwrap());
        let held = path.with_extension("held");
        fs::rename(path, &held).unwrap();
        fs::copy(&held, path).unwrap();
        assert!(
            self.raw_receipt(&raw, old).is_err(),
            "copied receipt in a replacement inode"
        );
        fs::rename(held, path).unwrap();
        self.check_cold_mutation(&raw, old, path);
        let (receipt, steps) = self.rebuild_receipt(&raw, old);
        assert!(steps >= 2);
        assert_eq!(receipt, old["notes"]);
        assert_eq!(self.raw_receipt(&raw, old).unwrap(), receipt);
        assert_eq!(self.consume_notes(&receipt), 1);
        self.save_note(None, 2, "fresh revision after real restart");
        let fresh = self.prepare_notes();
        assert!(self.rebuild_receipt(&raw, &fresh).0.is_null());
        assert!(self.raw_receipt(&raw, &fresh).unwrap().is_null());
        self.verify_guarded_paste(&raw, &fresh, &mut String::new(), &Value::Null);
        assert_eq!(self.consume_notes(&fresh["notes"]), 1);
        assert!(self.prepare_notes().is_null());
        call(&self.app, "session_close", json!({"id":raw["session"]})).unwrap();
    }
}
