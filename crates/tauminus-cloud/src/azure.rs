// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Azure `DevTest` Labs supplies the expiration date on the initial VM request.
//! The lab deletes expired VMs within 24 hours. A lab resource's ARM path is
//! reusable: action receipts also carry its immutable `uniqueIdentifier`.

use std::collections::{BTreeMap, btree_map::Entry};
use std::net::IpAddr;
use std::path::PathBuf;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{AZ, Clis};

/// An existing `DevTest` Lab in a specific subscription.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AzureScope {
    pub subscription: String,
    pub group: String,
    pub lab: String,
}

/// The resource path authorized for the paid POST and the lab incarnation
/// observed before approval. `DevTest` Labs takes no generation precondition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureLab {
    pub path: String,
    pub identity: String,
    pub location: String,
}

/// The desktop persists this request before calling the provider.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct AzureLaunch {
    pub scope: AzureScope,
    pub token: String,
    pub checkout: String,
    pub expiry: u32,
    pub image: String,
    pub size: String,
    pub network: String,
    pub subnet: String,
    pub login: String,
    pub public_key: String,
}

/// A provider-verified lab VM receipt.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AzureMachine {
    pub scope: AzureScope,
    pub name: String,
    pub identity: String,
    pub launch_token: String,
    pub checkout: String,
    pub expiry: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AzureInventory {
    pub machines: Vec<AzureMachine>,
    pub incomplete: bool,
}

fn word(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn guid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

fn token(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

impl AzureScope {
    /// ARM scope identifiers are case-insensitive, including resource groups and labs.
    #[must_use]
    pub fn canonical(&self) -> Self {
        Self {
            subscription: self.subscription.to_ascii_lowercase(),
            group: self.group.to_ascii_lowercase(),
            lab: self.lab.to_ascii_lowercase(),
        }
    }
    /// Checks the subscription GUID and single ARM resource-name segments.
    #[must_use]
    pub fn valid(&self) -> bool {
        guid(&self.subscription) && word(&self.group, 90) && word(&self.lab, 50)
    }
    fn path(&self) -> String {
        format!(
            "/subscriptions/{}/resourceGroups/{}/providers/Microsoft.DevTestLab/labs/{}",
            self.subscription, self.group, self.lab
        )
    }
}

fn ed25519(key: &str) -> Option<String> {
    let mut parts = key.split_ascii_whitespace();
    if parts.next()? != "ssh-ed25519" {
        return None;
    }
    let encoded = parts.next()?;
    let wire = STANDARD.decode(encoded).ok()?;
    (wire.len() == 51 && wire.starts_with(b"\x00\x00\x00\x0bssh-ed25519\x00\x00\x00\x20"))
        .then(|| format!("ssh-ed25519 {encoded}"))
}

impl AzureLaunch {
    /// Confirmed gallery image, size, private lab network and public login key.
    #[must_use]
    pub fn valid(&self) -> bool {
        self.scope.valid()
            && token(&self.token)
            && word(&self.checkout, 128)
            && self.expiry > 0
            && word(&self.size, 80)
            && word(&self.network, 80)
            && word(&self.subnet, 80)
            && word(&self.login, 32)
            && self.image.len() <= 128
            && self.image.split(':').count() == 4
            && self.image.split(':').all(|part| word(part, 80))
            && ed25519(&self.public_key).as_deref() == Some(&self.public_key)
    }
}

fn parse(scope: &AzureScope, row: &Value) -> Result<AzureMachine, String> {
    let field = |name: &str| row[name].as_str().ok_or("Incomplete Azure VM");
    let tags = &row["tags"];
    let tag = |name: &str| tags[name].as_str().ok_or("Incomplete Azure ownership tags");
    let name = field("name")?;
    let identity = field("uniqueIdentifier")?;
    let launch = tag("tauminusLaunch")?;
    let checkout = tag("tauminusCheckout")?;
    let expiry: u32 = tag("tauminusExpires")?
        .parse()
        .map_err(|_| "Invalid Azure expiry")?;
    let actual = OffsetDateTime::parse(field("expirationDate")?, &Rfc3339)
        .map_err(|_| "The lab omitted its expiry")?;
    if tag("tauminusManaged")? != "worktree-v1"
        || !guid(identity)
        || !token(launch)
        || name != format!("tm-{launch}")
        || !word(checkout, 128)
        || expiry == 0
        || actual.unix_timestamp() != i64::from(expiry)
        || !field("id")?.eq_ignore_ascii_case(&format!("{}/virtualmachines/{name}", scope.path()))
    {
        return Err(
            "Azure returned a different VM identity, subscription, ownership or expiry".into(),
        );
    }
    Ok(AzureMachine {
        scope: scope.clone(),
        name: name.into(),
        identity: identity.into(),
        launch_token: launch.into(),
        checkout: checkout.into(),
        expiry,
    })
}

/// A fresh local or explicit ARM refusal can release its reservation. Other
/// failures must retain the original name and token for recovery.
#[derive(Debug)]
pub enum AzureCreateError {
    Rejected(String),
    Unconfirmed(String),
}

impl std::fmt::Display for AzureCreateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(s) | Self::Unconfirmed(s) => f.write_str(s),
        }
    }
}
impl std::error::Error for AzureCreateError {}

