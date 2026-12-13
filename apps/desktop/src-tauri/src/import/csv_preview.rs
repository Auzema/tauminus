// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Picked files stay in this process. CSV mappings and SSH client sessions
//! share one selection and one inventory-checked save.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_app::ports::ConfigHost;
use tauminus_app::vault::{IdentitySummary, Vault};
use tauminus_app::{ConfigState, FileImportRow, HostBook, HostBookError};
use tauminus_import::csv;
use tauri::State;
use tokio::sync::Mutex;
use tokio::time::{Instant, timeout_at};

use super::{IMPORT_LIMIT, ImportKind, MAX_FILE, blocking, decode, pick, read_capped, timed_out};
use crate::files::Home;
use crate::hosts::{Hosts, ImportResult, import_result, is_bidi_control, listed};
use crate::ipc::{CommandError, ErrorCode};
use crate::zmodem::Choosing;

/// CSV field names exposed by desktop IPC.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum CsvField {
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

impl From<CsvField> for csv::CsvField {
    fn from(value: CsvField) -> Self {
        match value {
            CsvField::Name => Self::Name,
            CsvField::Host => Self::Host,
            CsvField::Port => Self::Port,
            CsvField::User => Self::User,
            CsvField::Group => Self::Group,
            CsvField::Protocol => Self::Protocol,
            CsvField::Id => Self::Id,
            CsvField::Parent => Self::Parent,
            CsvField::NodeType => Self::NodeType,
        }
    }
}

impl From<csv::CsvField> for CsvField {
    fn from(value: csv::CsvField) -> Self {
        match value {
            csv::CsvField::Name => Self::Name,
            csv::CsvField::Host => Self::Host,
            csv::CsvField::Port => Self::Port,
            csv::CsvField::User => Self::User,
            csv::CsvField::Group => Self::Group,
            csv::CsvField::Protocol => Self::Protocol,
            csv::CsvField::Id => Self::Id,
            csv::CsvField::Parent => Self::Parent,
            csv::CsvField::NodeType => Self::NodeType,
        }
    }
}

const GROUP: &str = "CSV import";

#[derive(Default)]
pub(crate) struct CsvImport(Mutex<Session>);

#[derive(Default)]
struct Session {
    version: u32,
    pending: Option<Pending>,
}

pub(super) enum Source {
    Csv(Arc<str>),
    MobaXterm,
    PuttyExport,
    SecureCrt { unvisited_folders: usize },
    Putty,
}

impl Source {
    fn group(&self) -> &'static str {
        match self {
            Self::Csv(_) => GROUP,
            Self::MobaXterm => "MobaXterm",
            Self::Putty | Self::PuttyExport => "PuTTY",
            Self::SecureCrt { .. } => "SecureCRT",
        }
    }

    fn depth_warning(&self) -> Option<String> {
        match self {
            Self::SecureCrt { unvisited_folders } if *unvisited_folders > 0 => Some(format!(
                "Folders skipped at the {}-level depth limit: {unvisited_folders}",
                super::MAX_DEPTH
            )),
            _ => None,
        }
    }
}

struct Pending {
    source: Source,
    entries: Vec<(ConfigHost, FileImportRow)>,
    rows: Vec<CsvRow>,
    omitted_rows: usize,
    ignored: Vec<String>,
    omitted_columns: usize,
}

#[derive(Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CsvColumn {
    name: String,
    field: Option<CsvField>,
    locked: bool,
}

