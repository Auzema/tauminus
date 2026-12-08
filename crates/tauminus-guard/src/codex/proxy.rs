// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The proxy owns both RPC directions and releases an approval only after
//! matching it to a pending server request and the broker's current policy.

use std::collections::{HashMap, HashSet};
use std::io::{self, Cursor};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::ChildStdin;
use std::sync::mpsc::{Receiver, SyncSender};
use std::thread;

use serde_json::{Value, json};

use super::{Guard, Rules, WAIT, config_params, enabled_mcp, invalid, websocket, write_rpc};
use crate::{check, wire::Num};

const MAX_PENDING: usize = 64;
const MAX_CHECKS: usize = 8;
const INTERNAL: &str = "tauminus-config/";

pub(super) enum Event {
    Server(io::Result<Value>),
    Client(io::Result<websocket::Message>),
    Checked {
        id: String,
        sequence: u64,
        outcome: check::Outcome,
    },
}

pub(super) fn run(
    mut stream: UnixStream,
    input: ChildStdin,
    send: SyncSender<Event>,
    events: Receiver<Event>,
    guard: Guard,
    rules: Rules,
    initialized: Value,
) -> io::Result<()> {
    stream.set_read_timeout(Some(WAIT))?;
    stream.set_write_timeout(Some(WAIT))?;
    let mut reader = websocket::Reader::handshake(stream.try_clone()?)?;
    stream.set_read_timeout(None)?;
    let read = send.clone();
    thread::Builder::new().spawn(move || {
        loop {
            let message = reader.read();
            let done = message.is_err() || matches!(message, Ok(websocket::Message::Close(_)));
            if read.send(Event::Client(message)).is_err() || done {
                break;
            }
        }
    })?;
    let mut proxy = Proxy {
        input,
        stream: &mut stream,
        send,
        guard,
        rules,
        initialized: Some(initialized),
        ready: false,
        requests: HashSet::new(),
        preflight: HashMap::new(),
        approvals: HashMap::new(),
        checks: 0,
        sequence: 0,
    };
    for event in events {
        match event {
            Event::Server(message) => proxy.server(&message?)?,
            Event::Client(message) => match message? {
                websocket::Message::Text(bytes) => {
                    let value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
                    proxy.client(value)?;
                }
                websocket::Message::Ping(bytes) => websocket::write(proxy.stream, 10, &bytes)?,
                websocket::Message::Pong => {}
                websocket::Message::Close(bytes) => {
                    return websocket::write(proxy.stream, 8, &bytes);
                }
            },
            Event::Checked {
                id,
                sequence,
                outcome,
            } => proxy.checked(&id, sequence, outcome)?,
        }
    }
    Ok(())
}

struct Proxy<'a> {
    input: ChildStdin,
    stream: &'a mut UnixStream,
    send: SyncSender<Event>,
    guard: Guard,
    rules: Rules,
    initialized: Option<Value>,
    ready: bool,
    requests: HashSet<String>,
    preflight: HashMap<String, Value>,
    approvals: HashMap<String, Approval>,
    checks: usize,
    sequence: u64,
}

#[derive(Clone, Copy)]
enum Dialect {
    V2,
    Legacy,
}

struct Approval {
    id: Value,
    dialect: Dialect,
    phase: Phase,
}

enum Phase {
    Checking {
        sequence: u64,
        call: CommandCall,
        request: Value,
    },
    Command {
        call: CommandCall,
        revision: u64,
    },
    Rechecking {
        sequence: u64,
        revision: u64,
    },
    Patch,
}

#[derive(Clone)]
struct CommandCall {
    cwd: Option<String>,
    command: Option<String>,
}

