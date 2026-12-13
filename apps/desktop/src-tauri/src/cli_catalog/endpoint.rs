// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Explicit OpenAI-compatible checks. The provider login is ephemeral and never
//! written to the catalog, files, CLI arguments, tracing or error messages.
use super::{CommandError, failed, invalid, valid_model};
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use zeroize::Zeroizing;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Provider {
    base_url: String,
    api_key: Option<String>,
    model: Option<String>,
}

fn destination(base: &str, test: bool) -> Result<Url, CommandError> {
    if base.len() > 1500
        || base.chars().any(char::is_whitespace)
        || base.contains(['\\', '@', '?', '#'])
    {
        return Err(invalid());
    }
    let mut url = Url::parse(base).map_err(|_| invalid())?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !url.has_host()
        || !(url.scheme() == "https" || (local && url.scheme() == "http"))
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(failed(
            "Use an HTTPS base URL or HTTP on localhost. Keep the key out of the URL.",
        ));
    }
    let mut parts = url.path_segments_mut().map_err(|_| invalid())?;
    parts.pop_if_empty();
    if test {
        parts.extend(["chat", "completions"]);
    } else {
        parts.push("models");
    }
    drop(parts);
    Ok(url)
}

fn result(status: &str, note: &str, models: &[&str]) -> String {
    json!({"status":status,"note":note,"models":models}).to_string()
}

fn summarize(status: StatusCode, test: bool, data: &Value) -> String {
    if !status.is_success() || !data["error"].is_null() {
        let code = data
            .pointer("/error/code")
            .and_then(Value::as_str)
            .unwrap_or("");
        if matches!(status.as_u16(), 402 | 429)
            || matches!(
                code,
                "insufficient_quota" | "insufficient_credits" | "rate_limit_exceeded"
            )
        {
            return result(
                "limited",
                "Quota, credit or rate limit reached. Check this provider.",
                &[],
            );
        }
        let note = match status.as_u16() {
            401 | 403 => "The provider refused this key or model.",
            404 => "Endpoint or model not found. Check the base URL, including any /v1 prefix.",
            400 | 422 => "Request rejected. This model may need another API format.",
            _ => "The provider returned an error. Check its API format and availability.",
        };
        return result("unavailable", note, &[]);
    }
    if test {
        return if data
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            result("available", "The model returned a chat response.", &[])
        } else {
            result(
                "unknown",
                "Connected, but no chat content was returned.",
                &[],
            )
        };
    }
    let Some(rows) = data["data"]
        .as_array()
        .or_else(|| data["models"].as_array())
        .or_else(|| data.as_array())
    else {
        return result(
            "unknown",
            "Connected, but the endpoint did not return a model list.",
            &[],
        );
    };
    let mut models = rows
        .iter()
        .filter_map(|row| {
            row["id"]
                .as_str()
                .or_else(|| row["name"].as_str())
                .or_else(|| row.as_str())
        })
        .filter(|id| valid_model(id))
        .take(2048)
        .collect::<Vec<_>>();
    models.sort_unstable();
    models.dedup();
    result(
        "available",
        if models.is_empty() {
            "API connected. No selectable models were listed."
        } else {
            "API connected. Model access has not been tested."
        },
        &models,
    )
}

pub(super) async fn check(p: Provider) -> Result<String, CommandError> {
    let key = Zeroizing::new(p.api_key.unwrap_or_default());
    if key.len() > 4096
        || !key.bytes().all(|b| b.is_ascii_graphic())
        || p.model.as_deref().is_some_and(|m| !valid_model(m))
    {
        return Err(invalid());
    }
    let test = p.model.is_some();
    let url = destination(&p.base_url, test)?;
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(6))
        .timeout(Duration::from_secs(25))
        .build()
        .map_err(|_| failed("The provider client is unavailable."))?;
    let mut request = if let Some(model) = p.model {
        client.post(url).json(&json!({"model":model,"messages":[{"role":"user","content":"Reply OK."}],"max_tokens":32,"stream":false}))
    } else {
        client.get(url)
    };
    if !key.is_empty() {
        request = request.bearer_auth(key.as_str());
    }
    let mut response = request.send().await.map_err(|_| {
        failed("Could not reach this API. Check the URL, connection and certificate.")
    })?;
    let status = response.status();
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| failed("The provider response ended early."))?
    {
        if body.len() + chunk.len() > 2 * 1024 * 1024 {
            return Err(failed("The provider response exceeds 2 MiB."));
        }
        body.extend_from_slice(&chunk);
    }
    let data = serde_json::from_slice(&body).unwrap_or(Value::Null);
    Ok(summarize(status, test, &data))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uses_exact_base_without_redirect_or_auth_in_url() {
        for bad in [
            "http://example.org",
            "https://key@example.org",
            "https://example.org?token=x",
            "file:///tmp",
            "https://example.org#key",
        ] {
            assert!(destination(bad, false).is_err());
        }
        assert_eq!(
            destination("https://example.org/api/v1/", false)
                .unwrap()
                .as_str(),
            "https://example.org/api/v1/models"
        );
        assert_eq!(
            destination("http://localhost:8080/v1", true)
                .unwrap()
                .path(),
            "/v1/chat/completions"
        );
    }
    #[test]
    fn only_public_model_ids_leave_the_adapter() {
        let raw = json!({"data":[{"id":"xai/grok-4.7","key":"private"},{"id":"xai/grok-4.7"},{"id":"--bad"}]});
        let listed = summarize(StatusCode::OK, false, &raw);
        assert!(!listed.contains("private"));
        let data: Value = serde_json::from_str(&listed).unwrap();
        assert_eq!(data["models"], json!(["xai/grok-4.7"]));
        let ok = summarize(
            StatusCode::OK,
            true,
            &json!({"choices":[{"message":{"content":"private"}}]}),
        );
        assert!(ok.contains("available") && !ok.contains("private"));
        assert!(summarize(StatusCode::TOO_MANY_REQUESTS, true, &Value::Null).contains("limited"));
        assert!(summarize(StatusCode::FORBIDDEN, false, &Value::Null).contains("unavailable"));
    }
}
