// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Versioned device-only inventory in the existing state.db inventory table.
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tauminus_app::ports::BoxFuture;
use tauminus_app::preflight::InventoryStore;
use tauminus_app::state::{InventoryCacheRecord, StateError, StateStore};
use tauminus_domain::{
    HostRef,
    preflight::{CheckStatus, Discovery, HostInventory, LatestRelease, ProbeResult, SignIn},
};

pub struct StateInventory {
    state: Arc<dyn StateStore>,
}
impl StateInventory {
    pub fn new(state: Arc<dyn StateStore>) -> Self {
        Self { state }
    }
}
fn key(host: &HostRef) -> String {
    match host {
        HostRef::Local => "local".to_owned(),
        HostRef::Saved(id) => format!("ssh:{}", id.as_str()),
    }
}
#[derive(Serialize, Deserialize)]
struct Document {
    version: u32,
    default_shell: Option<String>,
    #[serde(default)]
    host_binding: Option<String>,
    #[serde(default)]
    agent_sources: std::collections::BTreeMap<String, (String, String)>,
    #[serde(default)]
    agent_latest: std::collections::BTreeMap<String, StoredLatest>,
    /// Read leniently: a section this build cannot read (written by a newer one) is dropped
    /// alone, and the next check replaces it, so the shells and their preference survive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agents: Option<serde_json::Value>,
    probes: Vec<Probe>,
}
#[derive(Serialize, Deserialize)]
#[serde(remote = "LatestRelease")]
struct Latest {
    version: Option<String>,
    failed: Option<String>,
    checked_ms: i64,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    package: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct StoredLatest(#[serde(with = "Latest")] LatestRelease);
#[derive(Serialize, Deserialize)]
struct Probe {
    group: String,
    status: String,
    reason: Option<String>,
    checked_ms: i64,
    #[serde(default)]
    observed_ms: Option<i64>,
    data: Vec<Fact>,
}
#[derive(Serialize, Deserialize)]
struct Fact {
    name: String,
    path: String,
    version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    distro_id: Option<String>,
    signed_in: String,
    login: bool,
    args: Vec<String>,
    #[serde(default)]
    observed_ms: Option<i64>,
}

fn invalid() -> StateError {
    StateError::Corrupt("invalid or newer preflight inventory".to_owned())
}
fn encode(inventory: &HostInventory) -> Result<String, StateError> {
    let document = Document {
        version: 1,
        agent_sources: inventory.agent_sources.clone(),
        agent_latest: inventory
            .agent_latest
            .iter()
            .map(|(cli, read)| (cli.clone(), StoredLatest(read.clone())))
            .collect(),
        default_shell: inventory.default_shell.clone(),
        host_binding: inventory.host_binding.clone(),
        agents: inventory.agents.as_ref().map(agents::encode).transpose()?,
        probes: inventory
            .probes
            .iter()
            .map(|p| Probe {
                group: p.group.clone(),
                status: match p.status {
                    CheckStatus::Found => "found",
                    CheckStatus::NotFound => "notFound",
                    CheckStatus::Unsupported => "unsupported",
                    CheckStatus::Failed => "failed",
                }
                .to_owned(),
                reason: p.reason.clone(),
                checked_ms: p.checked_ms,
                observed_ms: p.observed_ms,
                data: p
                    .data
                    .iter()
                    .map(|d| Fact {
                        name: d.name.clone(),
                        path: d.path.clone(),
                        version: d.version.clone(),
                        distro_id: d.distro_id.clone(),
                        signed_in: match d.signed_in {
                            SignIn::Unknown => "unknown",
                            SignIn::SignedIn => "yes",
                            SignIn::SignedOut => "no",
                        }
                        .to_owned(),
                        login: d.login,
                        args: d.args.clone(),
                        observed_ms: d.observed_ms,
                    })
                    .collect(),
            })
            .collect(),
    };
    serde_json::to_string(&document).map_err(|_| invalid())
}
fn decode(payload: &str) -> Result<HostInventory, StateError> {
    let document: Document = serde_json::from_str(payload).map_err(|_| invalid())?;
    if document.version != 1 || document.probes.len() > 8 {
        return Err(invalid());
    }
    let mut probes = Vec::new();
    for p in document.probes {
        // An older build checked tmux and Herdr. No check replaces that group now.
        if p.group == "runtimes" {
            continue;
        }
        if p.data.len() > tauminus_app::preflight::MAX_RECORDS
            || probes.iter().any(|old: &ProbeResult| old.group == p.group)
        {
            return Err(invalid());
        }
        let status = match p.status.as_str() {
            "found" => CheckStatus::Found,
            "notFound" => CheckStatus::NotFound,
            "unsupported" => CheckStatus::Unsupported,
            "failed" => CheckStatus::Failed,
            _ => return Err(invalid()),
        };
        let shells = p.group == "shells";
        let mut data = Vec::new();
        for d in p.data {
            let signed_in = match d.signed_in.as_str() {
                "unknown" => SignIn::Unknown,
                "yes" => SignIn::SignedIn,
                "no" => SignIn::SignedOut,
                _ => return Err(invalid()),
            };
            // How a shell starts follows this build, not the one that saved it.
            let args = if shells {
                tauminus_domain::preflight::shell_launch_args(&d.name, &d.path)
            } else {
                d.args
            };
            data.push(Discovery {
                name: d.name,
                path: d.path,
                version: d.version,
                distro_id: d.distro_id,
                signed_in,
                login: d.login,
                args,
                observed_ms: d.observed_ms,
            });
        }
        probes.push(ProbeResult {
            group: p.group,
            status,
            reason: p.reason,
            checked_ms: p.checked_ms,
            observed_ms: p.observed_ms,
            data,
        });
    }
    Ok(HostInventory {
        probes,
        default_shell: document.default_shell,
        host_binding: document.host_binding,
        agent_sources: document.agent_sources,
        agents: document.agents.and_then(agents::decode),
        agent_latest: document
            .agent_latest
            .into_iter()
            .map(|(cli, read)| (cli, read.0))
            .collect(),
    })
}
mod agents;

impl InventoryStore for StateInventory {
    fn get<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Result<HostInventory, StateError>> {
        Box::pin(async move {
            match self.state.inventory(key(host)).await? {
                Some(row) => decode(&row.payload),
                None => Ok(HostInventory::default()),
            }
        })
    }
    fn put<'a>(
        &'a self,
        host: &'a HostRef,
        inventory: &'a HostInventory,
        checked_ms: i64,
    ) -> BoxFuture<'a, Result<(), StateError>> {
        Box::pin(async move {
            let payload = encode(inventory)?;
            // The app never writes a row its own decoder cannot read.
            decode(&payload)?;
            self.state
                .put_inventory(
                    key(host),
                    InventoryCacheRecord {
                        payload,
                        fetched_ms: checked_ms,
                    },
                )
                .await
        })
    }
}