const LAUNCH_DENIED: &str = "Azure denied this launch. Check lab permissions and policy.";
const LAUNCH_UNCONFIRMED: &str =
    "Azure did not confirm creation. Refresh the lab inventory before another launch.";

fn launch_error(bytes: &[u8], complete: bool) -> String {
    // A clipped service envelope or lost response cannot release the reservation.
    #[derive(Deserialize)]
    struct Body<'a> {
        #[serde(borrow)]
        error: Code<'a>,
    }
    #[derive(Deserialize)]
    struct Code<'a> {
        code: &'a str,
    }
    let body = std::str::from_utf8(bytes)
        .ok()
        .filter(|_| complete)
        .map(str::trim)
        .map(|s| s.strip_prefix("ERROR: ").unwrap_or(s))
        .and_then(|s| s.strip_prefix("Forbidden("))
        .and_then(|s| s.strip_suffix(')'))
        .and_then(|s| serde_json::from_str::<Body<'_>>(s).ok());
    match body.map(|b| b.error.code) {
        Some("AuthorizationFailed" | "RequestDisallowedByPolicy") => LAUNCH_DENIED.into(),
        _ => LAUNCH_UNCONFIRMED.into(),
    }
}

struct Command {
    program: PathBuf,
    prefix: Vec<String>,
}

impl Clis {
    fn lab_cli(&self, scope: &AzureScope) -> Result<Command, String> {
        if !scope.valid() {
            return Err("Invalid Azure subscription, resource group or lab".into());
        }
        let program = self.find(&AZ)?;
        // Windows Azure CLI's MSI exposes az.cmd. Invoke its bundled interpreter
        // directly so an SSH key, image or other argument never goes through cmd.
        #[cfg(windows)]
        if !program
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        {
            let python = program
                .parent()
                .and_then(std::path::Path::parent)
                .ok_or("Unrecognized Azure CLI installation")?
                .join("python.exe");
            if !python.is_file() {
                return Err("Use the Azure CLI MSI with its bundled python.exe".into());
            }
            return Ok(Command {
                program: python,
                prefix: vec!["-I".into(), "-m".into(), "azure.cli".into()],
            });
        }
        Ok(Command {
            program,
            prefix: Vec::new(),
        })
    }

