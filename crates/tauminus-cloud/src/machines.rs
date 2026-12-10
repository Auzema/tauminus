// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! User-initiated EC2 worktree machines. The caller records the approved request
//! before creation, retains its client token for retries, and enforces its quota.

use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::net::IpAddr;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;

use crate::{AWS, Clis, MAX_INSTANCES, valid_region, valid_scope};
mod identity;
use identity::Session;

/// Explicit AWS CLI profile, expected account number, and EC2 region.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Ec2Scope {
    pub profile: String,
    pub account: String,
    pub region: String,
}

/// One approved launch. Times are Unix seconds. `worktree` is an opaque
/// worktree identifier, and `client_token` identifies this particular launch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Ec2Launch {
    pub scope: Ec2Scope,
    pub image_id: String,
    pub instance_type: String,
    pub subnet_id: String,
    pub security_group_id: String,
    pub key_name: String,
    pub worktree: String,
    pub client_token: String,
    pub expires_at: u64,
}

/// Immutable EC2 identity and ownership tags read back from the provider.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Machine<S> {
    pub scope: S,
    pub instance_id: String,
    pub worktree: String,
    pub client_token: String,
    pub expires_at: u64,
    pub address: Option<String>,
    /// Present only when Compute Engine confirms the effective launch policy.
    pub gce_settings: Option<crate::gce::GceSettings>,
}

pub type Ec2Machine = Machine<Ec2Scope>;

impl<S> Machine<S> {
    pub fn map_scope<T>(self, convert: impl FnOnce(S) -> T) -> Machine<T> {
        Machine {
            scope: convert(self.scope),
            instance_id: self.instance_id,
            worktree: self.worktree,
            client_token: self.client_token,
            expires_at: self.expires_at,
            address: self.address,
            gce_settings: self.gce_settings,
        }
    }
}

/// Individually verified inventory rows and whether the provider omitted or could
/// not identify any records. Only a complete inventory may authorize new capacity.
#[derive(Debug, Eq, PartialEq)]
pub struct Inventory<S> {
    pub machines: Vec<Machine<S>>,
    pub incomplete: bool,
}

pub type Ec2Inventory = Inventory<Ec2Scope>;

const OWNER_TAG: &str = "tauminus:managed";
const WORKTREE_TAG: &str = "tauminus:worktree";
const TOKEN_TAG: &str = "tauminus:launch";
const EXPIRY_TAG: &str = "tauminus:expires";
const OWNER: &str = "worktree-v1";
const ACTIVE: &str =
    "Name=instance-state-name,Values=pending,running,stopping,stopped,shutting-down";
const MARKER: &str = "TAUMINUS_EC2_HOST_KEY_V1 ";
// The absolute expiry is the only request value inserted into the guest script.
const BOOTSTRAP: &str = include_str!("ec2-bootstrap.sh");

/// Distinguishes one failed launch attempt from a lost or ambiguous receipt.
/// A later refusal does not resolve an earlier uncertain launch.
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum CreateError {
    Rejected(String),
    Uncertain(String),
}

impl std::fmt::Display for CreateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(message) | Self::Uncertain(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for CreateError {}

pub use CreateError as Ec2CreateError;

/// The provider's current observation for one launch. Listings are eventually consistent.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum LaunchState {
    Absent,
    Active,
    Terminated,
    /// Mutable inventory cannot establish the fate of a launch without a create receipt.
    Unresolved,
}

/// Exact instance observed under the immutable EC2 client token.
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum Ec2TokenReceipt {
    Absent,
    Active(String),
    Terminated(String),
}

enum StoragePolicy {
    AsConfigured,
    Managed,
}

fn image_device_name(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|name| !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_graphic()))
}