#[derive(Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts the preview shows about one row, not a state machine"
)]
pub(crate) struct CsvRow {
    source_item: u32,
    name: String,
    address: String,
    user: Option<String>,
    identity: Option<String>,
    port: u16,
    jumps: Vec<String>,
    transport: Option<String>,
    group: Vec<String>,
    folder_available: bool,
    folder_shortened: bool,
    key_omitted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    jump_route: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    key_reference: Option<u32>,
    proxy_password_omitted: bool,
    problem: Option<String>,
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CsvPreview {
    #[serde(rename = "previewId")]
    token: u32,
    columns: Vec<CsvColumn>,
    rows: Vec<CsvRow>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    changed_identities: BTreeSet<String>,
    omitted_rows: u32,
    omitted_columns: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    depth_warning: Option<String>,
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CsvImported {
    folder_change_count: u32,
    folder_changes: Vec<String>,
    result: ImportResult,
    ignored_fields: Vec<String>,
    omitted_columns: u32,
    omitted_rows: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    depth_warning: Option<String>,
}

fn invalid(message: &str) -> CommandError {
    CommandError::new(ErrorCode::InvalidArgument, message)
}

fn gone() -> CommandError {
    CommandError::new(
        ErrorCode::NotFound,
        "this import preview has changed; choose the file again",
    )
}

fn size(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn shown(s: &str) -> String {
    let mut chars = s
        .chars()
        .filter(|&c| !c.is_control() && !is_bidi_control(c));
    let mut result: String = chars.by_ref().take(255).collect();
    if chars.next().is_some() {
        result.push('…');
    }
    result
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn csv_preview<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    hosts: State<'_, Hosts>,
    choosing: State<'_, Choosing>,
    vault: State<'_, Arc<Vault>>,
    import: State<'_, CsvImport>,
) -> Result<Option<CsvPreview>, CommandError> {
    let Some(path) = pick(app, &choosing, ImportKind::Csv).await? else {
        return Ok(None);
    };
    let deadline = Instant::now() + IMPORT_LIMIT;
    timeout_at(deadline, async {
        let mut session = import.0.lock().await;
        session.pending = None;
        let source =
            blocking(move || read_capped(&path, MAX_FILE).map(|bytes| decode(&bytes))).await??;
        prepare(
            &mut session,
            hosts.book()?,
            source.into(),
            None,
            Some(&vault),
        )
        .await
        .map(Some)
    })
    .await
    .map_err(|_| timed_out())?
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn csv_remap(
    hosts: State<'_, Hosts>,
    vault: State<'_, Arc<Vault>>,
    import: State<'_, CsvImport>,
    token: u32,
    fields: Vec<Option<CsvField>>,
) -> Result<CsvPreview, CommandError> {
    timeout_at(Instant::now() + IMPORT_LIMIT, async {
        let mut session = import.0.lock().await;
        let Source::Csv(source) = &session.current(token)?.source else {
            return Err(invalid("only CSV columns can be remapped"));
        };
        let source = Arc::clone(source);
        prepare(
            &mut session,
            hosts.book()?,
            source,
            Some(fields),
            Some(&vault),
        )
        .await
    })
    .await
    .map_err(|_| timed_out())?
}

impl CsvImport {
    /// Vault metadata is served by `identities_list`, separately from the picked file.
    pub(crate) async fn identities(
        &self,
        token: u32,
        vault: &Vault,
    ) -> Result<Vec<IdentitySummary>, CommandError> {
        // Discard and remap can invalidate this token while the vault is busy.
        self.0.lock().await.current(token)?;
        let listed = vault.identities().await;
        let session = self.0.lock().await;
        let pending = session.current(token)?;
        let mut identities = listed?;
        // Read first, then check the same watches used by the selected-row save.
        let reviewed: HashSet<_> = pending
            .entries
            .iter()
            .filter(|(_, row)| !row.identity_changed())
            .filter_map(|(_, row)| {
                row.identity
                    .as_ref()
                    .map(tauminus_domain::IdentityId::as_str)
            })
            .collect();
        identities.retain(|identity| reviewed.contains(identity.id.as_str()));
        Ok(identities)
    }
}

impl Session {
    fn discard(&mut self, token: u32) {
        if self.version == token {
            self.pending = None;
        }
    }

    fn current(&self, token: u32) -> Result<&Pending, CommandError> {
        self.pending
            .as_ref()
            .filter(|_| self.version == token)
            .ok_or_else(gone)
    }
}

async fn prepare(
    session: &mut Session,
    book: &HostBook,
    source: Arc<str>,
    fields: Option<Vec<Option<CsvField>>>,
    vault: Option<&Vault>,
) -> Result<CsvPreview, CommandError> {
    let text = Arc::clone(&source);
    let (columns, parsed) = blocking(move || {
        let (header, _) = csv::headers(&text);
        let fields = fields.map_or_else(
            || csv::suggested(&header),
            |mapped| mapped.into_iter().map(|f| f.map(Into::into)).collect(),
        );
        let parsed = csv::mapped(&text, &fields).map_err(invalid)?;
        let columns: Vec<_> = header
            .iter()
            .zip(fields)
            .enumerate()
            .map(|(i, (name, field))| {
                let name_shown = shown(name);
                CsvColumn {
                    name: if name_shown.trim().is_empty() {
                        format!("Column {}", i + 1)
                    } else {
                        name_shown
                    },
                    field: field.map(Into::into),
                    locked: csv::sensitive(name),
                }
            })
            .collect();
        Ok::<_, CommandError>((columns, parsed))
    })
    .await??;
    preview_rows(session, book, Source::Csv(source), columns, parsed, vault).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn moba_preview<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    hosts: State<'_, Hosts>,
    choosing: State<'_, Choosing>,
    home: State<'_, Home>,
    vault: State<'_, Arc<Vault>>,
    import: State<'_, CsvImport>,
) -> Result<Option<CsvPreview>, CommandError> {
    sessions_preview(
        app,
        hosts,
        choosing,
        home,
        vault,
        import,
        ImportKind::MobaXterm,
    )
    .await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn sessions_preview<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    hosts: State<'_, Hosts>,
    choosing: State<'_, Choosing>,
    home: State<'_, Home>,
    vault: State<'_, Arc<Vault>>,
    import: State<'_, CsvImport>,
    kind: ImportKind,
) -> Result<Option<CsvPreview>, CommandError> {
    if !matches!(
        kind,
        ImportKind::MobaXterm | ImportKind::PuttyExport | ImportKind::SecureCrt
    ) {
        return Err(invalid("choose a supported session file or folder"));
    }
    let Some(path) = pick(app, &choosing, kind).await? else {
        return Ok(None);
    };
    let home = home.0.clone().unwrap_or_default();
    fixed_preview(&import, hosts.book()?, Some(&vault), move || {
        session_rows(kind, &path, &home)
    })
    .await
    .map(Some)
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn putty_preview(
    hosts: State<'_, Hosts>,
    home: State<'_, Home>,
    vault: State<'_, Arc<Vault>>,
    import: State<'_, CsvImport>,
) -> Result<CsvPreview, CommandError> {
    let home = home.0.clone().unwrap_or_default();
    fixed_preview(&import, hosts.book()?, Some(&vault), move || {
        super::putty_here(&home).map(|sessions| (Source::Putty, mapped_sessions(sessions)))
    })
    .await
}

async fn fixed_preview(
    import: &CsvImport,
    book: &HostBook,
    vault: Option<&Vault>,
    read: impl FnOnce() -> Result<(Source, csv::Mapped), CommandError> + Send + 'static,
) -> Result<CsvPreview, CommandError> {
    timeout_at(Instant::now() + IMPORT_LIMIT, async {
        let mut session = import.0.lock().await;
        session.pending = None;
        let (source, parsed) = blocking(read).await??;
        preview_rows(&mut session, book, source, vec![], parsed, vault).await
    })
    .await
    .map_err(|_| timed_out())?
}

pub(super) fn session_rows(
    kind: ImportKind,
    path: &Path,
    home: &Path,
) -> Result<(Source, csv::Mapped), CommandError> {
    let (source, hosts, omitted_rows) = match kind {
        ImportKind::MobaXterm => return Ok((Source::MobaXterm, moba_rows(path, home)?)),
        ImportKind::PuttyExport => {
            let bytes = read_capped(path, super::MAX_TREE)?;
            let (hosts, omitted_rows) =
                tauminus_import::putty::registry_export_with_omissions(&decode(&bytes));
            (Source::PuttyExport, hosts, omitted_rows)
        }
        ImportKind::SecureCrt => {
            let tree = super::session_tree(path)?;
            (
                Source::SecureCrt {
                    unvisited_folders: tree.unvisited_folders,
                },
                tauminus_import::securecrt::sessions(tree.files, &tree.config),
                tree.omitted_files,
            )
        }
        _ => return Err(invalid("choose a supported session file or folder")),
    };
    Ok((source, mapped_sessions((hosts, omitted_rows))))
}

fn moba_rows(path: &Path, home: &Path) -> Result<csv::Mapped, CommandError> {
    let bytes = read_capped(path, MAX_FILE)?;
    Ok(mapped_sessions(
        tauminus_import::mobaxterm::bookmarks_with_omissions(&decode(&bytes), home),
    ))
}

fn mapped_sessions((hosts, omitted_rows): (Vec<ConfigHost>, usize)) -> csv::Mapped {
    csv::Mapped {
        source_items: (1..=hosts.len()).collect(),
        hosts,
        omitted_rows,
        omitted_columns: 0,
    }
}

fn display_user(row: &FileImportRow, local_user: Option<&str>) -> Option<String> {
    row.user
        .as_ref()
        .map(tauminus_domain::UserName::as_str)
        .or(local_user.filter(|_| row.identity.is_none()))
        .map(shown)
}

async fn preview_rows(
    session: &mut Session,
    book: &HostBook,
    source: Source,
    columns: Vec<CsvColumn>,
    parsed: csv::Mapped,
    vault: Option<&Vault>,
) -> Result<CsvPreview, CommandError> {
    let omitted_columns = parsed.omitted_columns;
    let omitted_rows = parsed.omitted_rows;
    let mut states = book.file_import_rows(source.group(), &parsed.hosts).await?;
    for row in &mut states {
        if let Some(vault) = vault {
            row.watch_identity(vault);
        }
        if matches!(source, Source::Putty) {
            row.require_reviewed_path();
        }
    }
    let local_user = crate::ssh::local_user().ok();
    // Number distinct key references within the preview without opening files
    // or disclosing local paths to distinguish candidate sessions.
    let mut keys = HashMap::new();
    let rows: Vec<_> = parsed
        .hosts
        .iter()
        .zip(&states)
        .zip(parsed.source_items)
        .map(|((entry, state), source_item)| CsvRow {
            source_item: size(source_item),
            name: shown(&entry.alias),
            address: shown(&entry.hostname),
            user: if entry.hostname.is_empty() {
                None
            } else {
                display_user(state, local_user.as_deref())
            },
            port: state.port,
            jumps: state.jumps().iter().map(ToString::to_string).collect(),
            transport: state.transport_label(),
            identity: state.identity.as_ref().map(|id| id.as_str().to_owned()),
            folder_available: state.folder_available,
            folder_shortened: entry.folder_truncated,
            key_omitted: entry.key_omitted,
            jump_route: entry
                .proxy_jump
                .clone()
                .filter(|_| state.state == ConfigState::New),
            key_reference: entry.identity_files.first().map(|path| {
                let next = size(keys.len() + 1);
                *keys.entry(path).or_insert(next)
            }),
            proxy_password_omitted: entry.proxy_password_omitted,
            group: entry.folder.iter().map(|s| shown(s.trim())).collect(),
            problem: match &state.state {
                ConfigState::New => None,
                ConfigState::Added(_) => Some("already saved".into()),
                ConfigState::Problem(reason) => Some(shown(reason)),
            },
        })
        .collect();
    let ignored = columns
        .iter()
        .filter(|c| c.field.is_none())
        .map(|c| c.name.clone())
        .collect();
    // Capture the new watches before checking which selections from the old mapping expired.
    let changed_identities = session
        .pending
        .iter()
        .flat_map(|p| &p.entries)
        .filter(|(_, row)| row.identity_changed())
        .filter_map(|(_, row)| row.identity.as_ref().map(|id| id.as_str().to_owned()))
        .collect();
    session.version = session
        .version
        .checked_add(1)
        .ok_or_else(|| invalid("file preview limit reached"))?;
    let depth_warning = source.depth_warning();
    session.pending = Some(Pending {
        source,
        entries: parsed.hosts.into_iter().zip(states).collect(),
        rows: rows.clone(),
        omitted_rows,
        ignored,
        omitted_columns,
    });
    Ok(CsvPreview {
        token: session.version,
        columns,
        rows,
        changed_identities,
        omitted_rows: size(omitted_rows),
        omitted_columns: size(omitted_columns),
        depth_warning,
    })
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn csv_discard(
    import: State<'_, CsvImport>,
    token: u32,
) -> Result<(), CommandError> {
    import.0.lock().await.discard(token);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn csv_import_chosen(
    hosts: State<'_, Hosts>,
    import: State<'_, CsvImport>,
    token: u32,
    chosen: Vec<u32>,
) -> Result<CsvImported, CommandError> {
    apply(&import, hosts.book()?, token, chosen).await
}

#[expect(
    clippy::too_many_lines,
    reason = "one import under the preview lock: check the choice, recheck the rows, save, report"
)]
async fn apply(
    import: &CsvImport,
    book: &HostBook,
    token: u32,
    chosen: Vec<u32>,
) -> Result<CsvImported, CommandError> {
    let deadline = Instant::now() + IMPORT_LIMIT;
    let mut session = timeout_at(deadline, import.0.lock())
        .await
        .map_err(|_| timed_out())?;
    let pending = session.current(token)?;
    if chosen.is_empty() || chosen.len() > pending.rows.len() {
        return Err(invalid("choose hosts from the preview"));
    }
    let mut indices = HashSet::new();
    let mut names = HashSet::new();
    for at in chosen {
        let at = at as usize;
        let Some(row) = pending.rows.get(at) else {
            return Err(invalid("no such row in the preview"));
        };
        if row.problem.is_some() || !indices.insert(at) || !names.insert(&row.name) {
            return Err(invalid("choose one available row per host name"));
        }
    }
    let mut picked = Vec::new();
    let mut selected_rows = HashMap::new();
    let mut skipped = Vec::new();
    for (at, ((entry, expected), row)) in pending.entries.iter().zip(&pending.rows).enumerate() {
        if indices.contains(&at) {
            selected_rows.insert(entry.alias.as_str(), row);
            picked.push((entry.clone(), expected.clone()));
        } else {
            let reason = row
                .problem
                .as_deref()
                .unwrap_or(if names.contains(&row.name) {
                    "duplicate name"
                } else {
                    "not selected"
                });
            skipped.push((
                row.name.clone(),
                format!("item {}: {reason}", row.source_item),
            ));
        }
    }
    let group = pending.source.group();
    let checked_version = if matches!(pending.source, Source::Csv(_)) {
        None
    } else {
        let (live, version) = timeout_at(
            deadline,
            book.versioned_file_import_rows(group, picked.iter().map(|(entry, _)| entry)),
        )
        .await
        .map_err(|_| timed_out())??;
        for ((entry, expected), current) in picked.iter_mut().zip(live) {
            if expected.reviewed_path_changed(&current) {
                return Err(invalid(
                    "the SSH jump route changed since preview; review the selected hosts again",
                ));
            }
            if current.state != ConfigState::New {
                continue;
            }
            if current.identity != expected.identity || expected.identity_changed() {
                entry.problem =
                    Some("SSH identity changed since preview; review this row again".into());
            } else if current.port != expected.port || current.user != expected.user {
                entry.problem =
                    Some("SSH user or port changed since preview; review this row again".into());
            }
        }
        Some(version)
    };
    let (mut report, inventory) = book
        .import_file_rows_by(group, picked, checked_version, deadline)
        .await
        .map_err(|error| match error {
            HostBookError::TimedOut => timed_out(),
            other => other.into(),
        })?;
    for (alias, reason) in &mut report.skipped {
        if let Some(row) = selected_rows.get(alias.as_str()) {
            *reason = format!("item {}: {reason}", row.source_item);
        }
    }
    report.skipped.extend(skipped);
    let mut folder_changes = Vec::new();
    let mut folder_change_count = 0;
    let mut ignored_fields = pending.ignored.clone();
    let mut unlisted_keys = 0;
    let mut unlisted_proxy_passwords = 0;
    let remaining_details = crate::hosts::MAX_SKIPPED.saturating_sub(report.skipped.len());
    for id in &report.added {
        let Some(host) = inventory.host(id) else {
            continue;
        };
        let Some(row) = selected_rows.get(host.label.as_str()) else {
            continue;
        };
        for (omitted, field, unlisted) in [
            (row.key_omitted, "private key", &mut unlisted_keys),
            (
                row.proxy_password_omitted,
                "ProxyPassword",
                &mut unlisted_proxy_passwords,
            ),
        ] {
            if !omitted {
                continue;
            }
            if ignored_fields.len() < crate::hosts::MAX_SKIPPED {
                ignored_fields.push(format!(
                    "{field} for item {} ({})",
                    row.source_item, row.name
                ));
            } else {
                *unlisted += 1;
            }
        }
        let mut saved = Vec::new();
        let mut parent = host.group.as_ref().and_then(|id| inventory.group(id));
        while let Some(group) = parent {
            if group.parent.is_none() {
                break;
            }
            saved.push(group.name.as_str());
            parent = group.parent.as_ref().and_then(|id| inventory.group(id));
        }
        saved.reverse();
        if row.folder_shortened || row.group != saved {
            folder_change_count += 1;
            if folder_changes.len() < remaining_details {
                let actual = std::iter::once(group)
                    .chain(saved)
                    .collect::<Vec<_>>()
                    .join("/");
                let actual = match pending.source {
                    Source::Csv(_) => actual,
                    _ => shown(&actual),
                };
                let requested = if row.folder_shortened {
                    "source folder shortened".to_owned()
                } else {
                    format!("requested {group}/{}", row.group.join("/"))
                };
                folder_changes.push(format!(
                    "item {} ({}): {requested}, saved in {actual}",
                    row.source_item, row.name
                ));
            }
        }
    }
    if unlisted_keys > 0 {
        ignored_fields.push(format!("private keys for {unlisted_keys} more items"));
    }
    if unlisted_proxy_passwords > 0 {
        ignored_fields.push(format!(
            "ProxyPassword for {unlisted_proxy_passwords} more items"
        ));
    }
    let result = CsvImported {
        folder_change_count,
        folder_changes,
        result: import_result(report, listed(book)),
        ignored_fields,
        omitted_columns: size(pending.omitted_columns),
        omitted_rows: size(pending.omitted_rows),
        depth_warning: pending.source.depth_warning(),
    };
    session.pending = None;
    Ok(result)
}

#[cfg(test)]
mod tests {
    mod identity;
    mod putty;

    use super::*;
    use crate::import::tests::{book_in, scratch};

    use tauminus_domain::{
        Group, GroupId, HostId, IdentityId, Label, MAX_GROUPS, Settings, UserName,
    };
    use tauminus_import::Parsed;

    fn group(id: &str, name: &str, parent: Option<&str>, port: Option<u16>) -> Group {
        Group {
            id: GroupId::parse(id).unwrap(),
            name: Label::parse(name).unwrap(),
            parent: parent.map(|id| GroupId::parse(id).unwrap()),
            settings: Settings {
                port,
                ..Settings::default()
            },
        }
    }

    #[tokio::test]
    async fn rows_after_ten_thousand_can_be_chosen_and_skip_details_stay_bounded() {
        let dir = scratch("csv-many");
        let book = book_in(&dir).await;
        let import = CsvImport::default();
        let source: Arc<str> = format!(
            "Name,Host\n{}db,db.example\n",
            "web,web.example\n".repeat(10_000)
        )
        .into();
        let preview = {
            let mut session = import.0.lock().await;
            prepare(&mut session, &book, source, None, None)
                .await
                .unwrap()
        };
        assert_eq!(preview.rows.len(), 10_001);
        assert_eq!(preview.rows[10_000].name, "db");
        assert_eq!(preview.omitted_rows, 0);
        let done = apply(&import, &book, preview.token, vec![0, 10_000])
            .await
            .unwrap();
        assert_eq!(done.result.added, 2);
        assert_eq!(done.result.skipped_count, 9_999);
        assert_eq!(done.result.skipped.len(), 50);
        assert!(
            book_in(&dir)
                .await
                .snapshot()
                .await
                .hosts()
                .any(|h| h.label.as_str() == "db")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn remapping_the_folder_previews_the_inherited_login_actually_saved() {
        let dir = scratch("csv-inherit");
        let book = book_in(&dir).await;
        book.edit(|inv| {
            inv.put_group(group("csv", "CSV import", None, None))?;
            let mut blue = group("blue", "Blue", Some("csv"), Some(2201));
            blue.settings.identity = Some(IdentityId::parse("blue-key").unwrap());
            inv.put_group(blue)?;
            let mut green = group("green", "Green", Some("csv"), Some(2202));
            green.settings.user = Some(UserName::parse("greenuser").unwrap());
            green.settings.identity = Some(IdentityId::parse("green-key").unwrap());
            inv.put_group(green)?;
            inv.put_group(group("zgreen", "Green", Some("csv"), Some(2299)))
        })
        .await
        .unwrap();
        let import = CsvImport::default();
        let source: Arc<str> =
            "Name,Host,Folder,Other,Port\nweb,web.example,Blue,Green,22\n".into();
        let (first, second) = {
            let mut session = import.0.lock().await;
            let first = prepare(&mut session, &book, Arc::clone(&source), None, None)
                .await
                .unwrap();
            let fields = vec![
                Some(CsvField::Name),
                Some(CsvField::Host),
                None,
                Some(CsvField::Group),
                Some(CsvField::Port),
            ];
            let second = prepare(&mut session, &book, source, Some(fields), None)
                .await
                .unwrap();
            (first, second)
        };
        assert_eq!(first.rows[0].port, 2201);
        assert_eq!(first.rows[0].identity.as_deref(), Some("blue-key"));
        assert_eq!(second.rows[0].port, 2202);
        assert_eq!(second.rows[0].identity.as_deref(), Some("green-key"));
        assert_eq!(second.rows[0].user.as_deref(), Some("greenuser"));
        assert!(apply(&import, &book, first.token, vec![0]).await.is_err());
        let done = apply(&import, &book, second.token, vec![0]).await.unwrap();
        assert_eq!(done.result.added, 1);
        let inv = book_in(&dir).await.snapshot().await;
        let host = inv.hosts().next().unwrap();
        assert_eq!(
            inv.identity(&host.id).unwrap().unwrap().as_str(),
            "green-key"
        );
        let endpoint = inv
            .resolve_route(&host.id, &UserName::parse("local").unwrap())
            .unwrap()
            .destination;
        assert_eq!(endpoint.port, second.rows[0].port);
        assert_eq!(endpoint.user.as_str(), "greenuser");
        assert_eq!(done.folder_change_count, 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_saved_host_with_an_omitted_folder_reports_the_actual_group() {
        let dir = scratch("csv-full-groups");
        let book = book_in(&dir).await;
        book.edit(|inv| {
            inv.put_group(group("csv", "CSV import", None, None))?;
            for i in 1..MAX_GROUPS {
                let name = format!("g{i}");
                inv.put_group(group(&name, "sibling", None, None))?;
            }
            Ok(())
        })
        .await
        .unwrap();
        let import = CsvImport::default();
        let preview = {
            let mut session = import.0.lock().await;
            prepare(
                &mut session,
                &book,
                "Name,Host,Folder\nweb,web.example,Missing\n".into(),
                None,
                None,
            )
            .await
            .unwrap()
        };
        assert!(!preview.rows[0].folder_available);
        let done = apply(&import, &book, preview.token, vec![0]).await.unwrap();
        assert_eq!(done.result.added, 1);
        assert_eq!(done.result.skipped_count, 0);
        assert_eq!(done.folder_change_count, 1);
        assert_eq!(
            done.folder_changes,
            ["item 1 (web): requested CSV import/Missing, saved in CSV import"]
        );
        let inv = book_in(&dir).await.snapshot().await;
        assert_eq!(
            inv.hosts().next().unwrap().group.as_ref().unwrap().as_str(),
            "csv"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn changed_inherited_login_requires_a_new_selection_after_a_conflict() {
        let dir = scratch("csv-login-conflict");
        let book = book_in(&dir).await;
        book.edit(|inv| inv.put_group(group("csv", GROUP, None, Some(2201))))
            .await
            .unwrap();
        let source: Arc<str> = "Name,Host\nweb,web.example\n".into();
        let import = CsvImport::default();
        let preview = prepare(
            &mut *import.0.lock().await,
            &book,
            Arc::clone(&source),
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(preview.rows[0].port, 2201);
        let other = book_in(&dir).await;
        other
            .edit(|inv| {
                let mut root = group("csv", GROUP, None, Some(2202));
                root.settings.user = Some(UserName::parse("newuser").unwrap());
                inv.put_group(root)
            })
            .await
            .unwrap();
        assert!(apply(&import, &book, preview.token, vec![0]).await.is_err());
        assert!(apply(&import, &book, preview.token, vec![0]).await.is_err());
        assert_eq!(book_in(&dir).await.snapshot().await.hosts().count(), 0);
        let fresh = prepare(&mut *import.0.lock().await, &book, source, None, None)
            .await
            .unwrap();
        assert_eq!(fresh.rows[0].port, 2202);
        assert_eq!(fresh.rows[0].user.as_deref(), Some("newuser"));
        assert!(apply(&import, &book, preview.token, vec![0]).await.is_err());
        assert_eq!(
            apply(&import, &book, fresh.token, vec![0])
                .await
                .unwrap()
                .result
                .added,
            1
        );
        let inventory = book_in(&dir).await.snapshot().await;
        let host = inventory.hosts().next().unwrap();
        assert_eq!(
            inventory.login_for(host),
            (Some(UserName::parse("newuser").unwrap()), 2202)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn shortened_csv_path_reports_the_persisted_folder() {
        let dir = scratch("csv-short-path");
        let book = book_in(&dir).await;
        let names: Vec<_> = ["a", "b", "c", "d", "e"].map(|s| s.repeat(110)).into();
        let source = format!("Name,Host,Folder\nweb,web.example,{}\n", names.join("/"));
        let import = CsvImport::default();
        let preview = prepare(
            &mut *import.0.lock().await,
            &book,
            source.into(),
            None,
            None,
        )
        .await
        .unwrap();
        assert!(preview.rows[0].folder_shortened);
        assert_eq!(preview.rows[0].group, names[..4]);
        let done = apply(&import, &book, preview.token, vec![0]).await.unwrap();
        assert_eq!(done.result.added, 1);
        assert_eq!(done.folder_change_count, 1);
        let actual = format!("{GROUP}/{}", names[..4].join("/"));
        assert!(done.folder_changes[0].ends_with(&format!("saved in {actual}")));
        let inv = book_in(&dir).await.snapshot().await;
        let mut id = inv.hosts().next().unwrap().group.as_ref();
        let mut path = Vec::new();
        while let Some(group) = id.and_then(|id| inv.group(id)) {
            path.push(group.name.as_str());
            id = group.parent.as_ref();
        }
        path.reverse();
        assert_eq!(path.join("/"), actual);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn csv_matches_a_normalized_parent_and_uses_folder_for_a_missing_parent() {
        let dir = scratch("csv-parent-fallback");
        let book = book_in(&dir).await;
        // The source label is cut immediately after a space. Saved group labels trim it.
        let label = "b".repeat(127);
        book.edit(|inv| {
            inv.put_group(group("csv", GROUP, None, None))?;
            for (id, name, port) in [("blue", label.as_str(), 2201), ("green", "Green", 2202)] {
                let mut child = group(id, name, Some("csv"), Some(port));
                child.settings.user = Some(UserName::parse(id).unwrap());
                inv.put_group(child)?;
            }
            Ok(())
        })
        .await
        .unwrap();
        let source = format!(
            "Name,Host,Id,Parent,NodeType,Folder\n\
             {label} extra,,c1,,Container,\n\
             known,one.example,,c1,Connection,Green\n\
             fallback,two.example,,absent,Connection,Green\n"
        );
        let import = CsvImport::default();
        let preview = prepare(
            &mut *import.0.lock().await,
            &book,
            source.into(),
            None,
            None,
        )
        .await
        .unwrap();
        let known = &preview.rows[0];
        let fallback = &preview.rows[1];
        assert_eq!(known.group, [label.as_str()]);
        assert_eq!((known.user.as_deref(), known.port), (Some("blue"), 2201));
        assert!(known.folder_shortened);
        assert_eq!(fallback.group, ["Green"]);
        assert_eq!(
            (fallback.user.as_deref(), fallback.port),
            (Some("green"), 2202)
        );
        assert!(!fallback.folder_shortened);

        let done = apply(&import, &book, preview.token, vec![0, 1])
            .await
            .unwrap();
        assert_eq!((done.result.added, done.result.skipped_count), (2, 0));
        assert_eq!(done.folder_change_count, 1);
        assert_eq!(
            done.folder_changes,
            [format!(
                "item 2 (known): source folder shortened, saved in {GROUP}/{label}"
            )]
        );
        let saved = book_in(&dir).await.snapshot().await;
        assert_eq!(saved.groups().count(), 3);
        for (name, id, port) in [("known", "blue", 2201), ("fallback", "green", 2202)] {
            let host = saved.hosts().find(|h| h.label.as_str() == name).unwrap();
            assert_eq!(host.group.as_ref().unwrap().as_str(), id);
            assert_eq!(
                saved.login_for(host),
                (Some(UserName::parse(id).unwrap()), port)
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn parsed_folders_and_missing_parents_match_the_reopened_inventory() {
        let dir = scratch("csv-detached-parents");
        let book = book_in(&dir).await;
        book.edit(|inv| {
            inv.put_group(group("csv", GROUP, None, None))?;
            inv.put_group(group("lab", "Lab", Some("csv"), Some(2207)))
        })
        .await
        .unwrap();
        let source = concat!(
            "Name,Host,Folder,Id,Parent,NodeType\n",
            "Known,,,container,,Container\n",
            "Detached,,,detached,absent,Container\n",
            "normalized,one.example,Lab \u{200e},a,,Connection\n",
            "explicit,two.example,Lab,b,absent,Connection\n",
            "nested,three.example,Lab,c,detached,Connection\n",
            "resolved,four.example,Lab,d,container,Connection\n",
            "unplaced,five.example,,e,absent,Connection\n",
        );
        let import = CsvImport::default();
        let preview = prepare(
            &mut *import.0.lock().await,
            &book,
            source.into(),
            None,
            None,
        )
        .await
        .unwrap();
        let wire = serde_json::to_value(&preview).unwrap();
        let rows = wire["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 5);
        let expected = [
            (vec!["Lab"], 2207, true),
            (vec!["Lab"], 2207, false),
            (vec!["Lab"], 2207, false),
            (vec!["Known"], 22, false),
            (vec![], 22, true),
        ];
        for (row, (folder, port, shortened)) in rows.iter().zip(&expected) {
            assert_eq!(row["group"], serde_json::json!(folder));
            assert_eq!(row["port"], serde_json::json!(port));
            assert_eq!(row["folderAvailable"], true);
            assert_eq!(row["folderShortened"], *shortened);
        }
        let done = apply(&import, &book, preview.token, vec![0, 1, 2, 3, 4])
            .await
            .unwrap();
        assert_eq!(done.result.added, 5);
        assert_eq!(done.result.skipped_count, 0);
        assert_eq!(done.folder_change_count, 2);
        assert!(done.folder_changes.iter().any(|s| {
            s.ends_with("(normalized): source folder shortened, saved in CSV import/Lab")
        }));
        assert!(
            done.folder_changes
                .iter()
                .any(|s| s.ends_with("(unplaced): source folder shortened, saved in CSV import"))
        );
        let inventory = book_in(&dir).await.snapshot().await;
        let local = UserName::parse("local").unwrap();
        for (row, (folder, port, _)) in preview.rows.iter().zip(expected) {
            let host = inventory
                .hosts()
                .find(|h| h.label.as_str() == row.name)
                .unwrap();
            let group = inventory.group(host.group.as_ref().unwrap()).unwrap();
            assert_eq!(group.name.as_str(), folder.last().copied().unwrap_or(GROUP));
            let route = inventory.resolve_route(&host.id, &local).unwrap();
            assert_eq!(route.destination.port, port);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn passcodes_and_otp_columns_cannot_reach_preview_or_storage() {
        let dir = scratch("csv-ignored-credentials");
        let book = book_in(&dir).await;
        let import = CsvImport::default();
        let credentials = [
            "Passcode",
            "OTP",
            "TOTP",
            "Gateway PIN",
            "Recovery OTP",
            "One-time PIN",
            "Login OTP",
            "devicePINHint",
            "backupOtpSeed",
            "DeskPinHint",
            "DeskOTPValue",
            "LabTotpField",
            "LabHOTPValue",
            "Desk Pwd",
            "Gateway PWD",
            "backup_pwd_hint",
            "backupPwdValue",
            "DeskPWDValue",
            "proxypwd",
            "gatewaypwdhint",
            "DeskPwDHint",
            "ssh_pWd",
            "gatewayPasswdHint",
            "Proxy Password",
        ];
        let private = ",fixture-code-private".repeat(credentials.len());
        let source: Arc<str> = format!(
            "Name,Host,CredentialUsername,{}\nweb,web.example,{private}\ndb,db.example,operator{private}\n",
            credentials.join(","),
        )
        .into();
        let preview = {
            let mut session = import.0.lock().await;
            let preview = prepare(&mut session, &book, Arc::clone(&source), None, None)
                .await
                .unwrap();
            assert!(!preview.columns[2].locked);
            assert_eq!(preview.rows[1].user.as_deref(), Some("operator"));
            assert!(preview.columns[3..].iter().all(|column| column.locked));
            for column in 3..preview.columns.len() {
                let mut fields: Vec<_> = preview.columns.iter().map(|c| c.field).collect();
                fields[column] = Some(CsvField::Group);
                assert!(
                    prepare(&mut session, &book, Arc::clone(&source), Some(fields), None)
                        .await
                        .is_err()
                );
            }
            preview
        };
        let serialized = serde_json::to_string(&preview).unwrap();
        assert!(!serialized.contains("fixture-code-"));
        let done = apply(&import, &book, preview.token, vec![0, 1])
            .await
            .unwrap();
        assert_eq!(done.result.added, 2);
        assert_eq!(done.ignored_fields, credentials);
        let saved = book_in(&dir).await.snapshot().await;
        for host in saved.hosts() {
            assert_eq!(
                host.settings.user.as_ref().map(UserName::as_str),
                (host.label.as_str() == "db").then_some("operator")
            );
        }
        assert!(
            !std::fs::read_to_string(dir.join("hosts.json"))
                .unwrap()
                .contains("fixture-code-")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn moba_reports_a_shortened_source_folder_only_for_the_saved_host() {
        let dir = scratch("moba-folder-limit");
        let path = dir.join("sessions.mxtsessions");
        let levels = ["a", "b", "c", "d"].map(|s| s.repeat(128));
        let exact = levels.join("\\");
        std::fs::write(
            &path,
            format!(
                "[Bookmarks]\nSubRep={exact}\\omitted-fixture\n\
                 web=#109#0%web.example%22%ops%%%%%%%%%%%omitted-fixture-web.ppk\nskip=#109#0%skip.example%22%ops%%%%%%%%%%%omitted-fixture-skip.PPK\n\
                 [Bookmarks_1]\nSubRep={exact}\nexact=#109#0%exact.example%22%ops\n"
            ),
        )
        .unwrap();
        let book = book_in(&dir).await;
        let import = CsvImport::default();
        let preview = {
            let mut session = import.0.lock().await;
            preview_rows(
                &mut session,
                &book,
                Source::MobaXterm,
                vec![],
                moba_rows(&path, &dir).unwrap(),
                None,
            )
            .await
            .unwrap()
        };
        assert_eq!(preview.rows[0].group, levels);
        assert!(preview.rows[0].folder_shortened);
        assert!(preview.rows[1].folder_shortened);
        assert!(!preview.rows[2].folder_shortened);
        assert!(preview.rows[0].key_omitted && preview.rows[1].key_omitted);
        assert!(!preview.rows[2].key_omitted);
        assert!(
            !serde_json::to_string(&preview)
                .unwrap()
                .contains("omitted-fixture")
        );
        let done = apply(&import, &book, preview.token, vec![0, 2])
            .await
            .unwrap();
        assert_eq!(done.result.added, 2);
        assert_eq!(done.result.skipped_count, 1);
        assert_eq!(done.folder_change_count, 1);
        assert_eq!(done.ignored_fields, ["private key for item 1 (web)"]);
        assert!(
            !serde_json::to_string(&done)
                .unwrap()
                .contains("omitted-fixture")
        );
        let actual = shown(&format!("MobaXterm/{}", levels.join("/")));
        assert_eq!(
            done.folder_changes,
            [format!(
                "item 1 (web): source folder shortened, saved in {actual}"
            )]
        );
        let inventory = book_in(&dir).await.snapshot().await;
        assert_eq!(inventory.groups().count(), 5);
        for host in inventory.hosts() {
            let group = inventory.group(host.group.as_ref().unwrap()).unwrap();
            assert_eq!(group.name.as_str(), levels[3]);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn securecrt_reports_the_unvisited_folder_before_and_after_saving_the_root_session() {
        let dir = scratch("crt-depth");
        let root = dir.join("Sessions");
        let deep = (0..16).fold(root.clone(), |parent, _| parent.join("d"));
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(root.join("root.ini"), "S:\"Hostname\"=root.example\n").unwrap();
        std::fs::write(deep.join("deep.ini"), "S:\"Hostname\"=deep.example\n").unwrap();

        let import = CsvImport::default();
        let book = book_in(&dir).await;
        for cancel in [true, false] {
            let mut session = import.0.lock().await;
            let (source, parsed) = session_rows(ImportKind::SecureCrt, &root, &dir).unwrap();
            let preview = preview_rows(&mut session, &book, source, vec![], parsed, None)
                .await
                .unwrap();
            assert_eq!(preview.rows.len(), 1);
            assert_eq!(preview.rows[0].address, "root.example");
            assert_eq!(preview.omitted_rows, 0);
            let warning = "Folders skipped at the 16-level depth limit: 1";
            assert_eq!(preview.depth_warning.as_deref(), Some(warning));
            assert!(!dir.join("hosts.json").exists());
            if cancel {
                session.discard(preview.token);
            }
            drop(session);
            let result = apply(&import, &book, preview.token, vec![0]).await;
            if cancel {
                assert!(result.is_err());
                assert!(!dir.join("hosts.json").exists());
            } else {
                let result = result.unwrap();
                assert_eq!(result.depth_warning.as_deref(), Some(warning));
                assert_eq!(result.omitted_rows, 0);
                assert_eq!((result.result.added, result.result.skipped_count), (1, 0));
                let inventory = book_in(&dir).await.snapshot().await;
                let saved: Vec<_> = inventory
                    .hosts()
                    .map(|host| host.address.as_str())
                    .collect();
                assert_eq!(saved, ["root.example"]);
            }
        }
        // Starting one level lower puts the same valid session at the last readable level.
        let (source, parsed) = session_rows(ImportKind::SecureCrt, &root.join("d"), &dir).unwrap();
        assert!(source.depth_warning().is_none());
        assert_eq!(parsed.hosts.len(), 1);
        assert_eq!(parsed.hosts[0].hostname, "deep.example");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn session_limits_report_unread_items_before_and_after_saving() {
        for kind in [ImportKind::PuttyExport, ImportKind::SecureCrt] {
            let dir = scratch(&format!("{kind:?}-limit"));
            let path = if kind == ImportKind::PuttyExport {
                let path = dir.join("many.reg");
                let record = "[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\web]\n\"HostName\"=\"web.example\"\n";
                std::fs::write(&path, record.repeat(20_002)).unwrap();
                path
            } else {
                let path = dir.join("Sessions");
                std::fs::create_dir(&path).unwrap();
                // Empty session files are reviewable problem rows. Only the
                // first needs a hostname for the selected-row save below.
                for n in 0..20_002 {
                    std::fs::write(
                        path.join(format!("{n:05}.ini")),
                        if n == 0 {
                            "S:\"Hostname\"=web.example\n"
                        } else {
                            ""
                        },
                    )
                    .unwrap();
                }
                path
            };
            let book = book_in(&dir).await;
            let import = CsvImport::default();
            let (source, parsed) = session_rows(kind, &path, &dir).unwrap();
            let preview = {
                let mut session = import.0.lock().await;
                preview_rows(&mut session, &book, source, vec![], parsed, None)
                    .await
                    .unwrap()
            };
            assert_eq!(preview.rows.len(), 20_000);
            assert_eq!(preview.omitted_rows, 2);
            assert!(preview.depth_warning.is_none());
            let result = apply(&import, &book, preview.token, vec![0]).await.unwrap();
            assert_eq!(result.omitted_rows, 2);
            assert_eq!(result.result.added, 1);
            assert_eq!(result.result.skipped_count, 19_999);
            assert_eq!(book_in(&dir).await.snapshot().await.hosts().count(), 1);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    fn write_session_fixture(kind: ImportKind, dir: &Path) -> std::path::PathBuf {
        if kind == ImportKind::PuttyExport {
            let path = dir.join("sessions.reg");
            let mut reg = String::from("Windows Registry Editor Version 5.00\r\n");
            for (label, address, jump, key) in [
                ("web", "web.example", "east.example", "fixture-east"),
                ("db", "db.example", "east.example", "fixture-east"),
                ("web", "web.example", "west.example", "fixture-east"),
                ("web", "web.example", "west.example", "fixture-west"),
            ] {
                use std::fmt::Write as _;
                writeln!(reg, "[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\{label}]\r\n\"HostName\"=\"{address}\"\r\n\"ProxyMethod\"=dword:00000006\r\n\"ProxyHost\"=\"{jump}\"\r\n\"PublicKeyFile\"=\"/{key}/id\"\r\n\"ProxyPassword\"=\"fixture-password\"\r\n").unwrap();
            }
            let bytes: Vec<u8> = [0xff, 0xfe]
                .into_iter()
                .chain(reg.encode_utf16().flat_map(u16::to_le_bytes))
                .collect();
            std::fs::write(&path, bytes).unwrap();
            path
        } else {
            let path = dir.join("Sessions");
            for (folder, name, address, jump, key) in [
                ("", "east", "east.example", "", ""),
                ("", "west", "west.example", "", ""),
                ("First", "web", "web.example", "east", "fixture-east"),
                ("Second", "web", "web.example", "west", "fixture-east"),
                ("Third", "web", "web.example", "west", "fixture-west"),
            ] {
                std::fs::create_dir_all(path.join(folder)).unwrap();
                let mut text =
                    format!("S:\"Hostname\"={address}\nS:\"Password\"=fixture-password\n");
                if !jump.is_empty() {
                    use std::fmt::Write as _;
                    writeln!(text, "S:\"Firewall Name\"=Session:{jump}\nD:\"Use Global Public Key\"=00000000\nS:\"Identity Filename\"=/{key}/id.pub").unwrap();
                }
                std::fs::write(path.join(folder).join(format!("{name}.ini")), text).unwrap();
            }
            path
        }
    }

    fn alternate_session(preview: &CsvPreview) -> (u32, Vec<u32>) {
        let web: Vec<_> = preview
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.name == "web")
            .collect();
        assert_eq!(web.len(), 3);
        let east = web
            .iter()
            .find(|(_, r)| r.jump_route.as_deref() == Some("east.example"))
            .unwrap()
            .1;
        assert!(east.key_reference.is_some());
        let west: Vec<_> = web
            .iter()
            .filter(|(_, r)| r.jump_route.as_deref() == Some("west.example"))
            .collect();
        assert_eq!(west.len(), 2);
        assert!(
            west.iter()
                .any(|(_, r)| r.key_reference == east.key_reference)
        );
        let chosen = west
            .iter()
            .find(|(_, r)| r.key_reference.is_some() && r.key_reference != east.key_reference)
            .unwrap()
            .0;
        (size(chosen), web.iter().map(|(i, _)| size(*i)).collect())
    }

    #[tokio::test]
    async fn putty_and_securecrt_confirm_the_chosen_session_and_leave_cancelled_inventory_untouched()
     {
        for (kind, group) in [
            (ImportKind::PuttyExport, "PuTTY"),
            (ImportKind::SecureCrt, "SecureCRT"),
        ] {
            let dir = scratch(group);
            let source_path = write_session_fixture(kind, &dir);
            let book = book_in(&dir).await;
            let import = CsvImport::default();
            for cancelled in [true, false] {
                let mut session = import.0.lock().await;
                let (source, parsed) = session_rows(kind, &source_path, &dir).unwrap();
                let preview = preview_rows(&mut session, &book, source, vec![], parsed, None)
                    .await
                    .unwrap();
                assert!(preview.rows.iter().all(|r| r.problem.is_none()));
                let (chosen, duplicates) = alternate_session(&preview);
                let serialized = serde_json::to_string(&preview).unwrap();
                for private in ["fixture-east", "fixture-west", "fixture-password"] {
                    assert!(!serialized.contains(private));
                }
                if cancelled {
                    session.discard(preview.token);
                }
                drop(session);
                assert!(
                    apply(&import, &book, preview.token, duplicates)
                        .await
                        .is_err()
                );
                assert!(!dir.join("hosts.json").exists());
                let result = apply(&import, &book, preview.token, vec![chosen]).await;
                if cancelled {
                    assert!(result.is_err());
                    assert!(!dir.join("hosts.json").exists());
                } else {
                    let checked = result.unwrap();
                    assert_eq!(checked.result.added, 1);
                    let inventory = book_in(&dir).await.snapshot().await;
                    let hosts: Vec<_> = inventory.hosts().collect();
                    assert_eq!(hosts.len(), 1);
                    assert_eq!(hosts[0].address.as_str(), "web.example");
                    let settings = &hosts[0].settings;
                    let jumps = settings.jumps.as_ref().unwrap();
                    assert_eq!(jumps.len(), 1);
                    assert_eq!(jumps[0].to_string(), "west.example");
                    assert_eq!(
                        settings.identity_files.as_ref().unwrap().as_slice(),
                        &[std::path::PathBuf::from("/fixture-west/id")]
                    );
                    assert!(
                        !std::fs::read_to_string(dir.join("hosts.json"))
                            .unwrap()
                            .contains("fixture-password")
                    );
                    assert_eq!(hosts[0].label.as_str(), "web");
                    let leaf = inventory.group(hosts[0].group.as_ref().unwrap()).unwrap();
                    let root = leaf
                        .parent
                        .as_ref()
                        .and_then(|id| inventory.group(id))
                        .unwrap_or(leaf);
                    assert_eq!(root.name.as_str(), group);
                }
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn moba_invalid_types_are_disabled_in_preview_and_counted_in_the_saved_report() {
        let dir = scratch("moba-invalid-type");
        let path = dir.join("sessions.mxtsessions");
        std::fs::write(
            &path,
            "[Bookmarks]\napp=#109#0%app.example%22\n;retired=#109#bad\nbad=;  logout#109#wrong%private-payload\n",
        )
        .unwrap();
        let book = book_in(&dir).await;
        let import = CsvImport::default();
        let preview = {
            let mut session = import.0.lock().await;
            preview_rows(
                &mut session,
                &book,
                Source::MobaXterm,
                vec![],
                moba_rows(&path, &dir).unwrap(),
                None,
            )
            .await
            .unwrap()
        };
        assert_eq!(preview.rows.len(), 2);
        assert_eq!(
            preview.rows[1].problem.as_deref(),
            Some("the bookmark has an invalid session type")
        );
        assert!(
            !serde_json::to_string(&preview)
                .unwrap()
                .contains("private-payload")
        );
        assert!(apply(&import, &book, preview.token, vec![1]).await.is_err());
        let saved = apply(&import, &book, preview.token, vec![0]).await.unwrap();
        assert_eq!(saved.result.added, 1);
        assert_eq!(saved.result.skipped_count, 1);
        assert_eq!(saved.result.skipped[0].alias, "bad");
        assert_eq!(
            saved.result.skipped[0].reason,
            "item 2: the bookmark has an invalid session type"
        );
        assert_eq!(book_in(&dir).await.snapshot().await.hosts().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn moba_jump_ports_report_the_skipped_bookmark_and_save_the_reviewed_route() {
        let dir = scratch("moba-jump-ports");
        let path = dir.join("sessions.mxtsessions");
        std::fs::write(
            &path,
            "[Bookmarks]\n\
             app=#109#0%app.example%22%operator%%%%%edge.example__PIPE__relay.example%__PIPE__2222%__PIPE__ops\n\
             batch=#109#0%batch.example%22%operator%%%%%edge.example__PIPE__relay.example%22__PIPE__99999\n",
        )
        .unwrap();
        let book = book_in(&dir).await;
        let import = CsvImport::default();
        let preview = {
            let mut session = import.0.lock().await;
            preview_rows(
                &mut session,
                &book,
                Source::MobaXterm,
                vec![],
                moba_rows(&path, &dir).unwrap(),
                None,
            )
            .await
            .unwrap()
        };
        let reason = "the port for jump host 2 must be between 1 and 65535";
        assert_eq!(preview.rows.len(), 2);
        assert_eq!(preview.rows[0].problem, None);
        assert_eq!(preview.rows[1].problem.as_deref(), Some(reason));
        assert!(apply(&import, &book, preview.token, vec![1]).await.is_err());
        assert!(!dir.join("hosts.json").exists());
        let done = apply(&import, &book, preview.token, vec![0]).await.unwrap();
        assert_eq!(done.result.added, 1);
        assert_eq!(done.result.skipped_count, 1);
        assert_eq!(done.result.skipped[0].alias, "batch");
        assert_eq!(done.result.skipped[0].reason, format!("item 2: {reason}"));
        let inventory = book_in(&dir).await.snapshot().await;
        let hosts: Vec<_> = inventory.hosts().collect();
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].label.as_str(), "app");
        let hops = hosts[0].settings.jumps.as_deref().unwrap();
        assert_eq!(hops.len(), 2);
        assert_eq!(hops[0].to_string(), "edge.example");
        assert_eq!(hops[1].to_string(), "ops@relay.example:2222");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn moba_confirmation_saves_only_chosen_bookmarks_and_rechecks_other_writes() {
        let dir = scratch("moba-confirm");
        let path = dir.join("sessions.mxtsessions");
        std::fs::write(
            &path,
            "[Bookmarks]\nSubRep=Build\nweb=#109#0%one.example%22%one\n\
             db=#109#0%db.example%22%reader\nweb=#109#0%two.example%2200%two\n\
             desk=#109#11%https://fixture-private-destination.invalid/report%443%fixture-private-user\nlab=#109#0%lab.example%22%three\n\
             [Passwords]\nfixture-private=fixture-not-a-credential\n",
        )
        .unwrap();
        let book = book_in(&dir).await;
        let import = CsvImport::default();
        let first = {
            let mut session = import.0.lock().await;
            let first = preview_rows(
                &mut session,
                &book,
                Source::MobaXterm,
                vec![],
                moba_rows(&path, &dir).unwrap(),
                None,
            )
            .await
            .unwrap();
            session.discard(first.token);
            first
        };
        assert!(apply(&import, &book, first.token, vec![0]).await.is_err());
        assert!(!dir.join("hosts.json").exists());
        let next = {
            let mut session = import.0.lock().await;
            let next = preview_rows(
                &mut session,
                &book,
                Source::MobaXterm,
                vec![],
                moba_rows(&path, &dir).unwrap(),
                None,
            )
            .await
            .unwrap();
            session.discard(first.token);
            next
        };
        assert_eq!(next.rows.len(), 5);
        assert_eq!(next.rows[2].port, 2200);
        assert_eq!(next.rows[2].group, ["Build"]);
        assert_eq!(
            next.rows[3].problem.as_deref(),
            Some("a browser session, not SSH")
        );
        assert!(next.rows[3].address.is_empty() && next.rows[3].user.is_none());
        assert!(!serde_json::to_string(&next).unwrap().contains("fixture-"));
        for invalid in [vec![0, 2], vec![3], vec![9]] {
            assert!(apply(&import, &book, next.token, invalid).await.is_err());
        }
        assert!(!dir.join("hosts.json").exists());
        // The selected file may change and another window may save after the preview.
        std::fs::write(
            &path,
            "[Bookmarks]\nchanged=#109#0%changed.example%22%who\n",
        )
        .unwrap();
        let other = Parsed::new(
            "Other",
            "existing".into(),
            csv::hosts("Name,Host\ndb,kept.example\nneighbor,two.example\n"),
        );
        book_in(&dir).await.import(&other).await.unwrap();
        let done = apply(&import, &book, next.token, vec![1, 2]).await.unwrap();
        assert_eq!(done.result.added, 1);
        assert_eq!(done.result.skipped_count, 4);
        for reason in ["already saved", "duplicate name", "not selected", "not SSH"] {
            assert!(
                done.result
                    .skipped
                    .iter()
                    .any(|row| row.reason.contains(reason))
            );
        }
        let inventory = book_in(&dir).await.snapshot().await;
        let web = inventory
            .hosts()
            .find(|host| host.label.as_str() == "web")
            .unwrap();
        assert_eq!(inventory.hosts().count(), 3);
        assert_eq!(web.address.as_str(), "two.example");
        assert_eq!(web.settings.port, Some(2200));
        assert_eq!(web.settings.user.as_ref().unwrap().as_str(), "two");
        let folder = inventory.group(web.group.as_ref().unwrap()).unwrap();
        assert_eq!(folder.name.as_str(), "Build");
        let group = inventory.group(folder.parent.as_ref().unwrap()).unwrap();
        assert_eq!(group.name.as_str(), "MobaXterm");
        assert!(apply(&import, &book, next.token, vec![2]).await.is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "one preview, its concurrent edits and the save that rechecks them"
    )]
    async fn moba_rechecks_the_selected_duplicate_and_inherited_login_before_saving() {
        let dir = scratch("moba-reviewed-login");
        let path = dir.join("sessions.ini");
        std::fs::write(
            &path,
            "[Bookmarks]\nSubRep=Blue\nweb=#109#0%same.example%22%\n\
             [Bookmarks_1]\nSubRep= Green\nweb=#109#0%same.example%22%\n\
             fixed=#109#0%fixed.example%2224%fixed\n\
             [Bookmarks_2]\nSubRep=Red\napi=#109#0%api.example%22%\n",
        )
        .unwrap();
        let book = book_in(&dir).await;
        let set_group = |id, name, port, user: &str| {
            let mut item = group(id, name, Some("moba"), Some(port));
            item.settings.user = Some(UserName::parse(user).unwrap());
            item
        };
        book.edit(|inv| {
            inv.put_group(group("moba", "MobaXterm", None, None))?;
            // A second root or sibling can legally have the same display name.
            inv.put_group(group("moba-second", "MobaXterm", None, Some(9090)))?;
            inv.put_group(set_group("blue", "Blue", 2201, "blue"))?;
            inv.put_group(set_group("green", "Green", 2202, "green"))?;
            inv.put_group(set_group("green-second", "Green", 9091, "second"))?;
            inv.put_group(set_group("red", "Red", 2203, "red"))
        })
        .await
        .unwrap();
        let import = CsvImport::default();
        let preview = {
            let mut session = import.0.lock().await;
            preview_rows(
                &mut session,
                &book,
                Source::MobaXterm,
                vec![],
                moba_rows(&path, &dir).unwrap(),
                None,
            )
            .await
            .unwrap()
        };
        assert_eq!(preview.rows[0].name, preview.rows[1].name);
        assert_eq!(preview.rows[0].address, preview.rows[1].address);
        assert_eq!(preview.rows[0].port, 2201);
        assert_eq!(preview.rows[1].group, ["Green"]);
        assert_eq!(preview.rows[1].user.as_deref(), Some("green"));
        assert_eq!(preview.rows[1].port, 2202);
        assert_eq!(preview.rows[3].user.as_deref(), Some("red"));
        let other = book_in(&dir).await;
        other
            .edit(|inv| {
                inv.put_group(set_group("green", "Green", 2222, "green"))?;
                inv.put_group(set_group("red", "Red", 2203, "changed"))
            })
            .await
            .unwrap();

        let done = apply(&import, &book, preview.token, vec![1, 2, 3])
            .await
            .unwrap();
        assert_eq!(done.result.added, 1);
        assert_eq!(done.result.skipped_count, 3);
        for (alias, item) in [("web", 2), ("api", 4)] {
            let reason = format!("item {item}: SSH user or port changed");
            assert!(
                done.result
                    .skipped
                    .iter()
                    .any(|skip| skip.alias == alias && skip.reason.starts_with(&reason))
            );
        }
        let inventory = book_in(&dir).await.snapshot().await;
        let local = UserName::parse("local").unwrap();
        let fixed = inventory.hosts().next().unwrap();
        assert_eq!(inventory.hosts().count(), 1);
        assert_eq!(fixed.label.as_str(), "fixed");
        let endpoint = inventory.resolve(&fixed.id, &local).unwrap().destination;
        assert_eq!((endpoint.user.as_str(), endpoint.port), ("fixed", 2224));

        let next = {
            let mut session = import.0.lock().await;
            preview_rows(
                &mut session,
                &book,
                Source::MobaXterm,
                vec![],
                moba_rows(&path, &dir).unwrap(),
                None,
            )
            .await
            .unwrap()
        };
        assert_eq!(next.rows[1].port, 2222);
        assert_eq!(next.rows[3].user.as_deref(), Some("changed"));
        let done = apply(&import, &book, next.token, vec![1, 3]).await.unwrap();
        assert_eq!(done.result.added, 2);
        let inventory = book_in(&dir).await.snapshot().await;
        for (name, user, port) in [("web", "green", 2222), ("api", "changed", 2203)] {
            let host = inventory
                .hosts()
                .find(|host| host.label.as_str() == name)
                .unwrap();
            let endpoint = inventory.resolve(&host.id, &local).unwrap().destination;
            assert_eq!((endpoint.user.as_str(), endpoint.port), (user, port));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "one preview, its concurrent edits and the save that rechecks them"
    )]
    async fn file_import_requires_the_reviewed_identity_even_with_the_same_user_and_port() {
        use tauminus_app::settings::{MemorySettingsStore, SettingsBook};
        use tauminus_app::state::MemoryStateStore;
        use tauminus_domain::settings::{Registry, Scope, Value};

        for moba in [false, true] {
            let root = if moba { "MobaXterm" } else { GROUP };
            let dir = scratch(root);
            let book = book_in(&dir).await;
            let settings = SettingsBook::open(
                Registry::builtin(),
                Arc::new(MemorySettingsStore::new()),
                Arc::new(MemoryStateStore::new()),
            )
            .await
            .unwrap();
            for (scope, id) in [
                (Scope::App, "first-key"),
                (
                    Scope::Host(HostId::parse("preview").unwrap()),
                    "other-host-key",
                ),
            ] {
                settings
                    .write(&scope, "connections.identity", Value::Text(id.into()))
                    .await
                    .unwrap();
            }
            assert!(book.set_link_settings(Arc::new(settings)));
            book.edit(|inv| inv.put_group(group("root", root, None, Some(2202))))
                .await
                .unwrap();
            let path = dir.join("sessions.ini");
            std::fs::write(
                &path,
                concat!(
                    "[Bookmarks]\nSubRep=Lab\n",
                    "inherited=#109#0%one.example%22%\n",
                    "fixed=#109#0%two.example%22%operator\n",
                ),
            )
            .unwrap();
            let import = CsvImport::default();
            let read = async || {
                let mut session = import.0.lock().await;
                if moba {
                    preview_rows(
                        &mut session,
                        &book,
                        Source::MobaXterm,
                        vec![],
                        moba_rows(&path, &dir).unwrap(),
                        None,
                    )
                    .await
                } else {
                    prepare(
                        &mut session,
                        &book,
                        concat!(
                            "Name,Host,Folder,User\n",
                            "inherited,one.example,Lab,\n",
                            "fixed,two.example,Lab,operator\n",
                        )
                        .into(),
                        None,
                        None,
                    )
                    .await
                }
                .unwrap()
            };
            let first = read().await;
            assert_eq!(first.rows[0].user, None);
            assert_eq!(first.rows[1].user.as_deref(), Some("operator"));
            let second = IdentityId::parse("second-key").unwrap();
            book.edit(|inv| {
                let mut lab = group("lab", "Lab", Some("root"), None);
                lab.settings.identity = Some(second.clone());
                inv.put_group(lab)
            })
            .await
            .unwrap();
            let stale = apply(&import, &book, first.token, vec![0, 1]).await;
            if moba {
                let result = stale.unwrap().result;
                assert_eq!(result.skipped_count, 2);
                assert!(
                    result
                        .skipped
                        .iter()
                        .all(|row| row.reason.contains("SSH identity changed"))
                );
            } else {
                assert!(stale.is_err());
            }
            assert_eq!(book_in(&dir).await.snapshot().await.hosts().count(), 0);
            let next = read().await;
            for (before, after) in first.rows.iter().zip(&next.rows) {
                assert_eq!(before.identity.as_deref(), Some("first-key"));
                assert_eq!(after.identity.as_deref(), Some("second-key"));
                assert_eq!(before.user, after.user);
                assert_eq!(before.port, after.port);
            }
            let done = apply(&import, &book, next.token, vec![0, 1]).await.unwrap();
            assert_eq!(done.result.added, 2);
            let saved = book_in(&dir).await.snapshot().await;
            let local = UserName::parse("local").unwrap();
            for host in saved.hosts() {
                assert_eq!(saved.identity(&host.id).unwrap().as_ref(), Some(&second));
                let saved_user = (host.label.as_str() == "fixed").then_some("operator");
                assert_eq!(
                    host.settings.user.as_ref().map(UserName::as_str),
                    saved_user
                );
                let route = saved.saved_route(&host.id, &local).unwrap();
                assert_eq!(route.destination.port, 2202);
                assert_eq!(
                    route.destination.user.as_ref().unwrap().as_str(),
                    saved_user.unwrap_or("local")
                );
                let login = route
                    .with_identity_user(Some(UserName::parse("vault-user").unwrap()))
                    .unwrap();
                assert_eq!(login.destination.user.as_str(), "vault-user");
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn a_writer_between_login_validation_and_save_invalidates_the_selected_rows() {
        for separate in [false, true] {
            let dir = scratch(if separate {
                "moba-other-writer"
            } else {
                "moba-same-writer"
            });
            let book = book_in(&dir).await;
            let entries = tauminus_import::mobaxterm::bookmarks(
                "[Bookmarks]\nweb=#109#0%web.example%22%\n",
                &dir,
            );
            let (expected, version) = book
                .versioned_file_import_rows("MobaXterm", &entries)
                .await
                .unwrap();
            let other = book_in(&dir).await;
            let writer = if separate { &other } else { &book };
            writer
                .edit(|inv| inv.put_group(group("moba", "MobaXterm", None, Some(2222))))
                .await
                .unwrap();
            let error = book
                .import_file_rows_by(
                    "MobaXterm",
                    entries.into_iter().zip(expected).collect(),
                    Some(version),
                    Instant::now() + IMPORT_LIMIT,
                )
                .await
                .unwrap_err();
            assert!(matches!(
                error,
                HostBookError::Store(tauminus_app::ports::StoreError::Conflict)
            ));
            assert_eq!(book_in(&dir).await.snapshot().await.hosts().count(), 0);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn mapping_revision_selects_exact_rows_and_rechecks_the_saved_inventory() {
        let dir = scratch("csv-mapping");
        let book = book_in(&dir).await;
        let import = CsvImport::default();
        let source: Arc<str> = "Name,Node,Endpoint,User,Port,Group,Password\nweb,wrong,web.example,deployer,2222,prod/west,private-fixture\nweb,wrong,other.example,u,22,,hidden\ndb,other,db.example,u,22,,hidden\nbroken,wrong,x,u,bad,,hidden\n".into();
        let first = {
            let mut session = import.0.lock().await;
            prepare(&mut session, &book, Arc::clone(&source), None, None)
                .await
                .unwrap()
        };
        assert!(first.rows.iter().all(|r| r.problem.is_some()));
        let fields = vec![
            Some(CsvField::Name),
            None,
            Some(CsvField::Host),
            Some(CsvField::User),
            Some(CsvField::Port),
            Some(CsvField::Group),
            None,
        ];
        let preview = {
            let mut session = import.0.lock().await;
            prepare(&mut session, &book, source, Some(fields), None)
                .await
                .unwrap()
        };
        assert!(preview.rows[0].problem.is_none());
        assert_eq!(preview.rows[0].group, ["prod", "west"]);
        assert_eq!(preview.rows[0].address, "web.example");
        assert!(preview.columns[6].locked);
        assert!(
            !serde_json::to_string(&preview)
                .unwrap()
                .contains("private-fixture")
        );
        assert!(apply(&import, &book, first.token, vec![0]).await.is_err());
        assert!(
            apply(&import, &book, preview.token, vec![0, 1])
                .await
                .is_err()
        );
        assert!(apply(&import, &book, preview.token, vec![9]).await.is_err());
        assert_eq!(book.snapshot().await.hosts().count(), 0);
        // A concurrent import added db, and another profile at web's address.
        let external = Parsed::new(
            GROUP,
            "other inventory".into(),
            csv::hosts("Name,Host\ndb,saved.example\nother,web.example\n"),
        );
        book.import(&external).await.unwrap();
        let done = apply(&import, &book, preview.token, vec![0, 2])
            .await
            .unwrap();
        assert_eq!(done.result.added, 1);
        assert_eq!(done.result.skipped_count, 3);
        assert!(
            done.result
                .skipped
                .iter()
                .any(|s| s.alias == "db" && s.reason.contains("already saved"))
        );
        assert!(
            done.result
                .skipped
                .iter()
                .any(|s| s.reason.contains("duplicate name"))
        );
        assert_eq!(done.ignored_fields, ["Node", "Password"]);
        let inventory = book_in(&dir).await.snapshot().await;
        let web = inventory
            .hosts()
            .find(|h| h.label.as_str() == "web")
            .unwrap();
        assert_eq!(web.address.as_str(), "web.example");
        assert_eq!(web.settings.port, Some(2222));
        assert_eq!(
            web.settings.user.as_ref().map(UserName::as_str),
            Some("deployer")
        );
        assert_eq!(
            inventory
                .groups()
                .find(|g| Some(&g.id) == web.group.as_ref())
                .unwrap()
                .name
                .as_str(),
            "west"
        );
        let saved = std::fs::read_to_string(dir.join("hosts.json")).unwrap();
        assert!(saved.contains("web.example"));
        assert!(!saved.contains("private-fixture"));
        assert!(!saved.contains("other.example"));
        assert!(apply(&import, &book, preview.token, vec![0]).await.is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
