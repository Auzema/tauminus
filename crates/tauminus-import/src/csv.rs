// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A host list as CSV, with a header row naming the columns. The header
//! names other tools write are taken (Termius, mRemoteNG, Devolutions),
//! in any case and with any punctuation: `Hostname/IP`, `Host`,
//! `Address`; `Label`, `Name`; `Username`, `User`; `Port`; `Groups`,
//! `Folder`; `Protocol`, `Type`. The separator is whichever of `,`, `;`
//! and tab the header uses most. Fields follow RFC 4180: quoted with `"`,
//! a `""` inside one is a quote, and a quoted field may hold the
//! separator or a line break. A line may end in CR LF, LF, or CR alone,
//! as Excel's Macintosh CSV writes; blank lines before the header are
//! skipped.
//!
//! A group is a path, `/` or `\` between its levels. mRemoteNG names a
//! parent by its id instead (`Id`, `Parent`, `NodeType` columns): its
//! containers become folders and are not hosts.

use std::collections::{HashMap, HashSet};

use tauminus_app::ports::ConfigHost;

use crate::Session;

/// Most rows read: a host list has room for 10 000 hosts.
const MAX_ROWS: usize = 20_000;
/// Most fields read from a row; the rest are left out.
const MAX_FIELDS: usize = 256;

/// The host property read from a source column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CsvField {
    Name,
    Host,
    Port,
    User,
    Group,
    Protocol,
    Id,
    Parent,
    NodeType,
}

/// The column a header names, if Tauminus reads it.
fn column(header: &str) -> Option<CsvField> {
    let key: String = header
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    Some(match key.as_str() {
        "label" | "name" | "alias" | "title" => CsvField::Name,
        "hostnameip" | "hostname" | "host" | "address" | "ip" | "server" => CsvField::Host,
        "port" => CsvField::Port,
        "username" | "user" | "login" | "credentialusername" => CsvField::User,
        "groups" | "group" | "folder" | "path" => CsvField::Group,
        "protocol" | "type" | "connectiontype" => CsvField::Protocol,
        "id" => CsvField::Id,
        "parent" => CsvField::Parent,
        "nodetype" => CsvField::NodeType,
        _ => return None,
    })
}

/// The hosts in `text`. A row whose protocol is not SSH, or whose port is
/// not a number, comes back with its problem set. O(n).
#[must_use]
pub fn hosts(text: &str) -> Vec<ConfigHost> {
    let (header, _) = headers(text);
    mapped(text, &suggested(&header)).map_or_else(|_| Vec::new(), |mapped| mapped.hosts)
}

fn csv_records(text: &str) -> impl Iterator<Item = (Vec<String>, usize)> + '_ {
    let text = text
        .trim_start_matches('\u{feff}')
        .trim_start_matches(['\r', '\n']);
    records(text, header_separator(text))
}

/// Count separators outside quoted fields in the first logical record.
fn header_separator(text: &str) -> char {
    let (mut commas, mut semicolons, mut tabs) = (0usize, 0usize, 0usize);
    let mut quoted = false;
    let mut bytes = text.bytes().peekable();
    let mut start = true;
    while let Some(byte) = bytes.next() {
        match byte {
            b'"' if quoted && bytes.next_if_eq(&b'"').is_some() => continue,
            b'"' if quoted || start => quoted = !quoted,
            _ if quoted => continue,
            b'\r' | b'\n' => break,
            b',' => commas += 1,
            b';' => semicolons += 1,
            b'\t' => tabs += 1,
            _ => {}
        }
        start = matches!(byte, b',' | b';' | b'\t');
    }
    if commas >= semicolons && commas >= tabs {
        ','
    } else if semicolons >= tabs {
        ';'
    } else {
        '\t'
    }
}

/// The source headers and the count beyond the column limit.
#[must_use]
pub fn headers(text: &str) -> (Vec<String>, usize) {
    csv_records(text).next().unwrap_or_default()
}

