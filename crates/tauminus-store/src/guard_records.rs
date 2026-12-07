// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The record of a guard helper install in `state.db` (ADR 0042, "guard
//! helper records"): the user's yes, written before the first byte reaches the
//! host, and how the install ended.
//!
//! One row per host, keyed `guard-helper.install.<host id>` in the device
//! settings, replaced by the next install of that host. The row names the host,
//! the version, the SHA-256 of the helper bundled with the app, the account,
//! the path and the steps shown, and holds no file contents and no secret. It is
//! device state: it never syncs.
//!
//! The ADR names an `install_runs` row with the runtime `guard-helper`. That
//! table belongs to the tmux install machine, which reads every open row at
//! start and treats one it cannot read as a reason to lock all installs; a helper
//! row in it would lock the other installs after a stop mid-upload. The settings
//! store has no such reader, so the record lives here, with the same fields.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauminus_app::guard_broker::{
    ConsentRecord, GuardRecords, RecordError, RunOutcome, Unsupported,
};
use tauminus_app::ports::BoxFuture;
use tauminus_app::state::StateStore;
use tauminus_domain::HostId;

/// The settings key prefix of the rows.
const PREFIX: &str = "guard-helper.install.";
/// The prefix of the row that keeps a home observed unable to run the helper.
const UNSUPPORTED: &str = "guard-helper.unsupported.";

/// What the row of a noexec home holds: no secret, no text of the host.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Mark {
    binding: String,
    account: String,
    version: String,
    path: String,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Row {
    id: String,
    host: String,
    account: String,
    version: String,
    sha256: String,
    path: String,
    steps: Vec<String>,
    steps_digest: String,
    started_ms: u64,
    /// `succeeded` or `failed` once the install ended.
    outcome: Option<String>,
}

pub struct StateGuardRecords {
    state: Arc<dyn StateStore>,
}

impl std::fmt::Debug for StateGuardRecords {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StateGuardRecords").finish_non_exhaustive()
    }
}

impl StateGuardRecords {
    #[must_use]
    pub fn new(state: Arc<dyn StateStore>) -> Self {
        Self { state }
    }
}

fn key(host: &HostId) -> String {
    format!("{PREFIX}{}", host.as_str())
}

