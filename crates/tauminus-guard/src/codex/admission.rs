// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Bind unguarded turns and human decisions to the thread the server verified.

use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::invalid;

#[derive(Default)]
pub(super) struct ThreadAdmission(State);

#[derive(Default)]
enum State {
    #[default]
    Closed,
    Opening {
        request: String,
        resume_id: Option<String>,
        observed: Option<Thread>,
    },
    Ready(Thread),
    Failed,
}

#[derive(PartialEq, Eq)]
struct Thread {
    id: String,
    cwd: PathBuf,
}

impl Thread {
    fn checked(id: &Value, settings: &Value, sandbox: &str) -> io::Result<Self> {
        let id = id
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(invalid)?;
        let cwd = settings["cwd"]
            .as_str()
            .map(Path::new)
            .filter(|cwd| cwd.is_absolute())
            .ok_or_else(invalid)?;
        if settings["approvalPolicy"] != "on-request"
            || settings["approvalsReviewer"] != "user"
            || settings[sandbox] != json!({"type":"readOnly","networkAccess":false})
            || settings
                .get("activePermissionProfile")
                .is_some_and(|profile| !profile.is_null() && profile["id"] != ":read-only")
        {
            return Err(invalid());
        }
        Ok(Self {
            id: id.to_owned(),
            cwd: cwd.to_owned(),
        })
    }
}

impl ThreadAdmission {
    pub(super) fn admits(&mut self, method: &str, id: &str, params: &Value) -> bool {
        if matches!(self.0, State::Failed) {
            return false;
        }
        match method {
            "thread/start" | "thread/resume" | "thread/fork" => {
                // The TUI can start an auxiliary thread for a title while the
                // interactive turn is waiting for human consent.
                if !matches!(self.0, State::Closed) || params["ephemeral"] == true {
                    return false;
                }
                let resume_id = if method == "thread/resume" {
                    let Some(target) = params["threadId"].as_str().filter(|id| !id.is_empty())
                    else {
                        return false;
                    };
                    Some(target.to_owned())
                } else {
                    None
                };
                self.0 = State::Opening {
                    request: id.to_owned(),
                    resume_id,
                    observed: None,
                };
                true
            }
            "turn/start" | "turn/steer" => self.cwd(&params["threadId"]).is_some(),
            "thread/settings/update" => false,
            _ => true,
        }
    }

    /// A different thread can start while the helper is reading config.
    pub(super) fn can_forward(&self, id: &str, message: &Value) -> bool {
        match message["method"].as_str() {
            Some("thread/start" | "thread/resume" | "thread/fork") => {
                matches!(&self.0, State::Opening { request, .. } if request == id)
            }
            Some("turn/start") => self.cwd(&message["params"]["threadId"]).is_some(),
            _ => false,
        }
    }

    pub(super) fn is_current(&self, id: &str) -> bool {
        matches!(&self.0, State::Ready(thread) if thread.id == id)
    }

    pub(super) fn cwd(&self, id: &Value) -> Option<&Path> {
        match &self.0 {
            State::Ready(thread) if id.as_str() == Some(&thread.id) => Some(&thread.cwd),
            _ => None,
        }
    }

    pub(super) fn closed(&mut self) -> io::Result<()> {
        self.0 = State::Failed;
        Err(invalid())
    }

    pub(super) fn settings_changed(&mut self, params: &Value) -> io::Result<()> {
        let Ok(observed) = Thread::checked(
            &params["threadId"],
            &params["threadSettings"],
            "sandboxPolicy",
        ) else {
            return self.closed();
        };
        match &mut self.0 {
            State::Ready(thread) if *thread == observed => Ok(()),
            State::Opening {
                resume_id,
                observed: pending,
                ..
            } if resume_id.as_ref().is_none_or(|id| *id == observed.id)
                && pending.as_ref().is_none_or(|thread| *thread == observed) =>
            {
                *pending = Some(observed);
                Ok(())
            }
            _ => self.closed(),
        }
    }

    pub(super) fn cancel(&mut self, id: &str) {
        if matches!(&self.0, State::Opening { request, .. } if request == id) {
            self.0 = State::Closed;
        }
    }

