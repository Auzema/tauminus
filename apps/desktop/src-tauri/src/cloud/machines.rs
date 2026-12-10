// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Desktop cloud-machine lifecycle. A reservation is durable before the first paid request.

mod directory;
pub(super) use directory::DirectoryId;
mod provider;
pub(super) mod state;
#[cfg(test)]
pub(in crate::cloud) mod tests;
pub(super) mod trust;

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) use provider::{CloudMachineScope, CloudMachineSettings};
use provider::{Launch, Receipt};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_cloud::Clis;
use tauminus_cloud::machines::{CreateError, Inventory};
use tauri::State;

use crate::ipc::{CommandError, ErrorCode};
use crate::projects::ProjectsState;
use state::{Book, ReceiptSource};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CloudMachineAsk {
    scope: CloudMachineScope,
    worktree: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkout: Option<String>,
    #[serde(flatten)]
    settings: CloudMachineSettings,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cleanup_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    original_instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    local_receipt_only: bool,
}

impl CloudMachineView {
    fn from_provider(m: &Receipt) -> Result<Self, CommandError> {
        Ok(Self {
            scope: m.scope.clone(),
            worktree: m.worktree.clone(),
            project_id: None,
            checkout: None,
            instance_id: m.instance_id.clone(),
            client_token: m.client_token.clone(),
            expires_at: m
                .expires_at
                .try_into()
                .map_err(|_| invalid("Invalid instance expiry"))?,
            address: m.address.clone(),
            cleanup_reason: None,
            original_instance_id: None,
            local_receipt_only: false,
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

#[derive(Serialize, Type)]
#[serde(rename_all = "lowercase")]
pub(crate) enum CloudMachineProvider {
    Ec2,
    Google,
    DigitalOcean,
}

impl CloudMachineProvider {
    fn installed(clis: &Clis) -> Vec<Self> {
        [
            (Self::Ec2, "aws"),
            (Self::Google, "gcloud"),
            (Self::DigitalOcean, "doctl"),
        ]
        .into_iter()
        .filter(|(_, name)| clis.program(name).is_ok())
        .map(|(provider, _)| provider)
        .collect()
    }
}

impl Machines {
    pub(crate) fn new(config: &Path, clis: Clis) -> Self {
        Self {
            directories: super::quota::Directories::new(config),
            clis,
        }
    }

    /// Retry deletion of positively identified, expired Droplets while the desktop is running.
    pub(crate) fn start_expiry(&self) {
        let directory = self.directories.cli.clone();
        let clis = self.clis.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                if directory.join("reservations.json").is_file()
                    && let Ok(time) = now()
                {
                    Self::expire_droplets(&directory, &clis, time).await;
                }
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            }
        });
    }

    async fn expire_droplets(directory: &Path, clis: &Clis, time: u32) {
        let Ok(book) = Book::open(directory) else {
            return;
        };
        let due = book.expired_droplets(time);
        let manual = book.manual_droplet_cleanups(time);
        drop(book);
        // A manual cleanup approval permits rechecking absence, never another DELETE.
        for (receipt, auto_delete) in due
            .into_iter()
            .map(|r| (r, true))
            .chain(manual.into_iter().map(|r| (r, false)))
        {
            let CloudMachineScope::DigitalOcean(scope) = &receipt.scope else {
                continue;
            };
            let target = receipt.clone().map_scope(|_| scope.provider());
            // An earlier deletion may have completed while the desktop was closed.
            let gone = (auto_delete && clis.delete_droplet(&target).await.is_ok())
                || matches!(
                    clis.droplet_state(
                        &target.scope,
                        &target.client_token,
                        Some(&target.instance_id)
                    )
                    .await,
                    Ok(tauminus_cloud::machines::LaunchState::Absent)
                );
            if gone && let Ok(mut book) = Book::open(directory) {
                let _ = book.release(&receipt.client_token);
            }
        }
    }

    async fn inventory(
        &self,
        scope: &CloudMachineScope,
    ) -> Result<Inventory<CloudMachineScope>, CommandError> {
        scope.inventory(&self.clis).await.map_err(failed)
    }

    async fn current(&self, receipt: &CloudMachineView) -> Result<Receipt, CommandError> {
        if receipt.local_receipt_only {
            return Err(failed(
                "Refresh the inventory to verify this local Droplet receipt.",
            ));
        }
        let expected = Receipt {
            scope: receipt.scope.clone(),
            instance_id: receipt.instance_id.clone(),
            worktree: receipt.worktree.clone(),
            client_token: receipt.client_token.clone(),
            expires_at: u64::from(receipt.expires_at),
            address: None,
            gce_settings: None,
        };
        let current = self.verified(&expected).await.map_err(failed)?;
        if matches!(current.scope, CloudMachineScope::Google(_))
            && let Some(reason) = Book::open(&self.directories.cli)?
                .view(&current)?
                .cleanup_reason
        {
            return Err(failed(reason));
        }
        Ok(current)
    }

    async fn list(&self, scope: &CloudMachineScope) -> Result<CloudMachineInventory, CommandError> {
        let inventory = self.inventory(scope).await;
        // The ledger supplies optional local labels for already verified EC2 receipts.
        let book = match Book::open(&self.directories.cli) {
            Ok(book) => Some(book),
            Err(error) if !matches!(scope, CloudMachineScope::Ec2(_)) => return Err(error),
            Err(_) => None,
        };
        let local = match (&book, scope) {
            (Some(book), CloudMachineScope::DigitalOcean(_)) => book.local_droplets(scope)?,
            _ => Vec::new(),
        };
        let inventory = match inventory {
            Ok(inventory) => inventory,
            Err(_) if !local.is_empty() => {
                return Ok(CloudMachineInventory {
                    machines: local,
                    incomplete: true,
                });
            }
            Err(error) => return Err(error),
        };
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
        drop(book);
        for local in local {
            if let Some(row) = result
                .machines
                .iter_mut()
                .find(|m| m.instance_id == local.instance_id)
            {
                if row.client_token != local.client_token
                    || row.worktree != local.worktree
                    || row.expires_at != local.expires_at
                {
                    *row = local;
                    result.incomplete = true;
                }
                continue;
            }
            // A tagged inventory omits a Droplet whose tags have changed. Check the
            // immutable ID in the approved team, without holding the desktop ledger.
            match scope
                .launch_state(&self.clis, &local.client_token, Some(&local.instance_id))
                .await
            {
                Ok(tauminus_cloud::machines::LaunchState::Absent) => {}
                _ => {
                    result.incomplete = true;
                    result.machines.push(local);
                }
            }
        }
        Ok(result)
    }

    pub(super) async fn forget(&self, scope: &CloudMachineScope) -> Result<(), CommandError> {
        let mut book = Book::open(&self.directories.cli)?;
        if !book.scopes().contains(scope) {
            return Ok(());
        }
        let inventory = self.inventory(scope).await?;
        if inventory.incomplete || !inventory.machines.is_empty() {
            return Err(failed(
                "Only a fully checked, empty cloud scope can be forgotten.",
            ));
        }
        let clis = self.clis.clone();
        book.forget(scope, now()?, move |scope, token, instance_id| {
            let clis = clis.clone();
            async move {
                scope
                    .launch_state(&clis, &token, instance_id.as_deref())
                    .await
            }
        })
        .await
    }

    async fn create_checked<F>(
        &self,
        ask: &CloudMachineAsk,
        checkout: &Checkout,
        revalidate: impl Fn() -> F,
    ) -> Result<CloudMachineView, CommandError>
    where
        F: Future<Output = Result<(), CommandError>>,
    {
        let folder = checkout.folder.as_path();
        let directory = checkout.persistent_directory();
        let mut books = self.directories.lock()?;
        self.directories
            .managed
            .check_cli(&books, &ask.worktree, checkout)
            .await?;
        books
            .azure
            .check_other_provider(&self.clis, directory.as_ref(), now()?)
            .await?;
        let book = &mut books.cli;
        let inventory = self.inventory(&ask.scope).await?;
        if inventory.incomplete
            || inventory
                .machines
                .iter()
                .any(|m| u32::try_from(m.expires_at).is_err())
        {
            return Err(failed(
                "The provider returned an incomplete inventory. Resolve unreadable instances before launching.",
            ));
        }
        let rows = inventory.machines;
        let time = now()?;
        let clis = self.clis.clone();
        book.reconcile(
            ask,
            folder,
            directory.as_ref(),
            &rows,
            time,
            move |scope, token, instance_id| {
                let clis = clis.clone();
                async move {
                    scope
                        .launch_state(&clis, &token, instance_id.as_deref())
                        .await
                }
            },
        )
        .await?;
        revalidate().await?;
        let (request, fresh) = book.reserve(ask, folder, directory, &rows, now()?)?;
        if let Some(existing) = rows
            .iter()
            .find(|m| m.worktree == request.worktree && m.client_token == request.client_token)
        {
            if existing.expires_at != request.expires_at {
                return Err(failed(
                    "The provider's launch expiry differs from the reserved expiry.",
                ));
            }
            let verified;
            let existing = if matches!(existing.scope, CloudMachineScope::Google(_)) {
                verified = self.verified(existing).await.map_err(failed)?;
                &verified
            } else {
                existing
            };
            book.observed(existing, now()?, ReceiptSource::Inventory)?;
            return book.view(existing);
        }
        // GCE and DigitalOcean names do not make a second create idempotent.
        if !fresh && !matches!(ask.scope, CloudMachineScope::Ec2(_)) {
            return Err(failed(format!(
                "A {} launch is pending. Refresh its inventory before retrying.",
                ask.scope.provider()
            )));
        }
        let result = request
            .create(
                &self.clis,
                async { revalidate().await.map_err(|error| error.message) },
                |id| {
                    book.record_gce_insert(&request.client_token, id)
                        .map_err(|e| e.message)
                },
            )
            .await;
        let machine = match result {
            Ok(machine) => machine,
            Err(CreateError::Rejected(reason)) => {
                // A rejection on a retry says nothing about the first dispatch.
                if fresh {
                    book.release(&request.client_token)?;
                }
                return Err(failed(reason));
            }
            Err(CreateError::Uncertain(reason)) => return Err(failed(reason)),
        };
        book.observed(&machine, now()?, ReceiptSource::Create)?;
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
        let hashed = !matches!(self.scope, CloudMachineScope::Ec2(_));
        if !hashed && self.checkout.is_none() {
            return self.worktree.clone();
        }
        let mut hash = Sha256::new();
        hash.update(self.worktree.as_bytes());
        hash.update([0]);
        if let Some(checkout) = &self.checkout {
            hash.update(checkout.as_bytes());
        }
        let digest = hash.finalize();
        // GCE label values have a 63-byte limit. Preserve existing EC2 checkout tags.
        let bytes = if hashed { &digest[..28] } else { &digest[..] };
        use std::fmt::Write as _;
        let mut tag = String::from("task-");
        for byte in bytes {
            write!(&mut tag, "{byte:02x}").expect("writing to String");
        }
        tag
    }

    fn validate(&self) -> Result<(), CommandError> {
        if !(1..=24).contains(&self.ttl_hours) || !safe_word(&self.worktree, 128) {
            return Err(invalid("Invalid worktree or 1–24 hour expiry."));
        }
        Launch {
            scope: self.scope.clone(),
            settings: self.settings.clone(),
            worktree: self.tag(),
            client_token: "0".repeat(32),
            expires_at: 1,
        }
        .validate()
        .map_err(|s| invalid(&s))
    }

    fn question(&self, folder: &Path) -> String {
        let settings = match (&self.scope, &self.settings) {
            (
                CloudMachineScope::Ec2(s),
                CloudMachineSettings::Ec2 {
                    image_id,
                    instance_type,
                    subnet_id,
                    security_group_id,
                    key_name,
                },
            ) => format!(
                "AWS profile: {}\nAccount: {}\nRegion: {}\nAMI: {image_id}\nType: {instance_type}\nSubnet: {subnet_id}\nSecurity group: {security_group_id}\nSSH key pair: {key_name}",
                s.profile, s.account, s.region
            ),
            (
                CloudMachineScope::Google(s),
                CloudMachineSettings::Google {
                    machine_type,
                    subnet,
                },
            ) => format!(
                "Google Cloud project: {}\nZone: {}\nType: {machine_type}\nSubnet: {subnet}\nImage: debian-cloud/debian-12\nOS Login enabled. No service account. Compute Engine schedules deletion of the VM and its boot disk at expiry. Stopping or suspending the VM early clears the termination time. Disk charges continue until the disks are deleted. Check Compute Engine and clean up any remaining VM and disks manually.",
                s.project, s.zone
            ),
            (
                CloudMachineScope::DigitalOcean(s),
                CloudMachineSettings::DigitalOcean {
                    droplet_size,
                    ssh_key_id,
                },
            ) => format!(
                "doctl context: {}\nTeam: {}\nRegion: {}\nSize: {droplet_size}\nImage: Ubuntu 24.04\nSSH key ID: {ssh_key_id}\nAt expiry the guest powers off and this desktop deletes the verified Droplet. When the desktop is closed it checks again at startup. Billing continues until deletion, including for an unconfirmed launch that needs manual cleanup.",
                s.context, s.team, s.region
            ),
            _ => unreachable!("validated provider settings"),
        };
        format!(
            "Create one billable {} instance?\n\nProject: {}\nFolder: {}\n{settings}\nExpiry: {} hours",
            self.scope.provider(),
            self.worktree,
            folder.display(),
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

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Checkout {
    pub(crate) folder: PathBuf,
    root: Option<directory::HeldDirectory>,
    directories: Vec<(tauminus_domain::HostPath, directory::HeldDirectory)>,
}

impl Checkout {
    pub(super) fn persistent_directory(&self) -> Option<DirectoryId> {
        self.root.as_ref()?.persistent_id()
    }

    pub(super) fn legacy_directory(
        &self,
    ) -> Result<tauminus_app::ports::DirIdentity, CommandError> {
        self.root
            .as_ref()
            .ok_or_else(|| failed("Cannot identify the approved checkout directory."))?
            .legacy_id()
            .map_err(failed)
    }
}

#[cfg(test)]
impl Checkout {
    pub(super) fn fixture(folder: impl Into<PathBuf>) -> Self {
        let folder = folder.into();
        Self {
            root: directory::HeldDirectory::open(&folder).ok(),
            folder,
            directories: Vec::new(),
        }
    }
}

pub(super) async fn approved_create<F, C>(
    machines: &Machines,
    ask: &CloudMachineAsk,
    resolve: impl Fn() -> F,
    consent: impl FnOnce(String) -> C,
) -> Result<CloudMachineView, CommandError>
where
    F: Future<Output = Result<Checkout, CommandError>>,
    C: Future<Output = Result<(), CommandError>>,
{
    ask.validate()?;
    let checkout = resolve().await?;
    consent(ask.question(&checkout.folder)).await?;
    let revalidate = || async {
        if resolve().await? == checkout {
            Ok(())
        } else {
            Err(failed(
                "The project folder or checkout changed during confirmation. Review the launch again.",
            ))
        }
    };
    revalidate().await?;
    machines.create_checked(ask, &checkout, revalidate).await
}

pub(crate) async fn project_folder(
    projects: &ProjectsState,
    project: &str,
    checkout: Option<&str>,
) -> Result<Checkout, CommandError> {
    project_folder_with(projects, project, checkout, directory::HeldDirectory::open).await
}

async fn project_folder_with(
    projects: &ProjectsState,
    project: &str,
    checkout: Option<&str>,
    open: fn(&Path) -> std::io::Result<directory::HeldDirectory>,
) -> Result<Checkout, CommandError> {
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
    let path = folder
        .to_str()
        .ok_or_else(|| invalid("The project folder is unavailable."))?;
    #[cfg(windows)]
    let path = crate::files::local::windows_transfer_root(path)?;
    #[cfg(not(windows))]
    let path = tauminus_domain::HostPath::parse(scope.root.family(), path).map_err(failed)?;
    if path.is_network() {
        return Err(invalid("Choose a local project."));
    }
    let selected = open(&folder).map_err(failed)?;
    let mut directories = Vec::new();
    for git_path in projects
        .projects()?
        .local_worktree_directories(&path)
        .await
        .map_err(failed)?
    {
        let held = open(Path::new(git_path.as_str())).map_err(failed)?;
        directories.push((git_path, held));
    }
    Ok(Checkout {
        folder,
        root: Some(selected),
        directories,
    })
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
        |question| approve(app, question, "Create instance"),
    )
    .await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn cloud_machine_providers(
    machines: State<'_, Machines>,
) -> Result<Vec<CloudMachineProvider>, CommandError> {
    let clis = machines.clis.clone();
    tokio::task::spawn_blocking(move || CloudMachineProvider::installed(&clis))
        .await
        .map_err(failed)
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn cloud_machine_scopes(
    machines: State<'_, Machines>,
) -> Result<Vec<CloudMachineScope>, CommandError> {
    Ok(Book::open(&machines.directories.cli)?.scopes())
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

pub(super) async fn approved_termination(
    machines: &Machines,
    machine: &CloudMachineView,
    consent: impl AsyncFnOnce(String) -> Result<(), CommandError>,
) -> Result<(), CommandError> {
    let scope = match &machine.scope {
        CloudMachineScope::DigitalOcean(s) => {
            let target = machines.current(machine).await?;
            let original = Book::open(&machines.directories.cli)?
                .original_id(&target.scope, &target.client_token)
                .is_some();
            let check = if original {
                ""
            } else {
                "\nThis desktop has no original create receipt. Verify this Droplet ID against the team's launch records before confirming."
            };
            consent(format!("Permanently delete DigitalOcean Droplet {} in team {}, region {} for worktree {}? This destroys the boot disk.{check}",
                target.instance_id, s.team, s.region, target.worktree)).await?;
            let mut book = Book::open(&machines.directories.cli)?;
            book.observed(&target, now()?, ReceiptSource::ManualDropletCleanup)?;
            machines
                .clis
                .delete_droplet(&target.map_scope(|_| s.provider()))
                .await
                .map_err(failed)?;
            return book.release(&machine.client_token);
        }
        CloudMachineScope::Ec2(scope) => scope,
        CloudMachineScope::Google(scope) => {
            let book = Book::open(&machines.directories.cli)?;
            let identity = match book.original_id(&machine.scope, &machine.client_token) {
                Some(id) => format!(
                    "Compare it with original instance ID {id}. If the IDs differ, leave the current VM in place."
                ),
                None => "This device has no recorded original instance ID. Verify the ID against the original launch records before deleting.".into(),
            };
            return Err(failed(format!(
                "Clean up manually in Compute Engine. In project {}, zone {}, find tauminus-{} (inventory ID {}). {identity} Check remaining disks and charges.",
                scope.project, scope.zone, machine.client_token, machine.instance_id
            )));
        }
    };
    let target = machines.current(machine).await?;
    consent(format!(
        "Permanently terminate EC2 instance {} for worktree {} in account {}, region {}, profile {}?",
        target.instance_id, target.worktree, scope.account, scope.region, scope.profile
    ))
    .await?;
    let mut book = Book::open(&machines.directories.cli)?;
    // EC2 can acknowledge shutdown before removal. Reconcile the original native token later.
    book.observed(&target, now()?, ReceiptSource::Inventory)?;
    machines
        .clis
        .ec2_terminate(&target.map_scope(|_| scope.provider()))
        .await
        .map_err(failed)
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
pub(crate) async fn cloud_machine_ssh<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    machines: State<'_, Machines>,
    machine: CloudMachineView,
    console_line: Option<String>,
) -> Result<CloudMachineSshView, CommandError> {
    if let CloudMachineScope::DigitalOcean(_) = &machine.scope {
        return import_droplet_pin(
            &machines,
            &machine,
            console_line.as_deref(),
            async |question| approve(app, question, "Pin console host key").await,
        )
        .await;
    }
    prepare_ssh(&machines, &machine).await
}

async fn import_droplet_pin(
    machines: &Machines,
    machine: &CloudMachineView,
    line: Option<&str>,
    consent: impl AsyncFnOnce(String) -> Result<(), CommandError>,
) -> Result<CloudMachineSshView, CommandError> {
    let original = machines.current(machine).await?;
    let CloudMachineScope::DigitalOcean(scope) = &original.scope else {
        return Err(invalid("Expected a DigitalOcean Droplet."));
    };
    let require_original = || -> Result<(), CommandError> {
        if let Some(reason) = Book::open(&machines.directories.cli)?
            .view(&original)?
            .cleanup_reason
        {
            return Err(failed(reason));
        }
        Ok(())
    };
    require_original()?;
    let key = tauminus_cloud::digitalocean::recovery_key(
        &original.clone().map_scope(|_| scope.provider()),
        line.ok_or_else(|| {
            invalid("Copy the public host-key line from the authenticated Recovery Console.")
        })?,
    )
    .map_err(failed)?;
    if original.expires_at <= u64::from(now()?) {
        return Err(failed("The machine has expired."));
    }
    consent(format!("Compare the team, Droplet ID, launch token and complete public key below with the authenticated DigitalOcean Recovery Console. Pin this key only if every value matches.\nTeam: {}\nDroplet ID: {}\nLaunch: {}\n{key}",
        scope.team, original.instance_id, original.client_token)).await?;
    let target = machines.current(machine).await?;
    require_original()?;
    if target.expires_at <= u64::from(now()?) {
        return Err(failed("The machine has expired."));
    }
    let address = target
        .address
        .as_deref()
        .ok_or_else(|| failed("The Droplet has no public address yet."))?;
    trust::config(&machines.directories.cli, &target, address, &key)
}

async fn prepare_ssh(
    machines: &Machines,
    machine: &CloudMachineView,
) -> Result<CloudMachineSshView, CommandError> {
    let target = machines.current(machine).await?;
    if target.expires_at <= u64::from(now()?) {
        return Err(failed("The machine has expired."));
    }
    let (target, key) = machines.console(&target).await.map_err(failed)?;
    if target.expires_at <= u64::from(now()?) {
        return Err(failed(
            "The machine expired while retrieving its console key.",
        ));
    }
    let address = target
        .address
        .as_deref()
        .ok_or_else(|| failed("The instance has no address yet."))?;
    trust::config(&machines.directories.cli, &target, address, &key)
}
