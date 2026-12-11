// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The operator fixes the provider account, network, image and login key. None come from a client.

use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use tauminus_cloud::{
    Clis,
    machines::{Ec2CreateError, Ec2Launch, Ec2Machine, Ec2Scope, Ec2TokenReceipt},
};

use crate::{Fault, Record};

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Template {
    pub profile: String,
    pub account: String,
    pub region: String,
    pub image_id: String,
    pub instance_type: String,
    pub subnet_id: String,
    pub security_group_id: String,
    pub key_name: String,
}

#[derive(Debug)]
pub struct OperatorEc2 {
    clis: Clis,
    configuration: String,
}

impl OperatorEc2 {
    pub fn new(template: &Template) -> Result<Self, Fault> {
        template
            .launch("managed-validation", "validation", 1)
            .validate()
            .map_err(|_| Fault::Invalid)?;
        Ok(Self {
            clis: Clis::new(),
            configuration: serde_json::to_string(template).map_err(|_| Fault::Invalid)?,
        })
    }
}
impl Template {
    fn reserved(record: &Record) -> Result<Self, Fault> {
        serde_json::from_str(&record.configuration).map_err(|_| Fault::Unavailable)
    }
    fn scope(&self) -> Ec2Scope {
        let t = self;
        Ec2Scope {
            profile: t.profile.clone(),
            account: t.account.clone(),
            region: t.region.clone(),
        }
    }

    fn launch(&self, worktree: &str, token: &str, expires: u64) -> Ec2Launch {
        let t = self;
        Ec2Launch {
            scope: self.scope(),
            image_id: t.image_id.clone(),
            instance_type: t.instance_type.clone(),
            subnet_id: t.subnet_id.clone(),
            security_group_id: t.security_group_id.clone(),
            key_name: t.key_name.clone(),
            worktree: worktree.to_owned(),
            client_token: token.to_owned(),
            expires_at: expires,
        }
    }

    fn expected(&self, record: &Record, id: &str) -> Ec2Machine {
        Ec2Machine {
            gce_settings: None,
            scope: self.scope(),
            instance_id: id.to_owned(),
            worktree: record.tag(),
            client_token: record.id.clone(),
            expires_at: record.expires,
            address: None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Observed {
    Absent,
    Active(String),
    Terminated(String),
}

/// A rejected first dispatch did not allocate capacity. Lost replies can still own a VM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchFailure {
    Rejected,
    Uncertain,
}

#[allow(
    async_fn_in_trait,
    reason = "The service owns the concrete provider and runs its futures on one worker."
)]
pub trait Provider {
    fn configuration(&self) -> &str;
    async fn create(&self, record: &Record) -> Result<String, LaunchFailure>;
    async fn observe(&self, record: &Record) -> Result<Observed, Fault>;
    async fn connection(&self, record: &Record, id: &str) -> Result<(IpAddr, String), Fault>;
    async fn terminate(&self, record: &Record, id: &str) -> Result<(), Fault>;
}

impl Provider for OperatorEc2 {
    fn configuration(&self) -> &str {
        &self.configuration
    }

    async fn create(&self, record: &Record) -> Result<String, LaunchFailure> {
        let request = Template::reserved(record)
            .map_err(|_| LaunchFailure::Rejected)?
            .launch(&record.tag(), &record.id, record.expires);
        self.clis
            .ec2_create_managed(&request)
            .await
            .map(|vm| vm.instance_id)
            .map_err(|error| match error {
                Ec2CreateError::Rejected(_) => LaunchFailure::Rejected,
                Ec2CreateError::Uncertain(_) => LaunchFailure::Uncertain,
            })
    }

