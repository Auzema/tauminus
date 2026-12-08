// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use crate::hosts::Hosts;
use crate::ipc::{CommandError, ErrorCode};
use serde::Serialize;
use specta::Type;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauminus_pty::transfer_recovery::LocalSwap;
use tauminus_ssh::RemoteSwapInfo;
use tauri::State;

/// A retry uses the same remote journal filename and a fresh original location.
struct AtPath {
    path: PathBuf,
    original: Option<Original>,
    legacy_host: bool,
}

pub(crate) struct AtStartup {
    directory: PathBuf,
    records: Result<(Arc<[AtPath]>, bool), String>,
}

impl AtStartup {
    pub(crate) fn capture(directory: PathBuf) -> Self {
        let records = records(&directory, 256, 16_384).map_err(|e| e.to_string());
        Self { directory, records }
    }
}

#[derive(PartialEq, Eq)]
enum Original {
    Local(PathBuf),
    Remote { aside: String, login: String },
}

enum Record {
    Local(LocalSwap),
    Remote(RemoteSwapInfo),
    Unreadable,
}

impl Record {
    fn read(path: &Path, hosts: &[String]) -> Option<Self> {
        if path.extension().is_some_and(|ext| ext == "local-swap") {
            match LocalSwap::read(path) {
                Ok(swap) => Some(Self::Local(swap)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(_) => Some(Self::Unreadable),
            }
        } else {
            match tauminus_ssh::read_remote_swap_info(path, hosts) {
                Ok(Some(swap)) => Some(Self::Remote(swap)),
                Ok(None) => None,
                Err(_) => Some(Self::Unreadable),
            }
        }
    }

    fn original(&self) -> Option<Original> {
        match self {
            Self::Local(swap) => Some(Original::Local(swap.original.clone())),
            Self::Remote(swap) => Some(Original::Remote {
                aside: swap.original.clone(),
                login: swap.login.clone(),
            }),
            Self::Unreadable => None,
        }
    }
}

#[derive(Debug, Serialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum TransferRecoveryView {
    Local {
        record: String,
        destination: String,
        original: String,
        published: bool,
    },
    Remote {
        record: String,
        host: String,
        destination: String,
        original: String,
        published: bool,
    },
    UnavailableHost {
        host: Option<String>,
        destination: String,
        original: String,
        record: String,
        published: bool,
    },
    Unreadable {
        record: String,
    },
    More {
        directory: String,
    },
}

fn records(
    state: &Path,
    max_records: usize,
    max_entries: usize,
) -> io::Result<(Arc<[AtPath]>, bool)> {
    let listing = match std::fs::read_dir(state) {
        Ok(listing) => listing,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok((Arc::default(), false)),
        Err(err) => return Err(err),
    };
    let mut rows = Vec::new();
    let mut more = false;
    for (i, entry) in listing.enumerate() {
        if i == max_entries {
            more = true;
            break;
        }
        let path = entry?.path();
        if !matches!(
            path.extension().and_then(|v| v.to_str()),
            Some("swap" | "local-swap")
        ) {
            continue;
        }
        if rows.len() == max_records {
            more = true;
            break;
        }
        if let Some(record) = Record::read(&path, &[]) {
            rows.push(AtPath {
                path,
                legacy_host: matches!(&record, Record::Remote(swap) if swap.host.is_none()),
                original: record.original(),
            });
        }
    }
    rows.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((rows.into(), more))
}

/// Lists device-local evidence after a restart. Opening the transfer queue never
/// logs in to a host, restores a file, removes a backup or modifies a journal.
#[tauri::command]
#[specta::specta]
pub(crate) async fn transfer_recovery(
    state: State<'_, AtStartup>,
    hosts: State<'_, Hosts>,
) -> Result<Vec<TransferRecoveryView>, CommandError> {
    let failed = |error: String| CommandError::new(ErrorCode::StoreFailed, error);
    let (records, more) = state.records.clone().map_err(failed)?;
    let available = hosts.book().ok();
    let names: Vec<String> = if records.iter().any(|entry| entry.legacy_host)
        && let Some(book) = available
    {
        book.reading()
            .await
            .hosts()
            .map(|h| h.id.to_string())
            .collect()
    } else {
        Vec::new()
    };
    let current = tokio::task::spawn_blocking(move || {
        let mut current = Vec::new();
        for entry in records.iter() {
            if let Some(record) = Record::read(&entry.path, &names)
                && (matches!(&record, Record::Unreadable) || record.original() == entry.original)
                && !matches!(&record, Record::Local(swap) if swap.original_missing())
            {
                current.push((entry.path.display().to_string(), record));
            }
        }
        current
    })
    .await
    .map_err(|e| failed(e.to_string()))?;
    let user = crate::ssh::local_user()
        .ok()
        .and_then(|v| tauminus_domain::UserName::parse(&v).ok());
    let mut output = Vec::new();
    for (journal, record) in current {
        let item = match record {
            Record::Unreadable => TransferRecoveryView::Unreadable { record: journal },
            Record::Local(swap) => TransferRecoveryView::Local {
                record: journal,
                destination: swap.destination.display().to_string(),
                original: swap.original.display().to_string(),
                published: swap.published,
            },
            Record::Remote(swap) => {
                let id = swap
                    .host
                    .as_deref()
                    .and_then(|s| tauminus_domain::HostId::parse(s).ok());
                let account = if let (Some(host), Some(book), Some(user)) =
                    (id.as_ref(), available, user.as_ref())
                {
                    tauminus_app::saved_replacement_account(book, host, user)
                        .await
                        .as_deref()
                        == Some(swap.login.as_str())
                } else {
                    false
                };
                match swap.host {
                    Some(host) if account => TransferRecoveryView::Remote {
                        record: journal,
                        host,
                        destination: swap.destination,
                        original: swap.original,
                        published: swap.published,
                    },
                    host => TransferRecoveryView::UnavailableHost {
                        host,
                        destination: swap.destination,
                        original: swap.original,
                        record: journal,
                        published: swap.published,
                    },
                }
            }
        };
        output.push(item);
    }
    if more {
        output.push(TransferRecoveryView::More {
            directory: state.directory.display().to_string(),
        });
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::{AtStartup, records};
    use tauri::Manager as _;

    #[test]
    fn transfer_recovery_stops_scanning_unrelated_entries_at_the_startup_limit() {
        let (app, _scratch) = crate::ipc_tests::app("transfer-recovery-scan-limit");
        let directory = app.state::<AtStartup>().directory.join("scan");
        std::fs::create_dir_all(&directory).unwrap();
        for name in ["first.part", "second.part", "third.part"] {
            std::fs::write(directory.join(name), []).unwrap();
        }
        let (found, more) = records(&directory, 256, 2).unwrap();
        assert!(found.is_empty());
        assert!(more);
        let (found, more) = records(&directory, 256, 3).unwrap();
        assert!(found.is_empty());
        assert!(!more);
    }
}
