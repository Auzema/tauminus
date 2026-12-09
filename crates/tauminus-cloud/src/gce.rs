// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Desktop-owned Google Compute Engine worktree machines. All operations select
//! an explicit project. Inventory covers every zone so moving zones cannot reset quota.

use std::collections::{BTreeMap, btree_map::Entry};
use std::io::Write as _;
use std::net::IpAddr;

use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::machines::{CreateError, Inventory, LaunchState, Machine, marked_ed25519};
use crate::{Clis, GCLOUD, MAX_INSTANCES};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GceScope {
    pub project: String,
    pub zone: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GceLaunch {
    pub scope: GceScope,
    pub machine_type: String,
    pub subnet: String,
    pub worktree: String,
    pub client_token: String,
    pub expires_at: u64,
}

pub type GceMachine = Machine<GceScope>;
const FIELDS: &str = "--format=json(id,name,selfLink,zone,labels,networkInterfaces)";
const MANAGED: &str = "worktree-v1";
const BOOTSTRAP: &str = include_str!("gce-bootstrap.sh");

fn name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && s.as_bytes()[0].is_ascii_lowercase()
        && !s.ends_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn token(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl GceScope {
    fn region(&self) -> Option<&str> {
        let (region, suffix) = self.zone.rsplit_once('-')?;
        (name(region)
            && region.as_bytes().last()?.is_ascii_digit()
            && suffix.len() == 1
            && suffix.as_bytes()[0].is_ascii_lowercase())
        .then_some(region)
    }

    pub fn validate(&self) -> Result<(), String> {
        if (6..=30).contains(&self.project.len()) && name(&self.project) && self.region().is_some()
        {
            Ok(())
        } else {
            Err("Choose a valid Google Cloud project ID and zone.".into())
        }
    }
}

impl GceLaunch {
    pub fn validate(&self) -> Result<(), String> {
        self.scope.validate()?;
        if !name(&self.machine_type)
            || !name(&self.subnet)
            || !name(&self.worktree)
            || !token(&self.client_token)
            || self.expires_at == 0
        {
            return Err(
                "Invalid Google Cloud machine type, subnet or worktree reservation.".into(),
            );
        }
        Ok(())
    }
}

fn resource_path(url: &Value) -> Option<&str> {
    let url = url.as_str()?;
    url.strip_prefix("https://www.googleapis.com/compute/v1/")
        .or_else(|| url.strip_prefix("https://compute.googleapis.com/compute/v1/"))
}

fn project_resource(url: &Value) -> Option<(&str, &str)> {
    resource_path(url)?
        .strip_prefix("projects/")?
        .split_once('/')
}

fn scoped_resource<'a>(url: &'a Value, project: &str, number: Option<&str>) -> Option<&'a str> {
    let (owner, path) = project_resource(url)?;
    (owner == project || Some(owner) == number).then_some(path)
}

fn identity<'a>(
    project: &str,
    number: Option<&str>,
    row: &'a Value,
) -> Result<(GceScope, String, &'a str), String> {
    let zone_path = scoped_resource(&row["zone"], project, number)
        .ok_or("Missing or foreign Google Cloud zone")?;
    let zone = zone_path
        .strip_prefix("zones/")
        .filter(|z| name(z))
        .ok_or("Google Cloud returned an invalid zone")?;
    let instance = row["name"]
        .as_str()
        .filter(|n| name(n))
        .ok_or("Invalid Google Cloud name")?;
    let path = format!("{zone_path}/instances/{instance}");
    if scoped_resource(&row["selfLink"], project, number) != Some(path.as_str()) {
        return Err("Google Cloud instance and zone links disagree".into());
    }
    let id = row["id"]
        .as_str()
        .filter(|id| {
            id.parse::<u64>()
                .is_ok_and(|v| v != 0 && v.to_string() == *id)
        })
        .ok_or("Missing immutable Google Cloud instance ID")?;
    Ok((
        GceScope {
            project: project.into(),
            zone: zone.into(),
        },
        id.into(),
        instance,
    ))
}

