// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The signed-in client runs on the member's device, separately from the operator.

use super::{MAX_ENTRY, parse_hash, parse_hex, read_entry};
use crate::client::{HubConfig, ItemClient, hex};
use crate::saved::{self, Kind, Selection};
use ring::rand::{SecureRandom as _, SystemRandom};
use std::{
    fs::File,
    io::{self, BufReader, IsTerminal as _, Read as _, Write},
    path::Path,
};
use tauminus_team::{DeviceKeys, Hash, Invite, KeyKind, Keyring, Log, UserId};
use tokio_rustls::rustls::pki_types::{CertificateDer, pem::PemObject as _};
use zeroize::Zeroizing;

type Error = Box<dyn std::error::Error>;

fn setting(key: &str) -> Result<String, Error> {
    std::env::var(format!("TAUMINUS_MEMBER_{key}"))
        .ok()
        .filter(|s| !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control))
        .ok_or_else(|| format!("set TAUMINUS_MEMBER_{key}").into())
}

fn read_file(key: &str, limit: usize) -> Result<Zeroizing<Vec<u8>>, Error> {
    let file = File::open(setting(key)?).map_err(|_| format!("cannot open member {key} file"))?;
    read_limited(file, limit)
}

fn read_limited(input: impl io::Read, limit: usize) -> Result<Zeroizing<Vec<u8>>, Error> {
    let mut data = Zeroizing::new(Vec::new());
    input
        .take(u64::try_from(limit)? + 1)
        .read_to_end(&mut data)?;
    if data.is_empty() || data.len() > limit {
        return Err("empty or oversized member input".into());
    }
    Ok(data)
}

fn membership() -> Result<Log, Error> {
    let pin = Invite {
        first: parse_hash(&setting("FIRST")?)?,
        seq: setting("SEQUENCE")?.parse()?,
        head: parse_hash(&setting("HEAD")?)?,
    };
    let history = File::open(setting("MEMBERSHIP")?)?;
    verify_history(BufReader::new(history), pin)
}

fn verify_history(mut history: impl io::BufRead, pin: Invite) -> Result<Log, Error> {
    // A local history may span many uploads. Verify one record at a time up to the trusted head.
    let (first, _) = read_entry(&mut history, MAX_ENTRY)?;
    let mut log = Log::verify(&pin.first, [&first])?;
    drop(first);
    for _ in 0..pin.seq {
        let (entry, _) = read_entry(&mut history, MAX_ENTRY)?;
        log = log.append([&entry])?;
    }
    if log.invite() != pin || !history.fill_buf()?.is_empty() {
        return Err("membership does not match the trusted checkpoint".into());
    }
    Ok(log)
}