    async fn lab_command(
        &self,
        scope: &AzureScope,
        command: &[&str],
        output: &str,
    ) -> Result<tauminus_cli::Run, String> {
        let cli = self.lab_cli(scope)?;
        let mut args = cli.prefix.iter().map(String::as_str).collect::<Vec<_>>();
        args.extend_from_slice(command);
        args.extend_from_slice(&[
            "--subscription",
            &scope.subscription,
            "--only-show-errors",
            "--output",
            output,
        ]);
        let summary = if command.starts_with(&["rest", "--method", "post"]) {
            launch_error
        } else {
            tauminus_cli::display_error
        };
        tauminus_cli::run_with_error_summary(
            "az",
            &cli.program,
            &args,
            tauminus_cli::ChildEnv {
                set: &[
                    ("AZURE_CORE_COLLECT_TELEMETRY", "no"),
                    ("AZURE_EXTENSION_USE_DYNAMIC_INSTALL", "no"),
                ],
                remove: &[],
            },
            self.deadline,
            (4 * 1024 * 1024, 0),
            summary,
        )
        .await
    }

    async fn lab_json(&self, scope: &AzureScope, args: &[&str]) -> Result<Value, String> {
        let r = self.lab_command(scope, args, "json").await?;
        if !r.status.success() {
            return Err(format!(
                "Azure CLI {} failed ({}). Check the selected subscription, lab and permissions.",
                args.first().unwrap_or(&"operation"),
                r.status
            ));
        }
        serde_json::from_slice(&r.stdout).map_err(|_| "Azure CLI returned unreadable JSON".into())
    }

    /// Lists tagged lab VMs, preserving independently verified siblings.
    ///
    /// # Errors
    /// The requested scope, CLI invocation or list envelope failed.
    pub async fn azure_machines(&self, scope: &AzureScope) -> Result<AzureInventory, String> {
        let data = self
            .lab_json(
                scope,
                &[
                    "lab",
                    "vm",
                    "list",
                    "--all",
                    "--resource-group",
                    &scope.group,
                    "--lab-name",
                    &scope.lab,
                ],
            )
            .await?;
        let rows = data.as_array().ok_or("Azure omitted the VM list")?;
        let mut result = AzureInventory {
            machines: Vec::new(),
            incomplete: rows.len() > crate::MAX_INSTANCES,
        };
        let mut ordered = BTreeMap::new();
        for row in rows.iter().take(crate::MAX_INSTANCES) {
            if row["tags"]["tauminusManaged"].as_str() != Some("worktree-v1") {
                continue;
            }
            match parse(scope, row) {
                Ok(vm) => match ordered.entry(vm.name.clone()) {
                    Entry::Vacant(entry) => {
                        entry.insert(Some(vm));
                    }
                    Entry::Occupied(mut entry) => {
                        entry.insert(None);
                        result.incomplete = true;
                    }
                },
                Err(_) => result.incomplete = true,
            }
        }
        result.machines = ordered.into_values().flatten().collect();
        Ok(result)
    }

    /// Reads the exact lab ARM path, region, and immutable lab GUID.
    ///
    /// # Errors
    /// A missing or inconsistent scope or receipt cannot identify the lab.
    pub async fn azure_lab(&self, scope: &AzureScope) -> Result<AzureLab, String> {
        let row = self
            .lab_json(
                scope,
                &[
                    "lab",
                    "show",
                    "--name",
                    &scope.lab,
                    "--resource-group",
                    &scope.group,
                ],
            )
            .await?;
        let path = scope.path();
        if !row["id"]
            .as_str()
            .is_some_and(|id| id.eq_ignore_ascii_case(&path))
        {
            return Err("Azure did not confirm the requested lab path".into());
        }
        let identity = row["uniqueIdentifier"]
            .as_str()
            .filter(|id| guid(id))
            .ok_or("Azure omitted the immutable lab identity")?;
        let location = row["location"]
            .as_str()
            .filter(|l| word(l, 80))
            .ok_or("Azure omitted the lab region")?;
        Ok(AzureLab {
            path,
            identity: identity.to_ascii_lowercase(),
            location: location.to_ascii_lowercase(),
        })
    }

