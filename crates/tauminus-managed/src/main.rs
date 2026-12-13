// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Managed VM worker, bound to loopback for an operator's authenticated TLS endpoint.
use std::{env, fs, io, io::Write as _, net::SocketAddr, path::PathBuf};
use tauminus_cloud::{Clis, machines::Ec2Scope};
use tauminus_managed::{
    Service, http,
    provider::{OperatorEc2, Template},
};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    if !args.is_empty() {
        let report = historical_volumes(&Clis::new(), &args).await?;
        writeln!(io::stdout().lock(), "{report}")?;
        return Ok(());
    }
    let env = |name| env::var(name).map_err(|_| io::Error::other(format!("Set {name}")));
    let endpoint: SocketAddr = env("TAUMINUS_MANAGED_LISTEN")?.parse()?;
    if !endpoint.ip().is_loopback() {
        return Err(io::Error::other("Bind managed service behind a TLS proxy on loopback").into());
    }
    let directory = PathBuf::from(env("TAUMINUS_MANAGED_STATE")?);
    let template: Template =
        serde_json::from_slice(&fs::read(env("TAUMINUS_MANAGED_EC2_TEMPLATE")?)?)?;
    let token = env("TAUMINUS_MANAGED_TOKEN")?;
    let service = Service::open(
        &directory,
        &env("TAUMINUS_MANAGED_ACCOUNT")?,
        OperatorEc2::new(&template)?,
    )?;
    let listener = tokio::net::TcpListener::bind(endpoint).await?;
    tokio::task::LocalSet::new()
        .run_until(http::serve(listener, service, &token, http::unix_seconds))
        .await?;
    Ok(())
}

async fn historical_volumes(clis: &Clis, args: &[String]) -> io::Result<serde_json::Value> {
    let usage = || {
        io::Error::other("Usage: tauminus-managed list-launch-volumes PROFILE AWS_ACCOUNT REGION")
    };
    let [command, profile, account, region] = args else {
        return Err(usage());
    };
    if command != "list-launch-volumes" {
        return Err(usage());
    }
    let scope = Ec2Scope {
        profile: profile.clone(),
        account: account.clone(),
        region: region.clone(),
    };
    let volumes = clis
        .ec2_launch_volumes(&scope)
        .await
        .map_err(io::Error::other)?;
    Ok(serde_json::json!({ "account": account, "region": region, "volumeLaunchTokens": volumes }))
}

#[cfg(all(test, unix))]
mod historical_volume_tests;
