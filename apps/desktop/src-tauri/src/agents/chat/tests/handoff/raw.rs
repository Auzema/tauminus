// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

impl Handoff<'_> {
    pub(super) fn resume_after_replay(&self, new_key: &Value, second: &Value) -> Value {
        let scenario = self.scenario;
        if let Err(error) = self.send(new_key, second, "after stale close") {
            panic!(
                "second peer refused: {error}, events {:?}, launches {:?}, receipts {:?}",
                self.events.try_iter().collect::<Vec<_>>(),
                fs::read_to_string(self.folder.join("launches")),
                fs::read_to_string(self.folder.join("accepted-by-peer"))
            );
        }
        assert!(self.assistant_for(second)["text"].as_str().is_some());
        let hold_answer = scenario == "new";
        let requested = if hold_answer {
            let agents = self.app.state::<AgentsState>();
            let key: AgentKeyView = serde_json::from_value(new_key.clone()).unwrap();
            let slot = agents.chats.slot(&key.try_into().unwrap()).unwrap();
            Some(tauri::async_runtime::block_on(async {
                let mut view = slot.view.lock().await;
                current(&mut view, second.as_str().unwrap())
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .raw_requested()
            }))
        } else {
            None
        };
        self.send(
            new_key,
            second,
            if hold_answer {
                "hold accepted answer"
            } else {
                "replay then exit"
            },
        )
        .unwrap();
        let resumed = std::thread::scope(|scope| {
            if let Some(requested) = requested {
                let folder = &self.folder;
                scope.spawn(move || {
                    wait_for_pending_raw(requested);
                    assert!(!folder.join("release-answer").exists());
                    fs::write(folder.join("release-answer"), []).unwrap();
                });
            }
            self.resume_raw(new_key, second).unwrap_or_else(|err| {
                panic!(
                    "second raw return failed in {scenario}: {err}; launches {:?}; receipts {:?}",
                    fs::read_to_string(self.folder.join("launches")),
                    fs::read_to_string(self.folder.join("accepted-by-peer"))
                )
            })
        });
        if hold_answer {
            let final_answer = self.assistant_for(second);
            assert_eq!(final_answer["text"], "final answer before raw");
        }
        resumed
    }

    pub(super) fn check_idle_close(&self, fresh: &Value, third: &Value) {
        wait_launches(&self.folder, 6);
        call(
            &self.app,
            "agent_chat_close",
            json!({"key":fresh,"generation":third}),
        )
        .unwrap();
        assert!(self.send(fresh, third, "after close").is_err());
        assert_eq!(
            fs::read_to_string(self.folder.join("launches"))
                .unwrap()
                .lines()
                .count(),
            6
        );
    }

    pub(super) fn check_oversized_history(&self, fresh: &Value, third: &Value, transcript: &Path) {
        let history = fs::OpenOptions::new().write(true).open(transcript).unwrap();
        history.set_len(16 * 1024 * 1024 + 1).unwrap();
        let raw_only = self.resume_raw(fresh, third).unwrap();
        self.acknowledge(&raw_only["session"], "raw after oversized chat history");
        assert_eq!(
            call(
                &self.app,
                "agent_chat_state",
                json!({"key":raw_only["key"]})
            )
            .unwrap()["available"],
            false
        );
        assert!(self.open(&raw_only["key"]).is_err());
        call(
            &self.app,
            "session_close",
            json!({"id":raw_only["session"]}),
        )
        .unwrap();
    }

    pub(super) fn resume_before_replay(&self, fresh: &Value, third: &Value) {
        let scenario = self.scenario;
        let held = (scenario == "new").then(|| {
            let agents = self.app.state::<AgentsState>();
            let key: AgentKeyView = serde_json::from_value(fresh.clone()).unwrap();
            let slot = agents.chats.slot(&key.try_into().unwrap()).unwrap();
            tauri::async_runtime::block_on(async {
                let mut view = slot.view.lock().await;
                let peer = current(&mut view, third.as_str().unwrap())
                    .unwrap()
                    .as_ref()
                    .unwrap();
                let receipt = peer.send("held".to_owned(), None).unwrap();
                wait_for_held(&self.folder);
                (
                    receipt,
                    peer.raw_requested(),
                    peer.send("queued behind held".to_owned(), None).unwrap(),
                )
            })
        });
        fs::write(self.folder.join("exit-on-raw"), []).unwrap();
        let outcome = std::thread::scope(|scope| {
            if let Some((receipt, requested, queued)) = held {
                let folder = &self.folder;
                scope.spawn(move || {
                    wait_for_pending_raw(requested);
                    assert_eq!(
                        fs::read_to_string(folder.join("launches"))
                            .unwrap()
                            .lines()
                            .count(),
                        6
                    );
                    fs::write(folder.join("release-replay"), []).unwrap();
                    assert!(
                        tauri::async_runtime::block_on(receipt)
                            .unwrap()
                            .unwrap()
                            .is_none()
                    );
                    assert!(tauri::async_runtime::block_on(queued).is_err());
                });
            }
            self.resume_raw(fresh, third)
        });
        if let Err(error) = &outcome {
            panic!("Fast raw resume was not acknowledged: {error}");
        }
        assert!(self.resume_raw(fresh, third).is_err());
        if scenario == "new" {
            assert_eq!(self.assistant_for(third)["text"], "final answer before raw");
            assert_eq!(
                fs::read_to_string(self.folder.join("received-held")).unwrap(),
                "held\n"
            );
        }
        call(
            &self.app,
            "agent_chat_close",
            json!({"key":fresh,"generation":third}),
        )
        .unwrap();
    }

    pub(super) fn check_launch_history(&self, conversation: &Value) {
        let scenario = self.scenario;
        wait_launches(&self.folder, 7);
        let launches = fs::read_to_string(self.folder.join("launches")).unwrap();
        let lines: Vec<_> = launches.lines().collect();
        let id = conversation.as_str().unwrap();
        assert_eq!(lines.len(), 7, "{launches}");
        assert!(lines[0].contains(&format!(
            "[{}][{id}]",
            if scenario == "resume" {
                "--resume"
            } else {
                "--session-id"
            }
        )));

        assert!(!self.folder.join("replacement-started").exists());
        assert!(lines[1].contains(&format!("[--resume][{id}]")));
        assert!(lines[2].starts_with(&format!(
            "[--permission-mode][default][--resume][{id}][--settings]"
        )));
        assert!(lines[3].contains(&format!("[--resume][{id}]")));
    }
}