    pub(super) fn reply(&mut self, id: &str, message: &Value) -> io::Result<()> {
        let State::Opening {
            request,
            resume_id,
            observed,
        } = &mut self.0
        else {
            return Ok(());
        };
        if request != id {
            return Ok(());
        }
        let observed = observed.take();
        if message.get("error").is_some() {
            self.0 = State::Closed;
            return Ok(());
        }
        let result = &message["result"];
        let Ok(thread) = Thread::checked(&result["thread"]["id"], result, "sandbox") else {
            return self.closed();
        };
        if resume_id.as_ref().is_some_and(|id| *id != thread.id)
            || observed.is_some_and(|earlier| earlier != thread)
        {
            return self.closed();
        }
        self.0 = State::Ready(thread);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply() -> Value {
        json!({"result":{
            "approvalPolicy":"on-request", "approvalsReviewer":"user",
            "sandbox":{"type":"readOnly","networkAccess":false},
            "thread":{"id":"fixture"}, "cwd":std::env::temp_dir().join("work")
        }})
    }

    #[test]
    fn fresh_and_resumed_threads_must_report_human_read_only_permissions() {
        for method in ["thread/start", "thread/resume", "thread/fork"] {
            let mut gate = ThreadAdmission::default();
            let params = json!({"threadId":"fixture"});
            assert!(!gate.admits("turn/start", "2", &params));
            assert!(gate.admits(method, "1", &params));
            assert!(!gate.admits("turn/start", "2", &params));
            gate.reply("1", &reply()).unwrap();
            assert!(gate.admits("turn/start", "2", &params));
            assert!(!gate.admits("turn/steer", "3", &json!({"threadId":"other"})));
            assert!(!gate.admits("thread/settings/update", "4", &params));
            let pending = json!({"id":2,"method":"turn/start","params":params});
            assert!(gate.can_forward("2", &pending));
            assert!(gate.closed().is_err());
            assert!(!gate.can_forward("2", &pending));
        }
    }

    #[test]
    fn resume_admits_only_the_selected_saved_thread() {
        let mut gate = ThreadAdmission::default();
        let saved = json!({"threadId":"selected"});
        for missing in [Value::Null, json!({"threadId":""})] {
            assert!(!gate.admits("thread/resume", "1", &missing));
        }
        assert!(gate.admits("thread/resume", "1", &saved));
        assert!(gate.reply("1", &reply()).is_err());
        for id in ["fixture", "selected"] {
            assert!(!gate.admits("turn/start", "2", &json!({"threadId":id})));
        }

        let mut early = ThreadAdmission::default();
        assert!(early.admits("thread/resume", "1", &saved));
        let mut settings = reply()["result"].clone();
        settings["sandboxPolicy"] = settings["sandbox"].clone();
        let notice = json!({"threadId":"fixture","threadSettings":settings});
        assert!(early.settings_changed(&notice).is_err());
        assert!(!early.is_current("fixture"));

        // A fork returns a new thread ID by design.
        let mut fork = ThreadAdmission::default();
        assert!(fork.admits("thread/fork", "1", &saved));
        fork.reply("1", &reply()).unwrap();
        assert!(fork.admits("turn/start", "2", &json!({"threadId":"fixture"})));
    }

    #[test]
    fn background_threads_cannot_displace_a_pending_human_decision() {
        let mut gate = ThreadAdmission::default();
        assert!(!gate.admits("thread/start", "0", &json!({"ephemeral":true})));
        assert!(gate.admits("thread/start", "1", &Value::Null));
        gate.reply("1", &reply()).unwrap();
        let pending = json!({"method":"turn/start","params":{"threadId":"fixture"}});
        assert!(gate.can_forward("2", &pending));
        assert!(!gate.admits("thread/start", "3", &json!({"ephemeral":true})));
        assert!(!gate.admits("thread/resume", "4", &Value::Null));
        assert!(gate.is_current("fixture"));
        assert!(gate.can_forward("2", &pending));
        assert!(gate.closed().is_err());
        assert!(!gate.can_forward("2", &pending));
    }

    #[test]
    fn managed_constraints_must_be_known_and_absent() {
        assert!(super::super::no_requirements(&json!({"requirements":null})));
        assert!(!super::super::no_requirements(&json!({})));
        assert!(!super::super::no_requirements(&json!({"requirements":{
            "allowedApprovalsReviewers":["auto_review"]
        }})));
    }

    #[test]
    fn early_settings_must_match_the_opened_thread_and_unsafe_changes_are_terminal() {
        let mut settings = reply()["result"].clone();
        settings["sandboxPolicy"] = settings["sandbox"].clone();
        let notice = |settings: &Value| json!({"threadId":"fixture","threadSettings":settings});
        let mut gate = ThreadAdmission::default();
        assert!(gate.admits("thread/start", "1", &Value::Null));
        gate.settings_changed(&notice(&settings)).unwrap();
        gate.reply("1", &reply()).unwrap();
        assert!(gate.is_current("fixture"));
        settings["approvalsReviewer"] = json!("auto_review");
        assert!(gate.settings_changed(&notice(&settings)).is_err());
        assert!(!gate.is_current("fixture"));

        for close in [false, true] {
            let mut gate = ThreadAdmission::default();
            assert!(gate.admits("thread/resume", "2", &json!({"threadId":"fixture"})));
            let outcome = if close {
                gate.closed()
            } else {
                gate.settings_changed(&notice(&settings))
            };
            assert!(outcome.is_err());
            gate.reply("2", &reply()).unwrap();
            assert!(!gate.is_current("fixture"));
            assert!(!gate.admits("thread/start", "3", &Value::Null));
        }
    }

    #[test]
    fn an_incompatible_or_missing_thread_response_keeps_the_turn_closed() {
        for (field, value) in [
            ("approvalPolicy", json!("never")),
            ("approvalsReviewer", json!("auto_review")),
            ("approvalsReviewer", Value::Null),
            ("sandbox", json!({"type":"workspaceWrite"})),
            ("sandbox", json!({"type":"readOnly","networkAccess":true})),
            ("activePermissionProfile", json!({"id":":workspace"})),
            ("thread", Value::Null),
            ("cwd", json!("relative")),
        ] {
            let mut gate = ThreadAdmission::default();
            assert!(gate.admits("thread/resume", "1", &json!({"threadId":"fixture"})));
            let mut response = reply();
            response["result"][field] = value;
            assert!(gate.reply("1", &response).is_err(), "{field}");
            assert!(!gate.admits("turn/start", "2", &json!({"threadId":"fixture"})));
        }
    }
}