impl std::fmt::Debug for StateInventory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StateInventory").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauminus_domain::agent_inventory::{
        AgentInstall, AgentInventory, Evidence, Identity, TargetState, VersionFrom, Versioned,
    };
    use tauminus_domain::agent_product::{AgentProduct, Fact, InstallSource};
    #[tokio::test]
    async fn persists_per_host_and_refuses_newer_data() {
        let state = Arc::new(tauminus_app::state::MemoryStateStore::default());
        let store = StateInventory::new(state.clone());
        let inventory = HostInventory {
            agent_sources: [(
                "codex".into(),
                ("/usr/bin/codex".into(), "Node package".into()),
            )]
            .into(),
            agent_latest: [(
                "codex".into(),
                LatestRelease {
                    version: Some("0.9.1".into()),
                    failed: None,
                    checked_ms: 42,
                    path: Some("/usr/bin/codex".into()),
                    package: Some("@openai/codex".into()),
                },
            )]
            .into(),
            probes: vec![ProbeResult {
                group: "shells".into(),
                status: CheckStatus::Found,
                reason: None,
                checked_ms: 42,
                observed_ms: Some(42),
                data: vec![Discovery {
                    name: "fish".into(),
                    path: "/bin/fish".into(),
                    version: Some("fish 4".into()),
                    distro_id: None,
                    signed_in: SignIn::Unknown,
                    login: true,
                    args: vec!["-l".into()],
                    observed_ms: None,
                }],
            }],
            default_shell: Some("/bin/fish".into()),
            host_binding: None,
            agents: Some(agent_inventory()),
        };
        store.put(&HostRef::Local, &inventory, 42).await.unwrap();
        assert_eq!(store.get(&HostRef::Local).await.unwrap(), inventory);
        let other = HostRef::Saved(tauminus_domain::HostId::parse("another").unwrap());
        assert_eq!(store.get(&other).await.unwrap(), HostInventory::default());
        state
            .put_inventory(
                key(&other),
                InventoryCacheRecord {
                    payload: "{\"version\":2,\"default_shell\":null,\"probes\":[]}".into(),
                    fetched_ms: 43,
                },
            )
            .await
            .unwrap();
        assert!(store.get(&other).await.is_err());
    }

    /// Every kind of install: confirmed by each evidence, inconclusive, every target state,
    /// a known and an unknown source, a version of each provenance and none, a stale one.
    fn agent_inventory() -> AgentInventory {
        let install =
            |identity, state, source, version: Option<(&str, VersionFrom)>, at| AgentInstall {
                identity,
                target: Some("/usr/lib/node_modules/@openai/codex/bin/codex.js".into()),
                state,
                paths: vec!["/usr/bin/codex".into(), "/usr/local/bin/codex".into()],
                entry_targets: vec![
                    Some("/usr/lib/node_modules/@openai/codex/bin/codex.js".into()),
                    None,
                ],
                source,
                version: version.map(|(version, from)| Versioned {
                    version: version.into(),
                    from,
                }),
                observed_ms: Some(at),
            };
        let confirmed = |product, by| Identity::Confirmed { product, by };
        AgentInventory {
            status: CheckStatus::Failed,
            reason: Some("probe exceeded 15 s".into()),
            checked_ms: 42,
            observed_ms: Some(41),
            installs: vec![
                install(
                    confirmed(AgentProduct::Codex, Evidence::EntryPoint),
                    TargetState::Resolved,
                    Fact::Known(InstallSource::Npm("@openai/codex")),
                    Some(("0.179.0", VersionFrom::PackageMetadata)),
                    41,
                ),
                install(
                    confirmed(AgentProduct::ClaudeCode, Evidence::VersionCommand),
                    TargetState::Itself,
                    Fact::Unknown,
                    Some(("2.1.355", VersionFrom::VersionCommand)),
                    41,
                ),
                install(
                    confirmed(AgentProduct::OhMyPi, Evidence::InstallPath),
                    TargetState::Resolved,
                    Fact::Known(InstallSource::HomebrewFormula("can1357/tap/omp")),
                    Some(("3.1.0", VersionFrom::InstallPath)),
                    41,
                ),
                install(
                    confirmed(AgentProduct::ClaudeCode, Evidence::FileMetadata),
                    TargetState::Denied,
                    Fact::Known(InstallSource::WinGet("Anthropic.ClaudeCode")),
                    Some(("2.1.355.0", VersionFrom::FileMetadata)),
                    41,
                ),
                install(
                    Identity::Inconclusive {
                        candidates: vec![AgentProduct::Pi, AgentProduct::OhMyPi],
                    },
                    TargetState::Missing,
                    Fact::Unknown,
                    None,
                    40,
                ),
                AgentInstall {
                    target: None,
                    ..install(
                        Identity::Inconclusive {
                            candidates: vec![AgentProduct::Goose],
                        },
                        TargetState::Unknown,
                        Fact::Unknown,
                        None,
                        41,
                    )
                },
            ],
        }
    }

    /// The agent section is read leniently: one this build cannot read is dropped alone, an
    /// install of a product it does not know is dropped, and a source its catalog does not
    /// list for the product reads as unknown.
    #[test]
    fn an_agent_section_round_trips_and_an_unreadable_one_drops_alone() {
        let inventory = HostInventory {
            default_shell: Some("/bin/fish".into()),
            agents: Some(agent_inventory()),
            ..HostInventory::default()
        };
        let text = encode(&inventory).unwrap();
        assert_eq!(decode(&text).unwrap(), inventory);
        // Saved before the inventory existed.
        let old = r#"{"version":1,"default_shell":"/bin/fish","probes":[]}"#;
        assert_eq!(decode(old).unwrap().agents, None);
        let mut document: serde_json::Value = serde_json::from_str(&text).unwrap();
        let installs = |document: &mut serde_json::Value| {
            document["agents"]["installs"]
                .as_array_mut()
                .unwrap()
                .clone()
        };
        // A newer build's state, evidence or shape: the section goes, the shell stays.
        for (field, value) in [
            ("state", serde_json::json!("teleported")),
            ("evidence", serde_json::json!("hunch")),
            ("paths", serde_json::json!([])),
            ("version_from", serde_json::json!(null)),
            ("paths", serde_json::json!("not a list")),
        ] {
            let mut changed = document.clone();
            changed["agents"]["installs"][0][field] = value;
            let read = decode(&changed.to_string()).unwrap();
            assert_eq!(read.agents, None, "{field}");
            assert_eq!(read.default_shell.as_deref(), Some("/bin/fish"));
        }
        // A product this catalog does not know: only that install goes.
        let mut unknown = document.clone();
        unknown["agents"]["installs"][0]["product"] = serde_json::json!("future-agent");
        let read = decode(&unknown.to_string()).unwrap().agents.unwrap();
        assert_eq!(read.installs.len(), installs(&mut document).len() - 1);
        // A source the catalog does not list for the product is unknown.
        let mut foreign = document.clone();
        foreign["agents"]["installs"][0]["source"] =
            serde_json::json!({"kind": "npm", "name": "@evil/codex"});
        let read = decode(&foreign.to_string()).unwrap().agents.unwrap();
        assert_eq!(read.installs[0].source, Fact::Unknown);
        // An install the inventory never holds is refused at write time.
        let mut empty = inventory.clone();
        empty.agents.as_mut().unwrap().installs[0].paths.clear();
        assert!(encode(&empty).is_err());
        // Each entry keeps its own target (#1136). A row saved before they were kept reads
        // as entries whose targets were not read; a list that does not match its paths is
        // not this build's, and is refused at write time too.
        let mut old = document.clone();
        old["agents"]["installs"][0]
            .as_object_mut()
            .unwrap()
            .remove("entry_targets")
            .unwrap();
        let read = decode(&old.to_string()).unwrap().agents.unwrap();
        assert_eq!(read.installs[0].entry_targets, [None::<String>, None]);
        assert_eq!(read.installs[1].entry_targets.len(), 2);
        assert!(read.installs[1].entry_targets[0].is_some());
        let mut short = document.clone();
        short["agents"]["installs"][0]["entry_targets"] = serde_json::json!([null]);
        assert_eq!(decode(&short.to_string()).unwrap().agents, None);
        let mut uneven = inventory.clone();
        let install = &mut uneven.agents.as_mut().unwrap().installs[0];
        install.entry_targets.push(None);
        assert!(encode(&uneven).is_err());
    }

    #[test]
    fn linux_inventory_reads_old_facts_and_round_trips_the_distribution() {
        let old = r#"{"version":1,"probes":[{"group":"os","status":"found","checked_ms":1,
            "data":[{"name":"Linux","path":"x86_64","version":"6.12","signed_in":"unknown",
            "login":false,"args":[]}]}]}"#;
        let mut inventory = decode(old).unwrap();
        let os = &mut inventory.probes[0].data[0];
        assert_eq!(os.distro_id, None);
        os.distro_id = Some("ubuntu".into());
        assert_eq!(decode(&encode(&inventory).unwrap()).unwrap(), inventory);
    }

    #[test]
    fn a_row_with_the_runtimes_of_an_older_build_loads_without_them() {
        let old = r#"{"version":1,"default_shell":"/bin/bash","host_binding":"b1",
            "tmux_package":{"server_version":"3.4","last_version":null,"source":"apt-get",
            "permission":"root","candidate":"3.4-2","installed":"3.4-1","newer":true,
            "reason":null,"instructions":null,"failed":false,"checked_ms":1},"probes":[
            {"group":"runtimes","status":"found","reason":"the running tmux server requires version 3.2 or later",
            "checked_ms":1,"data":[{"name":"tmux","path":"/usr/bin/tmux","version":"3.4",
            "signed_in":"unknown","login":false,"args":[]}]},
            {"group":"claude","status":"notFound","reason":null,"checked_ms":1,"data":[]}]}"#;
        let inventory = decode(old).unwrap();
        let groups: Vec<_> = inventory.probes.iter().map(|p| p.group.as_str()).collect();
        assert_eq!(groups, ["claude"]);
        assert_eq!(inventory.default_shell.as_deref(), Some("/bin/bash"));
        assert_eq!(decode(&encode(&inventory).unwrap()).unwrap(), inventory);
    }

    #[test]
    fn a_release_read_saved_before_its_package_was_kept_reads_without_one() {
        let old = r#"{"version":1,"probes":[],"agent_latest":{"claude":{"version":"2.1.5",
            "failed":null,"checked_ms":7,"path":null}}}"#;
        let read = &decode(old).unwrap().agent_latest["claude"];
        assert_eq!(read.version.as_deref(), Some("2.1.5"));
        assert_eq!(read.package, None);
    }

    #[test]
    fn a_saved_shell_starts_as_this_build_starts_it() {
        // Saved before Git Bash started as a login shell, and cmd as one it never is.
        let old = r#"{"version":1,"probes":[{"group":"shells","status":"found","checked_ms":1,
            "data":[{"name":"bash.exe","path":"C:\\Program Files\\Git\\bin\\bash.exe",
            "version":"5.2.37","signed_in":"unknown","login":false,"args":[]},
            {"name":"cmd.exe","path":"C:\\Windows\\System32\\cmd.exe","version":null,
            "signed_in":"unknown","login":true,"args":["-l"]}]},
            {"group":"claude","status":"found","checked_ms":1,"data":[{"name":"claude",
            "path":"/usr/bin/claude","version":"2.1","signed_in":"unknown","login":false,
            "args":["kept"]}]}]}"#;
        let inventory = decode(old).unwrap();
        let shells = &inventory.probe("shells").unwrap().data;
        assert_eq!(shells[0].args, ["-l"]);
        assert_eq!(shells[1].args, Vec::<String>::new());
        assert_eq!(inventory.probe("claude").unwrap().data[0].args, ["kept"]);
    }

    fn fact(path: String, name: String, version: Option<String>) -> Discovery {
        Discovery {
            name,
            path,
            version,
            distro_id: None,
            signed_in: SignIn::Unknown,
            login: false,
            args: vec!["-l".into()],
            observed_ms: Some(1),
        }
    }

    fn probe(group: &str, facts: usize, long: bool) -> ProbeResult {
        ProbeResult {
            group: group.into(),
            status: CheckStatus::Found,
            reason: Some("x".repeat(if long { 90 } else { 3 })),
            checked_ms: 5,
            observed_ms: Some(5),
            data: (0..facts)
                .map(|i| {
                    if long {
                        fact(
                            format!("/{}{i}", "p".repeat(500)),
                            "n".repeat(64),
                            Some("9".repeat(64)),
                        )
                    } else {
                        fact(format!("/bin/s{i}"), "s".into(), None)
                    }
                })
                .collect(),
        }
    }

    /// The app never writes a row its own decoder cannot read: at every limit, a write either
    /// reads back exactly or is refused at write time, and a refused write leaves the old row.
    #[tokio::test]
    async fn every_limit_round_trips_or_is_refused_at_write_time() {
        let groups = [
            "os", "shells", "access", "claude", "codex", "opencode", "gemini", "mosh",
        ];
        let mut cases: Vec<(String, HostInventory)> = Vec::new();
        for n in [0, 1, 63, 64, 65] {
            cases.push((
                format!("{n} facts"),
                HostInventory {
                    probes: vec![probe("shells", n, false)],
                    ..HostInventory::default()
                },
            ));
        }
        cases.push((
            "longest strings".into(),
            HostInventory {
                probes: vec![probe("shells", 64, true)],
                ..HostInventory::default()
            },
        ));
        cases.push((
            "eight groups".into(),
            HostInventory {
                probes: groups.iter().map(|g| probe(g, 4, false)).collect(),
                ..HostInventory::default()
            },
        ));
        cases.push((
            "eight groups of 64".into(),
            HostInventory {
                probes: groups.iter().map(|g| probe(g, 64, false)).collect(),
                ..HostInventory::default()
            },
        ));
        cases.push((
            "nine groups".into(),
            HostInventory {
                probes: (0..9).map(|i| probe(&format!("g{i}"), 1, false)).collect(),
                ..HostInventory::default()
            },
        ));
        for (label, inventory) in cases {
            let state = Arc::new(tauminus_app::state::MemoryStateStore::default());
            let store = StateInventory::new(state);
            let old = HostInventory {
                default_shell: Some("/bin/old".into()),
                ..HostInventory::default()
            };
            store.put(&HostRef::Local, &old, 1).await.unwrap();
            match store.put(&HostRef::Local, &inventory, 2).await {
                Ok(()) => assert_eq!(
                    store.get(&HostRef::Local).await.unwrap(),
                    inventory,
                    "{label}"
                ),
                Err(_) => assert_eq!(
                    store.get(&HostRef::Local).await.unwrap(),
                    old,
                    "{label}: a refused write leaves the old row readable"
                ),
            }
        }
    }

    #[tokio::test]
    async fn a_row_the_decoder_refuses_is_never_written() {
        let state = Arc::new(tauminus_app::state::MemoryStateStore::default());
        let store = StateInventory::new(state.clone());
        let too_many = HostInventory {
            probes: vec![probe("shells", 65, false)],
            ..HostInventory::default()
        };
        assert!(store.put(&HostRef::Local, &too_many, 1).await.is_err());
        assert!(
            state
                .inventory(key(&HostRef::Local))
                .await
                .unwrap()
                .is_none()
        );
        // Exactly the maximum, as a merge with a kept login shell produces, reads back.
        let mut full = HostInventory {
            probes: vec![probe("shells", 64, false)],
            ..HostInventory::default()
        };
        full.probes[0].data[63].login = true;
        store.put(&HostRef::Local, &full, 2).await.unwrap();
        assert_eq!(store.get(&HostRef::Local).await.unwrap(), full);
    }
}
