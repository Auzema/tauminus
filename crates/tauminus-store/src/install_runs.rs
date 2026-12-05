// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The runs of installs in the `install_runs` table of `state.db` (ADR 0042 amendment, ADR 0043).
//!
//! The writer decodes its own output and compares it with the run before it stores a row: a row
//! this build cannot read back as the same run is never written. The reader refuses a row the
//! writer would never write, so a damaged row reads as an unreadable record, which locks installs
//! instead of being guessed at. The row holds no log text.

use std::sync::Arc;

use tauminus_app::host_install::{InstallRuns, RunPhase, RunRecord, StoredOutcome, StoredRun};
use tauminus_app::ports::BoxFuture;
use tauminus_app::state::{InstallRunRecord, StateStore};
use tauminus_domain::host_install::{InstallRuntime, Interruption};
use tauminus_domain::{HostId, HostRef};

pub struct StateInstallRuns {
    state: Arc<dyn StateStore>,
}

impl std::fmt::Debug for StateInstallRuns {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StateInstallRuns").finish_non_exhaustive()
    }
}

impl StateInstallRuns {
    pub fn new(state: Arc<dyn StateStore>) -> Self {
        Self { state }
    }
}

fn host_key(host: &HostRef) -> String {
    match host {
        HostRef::Local => "local".to_owned(),
        HostRef::Saved(id) => format!("ssh:{}", id.as_str()),
    }
}

fn parse_host(key: &str) -> Option<HostRef> {
    match key.strip_prefix("ssh:") {
        Some(id) => HostId::parse(id).ok().map(HostRef::Saved),
        None => (key == "local").then_some(HostRef::Local),
    }
}

fn phase_text(phase: RunPhase) -> &'static str {
    match phase {
        RunPhase::Running => "running",
        // An interrupted run whose installer is gone is a held row that carries its outcome.
        RunPhase::Held | RunPhase::AwaitingCheck => "held",
        RunPhase::Ended => "ended",
    }
}

fn outcome_text(outcome: StoredOutcome) -> &'static str {
    match outcome {
        StoredOutcome::Succeeded => "succeeded",
        StoredOutcome::Failed => "failed",
        StoredOutcome::Interrupted => "interrupted",
    }
}

fn encode(run: &StoredRun) -> Option<InstallRunRecord> {
    let record = &run.record;
    Some(InstallRunRecord {
        id: record.id.clone(),
        host_id: host_key(&record.host),
        runtime: record.runtime.id().to_owned(),
        account: record.account.clone(),
        argv: serde_json::to_string(&record.argv).ok()?,
        argv_digest: record.digest.clone(),
        binding: record.binding.clone(),
        endpoint: record.endpoint.clone(),
        programs: record.programs.clone(),
        recovery: record.recovery.clone(),
        step_token: record.step_token.clone(),
        step_sent_ms: record.step_sent_ms.map(i64::try_from).transpose().ok()?,
        dispatched_ms: record.dispatched_ms.map(i64::try_from).transpose().ok()?,
        root: record.root,
        started_ms: i64::try_from(record.started_ms).ok()?,
        ended_ms: run.ended_ms.map(i64::try_from).transpose().ok()?,
        phase: phase_text(run.phase).to_owned(),
        outcome: run.outcome.map(|o| outcome_text(o).to_owned()),
        why: run.why.map(|w| w.id().to_owned()),
        inherits_since_ms: record
            .inherits_since_ms
            .map(i64::try_from)
            .transpose()
            .ok()?,
    })
}

