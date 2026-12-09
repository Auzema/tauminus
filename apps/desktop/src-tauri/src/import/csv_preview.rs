// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A picked CSV stays in this process. Only the mapped host properties reach the
//! renderer, and confirmation names exactly one mapping and its selected rows.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde::Serialize;
use specta::Type;
use tauminus_app::ports::ConfigHost;
use tauminus_app::{ConfigState, HostBook, HostBookError};
use tauminus_import::Parsed;
use tauminus_import::csv::{self, CsvField};
use tauri::State;
use tokio::sync::Mutex;
use tokio::time::{Instant, timeout_at};

use super::{IMPORT_LIMIT, ImportKind, MAX_FILE, blocking, decode, pick, read_capped, timed_out};
use crate::hosts::{Hosts, ImportResult, import_result_listing, is_bidi_control, listed};
use crate::ipc::{CommandError, ErrorCode};
use crate::zmodem::Choosing;

const MAX_LISTED: usize = tauminus_domain::MAX_HOSTS;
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
    entries: Vec<ConfigHost>,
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
    port: u16,
    group: Vec<String>,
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
    let (columns, mut parsed) = blocking(move || {
        let (header, _) = csv::headers(&text);
        let fields = fields.unwrap_or_else(|| csv::suggested(&header));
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
                    field,
                    locked: csv::sensitive(name),
                }
            })
            .collect();
        Ok::<_, CommandError>((columns, parsed))
    })
    .await??;
    let omitted_columns = parsed.omitted_columns;
    let omitted_rows = parsed.omitted_rows + parsed.hosts.len().saturating_sub(MAX_LISTED);
    parsed.hosts.truncate(MAX_LISTED);
    let states = book.file_import_states(&parsed.hosts).await?;
    let rows: Vec<_> = parsed
        .hosts
        .iter()
        .zip(states)
        .zip(parsed.source_items)
        .map(|((entry, state), source_item)| CsvRow {
            source_item: size(source_item),
            name: shown(&entry.alias),
            address: shown(&entry.hostname),
            user: entry.user.as_deref().map(shown),
            port: entry.port.unwrap_or(22),
            group: entry.folder.iter().map(|s| shown(s)).collect(),
            problem: match state {
                ConfigState::New => None,
                ConfigState::Added(_) => Some("already saved".into()),
                ConfigState::Problem(reason) => Some(shown(&reason)),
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
        entries: parsed.hosts,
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
    for (at, (entry, row)) in pending.entries.iter().zip(&pending.rows).enumerate() {
        if indices.contains(&at) {
            selected_rows.insert(entry.alias.as_str(), row.source_item);
            picked.push(entry.clone());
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
    let source = Parsed::new(GROUP, "selected CSV rows".into(), picked);
    let (mut report, _) = book
        .import_by(&source, deadline)
        .await
        .map_err(|error| match error {
            HostBookError::TimedOut => timed_out(),
            other => other.into(),
        })?;
    for (alias, reason) in &mut report.skipped {
        if let Some(at) = selected_rows.get(alias.as_str()) {
            *reason = format!("item {at}: {reason}");
        }
    }
    report.skipped.extend(skipped);
    let result = CsvImported {
        result: import_result_listing(report, listed(book), MAX_LISTED),
        ignored_fields: pending.ignored.clone(),
        omitted_columns: size(pending.omitted_columns),
        omitted_rows: size(pending.omitted_rows),
    };
    session.pending = None;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::tests::{book_in, scratch};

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
