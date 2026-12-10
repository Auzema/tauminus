// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Desktop-owned Google Compute Engine worktree machines. All operations select
//! an explicit project. Inventory covers every zone so moving zones cannot reset quota.

mod capacity;

use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GceSettings {
    pub machine_type: String,
    pub subnet: String,
}

const FIELDS: &str = "--format=json(id,name,selfLink,zone,labels,networkInterfaces,machineType,scheduling,serviceAccounts,disks,metadata)";
const INSERT_FIELDS: &str = "--format=json(id,name,selfLink,zone,operationType,targetLink,targetId,status,error,httpErrorStatusCode)";
pub const UNVERIFIED: &str = "The effective Google Cloud launch settings could not be verified. Review this VM in Compute Engine for manual cleanup.";
const IMAGE_PROJECT: &str = "debian-cloud";
const IMAGE_FAMILY: &str = "debian-12";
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

fn immutable_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| {
        id.parse::<u64>()
            .is_ok_and(|v| v != 0 && v.to_string() == *id)
    })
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
    let id = immutable_id(&row["id"]).ok_or("Missing immutable Google Cloud instance ID")?;
    Ok((
        GceScope {
            project: project.into(),
            zone: zone.into(),
        },
        id.into(),
        instance,
    ))
}

fn effective_settings(
    scope: &GceScope,
    number: Option<&str>,
    row: &Value,
    expiry: u32,
) -> Option<GceSettings> {
    let scheduling = &row["scheduling"];
    let end = OffsetDateTime::parse(scheduling["terminationTime"].as_str()?, &Rfc3339).ok()?;
    let [boot] = row["disks"].as_array()?.as_slice() else {
        return None;
    };
    let [nic] = row["networkInterfaces"].as_array()?.as_slice() else {
        return None;
    };
    let mut login_keys = row["metadata"]["items"].as_array()?.iter().filter(|item| {
        item["key"]
            .as_str()
            .is_some_and(|key| key.eq_ignore_ascii_case("enable-oslogin"))
    });
    let login = login_keys.next()?;
    if end.unix_timestamp() != i64::from(expiry)
        || end.nanosecond() != 0
        || scheduling["instanceTerminationAction"] != "DELETE"
        || boot["boot"] != true
        || boot["autoDelete"] != true
        || row
            .get("serviceAccounts")
            .is_some_and(|accounts| !accounts.as_array().is_some_and(Vec::is_empty))
        || login["key"] != "enable-oslogin"
        || !login["value"].as_str()?.eq_ignore_ascii_case("TRUE")
        || login_keys.next().is_some()
    {
        return None;
    }
    let machine_type = scoped_resource(&row["machineType"], &scope.project, number)?
        .strip_prefix(&format!("zones/{}/machineTypes/", scope.zone))?;
    let subnet = scoped_resource(&nic["subnetwork"], &scope.project, number)?
        .strip_prefix(&format!("regions/{}/subnetworks/", scope.region()?))?;
    (name(machine_type) && name(subnet)).then(|| GceSettings {
        machine_type: machine_type.into(),
        subnet: subnet.into(),
    })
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
    let gce_settings = effective_settings(&scope, number, row, expires_at);
    Ok(Machine {
        scope,
        gce_settings,
        instance_id,
        worktree: worktree.into(),
        client_token: client_token.into(),
        expires_at: u64::from(expires_at),
        address,
    })
}