fn decode(row: &InstallRunRecord) -> Option<StoredRun> {
    row.check().ok()?;
    let phase = match (row.phase.as_str(), row.outcome.is_some()) {
        ("running", _) => RunPhase::Running,
        ("held", false) => RunPhase::Held,
        ("held", true) => RunPhase::AwaitingCheck,
        ("ended", _) => RunPhase::Ended,
        _ => return None,
    };
    let outcome = match row.outcome.as_deref() {
        None => None,
        Some("succeeded") => Some(StoredOutcome::Succeeded),
        Some("failed") => Some(StoredOutcome::Failed),
        Some("interrupted") => Some(StoredOutcome::Interrupted),
        Some(_) => return None,
    };
    Some(StoredRun {
        record: RunRecord {
            id: row.id.clone(),
            host: parse_host(&row.host_id)?,
            runtime: InstallRuntime::parse(&row.runtime)?,
            account: row.account.clone(),
            argv: serde_json::from_str(&row.argv).ok()?,
            digest: row.argv_digest.clone(),
            binding: row.binding.clone(),
            endpoint: row.endpoint.clone(),
            programs: row.programs.clone(),
            recovery: row.recovery.clone(),
            step_token: row.step_token.clone(),
            step_sent_ms: row.step_sent_ms.map(u64::try_from).transpose().ok()?,
            dispatched_ms: row.dispatched_ms.map(u64::try_from).transpose().ok()?,
            root: row.root,
            started_ms: u64::try_from(row.started_ms).ok()?,
            inherits_since_ms: row.inherits_since_ms.map(u64::try_from).transpose().ok()?,
        },
        phase,
        outcome,
        ended_ms: row.ended_ms.map(u64::try_from).transpose().ok()?,
        why: match row.why.as_deref() {
            None => None,
            Some(why) => Some(Interruption::parse(why)?),
        },
    })
}