fn machine(project: &str, number: Option<&str>, row: &Value) -> Result<GceMachine, String> {
    let (scope, instance_id, instance) = identity(project, number, row)?;
    let labels = &row["labels"];
    let client_token = labels["tauminus-launch"]
        .as_str()
        .filter(|s| token(s))
        .ok_or("Invalid launch label")?;
    let worktree = labels["tauminus-worktree"]
        .as_str()
        .filter(|s| name(s))
        .ok_or("Invalid worktree label")?;
    let expires_at = labels["tauminus-expiry"]
        .as_str()
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|n| *n > 0)
        .ok_or("Invalid expiry label")?;
    if labels["tauminus-owner"].as_str() != Some(MANAGED)
        || instance != format!("tauminus-{client_token}")
    {
        return Err("Google Cloud returned inconsistent ownership labels or instance name".into());
    }
    let nic = &row["networkInterfaces"][0];
    let address = nic["accessConfigs"][0]["natIP"]
        .as_str()
        .or(nic["networkIP"].as_str())
        .map(str::parse::<IpAddr>)
        .transpose()
        .map_err(|_| "Invalid Google Cloud address")?
        .map(|ip| ip.to_string());
    Ok(Machine {
        scope,
        instance_id,
        worktree: worktree.into(),
        client_token: client_token.into(),
        expires_at: u64::from(expires_at),
        address,
    })
}

impl Clis {
    async fn gce_run(&self, scope: &GceScope, args: &[&str]) -> Result<tauminus_cli::Run, String> {
        scope.validate()?;
        let program = self.find(&GCLOUD)?;
        let mut command = vec!["compute", "instances"];
        command.extend_from_slice(args);
        command.extend_from_slice(&["--project", &scope.project, "--quiet"]);
        let run = self.command(&GCLOUD, &program, &command).await?;
        if !run.status.success() {
            return Err(format!(
                "gcloud did not confirm {} ({}). Check the project inventory.",
                args[0], run.status
            ));
        }
        Ok(run)
    }