fn verify_managed_image(reply: &Value, expected: &str) -> Result<(), String> {
    let invalid = || "EC2 could not verify the managed image's block devices".to_owned();
    let Some([image]) = reply["Images"].as_array().map(Vec::as_slice) else {
        return Err(invalid());
    };
    if !reply["NextToken"].is_null() || image["ImageId"].as_str() != Some(expected) {
        return Err(invalid());
    }
    let root = image_device_name(&image["RootDeviceName"]).ok_or_else(invalid)?;
    let root_is_ebs = match image["RootDeviceType"].as_str() {
        Some("instance-store") => false,
        Some("ebs") => true,
        _ => return Err(invalid()),
    };
    let mut names = BTreeSet::new();
    for disk in image["BlockDeviceMappings"]
        .as_array()
        .ok_or_else(invalid)?
    {
        let name = image_device_name(&disk["DeviceName"]).ok_or_else(invalid)?;
        if !names.insert(name) {
            return Err(invalid());
        }
        let is_root = name == root;
        match (
            disk.get("Ebs"),
            disk.get("VirtualName"),
            disk.get("NoDevice"),
        ) {
            (Some(ebs), None, None) if !is_root || root_is_ebs => {
                if ebs["DeleteOnTermination"].as_bool() != Some(true) {
                    return Err(
                        "Managed EC2 images require DeleteOnTermination on every EBS disk".into(),
                    );
                }
            }
            (None, Some(virtual_name), None)
                if (!is_root || !root_is_ebs)
                    && virtual_name.as_str().is_some_and(|s| {
                        s.strip_prefix("ephemeral")
                            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                    }) => {}
            (None, None, Some(suppressed)) if !is_root && suppressed.as_str() == Some("") => {}
            _ => return Err(invalid()),
        }
    }
    if root_is_ebs && !names.contains(root) {
        return Err(invalid());
    }
    Ok(())
}
pub use LaunchState as Ec2LaunchState;

fn refused(run: &tauminus_cli::Run) -> Ec2CreateError {
    // AWS CLI v2 exit 254 means the service returned an error. Only explicit
    // RunInstances rejections that cannot have allocated this request qualify.
    let rejection = run
        .error
        .strip_prefix("An error occurred (")
        .and_then(|rest| rest.split_once(") when calling the RunInstances operation: "));
    if let Some((
        code @ ("InvalidAMIID.NotFound"
        | "InvalidSubnetID.NotFound"
        | "InvalidGroup.NotFound"
        | "InvalidKeyPair.NotFound"
        | "UnauthorizedOperation"
        | "InstanceLimitExceeded"
        | "InsufficientInstanceCapacity"
        | "VcpuLimitExceeded"),
        _,
    )) = rejection
        && run.status.code() == Some(254)
    {
        Ec2CreateError::Rejected(format!("EC2 refused RunInstances ({code})."))
    } else {
        Ec2CreateError::Uncertain(format!(
            "The AWS CLI did not confirm RunInstances ({}). Check the inventory.",
            run.status
        ))
    }
}

