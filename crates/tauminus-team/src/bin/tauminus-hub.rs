// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Local operator commands for data held by a Hub.

use std::io::{self, BufRead, Write};
use std::process::ExitCode;

use tauminus_team::{Entry, Hash, Invite, Log, Op};

const HELP: &str = "Usage: tauminus-hub audit-membership FIRST_HASH CHECKPOINT_SEQUENCE CHECKPOINT_HASH [--event EVENT]

Read a membership log from stdin. Each record is a four-byte big-endian size
followed by the canonical signed entry. Take both hashes and the sequence from
a trusted device's invite, independently of the input. The invite must be as
recent as the membership changes you want to guard against.
Print tab-separated sequence, event and signing-device ID after validating the
whole log. The operator needs OS read access to the input. Limits: 4 MiB per
record, 64 MiB of records, 4096 records per invocation.
Events: create, add-member, add-device, set-access, remove-member, remove-device.";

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

fn parse_hash(text: &str) -> Result<Hash, &'static str> {
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("expected a 64-digit hexadecimal hash");
    }
    let mut hash = [0; 32];
    for (byte, pair) in hash.iter_mut().zip(text.as_bytes().as_chunks::<2>().0) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).map_err(|_| "invalid hash")?, 16)
            .map_err(|_| "invalid hash")?;
    }
    Ok(hash)
}

fn read_entries(mut input: impl BufRead) -> Result<Vec<Entry>, &'static str> {
    let mut entries = Vec::new();
    let mut total = 0;
    while !input
        .fill_buf()
        .map_err(|_| "could not read membership log")?
        .is_empty()
    {
        let mut header = [0; 4];
        input
            .read_exact(&mut header)
            .map_err(|_| "incomplete record length")?;
        let len = u32::from_be_bytes(header) as usize;
        if len == 0 || len > MAX_ENTRY || len > MAX_TOTAL - total || entries.len() == MAX_ENTRIES {
            return Err("membership log exceeds the record or size limit");
        }
        let mut bytes = vec![0; len];
        input
            .read_exact(&mut bytes)
            .map_err(|_| "incomplete membership entry")?;
        entries.push(Entry::from_bytes(&bytes).map_err(|_| "invalid membership entry")?);
        total += len;
    }
    Ok(entries)
}

fn run(args: &[String], mut out: impl Write) -> Result<(), Box<dyn std::error::Error>> {
    if matches!(args, [help] if help == "--help" || help == "-h") {
        writeln!(out, "{HELP}")?;
        return Ok(());
    }
    let [command, first, sequence, head, rest @ ..] = args else {
        return Err(HELP.into());
    };
    if command != "audit-membership" {
        return Err(HELP.into());
    }
    let filter = match rest {
        [] => None,
        [flag, kind] if flag == "--event" && EVENTS.contains(&kind.as_str()) => Some(kind.as_str()),
        _ => return Err(HELP.into()),
    };
    let invite = Invite {
        first: parse_hash(first)?,
        seq: sequence.parse()?,
        head: parse_hash(head)?,
    };
    let entries = read_entries(io::stdin().lock())?;
    Log::join(&invite, &entries)?;
    for entry in entries {
        let kind = event(&entry.op);
        if filter.is_some_and(|wanted| wanted != kind) {
            continue;
        }
        write!(out, "{}\t{kind}\t", entry.seq)?;
        for byte in entry.signer.0 {
            write!(out, "{byte:02x}")?;
        }
        writeln!(out)?;
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Result<Vec<_>, _> = std::env::args_os()
        .skip(1)
        .map(std::ffi::OsString::into_string)
        .collect();
    let result = args
        .map_err(|_| "expected ASCII command arguments".into())
        .and_then(|args| run(&args, io::stdout().lock()));
    if let Err(error) = result {
        let _ = writeln!(io::stderr().lock(), "{error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