impl Proxy<'_> {
    fn send_client(&mut self, message: &Value) -> io::Result<()> {
        websocket::write(
            self.stream,
            1,
            &serde_json::to_vec(message).map_err(|_| invalid())?,
        )
    }

    fn send_server(&mut self, message: &Value) -> io::Result<()> {
        write_rpc(&mut self.input, message)
    }

    fn reject_client(&mut self, message: &Value) -> io::Result<()> {
        match message.get("id").filter(|id| rpc_id(id).is_some()) {
            Some(id) => self.send_client(&rejected(id)),
            None => Ok(()),
        }
    }

    fn client(&mut self, mut message: Value) -> io::Result<()> {
        let id = message.get("id").and_then(rpc_id);
        let method = match message.get("method") {
            None => return id.map_or(Ok(()), |id| self.approval_response(&id, &message)),
            Some(method) => method.as_str().ok_or_else(invalid)?,
        };
        if message.get("result").is_some() || message.get("error").is_some() {
            return self.reject_client(&message);
        }
        match (method, id) {
            ("initialize", Some(_)) if self.initialized.is_some() => {
                let result = self.initialized.take().ok_or_else(invalid)?;
                self.send_client(&json!({"id":message["id"], "result":result}))
            }
            ("initialized", None) if self.initialized.is_none() => {
                self.ready = true;
                Ok(())
            }
            (method, Some(id)) if self.ready && client_method(method) => {
                if self.requests.len() >= MAX_PENDING || !self.requests.insert(id.clone()) {
                    return self.reject_client(&message);
                }
                let sandbox = match method {
                    "thread/start" | "thread/resume" | "thread/fork" => Some("sandbox"),
                    "turn/start" | "thread/settings/update" => Some("sandboxPolicy"),
                    _ => None,
                };
                if let Some(sandbox) = sandbox {
                    let Ok(cwd) = self.prepare(&mut message, sandbox) else {
                        self.requests.remove(&id);
                        return self.reject_client(&message);
                    };
                    self.sequence += 1;
                    let internal = format!("{INTERNAL}{}", self.sequence);
                    self.preflight.insert(internal.clone(), message);
                    self.send_server(&json!({"id":internal,"method":"config/read","params":cwd}))
                } else {
                    self.send_server(&message)
                }
            }
            _ => self.reject_client(&message),
        }
    }

    fn prepare(&self, message: &mut Value, sandbox: &str) -> io::Result<Value> {
        if message.get("params").is_none_or(Value::is_null) {
            message["params"] = json!({});
        }
        let params = message["params"].as_object_mut().ok_or_else(invalid)?;
        let cwd = match params.get("cwd") {
            Some(Value::String(cwd)) => Path::new(cwd),
            Some(Value::Null) | None => &self.rules.cwd,
            _ => return Err(invalid()),
        };
        self.rules.check(cwd)?;
        let config = config_params(cwd);
        params.insert("cwd".into(), config["cwd"].clone());
        for field in [
            "permissions",
            "config",
            "environments",
            "runtimeWorkspaceRoots",
            "selectedCapabilityRoots",
            "collaborationMode",
            "multiAgentMode",
            "dynamicTools",
            "history",
            "path",
            "experimentalPredictionMode",
        ] {
            params.remove(field);
        }
        params.insert("approvalPolicy".into(), json!("untrusted"));
        params.insert("approvalsReviewer".into(), json!("user"));
        if sandbox == "sandbox" {
            params.remove("sandboxPolicy");
            params.insert("sandbox".into(), json!("read-only"));
        } else {
            params.remove("sandbox");
            params.insert(
                "sandboxPolicy".into(),
                json!({"type":"readOnly","networkAccess":false}),
            );
        }
        Ok(config)
    }

    fn server(&mut self, message: &Value) -> io::Result<()> {
        let id = message.get("id").and_then(rpc_id);
        if let Some(method) = message.get("method") {
            return match (method.as_str(), id) {
                (Some(method), Some(id)) => self.server_request(method, id, message),
                (Some(method), None) if server_notification(method) && self.ready => {
                    if method == "serverRequest/resolved"
                        && let Some(id) = rpc_id(&message["params"]["requestId"])
                    {
                        self.approvals.remove(&id);
                    }
                    self.send_client(message)
                }
                _ => Ok(()),
            };
        }
        if let Some(internal) = message["id"].as_str().filter(|id| id.starts_with(INTERNAL)) {
            let Some(mut request) = self.preflight.remove(internal) else {
                return Err(invalid());
            };
            let sandbox = if matches!(
                request["method"].as_str(),
                Some("turn/start" | "thread/settings/update")
            ) {
                "sandboxPolicy"
            } else {
                "sandbox"
            };
            if enabled_mcp(&message["result"]).is_ok_and(|servers| servers.is_empty())
                && self.prepare(&mut request, sandbox).is_ok()
            {
                return self.send_server(&request);
            }
            if let Some(id) = rpc_id(&request["id"]) {
                self.requests.remove(&id);
            }
            return self.reject_client(&request);
        }
        if id.is_some_and(|id| self.requests.remove(&id)) {
            self.send_client(message)?;
        }
        Ok(())
    }

    fn server_request(&mut self, method: &str, id: String, message: &Value) -> io::Result<()> {
        let Some((dialect, command)) = (match method {
            "item/commandExecution/requestApproval" => Some((Dialect::V2, true)),
            "execCommandApproval" => Some((Dialect::Legacy, true)),
            "item/fileChange/requestApproval" => Some((Dialect::V2, false)),
            "applyPatchApproval" => Some((Dialect::Legacy, false)),
            _ => None,
        }) else {
            return self.send_server(&rejected(&message["id"]));
        };
        if !self.ready || self.approvals.contains_key(&id) || self.approvals.len() >= MAX_PENDING {
            return self.send_server(&decision(&message["id"], dialect, false));
        }
        let mut request = message.clone();
        if let Some(params) = request["params"].as_object_mut() {
            for key in [
                "proposedExecpolicyAmendment",
                "proposedNetworkPolicyAmendments",
                "grantRoot",
            ] {
                params.remove(key);
            }
            // Accept once or refuse on both command and fileChange requests.
            if params.contains_key("availableDecisions") {
                params.insert(
                    "availableDecisions".into(),
                    json!(["accept", "decline", "cancel"]),
                );
            }
        }
        let phase = if command {
            if self.checks >= MAX_CHECKS {
                return self.send_server(&decision(&message["id"], dialect, false));
            }
            let call = CommandCall::from_params(&message["params"]);
            let sequence = self.check(id.clone(), call.clone(), 0, false)?;
            Phase::Checking {
                sequence,
                call,
                request,
            }
        } else {
            self.send_client(&request)?;
            Phase::Patch
        };
        self.approvals.insert(
            id,
            Approval {
                id: message["id"].clone(),
                dialect,
                phase,
            },
        );
        Ok(())
    }

    fn approval_response(&mut self, id: &str, message: &Value) -> io::Result<()> {
        let Some(approval) = self.approvals.get(id) else {
            return Ok(());
        };
        if matches!(
            approval.phase,
            Phase::Checking { .. } | Phase::Rechecking { .. }
        ) {
            return Ok(());
        }
        let mut approval = self.approvals.remove(id).ok_or_else(invalid)?;
        let accepted = message.get("error").is_none() && accepts(&message["result"]["decision"]);
        if accepted && let Phase::Command { call, revision } = approval.phase {
            if self.checks >= MAX_CHECKS {
                return self.send_server(&decision(&approval.id, approval.dialect, false));
            }
            let sequence = self.check(id.to_owned(), call, revision, true)?;
            approval.phase = Phase::Rechecking { sequence, revision };
            self.approvals.insert(id.to_owned(), approval);
            return Ok(());
        }
        self.send_server(&decision(&approval.id, approval.dialect, accepted))
    }

    fn check(
        &mut self,
        id: String,
        call: CommandCall,
        expected: u64,
        probe: bool,
    ) -> io::Result<u64> {
        let mut guard = self.guard.clone();
        guard.args.probe = probe;
        guard.args.revision = Some(Num(expected));
        self.sequence += 1;
        let sequence = self.sequence;
        let send = self.send.clone();
        thread::Builder::new().spawn(move || {
            let input = json!({"cwd":call.cwd,"tool_input":{"command":call.command}});
            let outcome = check::run(&guard.args, Cursor::new(input.to_string()), &guard.env);
            let _ = send.send(Event::Checked {
                id,
                sequence,
                outcome,
            });
        })?;
        self.checks += 1;
        Ok(sequence)
    }

    fn checked(&mut self, id: &str, sequence: u64, outcome: check::Outcome) -> io::Result<()> {
        self.checks -= 1;
        let Some(mut approval) = self.approvals.remove(id) else {
            return Ok(());
        };
        match approval.phase {
            Phase::Checking {
                sequence: check,
                call,
                request,
            } if check == sequence => {
                if let check::Outcome::AllowAt(revision) = outcome {
                    self.send_client(&request)?;
                    approval.phase = Phase::Command { call, revision };
                } else {
                    return self.send_server(&decision(&approval.id, approval.dialect, false));
                }
            }
            Phase::Rechecking {
                sequence: check,
                revision,
            } if check == sequence => {
                return self.send_server(&decision(
                    &approval.id,
                    approval.dialect,
                    outcome == check::Outcome::AllowAt(revision),
                ));
            }
            _ => {}
        }
        self.approvals.insert(id.to_owned(), approval);
        Ok(())
    }
}

