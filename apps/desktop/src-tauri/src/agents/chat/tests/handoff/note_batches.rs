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
        self.send(key, generation, "grow saved transcript").unwrap();
        self.assistant_for(generation);
        assert!(fs::metadata(transcript).unwrap().len() > 16 * 1024 * 1024);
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