    // Some Compute API resource links contain the numeric project identity. Only
    // accept that alias after Resource Manager has bound it to the requested ID.
    async fn gce_project_number(
        &self,
        project: &str,
        value: &Value,
    ) -> Result<Option<String>, String> {
        let rows = value
            .as_array()
            .map_or_else(|| std::slice::from_ref(value), Vec::as_slice);
        let numeric = rows.iter().take(MAX_INSTANCES).any(|row| {
            ["zone", "selfLink"].iter().any(|key| {
                project_resource(&row[*key]).is_some_and(|(owner, _)| {
                    !owner.is_empty() && owner.bytes().all(|c| c.is_ascii_digit())
                })
            })
        });
        if !numeric {
            return Ok(None);
        }
        let program = self.find(&GCLOUD)?;
        let run = self
            .command(
                &GCLOUD,
                &program,
                &[
                    "projects",
                    "describe",
                    project,
                    "--format=json(projectId,projectNumber)",
                    "--quiet",
                ],
            )
            .await?;
        if !run.status.success() {
            return Err("Cannot verify the Google Cloud project number.".into());
        }
        let reply: Value = serde_json::from_slice(&run.stdout)
            .map_err(|_| "Invalid Google Cloud project identity")?;
        let number = reply["projectNumber"]
            .as_str()
            .filter(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()));
        if reply["projectId"].as_str() != Some(project) || number.is_none() {
            return Err("Google Cloud returned a different project identity.".into());
        }
        Ok(number.map(str::to_owned))
    }

    async fn gce_json(
        &self,
        scope: &GceScope,
        args: &[&str],
    ) -> Result<(Value, bool, Option<String>), String> {
        let run = self.gce_run(scope, args).await?;
        let json =
            serde_json::from_slice(&run.stdout).map_err(|_| "gcloud returned unreadable JSON")?;
        let number = self.gce_project_number(&scope.project, &json).await;
        // Unverifiable numeric rows cannot authorize capacity, SSH or deletion.
        // Other rows may carry a fully verified textual project ID.
        let incomplete = !run.error.is_empty() || number.is_err();
        Ok((json, incomplete, number.unwrap_or_default()))
    }

    pub async fn gce_create(&self, launch: &GceLaunch) -> Result<GceMachine, CreateError> {
        use CreateError::{Rejected, Uncertain};
        launch.validate().map_err(Rejected)?;
        let timestamp = i64::try_from(launch.expires_at)
            .ok()
            .and_then(|t| OffsetDateTime::from_unix_timestamp(t).ok())
            .and_then(|t| t.format(&Rfc3339).ok())
            .ok_or_else(|| Rejected("Invalid termination timestamp".into()))?;
        let mut script = tempfile::NamedTempFile::new().map_err(|e| Rejected(e.to_string()))?;
        script
            .write_all(
                BOOTSTRAP
                    .replace("@TOKEN@", &launch.client_token)
                    .as_bytes(),
            )
            .map_err(|e| Rejected(e.to_string()))?;
        let script = script.into_temp_path();
        let path = script
            .to_str()
            .filter(|p| !p.contains([',', '%', '!', '^', '&', '|', '<', '>', '"', '\r', '\n']))
            .ok_or_else(|| {
                Rejected("gcloud cannot represent the temporary startup-script path".into())
            })?;
        let metadata = format!("startup-script={path}");
        let labels = format!(
            "tauminus-owner={MANAGED},tauminus-worktree={},tauminus-launch={},tauminus-expiry={}",
            launch.worktree, launch.client_token, launch.expires_at
        );
        let instance = format!("tauminus-{}", launch.client_token);
        let region = launch
            .scope
            .region()
            .ok_or_else(|| Rejected("Invalid Compute Engine zone".into()))?;
        let subnet = format!(
            "projects/{}/regions/{region}/subnetworks/{}",
            launch.scope.project, launch.subnet
        );
        let (reply, _, number) = self
            .gce_json(
                &launch.scope,
                &[
                    "create",
                    &instance,
                    "--zone",
                    &launch.scope.zone,
                    "--machine-type",
                    &launch.machine_type,
                    "--subnet",
                    &subnet,
                    "--image-project",
                    "debian-cloud",
                    "--image-family",
                    "debian-12",
                    "--no-service-account",
                    "--no-scopes",
                    "--boot-disk-auto-delete",
                    "--termination-time",
                    &timestamp,
                    "--instance-termination-action",
                    "DELETE",
                    "--labels",
                    &labels,
                    "--metadata",
                    "enable-oslogin=TRUE",
                    "--metadata-from-file",
                    &metadata,
                    FIELDS,
                ],
            )
            .await
            .map_err(Uncertain)?;
        let Some([row]) = reply.as_array().map(Vec::as_slice) else {
            return Err(Uncertain(
                "gcloud did not acknowledge exactly one instance".into(),
            ));
        };
        let found = machine(&launch.scope.project, number.as_deref(), row).map_err(Uncertain)?;
        if found.scope != launch.scope
            || found.worktree != launch.worktree
            || found.client_token != launch.client_token
            || found.expires_at != launch.expires_at
        {
            return Err(Uncertain(
                "Google Cloud acknowledged a different reservation".into(),
            ));
        }
        Ok(found)
    }

    pub async fn gce_machines(&self, scope: &GceScope) -> Result<Inventory<GceScope>, String> {
        let limit = (MAX_INSTANCES + 1).to_string();
        let (reply, warning, number) = self
            .gce_json(
                scope,
                &[
                    "list",
                    "--filter",
                    "labels.tauminus-owner=worktree-v1",
                    "--limit",
                    &limit,
                    FIELDS,
                ],
            )
            .await?;
        let rows = reply
            .as_array()
            .ok_or("Expected a Google Cloud instance list")?;
        let mut incomplete = warning || rows.len() > MAX_INSTANCES;
        let mut verified = BTreeMap::new();
        for row in rows.iter().take(MAX_INSTANCES) {
            let Ok((location, id, _)) = identity(&scope.project, number.as_deref(), row) else {
                incomplete = true;
                continue;
            };
            match verified.entry((location.zone, id)) {
                Entry::Vacant(slot) => {
                    let owned = machine(&scope.project, number.as_deref(), row).ok();
                    incomplete |= owned.is_none();
                    slot.insert(owned);
                }
                Entry::Occupied(mut slot) => {
                    incomplete = true;
                    slot.insert(None);
                }
            }
        }
        Ok(Inventory {
            machines: verified.into_values().flatten().collect(),
            incomplete,
        })
    }

    // Look up the durable, token-derived name even if someone removed its labels.
    pub async fn gce_launch_state(
        &self,
        scope: &GceScope,
        launch: &str,
    ) -> Result<LaunchState, String> {
        if !token(launch) {
            return Err("Invalid Google Cloud launch token".into());
        }
        let instance = format!("tauminus-{launch}");
        let filter = format!("name={instance}");
        let (json, warning, number) = self
            .gce_json(
                scope,
                &[
                    "list",
                    "--zones",
                    &scope.zone,
                    "--filter",
                    &filter,
                    "--limit",
                    "2",
                    FIELDS,
                ],
            )
            .await?;
        if warning {
            return Err("Google Cloud returned an incomplete name lookup".into());
        }
        match json.as_array().map(Vec::as_slice) {
            Some([]) => Ok(LaunchState::Absent),
            Some([row]) => {
                let (actual, _, name) = identity(&scope.project, number.as_deref(), row)?;
                if actual != *scope || name != instance {
                    return Err("Unexpected Google Cloud lookup identity".into());
                }
                Ok(LaunchState::Active)
            }
            _ => Err("Ambiguous Google Cloud name lookup".into()),
        }
    }

    pub async fn gce_machine(&self, expected: &GceMachine) -> Result<GceMachine, String> {
        if !token(&expected.client_token) {
            return Err("Invalid Google Cloud launch token".into());
        }
        let instance = format!("tauminus-{}", expected.client_token);
        let (row, _, number) = self
            .gce_json(
                &expected.scope,
                &[
                    "describe",
                    &instance,
                    "--zone",
                    &expected.scope.zone,
                    FIELDS,
                ],
            )
            .await?;
        let actual = machine(&expected.scope.project, number.as_deref(), &row)?;
        if actual.scope != expected.scope
            || actual.instance_id != expected.instance_id
            || actual.worktree != expected.worktree
            || actual.client_token != expected.client_token
            || actual.expires_at != expected.expires_at
        {
            return Err("The Google Cloud instance ID or ownership labels changed.".into());
        }
        Ok(actual)
    }

    pub async fn gce_host_key(&self, expected: &GceMachine) -> Result<String, String> {
        let current = self.gce_machine(expected).await?;
        let instance = format!("tauminus-{}", current.client_token);
        let run = self
            .gce_run(
                &current.scope,
                &[
                    "get-serial-port-output",
                    &instance,
                    "--zone",
                    &current.scope.zone,
                    "--port",
                    "1",
                    "--start",
                    "0",
                ],
            )
            .await?;
        if run.stdout.len() > 1024 * 1024 {
            return Err("Google Cloud serial output exceeds 1 MiB".into());
        }
        let console = std::str::from_utf8(&run.stdout)
            .map_err(|_| "Unreadable Google Cloud serial output")?;
        let marker = format!(
            "TAUMINUS_GCE_HOST_KEY_V1 {} {} ",
            current.instance_id, current.client_token
        );
        let key = marked_ed25519(console, &marker)?;
        self.gce_machine(&current).await?;
        Ok(key)
    }

    pub async fn gce_terminate(&self, expected: &GceMachine) -> Result<(), String> {
        let current = self.gce_machine(expected).await?;
        let instance = format!("tauminus-{}", current.client_token);
        self.gce_run(
            &current.scope,
            &["delete", &instance, "--zone", &current.scope.zone],
        )
        .await?;
        if self
            .gce_launch_state(&current.scope, &current.client_token)
            .await?
            != LaunchState::Absent
        {
            return Err(
                "Google Cloud has not confirmed removal. Refresh the project inventory.".into(),
            );
        }
        Ok(())
    }
}
