// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Hub operator commands and a separate signed-in member client.

use std::io::{self, BufRead, Write};

use tauminus_team::{DeviceId, Entry, Hash, Invite, Log, Op, VaultId};

pub mod client;
mod http;
mod member;
pub mod member_auth;
mod receiver;
pub mod saved;
pub use receiver::team_logs;

const HELP: &str = "Usage: tauminus-hub member --help
  Share or receive a saved host, setting or snippet from an enrolled device.
  This client requires no access to the operator database.

Usage: tauminus-hub audit-membership FIRST_HASH CHECKPOINT_SEQUENCE CHECKPOINT_HASH [--event EVENT]

Read a membership log from stdin. Each record is a four-byte big-endian size
followed by the canonical signed entry. Take both hashes and the sequence from
a trusted device's invite, independently of the input. The invite must be as
recent as the membership changes you want to guard against.
Print tab-separated sequence, event and signing-device ID after validating the
whole log. The operator needs OS read access to the input. Limits: 4 MiB per
record, 64 MiB of records, 4096 records per invocation.
Events: create, add-member, add-device, set-access, remove-member, remove-device.

The following operator commands use a local PostgreSQL database. Set
TAUMINUS_HUB_PGHOST, TAUMINUS_HUB_PGUSER and TAUMINUS_HUB_PGDATABASE.
TAUMINUS_HUB_PGPORT and TAUMINUS_HUB_PGPASSWORD are optional.
  init-db                         Create the Hub tables.
  serve-members ADDRESS           Serve the signed-in team API over mutual TLS.
  accept-membership FIRST_HASH CHECKPOINT_SEQUENCE CHECKPOINT_HASH
                                  Read a bounded full history or signed suffix;
                                  commit only a verified extension.
  put-item                        Read one canonical signed ciphertext envelope;
                                  authorize against current membership before storage.
  put-team-log                    Store one signed, encrypted team-log version from stdin.
  use-item VAULT_ID DEVICE_ID VERSION_HASH
                                  Return the stored encrypted item version for
                                  a current member with use permission. A
                                  credential version needs the separate grant.
                                  The local operator identifies the device.
                                  IDs have 32 hexadecimal digits.
  audit-vault VAULT_ID DEVICE_ID [--event EVENT]
                                  Read the persisted signed membership history
                                  for a current admin of that vault. The trusted
                                  local operator identifies the reader device.
                                  Membership rows match audit-membership. Use
                                  --event recording-access or --event share with
                                  optional --after ORDINAL for up to 100 events.
                                  Share rows give ordinal, event, writer device,
                                  item ID, version hash and membership sequence.";

const EVENTS: [&str; 6] = [
    "create",
    "add-member",
    "add-device",
    "set-access",
    "remove-member",
    "remove-device",
];
const MAX_ENTRY: usize = 4 * 1024 * 1024;
const MAX_TOTAL: usize = 64 * 1024 * 1024;
const MAX_ENTRIES: usize = 4096;

fn event(op: &Op) -> &'static str {
    match op {
        Op::Create { .. } => EVENTS[0],
        Op::AddMember { .. } => EVENTS[1],
        Op::AddDevice { .. } => EVENTS[2],
        Op::SetAccess { .. } => EVENTS[3],
        Op::RemoveMember { .. } => EVENTS[4],
        Op::RemoveDevice { .. } => EVENTS[5],
    }
}

fn parse_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != N * 2 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut hash = [0; N];
    for (byte, pair) in hash.iter_mut().zip(text.as_bytes().as_chunks::<2>().0) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(hash)
}

fn parse_hash(text: &str) -> Result<Hash, &'static str> {
    parse_hex(text).ok_or("expected a 64-digit hexadecimal hash")
}

fn read_entry(input: &mut impl io::Read, remaining: usize) -> Result<(Entry, usize), &'static str> {
    let mut header = [0; 4];
    input
        .read_exact(&mut header)
        .map_err(|_| "incomplete record length")?;
    let len = u32::from_be_bytes(header) as usize;
    if len == 0 || len > MAX_ENTRY || len > remaining {
        return Err("membership log exceeds the record or size limit");
    }
    let mut bytes = vec![0; len];
    input
        .read_exact(&mut bytes)
        .map_err(|_| "incomplete membership entry")?;
    let entry = Entry::from_bytes(&bytes).map_err(|_| "invalid membership entry")?;
    Ok((entry, len))
}

