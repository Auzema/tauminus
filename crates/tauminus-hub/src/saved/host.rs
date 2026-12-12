// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Read the desktop's inventory export through the domain's inheritance rules.

use serde::{Deserialize, Serialize};
use tauminus_domain::{
    Group, GroupId, Host, HostId, HostName, Inventory, MAX_GROUPS, MAX_HOSTS, Protocol, Settings,
};

use super::{INVALID, MAX_DOCUMENT_BYTES, Object, SavedError, VERSION, label, read};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Export {
    version: u8,
    groups: Vec<Object<ExportGroup>>,
    hosts: Vec<Object<ExportHost>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportGroup {
    id: String,
    name: String,
    #[serde(deserialize_with = "Option::deserialize")]
    parent: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    port: Option<u16>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportHost {
    id: String,
    label: String,
    address: String,
    #[serde(deserialize_with = "Option::deserialize")]
    group: Option<String>,
    protocol: String,
    #[serde(deserialize_with = "Option::deserialize")]
    port: Option<u16>,
}

fn group_id(id: &str) -> Result<GroupId, SavedError> {
    GroupId::parse(id).map_err(|_| INVALID)
}

impl ExportGroup {
    fn group(&self) -> Result<Group, SavedError> {
        Ok(Group {
            id: group_id(&self.id)?,
            name: label(&self.name)?,
            parent: self.parent.as_deref().map(group_id).transpose()?,
            settings: Settings {
                port: self.port,
                ..Settings::default()
            },
        })
    }
}

impl ExportHost {
    fn host(&self) -> Result<Host, SavedError> {
        let mut host = Host::new(
            HostId::parse(&self.id).map_err(|_| INVALID)?,
            label(&self.label)?,
            HostName::parse(&self.address).map_err(|_| INVALID)?,
        );
        host.group = self.group.as_deref().map(group_id).transpose()?;
        host.protocol = match self.protocol.as_str() {
            "ssh" => Protocol::Ssh,
            "mosh" => Protocol::Mosh,
            "telnet" => Protocol::Telnet,
            _ => return Err(INVALID),
        };
        host.settings.port = self.port;
        Ok(host)
    }
}

pub(super) fn select(id: &str, bytes: &[u8]) -> Result<SshHost, SavedError> {
    let id = HostId::parse(id).map_err(|_| INVALID)?;
    let export: Export = read(bytes, MAX_DOCUMENT_BYTES)?;
    if export.version != VERSION
        || export.groups.len() > MAX_GROUPS
        || export.hosts.len() > MAX_HOSTS
    {
        return Err(INVALID);
    }
    let groups = export
        .groups
        .iter()
        .map(|g| g.0.group())
        .collect::<Result<_, _>>()?;
    let hosts = export
        .hosts
        .iter()
        .map(|h| h.0.host())
        .collect::<Result<_, _>>()?;
    let inventory = Inventory::new(groups, hosts).map_err(|_| INVALID)?;
    let host = inventory
        .host(&id)
        .ok_or(SavedError("host id absent from the inventory"))?;
    if host.protocol != Protocol::Ssh {
        return Err(SavedError("select an SSH host for CSV import"));
    }
    Ok(SshHost {
        label: host.label.as_str().to_owned(),
        address: host.address.as_str().to_owned(),
        port: inventory.login_for(host).1,
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SshHost {
    label: String,
    address: String,
    port: u16,
}

impl SshHost {
    pub(super) fn validate(&self) -> Result<(), SavedError> {
        label(&self.label)?;
        HostName::parse(&self.address).map_err(|_| INVALID)?;
        // CSV quoting alone does not keep spreadsheet programs from evaluating a cell.
        if self.label.starts_with(['=', '+', '-', '@']) {
            return Err(SavedError(
                "host label could be interpreted as a spreadsheet formula",
            ));
        }
        // The desktop CSV reader removes direction controls. Reject a misleading preview.
        let changes_direction = self.label.chars().any(|c| {
            matches!(
                c,
                '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            )
        });
        if self.port == 0 || changes_direction {
            return Err(INVALID);
        }
        Ok(())
    }

    pub(super) fn csv(&self) -> Vec<u8> {
        let name = self.label.replace('"', "\"\"");
        format!(
            "Label,Address,Port,Protocol\r\n\"{name}\",{},{},ssh\r\n",
            self.address, self.port
        )
        .into_bytes()
    }
}
