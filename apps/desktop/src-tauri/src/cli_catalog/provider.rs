// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Export only display fields. Never forward auth records, diagnostics or generated text.
use serde::Serialize;
use serde_json::Value;
use tauminus_app::ports::ExecOutput;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Info {
    pub(super) signed_in: &'static str,
    account: Option<String>,
    plan: Option<String>,
    usage: Option<String>,
    balance: Option<String>,
    pub(super) models: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) astra_persistent_fast: bool,
    note: &'static str,
    can_check: bool,
    #[serde(skip)]
    partial: bool,
}

#[derive(Serialize)]
pub(super) struct ModelCheck {
    status: &'static str,
    note: &'static str,
}

pub(super) fn valid_model(value: &str) -> bool {
    value.len() <= 180
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-:+/@".contains(&c))
        && !value.contains("..")
        && !value.contains("//")
        && !value.ends_with('/')
}

fn email(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    let (user, domain) = text.split_once('@')?;
    (text.len() <= 180
        && !user.is_empty()
        && domain.contains('.')
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_+".contains(&b))
        && domain
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b)))
    .then(|| text.to_owned())
}

fn plan(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    (text.len() <= 48
        && !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" -_".contains(&b)))
    .then(|| text.to_owned())
}

fn amount(text: &str) -> Option<String> {
    (text.len() <= 20
        && text.as_bytes().first().is_some_and(u8::is_ascii_digit)
        && text.bytes().all(|c| c.is_ascii_digit() || c == b'.')
        && text.parse::<f64>().is_ok())
    .then(|| text.to_owned())
}

fn credits(value: &Value) -> Option<String> {
    if value["unlimited"] == true {
        return Some("Unlimited".into());
    }
    let v = &value["balance"];
    amount(v.as_str().unwrap_or(&v.to_string())).map(|n| format!("{n} credits"))
}

// Use the selected host's own model record. Availability on another host, or
// separate models advertising one capability each, does not qualify.
fn supports_astra_preset(model: &Value) -> bool {
    let supports = |field: &str, key: &str, choice: &str| {
        model[field]
            .as_array()
            .is_some_and(|values| values.iter().any(|value| value[key] == choice))
    };
    model["hidden"] != true
        && supports("supportedReasoningEfforts", "reasoningEffort", "persistent")
        && supports("serviceTiers", "id", "priority")
}

fn stdout(output: &ExecOutput) -> &str {
    std::str::from_utf8(&output.stdout).unwrap_or("").trim()
}

// Codex app-server stdio JSON-RPC. No thread or turn is created. A catalog-only check
// omits both account calls. Do not refresh the login or request auth material.
pub(super) fn codex_input(account: bool) -> Vec<u8> {
    let mut lines = vec![
        r#"{"id":1,"method":"initialize","params":{"clientInfo":{"name":"tauminus","title":"Tauminus","version":"1"}}}"#,
        r#"{"method":"initialized"}"#,
        r#"{"id":2,"method":"model/list","params":{"limit":100}}"#,
    ];
    if account {
        lines.extend([
            r#"{"id":3,"method":"account/read","params":{"refreshToken":false}}"#,
            r#"{"id":4,"method":"account/rateLimits/read","params":{}}"#,
        ]);
    }
    lines.push("");
    lines.join("\n").into_bytes()
}

impl Info {
    pub(super) fn new(command: &str) -> Self {
        let (can_check, note) = match command {
            "codex" => (
                true,
                "Codex reports models, account and limits when available. Limits show the percentage used.",
            ),
            "claude" => (
                true,
                "Claude Code reports sign-in and subscription. Enter a model ID or alias to test it.",
            ),
            "opencode" => (
                true,
                "OpenCode lists provider/model IDs. Local costs cover the last 30 days.",
            ),
            "agy" => (
                true,
                "Antigravity reports models and quota where supported by the installed CLI.",
            ),
            "ollama" => (
                false,
                "Ollama lists installed models. Checking the list does not download a model.",
            ),
            _ => (
                false,
                "Use this command's own interface for account and model details.",
            ),
        };
        Self {
            signed_in: "unknown",
            account: None,
            plan: None,
            usage: None,
            balance: None,
            models: Vec::new(),
            astra_persistent_fast: false,
            note,
            can_check,
            partial: false,
        }
    }