pub(super) fn run(args: &[String], mut output: impl Write) -> Result<(), Error> {
    if matches!(args, [help] if help == "--help" || help == "-h") {
        writeln!(output, "{USAGE}")?;
        return Ok(());
    }
    let operation = Operation::parse(args)?;
    let log = membership()?;
    let material = read_file("DEVICE", 64)?;
    let (sign, seal) = material.split_at_checked(32).ok_or("invalid device file")?;
    let device = DeviceKeys::from_secrets(
        UserId::new(setting("SUBJECT")?)?,
        sign.try_into().map_err(|_| "invalid device file")?,
        Zeroizing::new(seal.try_into().map_err(|_| "invalid device file")?),
    );
    drop(material);
    let ring = Keyring::open(&log, &device)?;
    let identity = read_file("IDENTITY", 128 * 1024)?;
    let leaf =
        CertificateDer::from_pem_slice(&identity).map_err(|_| "missing member certificate")?;
    let token = read_file("TOKEN", 8194)?;
    let config = HubConfig {
        base_url: &setting("URL")?,
        audience: &setting("AUDIENCE")?,
        bearer: std::str::from_utf8(&token)
            .map_err(|_| "invalid token file")?
            .trim_end_matches(['\r', '\n']),
        identity_pem: &identity,
        leaf_der: leaf.as_ref(),
    };
    let connection = if std::env::var_os("TAUMINUS_MEMBER_CA").is_some() {
        let ca = read_file("CA", 64 * 1024)?;
        let root =
            CertificateDer::from_pem_slice(&ca).map_err(|_| "invalid member CA certificate")?;
        ItemClient::with_root(config, &log, &device, &ring, root.as_ref())?
    } else {
        ItemClient::new(config, &log, &device, &ring)?
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(operation.execute(&connection, output))
}

const USAGE: &str = "Usage: tauminus-hub member COMMAND
  share host HOST_ID | share setting SETTING_ID | share snippet
      Read a desktop JSON document from stdin. Print ITEM VERSION.
  share-log
      Read one nonempty team recording as raw bytes from redirected stdin.
      The sealed recording must fit in 4 MiB. Print LOG_ID VERSION.
  attach ITEM VERSION
      Read a separate credential from stdin. Print CREDENTIAL_VERSION.
  receive host|setting|snippet ITEM VERSION NEW_FILE
      Save the selected data for review. Never execute or apply it.
  receive-credential ITEM VERSION CREDENTIAL_VERSION NEW_FILE
      Save the separate attachment only with the credentials grant.

Use a private directory for NEW_FILE. See docs/adr/0002-hub-server.md
for the TAUMINUS_MEMBER_* settings and trusted membership checkpoint.";

const MAX_ATTACHMENT: usize = 64 * 1024;
const ATTACHMENT: &[u8] = b"tauminus/saved-credential/1\0";

struct Receipt {
    item: [u8; 16],
    version: Hash,
}

impl Receipt {
    fn parse(item: &str, version: &str) -> Result<Self, Error> {
        Ok(Self {
            item: parse_hex(item).ok_or("expected a 32-digit hexadecimal item ID")?,
            version: parse_hash(version)?,
        })
    }

    fn prefix(&self) -> Vec<u8> {
        [ATTACHMENT, &self.version].concat()
    }
}

enum Operation<'a> {
    Share(Selection<'a>),
    ShareLog,
    Attach(Receipt),
    Receive(Kind, Receipt, &'a Path),
    Credential(Receipt, Hash, &'a Path),
}

impl<'a> Operation<'a> {
    fn parse(args: &'a [String]) -> Result<Self, Error> {
        match args {
            [command, kind, id] if command == "share" && !id.is_empty() => {
                Ok(Self::Share(match kind.as_str() {
                    "host" => Selection::Host(id),
                    "setting" => Selection::Setting(id),
                    _ => return Err(USAGE.into()),
                }))
            }
            [command, kind] if command == "share" && kind == "snippet" => {
                Ok(Self::Share(Selection::Snippet))
            }
            [command] if command == "share-log" => Ok(Self::ShareLog),
            [command, item, version] if command == "attach" => {
                Ok(Self::Attach(Receipt::parse(item, version)?))
            }
            [command, kind, item, version, file] if command == "receive" => Ok(Self::Receive(
                match kind.as_str() {
                    "host" => Kind::Host,
                    "setting" => Kind::Setting,
                    "snippet" => Kind::Snippet,
                    _ => return Err(USAGE.into()),
                },
                Receipt::parse(item, version)?,
                Path::new(file),
            )),
            [command, item, version, credential, file] if command == "receive-credential" => {
                Ok(Self::Credential(
                    Receipt::parse(item, version)?,
                    parse_hash(credential)?,
                    Path::new(file),
                ))
            }
            _ => Err(USAGE.into()),
        }
    }

    async fn execute(self, client: &ItemClient<'_>, mut output: impl Write) -> Result<(), Error> {
        match self {
            Self::Share(selection) => {
                let input = redirected_input(saved::MAX_DOCUMENT_BYTES)?;
                let data = saved::encode(selection, &input)?;
                let item = fresh_id()?;
                let version = client.put_item(item, KeyKind::Data, 1, &data).await?;
                writeln!(output, "{} {}", hex(&item), hex(&version))?;
            }
            Self::ShareLog => {
                let recording = redirected_input(MAX_ENTRY)?;
                let id = fresh_id()?;
                let version = client.put_team_log(id, 1, &recording).await?;
                writeln!(output, "{} {}", hex(&id), hex(&version))?;
            }
            Self::Attach(receipt) => {
                let credential = redirected_input(MAX_ATTACHMENT)?;
                // Check the data receipt before writing a separate envelope for this item.
                client
                    .use_item(receipt.item, KeyKind::Data, receipt.version)
                    .await?;
                let mut payload = Zeroizing::new(receipt.prefix());
                payload.extend_from_slice(&credential);
                let digest = client
                    .put_item(receipt.item, KeyKind::Secrets, 2, &payload)
                    .await?;
                writeln!(output, "{}", hex(&digest))?;
            }
            Self::Receive(kind, receipt, file) => {
                let plain = client
                    .use_item(receipt.item, KeyKind::Data, receipt.version)
                    .await?;
                save(file, &saved::decode(kind, &plain)?)?;
            }
            Self::Credential(receipt, digest, file) => {
                let payload = client
                    .use_item(receipt.item, KeyKind::Secrets, digest)
                    .await?;
                let credential = payload
                    .strip_prefix(receipt.prefix().as_slice())
                    .filter(|bytes| !bytes.is_empty() && bytes.len() <= MAX_ATTACHMENT)
                    .ok_or("credential does not match the saved item version")?;
                save(file, credential)?;
            }
        }
        Ok(())
    }
}

// Every share creates an independent snapshot with its own ID.
fn fresh_id() -> Result<[u8; 16], Error> {
    let mut id = [0; 16];
    SystemRandom::new()
        .fill(&mut id)
        .map_err(|_| "cannot create item ID")?;
    Ok(id)
}

fn redirected_input(limit: usize) -> Result<Zeroizing<Vec<u8>>, Error> {
    let input = io::stdin().lock();
    if input.is_terminal() {
        return Err("redirect member input from a private file or pipe".into());
    }
    read_limited(input, limit)
}

fn save(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    let mut file =
        tempfile::NamedTempFile::new_in(path.parent().ok_or("expected a new file path")?)?;
    file.write_all(bytes)?;
    file.flush()?;
    file.persist_noclobber(path)
        .map_err(|_| "cannot create member output, choose a new file")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn membership_requires_the_exact_pinned_history() {
        use tauminus_team::{Entry, VaultId};
        let owner = DeviceKeys::generate(UserId::new("owner").unwrap()).unwrap();
        let (log, first) = Log::create(VaultId::random().unwrap(), &owner).unwrap();
        let pin = log.invite();
        let record = |entry: &Entry| {
            let bytes = entry.to_bytes();
            let mut framed = u32::try_from(bytes.len()).unwrap().to_be_bytes().to_vec();
            framed.extend(bytes);
            framed
        };
        let mut bytes = record(&first);
        assert_eq!(verify_history(bytes.as_slice(), pin).unwrap().invite(), pin);
        let mut wrong = pin;
        wrong.head[0] ^= 1;
        assert!(verify_history(bytes.as_slice(), wrong).is_err());
        assert!(verify_history(&bytes[..bytes.len() - 1], pin).is_err());
        bytes.push(0);
        assert!(verify_history(bytes.as_slice(), pin).is_err());
        assert!(verify_history(&u32::MAX.to_be_bytes()[..], pin).is_err());
    }

    #[test]
    fn share_log_takes_no_inline_recording_or_file_argument() {
        assert!(matches!(
            Operation::parse(&["share-log".into()]),
            Ok(Operation::ShareLog)
        ));
        assert!(Operation::parse(&["share-log".into(), "recording.bin".into()]).is_err());
        assert!(Operation::parse(&["share".into(), "log".into()]).is_err());
    }

    #[test]
    fn member_input_preserves_binary_bytes_and_stops_after_one_extra_byte() {
        let bytes = b"\xff\x00\n";
        assert_eq!(read_limited(&bytes[..], 3).unwrap().as_slice(), bytes);
        assert!(read_limited(io::empty(), 3).is_err());
        let mut input = &b"abcde"[..];
        assert!(read_limited(&mut input, 3).is_err());
        assert_eq!(input, b"e");
    }
}
