// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{CloudMachineSshView, CommandError, Receipt, failed, safe_word, state};
use std::fs;
use std::io::{self, Write as _};
use std::net::IpAddr;
use std::path::Path;

fn publish_new(path: &Path, write: impl FnOnce(&mut fs::File) -> io::Result<()>) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    write(staged.as_file_mut())?;
    staged.as_file().sync_all()?;
    staged.persist_noclobber(path).map_err(|err| err.error)?;
    Ok(())
}

fn immutable(path: &Path, expected: &[u8], mismatch: &str) -> Result<(), CommandError> {
    match publish_new(path, |file| file.write_all(expected)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if fs::read(path).map_err(failed)? == expected {
                Ok(())
            } else {
                Err(failed(mismatch))
            }
        }
        Err(e) => Err(failed(e)),
    }
}

pub(super) fn config(
    dir: &Path,
    m: &Receipt,
    address: &str,
    key: &str,
) -> Result<CloudMachineSshView, CommandError> {
    let address = address.parse::<IpAddr>().map_err(failed)?.to_string();
    let (account, location) = m.scope.location();
    if ![
        account,
        location,
        m.instance_id.as_str(),
        m.client_token.as_str(),
    ]
    .iter()
    .all(|part| safe_word(part, 128) && *part != "." && *part != "..")
    {
        return Err(failed("Invalid instance identity"));
    }
    let _book = state::Book::open(dir)?;
    let identity = dir
        .join("pins")
        .join(account)
        .join(location)
        .join(&m.instance_id)
        .join(&m.client_token);
    let alias = format!("{}.{}.{}.tauminus", m.instance_id, location, account);
    let path = pinned_config(&identity, &alias, &address, key, None)?;
    Ok(CloudMachineSshView {
        address,
        host_key: key.into(),
        config_path: path,
    })
}

pub(crate) fn pinned_config(
    identity: &Path,
    alias: &str,
    address: &str,
    key: &str,
    generation: Option<&str>,
) -> Result<String, CommandError> {
    state::private_dir(identity).map_err(failed)?;
    let known = identity.join("known_hosts");
    if let Some(id) = generation {
        immutable(
            &identity.join("compute-id"),
            id.as_bytes(),
            "The backing VM identity changed",
        )?;
    }
    let line = format!("{alias} {key}\n");
    immutable(
        &known,
        line.as_bytes(),
        "The console host key differs from the saved instance pin.",
    )?;
    let known_path = known
        .to_str()
        .ok_or_else(|| failed("The SSH pin path is not UTF-8."))?
        .replace('\\', "/");
    // OpenSSH expands `%` tokens and `${VAR}` anywhere in the value, and `~`
    // only as its first character, which an absolute path never has: a `~`
    // inside, as in a Windows short name like `RUNNER~1`, reaches it as is.
    if !known.is_absolute() || known_path.contains(['"', '\'', '$', '%', '\n', '\r']) {
        return Err(failed(
            "OpenSSH cannot safely represent the local pin path.",
        ));
    }
    let config = format!(
        "Host *\n    HostName {address}\n    HostKeyAlias {alias}\n    UserKnownHostsFile \"{known_path}\"\n    GlobalKnownHostsFile none\n    StrictHostKeyChecking yes\n    VerifyHostKeyDNS no\n    UpdateHostKeys no\n    HostKeyAlgorithms ssh-ed25519\n    ForwardAgent no\n"
    );
    let path = identity.join(format!("ssh-{}.conf", address.replace(':', "_")));
    immutable(
        &path,
        config.as_bytes(),
        "The saved SSH configuration changed.",
    )?;
    tauminus_pty::transfer_recovery::sync_directory(identity).map_err(failed)?;
    Ok(path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_interrupted_stage_can_be_retried_without_replacing_any_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join(".tmp-unrelated");
        fs::write(&other, b"unrelated").unwrap();
        for name in ["known_hosts", "ssh-192.0.2.1.conf"] {
            let path = dir.path().join(name);
            let entries = fs::read_dir(dir.path()).unwrap().count();
            let err = publish_new(&path, |f| {
                f.write_all(b"partial")?;
                assert!(!path.exists());
                Err(io::ErrorKind::Interrupted.into())
            })
            .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::Interrupted);
            assert!(!path.exists());
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), entries);
            immutable(&path, b"complete", "changed").unwrap();
            immutable(&path, b"complete", "changed").unwrap();
            assert!(immutable(&path, b"replacement", "changed").is_err());
            assert_eq!(fs::read(&path).unwrap(), b"complete");
        }
        assert_eq!(fs::read(other).unwrap(), b"unrelated");
    }

    #[test]
    fn a_pin_path_with_a_tilde_inside_is_written_as_is_and_token_signs_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let key =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIF/+r8x67ZzAUv8IZLLT72pEjQB+3gWVHhYNz4Cwkcb9";
        let short = dir.path().join("RUNNER~1").join("pins");
        let path = pinned_config(&short, "alias", "192.0.2.1", key, None).unwrap();
        let known = short
            .join("known_hosts")
            .to_str()
            .unwrap()
            .replace('\\', "/");
        let config = fs::read_to_string(path).unwrap();
        assert!(config.contains(&format!("    UserKnownHostsFile \"{known}\"\n")));
        for refused in ["100%", "$HOME", "it's"] {
            let err = pinned_config(&dir.path().join(refused), "alias", "192.0.2.1", key, None)
                .unwrap_err();
            assert_eq!(
                err.message,
                "OpenSSH cannot safely represent the local pin path."
            );
        }
    }
}