/// Credential columns are skipped even when explicitly mapped by a client.
#[must_use]
pub fn sensitive(header: &str) -> bool {
    let key: String = header
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    [
        "password",
        "passwd",
        "passphrase",
        "passcode",
        "onetimecode",
        "pincode",
        "otpcode",
        "2facode",
        "mfacode",
        "secret",
        "token",
        "privatekey",
        "apikey",
        "credential",
    ]
    .iter()
    .any(|word| key.contains(word))
        && key != "credentialusername"
        || short_credential(&key)
        || header
            .split(|c: char| !c.is_ascii_alphabetic())
            .any(has_credential_word)
        || key.starts_with("otp")
        || key.starts_with("totp")
        || key.starts_with("hotp")
        || key.ends_with("pin")
        || key.ends_with("otp")
}

fn short_credential(word: &str) -> bool {
    ["pwd", "pin", "otp", "totp", "hotp"]
        .iter()
        .any(|name| word.eq_ignore_ascii_case(name))
}

/// ASCII words may be joined in camel case, including an acronym before a title-case word.
fn has_credential_word(part: &str) -> bool {
    let bytes = part.as_bytes();
    let pwd = |alias: &[u8]| alias.eq_ignore_ascii_case(b"pwd");
    let credential = |start: usize, end: usize| {
        let word = &part[start..end];
        // A mixed-case PWD alias can contain a case boundary of its own.
        bytes[start..].get(..3).is_some_and(pwd)
            || word.as_bytes().windows(3).any(pwd)
            || short_credential(word)
    };
    let mut start = 0;
    for at in 1..bytes.len() {
        if bytes[at].is_ascii_uppercase()
            && (bytes[at - 1].is_ascii_lowercase()
                || bytes.get(at + 1).is_some_and(u8::is_ascii_lowercase))
        {
            if credential(start, at) {
                return true;
            }
            start = at;
        }
    }
    credential(start, bytes.len())
}

/// The first source column matching each conventional name.
#[must_use]
pub fn suggested(header: &[String]) -> Vec<Option<CsvField>> {
    let mut used = HashSet::new();
    header
        .iter()
        .map(|name| column(name).filter(|field| used.insert(*field)))
        .collect()
}

/// The sessions produced by the mapping and records beyond the row limit.
#[derive(Debug)]
pub struct Mapped {
    pub hosts: Vec<ConfigHost>,
    /// One-based source record after the header for each host, including blank and container records in the numbering.
    pub source_items: Vec<usize>,
    pub omitted_rows: usize,
    /// Columns beyond the declared or supported header width.
    pub omitted_columns: usize,
}

/// Reads the selected source columns. A destination may occur only once.
pub fn mapped(text: &str, fields: &[Option<CsvField>]) -> Result<Mapped, &'static str> {
    let mut rows = csv_records(text);
    let (header, mut omitted_columns) = rows.next().unwrap_or_default();
    if fields.len() != header.len() {
        return Err("the mapping does not match the CSV header");
    }
    let mut index = HashMap::new();
    for (at, (name, field)) in header.iter().zip(fields).enumerate() {
        if let Some(field) = field {
            if sensitive(name) {
                return Err("credential columns cannot be mapped");
            }
            if index.insert(*field, at).is_some() {
                return Err("each host field must have one source column");
            }
        }
    }
    let mut sessions = Vec::new();
    let mut source_items = Vec::new();
    // mRemoteNG: containers by id, with their parent.
    let mut containers = HashMap::new();
    for (at, (row, extra)) in rows.by_ref().take(MAX_ROWS).enumerate() {
        omitted_columns = omitted_columns.max((row.len() + extra).saturating_sub(header.len()));
        let field = |want: CsvField| {
            index
                .get(&want)
                .and_then(|&i| row.get(i))
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        if field(CsvField::NodeType).is_some_and(|t| t.eq_ignore_ascii_case("container")) {
            if let Some(id) = field(CsvField::Id) {
                let original = field(CsvField::Name).unwrap_or_default();
                let name = crate::name(&original);
                containers.insert(
                    id,
                    Container {
                        shortened: name != original,
                        name,
                        parent: field(CsvField::Parent).unwrap_or_default(),
                    },
                );
            }
            continue;
        }
        if row.iter().all(|f| f.trim().is_empty()) {
            continue;
        }
        let host = field(CsvField::Host).unwrap_or_default();
        let mut session = Session {
            name: field(CsvField::Name).unwrap_or_else(|| host.clone()),
            host,
            user: field(CsvField::User),
            ..Session::default()
        };
        match crate::port(&field(CsvField::Port).unwrap_or_default()) {
            Ok(port) => session.port = port,
            Err(problem) => session.problem = Some(problem),
        }
        if let Some(protocol) = field(CsvField::Protocol)
            && !is_ssh(&protocol)
        {
            session.problem = Some(format!("a {protocol} session, not SSH"));
        }
        let group = field(CsvField::Group);
        let parent = field(CsvField::Parent);
        sessions.push((session, group, parent));
        source_items.push(at + 1);
    }
    let hosts = sessions
        .into_iter()
        .map(|(mut session, group, parent)| {
            let (requested, shortened) = match parent {
                Some(parent) => folder_of(&containers, &parent, group.as_deref()),
                None => (explicit_folder(group.as_deref().unwrap_or_default()), false),
            };
            session.folder = requested;
            let mut host = session.into_config();
            host.folder_truncated |= shortened;
            host
        })
        .collect();
    Ok(Mapped {
        hosts,
        source_items,
        omitted_rows: rows.count(),
        omitted_columns,
    })
}