// A failed operation poll can follow a successful insert. Only an insert-specific
// rejection from gcloud establishes that this single-instance create was refused.
fn rejected_create(stderr: &[u8], launch: &GceLaunch) -> bool {
    let Ok(text) = std::str::from_utf8(stderr) else {
        return false;
    };
    let mut lines = text.lines();
    let Some(header) = lines
        .find(|line| line.trim_start().starts_with("ERROR:"))
        .and_then(|line| {
            line.trim_start()
                .strip_prefix("ERROR: (gcloud.compute.instances.create)")
        })
        .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
        .map(str::trim)
    else {
        return false;
    };
    let header = if header.is_empty() {
        lines
            .find(|line| !line.trim().is_empty())
            .unwrap_or_default()
            .trim()
    } else {
        header
    };
    // Keep YAML indentation and parse the entire single document, including any error details.
    if header == "---"
        || ["code:", "message:", "errorDetails:"]
            .iter()
            .any(|key| header.starts_with(key))
    {
        let yaml = std::iter::once(header)
            .chain(lines)
            .collect::<Vec<_>>()
            .join("\n");
        return capacity::yaml_refusal(&yaml, launch);
    }
    let mut lines = lines.map(str::trim).filter(|line| !line.is_empty());
    let detail = if header == "Could not fetch resource:" || header == "Could not create resource:"
    {
        let Some(line) = lines.next().and_then(|line| line.strip_prefix("- ")) else {
            return false;
        };
        line
    } else {
        header
    };
    if lines
        .clone()
        .any(|line| line.starts_with("ERROR:") || line.starts_with("- "))
    {
        return false;
    }
    let message = std::iter::once(detail.strip_prefix("- ").unwrap_or(detail))
        .chain(lines)
        .collect::<Vec<_>>()
        .join(" ");
    capacity::message_code(&message, launch).is_some() || rejected_insert_detail(detail)
}

fn rejected_insert_detail(detail: &str) -> bool {
    let detail = detail
        .strip_prefix("PERMISSION_DENIED: ")
        .or_else(|| detail.strip_prefix("HTTPError 403: "))
        .unwrap_or(detail);
    let quota = detail
        .strip_prefix("Quota '")
        .and_then(|message| message.split_once("' exceeded."));
    let withheld = detail
        .strip_prefix("Required '")
        .and_then(|message| message.split_once("' permission for "))
        .or_else(|| {
            detail
                .strip_prefix("Permission '")?
                .split_once("' denied on resource ")
        });
    withheld.is_some_and(|(permission, resource)| {
        !resource.trim().is_empty()
            && matches!(
                permission,
                "compute.instances.create"
                    | "compute.instances.setMetadata"
                    | "compute.instances.setLabels"
                    | "compute.subnetworks.use"
                    | "compute.subnetworks.useExternalIp"
                    | "compute.disks.create"
                    | "compute.images.useReadOnly"
            )
    }) || matches!(
        quota,
        Some((
            "CPUS"
                | "CPUS_ALL_REGIONS"
                | "CPUS_PER_VM_FAMILY"
                | "N2_CPUS"
                | "N2D_CPUS"
                | "C2_CPUS"
                | "C2D_CPUS"
                | "C3_CPUS"
                | "A2_CPUS"
                | "M1_CPUS"
                | "M2_CPUS"
                | "M3_CPUS"
                | "T2A_CPUS"
                | "T2D_CPUS"
                | "OPTIMIZED_CPUS"
                | "INSTANCES"
                | "IN_USE_ADDRESSES"
                | "DISKS_TOTAL_GB",
            _
        ))
    ) || detail.starts_with("Invalid value for field 'resource.")
}

fn is_capacity_error(error: &Value) -> bool {
    matches!(
        error["code"].as_str(),
        Some(
            "QUOTA_EXCEEDED"
                | "POOL_CAPACITY_INSUFFICIENT"
                | "ZONE_RESOURCE_POOL_EXHAUSTED"
                | "ZONE_RESOURCE_POOL_EXHAUSTED_WITH_DETAILS"
                | "REGION_RESOURCE_POOL_EXHAUSTED_WITH_DETAILS"
        )
    )
}

// Only accept the attached zonal disk in the same project and zone as the instance.
fn boot_path<'a>(scope: &GceScope, number: Option<&str>, row: &'a Value) -> Option<&'a str> {
    let [disk] = row["disks"].as_array()?.as_slice() else {
        return None;
    };
    let path = scoped_resource(&disk["source"], &scope.project, number)?;
    let disk_name = path.strip_prefix(&format!("zones/{}/disks/", scope.zone))?;
    (disk["boot"] == true && disk["autoDelete"] == true && name(disk_name)).then_some(path)
}