impl InstallRuns for StateInstallRuns {
    fn put(&self, run: StoredRun) -> BoxFuture<'_, Result<(), ()>> {
        Box::pin(async move {
            // Decode what is about to be written and compare: only a row that reads back as
            // this run is stored.
            let row = encode(&run).ok_or(())?;
            if decode(&row).as_ref() != Some(&run) {
                return Err(());
            }
            self.state.put_install_run(row).await.map_err(|_| ())
        })
    }

    fn put_all(&self, runs: Vec<StoredRun>) -> BoxFuture<'_, Result<(), ()>> {
        Box::pin(async move {
            let rows = runs
                .iter()
                .map(|run| {
                    let row = encode(run).ok_or(())?;
                    (decode(&row).as_ref() == Some(run))
                        .then_some(row)
                        .ok_or(())
                })
                .collect::<Result<Vec<_>, ()>>()?;
            self.state.put_install_runs(rows).await.map_err(|_| ())
        })
    }

    fn delete_host(&self, host: &HostRef) -> BoxFuture<'_, Result<(), ()>> {
        let key = host_key(host);
        Box::pin(async move {
            self.state
                .delete_install_runs(key)
                .await
                .map(drop)
                .map_err(|_| ())
        })
    }

    fn open(&self) -> BoxFuture<'_, Result<Vec<StoredRun>, ()>> {
        Box::pin(async move {
            let rows = self.state.open_install_runs().await.map_err(|_| ())?;
            rows.iter().map(|row| decode(row).ok_or(())).collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauminus_app::state::MemoryStateStore;

    fn run(id: &str, phase: RunPhase) -> StoredRun {
        let ended = phase == RunPhase::Ended;
        let awaiting = phase == RunPhase::AwaitingCheck;
        StoredRun {
            record: RunRecord {
                id: id.into(),
                host: HostRef::Saved(HostId::parse("web").unwrap()),
                runtime: InstallRuntime::Tmux,
                account: "deploy (uid 1000)".into(),
                argv: vec!["'sudo' '-n' 'true'".into(), "it's".into()],
                digest: "d".repeat(64),
                binding: Some("b1".into()),
                root: true,
                started_ms: 1_700_000_000_000,
                inherits_since_ms: None,
                endpoint: "ops@web.example:22".into(),
                programs: "apt|apt-get|dpkg|/usr/bin/apt-get".into(),
                recovery: String::new(),
                step_token: String::new(),
                step_sent_ms: None,
                dispatched_ms: None,
            },
            phase,
            outcome: if awaiting {
                Some(StoredOutcome::Interrupted)
            } else {
                ended.then_some(StoredOutcome::Failed)
            },
            ended_ms: (ended || awaiting).then_some(1_700_000_001_000),
            why: awaiting.then_some(Interruption::Cancelled),
        }
    }

    fn adapter() -> (StateInstallRuns, Arc<MemoryStateStore>) {
        let store = Arc::new(MemoryStateStore::default());
        (
            StateInstallRuns::new(Arc::clone(&store) as Arc<dyn StateStore>),
            store,
        )
    }

    #[tokio::test]
    async fn a_run_reads_back_as_the_run_that_was_written() {
        let (runs, _) = adapter();
        runs.put(run("a", RunPhase::Running)).await.unwrap();
        runs.put(run("b", RunPhase::Held)).await.unwrap();
        runs.put(run("c", RunPhase::Ended)).await.unwrap();
        let open = runs.open().await.unwrap();
        assert_eq!(
            open,
            vec![run("a", RunPhase::Running), run("b", RunPhase::Held)]
        );
        // The same id moves on.
        runs.put(run("a", RunPhase::Ended)).await.unwrap();
        runs.put(run("d", RunPhase::Ended)).await.unwrap();
        assert_eq!(runs.open().await.unwrap(), vec![run("b", RunPhase::Held)]);
    }

    #[tokio::test]
    async fn a_run_that_would_not_read_back_the_same_is_never_written() {
        let (runs, store) = adapter();
        // A time the row cannot hold, and an ended run with no outcome.
        let mut huge = run("a", RunPhase::Running);
        huge.record.started_ms = u64::MAX;
        assert_eq!(runs.put(huge).await, Err(()));
        let mut open_with_outcome = run("b", RunPhase::Running);
        open_with_outcome.outcome = Some(StoredOutcome::Failed);
        assert_eq!(runs.put(open_with_outcome).await, Err(()));
        assert_eq!(store.open_install_runs().await.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn the_time_of_an_inherited_interruption_survives_the_store() {
        let (runs, _) = adapter();
        let mut retry = run("retry", RunPhase::AwaitingCheck);
        retry.record.inherits_since_ms = Some(1_699_999_000_000);
        runs.put(retry.clone()).await.unwrap();
        assert_eq!(runs.open().await.unwrap(), vec![retry]);
    }

    #[tokio::test]
    async fn runs_written_together_are_stored_together_or_not_at_all() {
        let (runs, store) = adapter();
        runs.put(run("old", RunPhase::AwaitingCheck)).await.unwrap();
        // A superseding write: the new run opens and the old one closes in one step.
        runs.put_all(vec![
            run("new", RunPhase::Running),
            run("old", RunPhase::Ended),
        ])
        .await
        .unwrap();
        assert_eq!(
            runs.open().await.unwrap(),
            vec![run("new", RunPhase::Running)]
        );
        // One run that would not read back as written refuses the whole write.
        let mut huge = run("x", RunPhase::Running);
        huge.record.started_ms = u64::MAX;
        assert_eq!(
            runs.put_all(vec![run("y", RunPhase::Running), huge]).await,
            Err(())
        );
        assert_eq!(store.open_install_runs().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_damaged_row_makes_the_whole_record_unreadable() {
        let (runs, store) = adapter();
        runs.put(run("a", RunPhase::Running)).await.unwrap();
        // A row another build or a damaged file left: a host this build cannot name.
        let mut row = encode(&run("b", RunPhase::Running)).unwrap();
        row.host_id = "somewhere-else".into();
        store.put_install_run(row).await.unwrap();
        assert_eq!(runs.open().await, Err(()));
        let mut row = encode(&run("c", RunPhase::Running)).unwrap();
        row.id = "c".into();
        row.argv = "not json".into();
        store.delete_install_runs("ssh:web".into()).await.unwrap();
        store.put_install_run(row).await.unwrap();
        assert_eq!(runs.open().await, Err(()));
    }

    #[tokio::test]
    async fn the_rows_of_a_deleted_host_go_and_the_others_stay() {
        let store = Arc::new(MemoryStateStore::default());
        let runs = StateInstallRuns::new(Arc::clone(&store) as Arc<dyn StateStore>);
        let mut other = run("b", RunPhase::Held);
        other.record.host = HostRef::Saved(HostId::parse("db").unwrap());
        runs.put(run("a", RunPhase::Held)).await.unwrap();
        runs.put(other).await.unwrap();
        runs.delete_host(&HostRef::Saved(HostId::parse("web").unwrap()))
            .await
            .unwrap();
        let open = runs.open().await.unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].record.id, "b");
    }
}