    fn model(&mut self, id: &str) {
        if !valid_model(id) {
            self.partial = true;
        } else if self.models.len() >= 2048 {
            self.partial = true;
            self.note = "Showing the first 2,048 models reported by this CLI.";
        } else if !self.models.iter().any(|item| item == id) {
            self.models.push(id.to_owned());
        }
    }

    pub(super) fn models(&mut self, output: &ExecOutput, command: &str) {
        if output.code != Some(0) {
            self.note = "The CLI could not list models. Check the account and installed version.";
            return;
        }
        for line in stdout(output)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            match command {
                "opencode" if line.contains('/') => self.model(line),
                "ollama" => {
                    let mut fields = line.split_whitespace();
                    if let (Some(id), Some(hash)) = (fields.next(), fields.next())
                        && hash.len() == 12
                        && hash.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        self.model(id);
                    }
                }
                "agy" => {
                    // The text table can put the display name before the selectable ID.
                    if let Some(id) = line
                        .split_whitespace()
                        .map(|field| field.trim_matches(['(', ')', '[', ']', ',']))
                        .find(|id| {
                            ["gemini-", "claude-", "gpt-"]
                                .iter()
                                .any(|prefix| id.starts_with(prefix))
                        })
                    {
                        self.model(id);
                    } else {
                        self.partial = true;
                    }
                }
                _ => self.partial = true,
            }
        }
        if self.models.is_empty() {
            self.note = "No model IDs were reported. Check the installed CLI for available models.";
        }
    }

    pub(super) fn check(&self, model: &str) -> ModelCheck {
        if self.models.iter().any(|id| id == model) {
            ModelCheck {
                status: "available",
                note: "Listed by the CLI. Access and quota have not been tested.",
            }
        } else if self.partial || self.models.is_empty() {
            ModelCheck {
                status: "unknown",
                note: "The CLI did not return a complete catalog. No prompt was sent.",
            }
        } else {
            ModelCheck {
                status: "unavailable",
                note: "This model was not listed by the CLI. No prompt was sent.",
            }
        }
    }

    pub(super) fn claude(&mut self, output: &ExecOutput) {
        let Ok(data) = serde_json::from_slice::<Value>(&output.stdout) else {
            return;
        };
        match data["loggedIn"].as_bool() {
            Some(true) if output.code == Some(0) => {
                self.signed_in = "signedIn";
                self.account = email(&data["email"]);
                self.plan = plan(&data["subscriptionType"]);
            }
            Some(false) => self.signed_in = "signedOut",
            _ => {}
        }
    }

    pub(super) fn codex_login(&mut self, output: &ExecOutput) {
        let stderr = std::str::from_utf8(&output.stderr).unwrap_or("");
        for line in stdout(output).lines().chain(stderr.lines()).map(str::trim) {
            if line.starts_with("Logged in") && output.code == Some(0) {
                self.signed_in = "signedIn";
            } else if line == "Not logged in" {
                self.signed_in = "signedOut";
            }
        }
    }

    pub(super) fn codex(&mut self, output: &ExecOutput) {
        for line in stdout(output).lines() {
            let Ok(reply) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let Some(result) = reply.get("result") else {
                continue;
            };
            match reply["id"].as_u64() {
                Some(2) => {
                    self.partial = !result["nextCursor"].is_null();
                    for model in result["data"].as_array().into_iter().flatten() {
                        if let Some(id) = model["model"].as_str().or_else(|| model["id"].as_str()) {
                            self.model(id);
                            if id == super::ASTRA_MODEL && supports_astra_preset(model) {
                                self.astra_persistent_fast = true;
                            }
                        }
                    }
                }
                Some(3) => {
                    let Some(account) = result.get("account") else {
                        continue;
                    };
                    if account.is_object() {
                        self.signed_in = "signedIn";
                        self.account = email(&account["email"]);
                        self.plan = plan(&account["planType"]);
                    } else if account.is_null() && result["requiresOpenaiAuth"] == true {
                        self.signed_in = "signedOut";
                    }
                }
                Some(4) => {
                    let limits = &result["rateLimits"];
                    let mut usage = Vec::new();
                    for name in ["primary", "secondary"] {
                        let window = &limits[name];
                        if let Some(used) = window["usedPercent"].as_u64().filter(|p| *p <= 100) {
                            let period = match window["windowDurationMins"].as_u64() {
                                Some(300) => "5 hours",
                                Some(10080) => "Week",
                                _ => name,
                            };
                            usage.push(format!("{period} {used}%"));
                        }
                    }
                    if !usage.is_empty() {
                        self.usage = Some(usage.join(", "));
                    }
                    self.balance = credits(&limits["credits"]);
                }
                _ => {}
            }
        }
    }

    pub(super) fn agy_usage(&mut self, output: &ExecOutput) {
        if output.code != Some(0) {
            return;
        }
        let Ok(data) = serde_json::from_slice::<Value>(&output.stdout) else {
            return;
        };
        self.account = email(&data["email"]).or_else(|| email(&data["account"]["email"]));
        self.plan = plan(&data["plan"]).or_else(|| plan(&data["tier"]));
        self.balance = credits(&data["credits"]);
        self.usage = data["quota"]["remainingFraction"]
            .as_f64()
            .filter(|n| (0.0..=1.0).contains(n))
            .map(|n| format!("{:.0}% remaining", n * 100.0))
            .or_else(|| grouped_quota(&data))
            .or_else(|| quota_rows(&data));
        if self.account.is_some() || self.usage.is_some() || self.balance.is_some() {
            self.signed_in = "signedIn";
            if self.account.is_none() {
                self.note = "Antigravity reports quota for the active login but does not expose the account email here.";
            }
        }
    }

    pub(super) fn stats(&mut self, output: &ExecOutput) {
        if output.code == Some(0) {
            for line in stdout(output).lines() {
                if let Some((_, suffix)) = line.split_once("Total Cost")
                    && let Some(cost) = suffix
                        .trim_start_matches([' ', ':', '│', '┃', '|'])
                        .strip_prefix('$')
                    && let Some(n) = amount(cost.trim_end_matches([' ', '│', '┃', '|']))
                {
                    self.usage = Some(format!("${n} in 30 days"));
                    break;
                }
            }
        }
    }
}