impl Clis {
    // Batch by resource name. The exact project, zone, link and immutable image ID
    // are checked on the returned records, even if a provider filter is incomplete.
    async fn boot_resources(
        &self,
        project: &str,
        collection: &str,
        names: &BTreeSet<&str>,
    ) -> Vec<Value> {
        let mut rows = Vec::new();
        let names: Vec<_> = names.iter().copied().collect();
        for batch in names.chunks(48) {
            let filter = format!("name=({})", batch.join(" "));
            let fields = if collection == "images" {
                "--format=json(selfLink,id,family)"
            } else {
                "--format=json(selfLink,sourceImage,sourceImageId)"
            };
            let mut args = vec![
                "compute",
                collection,
                "list",
                "--filter",
                &filter,
                "--project",
                project,
                "--limit",
                "10001",
                fields,
                "--quiet",
            ];
            if collection == "images" {
                args.extend(["--no-standard-images", "--show-deprecated"]);
            }
            if let Ok(Value::Array(found)) = self.run(&GCLOUD, &args).await {
                rows.extend(found.into_iter().take(MAX_INSTANCES));
            }
        }
        rows
    }

    async fn approved_boot_disks(
        &self,
        project: &str,
        number: Option<&str>,
        instances: &[Value],
    ) -> BTreeSet<String> {
        let requested: BTreeSet<_> = instances
            .iter()
            .take(MAX_INSTANCES)
            .filter_map(|row| {
                let (scope, _, _) = identity(project, number, row).ok()?;
                boot_path(&scope, number, row)
            })
            .collect();
        let disk_names = requested
            .iter()
            .filter_map(|path| path.rsplit('/').next())
            .collect();
        let disks = self.boot_resources(project, "disks", &disk_names).await;
        let mut sources = Vec::new();
        for disk in &disks {
            let Some(path) = scoped_resource(&disk["selfLink"], project, number) else {
                continue;
            };
            if !requested.contains(path) {
                continue;
            }
            let Some((IMAGE_PROJECT, source)) = project_resource(&disk["sourceImage"]) else {
                continue;
            };
            let Some(image) = source.strip_prefix("global/images/").filter(|n| name(n)) else {
                continue;
            };
            let Some(id) = disk["sourceImageId"].as_str().filter(|s| {
                s.parse::<u64>()
                    .is_ok_and(|v| v != 0 && v.to_string() == *s)
            }) else {
                continue;
            };
            sources.push((path, image, id));
        }
        let names = sources.iter().map(|&(_, image, _)| image).collect();
        let images = self.boot_resources(IMAGE_PROJECT, "images", &names).await;
        let approved: BTreeSet<_> = images
            .iter()
            .filter_map(|image| {
                let (owner, path) = project_resource(&image["selfLink"])?;
                (owner == IMAGE_PROJECT && image["family"] == IMAGE_FAMILY)
                    .then_some((path.strip_prefix("global/images/")?, image["id"].as_str()?))
            })
            .collect();
        sources
            .into_iter()
            .filter(|&(_, image, id)| approved.contains(&(image, id)))
            .map(|(disk, _, _)| disk.to_owned())
            .collect()
    }

    async fn approved_boot_disk(
        &self,
        scope: &GceScope,
        number: Option<&str>,
        row: &Value,
    ) -> bool {
        let Some(path) = boot_path(scope, number, row) else {
            return false;
        };
        self.approved_boot_disks(&scope.project, number, std::slice::from_ref(row))
            .await
            .contains(path)
    }