impl CommandCall {
    fn from_params(params: &Value) -> Self {
        let cwd = params["cwd"]
            .as_str()
            .filter(|path| Path::new(path).is_absolute())
            .map(str::to_owned);
        let command = match &params["command"] {
            Value::String(command) if !command.trim().is_empty() => Some(command.clone()),
            Value::Array(words) if !words.is_empty() => words
                .iter()
                .map(|word| {
                    let word = word.as_str()?;
                    if !word.is_empty()
                        && word
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"/._-+:=@".contains(&c))
                    {
                        Some(word.to_owned())
                    } else {
                        Some(format!("'{}'", word.replace('\'', r"'\''")))
                    }
                })
                .collect::<Option<Vec<_>>>()
                .map(|words| words.join(" ")),
            _ => None,
        };
        Self { cwd, command }
    }
}

fn rpc_id(value: &Value) -> Option<String> {
    if value.as_i64().is_some()
        || value
            .as_str()
            .is_some_and(|id| id.len() <= 128 && !id.starts_with(INTERNAL))
    {
        return Some(value.to_string());
    }
    None
}

fn accepts(decision: &Value) -> bool {
    const AMENDMENTS: &[&str] = &[
        "acceptWithExecpolicyAmendment",
        "applyNetworkPolicyAmendment",
        "approved_execpolicy_amendment",
        "network_policy_amendment",
    ];
    matches!(
        decision.as_str(),
        Some("accept" | "acceptForSession" | "approved" | "approved_for_session")
    ) || AMENDMENTS.iter().any(|key| decision.get(key).is_some())
}

