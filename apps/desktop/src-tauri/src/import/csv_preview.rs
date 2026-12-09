// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A picked CSV stays in this process. Only the mapped host properties reach the
//! renderer, and confirmation names exactly one mapping and its selected rows.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_app::ports::ConfigHost;
use tauminus_app::{ConfigState, FileImportRow, HostBook, HostBookError};
use tauminus_import::csv;
use tauri::State;
use tokio::sync::Mutex;
use tokio::time::{Instant, timeout_at};

use super::{IMPORT_LIMIT, ImportKind, MAX_FILE, blocking, decode, pick, read_capped, timed_out};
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

struct Pending {
    source: Arc<str>,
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
pub(crate) struct CsvRow {
    source_item: u32,
    name: String,
    address: String,
    user: Option<String>,
    identity: Option<String>,
    port: u16,
    group: Vec<String>,
    folder_available: bool,
    folder_shortened: bool,
    problem: Option<String>,
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CsvPreview {
    token: u32,
    columns: Vec<CsvColumn>,
    rows: Vec<CsvRow>,
    omitted_rows: u32,
    omitted_columns: u32,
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
}

fn invalid(message: &str) -> CommandError {
    CommandError::new(ErrorCode::InvalidArgument, message)
}

fn gone() -> CommandError {
    CommandError::new(
        ErrorCode::NotFound,
        "this CSV preview has changed; choose the file again",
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
        prepare(&mut session, hosts.book()?, source.into(), None)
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
    import: State<'_, CsvImport>,
    token: u32,
    fields: Vec<Option<CsvField>>,
) -> Result<CsvPreview, CommandError> {
    timeout_at(Instant::now() + IMPORT_LIMIT, async {
        let mut session = import.0.lock().await;
        let source = Arc::clone(&session.current(token)?.source);
        prepare(&mut session, hosts.book()?, source, Some(fields)).await
    })
    .await
    .map_err(|_| timed_out())?
}

impl Session {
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
    let omitted_columns = parsed.omitted_columns;
    let omitted_rows = parsed.omitted_rows;
    let states = book.file_import_rows(GROUP, &parsed.hosts).await?;
    let local_user = crate::ssh::local_user().ok();
    let rows: Vec<_> = parsed
        .hosts
        .iter()
        .zip(&states)
        .zip(
            parsed
                .source_items
                .into_iter()
                .zip(parsed.shortened_folders),
        )
        .map(|((entry, state), (source_item, folder_shortened))| CsvRow {
            source_item: size(source_item),
            name: shown(&entry.alias),
            address: shown(&entry.hostname),
            user: state
                .user
                .as_ref()
                .map(|u| shown(u.as_str()))
                .or_else(|| local_user.as_deref().map(shown)),
            identity: state.identity.as_ref().map(|id| id.as_str().to_owned()),
            port: state.port,
            folder_available: state.folder_available,
            folder_shortened,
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
    session.version = session
        .version
        .checked_add(1)
        .ok_or_else(|| invalid("CSV preview limit reached"))?;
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
        omitted_rows: size(omitted_rows),
        omitted_columns: size(omitted_columns),
    })
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn csv_discard(
    import: State<'_, CsvImport>,
    token: u32,
) -> Result<(), CommandError> {
    let mut session = import.0.lock().await;
    if session.version == token {
        session.pending = None;
    }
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
    let (mut report, inventory) = book
        .import_file_rows_by(GROUP, picked, deadline)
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
    let remaining_details = crate::hosts::MAX_SKIPPED.saturating_sub(report.skipped.len());
    for id in &report.added {
        let Some(host) = inventory.host(id) else {
            continue;
        };
        let Some(row) = selected_rows.get(host.label.as_str()) else {
            continue;
        };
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
                let actual = std::iter::once(GROUP)
                    .chain(saved)
                    .collect::<Vec<_>>()
                    .join("/");
                let requested = if row.folder_shortened {
                    "source folder shortened".to_owned()
                } else {
                    format!("requested {GROUP}/{}", row.group.join("/"))
                };
                folder_changes.push(format!(
                    "item {} ({}): {requested}, saved in {actual}",
                    row.source_item, row.name
                ));
            }
        }
    }
    let result = CsvImported {
        folder_change_count,
        folder_changes,
        result: import_result(report, listed(book)),
        ignored_fields: pending.ignored.clone(),
        omitted_columns: size(pending.omitted_columns),
        omitted_rows: size(pending.omitted_rows),
    };
    session.pending = None;
    Ok(result)
}

#[cfg(test)]
mod tests {
    mod identity;