fn word(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && !s.starts_with('-')
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

fn aws_id(s: &str, prefix: &str) -> bool {
    s.strip_prefix(prefix).is_some_and(|id| {
        matches!(id.len(), 8 | 17)
            && id
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    })
}

fn check_scope(s: &Ec2Scope) -> Result<(), String> {
    if !valid_scope(&s.profile)
        || !valid_region(&s.region)
        || s.account.len() != 12
        || !s.account.bytes().all(|c| c.is_ascii_digit())
    {
        return Err("an EC2 scope needs an AWS profile, account number and region".into());
    }
    Ok(())
}

impl Ec2Scope {
    fn arguments<'a>(&'a self, args: &[&'a str]) -> Vec<&'a str> {
        let mut scoped = vec![
            "--profile",
            &self.profile,
            "--region",
            &self.region,
            "--output",
            "json",
        ];
        scoped.extend_from_slice(args);
        scoped
    }
}

impl Ec2Launch {
    /// Checks the request locally before its quota reservation is persisted.
    /// The provider also calls this before looking up the caller or launching.
    ///
    /// # Errors
    /// The AWS scope, resource identifiers, ownership tags or expiry are invalid.
    pub fn validate(&self) -> Result<(), String> {
        check_scope(&self.scope)?;
        if !aws_id(&self.image_id, "ami-")
            || !aws_id(&self.subnet_id, "subnet-")
            || !aws_id(&self.security_group_id, "sg-")
            || !word(&self.instance_type, 64)
            || !word(&self.key_name, 255)
            || !word(&self.worktree, 128)
            || !word(&self.client_token, 64)
            || self.expires_at == 0
        {
            return Err("invalid EC2 launch parameters or ownership tags".into());
        }
        Ok(())
    }
}

impl Clis {
    fn aws_program(&self) -> Result<std::path::PathBuf, String> {
        let program = self.find(&AWS)?;
        #[cfg(windows)]
        if !program
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        {
            return Err("EC2 provisioning requires the native AWS CLI executable".into());
        }
        Ok(program)
    }

    /// Creates exactly one Linux EC2 machine using an existing EC2 SSH key pair.
    /// Supported cloud-init/systemd images arm a persistent guest expiry timer.
    /// Expiry needs a running guest: it cannot terminate an externally stopped
    /// instance or one whose bootstrap never executes. Reuse the same request
    /// and client token if the acknowledgement is lost.
    /// The AMI controls each EBS volume's `DeleteOnTermination` setting.
    /// Volumes created by the launch carry the same ownership tags for cleanup.
    ///
    /// # Errors
    /// Invalid parameters, wrong account, AWS errors, or an unexpected launch receipt.
    pub async fn ec2_create(&self, launch: &Ec2Launch) -> Result<Ec2Machine, Ec2CreateError> {
        self.ec2_create_checked(launch, std::future::ready(Ok(())))
            .await
    }

    /// Revalidates approval after account verification and before sending the paid request.
    ///
    /// # Errors
    /// A failed check rejects this attempt before dispatch. Provider errors follow [`Self::ec2_create`].
    pub async fn ec2_create_checked(
        &self,
        launch: &Ec2Launch,
        before_dispatch: impl Future<Output = Result<(), String>>,
    ) -> Result<Ec2Machine, Ec2CreateError> {
        self.ec2_create_with_storage(launch, StoragePolicy::AsConfigured, before_dispatch)
            .await
    }

    /// Launch a managed VM only when every EBS disk in the exact AMI is set to
    /// disappear with its instance. Verify the image using the launch credentials.
    ///
    /// # Errors
    /// An unverifiable image, invalid request, or failure to confirm an exact launch.
    pub async fn ec2_create_managed(
        &self,
        launch: &Ec2Launch,
    ) -> Result<Ec2Machine, Ec2CreateError> {
        self.ec2_create_with_storage(launch, StoragePolicy::Managed, std::future::ready(Ok(())))
            .await
    }

    async fn ec2_create_with_storage(
        &self,
        launch: &Ec2Launch,
        storage: StoragePolicy,
        before_dispatch: impl Future<Output = Result<(), String>>,
    ) -> Result<Ec2Machine, Ec2CreateError> {
        use Ec2CreateError::{Rejected, Uncertain};
        launch.validate().map_err(Rejected)?;
        let session = Session::open(self, &launch.scope).await.map_err(Rejected)?;
        if matches!(storage, StoragePolicy::Managed) {
            let image = session
                .json(&["ec2", "describe-images", "--image-ids", &launch.image_id])
                .await
                .map_err(Rejected)?;
            verify_managed_image(&image, &launch.image_id).map_err(Rejected)?;
        }
        let tags = format!(
            "Tags=[{{Key={OWNER_TAG},Value={OWNER}}},{{Key={WORKTREE_TAG},Value={}}},{{Key={TOKEN_TAG},Value={}}},{{Key={EXPIRY_TAG},Value={}}}]",
            launch.worktree, launch.client_token, launch.expires_at
        );
        let instance_tags = format!("ResourceType=instance,{tags}");
        let volume_tags = format!("ResourceType=volume,{tags}");
        let user_data = BOOTSTRAP.replace("@EXPIRY@", &launch.expires_at.to_string());
        let args = [
            "ec2",
            "run-instances",
            "--count",
            "1",
            "--image-id",
            &launch.image_id,
            "--instance-type",
            &launch.instance_type,
            "--subnet-id",
            &launch.subnet_id,
            "--security-group-ids",
            &launch.security_group_id,
            "--key-name",
            &launch.key_name,
            "--client-token",
            &launch.client_token,
            "--tag-specifications",
            &instance_tags,
            &volume_tags,
            "--metadata-options",
            "HttpTokens=required",
            "--user-data",
            &user_data,
            "--instance-initiated-shutdown-behavior",
            "terminate",
        ];
        before_dispatch.await.map_err(Rejected)?;
        let run = session.run(&args).await.map_err(Uncertain)?;
        if !run.status.success() {
            return Err(refused(&run));
        }
        let receipt = serde_json::from_slice(&run.stdout)
            .map_err(|_| Uncertain("EC2 returned an unreadable launch receipt".into()))?;
        let [row] = reservation(&launch.scope, &receipt).map_err(Uncertain)? else {
            return Err(Uncertain(
                "EC2 did not acknowledge exactly one instance; check the tagged inventory".into(),
            ));
        };
        let machine = parse_machine(&launch.scope, row).map_err(Uncertain)?;
        if machine.client_token != launch.client_token
            || machine.worktree != launch.worktree
            || machine.expires_at != launch.expires_at
        {
            return Err(Uncertain(
                "EC2 acknowledged a different launch; check the tagged inventory".into(),
            ));
        }
        Ok(machine)
    }

    /// Lists managed machines including stopped machines that still occupy quota.
    ///
    /// # Errors
    /// The CLI, account check or top-level inventory response failed.
    pub async fn ec2_machines(&self, scope: &Ec2Scope) -> Result<Ec2Inventory, String> {
        let session = Session::open(self, scope).await?;
        let filter = format!("Name=tag:{OWNER_TAG},Values={OWNER}");
        let json = session
            .json(&["ec2", "describe-instances", "--filters", &filter, ACTIVE])
            .await?;
        let reservations = json["Reservations"]
            .as_array()
            .ok_or("EC2 returned no reservations list")?;
        let mut incomplete = !json["NextToken"].is_null();
        let mut machines = BTreeMap::new();
        let mut count = 0;
        'inventory: for res in reservations {
            let Ok(rows) = reservation(scope, res) else {
                incomplete = true;
                continue;
            };
            for row in rows {
                count += 1;
                if count > MAX_INSTANCES {
                    incomplete = true;
                    break 'inventory;
                }
                let Some(id) = row["InstanceId"].as_str() else {
                    incomplete = true;
                    continue;
                };
                match machines.entry(id) {
                    Entry::Vacant(entry) => {
                        let machine = parse_machine(scope, row).ok();
                        incomplete |= machine.is_none();
                        entry.insert(machine);
                    }
                    Entry::Occupied(mut entry) => {
                        // Conflicting receipts for one id must never identify a cleanup target.
                        incomplete = true;
                        entry.insert(None);
                    }
                }
            }
        }
        Ok(Ec2Inventory {
            machines: machines.into_values().flatten().collect(),
            incomplete,
        })
    }

    /// Finds a launch by its native, immutable client token even if the tags changed.
    ///
    /// # Errors
    /// An incomplete response, unknown state or inconsistent identity.
    pub async fn ec2_launch_state(
        &self,
        scope: &Ec2Scope,
        token: &str,
    ) -> Result<Ec2LaunchState, String> {
        Ok(match self.ec2_token_receipt(scope, token).await? {
            Ec2TokenReceipt::Absent => Ec2LaunchState::Absent,
            Ec2TokenReceipt::Active(_) => Ec2LaunchState::Active,
            Ec2TokenReceipt::Terminated(_) => Ec2LaunchState::Terminated,
        })
    }

    /// Recover an exact provider instance ID using its immutable launch token.
    pub async fn ec2_token_receipt(
        &self,
        scope: &Ec2Scope,
        token: &str,
    ) -> Result<Ec2TokenReceipt, String> {
        self.ec2_token_receipt_with_storage(scope, token, StoragePolicy::AsConfigured)
            .await
    }

    /// Observe a managed lease. An inactive instance is releasable only when its
    /// originally tagged volumes are also absent, including for pre-upgrade leases.
    ///
    /// # Errors
    /// The token, instance receipt, or absence of tagged EBS volumes cannot be verified.
    pub async fn ec2_managed_token_receipt(
        &self,
        scope: &Ec2Scope,
        token: &str,
    ) -> Result<Ec2TokenReceipt, String> {
        self.ec2_token_receipt_with_storage(scope, token, StoragePolicy::Managed)
            .await
    }

    async fn ec2_token_receipt_with_storage(
        &self,
        scope: &Ec2Scope,
        token: &str,
        storage: StoragePolicy,
    ) -> Result<Ec2TokenReceipt, String> {
        if !word(token, 64) {
            return Err("invalid EC2 launch token".into());
        }
        let session = Session::open(self, scope).await?;
        let filter = format!("Name=client-token,Values={token}");
        let response = session
            .json(&["ec2", "describe-instances", "--filters", &filter])
            .await?;
        let mut state = Ec2TokenReceipt::Absent;
        for res in reservations(&response)? {
            for row in reservation(scope, res)? {
                if state != Ec2TokenReceipt::Absent
                    || row["ClientToken"].as_str() != Some(token)
                    || !row["InstanceId"]
                        .as_str()
                        .is_some_and(|id| aws_id(id, "i-"))
                {
                    return Err("EC2 returned an ambiguous launch identity".into());
                }
                let id = row["InstanceId"]
                    .as_str()
                    .ok_or("EC2 omitted the instance ID")?
                    .to_owned();
                state = match row["State"]["Name"].as_str() {
                    Some("terminated") => Ec2TokenReceipt::Terminated(id),
                    Some("pending" | "running" | "shutting-down" | "stopping" | "stopped") => {
                        Ec2TokenReceipt::Active(id)
                    }
                    _ => return Err("EC2 returned an unknown instance state".into()),
                };
            }
        }
        if matches!(storage, StoragePolicy::Managed) && !matches!(state, Ec2TokenReceipt::Active(_))
        {
            // RunInstances tags every attached EBS volume with this unique lease token.
            // Any row, pagination or missing result keeps the lease and its quota occupied.
            let filter = format!("Name=tag:{TOKEN_TAG},Values={token}");
            let volumes = session
                .json(&["ec2", "describe-volumes", "--filters", &filter])
                .await?;
            if !volumes["NextToken"].is_null()
                || !volumes["Volumes"].as_array().is_some_and(Vec::is_empty)
            {
                return Err(
                    "EC2 could not confirm that the managed lease has no remaining volumes".into(),
                );
            }
        }
        Ok(state)
    }

    /// List volume IDs and launch tokens in one verified AWS account and region.
    /// A tag identifies a candidate for operator review, including after a lease was purged.
    ///
    /// # Errors
    /// The AWS account, complete inventory, volume ID or launch tag cannot be verified.
    pub async fn ec2_launch_volumes(
        &self,
        scope: &Ec2Scope,
    ) -> Result<BTreeMap<String, String>, String> {
        let session = Session::open(self, scope).await?;
        let filter = format!("Name=tag-key,Values={TOKEN_TAG}");
        let response = session
            .json(&["ec2", "describe-volumes", "--filters", &filter])
            .await?;
        let rows = response["Volumes"]
            .as_array()
            .ok_or("EC2 omitted its volume inventory")?;
        if !response["NextToken"].is_null() || rows.len() > MAX_INSTANCES {
            return Err("EC2 returned a partial or oversized volume inventory".into());
        }
        let mut volumes = BTreeMap::new();
        for row in rows {
            let id = row["VolumeId"]
                .as_str()
                .filter(|s| aws_id(s, "vol-"))
                .ok_or("EC2 returned an invalid volume ID")?;
            let tags = row["Tags"]
                .as_array()
                .ok_or("EC2 omitted the volume tags")?;
            let token = tag(tags, TOKEN_TAG)?;
            if !word(token, 64) || volumes.insert(id.to_owned(), token.to_owned()).is_some() {
                return Err("EC2 returned an ambiguous volume receipt".into());
            }
        }
        Ok(volumes)
    }

    /// Reads the current address and ownership for a selected receipt by exact instance ID.
    ///
    /// # Errors
    /// The account, instance, worktree, client token or expiry cannot be verified.
    pub async fn ec2_machine(&self, expected: &Ec2Machine) -> Result<Ec2Machine, String> {
        let (_, machine) = self.verified_machine_session(expected).await?;
        Ok(machine)
    }

    async fn verified_machine_session<'a>(
        &self,
        expected: &'a Ec2Machine,
    ) -> Result<(Session<'a>, Ec2Machine), String> {
        if !aws_id(&expected.instance_id, "i-")
            || !word(&expected.worktree, 128)
            || !word(&expected.client_token, 64)
            || expected.expires_at == 0
        {
            return Err("invalid EC2 machine identity".into());
        }
        let session = Session::open(self, &expected.scope).await?;
        let response = session
            .json(&[
                "ec2",
                "describe-instances",
                "--instance-ids",
                &expected.instance_id,
                "--filters",
                ACTIVE,
            ])
            .await?;
        let [res] = reservations(&response)? else {
            return Err("EC2 could not confirm the machine".into());
        };
        let [row] = reservation(&expected.scope, res)? else {
            return Err("EC2 could not confirm the machine".into());
        };
        let actual = parse_machine(&expected.scope, row)?;
        // The IP can change across stops. Commands below address the immutable id.
        if actual.instance_id != expected.instance_id
            || actual.worktree != expected.worktree
            || actual.client_token != expected.client_token
            || actual.expires_at != expected.expires_at
        {
            return Err("the EC2 machine identity or ownership tags changed".into());
        }
        Ok((session, actual))
    }

    /// Reads an OpenSSH Ed25519 public key from the exact instance's EC2 console.
    /// The caller can retry while cloud-init is still booting the instance.
    ///
    /// # Errors
    /// Missing or conflicting keys, a mismatched receipt, or a provider error.
    pub async fn ec2_host_key(&self, machine: &Ec2Machine) -> Result<String, String> {
        let (session, _) = self.verified_machine_session(machine).await?;
        let json = session
            .json(&[
                "ec2",
                "get-console-output",
                "--latest",
                "--instance-id",
                &machine.instance_id,
            ])
            .await?;
        if json["InstanceId"].as_str() != Some(&machine.instance_id) {
            return Err("EC2 returned a console for a different instance".into());
        }
        console_key(
            json["Output"]
                .as_str()
                .ok_or("EC2 has no console output yet")?,
        )
    }

    /// Requests termination of the exact owned instance. Recheck inventory to
    /// observe completion of EC2's asynchronous shutdown.
    ///
    /// # Errors
    /// A changed account, instance, token or ownership tag, or an unconfirmed reply.
    pub async fn ec2_terminate(&self, machine: &Ec2Machine) -> Result<(), String> {
        let (session, _) = self.verified_machine_session(machine).await?;
        let reply = session
            .json(&[
                "ec2",
                "terminate-instances",
                "--instance-ids",
                &machine.instance_id,
            ])
            .await?;
        let Some([row]) = reply["TerminatingInstances"].as_array().map(Vec::as_slice) else {
            return Err("EC2 did not acknowledge termination of one instance".into());
        };
        if row["InstanceId"].as_str() != Some(&machine.instance_id)
            || !matches!(
                row["CurrentState"]["Name"].as_str(),
                Some("shutting-down" | "terminated")
            )
        {
            return Err("EC2 did not acknowledge termination of the requested instance".into());
        }
        Ok(())
    }
}