    /// Dispatches one explicit Azure `DevTest` Lab creation with cloud-side expiry.
    ///
    /// # Errors
    /// Local fields are invalid, the lab refused, or no exact receipt is visible.
    /// An unconfirmed dispatch must not be repeated with a new name.
    pub async fn azure_create(
        &self,
        launch: &AzureLaunch,
        approved: &AzureLab,
    ) -> Result<AzureMachine, AzureCreateError> {
        self.azure_create_checked(launch, approved, std::future::ready(Ok(())))
            .await
    }

    /// Recheck the approved checkout after inspecting the Azure lab and immediately before creation.
    ///
    /// # Errors
    /// A failed check rejects this attempt before the paid request.
    pub async fn azure_create_checked(
        &self,
        launch: &AzureLaunch,
        approved: &AzureLab,
        before_dispatch: impl Future<Output = Result<(), String>>,
    ) -> Result<AzureMachine, AzureCreateError> {
        use AzureCreateError::{Rejected, Unconfirmed};
        if !launch.valid() {
            return Err(Rejected(
                "Invalid Azure lab launch settings or SSH public key".into(),
            ));
        }
        let s = &launch.scope;
        let name = format!("tm-{}", launch.token);
        let expiry = OffsetDateTime::from_unix_timestamp(i64::from(launch.expiry))
            .map_err(|_| Rejected("Invalid Azure expiry".into()))?
            .format(&Rfc3339)
            .map_err(|_| Rejected("Invalid Azure expiry".into()))?;
        // The lab CLI's interactive validation accepts only RSA inline keys and
        // compares a naive UTC datetime with the supplied expiry. Use its ARM
        // client for the documented createEnvironment action and an exact UTC
        // timestamp, with no generated private key or stored CLI secret.
        if self
            .azure_name_present(s, &launch.token)
            .await
            .map_err(Rejected)?
        {
            return Err(Rejected(
                "The generated Azure lab VM name is already occupied".into(),
            ));
        }
        let lab = self.azure_lab(s).await.map_err(Rejected)?;
        if &lab != approved {
            return Err(Rejected(
                "The Azure lab changed after approval. Review the new lab before launching.".into(),
            ));
        }
        let parts = launch.image.split(':').collect::<Vec<_>>();
        let body=serde_json::json!({
            "name":name, "location":approved.location,
            "tags":{"tauminusManaged":"worktree-v1","tauminusLaunch":launch.token,"tauminusCheckout":launch.checkout,"tauminusExpires":launch.expiry.to_string()},
            "properties":{
               "size":launch.size,"userName":launch.login,"sshKey":launch.public_key,"isAuthenticationWithSshKey":true,
               "disallowPublicIpAddress":true, "allowClaim":false, "storageType":"StandardSSD",
               "labVirtualNetworkId":format!("{}/virtualnetworks/{}",s.path(),launch.network),"labSubnetName":launch.subnet,
               "galleryImageReference":{"publisher":parts[0],"offer":parts[1],"sku":parts[2],"version":parts[3],"osType":"Linux"},
               "expirationDate":expiry
            }
        }).to_string();
        let url = format!(
            "https://management.azure.com{}/createEnvironment?api-version=2018-09-15",
            approved.path
        );
        before_dispatch.await.map_err(Rejected)?;
        let run = self
            .lab_command(
                s,
                &["rest", "--method", "post", "--url", &url, "--body", &body],
                "none",
            )
            .await
            .map_err(Unconfirmed)?;
        if !run.status.success() {
            return Err(if run.error == LAUNCH_DENIED {
                Rejected(run.error)
            } else {
                Unconfirmed(run.error)
            });
        }
        let row = self.lab_row(s, &name).await.map_err(|_| Unconfirmed("Azure accepted the request. The VM receipt is not available yet. Refresh the lab inventory.".into()))?;
        let m = parse(s, &row).map_err(Unconfirmed)?;
        if m.launch_token != launch.token
            || m.checkout != launch.checkout
            || m.expiry != launch.expiry
        {
            return Err(Unconfirmed("Azure acknowledged a different launch".into()));
        }
        Ok(m)
    }

