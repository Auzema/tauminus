// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Wire types shared by the authenticated operator endpoint and the desktop.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;

pub const ENDPOINT: &str = "/v1/managed-machines";
#[derive(Debug, Deserialize, Serialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Request {
    Identity,
    OperatorInventory {
        operator_id: String,
    },
    InspectApproval {
        operator_id: String,
        receipt: ApprovalReceipt,
    },
    ReconcileLegacyInventory {
        operator_id: String,
    },
    CheckLegacy {
        operator_id: String,
        checkout_id: String,
    },
    Create {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_id: Option<String>,
        checkout_id: String,
        ttl_hours: u8,
        approval_id: String,
        approved_at: u64,
    },
    List,
    ReconcileApproval {
        operator_id: String,
        checkout_id: String,
        approval_id: String,
        approved_at: u64,
    },
    Ssh {
        checkout_id: String,
        lease_id: String,
    },
    Remove {
        checkout_id: String,
        lease_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApprovalReceipt {
    pub approval_id: String,
    pub approved_at: u64,
    pub checkout_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Lease {
    pub lease_id: String,
    pub checkout_id: String,
    pub expires_at: u64,
    pub status: ManagedStatus,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ManagedStatus {
    Pending,
    Unverified,
    Active,
    Terminating,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "result",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Reply {
    Identity {
        operator_id: String,
    },
    OperatorInventory {
        operator_id: String,
        leases: Vec<Lease>,
    },
    ApprovalStatus {
        operator_id: String,
        receipt: ApprovalReceipt,
        settled: bool,
    },
    LegacyInventory {
        operator_id: String,
        leases: Vec<Lease>,
    },
    Legacy {
        operator_id: String,
        checkout_id: String,
        lease: Option<Lease>,
    },
    Lease {
        lease: Lease,
    },
    Inventory {
        leases: Vec<Lease>,
    },
    Connection {
        lease_id: String,
        checkout_id: String,
        expires_at: u64,
        address: IpAddr,
        host_key: String,
    },
    Removed,
    Admission {
        operator_id: String,
        checkout_id: String,
        approval_id: String,
        lease: Option<Lease>,
    },
}

/// Canonical hexadecimal identifiers only; no user path or provider parameter crosses this boundary.
pub fn valid_id(s: &str, bytes: usize) -> bool {
    s.len() == bytes * 2
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
pub fn valid_console_key(key: &str) -> bool {
    let Some(encoded) = key.strip_prefix("ssh-ed25519 ") else {
        return false;
    };
    encoded.len() == 68
        && STANDARD
            .decode(encoded)
            .is_ok_and(|b| b.len() == 51 && b.starts_with(b"\0\0\0\x0bssh-ed25519\0\0\0\x20"))
}

/// Hex representation shared by opaque checkout IDs, operator identities and local SSH pin names.
pub fn hex_id(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut id = String::with_capacity(2 * bytes.len());
    for byte in bytes {
        write!(&mut id, "{byte:02x}").expect("writing to String");
    }
    id
}
