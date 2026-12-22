// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::BTreeSet;
use std::path::Path;

use serde::Serialize;
use serde_json::{Value, json};
use tauminus_app::observer::DetectorClaim;
use tauminus_app::observer::fake::{SCENARIO_PIDS, Scenario, identity, scenarios};
use tauminus_app::ports::{ObserverCapability, RunGeneration, UnsupportedReason};

use super::*;

#[derive(Serialize)]
struct Fixture {
    name: &'static str,
    changes: Vec<ObservedAgentChangeView>,
    end: ObservedAgentSnapshotView,
}

fn fixture(scenario: &Scenario) -> Fixture {
    Fixture {
        name: scenario.name,
        changes: scenario
            .changes
            .iter()
            .map(|change| change.try_into().expect("a session handle"))
            .collect(),
        end: (&scenario.end).try_into().expect("a session handle"),
    }
}

fn fixtures() -> Vec<Fixture> {
    scenarios().iter().map(fixture).collect()
}

/// Every row in a fixture, from its changes and its end snapshot.
fn rows(fixture: &Value) -> Vec<&Value> {
    let changed = fixture["changes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|change| change.get("row"));
    changed
        .chain(fixture["end"]["rows"].as_array().unwrap())
        .collect()
}

#[test]
fn a_row_serializes_exactly_the_allowed_fields() {
    let allowed: BTreeSet<&str> = OBSERVED_AGENT_FIELDS.into_iter().collect();
    let rendered = serde_json::to_value(fixtures()).unwrap();
    let mut seen = 0;
    for fixture in rendered.as_array().unwrap() {
        for row in rows(fixture) {
            let keys: BTreeSet<&str> = row
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(keys, allowed, "{row}");
            assert!(row["observationId"].as_str().unwrap().starts_with('o'));
            let cli = row["cliId"].as_str().unwrap();
            assert_eq!(
                tauminus_app::ports::CliId::new(cli).map(|id| id.as_str().to_owned()),
                Some(cli.to_owned())
            );
            seen += 1;
        }
    }
    assert!(seen >= 8, "the fixtures hold rows: {seen}");
}

#[test]
fn no_process_detail_reaches_the_wire() {
    let rendered = serde_json::to_string(&fixtures()).unwrap();
    for pid in SCENARIO_PIDS {
        let started = identity(pid).started();
        for number in [pid.to_string(), started.to_string()] {
            assert!(!rendered.contains(&number), "{number} in {rendered}");
        }
    }
    for word in [
        "pid",
        "path",
        "argv",
        "args",
        "env",
        "cwd",
        "title",
        "command",
        "transcript",
    ] {
        assert!(
            !rendered.to_ascii_lowercase().contains(&format!("\"{word}")),
            "{word} in {rendered}"
        );
    }
    assert!(
        !rendered.contains('\\') && !rendered.contains('/'),
        "{rendered}"
    );
}

#[test]
fn the_fixtures_cover_the_four_cases_in_order() {
    let rendered = serde_json::to_value(fixtures()).unwrap();
    let names: Vec<&str> = rendered
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["replacement", "stale", "managed-takeover", "reconnect"]
    );
    for fixture in rendered.as_array().unwrap() {
        let seqs: Vec<u64> = fixture["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["seq"].as_u64().unwrap())
            .collect();
        let expected: Vec<u64> = (1..=u64::try_from(seqs.len()).unwrap()).collect();
        assert_eq!(seqs, expected, "{}", fixture["name"]);
        assert_eq!(fixture["end"]["watermark"].as_u64(), seqs.last().copied());
    }
    // Managed takeover ends with no observed row; the others with one.
    let ends: Vec<usize> = rendered
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["end"]["rows"].as_array().unwrap().len())
        .collect();
    assert_eq!(ends, [1, 1, 0, 1]);
}

#[test]
fn capability_and_claim_say_why_outside_any_row() {
    assert_eq!(
        serde_json::to_value(ObserverCapabilityView::from(ObserverCapability::Supported)).unwrap(),
        json!({ "status": "supported" })
    );
    assert_eq!(
        serde_json::to_value(ObserverCapabilityView::from(
            ObserverCapability::Unsupported(UnsupportedReason::Remote)
        ))
        .unwrap(),
        json!({ "status": "unsupported", "reason": "remote" })
    );
    let claims = [
        DetectorClaim::Observer {
            generation: RunGeneration::new(7),
        },
        DetectorClaim::Legacy(UnsupportedReason::Disabled),
        DetectorClaim::Legacy(UnsupportedReason::Platform),
        DetectorClaim::Managed,
    ];
    assert_eq!(
        claims
            .map(|claim| serde_json::to_value(PaneDetectorView::from(claim)).unwrap())
            .to_vec(),
        [
            json!({ "detector": "observer" }),
            json!({ "detector": "legacy", "reason": "disabled" }),
            json!({ "detector": "legacy", "reason": "platform" }),
            json!({ "detector": "managed" }),
        ]
    );
}

/// Writes the sanitized fixtures the desktop's tests and fakes read. CI
/// fails when the committed file differs from the generated one.
#[test]
fn export_observed_agent_fixtures() {
    let target =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/ipc/observed-agent-fixtures.ts");
    let body = serde_json::to_string_pretty(&fixtures()).unwrap();
    // REUSE-IgnoreStart
    let text = format!(
        "// SPDX-FileCopyrightText: 2026 Tauminus contributors\n\
         // SPDX-License-Identifier: GPL-3.0-or-later\n\
         // Generated by `cargo test -p tauminus-desktop observed_agents`. Do not edit.\n\
         \n\
         import type {{ ObservedAgentChangeView, ObservedAgentSnapshotView }} from \"./bindings.ts\";\n\
         \n\
         /** One recorded observer stream: replay `changes` from an empty snapshot to reach `end`. */\n\
         interface ObservedAgentFixture {{\n\
         \x20 readonly name: string;\n\
         \x20 readonly changes: readonly ObservedAgentChangeView[];\n\
         \x20 readonly end: ObservedAgentSnapshotView;\n\
         }}\n\
         \n\
         /** Sanitized streams for run replacement, stale state, managed takeover and reconnect (ADR 0051). */\n\
         export const OBSERVED_AGENT_FIXTURES: readonly ObservedAgentFixture[] = {body};\n"
    );
    // REUSE-IgnoreEnd
    std::fs::write(&target, text).expect("write the fixtures");
}
