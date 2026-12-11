// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Condvar;

use tauminus_domain::SessionMeta;
use tokio::sync::mpsc;

use super::*;
use crate::SessionConfig;
use crate::ports::{
    OutputSink, SinkClosed, TerminalEvent, TerminalInput, TerminalStream, Terminator,
};
use crate::vault::tests::{secret, vault};

/// Keeps recordings in memory, as written; a gate can hold the writer.
#[derive(Default)]
struct MemoryStore {
    written: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    finished: Arc<Mutex<HashMap<String, RecordingMeta>>>,
    sealed_to: Mutex<Vec<[u8; 32]>>,
    gate: Arc<(Mutex<bool>, Condvar)>,
    next: Mutex<u32>,
}

impl MemoryStore {
    fn hold(&self, held: bool) {
        let (lock_, cv) = &*self.gate;
        *lock(lock_) = held;
        cv.notify_all();
    }

    fn text(&self, id: &str) -> String {
        String::from_utf8(lock(&self.written).get(id).cloned().unwrap_or_default()).unwrap()
    }
}

struct MemorySink {
    id: String,
    written: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    finished: Arc<Mutex<HashMap<String, RecordingMeta>>>,
    gate: Arc<(Mutex<bool>, Condvar)>,
}

impl RecordingSink for MemorySink {
    fn write(&mut self, lines: &[u8]) -> Result<(), String> {
        let (held, cv) = &*self.gate;
        let mut held = lock(held);
        while *held {
            held = cv.wait(held).unwrap();
        }
        lock(&self.written)
            .entry(self.id.clone())
            .or_default()
            .extend_from_slice(lines);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn finish(self: Box<Self>, meta: &RecordingMeta) -> Result<(), String> {
        lock(&self.finished).insert(self.id.clone(), meta.clone());
        Ok(())
    }
}

impl RecordingStore for MemoryStore {
    fn new_id(&self) -> String {
        let mut next = lock(&self.next);
        *next += 1;
        format!("r{next}")
    }

    fn create(
        &self,
        meta: &RecordingMeta,
        public: &[u8; 32],
    ) -> Result<Box<dyn RecordingSink>, String> {
        lock(&self.sealed_to).push(*public);
        Ok(Box::new(MemorySink {
            id: meta.id.clone(),
            written: Arc::clone(&self.written),
            finished: Arc::clone(&self.finished),
            gate: Arc::clone(&self.gate),
        }))
    }

    fn create_import(
        &self,
        meta: &RecordingMeta,
        public: &[u8; 32],
    ) -> Result<Box<dyn RecordingSink>, String> {
        self.create(meta, public)
    }

    fn list(&self) -> Result<Vec<RecordingMeta>, String> {
        Ok(lock(&self.finished).values().cloned().collect())
    }

    fn read(
        &self,
        id: &str,
        _secret: &[u8; 32],
        each: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<bool, String> {
        each(&lock(&self.written).get(id).cloned().unwrap_or_default());
        Ok(true)
    }

    fn delete(&self, id: &str) -> Result<bool, String> {
        Ok(lock(&self.written).remove(id).is_some())
    }

    fn delete_scope(&self, scope: &RecordingScope) -> Result<RecordingDeletion, String> {
        let mut finished = lock(&self.finished);
        let mut written = lock(&self.written);
        let before = finished.len();
        finished.retain(|id, meta| {
            let keep = !scope.matches(meta.host.as_deref(), meta.session.as_deref());
            if !keep {
                written.remove(id);
            }
            keep
        });
        Ok(RecordingDeletion {
            deleted: before - finished.len(),
            active: 0,
            unclassified: 0,
        })
    }

    fn save_checkpoints(&self, _: &str, _: &[u8; 32], _: &[u8]) -> Result<(), String> {
        Ok(())
    }

    fn checkpoints(&self, _: &str, _: &[u8; 32]) -> Result<Option<Vec<u8>>, String> {
        Ok(None)
    }

    fn save_bookmarks(&self, _: &str, _: &[u8; 32], _: &[Bookmark]) -> Result<(), String> {
        Ok(())
    }

    fn bookmarks(&self, _: &str, _: &[u8; 32]) -> Result<Vec<Bookmark>, String> {
        Ok(Vec::new())
    }
}

struct Quiet;

impl OutputSink for Quiet {
    fn send_output(&self, _: Vec<u8>) -> Result<(), SinkClosed> {
        Ok(())
    }

