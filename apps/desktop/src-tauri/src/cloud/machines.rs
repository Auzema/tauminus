// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! EC2 desktop lifecycle. A reservation is durable before the first paid request.

pub(super) mod state;
#[cfg(test)]
mod tests;
pub(super) mod trust;

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_cloud::Clis;
use tauminus_cloud::machines::{Ec2CreateError, Ec2Inventory, Ec2Launch, Ec2Machine, Ec2Scope};
use tauri::State;

use crate::ipc::{CommandError, ErrorCode};
use crate::projects::ProjectsState;
use state::Book;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CloudMachineScope {
    profile: String,
    account: String,
    region: String,
}

impl From<&CloudMachineScope> for Ec2Scope {
    fn from(s: &CloudMachineScope) -> Self {
        Self {
            profile: s.profile.clone(),
            account: s.account.clone(),
            region: s.region.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CloudMachineAsk {
    scope: CloudMachineScope,
    worktree: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkout: Option<String>,
    image_id: String,
    instance_type: String,
    subnet_id: String,
    security_group_id: String,
    key_name: String,
    ttl_hours: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CloudMachineView {
    scope: CloudMachineScope,
    worktree: String,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    checkout: Option<String>,
    instance_id: String,
    client_token: String,
    expires_at: u32,
    address: Option<String>,
}

impl CloudMachineView {
    fn from_provider(m: &Ec2Machine) -> Result<Self, CommandError> {
        Ok(Self {
            scope: CloudMachineScope {
                profile: m.scope.profile.clone(),
                account: m.scope.account.clone(),
                region: m.scope.region.clone(),
            },
            worktree: m.worktree.clone(),
            project_id: None,
            checkout: None,
            instance_id: m.instance_id.clone(),
            client_token: m.client_token.clone(),
            expires_at: m
                .expires_at
                .try_into()
                .map_err(|_| invalid("Invalid EC2 expiry"))?,
            address: m.address.clone(),
        })
    }
}

fn invalid(s: &str) -> CommandError {
    CommandError::new(ErrorCode::InvalidArgument, s)
}
fn failed(e: impl std::fmt::Display) -> CommandError {
    CommandError::new(ErrorCode::CheckFailed, e.to_string())
}
fn now() -> Result<u32, CommandError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(failed)?
        .as_secs()
        .try_into()
        .map_err(failed)
}

pub(crate) struct Machines {
    pub(super) directories: super::quota::Directories,
    clis: Clis,
}
impl Machines {
    pub(crate) fn new(config: &Path, clis: Clis) -> Self {
        Self {
            directories: super::quota::Directories::new(config),
            clis,
        }
    }

    async fn inventory(&self, scope: &CloudMachineScope) -> Result<Ec2Inventory, CommandError> {
        self.clis.ec2_machines(&scope.into()).await.map_err(failed)
    }

    async fn current(&self, receipt: &CloudMachineView) -> Result<Ec2Machine, CommandError> {
        let expected = Ec2Machine {
            scope: (&receipt.scope).into(),
            instance_id: receipt.instance_id.clone(),
            worktree: receipt.worktree.clone(),
            client_token: receipt.client_token.clone(),
            expires_at: u64::from(receipt.expires_at),
            address: None,
        };
        self.clis.ec2_machine(&expected).await.map_err(failed)
    }

    async fn list(&self, scope: &CloudMachineScope) -> Result<CloudMachineInventory, CommandError> {
        let inventory = self.inventory(scope).await?;
        // The ledger supplies optional local labels for already verified EC2 receipts.
        let book = Book::open(&self.directories.ec2).ok();
        let mut result = CloudMachineInventory {
            machines: Vec::new(),
            incomplete: inventory.incomplete,
        };
        for machine in inventory.machines {
            let view = match &book {
                Some(book) => book.view(&machine),
                None => CloudMachineView::from_provider(&machine),
            };
            match view {
                Ok(view) => result.machines.push(view),
                Err(_) => result.incomplete = true,
            }
        }
        Ok(result)
    }

    async fn forget(&self, scope: &CloudMachineScope) -> Result<(), CommandError> {
        let mut book = Book::open(&self.directories.ec2)?;
        if !book.scopes().contains(scope) {
            return Ok(());
        }
        let inventory = self.inventory(scope).await?;
        if inventory.incomplete || !inventory.machines.is_empty() {
            return Err(failed(
                "Only a fully checked, empty AWS scope can be forgotten.",
            ));
        }
        let clis = self.clis.clone();
        book.forget(scope, now()?, move |scope, token| {
            let clis = clis.clone();
            async move { clis.ec2_launch_state(&scope, &token).await }
        })
        .await
    }

    async fn create(
        &self,
        ask: &CloudMachineAsk,
        folder: &Path,
    ) -> Result<CloudMachineView, CommandError> {
        let mut books = self.directories.lock(folder)?;
        self.directories
            .managed
            .check_cli(&books, &ask.worktree)
            .await?;
        books
            .azure
            .check_other_provider(&self.clis, folder, now()?)
            .await?;
        let book = &mut books.ec2;
        let inventory = self.inventory(&ask.scope).await?;
        if inventory.incomplete
            || inventory
                .machines
                .iter()
                .any(|m| u32::try_from(m.expires_at).is_err())
        {
            return Err(failed(
                "EC2 returned an incomplete inventory. Resolve unreadable instances before launching.",
            ));
        }
        let rows = inventory.machines;
        let time = now()?;
        let clis = self.clis.clone();
        book.reconcile(ask, folder, &rows, time, move |scope, token| {
            let clis = clis.clone();
            async move { clis.ec2_launch_state(&scope, &token).await }
        })
        .await?;
        let (request, fresh) = book.reserve(ask, folder, &rows, now()?)?;
        if let Some(existing) = rows
            .iter()
            .find(|m| m.worktree == request.worktree && m.client_token == request.client_token)
        {
            if existing.expires_at != request.expires_at {
                return Err(failed(
                    "The provider's launch expiry differs from the reserved expiry.",
                ));
            }
            book.observed(existing, now()?)?;
            return book.view(existing);
        }
        let machine = match self.clis.ec2_create(&request).await {
            Ok(machine) => machine,
            Err(Ec2CreateError::Rejected(reason)) => {
                // A rejection on a retry says nothing about the first dispatch.
                if fresh {
                    book.rejected(&request.client_token)?;
                }
                return Err(failed(reason));
            }
            Err(Ec2CreateError::Uncertain(reason)) => return Err(failed(reason)),
        };
        book.observed(&machine, now()?)?;
        book.view(&machine)
    }
}

fn safe_word(text: &str, max: usize) -> bool {
    !text.is_empty()
        && text.len() <= max
        && !text.starts_with('-')
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CloudMachineInventory {
    machines: Vec<CloudMachineView>,
    incomplete: bool,
}

impl CloudMachineAsk {
    fn tag(&self) -> String {
        use sha2::{Digest as _, Sha256};
        match &self.checkout {
            None => self.worktree.clone(),
            Some(checkout) => {
                let mut hash = Sha256::new();
                hash.update(self.worktree.as_bytes());
                hash.update([0]);
                hash.update(checkout.as_bytes());
                use std::fmt::Write as _;
                let mut tag = String::from("task-");
                for byte in hash.finalize() {
                    write!(&mut tag, "{byte:02x}").expect("writing to String");
                }
                tag
            }
        }
    }

    fn validate(&self) -> Result<(), CommandError> {
        if !(1..=24).contains(&self.ttl_hours)
            || !safe_word(&self.worktree, 128)
            || !safe_word(&self.scope.profile, 64)
            || self.scope.account.len() != 12
            || !self.scope.account.bytes().all(|b| b.is_ascii_digit())
            || !safe_word(&self.scope.region, 32)
            || ![
                &self.image_id,
                &self.instance_type,
                &self.subnet_id,
                &self.security_group_id,
                &self.key_name,
            ]
            .iter()
            .all(|s| safe_word(s, 255))
        {
            return Err(invalid(
                "Invalid EC2 scope, worktree, launch settings or 1–24 hour expiry.",
            ));
        }
        Ok(())
    }

    fn question(&self, folder: &Path) -> String {
        format!(
            "Create one billable EC2 instance?\n\nProject: {}\nFolder: {}\nAWS profile: {}\nAccount: {}\nRegion: {}\nAMI: {}\nType: {}\nSubnet: {}\nSecurity group: {}\nSSH key pair: {}\nExpiry: {} hours\n\nAWS bills this account until the instance is terminated.",
            self.worktree,
            folder.display(),
            self.scope.profile,
            self.scope.account,
            self.scope.region,
            self.image_id,
            self.instance_type,
            self.subnet_id,
            self.security_group_id,
            self.key_name,
            self.ttl_hours
        )
    }
}

pub(super) async fn approve<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    question: String,
    action: &'static str,
) -> Result<(), CommandError> {
    let yes = tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
        app.dialog()
            .message(question)
            .title("Worktree machines")
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(
                action.into(),
                "Cancel".into(),
            ))
            .blocking_show()
    })
    .await
    .map_err(failed)?;
    if yes {
        Ok(())
    } else {
        Err(CommandError::new(ErrorCode::Cancelled, "Cancelled"))
    }
}