// Only export recognized product and window labels. Both the structured groups
// and the fallback table can contain other account-specific display text.
fn quota_group(label: &str) -> Option<&'static str> {
    let label = label.to_ascii_lowercase();
    if label.contains("gemini") {
        Some("Gemini")
    } else if label.contains("claude") && label.contains("gpt") {
        Some("Claude/GPT")
    } else if label.contains("claude") {
        Some("Claude")
    } else if label.contains("gpt") {
        Some("GPT")
    } else {
        None
    }
}

fn quota_period(label: &str) -> &'static str {
    let label = label.to_ascii_lowercase();
    if label.contains("week") {
        " weekly"
    } else if ["5h", "5 h", "5-hour", "five hour"]
        .iter()
        .any(|s| label.contains(s))
    {
        " 5h"
    } else {
        ""
    }
}

fn grouped_quota(data: &Value) -> Option<String> {
    let mut rows = Vec::new();
    for group in data["command"]["data"]["groups"].as_array()?.iter().take(8) {
        let Some(name) = group["name"].as_str().and_then(quota_group) else {
            continue;
        };
        for bucket in group["buckets"].as_array().into_iter().flatten().take(4) {
            let Some(n) = bucket["remaining_fraction"]
                .as_f64()
                .filter(|n| (0.0..=1.0).contains(n))
            else {
                continue;
            };
            let period = bucket["name"]
                .as_str()
                .or_else(|| bucket["window"].as_str())
                .map_or("", quota_period);
            rows.push(format!("{name}{period} {:.0}% remaining", n * 100.0));
        }
    }
    (!rows.is_empty()).then(|| rows.join(", "))
}