fn read_entries(mut input: impl BufRead) -> Result<Vec<Entry>, &'static str> {
    let mut entries = Vec::new();
    let mut total = 0;
    while !input
        .fill_buf()
        .map_err(|_| "could not read membership log")?
        .is_empty()
    {
        if entries.len() == MAX_ENTRIES {
            return Err("membership log exceeds the record or size limit");
        }
        let (entry, len) = read_entry(&mut input, MAX_TOTAL - total)?;
        entries.push(entry);
        total += len;
    }
    Ok(entries)
}

fn event_filter(args: &[String]) -> Result<Option<&str>, &'static str> {
    match args {
        [] => Ok(None),
        [flag, kind] if flag == "--event" && EVENTS.contains(&kind.as_str()) => Ok(Some(kind)),
        _ => Err(HELP),
    }
}

type AuditRow = (u64, &'static str, DeviceId);

fn audit_row(entry: &Entry) -> AuditRow {
    (entry.seq, event(&entry.op), entry.signer)
}

fn write_audit(
    rows: impl IntoIterator<Item = AuditRow>,
    filter: Option<&str>,
    mut out: impl Write,
) -> io::Result<()> {
    for (seq, kind, signer) in rows {
        if filter.is_some_and(|wanted| wanted != kind) {
            continue;
        }
        write!(out, "{seq}\t{kind}\t")?;
        for byte in signer.0 {
            write!(out, "{byte:02x}")?;
        }
        writeln!(out)?;
    }
    Ok(())
}

pub fn run_operator(
    args: &[String],
    mut out: impl Write,
) -> Result<(), Box<dyn std::error::Error>> {
    if let [cmd, rest @ ..] = args
        && cmd == "member"
    {
        return member::run(rest, out);
    }
    if matches!(args, [help] if help == "--help" || help == "-h") {
        writeln!(out, "{HELP}")?;
        return Ok(());
    }
    if matches!(args, [cmd] if cmd == "init-db") {
        return receiver::init();
    }
    if let [cmd, address] = args
        && cmd == "serve-members"
    {
        return http::serve(address);
    }
    if matches!(args, [cmd] if cmd == "put-item") {
        return receiver::put();
    }
    if matches!(args, [cmd] if cmd == "put-team-log") {
        return team_logs::put();
    }
    if let [cmd, vault, device, version] = args
        && cmd == "use-item"
    {
        let vault = VaultId(parse_hex(vault).ok_or("expected a 32-digit hexadecimal vault ID")?);
        let member =
            DeviceId(parse_hex(device).ok_or("expected a 32-digit hexadecimal device ID")?);
        out.write_all(&receiver::use_item(vault, member, parse_hash(version)?)?)?;
        return Ok(());
    }
    if let [cmd, vault, device, rest @ ..] = args
        && cmd == "audit-vault"
    {
        let vault = VaultId(parse_hex(vault).ok_or("expected a 32-digit hexadecimal vault ID")?);
        let reader =
            DeviceId(parse_hex(device).ok_or("expected a 32-digit hexadecimal device ID")?);
        let (filter, after) = match rest {
            [flag, event, page @ ..]
                if flag == "--event" && matches!(event.as_str(), "recording-access" | "share") =>
            {
                let after = match page {
                    [] => 0,
                    [flag, value] if flag == "--after" => i64::try_from(value.parse::<u64>()?)?,
                    _ => return Err(HELP.into()),
                };
                (Some(event.as_str()), after)
            }
            _ => (event_filter(rest)?, 0),
        };
        return receiver::audit_vault(vault, reader, filter, after, out);
    }
    let [command, first, sequence, head, rest @ ..] = args else {
        return Err(HELP.into());
    };
    if command != "audit-membership" && command != "accept-membership" {
        return Err(HELP.into());
    }
    if command == "accept-membership" && !rest.is_empty() {
        return Err(HELP.into());
    }
    let filter = event_filter(rest)?;
    let invite = Invite {
        first: parse_hash(first)?,
        seq: sequence.parse()?,
        head: parse_hash(head)?,
    };
    let entries = read_entries(io::stdin().lock())?;
    if command == "accept-membership" {
        return receiver::membership(&invite, &entries);
    }
    Log::join(&invite, &entries)?;
    write_audit(entries.iter().map(audit_row), filter, out)?;
    Ok(())
}