pub(super) async fn approved_create<F>(
    machines: &Machines,
    ask: &CloudMachineAsk,
    resolve: impl Fn() -> F,

    consent: impl AsyncFnOnce(String) -> Result<(), CommandError>,
) -> Result<CloudMachineView, CommandError>
where
    F: Future<Output = Result<PathBuf, CommandError>>,
{
    ask.validate()?;
    let folder = resolve().await?;
    consent(ask.question(&folder)).await?;
    if resolve().await? != folder {
        return Err(failed("The project folder changed during confirmation."));
    }
    machines.create(ask, &folder).await
}

pub(crate) async fn project_folder(
    projects: &ProjectsState,
    project: &str,
    checkout: Option<&str>,
) -> Result<PathBuf, CommandError> {
    let scope = crate::fs::resolve_scope(projects, project)?;
    if scope.host != tauminus_domain::HostRef::Local || scope.root.is_network() {
        return Err(invalid("Choose a local project."));
    }
    let selected = if let Some(checkout) = checkout {
        let id = tauminus_domain::ProjectId::parse(project).map_err(failed)?;
        let tasks = projects
            .projects()?
            .task_worktrees(&id)
            .await
            .map_err(failed)?;
        registered_checkout(checkout, &tasks)?
    } else {
        PathBuf::from(scope.root.as_str())
    };
    let folder = std::fs::canonicalize(selected).map_err(failed)?;
    if !folder.is_dir() {
        return Err(invalid("The project folder is unavailable."));
    }
    Ok(folder)
}