fn quota_rows(data: &Value) -> Option<String> {
    let table = data["response"]
        .as_str()
        .or_else(|| data["result"].as_str())
        .or_else(|| data.as_str())?;
    let mut rows = Vec::new();
    let mut group = None;
    for line in table.lines().take(80) {
        group = quota_group(line).or(group);
        let Some(name) = group else { continue };
        let Some((before, _)) = line.split_once('%') else {
            continue;
        };
        let Some(percent) = before
            .split_whitespace()
            .next_back()
            .and_then(|s| s.parse::<u8>().ok())
            .filter(|n| *n <= 100)
        else {
            continue;
        };
        let period = quota_period(line);
        if line.to_ascii_lowercase().contains("used") {
            continue;
        }
        rows.push(format!("{name}{period} {percent}% remaining"));
        if rows.len() == 6 {
            break;
        }
    }
    (!rows.is_empty()).then(|| rows.join(", "))
}

const LIMITED: ModelCheck = ModelCheck {
    status: "limited",
    note: "The CLI reported a quota, credit or rate limit.",
};
const UNAVAILABLE: ModelCheck = ModelCheck {
    status: "unavailable",
    note: "The CLI refused the model or account. Check sign-in and the model ID.",
};
const UNKNOWN: ModelCheck = ModelCheck {
    status: "unknown",
    note: "The CLI did not confirm the test. Check the connection and account before retrying.",
};

fn failure_message(detail: &str) -> Option<ModelCheck> {
    let text = detail.to_ascii_lowercase();
    let has = |terms: &[&str]| terms.iter().any(|term| text.contains(term));
    let mut codes = text.split(|c: char| !c.is_ascii_alphanumeric());
    if codes.clone().any(|code| matches!(code, "402" | "429"))
        || has(&[
            "quota",
            "rate limit",
            "rate_limit",
            "ratelimit",
            "insufficient credits",
            "insufficient_credits",
            "insufficient balance",
            "out of credits",
            "credit balance is too low",
            "payment required",
        ])
    {
        Some(LIMITED)
    } else if codes.any(|code| matches!(code, "401" | "403" | "404"))
        || has(&[
            "model not found",
            "modelnotfound",
            "unknown model",
            "invalid model",
            "model_not_found",
            "providerautherror",
            "invalid_api_key",
            "unauthorized",
            "not authorized",
            "not logged in",
        ])
    {
        Some(UNAVAILABLE)
    } else {
        None
    }
}

// OpenCode can report an API error and exit successfully. Never classify the
// serialized event as a whole: session IDs, timestamps and generated text can
// all happen to contain a status code.
fn opencode_error(event: &Value) -> ModelCheck {
    let error = &event["error"];
    let data = &error["data"];
    for status in [
        &data["statusCode"],
        &error["statusCode"],
        &event["statusCode"],
        &data["code"],
        &error["code"],
    ] {
        match status.as_u64().or_else(|| status.as_str()?.parse().ok()) {
            Some(402 | 429) => return LIMITED,
            Some(401 | 403 | 404) => return UNAVAILABLE,
            _ => {}
        }
    }
    [
        &error["name"],
        &data["code"],
        &error["code"],
        &data["type"],
        &error["type"],
        &data["message"],
        &error["message"],
        &event["message"],
        error,
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .find_map(failure_message)
    .unwrap_or(UNKNOWN)
}

fn expected_reply(text: &str) -> bool {
    text.trim().trim_end_matches('.').eq_ignore_ascii_case("OK")
}

pub(super) fn test_result(command: &str, output: &ExecOutput) -> ModelCheck {
    let mut confirmed = false;
    for line in stdout(output).lines() {
        if command != "opencode" {
            confirmed |= expected_reply(line);
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match event["type"].as_str() {
            Some("error") => return opencode_error(&event),
            Some("text") => {
                confirmed |= event["part"]["text"].as_str().is_some_and(expected_reply);
            }
            _ => {}
        }
    }
    if output.code != Some(0) {
        if let Some(failure) = failure_message(&String::from_utf8_lossy(&output.stderr)) {
            return failure;
        }
        if command != "opencode" {
            return failure_message(stdout(output)).unwrap_or(UNKNOWN);
        }
        return UNKNOWN;
    }
    if confirmed {
        return ModelCheck {
            status: "available",
            note: "The CLI returned the expected test reply.",
        };
    }
    UNKNOWN
}
