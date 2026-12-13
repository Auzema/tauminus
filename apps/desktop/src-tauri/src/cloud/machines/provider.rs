// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_cloud::Clis;
use tauminus_cloud::digitalocean::{DropletLaunch, DropletScope};
use tauminus_cloud::gce::{GceLaunch, GceScope as ProviderGceScope};
use tauminus_cloud::machines::{
    CreateError, Ec2Launch, Ec2Scope as ProviderEc2Scope, Inventory, LaunchState, Machine,
};

use super::{Machines, safe_word};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(deny_unknown_fields)]
pub(crate) struct Ec2Scope {
    pub(super) profile: String,
    pub(super) account: String,
    pub(super) region: String,
}

impl Ec2Scope {
    pub(super) fn provider(&self) -> ProviderEc2Scope {
        ProviderEc2Scope {
            profile: self.profile.clone(),
            account: self.account.clone(),
            region: self.region.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(deny_unknown_fields)]
pub(crate) struct GceScope {
    pub(super) project: String,
    pub(super) zone: String,
}

impl GceScope {
    fn provider(&self) -> ProviderGceScope {
        ProviderGceScope {
            project: self.project.clone(),
            zone: self.zone.clone(),
        }
    }
}

impl From<ProviderEc2Scope> for CloudMachineScope {
    fn from(s: ProviderEc2Scope) -> Self {
        Self::Ec2(Ec2Scope {
            profile: s.profile,
            account: s.account,
            region: s.region,
        })
    }
}

impl From<ProviderGceScope> for CloudMachineScope {
    fn from(s: ProviderGceScope) -> Self {
        Self::Google(GceScope {
            project: s.project,
            zone: s.zone,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(deny_unknown_fields)]
pub(crate) struct DigitalOceanScope {
    pub(super) context: String,
    pub(super) team: String,
    pub(super) region: String,
}

impl DigitalOceanScope {
    pub(super) fn provider(&self) -> DropletScope {
        DropletScope {
            context: self.context.clone(),
            team: self.team.clone(),
            region: self.region.clone(),
        }
    }
}

impl From<DropletScope> for CloudMachineScope {
    fn from(s: DropletScope) -> Self {
        Self::DigitalOcean(DigitalOceanScope {
            context: s.context,
            team: s.team,
            region: s.region,
        })
    }
}

/// The original AWS object remains valid in saved reservations and IPC requests.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(untagged)]
pub(crate) enum CloudMachineScope {
    Ec2(Ec2Scope),
    Google(GceScope),
    DigitalOcean(DigitalOceanScope),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(untagged, rename_all_fields = "camelCase", deny_unknown_fields)]
pub(crate) enum CloudMachineSettings {
    Ec2 {
        image_id: String,
        instance_type: String,
        subnet_id: String,
        security_group_id: String,
        key_name: String,
    },
    DigitalOcean {
        droplet_size: String,
        ssh_key_id: String,
    },
    Google {
        machine_type: String,
        subnet: String,
    },
}

pub(super) type Receipt = Machine<CloudMachineScope>;

impl CloudMachineScope {
    pub(super) fn provider(&self) -> &'static str {
        match self {
            Self::Ec2(_) => "EC2",
            Self::Google(_) => "Google Cloud",
            Self::DigitalOcean(_) => "DigitalOcean",
        }
    }

    pub(super) fn location(&self) -> (&str, &str) {
        match self {
            Self::Ec2(s) => (&s.account, &s.region),
            Self::Google(s) => (&s.project, &s.zone),
            Self::DigitalOcean(s) => (&s.team, &s.region),
        }
    }

    pub(super) fn same_location(&self, other: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
            && self.location() == other.location()
    }

    pub(super) fn same_quota(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Google(a), Self::Google(b)) => a.project == b.project,
            _ => self.same_location(other),
        }
    }

    pub(super) async fn inventory(&self, clis: &Clis) -> Result<Inventory<Self>, String> {
        Ok(match self {
            Self::Ec2(scope) => {
                let rows = clis.ec2_machines(&scope.provider()).await?;
                Inventory {
                    machines: rows
                        .machines
                        .into_iter()
                        .map(|m| m.map_scope(Self::from))
                        .collect(),
                    incomplete: rows.incomplete,
                }
            }
            Self::DigitalOcean(scope) => {
                let rows = clis.droplets(&scope.provider()).await?;
                Inventory {
                    machines: rows
                        .machines
                        .into_iter()
                        .map(|m| m.map_scope(Self::from))
                        .collect(),
                    incomplete: rows.incomplete,
                }
            }
            Self::Google(scope) => {
                let rows = clis.gce_machines(&scope.provider()).await?;
                Inventory {
                    machines: rows
                        .machines
                        .into_iter()
                        .map(|m| m.map_scope(Self::from))
                        .collect(),
                    incomplete: rows.incomplete,
                }
            }
        })
    }

    pub(super) async fn launch_state(
        &self,
        clis: &Clis,
        token: &str,
        instance_id: Option<&str>,
    ) -> Result<LaunchState, String> {
        match self {
            Self::Ec2(s) => {
                use tauminus_cloud::machines::Ec2TokenReceipt;
                match clis.ec2_token_receipt(&s.provider(), token).await? {
                    Ec2TokenReceipt::Absent => Ok(LaunchState::Absent),
                    Ec2TokenReceipt::Active(id) | Ec2TokenReceipt::Terminated(id)
                        if instance_id.is_some_and(|saved| saved != id) =>
                    {
                        Err("EC2 returned a different instance for the saved launch token.".into())
                    }
                    Ec2TokenReceipt::Active(_) => Ok(LaunchState::Active),
                    Ec2TokenReceipt::Terminated(_) => Ok(LaunchState::Terminated),
                }
            }
            Self::DigitalOcean(s) => clis.droplet_state(&s.provider(), token, instance_id).await,
            Self::Google(s) => clis.gce_launch_state(&s.provider(), token).await,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Launch {
    pub scope: CloudMachineScope,
    pub settings: CloudMachineSettings,
    pub worktree: String,
    pub client_token: String,
    pub expires_at: u64,
}

enum Request {
    Ec2(Ec2Launch),
    Google(GceLaunch),
    DigitalOcean(DropletLaunch),
}

impl Launch {
    fn request(&self) -> Result<Request, String> {
        let request = match (&self.scope, &self.settings) {
            (
                CloudMachineScope::Ec2(scope),
                CloudMachineSettings::Ec2 {
                    image_id,
                    instance_type,
                    subnet_id,
                    security_group_id,
                    key_name,
                },
            ) => {
                if !safe_word(&scope.profile, 64) {
                    return Err("Invalid AWS CLI profile.".into());
                }
                let launch = Ec2Launch {
                    scope: scope.provider(),
                    image_id: image_id.clone(),
                    instance_type: instance_type.clone(),
                    subnet_id: subnet_id.clone(),
                    security_group_id: security_group_id.clone(),
                    key_name: key_name.clone(),
                    worktree: self.worktree.clone(),
                    client_token: self.client_token.clone(),
                    expires_at: self.expires_at,
                };
                launch.validate()?;
                Request::Ec2(launch)
            }
            (
                CloudMachineScope::Google(scope),
                CloudMachineSettings::Google {
                    machine_type,
                    subnet,
                },
            ) => {
                let launch = GceLaunch {
                    scope: scope.provider(),
                    machine_type: machine_type.clone(),
                    subnet: subnet.clone(),
                    worktree: self.worktree.clone(),
                    client_token: self.client_token.clone(),
                    expires_at: self.expires_at,
                };
                launch.validate()?;
                Request::Google(launch)
            }
            (
                CloudMachineScope::DigitalOcean(s),
                CloudMachineSettings::DigitalOcean {
                    droplet_size,
                    ssh_key_id,
                },
            ) => {
                let launch = DropletLaunch {
                    scope: s.provider(),
                    size: droplet_size.clone(),
                    ssh_key_id: ssh_key_id.clone(),
                    worktree: self.worktree.clone(),
                    client_token: self.client_token.clone(),
                    expires_at: self.expires_at,
                };
                launch.validate()?;
                Request::DigitalOcean(launch)
            }
            _ => return Err("Launch settings do not match the selected cloud provider.".into()),
        };
        Ok(request)
    }

    pub(super) fn validate(&self) -> Result<(), String> {
        self.request().map(|_| ())
    }

    pub(super) async fn create(
        &self,
        clis: &Clis,
        before_dispatch: impl Future<Output = Result<(), String>>,
        record_gce_target: impl FnOnce(&str) -> Result<(), String>,
    ) -> Result<Receipt, CreateError> {
        match self.request().map_err(CreateError::Rejected)? {
            Request::Ec2(r) => clis
                .ec2_create_checked(&r, before_dispatch)
                .await
                .map(|m| m.map_scope(CloudMachineScope::from)),
            Request::DigitalOcean(r) => clis
                .create_droplet(&r, before_dispatch)
                .await
                .map(|m| m.map_scope(CloudMachineScope::from)),
            Request::Google(r) => {
                before_dispatch.await.map_err(CreateError::Rejected)?;
                clis.gce_create_recording_target(&r, record_gce_target)
                    .await
                    .map(|m| m.map_scope(CloudMachineScope::from))
            }
        }
    }
}

impl Machines {
    pub(super) async fn verified(&self, expected: &Receipt) -> Result<Receipt, String> {
        match &expected.scope {
            CloudMachineScope::Ec2(s) => self
                .clis
                .ec2_machine(&expected.clone().map_scope(|_| s.provider()))
                .await
                .map(|m| m.map_scope(CloudMachineScope::from)),
            CloudMachineScope::DigitalOcean(s) => self
                .clis
                .droplet(&expected.clone().map_scope(|_| s.provider()))
                .await
                .map(|m| m.map_scope(CloudMachineScope::from)),
            CloudMachineScope::Google(s) => self
                .clis
                .gce_machine(&expected.clone().map_scope(|_| s.provider()))
                .await
                .map(|m| m.map_scope(CloudMachineScope::from)),
        }
    }

    pub(super) async fn console(&self, expected: &Receipt) -> Result<(Receipt, String), String> {
        match &expected.scope {
            CloudMachineScope::Ec2(s) => self
                .clis
                .ec2_host_key(&expected.clone().map_scope(|_| s.provider()))
                .await
                .map(|key| (expected.clone(), key)),
            CloudMachineScope::DigitalOcean(_) => Err(
                "Import the host key from the authenticated DigitalOcean Recovery Console first."
                    .into(),
            ),
            CloudMachineScope::Google(s) => self
                .clis
                .gce_host_key(&expected.clone().map_scope(|_| s.provider()))
                .await
                .map(|(m, key)| (m.map_scope(CloudMachineScope::from), key)),
        }
    }
}