fn registered_checkout(
    path: &str,
    tasks: &[tauminus_app::TaskWorktree],
) -> Result<PathBuf, CommandError> {
    tasks
        .iter()
        .find(|tree| tree.path.as_str() == path)
        .map(|tree| PathBuf::from(tree.path.as_str()))
        .ok_or_else(|| invalid("The selected checkout is no longer registered for this project."))
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn cloud_machine_create<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    machines: State<'_, Machines>,
    projects: State<'_, ProjectsState>,
    ask: CloudMachineAsk,
) -> Result<CloudMachineView, CommandError> {
    approved_create(
        &machines,
        &ask,
        || project_folder(&projects, &ask.worktree, ask.checkout.as_deref()),
        async |question| approve(app, question, "Create instance").await,
    )
    .await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn cloud_machine_scopes(
    machines: State<'_, Machines>,
) -> Result<Vec<CloudMachineScope>, CommandError> {
    Ok(Book::open(&machines.directories.ec2)?.scopes())
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn cloud_machine_list(
    machines: State<'_, Machines>,
    scope: CloudMachineScope,
) -> Result<CloudMachineInventory, CommandError> {
    machines.list(&scope).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn cloud_machine_forget(
    machines: State<'_, Machines>,
    scope: CloudMachineScope,
) -> Result<(), CommandError> {
    machines.forget(&scope).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn cloud_machine_terminate<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    machines: State<'_, Machines>,
    machine: CloudMachineView,
) -> Result<(), CommandError> {
    approved_termination(&machines, &machine, async |question| {
        approve(app, question, "Terminate instance").await
    })
    .await
}

async fn approved_termination(
    machines: &Machines,
    machine: &CloudMachineView,
    consent: impl AsyncFnOnce(String) -> Result<(), CommandError>,
) -> Result<(), CommandError> {
    let target = machines.current(machine).await?;
    consent(format!("Permanently terminate EC2 instance {} for worktree {} in account {}, region {}, profile {}?", target.instance_id,target.worktree,target.scope.account,target.scope.region,target.scope.profile)).await?;
    let mut book = Book::open(&machines.directories.ec2)?;
    // EC2 can acknowledge shutting-down before the instance disappears.
    // Keep the observed reservation until reconciliation checks the native token.
    book.observed(&target, now()?)?;
    machines.clis.ec2_terminate(&target).await.map_err(failed)
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CloudMachineSshView {
    address: String,
    host_key: String,
    config_path: String,
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn cloud_machine_ssh(
    machines: State<'_, Machines>,
    machine: CloudMachineView,
) -> Result<CloudMachineSshView, CommandError> {
    let target = machines.current(&machine).await?;
    if target.expires_at <= u64::from(now()?) {
        return Err(failed("The machine has expired."));
    }
    let key = machines.clis.ec2_host_key(&target).await.map_err(failed)?;
    if target.expires_at <= u64::from(now()?) {
        return Err(failed(
            "The machine expired while EC2 was retrieving its console key.",
        ));
    }
    let address = target
        .address
        .as_deref()
        .ok_or_else(|| failed("EC2 has no machine address yet."))?;
    trust::config(&machines.directories.ec2, &target, address, &key)
}
