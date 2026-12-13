// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Types exposed to the desktop renderer. Provider receipts stay in the cloud adapter.
use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_cloud::azure as provider;

/// An existing `DevTest` Lab in a specific subscription.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AzureScope {
    pub(super) subscription: String,
    pub(super) group: String,
    pub(super) lab: String,
}

impl From<provider::AzureScope> for AzureScope {
    fn from(value: provider::AzureScope) -> Self {
        Self {
            subscription: value.subscription,
            group: value.group,
            lab: value.lab,
        }
    }
}

impl From<AzureScope> for provider::AzureScope {
    fn from(value: AzureScope) -> Self {
        Self {
            subscription: value.subscription,
            group: value.group,
            lab: value.lab,
        }
    }
}

/// A provider-verified lab VM receipt.
#[derive(Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AzureMachine {
    scope: AzureScope,
    name: String,
    identity: String,
    launch_token: String,
    checkout: String,
    expiry: u32,
}

impl From<provider::AzureMachine> for AzureMachine {
    fn from(value: provider::AzureMachine) -> Self {
        Self {
            scope: value.scope.into(),
            name: value.name,
            identity: value.identity,
            launch_token: value.launch_token,
            checkout: value.checkout,
            expiry: value.expiry,
        }
    }
}

impl From<AzureMachine> for provider::AzureMachine {
    fn from(value: AzureMachine) -> Self {
        Self {
            scope: value.scope.into(),
            name: value.name,
            identity: value.identity,
            launch_token: value.launch_token,
            checkout: value.checkout,
            expiry: value.expiry,
        }
    }
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AzureInventory {
    machines: Vec<AzureMachine>,
    incomplete: bool,
}

impl From<provider::AzureInventory> for AzureInventory {
    fn from(value: provider::AzureInventory) -> Self {
        Self {
            machines: value.machines.into_iter().map(Into::into).collect(),
            incomplete: value.incomplete,
        }
    }
}