fn reservations(value: &Value) -> Result<&[Value], String> {
    if !value["NextToken"].is_null() {
        return Err("EC2 returned a partial inventory".into());
    }
    value["Reservations"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| "EC2 returned no reservations list".into())
}

fn reservation<'a>(scope: &Ec2Scope, value: &'a Value) -> Result<&'a [Value], String> {
    if value["OwnerId"].as_str() != Some(&scope.account) {
        return Err("EC2 returned an instance belonging to a different account".into());
    }
    value["Instances"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| "EC2 omitted the instances list".into())
}

fn tag<'a>(tags: &'a [Value], name: &str) -> Result<&'a str, String> {
    let mut matches = tags.iter().filter(|t| t["Key"].as_str() == Some(name));
    let value = matches
        .next()
        .and_then(|t| t["Value"].as_str())
        .ok_or_else(|| format!("EC2 omitted tag {name}"))?;
    if matches.next().is_some() {
        return Err(format!("EC2 returned duplicate tag {name}"));
    }
    Ok(value)
}

fn parse_machine(scope: &Ec2Scope, row: &Value) -> Result<Ec2Machine, String> {
    let tags = row["Tags"].as_array().ok_or("EC2 omitted ownership tags")?;
    let id = row["InstanceId"]
        .as_str()
        .ok_or("EC2 omitted the instance id")?;
    let worktree = tag(tags, WORKTREE_TAG)?;
    let token = tag(tags, TOKEN_TAG)?;
    if tag(tags, OWNER_TAG)? != OWNER
        || !word(worktree, 128)
        || !word(token, 64)
        || row["ClientToken"].as_str() != Some(token)
        || !aws_id(id, "i-")
    {
        return Err("EC2 returned an instance with inconsistent ownership".into());
    }
    let expiry = tag(tags, EXPIRY_TAG)?
        .parse::<u64>()
        .ok()
        .filter(|x| *x != 0)
        .ok_or("invalid EC2 expiry")?;
    let address = row["PublicIpAddress"]
        .as_str()
        .or(row["PrivateIpAddress"].as_str())
        .map(str::parse::<IpAddr>)
        .transpose()
        .map_err(|_| "EC2 returned an invalid address")?
        .map(|ip| ip.to_string());
    Ok(Ec2Machine {
        scope: scope.clone(),
        instance_id: id.into(),
        worktree: worktree.into(),
        client_token: token.into(),
        expires_at: expiry,
        address,
        gce_settings: None,
    })
}