    use super::*;
    use crate::import::tests::{book_in, scratch};
    use tauminus_import::Parsed;

    use tauminus_domain::{Group, GroupId, Label, MAX_GROUPS, Settings, UserName};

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
            prepare(&mut session, &book, source, None).await.unwrap()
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
            inv.put_group(group("blue", "Blue", Some("csv"), Some(2201)))?;
            let mut green = group("green", "Green", Some("csv"), Some(2202));
            green.settings.user = Some(UserName::parse("greenuser").unwrap());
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
            let first = prepare(&mut session, &book, Arc::clone(&source), None)
                .await
                .unwrap();
            let fields = vec![
                Some(CsvField::Name),
                Some(CsvField::Host),
                None,
                Some(CsvField::Group),
                Some(CsvField::Port),
            ];
            let second = prepare(&mut session, &book, source, Some(fields))
                .await
                .unwrap();
            (first, second)
        };
        assert_eq!(first.rows[0].port, 2201);
        assert_eq!(second.rows[0].port, 2202);
        assert_eq!(second.rows[0].user.as_deref(), Some("greenuser"));
        assert!(apply(&import, &book, first.token, vec![0]).await.is_err());
        let done = apply(&import, &book, second.token, vec![0]).await.unwrap();
        assert_eq!(done.result.added, 1);
        let inv = book_in(&dir).await.snapshot().await;
        let host = inv.hosts().next().unwrap();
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
        let fresh = prepare(&mut *import.0.lock().await, &book, source, None)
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
        let preview = prepare(&mut *import.0.lock().await, &book, source.into(), None)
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
    async fn parsed_folders_and_missing_parents_match_the_reopened_inventory() {
        let dir = scratch("csv-parent-fallback");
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
        let preview = prepare(&mut *import.0.lock().await, &book, source.into(), None)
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
        let source: Arc<str> =
            "Name,Host,Passcode,OTP,TOTP,One-time PIN,Login OTP,DeskPinHint,DeskOTPValue,LabTotpField,LabHOTPValue,Desk Pwd\nweb,web.example,fixture-code-a,fixture-code-b,fixture-code-c,fixture-code-d,fixture-code-e,fixture-code-f,fixture-code-g,fixture-code-h,fixture-code-i,fixture-code-j\n".into();
        let preview = {
            let mut session = import.0.lock().await;
            let preview = prepare(&mut session, &book, Arc::clone(&source), None)
                .await
                .unwrap();
            assert!(preview.columns[2..].iter().all(|column| column.locked));
            for column in 2..preview.columns.len() {
                let mut fields = vec![None; preview.columns.len()];
                fields[0] = Some(CsvField::Name);
                fields[1] = Some(CsvField::Host);
                fields[column] = Some(CsvField::User);
                assert!(
                    prepare(&mut session, &book, Arc::clone(&source), Some(fields))
                        .await
                        .is_err()
                );
            }
            preview
        };
        let serialized = serde_json::to_string(&preview).unwrap();
        assert!(!serialized.contains("fixture-code-"));
        let done = apply(&import, &book, preview.token, vec![0]).await.unwrap();
        assert_eq!(done.result.added, 1);
        assert_eq!(
            done.ignored_fields,
            [
                "Passcode",
                "OTP",
                "TOTP",
                "One-time PIN",
                "Login OTP",
                "DeskPinHint",
                "DeskOTPValue",
                "LabTotpField",
                "LabHOTPValue",
                "Desk Pwd"
            ]
        );
        let saved = book_in(&dir).await.snapshot().await;
        assert!(saved.hosts().next().unwrap().settings.user.is_none());
        assert!(
            !std::fs::read_to_string(dir.join("hosts.json"))
                .unwrap()
                .contains("fixture-code-")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn mapping_revision_selects_exact_rows_and_rechecks_the_saved_inventory() {
        let dir = scratch("csv-mapping");
        let book = book_in(&dir).await;
        let import = CsvImport::default();
        let source: Arc<str> = "Name,Node,Endpoint,User,Port,Group,Password\nweb,wrong,web.example,deployer,2222,prod/west,private-fixture\nweb,wrong,other.example,u,22,,hidden\ndb,other,db.example,u,22,,hidden\nbroken,wrong,x,u,bad,,hidden\n".into();
        let first = {
            let mut session = import.0.lock().await;
            prepare(&mut session, &book, Arc::clone(&source), None)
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
            prepare(&mut session, &book, source, Some(fields))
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
            web.settings.user.as_ref().map(|u| u.as_str()),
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
