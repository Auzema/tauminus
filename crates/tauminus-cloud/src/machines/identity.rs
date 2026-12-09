// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use tauminus_cli::Run;

use super::{Clis, Ec2Scope, check_scope};
use crate::MAX_OUTPUT;

const MAX_CREDENTIALS: usize = 32 * 1024;
const NO_CREDENTIALS: &str = "The AWS CLI could not export credentials for this profile. Sign in and use an AWS CLI v2 with configure export-credentials.";

// Borrow from the CLI runner's bounded, zeroizing buffer. Never format the
// subprocess output or put the snapshot in a file, command argument or receipt.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Credentials<'a> {
    version: u8,
    access_key_id: &'a str,
    secret_access_key: &'a str,
    session_token: Option<&'a str>,
}

pub(super) struct Session<'a> {
    scope: &'a Ec2Scope,
    program: PathBuf,
    deadline: Duration,
    snapshot: Run,
}

impl<'a> Session<'a> {
    pub(super) async fn open(clis: &Clis, scope: &'a Ec2Scope) -> Result<Self, String> {
        check_scope(scope)?;
        let program = clis.aws_program()?;
        let args = scope.arguments(&["configure", "export-credentials", "--format", "process"]);
        let snapshot = tauminus_cli::run(
            "aws",
            &program,
            &args,
            &[("AWS_PAGER", ""), ("AWS_CLI_AUTO_PROMPT", "off")],
            clis.deadline,
            MAX_CREDENTIALS,
            MAX_CREDENTIALS + 32,
        )
        .await
        .map_err(|_| NO_CREDENTIALS.to_owned())?;
        if !snapshot.status.success() {
            return Err(NO_CREDENTIALS.into());
        }
        let session = Self {
            scope,
            program,
            deadline: clis.deadline,
            snapshot,
        };
        let identity = session.json(&["sts", "get-caller-identity"]).await?;
        if identity["Account"].as_str() != Some(scope.account.as_str()) {
            return Err("the AWS profile is signed in to a different account".into());
        }
        Ok(session)
    }

    pub(super) async fn run(&self, args: &[&str]) -> Result<Run, String> {
        let credentials: Credentials<'_> =
            serde_json::from_slice(&self.snapshot.stdout).map_err(|_| NO_CREDENTIALS.to_owned())?;
        if credentials.version != 1
            || ![
                Some(credentials.access_key_id),
                Some(credentials.secret_access_key),
                credentials.session_token,
            ]
            .into_iter()
            .flatten()
            .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic()))
        {
            return Err(NO_CREDENTIALS.into());
        }
        // The CLI's --profile explicitly bypasses environment credentials.
        // Use only the snapshot for STS and every operation it authorizes.
        let empty_config = if cfg!(windows) { "NUL" } else { "/dev/null" };
        let token = credentials.session_token.unwrap_or("");
        let env = [
            ("AWS_ACCESS_KEY_ID", credentials.access_key_id),
            ("AWS_SECRET_ACCESS_KEY", credentials.secret_access_key),
            ("AWS_SESSION_TOKEN", token),
            ("AWS_SECURITY_TOKEN", token),
            ("AWS_CONFIG_FILE", empty_config),
            ("AWS_SHARED_CREDENTIALS_FILE", empty_config),
            ("AWS_IGNORE_CONFIGURED_ENDPOINT_URLS", "true"),
            ("AWS_EC2_METADATA_DISABLED", "true"),
            ("AWS_PAGER", ""),
            ("AWS_CLI_AUTO_PROMPT", "off"),
        ];
        let mut scoped = vec!["--region", &self.scope.region, "--output", "json"];
        scoped.extend_from_slice(args);
        tauminus_cli::run_with_env(
            "aws",
            &self.program,
            &scoped,
            tauminus_cli::ChildEnv {
                set: &env,
                remove: &["AWS_PROFILE", "AWS_DEFAULT_PROFILE"],
            },
            self.deadline,
            MAX_OUTPUT,
            0,
        )
        .await
    }

    pub(super) async fn json(&self, args: &[&str]) -> Result<Value, String> {
        let run = self.run(args).await?;
        if !run.status.success() {
            return Err(format!(
                "AWS {} failed ({}). Check the profile's credentials and permissions.",
                args[1], run.status
            ));
        }
        serde_json::from_slice(&run.stdout).map_err(|_| "AWS returned unreadable JSON".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::ExitStatus;

    #[tokio::test]
    #[ignore = "requires a locally installed AWS CLI v2; configure list only, no AWS service calls"]
    async fn real_cli_accepts_the_bound_environment_without_profile_files() {
        let scope = Ec2Scope {
            profile: "fixture".into(),
            account: "111122223333".into(),
            region: "us-east-1".into(),
        };
        // Bypass profile export and STS: no real profile or account is used.
        let session = Session {
            scope: &scope,
            program: Clis::new().aws_program().unwrap(),
            deadline: Duration::from_secs(20),
            snapshot: Run {
                status: ExitStatus::default(),
                stdout: br#"{"Version":1,"AccessKeyId":"fixture-id","SecretAccessKey":"fixture-local-secret","SessionToken":"fixture-session"}"#.to_vec().into(),
                error: String::new(),
            },
        };
        let result = session.run(&["configure", "list"]).await.unwrap();
        assert!(
            result.status.success(),
            "configure list exited {}",
            result.status
        );
        let output = std::str::from_utf8(&result.stdout).unwrap();
        for key in ["access_key", "secret_key"] {
            assert!(output.lines().any(|line| line.contains(key)
                && line.split_ascii_whitespace().any(|field| field == "env")));
        }
    }
}