fn decision(id: &Value, dialect: Dialect, allow: bool) -> Value {
    let answer = match (dialect, allow) {
        (Dialect::V2, true) => json!("accept"),
        (Dialect::V2, false) => json!("decline"),
        (Dialect::Legacy, true) => json!("approved"),
        (Dialect::Legacy, false) => {
            json!({"denied":{"rejection":"Tauminus guard declined approval"}})
        }
    };
    json!({"id":id,"result":{"decision":answer}})
}

fn rejected(id: &Value) -> Value {
    json!({"id":id,"error":{"code":-32600,"message":"Tauminus guard refused this request"}})
}

fn client_method(method: &str) -> bool {
    matches!(
        method,
        "account/read"
            | "account/bedrock/checkGovCloudRequirements"
            | "account/rateLimits/read"
            | "model/list"
            | "hooks/list"
            | "config/read"
            | "configRequirements/read"
            | "collaborationMode/list"
            | "skills/list"
            | "plugin/installed"
            | "thread/start"
            | "thread/resume"
            | "thread/fork"
            | "thread/list"
            | "thread/loaded/list"
            | "thread/read"
            | "thread/name/set"
            | "thread/unsubscribe"
            | "thread/settings/update"
            | "thread/turns/list"
            | "thread/items/list"
            | "turn/start"
            | "turn/interrupt"
            | "turn/steer"
    )
}

fn server_notification(method: &str) -> bool {
    matches!(
        method,
        "error"
            | "warning"
            | "configWarning"
            | "deprecationNotice"
            | "serverRequest/resolved"
            | "thread/started"
            | "thread/status/changed"
            | "thread/closed"
            | "thread/settings/updated"
            | "thread/name/updated"
            | "thread/tokenUsage/updated"
            | "turn/started"
            | "turn/completed"
            | "turn/plan/updated"
            | "turn/diff/updated"
            | "item/started"
            | "item/completed"
            | "item/agentMessage/delta"
            | "item/plan/delta"
            | "item/commandExecution/outputDelta"
            | "item/commandExecution/terminalInteraction"
            | "item/fileChange/outputDelta"
            | "item/fileChange/patchUpdated"
            | "item/reasoning/summaryTextDelta"
            | "item/reasoning/summaryPartAdded"
            | "item/reasoning/textDelta"
            | "account/updated"
            | "account/rateLimits/updated"
            | "model/rerouted"
    )
}