fn is_ssh(protocol: &str) -> bool {
    let p = protocol.to_ascii_lowercase();
    matches!(p.as_str(), "ssh" | "ssh2" | "sftp" | "ssh shell") || p.starts_with("ssh ")
}

struct Container {
    name: String,
    parent: String,
    shortened: bool,
}

fn explicit_folder(group: &str) -> Vec<String> {
    group
        .split(['/', '\\'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .take(crate::MAX_FOLDERS + 1)
        .map(str::to_owned)
        .collect()
}

/// The container names from the root down to `id`, the innermost
/// [`crate::MAX_FOLDERS`] of them: a deeper chain, or a loop, stops there.
/// O(d) for d ≤ 15.
fn folder_of(
    containers: &HashMap<String, Container>,
    id: &str,
    fallback: Option<&str>,
) -> (Vec<String>, bool) {
    let mut path = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    let mut at = id;
    let mut shortened = false;
    while !at.is_empty() {
        let Some(container) = containers.get(at) else {
            if let Some(folder) = fallback {
                return (explicit_folder(folder), false);
            }
            shortened = true;
            break;
        };
        if path.len() >= crate::MAX_FOLDERS || seen.contains(&at) {
            shortened = true;
            break;
        }
        seen.push(at);
        shortened |= container.shortened;
        path.push(container.name.clone());
        at = &container.parent;
    }
    path.reverse();
    (path, shortened)
}

/// RFC 4180 records. O(n).
fn records(text: &str, separator: char) -> impl Iterator<Item = (Vec<String>, usize)> + '_ {
    let mut chars = text.chars().peekable();
    std::iter::from_fn(move || {
        chars.peek()?;
        let mut record = Vec::new();
        let mut total = 1;
        let mut field = String::new();
        let mut quoted = false;
        loop {
            match chars.next() {
                Some('"') if quoted => {
                    if chars.peek() == Some(&'"') {
                        chars.next();
                        field.push('"');
                    } else {
                        quoted = false;
                    }
                }
                // Inside quotes, a separator or line break is text.
                Some(c) if quoted => field.push(c),
                None | Some('\n') => break,
                Some('\r') => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    break;
                }
                Some('"') if field.is_empty() => quoted = true,
                Some(c) if c == separator => {
                    total += 1;
                    let done = std::mem::take(&mut field);
                    if record.len() < MAX_FIELDS {
                        record.push(done);
                    }
                }
                Some(c) => field.push(c),
            }
        }
        if record.len() < MAX_FIELDS {
            record.push(field);
        }
        let omitted = total - record.len();
        Some((record, omitted))
    })
}

#[cfg(test)]
mod tests;