fn console_key(output: &str) -> Result<String, String> {
    if output.len() > 512 * 1024 {
        return Err("EC2 console output is too large".into());
    }
    // The CLI can present decoded console text; the underlying API uses base64.
    let decoded;
    let console = if output.contains(MARKER) {
        output
    } else {
        decoded = STANDARD
            .decode(output.trim())
            .map_err(|_| "EC2 console has no host key yet")?;
        std::str::from_utf8(&decoded).map_err(|_| "invalid EC2 console text")?
    };
    marked_ed25519(console, MARKER)
}

pub(crate) fn marked_ed25519(console: &str, marker: &str) -> Result<String, String> {
    let mut key = None;
    for line in console.lines().filter_map(|line| line.strip_prefix(marker)) {
        let mut fields = line.split_ascii_whitespace();
        if fields.next() != Some("ssh-ed25519") {
            return Err("unexpected console host-key algorithm".into());
        }
        let encoded = fields.next().ok_or("console omitted the host key")?;
        let wire = STANDARD
            .decode(encoded)
            .map_err(|_| "invalid console key encoding")?;
        if wire.len() != 51 || !wire.starts_with(b"\x00\x00\x00\x0bssh-ed25519\x00\x00\x00\x20") {
            return Err("invalid console Ed25519 public key".into());
        }
        if key.is_some_and(|prior| prior != encoded) {
            return Err("console reported conflicting host keys".into());
        }
        key = Some(encoded);
    }
    key.map(|k| format!("ssh-ed25519 {k}"))
        .ok_or_else(|| "console has no host key yet".into())
}
