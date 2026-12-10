// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Initial insert diagnostics from the Compute Engine catalog and the Cloud SDK's `OperationErrors`.

use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;

use super::{GceLaunch, GceScope};

const EXHAUSTED: &str = "ZONE_RESOURCE_POOL_EXHAUSTED";
const WITH_DETAILS: &str = "ZONE_RESOURCE_POOL_EXHAUSTED_WITH_DETAILS";
const POOL: &str = "POOL_CAPACITY_INSUFFICIENT";

fn requested_zone(zone: &str, scope: &GceScope) -> bool {
    let zone = zone
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .unwrap_or(zone);
    zone == scope.zone
        || zone
            .strip_prefix("projects/")
            .and_then(|path| path.split_once("/zones/"))
            == Some((scope.project.as_str(), scope.zone.as_str()))
}

pub(super) fn message_code(detail: &str, launch: &GceLaunch) -> Option<&'static str> {
    // Google also prints this VM-specific form, including the zones suggested for a retry.
    static VM_UNAVAILABLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"\AA (?<machine>[a-z0-9-]+) VM instance(?: with [A-Za-z0-9_(), -]+)? ",
            r"is currently unavailable in the (?<zone>[a-z0-9-]+) zone",
            r"(?:,? because of [a-z0-9_]+(?:,[a-z0-9_]+)*(?: root cause\(s\))?)?\.",
            r"(?: Consider trying your request in the [a-z0-9-]+(?:, ?[a-z0-9-]+)* ",
            r"(?:zone\(s\)|zones), which currently has capacity to accommodate your request\.)?",
            r"(?: Capacity changes frequently, so try your request in a different zone, with a ",
            r"different VM hardware configuration, or at a later time\. For more options, see troubleshooting documentation\.)?",
            r"(?: If you cannot move your VM to [a-z0-9-]+(?:, ?[a-z0-9-]+)*, review the instructions ",
            r"to resolve the [a-z0-9_]+(?:,[a-z0-9_]+)* failure that are available in troubleshooting documentation, ",
            r"then try your request again\. If your workload can't accommodate the suggested resolution, ",
            r"try your request with a different VM hardware configuration or at a later time\.)?\z",
        ))
        .expect("valid Compute Engine availability message pattern")
    });
    let folded = detail
        .split_ascii_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let detail = folded
        .strip_suffix(" For more information, see our Troubleshooting documentation.")
        .unwrap_or(&folded);
    if let Some((zone, advice)) = detail.strip_prefix("The zone '").and_then(|text| {
        text.split_once("' does not have enough resources available to fulfill the request.")
    }) {
        if !requested_zone(zone, &launch.scope) {
            return None;
        }
        if matches!(advice, "" | " Try a different zone, or try again later.") {
            return Some(EXHAUSTED);
        }
        return advice
            .strip_prefix(" '")?
            .strip_suffix('\'')
            .filter(|s| !s.trim().is_empty() && !s.contains('\'')) // a single quoted detail
            .map(|_| WITH_DETAILS);
    }
    let pool = detail.strip_suffix(" Request fewer resources, select a different machine type or zone, or use a reservation to secure the required capacity.").unwrap_or(detail);
    if let Some(zone) = pool
        .strip_prefix("The system can't create 1 ")
        .and_then(|text| {
            text.strip_prefix(
                "instance(s) because there is not enough resource(s) in the selected ",
            )
            .or_else(|| {
                text.strip_prefix(
                    "instance because there are not enough resources in the selected ",
                )
            })
        })
        .and_then(|s| s.strip_suffix(" zone."))
    {
        return requested_zone(zone, &launch.scope).then_some(POOL);
    }
    let vm = VM_UNAVAILABLE.captures(detail)?;
    (vm["machine"] == launch.machine_type && vm["zone"] == launch.scope.zone)
        .then_some(WITH_DETAILS)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OperationError {
    code: String,
    message: String,
    #[serde(default)]
    error_details: Vec<ErrorDetail>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ErrorDetail {
    #[serde(default, deserialize_with = "present_detail")]
    error_info: Option<ErrorInfo>,
    #[serde(default, deserialize_with = "present_detail")]
    localized_message: Option<LocalizedMessage>,
}

// A detail may be absent, but an explicitly null detail is an incomplete response.
fn present_detail<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    value: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(value).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalizedMessage {
    locale: String,
    message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ErrorInfo {
    domain: String,
    reason: String,
    #[serde(alias = "metadatas")]
    metadata: Metadata,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Metadata {
    zone: String,
    vm_type: Option<String>,
    #[serde(alias = "projectId")]
    project: Option<String>,
}

pub(super) fn yaml_refusal(yaml: &str, launch: &GceLaunch) -> bool {
    let Ok(error) = yaml_serde::from_str::<OperationError>(yaml) else {
        return false;
    };
    let Some(code) = message_code(error.message.trim_end(), launch) else {
        return false;
    };
    (error.code == code || (error.code == WITH_DETAILS && code == EXHAUSTED))
        && error.error_details.iter().all(|detail| {
            if detail
                .localized_message
                .as_ref()
                .is_some_and(|text| text.locale.trim().is_empty() || text.message.trim().is_empty())
            {
                return false;
            }
            let Some(info) = &detail.error_info else {
                return detail.localized_message.is_some();
            };
            info.domain == "compute.googleapis.com"
                && (info.reason == error.code
                    || info
                        .reason
                        .split(',')
                        .all(|reason| reason.ends_with("_availability")))
                && requested_zone(&info.metadata.zone, &launch.scope)
                && info
                    .metadata
                    .vm_type
                    .as_ref()
                    .is_none_or(|kind| kind == &launch.machine_type)
                && info
                    .metadata
                    .project
                    .as_ref()
                    .is_none_or(|id| id == &launch.scope.project)
        })
}