    async fn gce_run(
        &self,
        scope: &GceScope,
        args: &[&str],
        create: Option<&GceLaunch>,
    ) -> Result<tauminus_cli::Run, CreateError> {
        use CreateError::{Rejected, Uncertain};
        scope.validate().map_err(Rejected)?;
        let program = self.find(&GCLOUD).map_err(Rejected)?;
        let mut command = vec!["compute", "instances"];
        command.extend_from_slice(args);
        command.extend_from_slice(&["--project", &scope.project, "--quiet"]);
        let (run, stderr) = tauminus_cli::run_with_stderr(
            GCLOUD.name,
            &program,
            &command,
            tauminus_cli::ChildEnv {
                set: &[],
                remove: &[],
            },
            self.deadline,
            crate::MAX_OUTPUT,
            0,
        )
        .await
        .map_err(Uncertain)?;
        if !run.status.success() {
            if let Some(launch) = create
                && run.status.code() == Some(1)
                && run.stdout.iter().all(u8::is_ascii_whitespace)
                && stderr
                    .as_ref()
                    .is_some_and(|text| rejected_create(text, launch))
            {
                return Err(Rejected("Google Cloud rejected the create request. Check the create permission, quota, zonal capacity and launch settings before retrying.".into()));
            }
            return Err(Uncertain(format!(
                "gcloud did not confirm {} ({}). Check the project inventory.",
                args[0], run.status
            )));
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
            [
                &row["zone"],
                &row["selfLink"],
                &row["targetLink"],
                &row["machineType"],
                &row["disks"][0]["source"],
                &row["networkInterfaces"][0]["subnetwork"],
            ]
            .into_iter()
            .any(|resource| {
                project_resource(resource).is_some_and(|(owner, _)| {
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
        create: Option<&GceLaunch>,
    ) -> Result<(Value, bool, Option<String>), CreateError> {
        let run = self.gce_run(scope, args, create).await?;
        let json = serde_json::from_slice(&run.stdout)
            .map_err(|_| CreateError::Uncertain("gcloud returned unreadable JSON".into()))?;
        let number = self.gce_project_number(&scope.project, &json).await;
        // Unverifiable numeric rows cannot authorize capacity or SSH.
        // Other rows may carry a fully verified textual project ID.
        let incomplete = !run.error.is_empty() || number.is_err();
        Ok((json, incomplete, number.unwrap_or_default()))
    }

    // The synchronous create command returns an instance fetched by reusable name.
    // Only the insert operation binds this launch to an immutable instance ID.
    async fn gce_insert_target(
        &self,
        scope: &GceScope,
        instance: &str,
        insert: &Value,
        mut number: Option<String>,
        record: impl FnOnce(&str) -> Result<(), String>,
    ) -> Result<String, CreateError> {
        use CreateError::{Rejected, Uncertain};
        let unknown = || {
            Uncertain(
                "Cannot verify the Google Cloud insert operation. Check the project inventory."
                    .into(),
            )
        };
        let op_name = insert["name"]
            .as_str()
            .filter(|s| name(s))
            .ok_or_else(unknown)?;
        let op_id = immutable_id(&insert["id"]).ok_or_else(unknown)?;
        let zone = format!("zones/{}", scope.zone);
        let op_path = format!("{zone}/operations/{op_name}");
        let target_path = format!("{zone}/instances/{instance}");
        let mut target = None;
        let mut record = Some(record);
        let wait = async {
            let mut op = insert.clone();
            loop {
                let path =
                    |field: &str| scoped_resource(&op[field], &scope.project, number.as_deref());
                if op["name"] != op_name
                    || immutable_id(&op["id"]) != Some(op_id)
                    || op["operationType"] != "insert"
                    || path("selfLink") != Some(&op_path)
                    || path("zone") != Some(&zone)
                    || path("targetLink") != Some(&target_path)
                    || !matches!(op["status"].as_str(), Some("PENDING" | "RUNNING" | "DONE"))
                {
                    return Err(unknown());
                }
                let current = match &op["targetId"] {
                    Value::Null => None,
                    id => Some(immutable_id(id).ok_or_else(unknown)?),
                };
                if let (Some(previous), Some(id)) = (target.as_deref(), current)
                    && previous != id
                {
                    return Err(unknown());
                }
                if !op["error"].is_null() || !op["httpErrorStatusCode"].is_null() {
                    if op["status"] == "DONE"
                        && op["error"]["errors"].as_array().is_some_and(|errors| {
                            !errors.is_empty() && errors.iter().all(is_capacity_error)
                        })
                    {
                        return Err(Rejected("Google Cloud rejected the insert because its allocation quota or capacity was unavailable.".into()));
                    }
                    return Err(unknown());
                }
                if let Some(id) = current
                    && let Some(record) = record.take()
                {
                    record(id).map_err(Uncertain)?;
                    target = Some(id.to_owned());
                }
                if op["status"] == "DONE" {
                    return target.ok_or_else(unknown);
                }
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                op = self
                    .run(
                        &GCLOUD,
                        &[
                            "compute",
                            "operations",
                            "describe",
                            op_name,
                            "--zone",
                            &scope.zone,
                            "--project",
                            &scope.project,
                            INSERT_FIELDS,
                            "--quiet",
                        ],
                    )
                    .await
                    .map_err(|_| unknown())?;
                if number.is_none() {
                    number = self
                        .gce_project_number(&scope.project, &op)
                        .await
                        .map_err(Uncertain)?;
                }
            }
        };
        tokio::time::timeout(self.deadline, wait)
            .await
            .map_err(|_| unknown())?
    }

    pub async fn gce_create(&self, launch: &GceLaunch) -> Result<GceMachine, CreateError> {
        self.gce_create_recording_target(launch, |_| Ok(())).await
    }

    /// Records the insert target before an instance lookup or another operation read can fail.
    pub async fn gce_create_recording_target(
        &self,
        launch: &GceLaunch,
        record_target: impl FnOnce(&str) -> Result<(), String>,
    ) -> Result<GceMachine, CreateError> {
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
                    IMAGE_PROJECT,
                    "--image-family",
                    IMAGE_FAMILY,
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
                    "--async",
                    INSERT_FIELDS,
                ],
                Some(launch),
            )
            .await?;
        let Some([insert]) = reply.as_array().map(Vec::as_slice) else {
            return Err(Uncertain(
                "gcloud did not acknowledge exactly one insert operation".into(),
            ));
        };
        let instance_id = self
            .gce_insert_target(&launch.scope, &instance, insert, number, record_target)
            .await?;
        self.gce_machine(&Machine {
            scope: launch.scope.clone(),
            instance_id,
            worktree: launch.worktree.clone(),
            client_token: launch.client_token.clone(),
            expires_at: launch.expires_at,
            address: None,
            gce_settings: Some(GceSettings {
                machine_type: launch.machine_type.clone(),
                subnet: launch.subnet.clone(),
            }),
        })
        .await
        .map_err(Uncertain)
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
                None,
            )
            .await
            .map_err(|error| error.to_string())?;
        let rows = reply
            .as_array()
            .ok_or("Expected a Google Cloud instance list")?;
        let mut incomplete = warning || rows.len() > MAX_INSTANCES;
        let approved = self
            .approved_boot_disks(&scope.project, number.as_deref(), rows)
            .await;
        let mut verified = BTreeMap::new();
        for row in rows.iter().take(MAX_INSTANCES) {
            let Ok((location, id, _)) = identity(&scope.project, number.as_deref(), row) else {
                incomplete = true;
                continue;
            };
            match verified.entry((location.zone, id)) {
                Entry::Vacant(slot) => {
                    let mut owned = machine(&scope.project, number.as_deref(), row).ok();
                    if let Some(ref mut machine) = owned
                        && !boot_path(&machine.scope, number.as_deref(), row)
                            .is_some_and(|p| approved.contains(p))
                    {
                        machine.gce_settings = None;
                    }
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
                None,
            )
            .await
            .map_err(|error| error.to_string())?;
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
                None,
            )
            .await
            .map_err(|error| error.to_string())?;
        let actual = machine(&expected.scope.project, number.as_deref(), &row)?;
        if actual.scope != expected.scope
            || actual.instance_id != expected.instance_id
            || actual.worktree != expected.worktree
            || actual.client_token != expected.client_token
            || actual.expires_at != expected.expires_at
        {
            return Err("The Google Cloud instance ID or ownership labels changed.".into());
        }
        if actual.gce_settings.is_none()
            || expected
                .gce_settings
                .as_ref()
                .is_some_and(|settings| actual.gce_settings.as_ref() != Some(settings))
        {
            return Err(UNVERIFIED.into());
        }
        if !self
            .approved_boot_disk(&actual.scope, number.as_deref(), &row)
            .await
        {
            return Err(UNVERIFIED.into());
        }
        Ok(actual)
    }

    pub async fn gce_host_key(
        &self,
        expected: &GceMachine,
    ) -> Result<(GceMachine, String), String> {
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
                None,
            )
            .await
            .map_err(|error| error.to_string())?;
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
        Ok((self.gce_machine(&current).await?, key))
    }
}