    async fn lab_row(&self, s: &AzureScope, name: &str) -> Result<Value, String> {
        if !word(name, 64) {
            return Err("Invalid lab VM name".into());
        }
        self.lab_json(
            s,
            &[
                "lab",
                "vm",
                "show",
                "--resource-group",
                &s.group,
                "--lab-name",
                &s.lab,
                "--name",
                name,
            ],
        )
        .await
    }

    /// Checks a native lab resource name independently of its ownership tags.
    ///
    /// # Errors
    /// An unreadable or out-of-scope inventory cannot establish absence.
    pub async fn azure_name_present(&self, s: &AzureScope, launch: &str) -> Result<bool, String> {
        if !token(launch) {
            return Err("Invalid Azure launch token".into());
        }
        let data = self
            .lab_json(
                s,
                &[
                    "lab",
                    "vm",
                    "list",
                    "--all",
                    "--resource-group",
                    &s.group,
                    "--lab-name",
                    &s.lab,
                ],
            )
            .await?;
        let rows = data.as_array().ok_or("Azure omitted its VM list")?;
        if rows.len() > crate::MAX_INSTANCES {
            return Err("Too many lab VMs to determine absence".into());
        }
        let prefix = format!("{}/virtualmachines/", s.path()).to_ascii_lowercase();
        let name = format!("{prefix}tm-{launch}");
        for row in rows {
            let id = row["id"]
                .as_str()
                .ok_or("Azure omitted a VM ID")?
                .to_ascii_lowercase();
            if !id.starts_with(&prefix) {
                return Err("Azure returned a different lab".into());
            }
            if id == name {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Checks for an explicit `ResourceNotFound` reply at the VM's exact ARM path.
    /// A list omission alone cannot establish that a billable VM is gone.
    ///
    /// # Errors
    /// Permission, transport and other provider errors leave the reservation unresolved.
    pub async fn azure_vm_absent(&self, scope: &AzureScope, launch: &str) -> Result<bool, String> {
        if !token(launch) {
            return Err("Invalid Azure launch token".into());
        }
        let id = format!("{}/virtualMachines/tm-{launch}", scope.path());
        let run = self
            .lab_command(
                scope,
                &[
                    "resource",
                    "show",
                    "--ids",
                    &id,
                    "--api-version",
                    "2018-09-15",
                ],
                "json",
            )
            .await?;
        if run.status.success() {
            return Ok(false);
        }
        // Azure CLI's ARM error handler prefixes the service error with its
        // parenthesized code. Only this exact code establishes VM absence.
        let message = run.error.strip_prefix("ERROR: ").unwrap_or(&run.error);
        if message.starts_with("(ResourceNotFound) ") {
            Ok(true)
        } else {
            Err("Azure could not verify whether the previous VM still exists.".into())
        }
    }

    /// Rechecks the immutable `DevTest` Lab VM receipt before opening its portal
    /// cleanup page. The selected user confirms early deletion inside Azure.
    ///
    /// # Errors
    /// The exact subscription, lab VM, ownership or expiration changed.
    pub async fn azure_cleanup_page(&self, expected: &AzureMachine) -> Result<String, String> {
        let row = self.lab_row(&expected.scope, &expected.name).await?;
        if parse(&expected.scope, &row)? != *expected {
            return Err("The Azure lab VM changed; refresh inventory".into());
        }
        Ok(format!(
            "https://portal.azure.com/#resource{}/virtualMachines/{}/overview",
            expected.scope.path(),
            expected.name
        ))
    }

    async fn compute_identity(
        &self,
        expected: &AzureMachine,
    ) -> Result<(String, String, IpAddr), String> {
        let row = self.lab_row(&expected.scope, &expected.name).await?;
        if parse(&expected.scope, &row)? != *expected {
            return Err("The Azure lab VM changed; refresh inventory".into());
        }
        let id = row["computeId"]
            .as_str()
            .ok_or("Azure has no backing VM yet")?;
        let parts: Vec<_> = id.split('/').collect();
        if parts.len() != 9
            || !parts[0].is_empty()
            || !parts[1].eq_ignore_ascii_case("subscriptions")
            || !parts[2].eq_ignore_ascii_case(&expected.scope.subscription)
            || !parts[3].eq_ignore_ascii_case("resourceGroups")
            || !word(parts[4], 90)
            || !parts[5].eq_ignore_ascii_case("providers")
            || !parts[6].eq_ignore_ascii_case("Microsoft.Compute")
            || !parts[7].eq_ignore_ascii_case("virtualMachines")
            || !word(parts[8], 64)
        {
            return Err("Unexpected Azure compute resource ID".into());
        }
        let compute = self
            .lab_json(
                &expected.scope,
                &["vm", "show", "--ids", id, "--show-details"],
            )
            .await?;
        if compute["diagnosticsProfile"]["bootDiagnostics"]["enabled"].as_bool() != Some(true)
            || !compute["diagnosticsProfile"]["bootDiagnostics"]["storageUri"].is_null()
        {
            return Err(
                "Enable managed boot diagnostics on the lab VM before preparing SSH".into(),
            );
        }
        let vm_id = compute["vmId"]
            .as_str()
            .filter(|v| guid(v))
            .ok_or("Azure omitted the immutable compute VM ID")?;
        if !compute["id"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(id))
        {
            return Err("Azure returned another compute VM".into());
        }
        let ip = compute["privateIps"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .ok_or("Azure has no single private IP address yet")?;
        Ok((id.into(), vm_id.into(), ip))
    }

    /// Reads cloud-init's Ed25519 host public key from the backing VM's managed boot log.
    /// Both the lab VM and the backing VM are re-verified after reading serial output.
    ///
    /// # Errors
    /// No usable managed boot diagnostics, key or address, or changed resource identity.
    pub async fn azure_console(
        &self,
        expected: &AzureMachine,
    ) -> Result<(String, IpAddr, String), String> {
        let before = self.compute_identity(expected).await?;
        let run = self
            .lab_command(
                &expected.scope,
                &["vm", "boot-diagnostics", "get-boot-log", "--ids", &before.0],
                "json",
            )
            .await?;
        if !run.status.success() {
            return Err("Azure did not return the boot diagnostics log".into());
        }
        // The managed-storage implementation returns bytes. Knack's JSON
        // encoder decodes bytes to a JSON string; TSV can print Python repr.
        let serial: String = serde_json::from_slice(&run.stdout)
            .map_err(|_| "Azure did not return a managed boot log")?;
        let key = console_key(&serial)?;
        let after = self.compute_identity(expected).await?;
        if before != after {
            return Err("Azure VM identity or address changed while reading its console".into());
        }
        Ok((before.1, before.2, key))
    }
}

fn console_key(output: &str) -> Result<String, String> {
    let mut inside = false;
    let mut latest_has_key = false;
    let mut key = None;
    for line in output.lines().map(str::trim) {
        match line {
            "-----BEGIN SSH HOST KEY KEYS-----" if !inside => {
                inside = true;
                latest_has_key = false;
            }
            "-----END SSH HOST KEY KEYS-----" if inside => inside = false,
            "-----BEGIN SSH HOST KEY KEYS-----" | "-----END SSH HOST KEY KEYS-----" => {
                return Err("Ambiguous Azure console key block".into());
            }
            _ if inside && line.starts_with("ssh-ed25519 ") => {
                let current = ed25519(line).ok_or("Malformed console Ed25519 host key")?;
                if key.as_ref().is_some_and(|saved| saved != &current) {
                    return Err("Conflicting Azure console host keys".into());
                }
                key = Some(current);
                latest_has_key = true;
            }
            _ => {}
        }
    }
    if inside {
        return Err("Incomplete Azure console key block".into());
    }
    key.filter(|_| latest_has_key).ok_or_else(|| {
        "The latest Azure cloud-init host-key block has no usable Ed25519 key".into()
    })
}
