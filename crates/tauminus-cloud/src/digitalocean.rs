// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Droplets created by the desktop user's doctl. All actions use the same
//! team-verified credential for their check and dispatch, even if a context changes.
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;
use tauminus_cli::Run;

use crate::machines::{CreateError, Inventory, LaunchState, Machine, marked_ed25519};
use crate::{Clis, MAX_INSTANCES, MAX_OUTPUT, valid_scope};

const OWNER: &str = "tauminus-worktree-v1";
const IMAGE: &str = "ubuntu-24-04-x64";
const API: &str = "https://api.digitalocean.com";
const UNVERIFIED: &str = "DigitalOcean did not confirm the expected Droplet and ownership tags.";
const CREATE_DENIED: &str = "DigitalOcean refused to create the Droplet. Check the team permissions, limits and launch settings before retrying.";
const BOOTSTRAP: &str = include_str!("digitalocean-bootstrap.sh");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropletScope {
    pub context: String,
    pub team: String,
    pub region: String,
}

fn slug(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn number(id: &str) -> bool {
    id.parse::<u64>()
        .is_ok_and(|n| n > 0 && n.to_string() == id)
}

impl DropletScope {
    /// # Errors
    /// The named local context, expected team UUID or region is malformed.
    pub fn validate(&self) -> Result<(), String> {
        if !valid_scope(&self.context) || !slug(&self.team, 64) || !slug(&self.region, 32) {
            return Err(
                "Choose a doctl context, the team UUID from doctl account get, and a region slug."
                    .into(),
            );
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct DropletLaunch {
    pub scope: DropletScope,
    pub size: String,
    pub ssh_key_id: String,
    pub worktree: String,
    pub client_token: String,
    pub expires_at: u64,
}

impl DropletLaunch {
    /// # Errors
    /// A launch term cannot be represented as a single approved argument or tag.
    pub fn validate(&self) -> Result<(), String> {
        self.scope.validate()?;
        if !slug(&self.size, 64)
            || !number(&self.ssh_key_id)
            || !slug(&self.worktree, 80)
            || !valid_token(&self.client_token)
            || self.expires_at == 0
        {
            return Err(
                "Invalid Droplet size, account SSH key ID, worktree, launch token or expiry."
                    .into(),
            );
        }
        Ok(())
    }
}

fn valid_token(token: &str) -> bool {
    token.len() == 32
        && token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

struct Session {
    program: PathBuf,
    token: Run,
    deadline: Duration,
}

impl Session {
    async fn open(clis: &Clis, scope: &DropletScope) -> Result<Self, String> {
        scope.validate()?;
        let program = clis.program("doctl")?;
        let token = tauminus_cli::run(
            "doctl",
            &program,
            &[
                "auth",
                "token",
                "--context",
                &scope.context,
                "--api-url",
                API,
                "--trace=false",
                "--verbose=false",
            ],
            &[],
            clis.deadline,
            16 * 1024,
            0,
        )
        .await
        .map_err(|_| "Cannot read the selected doctl credential.")?;
        if !token.status.success() {
            return Err("Sign in to the selected doctl context.".into());
        }
        let session = Self {
            program,
            token,
            deadline: clis.deadline,
        };
        let account = session.json(&["account", "get"]).await?;
        let account = one(&account).ok_or("doctl returned an ambiguous account.")?;
        if account.pointer("/team/uuid").and_then(Value::as_str) != Some(&scope.team) {
            return Err(
                "The doctl credential does not belong to the approved DigitalOcean team.".into(),
            );
        }
        Ok(session)
    }

    async fn run(&self, args: &[&str]) -> Result<Run, String> {
        let token = std::str::from_utf8(&self.token.stdout)
            .ok()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic()))
            .ok_or("Invalid doctl credential.")?;
        // Only the default context honors the token environment variable. An empty config
        // also excludes stored OAuth refresh credentials and per-command option overrides.
        let empty = if cfg!(windows) { "NUL" } else { "/dev/null" };
        let mut scoped = args.to_vec();
        scoped.extend([
            "--context",
            "default",
            "--config",
            empty,
            "--api-url",
            API,
            "--output",
            "json",
            "--http-retry-max",
            "0",
            "--trace=false",
            "--verbose=false",
        ]);
        tauminus_cli::run_with_error_summary(
            "doctl",
            &self.program,
            &scoped,
            tauminus_cli::ChildEnv {
                set: &[("DIGITALOCEAN_ACCESS_TOKEN", token)],
                remove: &[],
            },
            self.deadline,
            (MAX_OUTPUT, 0),
            |stderr, complete| {
                if complete && stderr.is_empty() {
                    String::new()
                } else if complete && stderr_create_refusal(stderr) {
                    CREATE_DENIED.to_owned()
                } else {
                    UNVERIFIED.to_owned()
                }
            },
        )
        .await
        .map_err(|_| "DigitalOcean did not confirm the command.".into())
    }

    async fn json(&self, args: &[&str]) -> Result<Value, String> {
        let run = self.run(args).await?;
        if !run.status.success() {
            return Err("doctl could not verify the requested resource.".into());
        }
        serde_json::from_slice(&run.stdout).map_err(|_| "doctl returned unreadable JSON.".into())
    }

    async fn exact(
        &self,
        expected: &Machine<DropletScope>,
    ) -> Result<Machine<DropletScope>, String> {
        if !number(&expected.instance_id) {
            return Err(UNVERIFIED.into());
        }
        let data = self
            .json(&["compute", "droplet", "get", &expected.instance_id])
            .await?;
        let row = one(&data)
            .and_then(|v| machine(v, &expected.scope))
            .ok_or(UNVERIFIED)?;
        if row.instance_id != expected.instance_id
            || row.worktree != expected.worktree
            || row.client_token != expected.client_token
            || row.expires_at != expected.expires_at
        {
            return Err(UNVERIFIED.into());
        }
        Ok(row)
    }

    async fn launch_state(
        &self,
        token: &str,
        original: Option<&str>,
    ) -> Result<LaunchState, String> {
        let name = format!("tauminus-{token}");
        for gpu in [false, true] {
            for v in self.list(gpu, false).await? {
                let id = v["id"]
                    .as_u64()
                    .filter(|id| *id > 0)
                    .ok_or(UNVERIFIED)?
                    .to_string();
                if original == Some(id.as_str()) || v["name"] == name {
                    return Ok(LaunchState::Active);
                }
            }
        }
        // A Droplet's name and tags can change. Only its original ID can establish absence.
        Ok(if original.is_some() {
            LaunchState::Absent
        } else {
            LaunchState::Unresolved
        })
    }

    async fn list(&self, gpu: bool, tagged: bool) -> Result<Vec<Value>, String> {
        let mut args = vec!["compute", "droplet", "list"];
        // doctl's default list excludes GPUs, and --gpus cannot accompany --tag-name.
        if gpu {
            args.push("--gpus");
        } else if tagged {
            args.extend(["--tag-name", OWNER]);
        }
        match self.json(&args).await? {
            Value::Array(rows) if rows.len() <= MAX_INSTANCES => Ok(rows),
            _ => Err(UNVERIFIED.into()),
        }
    }
}

// godo's ErrorResponse identifies the failed HTTP method, URL and status.
// A transport failure or a failed lookup after a successful POST has no such proof.
fn create_refusal_status(detail: &str) -> Option<&str> {
    let detail = detail.strip_prefix("Error: ").unwrap_or(detail);
    // godo always prints the separator after the status. The provider's message
    // follows it and can be empty or contain line breaks.
    let (status, _) = detail
        .strip_prefix("POST https://api.digitalocean.com/v2/droplets: ")?
        .split_once(' ')?;
    matches!(status, "400" | "401" | "403" | "422" | "429").then_some(status)
}

fn stderr_create_refusal(stderr: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(stderr) else {
        return false;
    };
    let line = text.trim_end_matches(['\r', '\n']);
    !line.contains(['\r', '\n']) && create_refusal_status(line).is_some()
}

fn json_create_refusal(stdout: &[u8]) -> bool {
    let Ok(Value::Object(reply)) = serde_json::from_slice(stdout) else {
        return false;
    };
    let Some([error]) = reply
        .get("errors")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
    else {
        return false;
    };
    // doctl's JSON mode reports even a failed follow-up read on stdout.
    let Some(status) = error["detail"]
        .as_str()
        .and_then(create_refusal_status)
        .and_then(|code| code.parse::<u64>().ok())
    else {
        return false;
    };
    // doctl 1.160.0 emits only detail. In newer envelopes the separate
    // numeric status must corroborate the refusal.
    reply.len() == 1
        && match error.get("status") {
            Some(value) => value.as_u64() == Some(status),
            None => error.as_object().is_some_and(|fields| fields.len() == 1),
        }
}

fn one(value: &Value) -> Option<&Value> {
    match value.as_array() {
        Some(rows) if rows.len() == 1 => rows.first(),
        None if value.is_object() => Some(value),
        _ => None,
    }
}

fn machine(v: &Value, scope: &DropletScope) -> Option<Machine<DropletScope>> {
    if v.pointer("/region/slug")?.as_str()? != scope.region {
        return None;
    }
    let tags = v["tags"].as_array()?;
    if !tags.iter().any(|t| t.as_str() == Some(OWNER)) {
        return None;
    }
    let tag = |prefix| {
        let mut values = tags.iter().filter_map(|t| t.as_str()?.strip_prefix(prefix));
        let value = values.next()?;
        values.next().is_none().then_some(value)
    };
    let token = tag("tauminus-launch:")?;
    let worktree = tag("tauminus-tree:")?;
    let expires_at = tag("tauminus-expires:")?.parse::<u64>().ok()?;
    let id = v["id"].as_u64()?;
    if id == 0
        || !valid_token(token)
        || !slug(worktree, 80)
        || expires_at == 0
        || v["name"].as_str()? != format!("tauminus-{token}")
    {
        return None;
    }
    let address = v
        .pointer("/networks/v4")
        .and_then(Value::as_array)
        .and_then(|nets| {
            nets.iter().find(|n| n["type"] == "public")?["ip_address"]
                .as_str()?
                .parse::<std::net::Ipv4Addr>()
                .ok()
        })
        .map(|ip| ip.to_string());
    Some(Machine {
        scope: scope.clone(),
        instance_id: id.to_string(),
        worktree: worktree.into(),
        client_token: token.into(),
        expires_at,
        address,
        gce_settings: None,
    })
}

impl Clis {
    /// # Errors
    /// The team or complete inventory cannot be verified.
    pub async fn droplets(&self, scope: &DropletScope) -> Result<Inventory<DropletScope>, String> {
        let s = Session::open(self, scope).await?;
        let mut result = Inventory {
            machines: Vec::new(),
            incomplete: false,
        };
        let mut launches = std::collections::BTreeSet::new();
        let mut rows = s.list(false, true).await?;
        for gpu in s.list(true, false).await? {
            // The same Droplet identity is required for both encodings of empty tags.
            let identifiable = gpu["id"].as_u64().is_some_and(|id| id > 0)
                && gpu["name"]
                    .as_str()
                    .is_some_and(|name| !name.trim().is_empty())
                && gpu
                    .pointer("/region/slug")
                    .and_then(Value::as_str)
                    .is_some_and(|region| slug(region, 32));
            if !identifiable {
                result.incomplete = true;
                continue;
            }
            match gpu.get("tags") {
                None => {}
                Some(Value::Array(tags)) if tags.iter().all(Value::is_string) => {
                    if tags.iter().any(|tag| tag.as_str() == Some(OWNER)) {
                        rows.push(gpu);
                    }
                }
                _ => result.incomplete = true,
            }
        }
        for v in &rows {
            if v.pointer("/region/slug")
                .and_then(Value::as_str)
                .is_some_and(|r| r != scope.region)
            {
                continue;
            }
            match machine(v, scope) {
                Some(m) if launches.insert(m.client_token.clone()) => result.machines.push(m),
                _ => result.incomplete = true,
            }
        }
        Ok(result)
    }

    /// # Errors
    /// Before dispatch a refusal is definitive. A failed or incomplete create receipt is ambiguous.
    pub async fn create_droplet(
        &self,
        r: &DropletLaunch,
        before_dispatch: impl Future<Output = Result<(), String>>,
    ) -> Result<Machine<DropletScope>, CreateError> {
        r.validate().map_err(CreateError::Rejected)?;
        let s = Session::open(self, &r.scope)
            .await
            .map_err(CreateError::Rejected)?;
        let name = format!("tauminus-{}", r.client_token);
        let tags = format!(
            "{OWNER},tauminus-launch:{},tauminus-tree:{},tauminus-expires:{}",
            r.client_token, r.worktree, r.expires_at
        );
        let script = BOOTSTRAP
            .replace("@EXPIRY@", &r.expires_at.to_string())
            .replace("@TEAM@", &r.scope.team)
            .replace("@LAUNCH@", &r.client_token);
        before_dispatch.await.map_err(CreateError::Rejected)?;
        let run = s
            .run(&[
                "compute",
                "droplet",
                "create",
                &name,
                "--region",
                &r.scope.region,
                "--size",
                &r.size,
                "--image",
                IMAGE,
                "--ssh-keys",
                &r.ssh_key_id,
                "--tag-names",
                &tags,
                "--user-data",
                &script,
            ])
            .await
            .map_err(|_| {
                CreateError::Uncertain(
                    "DigitalOcean did not confirm creation. Refresh the inventory before cleanup."
                        .into(),
                )
            })?;
        if !run.status.success() {
            let denied = run.status.code() == Some(1)
                && ((run.error == CREATE_DENIED && run.stdout.is_empty())
                    || (run.error.is_empty() && json_create_refusal(&run.stdout)));
            return Err(if denied {
                CreateError::Rejected(CREATE_DENIED.into())
            } else {
                CreateError::Uncertain(UNVERIFIED.into())
            });
        }
        let reply = serde_json::from_slice(&run.stdout)
            .map_err(|_| CreateError::Uncertain(UNVERIFIED.into()))?;
        let m = one(&reply)
            .and_then(|v| machine(v, &r.scope))
            .ok_or_else(|| CreateError::Uncertain(UNVERIFIED.into()))?;
        if m.client_token != r.client_token
            || m.worktree != r.worktree
            || m.expires_at != r.expires_at
        {
            return Err(CreateError::Uncertain(UNVERIFIED.into()));
        }
        Ok(m)
    }

    /// # Errors
    /// The team, immutable ID or launch tags changed.
    pub async fn droplet(
        &self,
        expected: &Machine<DropletScope>,
    ) -> Result<Machine<DropletScope>, String> {
        Session::open(self, &expected.scope)
            .await?
            .exact(expected)
            .await
    }

    /// # Errors
    /// Inventory is incomplete or authorization was lost.
    pub async fn droplet_state(
        &self,
        scope: &DropletScope,
        token: &str,
        original: Option<&str>,
    ) -> Result<LaunchState, String> {
        Session::open(self, scope)
            .await?
            .launch_state(token, original)
            .await
    }

    /// # Errors
    /// Identity verification failed or the provider did not confirm deletion.
    pub async fn delete_droplet(&self, expected: &Machine<DropletScope>) -> Result<(), String> {
        let s = Session::open(self, &expected.scope).await?;
        let m = s.exact(expected).await?;
        let run = s
            .run(&["compute", "droplet", "delete", &m.instance_id, "--force"])
            .await?;
        if !run.status.success() {
            return Err("DigitalOcean did not confirm deletion. Refresh the inventory.".into());
        }
        if s.launch_state(&m.client_token, Some(&m.instance_id))
            .await?
            != LaunchState::Absent
        {
            return Err("DigitalOcean still lists the Droplet after accepting deletion. Refresh the inventory.".into());
        }
        Ok(())
    }
}

/// # Errors
/// A line copied from the authenticated Recovery Console must name this exact launch.
pub fn recovery_key(m: &Machine<DropletScope>, line: &str) -> Result<String, String> {
    let marker = format!(
        "TAUMINUS_DO_HOST_KEY_V1 {} {} {} ",
        m.scope.team, m.instance_id, m.client_token
    );
    let line = line.trim_end_matches(['\r', '\n']);
    if line.len() > 512 || line.contains(['\r', '\n']) {
        return Err(UNVERIFIED.into());
    }
    let key = marked_ed25519(line, &marker)?;
    if line != format!("{marker}{key}") {
        return Err(UNVERIFIED.into());
    }
    Ok(key)
}
