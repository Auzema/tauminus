// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The agent CLI results table (#1061) is assembled from one evidence file per
//! catalog product, `docs/testing/agents/<id>.toml`, so independent adapters
//! never edit one shared report. This test holds every file to the catalog and
//! the outcome rules, and keeps the table in `docs/testing/agents/README.md`
//! in step with the files. Run it with `TAUMINUS_UPDATE_EVIDENCE=1` to rewrite
//! the table after changing a file.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use tauminus_domain::agent_product::AgentProduct;

const BEGIN: &str = "<!-- results:begin (generated from the .toml files) -->";
const END: &str = "<!-- results:end -->";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    id: String,
    #[serde(default)]
    run: Vec<Run>,
}

/// One product on one system: what was installed, and each outcome apart.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Run {
    os: String,
    date: String,
    /// The version the CLI itself reported, or `none` for a fixture-only run.
    version: String,
    source: String,
    inventory: Outcome,
    presence: Outcome,
    activity: Outcome,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Outcome {
    outcome: Kind,
    detail: String,
}

/// A native pass was observed on a real install; `fixture` is covered only by
/// fixtures. `blocked` and `unsupported` never count as passing.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Pass,
    Fixture,
    Fail,
    Blocked,
    Unsupported,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fixture => "fixture only",
            Self::Fail => "fail",
            Self::Blocked => "blocked",
            Self::Unsupported => "unsupported",
        }
    }
}

fn folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/testing/agents")
}

fn read_all() -> BTreeMap<String, Evidence> {
    let mut found = BTreeMap::new();
    for entry in std::fs::read_dir(folder()).expect("docs/testing/agents exists") {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|ext| ext != "toml") {
            continue;
        }
        let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
        let text = std::fs::read_to_string(&path).unwrap();
        let evidence: Evidence =
            toml::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert_eq!(
            evidence.id,
            stem,
            "{}: the id names the file",
            path.display()
        );
        found.insert(stem, evidence);
    }
    found
}

/// Text as one Markdown table cell: Windows paths keep their backslashes.
fn text(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('|', "\\|")
}

fn cell(outcome: &Outcome) -> String {
    format!("{}: {}", outcome.outcome.label(), text(&outcome.detail))
}

fn table(files: &BTreeMap<String, Evidence>) -> String {
    let mut out = String::from(
        "| Product | OS | Version | Source | Inventory | Manual presence | Activity |\n\
         |---|---|---|---|---|---|---|\n",
    );
    for product in AgentProduct::ALL {
        let evidence = &files[product.id()];
        let link = format!("[{}]({}.toml)", product.name(), product.id());
        if evidence.run.is_empty() {
            writeln!(out, "| {link} | not tested | | | | | |").unwrap();
        }
        for run in &evidence.run {
            writeln!(
                out,
                "| {link} | {} ({}) | {} | {} | {} | {} | {} |",
                text(&run.os),
                run.date,
                text(&run.version),
                text(&run.source),
                cell(&run.inventory),
                cell(&run.presence),
                cell(&run.activity),
            )
            .unwrap();
        }
    }
    out
}

#[test]
fn every_catalog_product_has_one_evidence_file_and_the_table_follows_them() {
    let files = read_all();
    let ids: Vec<&str> = AgentProduct::ALL.iter().map(|p| p.id()).collect();
    assert_eq!(
        files.keys().map(String::as_str).collect::<Vec<_>>(),
        {
            let mut sorted = ids.clone();
            sorted.sort_unstable();
            sorted
        },
        "one file per catalog id, and no other"
    );
    for (id, evidence) in &files {
        for run in &evidence.run {
            for (what, outcome) in [
                ("inventory", &run.inventory),
                ("presence", &run.presence),
                ("activity", &run.activity),
            ] {
                assert!(
                    !outcome.detail.trim().is_empty(),
                    "{id} {what}: every outcome says why"
                );
                // Only a real install can give a native pass.
                if outcome.outcome == Kind::Pass {
                    assert_ne!(run.version, "none", "{id} {what}: a pass needs a version");
                }
            }
        }
    }
    let readme = folder().join("README.md");
    let text = std::fs::read_to_string(&readme).unwrap();
    let start = text.find(BEGIN).expect("the begin marker") + BEGIN.len();
    let end = text.find(END).expect("the end marker");
    let want = format!("\n{}", table(&files));
    if text[start..end] == want {
        return;
    }
    if std::env::var_os("TAUMINUS_UPDATE_EVIDENCE").is_some() {
        let updated = format!("{}{want}{}", &text[..start], &text[end..]);
        std::fs::write(&readme, updated).unwrap();
        return;
    }
    panic!(
        "docs/testing/agents/README.md is stale: rerun with TAUMINUS_UPDATE_EVIDENCE=1 \
         and commit the result"
    );
}