impl GuardRecords for StateGuardRecords {
    fn mark_unsupported<'a>(
        &'a self,
        host: &'a HostId,
        mark: Unsupported,
    ) -> BoxFuture<'a, Result<(), RecordError>> {
        Box::pin(async move {
            let text = serde_json::to_string(&Mark {
                binding: mark.binding,
                account: mark.account,
                version: mark.version,
                path: mark.path,
            })
            .map_err(|_| RecordError)?;
            self.state
                .put_setting(format!("{UNSUPPORTED}{}", host.as_str()), text)
                .await
                .map_err(|_| RecordError)
        })
    }

    fn unsupported<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Option<Unsupported>> {
        Box::pin(async move {
            let text = self
                .state
                .setting(format!("{UNSUPPORTED}{}", host.as_str()))
                .await
                .ok()??;
            let mark: Mark = serde_json::from_str(&text).ok()?;
            Some(Unsupported {
                binding: mark.binding,
                account: mark.account,
                version: mark.version,
                path: mark.path,
            })
        })
    }

    fn clear_unsupported<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Result<(), RecordError>> {
        Box::pin(async move {
            self.state
                .delete_setting(format!("{UNSUPPORTED}{}", host.as_str()))
                .await
                .map(drop)
                .map_err(|_| RecordError)
        })
    }

    fn begin(&self, record: ConsentRecord) -> BoxFuture<'_, Result<(), RecordError>> {
        Box::pin(async move {
            let row = Row {
                id: record.id,
                host: record.host.as_str().to_owned(),
                account: record.account,
                version: record.version,
                sha256: record.sha256,
                path: record.path,
                steps: record.steps,
                steps_digest: record.steps_digest,
                started_ms: record.started_ms,
                outcome: None,
            };
            let text = serde_json::to_string(&row).map_err(|_| RecordError)?;
            self.state
                .put_setting(key(&record.host), text)
                .await
                .map_err(|_| RecordError)
        })
    }

    fn finish<'a>(
        &'a self,
        host: &'a HostId,
        id: &'a str,
        outcome: RunOutcome,
    ) -> BoxFuture<'a, Result<(), RecordError>> {
        Box::pin(async move {
            let key = key(host);
            let text = self
                .state
                .setting(key.clone())
                .await
                .map_err(|_| RecordError)?
                .ok_or(RecordError)?;
            let mut row: Row = serde_json::from_str(&text).map_err(|_| RecordError)?;
            // Another install of the host replaced the row: this one's end is
            // not written over it.
            if row.id != id {
                return Err(RecordError);
            }
            row.outcome = Some(
                match outcome {
                    RunOutcome::Succeeded => "succeeded",
                    RunOutcome::Failed => "failed",
                }
                .to_owned(),
            );
            let text = serde_json::to_string(&row).map_err(|_| RecordError)?;
            self.state
                .put_setting(key, text)
                .await
                .map_err(|_| RecordError)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauminus_app::state::MemoryStateStore;

    fn record(id: &str, host: &str) -> ConsentRecord {
        ConsentRecord {
            id: id.to_owned(),
            host: HostId::parse(host).unwrap(),
            account: "1000".to_owned(),
            version: "0.5.1".to_owned(),
            sha256: "ab".repeat(32),
            path: "/home/a/.local/share/tauminus/guard/0.5.1/tauminus-guard".to_owned(),
            steps: vec!["mkdir /home/a/.local (when missing)".to_owned()],
            steps_digest: "cd".repeat(32),
            started_ms: 1_700_000_000_000,
        }
    }

    fn adapter() -> (StateGuardRecords, Arc<MemoryStateStore>) {
        let store = Arc::new(MemoryStateStore::default());
        (
            StateGuardRecords::new(Arc::clone(&store) as Arc<dyn StateStore>),
            store,
        )
    }

    async fn row(store: &MemoryStateStore, host: &str) -> Row {
        let text = store
            .setting(format!("{PREFIX}{host}"))
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }

    #[tokio::test]
    async fn the_consent_is_stored_with_what_it_names_and_then_closed() {
        let (records, store) = adapter();
        records.begin(record("a1", "web")).await.unwrap();
        let begun = row(&store, "web").await;
        assert_eq!(begun.host, "web");
        assert_eq!(begun.version, "0.5.1");
        assert_eq!(begun.sha256, "ab".repeat(32));
        assert_eq!(begun.account, "1000");
        assert_eq!(begun.outcome, None);
        let host = HostId::parse("web").unwrap();
        records
            .finish(&host, "a1", RunOutcome::Succeeded)
            .await
            .unwrap();
        assert_eq!(
            row(&store, "web").await.outcome.as_deref(),
            Some("succeeded")
        );
    }

    #[tokio::test]
    async fn another_installs_row_is_not_closed_by_this_one() {
        let (records, store) = adapter();
        let host = HostId::parse("web").unwrap();
        records.begin(record("a1", "web")).await.unwrap();
        records.begin(record("a2", "web")).await.unwrap();
        assert!(
            records
                .finish(&host, "a1", RunOutcome::Failed)
                .await
                .is_err()
        );
        assert_eq!(row(&store, "web").await.id, "a2");
        assert_eq!(row(&store, "web").await.outcome, None);
        // A host with no row has nothing to close.
        assert!(
            records
                .finish(&HostId::parse("db").unwrap(), "a1", RunOutcome::Failed)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn the_rows_of_two_hosts_are_apart() {
        let (records, store) = adapter();
        records.begin(record("a1", "web")).await.unwrap();
        records.begin(record("b1", "db")).await.unwrap();
        assert_eq!(row(&store, "web").await.id, "a1");
        assert_eq!(row(&store, "db").await.id, "b1");
    }

    #[tokio::test]
    async fn a_store_that_refuses_the_row_refuses_the_consent() {
        let (records, _store) = adapter();
        let mut big = record("a1", "web");
        big.steps = vec!["x".repeat(20_000)];
        assert_eq!(records.begin(big).await, Err(RecordError));
    }

    #[tokio::test]
    async fn a_noexec_home_is_kept_per_host_replaced_and_cleared() {
        let (records, _store) = adapter();
        let web = HostId::parse("web").unwrap();
        let db = HostId::parse("db").unwrap();
        let mark = |account: &str| Unsupported {
            binding: "a1b2".to_owned(),
            account: account.to_owned(),
            version: "0.5.1".to_owned(),
            path: "/home/a/.local/share/tauminus/guard/0.5.1/tauminus-guard".to_owned(),
        };
        assert_eq!(records.unsupported(&web).await, None);
        records.mark_unsupported(&web, mark("1000")).await.unwrap();
        assert_eq!(records.unsupported(&web).await, Some(mark("1000")));
        assert_eq!(records.unsupported(&db).await, None);
        // A retry that finds it again replaces the row.
        records.mark_unsupported(&web, mark("1001")).await.unwrap();
        assert_eq!(records.unsupported(&web).await, Some(mark("1001")));
        records.clear_unsupported(&web).await.unwrap();
        assert_eq!(records.unsupported(&web).await, None);
        // Clearing what is not there is not an error.
        records.clear_unsupported(&web).await.unwrap();
    }
}