    fn send_exit(&self, _: Option<u32>) {}
}

struct Nothing;

impl Terminator for Nothing {
    fn terminate(&self) {}
}

/// A session whose output the test sends.
fn session(sessions: &SessionManager) -> (SessionId, mpsc::Sender<TerminalEvent>) {
    let (id, events, mut input) = session_with_input(sessions);
    tokio::spawn(async move { while input.recv().await.is_some() {} });
    (id, events)
}

fn session_with_input(
    sessions: &SessionManager,
) -> (
    SessionId,
    mpsc::Sender<TerminalEvent>,
    mpsc::Receiver<TerminalInput>,
) {
    let (events_tx, events) = mpsc::channel(64);
    let (input, input_rx) = mpsc::channel(64);
    let id = sessions.attach(
        sessions.reserve().unwrap(),
        TerminalStream {
            input,
            events,
            terminator: Box::new(Nothing),
        },
        Quiet,
        SessionMeta::local(),
    );
    (id, events_tx, input_rx)
}

fn size() -> TerminalSize {
    TerminalSize::new(100, 30).unwrap()
}

async fn wait_for(mut done: impl FnMut() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out");
}

#[tokio::test]
async fn personal_import_requires_at_least_two_columns_in_headers_and_resizes() {
    let (_, vault) = vault();
    vault
        .create(secret("ordinary fixture password"))
        .await
        .unwrap();
    let store = Arc::new(MemoryStore::default());
    let recordings = Recordings::new(
        Arc::clone(&store) as Arc<dyn RecordingStore>,
        vault,
        Arc::new(SessionManager::new(SessionConfig::default())),
    );
    for (cast, reason) in [
        (
            r#"{"version":2,"width":1,"height":3}"#,
            "invalid terminal size",
        ),
        (
            "{\"version\":2,\"width\":80,\"height\":24}\n[1,\"r\",\"1x3\"]",
            "invalid resize event",
        ),
    ] {
        assert!(matches!(
            recordings.import_cast(cast.as_bytes()).await,
            Err(RecordingError::InvalidCast(message)) if message == reason
        ));
        assert_eq!(store.list().unwrap(), []);
        assert!(lock(&store.written).is_empty());
    }
    let supported = "{\"version\":2,\"width\":2,\"height\":3}\n[1,\"r\",\"2x4\"]";
    let meta = recordings.import_cast(supported.as_bytes()).await.unwrap();
    assert!(meta.complete);
    assert_eq!(meta.duration_ms, 1000);
}

#[tokio::test]
async fn a_recording_is_the_output_as_asciicast_until_stopped() {
    const LOGIN: &str = "fixture-228-recording-input";

    let (_, vault) = vault();
    vault.create(secret("correct horse")).await.unwrap();
    let store = Arc::new(MemoryStore::default());
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let recordings = Recordings::new(
        Arc::clone(&store) as Arc<dyn RecordingStore>,
        Arc::clone(&vault),
        Arc::clone(&sessions),
    );
    let (id, events, mut input_rx) = session_with_input(&sessions);
    let meta = recordings
        .start(
            id,
            size(),
            "db \"prod\"".into(),
            Some("db".into()),
            Some("\u{1b}[Hscreen before".into()),
        )
        .await
        .unwrap();
    // The real fill path sends this input to the writer while the output tap is active.
    sessions.write_secret(id, secret(LOGIN)).await.unwrap();
    let (input, _delivered) = input_rx.recv().await.unwrap().at_writer().unwrap();
    assert!(matches!(input, TerminalInput::Secret(value) if value.as_str() == LOGIN));
    // A character cut between two reads is recorded whole.
    events
        .send(TerminalEvent::Output("ol\u{e9}".as_bytes()[..3].to_vec()))
        .await
        .unwrap();
    events
        .send(TerminalEvent::Output(vec![0xa9, b'\n']))
        .await
        .unwrap();
    wait_for(|| store.text(&meta.id).contains('é')).await;
    sessions
        .resize(id, TerminalSize::new(80, 24).unwrap())
        .await
        .unwrap();
    let stopped = recordings.stop(id).unwrap();
    assert_eq!(stopped.bytes, 5);
    wait_for(|| lock(&store.finished).contains_key(&meta.id)).await;
    let text = store.text(&meta.id);
    assert!(!text.contains(LOGIN));
    let lines: Vec<&str> = text.lines().collect();
    assert!(
        lines[0].starts_with(r#"{"version":2,"width":100,"height":30,"#),
        "{}",
        lines[0]
    );
    assert!(lines[0].contains(r#""title":"db \"prod\"""#));
    // The pump may join the two reads into one event: the text is whole
    // either way.
    let output: String = lines[1..]
        .iter()
        .filter_map(|l| l.split(r#", "o", ""#).nth(1))
        .map(|l| l.trim_end_matches("\"]"))
        .collect();
    // The screen it began from comes first.
    assert_eq!(output, "\\u001b[Hscreen beforeolé\\n");
    assert!(
        lines.last().unwrap().ends_with(r#", "r", "80x24"]"#),
        "{text}"
    );
    let done = lock(&store.finished)[&meta.id].clone();
    assert!(done.complete && !done.truncated);
    // Output after the stop is not recorded.
    events
        .send(TerminalEvent::Output(b"later".to_vec()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!store.text(&meta.id).contains("later"));
    assert_eq!(recordings.recording().len(), 0);
}

#[tokio::test]
async fn a_locked_vault_records_once_its_key_exists_but_plays_back_only_open() {
    let (_, vault) = vault();
    vault.create(secret("correct horse")).await.unwrap();
    vault.lock().await;
    let store = Arc::new(MemoryStore::default());
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let recordings = Recordings::new(
        Arc::clone(&store) as Arc<dyn RecordingStore>,
        Arc::clone(&vault),
        Arc::clone(&sessions),
    );
    let (id, _events) = session(&sessions);
    // The key is made on first use, which needs the vault open.
    assert!(matches!(
        recordings.start(id, size(), "a".into(), None, None).await,
        Err(RecordingError::Vault(VaultError::Locked))
    ));
    vault.unlock(secret("correct horse")).await.unwrap();
    let first = recordings
        .start(id, size(), "a".into(), None, None)
        .await
        .unwrap();
    recordings.stop(id);
    vault.lock().await;
    let again = recordings
        .start(id, size(), "a".into(), None, None)
        .await
        .unwrap();
    // The file is made on the writer thread.
    wait_for(|| lock(&store.sealed_to).len() == 2).await;
    let sealed = lock(&store.sealed_to).clone();
    assert_eq!(sealed[0], sealed[1]);
    assert!(matches!(
        recordings.read(first.id.clone(), |_| true).await,
        Err(RecordingError::Vault(VaultError::Locked))
    ));
    recordings.stop(id);
    assert_ne!(first.id, again.id);
}

#[tokio::test]
async fn a_disk_that_falls_behind_stops_the_recording_not_the_session() {
    let (_, vault) = vault();
    vault.create(secret("correct horse")).await.unwrap();
    let store = Arc::new(MemoryStore::default());
    store.hold(true);
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let recordings = Recordings::new(
        Arc::clone(&store) as Arc<dyn RecordingStore>,
        Arc::clone(&vault),
        Arc::clone(&sessions),
    );
    let (id, _events) = session(&sessions);
    let meta = recordings
        .start(id, size(), "a".into(), None, None)
        .await
        .unwrap();
    let recorder = Arc::clone(lock(&recordings.active).get(&id).unwrap());
    // Far more lines than the queue holds, while the writer is stuck: each
    // call returns at once, as the pump needs.
    let begun = Instant::now();
    for _ in 0..(QUEUE * 3) {
        recorder.output(b"x");
    }
    assert!(begun.elapsed() < Duration::from_secs(1), "the tap waited");
    wait_for(|| {
        recordings
            .recording()
            .first()
            .is_some_and(|(_, m)| m.truncated)
    })
    .await;
    store.hold(false);
    wait_for(|| lock(&store.finished).contains_key(&meta.id)).await;
    let done = lock(&store.finished)[&meta.id].clone();
    assert!(done.truncated);
    assert!(done.bytes < (QUEUE * 3) as u64);
}

#[tokio::test]
async fn the_end_of_a_session_ends_its_recording() {
    let (_, vault) = vault();
    vault.create(secret("correct horse")).await.unwrap();
    let store = Arc::new(MemoryStore::default());
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let recordings = Recordings::new(
        Arc::clone(&store) as Arc<dyn RecordingStore>,
        Arc::clone(&vault),
        Arc::clone(&sessions),
    );
    let (id, events) = session(&sessions);
    let meta = recordings
        .start(id, size(), "a".into(), None, None)
        .await
        .unwrap();
    assert!(matches!(
        recordings.start(id, size(), "a".into(), None, None).await,
        Err(RecordingError::AlreadyRecording)
    ));
    events
        .send(TerminalEvent::Output(b"bye".to_vec()))
        .await
        .unwrap();
    events
        .send(TerminalEvent::Exited { code: Some(0) })
        .await
        .unwrap();
    wait_for(|| lock(&store.finished).contains_key(&meta.id)).await;
    assert!(store.text(&meta.id).contains("bye"));
    assert!(lock(&store.finished)[&meta.id].complete);
    wait_for(|| recordings.recording().is_empty()).await;
}

/// A sink that fails its writes after the first, as a full disk does.
struct FailingSink {
    writes: usize,
    finished: Arc<Mutex<Option<RecordingMeta>>>,
}

impl RecordingSink for FailingSink {
    fn write(&mut self, _lines: &[u8]) -> Result<(), String> {
        self.writes += 1;
        if self.writes > 1 {
            Err("no space left".into())
        } else {
            Ok(())
        }
    }

    fn flush(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn finish(self: Box<Self>, meta: &RecordingMeta) -> Result<(), String> {
        *lock(&self.finished) = Some(meta.clone());
        Ok(())
    }
}

#[tokio::test]
async fn a_disk_that_fails_stops_the_recording_and_says_it_was_cut_short() {
    let finished = Arc::new(Mutex::new(None));
    let recorder = Recorder::start(
        {
            let finished = Arc::clone(&finished);
            Box::new(move || {
                Ok(Box::new(FailingSink {
                    writes: 0,
                    finished,
                }) as Box<dyn RecordingSink>)
            })
        },
        RecordingMeta {
            id: "r1".into(),
            title: "a".into(),
            host: None,
            project: None,
            session: None,
            started_ms: 0,
            duration_ms: 0,
            bytes: 0,
            truncated: false,
            complete: false,
        },
        size(),
        None,
        None,
    )
    .unwrap();
    recorder.output(b"lost");
    wait_for(|| recorder.failed.load(Ordering::Acquire)).await;
    // The next output finds the recording stopped.
    recorder.output(b"more");
    recorder.end();
    wait_for(|| lock(&finished).is_some()).await;
    let meta = lock(&finished).clone().unwrap();
    assert!(meta.truncated, "{meta:?}");
}

#[tokio::test]
async fn a_recording_whose_session_ended_can_be_deleted() {
    let (_, vault) = vault();
    vault.create(secret("correct horse")).await.unwrap();
    let store = Arc::new(MemoryStore::default());
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let recordings = Recordings::new(
        Arc::clone(&store) as Arc<dyn RecordingStore>,
        Arc::clone(&vault),
        Arc::clone(&sessions),
    );
    let (id, events) = session(&sessions);
    let meta = recordings
        .start(id, size(), "a".into(), None, None)
        .await
        .unwrap();
    events
        .send(TerminalEvent::Output(b"bye".to_vec()))
        .await
        .unwrap();
    events
        .send(TerminalEvent::Exited { code: Some(0) })
        .await
        .unwrap();
    wait_for(|| lock(&store.finished).contains_key(&meta.id)).await;
    // Nothing asked which panes record: delete must not think it still does.
    recordings.delete(meta.id.clone()).await.unwrap();
    // And a tap put on a session that ended is refused, not left unended.
    assert!(sessions.set_tap(id, TapKind::Recording, None).is_err());
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one recorded launch with its fake audit, checked decision by decision"
)]
async fn only_the_recorded_launch_receives_durable_decisions_and_observed_tools() {
    use crate::guard_broker::audit::{
        AuditError, GuardAudit, GuardBatch, GuardEvent, GuardEventPhase,
    };
    use crate::ports::BoxFuture;
    use crate::recording::timeline::{RecordedGuard, RecordingAgent, RecordingOrigin};
    use tauminus_domain::{HostId, HostRef, agent_launch::LaunchToken};

    struct Audit(bool);
    impl GuardAudit for Audit {
        fn append(&self, _: GuardBatch) -> BoxFuture<'_, Result<(), AuditError>> {
            Box::pin(async move {
                if self.0 {
                    Ok(())
                } else {
                    Err(AuditError::Failed)
                }
            })
        }
    }
    let (_, vault) = vault();
    vault.create(secret("fixture passphrase")).await.unwrap();
    let store = Arc::new(MemoryStore::default());
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let recordings = Arc::new(Recordings::new(
        Arc::clone(&store) as Arc<dyn RecordingStore>,
        Arc::clone(&vault),
        Arc::clone(&sessions),
    ));
    let (id, _events) = session(&sessions);
    let (other_id, _other_events) = session(&sessions);
    let host = HostRef::Saved(HostId::parse("web").unwrap());
    let launch = LaunchToken::parse("ab12ab12ab12ab12ab12ab12ab12ab12").unwrap();
    let other_launch = LaunchToken::parse("ab34ab34ab34ab34ab34ab34ab34ab34").unwrap();
    // Both renderer-provided labels identify the same project and session.
    let origin = |token: Option<LaunchToken>| RecordingOrigin {
        project: Some("project".into()),
        session: Some("web/one".into()),
        agent: token.map(|launch| RecordingAgent {
            host: host.clone(),
            launch,
        }),
    };
    let earlier = Instant::now();
    let one = recordings
        .start_with_origin(
            id,
            size(),
            "one".into(),
            None,
            None,
            origin(Some(launch.clone())),
        )
        .await
        .unwrap();
    let other = recordings
        .start_with_origin(other_id, size(), "other".into(), None, None, origin(None))
        .await
        .unwrap();
    let at = u64::try_from(one.started_ms).unwrap();
    let bound = Arc::new(AtomicBool::new(true));
    let current = Arc::clone(&bound);
    recordings.bind_guard_stream(move |_, _| current.load(Ordering::Acquire).then_some(id));
    let audit = RecordedGuard::new(Arc::new(Audit(true)), &recordings);
    let broken = RecordedGuard::new(Arc::new(Audit(false)), &recordings);
    let event = |phase, decision: &str| {
        GuardBatch::Call(GuardEvent {
            call_id: None,
            phase,
            time_ms: at,
            host: "web".into(),
            project: Some("project".into()),
            session: Some("web/one".into()),
            agent: Some(launch.as_str().into()),
            command_class: vec![],
            decision: decision.into(),
            policy_revision: None,
            decided_by: "user".into(),
            reason: "policy".into(),
            command: Some("fixture-private-command".into()),
            command_sha256: None,
        })
    };
    let observed = Instant::now();
    recordings.tool_observed(id, &host, &other_launch, observed, "WrongLaunch");
    recordings.tool_observed(id, &HostRef::Local, &launch, observed, "WrongHost");
    recordings.tool_observed(id, &host, &launch, earlier, "EarlierCall");
    recordings.tool_observed(id, &host, &launch, observed, "Read");
    audit
        .append(event(GuardEventPhase::Proposal, "proposed-allow"))
        .await
        .unwrap();
    assert!(
        broken
            .append(event(GuardEventPhase::Authorization, "authorized-deny"))
            .await
            .is_err()
    );
    audit
        .append(event(GuardEventPhase::Authorization, "authorized-allow"))
        .await
        .unwrap();
    audit
        .append(event(GuardEventPhase::Authorization, "authorized-deny"))
        .await
        .unwrap();
    bound.store(false, Ordering::Release);
    audit
        .append(event(GuardEventPhase::Authorization, "authorized-allow"))
        .await
        .unwrap();
    recordings.tool_observed(other_id, &host, &launch, observed, "WrongStream");
    recordings.stop(id).unwrap();
    recordings.stop(other_id).unwrap();
    wait_for(|| {
        lock(&store.finished).contains_key(&one.id) && lock(&store.finished).contains_key(&other.id)
    })
    .await;
    let cast = store.text(&one.id);
    let markers: Vec<_> = cast
        .lines()
        .skip(1)
        .map(|row| {
            let (_, kind, text): (f64, String, String) = serde_json::from_str(row).unwrap();
            assert_eq!(kind, "m");
            text
        })
        .collect();
    assert_eq!(
        markers,
        [
            "tauminus:tool:Read",
            "tauminus:shell-call",
            "tauminus:guard-approved",
            "tauminus:guard-denied"
        ]
    );
    assert!(!cast.contains("fixture-private-command"));
    assert!(!store.text(&other.id).contains("tauminus:"));
}
