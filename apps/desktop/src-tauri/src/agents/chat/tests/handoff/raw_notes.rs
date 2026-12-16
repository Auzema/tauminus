// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use std::io::Write as _;
use tauminus_domain::agent_status::HookReport;

const BRANCH_B: &str = "bcdbefbf-4144-497f-9104-7e31fc769e8f";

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

    pub(super) fn check_raw_note_size(&self, key: &Value, generation: &Value) {
        let raw = self.resume_raw(key, generation).unwrap();
        let session = &raw["session"];
        fs::write(self.folder.join("capture-pastes"), []).unwrap();
        self.acknowledge(session, "ready for notes");
        self.report_prompt(&raw, 1, HookReport::Idle);
        let send = |data: &str| {
            call(
                &self.app,
                "agent_write_user_send",
                json!({
                    "session":session,"data":data,"confirmed":null,"offerConfirmation":null,
                    "guards":[{"session":session,"epoch":0,"seen":null,
                        "rawNoteConversation":raw["conversation"]}]
                }),
            )
        };

        let quoted = format!("{}x", "x\n".repeat(1999));
        let mut wire = String::new();
        for (count, bytes) in [(130, 1_041_830), (131, 1_049_844)] {
            for _ in 0..count {
                call(
                    &self.app,
                    "git_diff_notes_save",
                    json!({"note":{
                        "id":null,"projectId":self.project,"path":"a","side":"new",
                        "startLine":1,"endLine":2000,"quoted":quoted,"body":"b"
                    }}),
                )
                .unwrap();
            }
            let batch = self.prepare_notes();
            let versions = &batch["notes"];
            assert_eq!(versions.as_array().unwrap().len(), count);
            let text = batch["payload"].as_str().unwrap();
            let frame = format!("\x1b[200~{text}\x1b[201~");
            assert_eq!(frame.len(), bytes);
            assert!(self.raw_receipt(&raw, &batch).unwrap().is_null());
            if count == 131 {
                // Framing and a live conversation alone cannot enlarge an ordinary send.
                let wrong = frame.replacen("a:L1", "z:L1", 1);
                assert_eq!(send(&wrong).unwrap_err()["code"], "not_allowed");
                let over = format!("\x1b[200~{}\x1b[201~", "x".repeat(MAX_INPUT_BYTES + 1));
                assert_eq!(send(&over).unwrap_err()["code"], "invalid_argument");
                assert_eq!(&self.prepare_notes()["notes"], versions);
            }
            let gate = call(
                &self.app,
                "agent_gate_user_send",
                json!({"session":session,"offerConfirmation":null}),
            )
            .unwrap();
            assert_eq!(gate["kind"], "allowed");
            assert!(self.raw_receipt(&raw, &batch).unwrap().is_null());
            assert_eq!(send(&frame).unwrap()["kind"], "allowed");
            wire.push_str(&frame);
            self.assert_no_note_bytes(&raw, &mut wire);
            assert_eq!(self.consume_notes(versions), json!(count));
            assert_eq!(self.consume_notes(versions), 0);
            assert!(self.prepare_notes().is_null());
        }

        let saved = self.save_note(None, 1, "following note");
        let next = self.prepare_notes();
        assert!(self.raw_receipt(&raw, &next).unwrap().is_null());
        self.verify_guarded_paste(&raw, &next, &mut wire, &Value::Null);
        self.save_note(Some(&saved["id"]), 1, "newer revision");
        assert_eq!(self.consume_notes(&next["notes"]), 0);
        assert_eq!(self.prepare_notes()["notes"][0]["revision"], 2);
        self.assert_no_note_bytes(&raw, &mut wire);
        call(&self.app, "session_close", json!({"id":session})).unwrap();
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

    fn assert_no_note_bytes(&self, raw: &Value, expected: &mut String) {
        // Read through a marker so a queued second paste cannot escape the comparison.
        const MARKER: &str = "RAW-READ-BARRIER";
        call(
            &self.app,
            "session_write",
            json!({"id":raw["session"],"data":MARKER}),
        )
        .unwrap();
        expected.push_str(MARKER);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let bytes = fs::read(self.folder.join("raw-pastes")).unwrap_or_default();
            assert!(
                expected.as_bytes().starts_with(&bytes),
                "unexpected PTY bytes at length {}",
                bytes.len()
            );
            if bytes == expected.as_bytes() {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "PTY did not read the marker"
            );
            std::thread::yield_now();
        }
    }

    fn change_registration_at_writer(&self, raw: &Value, registration: &Path) -> Value {
        let bytes = fs::read(registration).unwrap();
        let mut changed: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(changed["status"], "idle");
        assert_eq!(changed["sessionId"], raw["conversation"]);
        match self.scenario {
            "first-queued-busy" | "first-queued-chat" | "idle-ctrl-a-refused" => {
                changed["status"] = json!("busy");
            }
            "first-queued-changed" => changed["sessionId"] = json!(BRANCH_B),
            _ => unreachable!(),
        }
        // Switch only the registration, after admission and immediately
        // before the writer reads it. No intervening key or hook.
        let agents = self.app.state::<AgentsState>();
        let key: AgentKeyView = serde_json::from_value(raw["key"].clone()).unwrap();
        let slot = agents.chats.slot(&key.try_into().unwrap()).unwrap();
        let target = registration.to_owned();
        let replacement = serde_json::to_vec(&changed).unwrap();
        *slot.before_raw_recheck.lock().unwrap() = Some(Box::new(move || {
            assert_eq!(std::thread::current().name(), Some("pty-writer"));
            fs::write(target, replacement).unwrap();
        }));
        changed
    }

    pub(super) fn check_old_preview(&self, key: &Value, generation: &Value) {
        let queued = self.scenario.starts_with("first-queued-");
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
        if self.scenario == "first-queued-chat" {
            // Capture from the first ordinary Stop. A read marker would edit
            // the draft and independently disqualify this pane for Chat.
            fs::write(self.folder.join("capture-pastes"), []).unwrap();
        }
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
        if self.scenario == "first-queued-chat" {
            self.check_refused_handoff(&raw, &preview);
            return;
        }
        assert!(self.raw_receipt(&raw, &preview).unwrap().is_null());

        let (registration, original) = self.advance_preview_turn(&raw, &preview, queued);
        let paste = format!(
            "\x1b[200~{}\x1b[201~",
            preview["payload"]
                .as_str()
                .unwrap()
                .trim_end_matches(['\r', '\n'])
        );
        let receipt = self.raw_receipt(&raw, &preview);
        let change = queued.then(|| self.change_registration_at_writer(&raw, &registration));
        let write = self.write_note(&raw, &paste, &Value::Null);
        let mut wire = String::new();
        self.assert_no_note_bytes(&raw, &mut wire);
        if let Some(changed) = change {
            assert!(receipt.unwrap().is_null());
            let verdict = write.unwrap();
            assert_eq!(verdict["kind"], "skipped", "{verdict}");
            assert_eq!(verdict["busy"], false, "handoff timeout: {verdict}");
            assert_eq!(
                verdict["reason"],
                tauminus_domain::agent_gate::Refusal::Retargeted.reason()
            );
            let bytes = fs::read(&registration).unwrap();
            let observed: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(observed, changed);
            assert_eq!(
                self.raw_receipt(&raw, &preview).unwrap_err()["code"],
                "not_allowed"
            );
        } else {
            assert_eq!(receipt.unwrap_err()["code"], "not_allowed");
            assert_eq!(write.unwrap_err()["code"], "not_allowed");
        }
        if let Some(recorded) = &recorded {
            assert!(self.raw_receipt(&raw, recorded).is_err());
        }
        assert_eq!(self.prepare_notes(), preview);
        if self.scenario == "first-current" || queued {
            fs::write(&registration, original).unwrap();
            assert!(self.raw_receipt(&raw, &preview).unwrap().is_null());
            self.verify_guarded_paste(&raw, &preview, &mut wire, &Value::Null);
            self.assert_no_note_bytes(&raw, &mut wire);
            assert_eq!(self.consume_notes(&preview["notes"]), 1);
            assert_eq!(self.consume_notes(&preview["notes"]), 0);
            assert!(self.prepare_notes().is_null());
        }
        call(&self.app, "session_close", json!({"id":raw["session"]})).unwrap();
    }

    fn advance_preview_turn(
        &self,
        raw: &Value,
        preview: &Value,
        queued: bool,
    ) -> (PathBuf, Vec<u8>) {
        let index: Value =
            serde_json::from_slice(&fs::read(self.folder.join("fixture-index")).unwrap()).unwrap();
        let config = PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").unwrap());
        let registration = config
            .join("sessions")
            .join(index["record"].as_str().unwrap());
        let original = fs::read(&registration).unwrap();
        fs::write(self.folder.join("capture-pastes"), []).unwrap();
        if self.scenario == "first-changed" {
            fs::write(self.folder.join("select-conversation"), BRANCH_B).unwrap();
            self.acknowledge(&raw["session"], "finish in A");
            let mut selected: Value = serde_json::from_slice(&original).unwrap();
            assert_eq!(selected["sessionId"], raw["conversation"]);
            selected["sessionId"] = json!(BRANCH_B);
            let bytes = fs::read(&registration).unwrap();
            let current: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(current, selected);
            let transcript = config
                .join("projects")
                .join(index["key"].as_str().unwrap())
                .join(format!("{BRANCH_B}.jsonl"));
            assert_eq!(fs::metadata(transcript).unwrap().len(), 0);
        } else {
            if self.scenario != "first-current" && !queued {
                fs::write(self.folder.join("keep-registration"), []).unwrap();
            }
            if self.scenario == "missing-stop" {
                fs::write(self.folder.join("missing-stop"), []).unwrap();
            }
            self.acknowledge(&raw["session"], "turn B");
            assert_eq!(fs::read(&registration).unwrap(), original);
        }
        self.report_prompt(raw, 2, HookReport::Idle);
        if self.scenario == "first-changed" {
            let agents = self.app.state::<AgentsState>();
            let key: AgentKeyView = serde_json::from_value(raw["key"].clone()).unwrap();
            let row = agents.sessions.row(&key.try_into().unwrap()).unwrap();
            assert_eq!(raw["conversation"], row.conversation.unwrap().as_str());
        }
        if self.scenario == "first-current" {
            // Only the live registration changes after the verified Stop and idle report.
            assert_eq!(self.prepare_notes(), *preview);
            assert!(self.raw_receipt(raw, preview).unwrap().is_null());
            let mut busy: Value = serde_json::from_slice(&original).unwrap();
            assert_eq!(busy["status"], "idle");
            busy["status"] = json!("busy");
            fs::write(&registration, serde_json::to_vec(&busy).unwrap()).unwrap();
        }
        (registration, original)
    }

    fn check_refused_handoff(&self, raw: &Value, preview: &Value) {
        let key = &raw["key"];
        let state = || call(&self.app, "agent_chat_state", json!({"key":key})).unwrap();
        let wire = self.folder.join("raw-pastes");
        assert_eq!(state()["available"], true);
        self.refuse_queued_note(raw, preview);
        assert_eq!(fs::read(&wire).unwrap(), b"");
        assert_eq!(self.prepare_notes(), *preview);
        assert!(self.raw_receipt(raw, preview).unwrap().is_null());
        assert_eq!(state()["available"], true);
        let opened = self.open(key).unwrap();
        assert_eq!(opened["conversation"], raw["conversation"]);
        assert_eq!(fs::read(wire).unwrap(), b"");
        assert_eq!(self.prepare_notes(), *preview);
        call(
            &self.app,
            "agent_chat_close",
            json!({"key":key,"generation":opened["generation"]}),
        )
        .unwrap();
    }

    fn refuse_queued_note(&self, raw: &Value, preview: &Value) {
        let index: Value =
            serde_json::from_slice(&fs::read(self.folder.join("fixture-index")).unwrap()).unwrap();
        let registration = PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").unwrap())
            .join("sessions")
            .join(index["record"].as_str().unwrap());
        let original = fs::read(&registration).unwrap();
        assert!(self.raw_receipt(raw, preview).unwrap().is_null());
        let paste = format!(
            "\x1b[200~{}\x1b[201~",
            preview["payload"]
                .as_str()
                .unwrap()
                .trim_end_matches(['\r', '\n'])
        );
        let changed = self.change_registration_at_writer(raw, &registration);
        let verdict = self.write_note(raw, &paste, &Value::Null).unwrap();
        assert_eq!(verdict["kind"], "skipped", "{verdict}");
        assert_eq!(verdict["busy"], false, "handoff timeout: {verdict}");
        assert_eq!(
            verdict["reason"],
            tauminus_domain::agent_gate::Refusal::Retargeted.reason()
        );
        let observed: Value = serde_json::from_slice(&fs::read(&registration).unwrap()).unwrap();
        assert_eq!(observed, changed);
        assert_eq!(self.prepare_notes(), *preview);
        fs::write(registration, original).unwrap();
    }

    pub(super) fn check_multiline_turn(&self, key: &Value, generation: &Value) {
        let raw = self.resume_raw(key, generation).unwrap();
        let session = &raw["session"];
        self.acknowledge(session, "enable multiline input");
        let multiline = "first line\nsecond line";
        let mut wire = String::new();
        if self.scenario.starts_with("escaped-enter") {
            self.check_escaped_enter(&raw, &mut wire);
        } else if self.scenario.starts_with("idle-") {
            self.check_idle_enter(&raw, &mut wire);
        } else {
            self.acknowledge(session, multiline);
        }
        if matches!(self.scenario, "multiline-raw" | "escaped-enter") {
            fs::write(self.folder.join("capture-pastes"), []).unwrap();
            self.acknowledge(session, "subsequent ordinary turn");
            wire.clear();
        }
        self.report_prompt(&raw, 2, HookReport::Idle);
        self.save_note(None, 1, "fresh note after multiline turn");
        let note = self.prepare_notes();
        assert!(self.raw_receipt(&raw, &note).unwrap().is_null());
        self.verify_guarded_paste(&raw, &note, &mut wire, &Value::Null);
        assert_eq!(self.consume_notes(&note["notes"]), 1);
        assert_eq!(self.consume_notes(&note["notes"]), 0);
        assert!(self.prepare_notes().is_null());
        witness(format_args!(
            "Raw post-Stop witness {}",
            json!({"case":self.scenario,"wire":wire,"consumed":note["notes"]})
        ));
        call(&self.app, "session_close", json!({"id":session})).unwrap();
    }

    fn enter_escaped_draft(
        &self,
        raw: &Value,
        wire: &mut String,
        wrapped_ctrl_e: bool,
    ) -> (String, &'static str) {
        let session = &raw["session"];
        let write_keys = |keys: &str| {
            call(
                &self.app,
                "session_write",
                json!({"id":session,"data":keys}),
            )
            .unwrap();
        };
        let mut first_line = match self.scenario {
            "escaped-enter-wrapped-ctrl-e" => format!("{}q", "x".repeat(115)),
            "escaped-enter-wrapped-ctrl-e-utf8"
            | "escaped-enter-wrapped-ctrl-a-e-utf8"
            | "escaped-enter-wrapped-ctrl-a-left-e-utf8" => format!("{}é", "x".repeat(115)),
            "escaped-enter-cap-below" => "x".repeat(8190),
            "escaped-enter-cap-above" => "x".repeat(8191),
            _ => String::from("first line"),
        };
        write_keys(&first_line);
        self.report_prompt(raw, 1, HookReport::Idle);
        if self.scenario == "escaped-enter-paste" {
            self.save_note(None, 1, "inline note ending in \\");
            let note = self.prepare_notes();
            assert!(self.raw_receipt(raw, &note).unwrap().is_null());
            self.verify_guarded_paste(raw, &note, wire, &Value::Null);
            assert_eq!(self.consume_notes(&note["notes"]), 1);
            let pasted = note["payload"]
                .as_str()
                .unwrap()
                .trim_end_matches(['\r', '\n']);
            first_line.push_str(pasted.strip_suffix('\\').unwrap());
        } else {
            write_keys("\\");
            match self.scenario {
                "escaped-enter-ctrl-e" => write_keys("\x05"),
                _ if wrapped_ctrl_e => write_keys(self.wrapped_edit_keys()),
                "escaped-enter-backspace"
                | "escaped-enter-utf8-backspace"
                | "escaped-enter-cap-below"
                | "escaped-enter-cap-above" => {
                    write_keys(if self.scenario == "escaped-enter-utf8-backspace" {
                        "é"
                    } else {
                        "q"
                    });
                    write_keys("\x7f");
                }
                "escaped-enter-left" => {
                    write_keys("q");
                    write_keys("\x1b[D");
                }
                "escaped-enter-grapheme-left" => {
                    write_keys("e\u{301}q");
                    write_keys("\x1b[D\x1b[D");
                }
                _ => {}
            }
        }
        write_keys("\r");
        let suffix = match self.scenario {
            "escaped-enter-left" => "q",
            "escaped-enter-grapheme-left" => "e\u{301}q",
            _ => "",
        };
        let expected = format!("{}\n{first_line}\n{suffix}", first_line.len() + 1);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if fs::read(self.folder.join("continued-draft")).unwrap_or_default()
                == expected.as_bytes()
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "PTY editor did not reach {expected:?}"
            );
            std::thread::yield_now();
        }
        (first_line, suffix)
    }

    fn wrapped_edit_keys(&self) -> &'static str {
        if self.scenario.contains("-ctrl-a-left-e-") {
            "\x1b[D\x1b[D\x01\x1b[D\x05"
        } else if self.scenario.contains("-ctrl-a-e-") {
            "\x1b[D\x1b[D\x01\x05"
        } else {
            "\x1b[D\x1b[D\x05"
        }
    }

    fn check_escaped_enter(&self, raw: &Value, wire: &mut String) {
        let session = &raw["session"];
        let stops = self.folder.join("stopped-prompts");
        let before = fs::read_to_string(&stops).unwrap();
        let wrapped_ctrl_e = self.scenario.starts_with("escaped-enter-wrapped-");
        let (first_line, suffix) = self.enter_escaped_draft(raw, wire, wrapped_ctrl_e);
        let (note, extra) = if wrapped_ctrl_e {
            ("row-end note", "")
        } else {
            ("note pasted into unfinished prompt", "second line")
        };
        self.save_note(None, 1, note);
        let draft_note = self.prepare_notes();
        witness(format_args!(
            "Raw draft witness {}",
            json!({"case":self.scenario,"editor":format!("{first_line}\n{suffix}"),"cursorByte":first_line.len()+1,"revision":draft_note["notes"]})
        ));
        assert!(
            self.raw_receipt(raw, &draft_note)
                .expect("the fresh note is eligible in the edited draft")
                .is_null()
        );
        self.verify_guarded_paste(raw, &draft_note, wire, &Value::Null);
        assert_eq!(fs::read_to_string(&stops).unwrap(), before);
        assert_eq!(self.consume_notes(&draft_note["notes"]), 1);
        assert_eq!(self.consume_notes(&draft_note["notes"]), 0);
        assert!(self.prepare_notes().is_null());

        let body = draft_note["payload"]
            .as_str()
            .unwrap()
            .trim_end_matches(['\r', '\n']);
        let prompt = format!("{first_line}\n{body}{extra}{suffix}");
        call(
            &self.app,
            "session_write",
            json!({"id":session,"data":format!("{extra}\r")}),
        )
        .unwrap();
        self.wait_for_ack(&prompt);
        assert_eq!(
            fs::read(self.folder.join("raw-pastes")).unwrap(),
            wire.as_bytes()
        );
        let after = fs::read_to_string(&stops).unwrap();
        witness(format_args!(
            "Raw Stop witness {}",
            json!({"case":self.scenario,"stops":after.strip_prefix(&before),"wire":wire,"consumed":draft_note["notes"]})
        ));
        let stopped: Vec<String> =
            serde_json::Deserializer::from_str(after.strip_prefix(&before).unwrap())
                .into_iter()
                .collect::<Result<_, _>>()
                .unwrap();
        assert_eq!(stopped, [prompt]);
        if wrapped_ctrl_e {
            let ordinary = "ordinary after wrapped edit";
            self.acknowledge(session, ordinary);
            let final_stops = fs::read_to_string(stops).unwrap();
            let prompts: Vec<String> =
                serde_json::Deserializer::from_str(final_stops.strip_prefix(&after).unwrap())
                    .into_iter()
                    .collect::<Result<_, _>>()
                    .unwrap();
            assert_eq!(prompts, [ordinary]);
            assert_eq!(
                fs::read(self.folder.join("raw-pastes")).unwrap(),
                wire.as_bytes()
            );
        }
    }

    /// A draft whose last glyph starts the second row of a 120-column pane.
    /// The mixed accented one does so whether it takes one cell or two. The
    /// ambiguous one wraps only in its wide form, and the accented one takes
    /// one row or two, so two deletions clear either of them.
    fn wide_draft(&self) -> String {
        if self.scenario.ends_with("-mixed") {
            format!("{}é", "界".repeat(58))
        } else if self.scenario.ends_with("-ambiguous") {
            format!("x{}é", "界".repeat(57))
        } else if self.scenario.ends_with("-accents") {
            "é".repeat(66)
        } else {
            "界".repeat(59)
        }
    }

    // Keys that leave an empty draft after deleting rows of wide or
    // ambiguous glyphs.
    fn utf8_line_deletions(&self) -> String {
        match self.scenario {
            // The typed letter fits the row the first deletion leaves,
            // whichever width the accented glyph takes.
            "idle-ctrl-u-utf8-retyped" => format!("x{}é\x15y\x15", "界".repeat(57)),
            // Two Backspaces leave only the first typed letter.
            "idle-ctrl-u-utf8-erased" => format!("x{}é\x15yzw\x7f\x7f\x15", "界".repeat(57)),
            // Backspace reaches the kept text: é at one cell, else an x.
            "idle-ctrl-u-utf8-prefix" => format!("{}éz\x15\x7fy\x15", "x".repeat(115)),
            // Backspace removes 界 if é takes one cell, else é: the typed
            // letters fit the first row either way.
            "idle-ctrl-u-utf8-straddle" => format!("{}é界z\x15\x7fyz\x15", "x".repeat(113)),
            // Every full row holds at least 58 of these glyphs, so seven
            // deletions clear 400 whatever their width.
            "idle-ctrl-u-utf8-long" => format!("{}{}", "é".repeat(400), "\x15".repeat(7)),
            // Backspace takes back the wide glyph typed after six deletions,
            // with either Backspace code. One more deletion clears the rest.
            "idle-ctrl-u-utf8-long-erased" => {
                format!("{}{}界\x7f\x15", "é".repeat(400), "\x15".repeat(6))
            }
            "idle-ctrl-u-utf8-long-erased-bs" => {
                format!("{}{}界\x08\x15", "é".repeat(400), "\x15".repeat(6))
            }
            // Four deletions clear these glyphs at one cell, so Enter submits
            // nothing. Keystrokes alone cannot rule out a two-cell row left.
            "idle-ctrl-u-utf8-guess" => format!("{}{}\x7f", "é".repeat(400), "\x15".repeat(6)),
            _ => format!("{}\x15\x15", self.wide_draft()),
        }
    }

    // Scenarios whose draft is cleared by deleting rows, after which an
    // ordinary prompt still gets its own Stop.
    fn deletes_rows(&self) -> bool {
        matches!(
            self.scenario,
            "idle-ctrl-u-at-limit" | "idle-ctrl-u-clipped"
        ) || self.scenario.starts_with("idle-ctrl-u-utf8")
    }

    fn enter_idle_draft(&self, raw: &Value, wire: &mut String) -> Option<Value> {
        let session = &raw["session"];
        let long_line;
        let retained;
        let (keys, draft) = match self.scenario {
            "idle-empty-enter" => ("", ""),
            "idle-feff-enter" => ("\u{feff}", "\u{feff}"),
            "idle-ctrl-u" => ("scratch\x15", ""),
            utf8 if utf8.starts_with("idle-ctrl-u-utf8") => {
                long_line = self.utf8_line_deletions();
                (long_line.as_str(), "")
            }
            "idle-ctrl-u-paste" => {
                // Replay the writes expected by the controller backpressure test.
                let manual = "\x1b[200~ratch\x1b[201~";
                for data in ["s", "c", manual] {
                    let args = json!({"id":session,"data":data});
                    call(&self.app, "session_write", args).unwrap();
                }
                wire.push_str(manual);
                ("\x15", "")
            }
            "idle-ctrl-u-exact" | "idle-ctrl-u-wide" => {
                let count = if self.scenario == "idle-ctrl-u-exact" {
                    116
                } else {
                    117
                };
                long_line = format!("{}\x15", "x".repeat(count));
                (long_line.as_str(), "")
            }
            "idle-ctrl-u-second-line" | "idle-ctrl-u-second-line-home" => {
                let home = if self.scenario.ends_with("-home") {
                    "\x01"
                } else {
                    ""
                };
                long_line = format!(" \n{}\x15{home}", " ".repeat(8193));
                retained = format!(" \n{}", " ".repeat(8120));
                (long_line.as_str(), retained.as_str())
            }
            "idle-ctrl-u-at-limit" | "idle-ctrl-u-clipped" => {
                let length = if self.scenario == "idle-ctrl-u-at-limit" {
                    8192
                } else {
                    8193
                };
                long_line = format!("{}\x15", " ".repeat(length));
                retained = " ".repeat(8120);
                (long_line.as_str(), retained.as_str())
            }
            "idle-ctrl-a" | "idle-ctrl-a-refused" => ("\x01", ""),
            _ => unreachable!(),
        };
        let retained_note = (self.scenario == "idle-ctrl-a-refused").then(|| {
            self.report_prompt(raw, 1, HookReport::Idle);
            self.save_note(None, 1, "note after empty Enter");
            let preview = self.prepare_notes();
            self.refuse_queued_note(raw, &preview);
            preview
        });
        call(
            &self.app,
            "session_write",
            json!({"id":session,"data":format!("{keys}\r")}),
        )
        .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while fs::read(self.folder.join("empty-enter-seen"))
            .ok()
            .as_deref()
            != Some(draft.as_bytes())
        {
            assert!(
                std::time::Instant::now() < deadline,
                "the PTY did not read empty Enter"
            );
            std::thread::yield_now();
        }
        retained_note
    }

    fn check_idle_enter(&self, raw: &Value, wire: &mut String) {
        let session = &raw["session"];
        let stops = self.folder.join("stopped-prompts");
        let mut before = fs::read_to_string(&stops).unwrap();
        let retained_note = self.enter_idle_draft(raw, wire);
        if self.scenario == "idle-ctrl-u-paste" {
            assert_eq!(fs::read_to_string(&stops).unwrap(), before);
            assert_eq!(
                fs::read(self.folder.join("raw-pastes")).unwrap(),
                wire.as_bytes()
            );
        }
        let fresh = if let Some(preview) = retained_note {
            assert_eq!(fs::read_to_string(&stops).unwrap(), before);
            assert!(!self.folder.join("raw-pastes").exists());
            assert_eq!(self.prepare_notes(), preview);
            preview
        } else {
            self.report_prompt(raw, 1, HookReport::Idle);
            self.save_note(None, 1, "note after empty Enter");
            self.prepare_notes()
        };
        let mut receipt = self.raw_receipt(raw, &fresh);
        if self.scenario == "idle-ctrl-u-utf8-guess" {
            // The guessed Enter holds notes past the next ordinary turn,
            // whose start may have been the guessed prompt's, until the CLI
            // reports no further start for QUEUE_SETTLE after its Stop.
            assert!(receipt.is_err());
            assert_eq!(fs::read_to_string(&stops).unwrap(), before);
            self.acknowledge(session, "ordinary after a guessed Enter");
            before = fs::read_to_string(&stops).unwrap();
            assert_eq!(self.prepare_notes(), fresh);
            assert!(self.raw_receipt(raw, &fresh).is_err());
            let quiet = std::time::Instant::now() + tauminus_app::QUEUE_SETTLE;
            while std::time::Instant::now() < quiet {
                std::thread::yield_now();
            }
            receipt = self.raw_receipt(raw, &fresh);
        }
        if receipt.is_err() {
            assert_eq!(self.prepare_notes(), fresh);
            assert_eq!(
                fs::read(self.folder.join("raw-pastes")).unwrap_or_default(),
                wire.as_bytes()
            );
            assert_eq!(fs::read_to_string(&stops).unwrap(), before);
            witness(format_args!(
                "Idle note refused: case={} saved={} note_bytes=0",
                self.scenario, fresh["notes"]
            ));
            if self.deletes_rows() {
                self.acknowledge(session, "ordinary after line deletion");
                let after_control = fs::read_to_string(&stops).unwrap();
                let control: String =
                    serde_json::from_str(after_control.strip_prefix(&before).unwrap()).unwrap();
                assert_eq!(control, "ordinary after line deletion");
                assert_eq!(self.prepare_notes(), fresh);
                witness(format_args!("Ordinary prompt Stop: {control}"));
            }
        }
        assert!(
            receipt
                .expect("empty Enter leaves the note eligible")
                .is_null()
        );
        self.verify_guarded_paste(raw, &fresh, wire, &Value::Null);
        assert_eq!(self.consume_notes(&fresh["notes"]), 1);
        assert_eq!(self.consume_notes(&fresh["notes"]), 0);
        assert!(self.prepare_notes().is_null());
        assert_eq!(fs::read_to_string(&stops).unwrap(), before);
        let prompt = fresh["payload"]
            .as_str()
            .unwrap()
            .trim_end_matches(['\r', '\n']);
        call(
            &self.app,
            "session_write",
            json!({"id":session,"data":"\r"}),
        )
        .unwrap();
        self.wait_for_ack(prompt);
        let after = fs::read_to_string(&stops).unwrap();
        let submitted: Vec<String> =
            serde_json::Deserializer::from_str(after.strip_prefix(&before).unwrap())
                .into_iter()
                .collect::<Result<_, _>>()
                .unwrap();
        assert_eq!(submitted, [prompt]);
        witness(format_args!(
            "Raw Stop witness {}",
            json!({"case":self.scenario,"stops":after.strip_prefix(&before),"wire":wire,"consumed":fresh["notes"]})
        ));
        if self.scenario == "idle-ctrl-u-paste" || self.deletes_rows() {
            self.acknowledge(session, "ordinary after line deletion");
            let after_control = fs::read_to_string(&stops).unwrap();
            let control: String =
                serde_json::from_str(after_control.strip_prefix(&after).unwrap()).unwrap();
            assert_eq!(control, "ordinary after line deletion");
            assert_eq!(
                fs::read(self.folder.join("raw-pastes")).unwrap(),
                wire.as_bytes()
            );
            witness(format_args!("Ordinary prompt Stop: {control}"));
        }
    }

    fn wrapped_submission(&self) -> Option<(String, String)> {
        let last = match self.scenario {
            "wrapped-ctrl-u-overlap" => {
                return Some((format!("{}\x15\r", "x".repeat(117)), "x".repeat(116)));
            }
            "wrapped-ctrl-e-overlap" => 'q',
            "wrapped-ctrl-e-utf8-overlap"
            | "wrapped-ctrl-a-e-utf8-overlap"
            | "wrapped-ctrl-a-left-e-utf8-overlap" => 'é',
            _ => return None,
        };
        let prompt = format!("{}\\{last}", "x".repeat(115));
        Some((format!("{prompt}{}\r", self.wrapped_edit_keys()), prompt))
    }

    fn submit_pending_turn(&self, session: &Value) -> (String, &'static str) {
        let write = |data: &str| {
            let args = json!({"id":session,"data":data});
            call(&self.app, "session_write", args).unwrap();
        };
        if self.scenario == "notes-split-paste" {
            // Same split as the 256 KiB queue case within the PTY editor's limit.
            let manual = "\x1b[200~ratch\rx\x1b[201~";
            let (head, tail) = manual.split_at(manual.len() - 1);
            for part in ["s", "c", head, tail, "\r"] {
                write(part);
            }
            ("scratch\rx".into(), manual)
        } else if self.scenario.starts_with("wrapped-ctrl-u-utf8") {
            // One deletion leaves the first row of 58 wide glyphs.
            write(&format!("{}\x15\r", self.wide_draft()));
            ("界".repeat(58), "")
        } else {
            write("wait for note check\r");
            ("wait for note check".into(), "")
        }
    }

    fn check_held_turn(&self, raw: &Value, note: &Value, frame: &str) -> &'static str {
        const MARKER: &str = "NOTE-READ-BARRIER";
        let stops = self.folder.join("stopped-prompts");
        let observe_stop = self.scenario == "notes-split-paste"
            || self.scenario.starts_with("wrapped-ctrl-u-utf8");
        let before = observe_stop.then(|| fs::read_to_string(&stops).unwrap());
        let (prompt, manual) = self.submit_pending_turn(&raw["session"]);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !self.folder.join("note-turn-pending").exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "missing ordinary turn"
            );
            std::thread::yield_now();
        }
        let captured = self.folder.join("raw-pastes");
        if manual.is_empty() {
            assert!(!captured.exists());
        } else {
            assert_eq!(fs::read(captured).unwrap(), manual.as_bytes());
        }
        assert!(self.raw_receipt(raw, note).is_err());
        assert!(self.write_note(raw, frame, &Value::Null).is_err());
        call(
            &self.app,
            "session_write",
            json!({"id":raw["session"],"data":MARKER}),
        )
        .unwrap();
        let observed = self.folder.join("pending-pane");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !observed.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "missing PTY read barrier"
            );
            std::thread::yield_now();
        }
        assert_eq!(fs::read(observed).unwrap(), MARKER.as_bytes());
        assert_eq!(&self.prepare_notes(), note);
        if let Some(before) = &before {
            assert_eq!(&fs::read_to_string(&stops).unwrap(), before);
        }
        fs::write(self.folder.join("release-note-stop"), []).unwrap();
        self.wait_for_ack(&prompt);
        if let Some(before) = before {
            let after = fs::read_to_string(stops).unwrap();
            let stopped = after.strip_prefix(&before).unwrap();
            assert_eq!(serde_json::from_str::<String>(stopped).unwrap(), prompt);
        }
        manual
    }

    pub(super) fn check_pending_note(&self, key: &Value, generation: &Value) {
        let raw = self.resume_raw(key, generation).unwrap();
        self.acknowledge(&raw["session"], "enable multiline input");
        self.report_prompt(&raw, 1, HookReport::Idle);
        self.save_note(None, 1, "note retained until Stop");
        let note = self.prepare_notes();
        assert!(self.raw_receipt(&raw, &note).unwrap().is_null());
        let frame = format!(
            "\x1b[200~{}\x1b[201~",
            note["payload"]
                .as_str()
                .unwrap()
                .trim_end_matches(['\r', '\n'])
        );
        if let Some((keys, submitted)) = self.wrapped_submission() {
            call(
                &self.app,
                "session_write",
                json!({"id":raw["session"],"data":keys}),
            )
            .unwrap();
            self.wait_for_ack(&submitted);
            assert!(self.folder.join("held-stop.json").exists());
            assert!(self.raw_receipt(&raw, &note).is_err());
            assert!(self.write_note(&raw, &frame, &Value::Null).is_err());
            assert!(!self.folder.join("raw-pastes").exists());
            assert_eq!(self.prepare_notes(), note);
        }
        let manual = self.check_held_turn(&raw, &note, &frame);
        let stopped = self.folder.join("stopped-prompts");
        let wide_row = self.scenario.starts_with("wrapped-ctrl-u-utf8");
        let before = wide_row.then(|| fs::read_to_string(&stopped).unwrap());
        self.report_prompt(&raw, 2, HookReport::Idle);
        assert!(self.raw_receipt(&raw, &note).unwrap().is_null());
        let mut wire = manual.to_owned();
        self.verify_guarded_paste(&raw, &note, &mut wire, &Value::Null);
        assert_eq!(wire, format!("{manual}{frame}"));
        assert_eq!(self.consume_notes(&note["notes"]), 1);
        assert_eq!(self.consume_notes(&note["notes"]), 0);
        assert!(self.prepare_notes().is_null());
        let body = note["payload"]
            .as_str()
            .unwrap()
            .trim_end_matches(['\r', '\n']);
        call(
            &self.app,
            "session_write",
            json!({"id":raw["session"],"data":"post-delivery marker\r"}),
        )
        .unwrap();
        let submitted = format!("{body}post-delivery marker");
        self.wait_for_ack(&submitted);
        let wrapped_utf8 = self.scenario.ends_with("-utf8-overlap") || wide_row;
        if wrapped_utf8 {
            let ordinary = "ordinary after wrapped edit";
            self.acknowledge(&raw["session"], ordinary);
            if let Some(before) = before {
                let after = fs::read_to_string(stopped).unwrap();
                let prompts: Vec<String> =
                    serde_json::Deserializer::from_str(after.strip_prefix(&before).unwrap())
                        .into_iter()
                        .collect::<Result<_, _>>()
                        .unwrap();
                assert_eq!(prompts, [submitted, ordinary.to_owned()]);
            }
        } else if !manual.is_empty() {
            self.acknowledge(&raw["session"], "ordinary after split paste");
        }
        self.report_prompt(&raw, 3, HookReport::Idle);
        self.save_note(None, 2, "next revision after delivery");
        let next = self.prepare_notes();
        assert_ne!(next["notes"], note["notes"]);
        assert!(self.raw_receipt(&raw, &next).unwrap().is_null());
        assert_eq!(
            fs::read(self.folder.join("raw-pastes")).unwrap(),
            wire.as_bytes()
        );
        if manual.is_empty() {
            witness(format_args!(
                "Post-Stop delivery: wire={wire:?} consumed={}",
                note["notes"]
            ));
        }
        if wrapped_utf8 || !manual.is_empty() {
            self.verify_guarded_paste(&raw, &next, &mut wire, &Value::Null);
            assert_eq!(self.consume_notes(&next["notes"]), 1);
            assert_eq!(self.consume_notes(&next["notes"]), 0);
            assert!(self.prepare_notes().is_null());
        }
        call(&self.app, "session_close", json!({"id":raw["session"]})).unwrap();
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
        if self.scenario == "overlap-mismatch" {
            assert!(self.raw_receipt(&raw, &preview).is_err());
            let write = self.write_note(&raw, "unexpected", &Value::Null);
            self.assert_no_note_bytes(&raw, &mut String::new());
            assert!(write.is_err());
            assert_eq!(self.prepare_notes(), preview);
        } else {
            // The CLI runs one turn at a time: the later prompt's Stop proves
            // the first turn ended too, as after an interrupt that sends no Stop.
            assert!(self.raw_receipt(&raw, &preview).unwrap().is_null());
            self.verify_guarded_paste(&raw, &preview, &mut String::new(), &Value::Null);
            assert_eq!(self.consume_notes(&preview["notes"]), 1);
            assert!(self.prepare_notes().is_null());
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
                    assert_eq!(
                        fs::read(self.folder.join("raw-pastes")).unwrap_or_default(),
                        b""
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
            .unwrap();
        };
        append();
        for _ in 0..8 {
            assert!(
                self.raw_receipt(raw, old).is_err(),
                "mutated checkpoint authorized a receipt"
            );
        }
        assert_eq!(
            fs::read(self.folder.join("raw-pastes")).unwrap_or_default(),
            b""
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