    async fn observe(&self, record: &Record) -> Result<Observed, Fault> {
        let template = Template::reserved(record)?;
        match self
            .clis
            .ec2_managed_token_receipt(&template.scope(), &record.id)
            .await
            .map_err(|_| Fault::Unavailable)?
        {
            Ec2TokenReceipt::Absent => Ok(Observed::Absent),
            Ec2TokenReceipt::Terminated(id) => Ok(Observed::Terminated(id)),
            Ec2TokenReceipt::Active(id) => {
                self.clis
                    .ec2_machine(&template.expected(record, &id))
                    .await
                    .map_err(|_| Fault::Unavailable)?;
                Ok(Observed::Active(id))
            }
        }
    }
    async fn connection(&self, record: &Record, id: &str) -> Result<(IpAddr, String), Fault> {
        let expected = Template::reserved(record)?.expected(record, id);
        let key = self
            .clis
            .ec2_host_key(&expected)
            .await
            .map_err(|_| Fault::Unavailable)?;
        let vm = self
            .clis
            .ec2_machine(&expected)
            .await
            .map_err(|_| Fault::Unavailable)?;
        let address = vm
            .address
            .as_deref()
            .ok_or(Fault::Unavailable)?
            .parse()
            .map_err(|_| Fault::Unavailable)?;
        Ok((address, key))
    }
    async fn terminate(&self, record: &Record, id: &str) -> Result<(), Fault> {
        self.clis
            .ec2_terminate(&Template::reserved(record)?.expected(record, id))
            .await
            .map_err(|_| Fault::Unavailable)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde_json::json;
    use std::{fs, os::unix::fs::PermissionsExt as _, time::Duration};

    #[tokio::test]
    async fn operator_recovers_by_token_and_returns_the_address_after_the_console_read() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let template = Template {
            profile: "operator".into(),
            account: "111122223333".into(),
            region: "eu-west-1".into(),
            image_id: "ami-00000000000000001".into(),
            instance_type: "t3.small".into(),
            subnet_id: "subnet-00000000000000001".into(),
            security_group_id: "sg-00000000000000001".into(),
            key_name: "fixture".into(),
        };
        let mut operator = OperatorEc2::new(&template).unwrap();
        operator.clis = Clis::in_dirs(vec![dir.to_owned()], Duration::from_secs(3));
        let r = Record {
            id: "ab".repeat(16),
            checkout: "cd".repeat(32),
            expires: 2_000_000_000,
            ttl: 1,
            instance: None,
            pin: None,
            terminating: false,
            configuration: operator.configuration.clone(),
            absent_since: None,
        };
        let id = "i-00000000000000001";
        let mut row = json!({"ClientToken":r.id,"InstanceId":id,"State":{"Name":"running"},"PublicIpAddress":"192.0.2.1",
            "Tags":[{"Key":"tauminus:managed","Value":"worktree-v1"},{"Key":"tauminus:worktree","Value":r.tag()},
            {"Key":"tauminus:launch","Value":r.id},{"Key":"tauminus:expires","Value":r.expires.to_string()}]});
        let inventory =
            |rows| json!({"Reservations":[{"OwnerId":"111122223333","Instances":rows}]});
        let before = inventory(vec![row.clone()]);
        let broad = inventory(vec![
            row.clone(),
            json!({"InstanceId":"i-00000000000000099"}),
        ]);
        row["PublicIpAddress"] = json!("192.0.2.2");
        let after = inventory(vec![row]);
        let mut wire = b"\0\0\0\x0bssh-ed25519\0\0\0\x20".to_vec();
        wire.extend([17; 32]);
        let key = format!("ssh-ed25519 {}", STANDARD.encode(wire));
        let console =
            json!({"InstanceId":id, "Output":format!("TAUMINUS_EC2_HOST_KEY_V1 {key}\n")});
        let script = format!(
            r#"#!/bin/sh
here=$(dirname "$0")
case "$*" in
*export-credentials*) echo '{{"Version":1,"AccessKeyId":"fixture","SecretAccessKey":"fixture"}}' ;;
*get-caller-identity*) if test -e "$here/switched"; then echo '{{"Account":"999999999999"}}'; else echo '{{"Account":"111122223333"}}'; fi ;;
*describe-instances*"Name=client-token,Values={token}"*) echo '{before}' ;;
*describe-instances*"--instance-ids {id}"*) if test -e "$here/read-console"; then echo '{after}'; else echo '{before}'; fi ;;
*describe-instances*--filters*) echo '{broad}' ;;
*get-console-output*"--instance-id {id}"*) touch "$here/read-console"; printf '%s\n' '{console}' ;;
*terminate-instances*) touch "$here/terminated"; exit 3 ;;
*) exit 2 ;;
esac
"#,
            token = r.id
        );
        let aws = dir.join("aws");
        fs::write(&aws, script).unwrap();
        fs::set_permissions(&aws, fs::Permissions::from_mode(0o700)).unwrap();
        let scope = Template::reserved(&r).unwrap().scope();
        assert!(operator.clis.ec2_machines(&scope).await.unwrap().incomplete);
        assert_eq!(
            operator.observe(&r).await.unwrap(),
            Observed::Active(id.into())
        );
        let (address, pin) = operator.connection(&r, id).await.unwrap();
        assert_eq!(address.to_string(), "192.0.2.2");
        assert_eq!(pin, key);
        fs::write(dir.join("switched"), "").unwrap();
        assert!(operator.terminate(&r, id).await.is_err());
        assert!(!dir.join("terminated").exists());
    }
}

#[cfg(all(test, unix))]
mod storage_tests;
