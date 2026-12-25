// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Condvar;

use tauminus_domain::command_output::{MAX_COMMAND_OUTPUT, MAX_OUTPUT_FILE, RecordDecoder};
use tauminus_domain::shell_marks::MAX_MARK_PAYLOAD;
use tauminus_domain::{SessionMeta, Watermarks};
use tokio::sync::mpsc;

use super::*;
use crate::ports::{
    OutputFileSink, OutputSink, SinkClosed, TerminalEvent, TerminalInput, TerminalStream,
    Terminator,
};
use crate::vault::tests::{secret, vault};
use crate::{SessionConfig, TapKind};

/// One file as the fake keeps it.
#[derive(Default, Clone)]
struct File {
    written: Vec<u8>,
    finished: bool,
    modified_ms: i64,
}

/// Keeps outputs in memory; a gate can hold the writer in `write`.
#[derive(Default)]
struct MemoryStore {
    files: Arc<Mutex<HashMap<OutputId, File>>>,
    sealed_to: Mutex<Vec<[u8; 32]>>,
    gate: Arc<(Mutex<bool>, Condvar)>,
    next: AtomicUsize,
    deleted: Mutex<Vec<OutputId>>,
    /// `create` fails, as on a full disk.
    broken: AtomicBool,
}

impl MemoryStore {
    fn hold(&self, held: bool) {
        let (gate, cv) = &*self.gate;
        *lock(gate) = held;
        cv.notify_all();
    }

    fn file(&self, id: &OutputId) -> Option<File> {
        lock(&self.files).get(id).cloned()
    }

    fn finished(&self, id: &OutputId) -> bool {
        self.file(id).is_some_and(|f| f.finished)
    }

    fn ids(&self) -> Vec<OutputId> {
        let mut ids: Vec<OutputId> = lock(&self.files).keys().cloned().collect();
        ids.sort();
        ids
    }

    /// The records of `id`, with runs of output joined, and whether the
    /// file was finished.
    fn records(&self, id: &OutputId) -> (Vec<OutputRecord>, bool) {
        let file = self.file(id).expect("no such file");
        let mut records = Vec::new();
        let mut decoder = RecordDecoder::new();
        decoder.push(&file.written, &mut records).unwrap();
        let mut joined: Vec<OutputRecord> = Vec::new();
        for record in records {
            if let (Some(OutputRecord::Bytes(last)), OutputRecord::Bytes(more)) =
                (joined.last_mut(), &record)
            {
                last.extend_from_slice(more);
            } else {
                joined.push(record);
            }
        }
        (joined, file.finished && decoder.ended())
    }
}

struct MemorySink {
    id: OutputId,
    files: Arc<Mutex<HashMap<OutputId, File>>>,
    gate: Arc<(Mutex<bool>, Condvar)>,
}

impl OutputFileSink for MemorySink {
    fn write(&mut self, records: &[u8]) -> Result<(), String> {
        let (held, cv) = &*self.gate;
        let mut held = lock(held);
        while *held {
            held = cv.wait(held).unwrap();
        }
        drop(held);
        if let Some(file) = lock(&self.files).get_mut(&self.id) {
            file.written.extend_from_slice(records);
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn finish(self: Box<Self>) -> Result<(), String> {
        if let Some(file) = lock(&self.files).get_mut(&self.id) {
            file.finished = true;
        }
        Ok(())
    }
}

impl OutputFileStore for MemoryStore {
    fn new_id(&self) -> OutputId {
        let n = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let mut bytes = [0u8; 16];
        bytes[8..].copy_from_slice(&(n as u64).to_be_bytes());
        OutputId::from_random(bytes)
    }

    fn create(&self, id: &OutputId, public: &[u8; 32]) -> Result<Box<dyn OutputFileSink>, String> {
        if self.broken.load(Ordering::Relaxed) {
            return Err("disk full".into());
        }
        lock(&self.sealed_to).push(*public);
        let mut files = lock(&self.files);
        if files.contains_key(id) {
            return Err("exists".into());
        }
        files.insert(
            id.clone(),
            File {
                modified_ms: now_ms(),
                ..File::default()
            },
        );
        Ok(Box::new(MemorySink {
            id: id.clone(),
            files: Arc::clone(&self.files),
            gate: Arc::clone(&self.gate),
        }))
    }

    fn read(
        &self,
        id: &OutputId,
        _secret: &[u8; 32],
        each: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<Option<bool>, String> {
        let Some(file) = self.file(id) else {
            return Ok(None);
        };
        each(&file.written);
        Ok(Some(file.finished))
    }

    fn delete(&self, ids: &[OutputId]) -> Result<usize, String> {
        let mut files = lock(&self.files);
        let mut removed = 0;
        for id in ids {
            if files.remove(id).is_some() {
                removed += 1;
                lock(&self.deleted).push(id.clone());
            }
        }
        Ok(removed)
    }

    fn present(&self, ids: &[OutputId]) -> Result<Vec<OutputId>, String> {
        let files = lock(&self.files);
        Ok(ids
            .iter()
            .filter(|id| files.contains_key(id))
            .cloned()
            .collect())
    }

    fn list(&self) -> Result<Vec<OutputFile>, String> {
        Ok(lock(&self.files)
            .iter()
            .map(|(id, file)| OutputFile {
                id: id.clone(),
                bytes: file.written.len() as u64,
                modified_ms: file.modified_ms,
            })
            .collect())
    }
}

/// The view: counts what it gets, and never pauses the pump.
#[derive(Clone, Default)]
struct View {
    bytes: Arc<AtomicUsize>,
    resized: Arc<tokio::sync::Notify>,
}

impl OutputSink for View {
    fn send_output(&self, _: u64, batch: Vec<u8>) -> Result<(), SinkClosed> {
        self.bytes.fetch_add(batch.len(), Ordering::Relaxed);
        Ok(())
    }

    fn send_grid(&self, _: TerminalSize) {
        self.resized.notify_one();
    }

    fn send_exit(&self, _: Option<u32>) {}
}

struct Nothing;

impl Terminator for Nothing {
    fn terminate(&self) {}
}

fn quick() -> Timing {
    Timing {
        flush_every: Duration::from_millis(10),
        claim_window: Duration::from_secs(30),
        table_after_end: Duration::from_secs(30),
        orphan_age: Duration::from_hours(1),
        prune_every: Duration::from_hours(1),
    }
}

fn size() -> TerminalSize {
    TerminalSize::new(100, 30).unwrap()
}

fn keep() -> KeepOutput {
    KeepOutput {
        enabled: true,
        host_records: true,
        host_own: None,
        prod: false,
    }
}

struct Harness {
    store: Arc<MemoryStore>,
    vault: Arc<Vault>,
    sessions: Arc<SessionManager>,
    outputs: CommandOutputs,
}

async fn harness(timing: Timing) -> Harness {
    let (_, vault) = vault();
    vault.create(secret("correct horse")).await.unwrap();
    let store = Arc::new(MemoryStore::default());
    let sessions = Arc::new(SessionManager::new(SessionConfig {
        // The test's view never acknowledges.
        watermarks: Watermarks::new(1 << 30, 1 << 29).unwrap(),
        ..SessionConfig::default()
    }));
    let outputs = CommandOutputs::new(
        Arc::clone(&store) as Arc<dyn OutputFileStore>,
        Arc::clone(&vault),
        Arc::clone(&sessions),
        timing,
        Some(OutputRetention::default()),
    )
    .unwrap();
    Harness {
        store,
        vault,
        sessions,
        outputs,
    }
}

impl Harness {
    fn open(&self, meta: SessionMeta) -> (SessionId, mpsc::Sender<TerminalEvent>, View) {
        let (events_tx, events) = mpsc::channel(64);
        let (input, mut input_rx) = mpsc::channel::<TerminalInput>(64);
        let writer = events_tx.downgrade();
        tokio::spawn(async move {
            while let Some(input) = input_rx.recv().await {
                if let Some((TerminalInput::Resize(size), _delivery)) = input.at_writer() {
                    let Some(events) = writer.upgrade() else {
                        break;
                    };
                    events.send(TerminalEvent::Resized(size)).await.unwrap();
                }
            }
        });
        let view = View::default();
        let id = self.sessions.attach(
            self.sessions.reserve().unwrap(),
            TerminalStream {
                input,
                events,
                terminator: Box::new(Nothing),
            },
            view.clone(),
            meta,
        );
        (id, events_tx, view)
    }

    // Wait for the pump to apply the writer's resize before the next output or watch.
    async fn resize(&self, id: SessionId, size: TerminalSize, view: &View) {
        self.sessions.resize(id, size).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), view.resized.notified())
            .await
            .unwrap();
    }

    async fn watched(&self) -> (SessionId, mpsc::Sender<TerminalEvent>, View) {
        let (id, events, view) = self.open(SessionMeta::local());
        assert_eq!(
            self.outputs.watch(id, size(), keep()).await.unwrap(),
            Watching::On
        );
        (id, events, view)
    }

    /// How many outputs `session`'s table holds.
    fn finished(&self, session: SessionId) -> usize {
        lock(&self.outputs.shared.table)
            .get(&session)
            .map_or(0, |kept| kept.finished.len())
    }

    fn id_of(&self, session: SessionId, ordinal: u32) -> OutputId {
        lock(&self.outputs.shared.table)[&session]
            .finished
            .iter()
            .find(|f| f.ordinal == ordinal)
            .unwrap()
            .output
            .id
            .clone()
    }
}

async fn send(events: &mpsc::Sender<TerminalEvent>, bytes: &[u8]) {
    events
        .send(TerminalEvent::Output(bytes.to_vec()))
        .await
        .unwrap();
}

/// A prompt, the command typed and its output starting.
fn command(text: &str) -> Vec<u8> {
    format!("\u{1b}]133;A\u{7}$ \u{1b}]133;B\u{7}{text}\r\n\u{1b}]133;C\u{7}").into_bytes()
}

fn done(exit: i32) -> Vec<u8> {
    format!("\u{1b}]133;D;{exit}\u{7}").into_bytes()
}

async fn wait_for(mut done: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out");
}

#[tokio::test]
async fn a_command_output_is_kept_from_its_c_to_its_d_and_claimed_once() {
    let h = harness(quick()).await;
    let (id, events, _) = h.watched().await;
    send(&events, &command("ls")).await;
    send(&events, b"file1\r\n").await;
    send(&events, b"file2\r\n").await;
    send(&events, &done(0)).await;
    send(&events, b"\x1b]133;A\x07$ ").await;
    wait_for(|| h.finished(id) == 1).await;
    let output = h.outputs.claim(id, 1, Some(0)).unwrap();
    assert_eq!(output.bytes, 14);
    assert!(!output.cut);
    wait_for(|| h.store.finished(&output.id)).await;
    let (records, whole) = h.store.records(&output.id);
    assert!(whole);
    assert!(matches!(records[0], OutputRecord::Begin { size: s, .. } if s == size()));
    assert_eq!(
        records[1],
        OutputRecord::Bytes(b"file1\r\nfile2\r\n".to_vec())
    );
    assert!(matches!(
        records[2],
        OutputRecord::End {
            exit: Some(0),
            cut: false,
            ..
        }
    ));
    assert_eq!(records.len(), 3);
    // Sealed to the vault's recordings key.
    let keys = h.vault.recording_keys().await.unwrap();
    assert_eq!(*lock(&h.store.sealed_to), [keys.public]);
    // Once only, and nothing for a command that was not numbered.
    assert_eq!(h.outputs.claim(id, 1, Some(0)), None);
    assert_eq!(h.outputs.claim(id, 2, Some(0)), None);
    // Read back as records, whole.
    let read = Arc::new(Mutex::new(Vec::new()));
    let into = Arc::clone(&read);
    let whole = h
        .outputs
        .read(output.id.as_str(), move |record| {
            lock(&into).push(record);
            true
        })
        .await
        .unwrap();
    assert!(whole);
    assert_eq!(lock(&read).len(), 3);
    // Stopping early is not whole; a file that is gone is not found.
    assert!(!h.outputs.read(output.id.as_str(), |_| false).await.unwrap());
    h.store.delete(std::slice::from_ref(&output.id)).unwrap();
    assert!(matches!(
        h.outputs.read(output.id.as_str(), |_| true).await,
        Err(OutputError::NotFound(_))
    ));
}

#[tokio::test]
async fn a_command_and_its_end_in_one_batch_and_a_resize_are_kept() {
    let h = harness(quick()).await;
    let (id, events, view) = h.watched().await;
    let mut all = command("echo hi");
    all.extend_from_slice(b"hi\r\n");
    all.extend_from_slice(&done(3));
    send(&events, &all).await;
    wait_for(|| h.finished(id) == 1).await;
    let output = h.outputs.claim(id, 1, Some(3)).unwrap();
    wait_for(|| h.store.finished(&output.id)).await;
    let (records, _) = h.store.records(&output.id);
    assert_eq!(records[1], OutputRecord::Bytes(b"hi\r\n".to_vec()));

    // A resize while a command runs is in its output, in order.
    send(&events, &command("top")).await;
    send(&events, b"one").await;
    wait_for(|| h.store.ids().len() == 2).await;
    let wide = TerminalSize::new(150, 40).unwrap();
    h.resize(id, wide, &view).await;
    send(&events, b"two").await;
    send(&events, &done(0)).await;
    wait_for(|| h.finished(id) == 2).await;
    let output = h.outputs.claim(id, 2, Some(0)).unwrap();
    wait_for(|| h.store.finished(&output.id)).await;
    let (records, _) = h.store.records(&output.id);
    assert_eq!(records[1], OutputRecord::Bytes(b"one".to_vec()));
    assert_eq!(records[2], OutputRecord::Resize(wide));
    assert_eq!(records[3], OutputRecord::Bytes(b"two".to_vec()));
}

#[tokio::test]
async fn an_output_whose_file_could_not_be_made_is_not_named() {
    let h = harness(quick()).await;
    let (id, events, _) = h.watched().await;
    h.store.broken.store(true, Ordering::Relaxed);
    send(&events, &command("ls")).await;
    send(&events, b"x").await;
    send(&events, &done(0)).await;
    wait_for(|| h.finished(id) == 1).await;
    let pipe = Arc::clone(&lock(&h.outputs.shared.table)[&id].finished[0].pipe);
    wait_for(|| pipe.jobs.load(Ordering::Acquire) == 0).await;
    assert_eq!(h.outputs.claim(id, 1, Some(0)), None);
    // The next one is kept once the disk is back.
    h.store.broken.store(false, Ordering::Relaxed);
    send(&events, &command("ls")).await;
    send(&events, &done(0)).await;
    wait_for(|| h.finished(id) == 2).await;
    assert!(h.outputs.claim(id, 2, Some(0)).is_some());
}

#[tokio::test]
async fn a_status_that_differs_turns_the_pane_off_and_deletes_what_is_unclaimed() {
    let h = harness(quick()).await;
    let (id, events, _) = h.watched().await;
    for exit in [0, 1] {
        send(&events, &command("make")).await;
        send(&events, b"out").await;
        send(&events, &done(exit)).await;
    }
    wait_for(|| h.finished(id) == 2).await;
    let first = h.id_of(id, 1);
    let second = h.id_of(id, 2);
    wait_for(|| h.store.finished(&first) && h.store.finished(&second)).await;
    assert_eq!(h.outputs.claim(id, 1, Some(2)), None);
    // Neither may be named now, and both go.
    assert_eq!(h.outputs.claim(id, 2, Some(1)), None);
    wait_for(|| h.store.ids().is_empty()).await;
    // Nothing more is kept, and watching again does not change that.
    assert_eq!(
        h.outputs.watch(id, size(), keep()).await.unwrap(),
        Watching::Off(NotWatched::Parted)
    );
    send(&events, &command("ls")).await;
    send(&events, &done(0)).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(h.store.ids(), Vec::<OutputId>::new());
    assert_eq!(h.outputs.claim(id, 3, Some(0)), None);
}

#[tokio::test]
async fn an_output_not_claimed_in_time_or_discarded_is_deleted() {
    let h = harness(Timing {
        claim_window: Duration::from_millis(100),
        ..quick()
    })
    .await;
    let (id, events, _) = h.watched().await;
    for _ in 0..2 {
        send(&events, &command("ls")).await;
        send(&events, b"x").await;
        send(&events, &done(0)).await;
    }
    wait_for(|| h.finished(id) == 2).await;
    let first = h.id_of(id, 1);
    let second = h.id_of(id, 2);
    // Discarded: the history keeps no entry for it.
    h.outputs.discard(id, 1);
    wait_for(|| h.store.file(&first).is_none()).await;
    assert!(h.store.file(&second).is_some());
    // Not claimed in time.
    wait_for(|| h.store.file(&second).is_none()).await;
    assert_eq!(h.outputs.claim(id, 2, Some(0)), None);
    assert_eq!(h.finished(id), 0);
    // Claimed, and then the history did not keep it after all.
    send(&events, &command("ls")).await;
    send(&events, b"x").await;
    send(&events, &done(0)).await;
    wait_for(|| h.finished(id) == 1).await;
    let third = h.outputs.claim(id, 3, Some(0)).unwrap().id;
    wait_for(|| h.store.finished(&third)).await;
    h.outputs.discard(id, 3);
    wait_for(|| h.store.file(&third).is_none()).await;
}

#[tokio::test]
async fn alternate_screen_output_is_left_out_and_counted() {
    let h = harness(quick()).await;
    let (id, events, _) = h.watched().await;
    send(&events, &command("vim")).await;
    send(&events, b"before").await;
    let full_screen = b"\x1b[?1049hdrawn by vim\x1b[?1049l";
    send(&events, full_screen).await;
    send(&events, b"after").await;
    // Still on it when the command ends: counted at the end.
    send(&events, b"\x1b[?1049hmore").await;
    send(&events, &done(0)).await;
    wait_for(|| h.finished(id) == 1).await;
    let output = h.outputs.claim(id, 1, Some(0)).unwrap();
    assert_eq!(output.bytes, 11);
    wait_for(|| h.store.finished(&output.id)).await;
    let (records, _) = h.store.records(&output.id);
    assert_eq!(
        records[1..records.len() - 1],
        [
            OutputRecord::Bytes(b"before".to_vec()),
            OutputRecord::Omitted {
                why: Omitted::AltScreen,
                bytes: full_screen.len() as u64,
            },
            OutputRecord::Bytes(b"after".to_vec()),
            OutputRecord::Omitted {
                why: Omitted::AltScreen,
                bytes: 12,
            },
        ]
    );
}

#[tokio::test]
async fn a_session_that_ends_keeps_its_running_command_without_a_status() {
    let h = harness(quick()).await;
    let (id, events, _) = h.watched().await;
    send(&events, &command("tail -f log")).await;
    send(&events, b"partial").await;
    events
        .send(TerminalEvent::Exited { code: Some(0) })
        .await
        .unwrap();
    wait_for(|| h.finished(id) == 1).await;
    let output = h.outputs.claim(id, 1, None).unwrap();
    wait_for(|| h.store.finished(&output.id)).await;
    let (records, whole) = h.store.records(&output.id);
    assert!(whole);
    assert!(matches!(
        records.last(),
        Some(OutputRecord::End { exit: None, .. })
    ));
}

#[tokio::test]
async fn commands_are_numbered_from_the_first_byte_watched_or_not() {
    let h = harness(quick()).await;
    let (id, events, _) = h.open(SessionMeta::local());
    // Two commands before the view watches: counted, not kept.
    for _ in 0..2 {
        send(&events, &command("ls")).await;
        send(&events, b"x").await;
        send(&events, &done(0)).await;
    }
    assert_eq!(
        h.outputs.watch(id, size(), keep()).await.unwrap(),
        Watching::On
    );
    send(&events, &command("three")).await;
    send(&events, b"y").await;
    send(&events, &done(0)).await;
    wait_for(|| h.finished(id) == 1).await;
    assert_eq!(h.outputs.claim(id, 1, Some(0)), None);
    assert!(h.outputs.claim(id, 3, Some(0)).is_some());
}

#[tokio::test]
async fn stopping_deletes_the_running_and_unclaimed_and_keeps_the_numbers() {
    let h = harness(quick()).await;
    let (id, events, _) = h.watched().await;
    send(&events, &command("one")).await;
    send(&events, &done(0)).await;
    send(&events, &command("two")).await;
    send(&events, b"running").await;
    wait_for(|| h.finished(id) == 1 && h.store.ids().len() == 2).await;
    h.outputs.stop(id);
    wait_for(|| h.store.ids().is_empty()).await;
    send(&events, b"more").await;
    send(&events, &done(0)).await;
    send(&events, &command("three")).await;
    send(&events, &done(0)).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(h.finished(id), 0);
    // Watched again: kept from the next command, numbered as before.
    assert_eq!(
        h.outputs.watch(id, size(), keep()).await.unwrap(),
        Watching::On
    );
    send(&events, &command("four")).await;
    send(&events, &done(0)).await;
    wait_for(|| h.finished(id) == 1).await;
    assert_eq!(h.id_of(id, 4), h.outputs.claim(id, 4, Some(0)).unwrap().id);
}

#[tokio::test]
async fn watching_again_never_undoes_a_resize() {
    let h = harness(quick()).await;
    let (id, events, view) = h.watched().await;
    let wide = TerminalSize::new(150, 40).unwrap();
    h.resize(id, wide, &view).await;
    // A later watch, as after a setting changed, says an older size.
    assert_eq!(
        h.outputs.watch(id, size(), keep()).await.unwrap(),
        Watching::On
    );
    send(&events, &command("ls")).await;
    send(&events, &done(0)).await;
    wait_for(|| h.finished(id) == 1).await;
    let output = h.outputs.claim(id, 1, Some(0)).unwrap();
    wait_for(|| h.store.finished(&output.id)).await;
    let (records, _) = h.store.records(&output.id);
    assert!(matches!(records[0], OutputRecord::Begin { size: s, .. } if s == wide));
}

#[tokio::test]
async fn a_size_the_pane_already_has_is_not_recorded() {
    let h = harness(quick()).await;
    let (id, events, view) = h.watched().await;
    let wide = TerminalSize::new(150, 40).unwrap();
    send(&events, &command("ls")).await;
    // The command's file is open before the pane is resized.
    wait_for(|| h.store.ids().len() == 1).await;
    for to in [size(), wide, wide] {
        h.resize(id, to, &view).await;
    }
    send(&events, &done(0)).await;
    wait_for(|| h.finished(id) == 1).await;
    let output = h.outputs.claim(id, 1, Some(0)).unwrap();
    wait_for(|| h.store.finished(&output.id)).await;
    let (records, _) = h.store.records(&output.id);
    let resizes: Vec<_> = records
        .iter()
        .filter_map(|r| {
            if let OutputRecord::Resize(to) = r {
                Some(*to)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(resizes, [wide]);
}

#[tokio::test]
async fn present_says_which_outputs_are_still_on_disk() {
    let h = harness(quick()).await;
    let (id, events, _) = h.watched().await;
    send(&events, &command("ls")).await;
    send(&events, b"x").await;
    send(&events, &done(0)).await;
    wait_for(|| h.finished(id) == 1).await;
    let kept = h.outputs.claim(id, 1, Some(0)).unwrap().id;
    wait_for(|| h.store.finished(&kept)).await;
    let gone = OutputId::from_random([7; 16]);
    let present = h
        .outputs
        .present(vec![kept.clone(), gone.clone()])
        .await
        .unwrap();
    assert!(present.contains(&kept));
    assert!(!present.contains(&gone));
    assert!(h.outputs.present(Vec::new()).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_watch_superseded_while_it_waits_changes_nothing() {
    let h = harness(quick()).await;
    let (id, events, _) = h.open(SessionMeta::local());
    let archiver = h.outputs.archivers.get(id).unwrap();
    let ticket = archiver.ticket();
    // A stop comes while the watch asks the vault.
    h.outputs.stop(id);
    assert_eq!(
        archiver.keep(ticket, [1; 32], size()),
        Watching::Off(NotWatched::Superseded)
    );
    send(&events, &command("ls")).await;
    send(&events, &done(0)).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(h.store.ids(), Vec::<OutputId>::new());
    // A later watch wins over an earlier one, whether the earlier one
    // would turn keeping on or, finding the vault locked, off.
    let first = archiver.ticket();
    let second = archiver.ticket();
    assert_eq!(
        archiver.keep(first, [1; 32], size()),
        Watching::Off(NotWatched::Superseded)
    );
    assert_eq!(archiver.keep(second, [1; 32], size()), Watching::On);
    assert!(!archiver.stop_if(first));
    assert!(lock(&archiver.state).public.is_some());
    assert!(archiver.stop_if(second));
    assert!(lock(&archiver.state).public.is_none());
}

#[tokio::test]
async fn a_pane_opened_before_outputs_were_kept_is_not_watched() {
    let (_, vault) = vault();
    vault.create(secret("correct horse")).await.unwrap();
    let store = Arc::new(MemoryStore::default());
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let early = Harness {
        store: Arc::clone(&store),
        vault: Arc::clone(&vault),
        sessions: Arc::clone(&sessions),
        outputs: CommandOutputs::new(
            Arc::clone(&store) as Arc<dyn OutputFileStore>,
            Arc::clone(&vault),
            Arc::new(SessionManager::new(SessionConfig::default())),
            quick(),
            None,
        )
        .unwrap(),
    };
    let (id, _events, _) = early.open(SessionMeta::local());
    let outputs = CommandOutputs::new(
        Arc::clone(&store) as Arc<dyn OutputFileStore>,
        vault,
        sessions,
        quick(),
        None,
    )
    .unwrap();
    assert_eq!(
        outputs.watch(id, size(), keep()).await.unwrap(),
        Watching::Off(NotWatched::Untapped)
    );
}

#[tokio::test]
async fn panes_that_keep_nothing_get_no_tap_or_keep_nothing() {
    let h = harness(quick()).await;
    let (agent, _agent_events, _) = h.open(SessionMeta {
        agent: true,
        ..SessionMeta::local()
    });
    assert_eq!(
        h.outputs.watch(agent, size(), keep()).await.unwrap(),
        Watching::Off(NotWatched::NotKept(NotKept::Pane))
    );
    assert!(
        h.sessions
            .set_tap(agent, TapKind::Outputs, None)
            .unwrap()
            .is_none()
    );
    let (local, events, _) = h.open(SessionMeta::local());
    let off = KeepOutput {
        enabled: false,
        ..keep()
    };
    assert_eq!(
        h.outputs.watch(local, size(), off).await.unwrap(),
        Watching::Off(NotWatched::NotKept(NotKept::Disabled))
    );
    send(&events, &command("ls")).await;
    send(&events, &done(0)).await;
    // Turning it off for a watched pane stops it keeping.
    assert_eq!(
        h.outputs.watch(local, size(), keep()).await.unwrap(),
        Watching::On
    );
    assert_eq!(
        h.outputs.watch(local, size(), off).await.unwrap(),
        Watching::Off(NotWatched::NotKept(NotKept::Disabled))
    );
    send(&events, &command("ls")).await;
    send(&events, &done(0)).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(h.store.ids(), Vec::<OutputId>::new());
    assert_eq!(h.finished(local), 0);
}

#[tokio::test]
async fn without_a_key_nothing_is_kept_and_reading_needs_the_vault_open() {
    let (_, vault) = vault();
    let store = Arc::new(MemoryStore::default());
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let outputs = CommandOutputs::new(
        Arc::clone(&store) as Arc<dyn OutputFileStore>,
        Arc::clone(&vault),
        Arc::clone(&sessions),
        quick(),
        None,
    )
    .unwrap();
    let h = Harness {
        store,
        vault,
        sessions,
        outputs,
    };
    let (id, _events, _) = h.open(SessionMeta::local());
    assert_eq!(
        h.outputs.watch(id, size(), keep()).await.unwrap(),
        Watching::Off(NotWatched::NoVault)
    );
    // A vault locked before its recordings key was ever made.
    h.vault.create(secret("correct horse")).await.unwrap();
    h.vault.lock().await;
    assert_eq!(
        h.outputs.watch(id, size(), keep()).await.unwrap(),
        Watching::Off(NotWatched::NoKey)
    );
    assert!(matches!(
        h.outputs.read(&"a".repeat(32), |_| true).await,
        Err(OutputError::Vault(VaultError::Locked))
    ));
    assert!(matches!(
        h.outputs.read("../../etc/passwd", |_| true).await,
        Err(OutputError::NotFound(_))
    ));
}

#[tokio::test]
async fn a_writer_that_blocks_never_stalls_the_pump() {
    let h = harness(quick()).await;
    let (id, events, view) = h.watched().await;
    send(&events, &command("cat big")).await;
    send(&events, b"first").await;
    wait_for(|| h.store.ids().len() == 1).await;
    // The disk stops; the shell keeps printing, well past the backlog.
    h.store.hold(true);
    let chunk = vec![b'x'; 64 * 1024];
    let total = 2 * SESSION_QUEUE;
    for _ in 0..total / chunk.len() {
        send(&events, &chunk).await;
    }
    send(&events, &done(0)).await;
    let expected = command("cat big").len() + 5 + total + done(0).len();
    // The view got all of it while the writer was held.
    wait_for(|| view.bytes.load(Ordering::Relaxed) == expected).await;
    wait_for(|| h.finished(id) == 1).await;
    let output = h.outputs.claim(id, 1, Some(0)).unwrap();
    assert!(output.cut);
    assert!(output.bytes < total as u64);
    h.store.hold(false);
    wait_for(|| h.store.finished(&output.id)).await;
    let (records, whole) = h.store.records(&output.id);
    assert!(whole);
    let kept: u64 = records
        .iter()
        .map(|r| match r {
            OutputRecord::Bytes(b) => b.len() as u64,
            _ => 0,
        })
        .sum();
    assert_eq!(kept, output.bytes);
    let behind: u64 = records
        .iter()
        .map(|r| match r {
            OutputRecord::Omitted {
                why: Omitted::Behind,
                bytes,
            } => *bytes,
            _ => 0,
        })
        .sum();
    assert_eq!(kept + behind, 5 + total as u64);
    assert!(matches!(
        records.last(),
        Some(OutputRecord::End { cut: true, .. })
    ));
    // The backlog is all counted back.
    wait_for(|| h.outputs.shared.queued.load(Ordering::Acquire) == 0).await;
}

#[tokio::test]
async fn an_unreadable_mark_stops_the_pane_keeping_output() {
    let h = harness(quick()).await;
    let (id, events, _) = h.watched().await;
    send(&events, &command("ls")).await;
    send(&events, b"x").await;
    wait_for(|| h.store.ids().len() == 1).await;
    let mut long = b"\x1b]133;D;".to_vec();
    long.resize(MAX_MARK_PAYLOAD + 10, b'0');
    long.push(7);
    send(&events, &long).await;
    // What was open is deleted, not kept.
    wait_for(|| h.store.ids().is_empty()).await;
    send(&events, &command("ls")).await;
    send(&events, &done(0)).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(h.store.ids(), Vec::<OutputId>::new());
    assert_eq!(h.outputs.claim(id, 1, None), None);
}

#[tokio::test]
async fn forgotten_outputs_go_and_a_sweep_takes_old_unnamed_ones() {
    let h = harness(quick()).await;
    let (id, events, _) = h.watched().await;
    for _ in 0..3 {
        send(&events, &command("ls")).await;
        send(&events, b"x").await;
        send(&events, &done(0)).await;
    }
    wait_for(|| h.finished(id) == 3).await;
    let claimed: Vec<OutputId> = (1..=3)
        .map(|n| h.outputs.claim(id, n, Some(0)).unwrap().id)
        .collect();
    wait_for(|| claimed.iter().all(|c| h.store.finished(c))).await;
    let links = h.outputs.links();
    links.forgotten(vec![claimed[0].clone()]);
    wait_for(|| h.store.file(&claimed[0]).is_none()).await;
    // Old and named by nothing: swept; named, or recent: kept.
    for id in &claimed[1..] {
        lock(&h.store.files).get_mut(id).unwrap().modified_ms = 1;
    }
    let stray = h.store.new_id();
    h.store.create(&stray, &[0; 32]).unwrap();
    links.sweep(HashSet::from([claimed[1].clone()]));
    assert_eq!(h.store.ids(), {
        let mut kept = vec![claimed[1].clone(), stray];
        kept.sort();
        kept
    });
}

#[tokio::test]
async fn pruning_keeps_to_the_retention_and_spares_what_is_unclaimed() {
    let h = harness(quick()).await;
    let (id, events, _) = h.watched().await;
    for n in 0..4 {
        send(&events, &command("ls")).await;
        send(&events, &[b'x'; 100]).await;
        send(&events, &done(0)).await;
        wait_for(|| h.finished(id) == n + 1).await;
    }
    let ids: Vec<OutputId> = (1..=3)
        .map(|n| h.outputs.claim(id, n, Some(0)).unwrap().id)
        .collect();
    let unclaimed = h.id_of(id, 4);
    wait_for(|| h.store.finished(&unclaimed)).await;
    for (age, id) in ids.iter().chain([&unclaimed]).enumerate() {
        lock(&h.store.files).get_mut(id).unwrap().modified_ms = 1000 + i64::try_from(age).unwrap();
    }
    let one = lock(&h.store.files)[&ids[0]].written.len() as u64;
    h.outputs.set_retention(OutputRetention {
        max_age_ms: i64::MAX,
        max_bytes: 2 * one,
        max_files: 100,
    });
    // The two oldest go; the unclaimed one is spared though it counts.
    assert_eq!(h.outputs.prune().await.unwrap(), 2);
    assert_eq!(h.store.ids(), {
        let mut kept = vec![ids[2].clone(), unclaimed.clone()];
        kept.sort();
        kept
    });
    assert_eq!(
        h.outputs.usage().await.unwrap(),
        OutputUsage {
            files: 2,
            bytes: 2 * one
        }
    );
    // Delete all takes it too: the history it would join forgot them all.
    assert_eq!(h.outputs.clear().await.unwrap(), 2);
    assert_eq!(h.store.ids(), Vec::<OutputId>::new());
    assert_eq!(h.outputs.claim(id, 4, Some(0)), None);
}

#[tokio::test]
async fn delete_all_waits_for_the_writer_and_leaves_no_ended_output() {
    let h = harness(quick()).await;
    let (id, events, _) = h.watched().await;
    // The disk stops while three commands run and end.
    h.store.hold(true);
    for _ in 0..3 {
        send(&events, &command("make")).await;
        send(&events, b"out").await;
        send(&events, &done(0)).await;
    }
    wait_for(|| h.finished(id) == 3).await;
    // The history names two; the writer has made the first file at most.
    let named: Vec<OutputId> = (1..=2)
        .map(|n| h.outputs.claim(id, n, Some(0)).unwrap().id)
        .collect();
    assert!(h.store.ids().len() <= 1);
    // A command still running keeps its output.
    send(&events, &command("tail -f log")).await;
    send(&events, b"running").await;
    wait_for(|| lock(&h.outputs.shared.open).len() == 1).await;
    let running = lock(&h.outputs.shared.open).iter().next().cloned().unwrap();
    let release = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        h.store.hold(false);
    };
    let (cleared, ()) = tokio::join!(h.outputs.clear(), release);
    assert_eq!(cleared.unwrap(), 3);
    wait_for(|| h.store.ids() == [running.clone()]).await;
    // Nothing queued before the clear makes a file after it.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(h.store.ids(), [running]);
    assert!(named.iter().all(|n| h.store.file(n).is_none()));
    assert_eq!(h.outputs.claim(id, 3, Some(0)), None);
}

/// A shared state whose queue the test drains.
fn shared() -> (Arc<Shared>, Receiver<Job>) {
    let (jobs, received) = sync_channel(JOBS);
    let shared = Arc::new(Shared {
        jobs,
        queued: AtomicUsize::new(0),
        table: Mutex::default(),
        late: Mutex::default(),
        doomed: Mutex::default(),
        open: Mutex::default(),
        retention: Mutex::default(),
        pruning: AtomicBool::new(false),
        timing: quick(),
    });
    (shared, received)
}

/// What was queued, as records.
fn drain(shared: &Shared, received: &Receiver<Job>, into: &mut Vec<u8>) {
    while let Ok(job) = received.try_recv() {
        if let Job::File(job) = job {
            shared.taken(&job);
            into.extend_from_slice(&job.records);
        }
    }
}

#[test]
fn past_the_cap_the_head_and_the_last_mebibyte_are_kept() {
    let (shared, received) = shared();
    let queued = Arc::new(AtomicUsize::new(0));
    let mut capture = Capture::new(1, OutputId::from_random([1; 16]), [0; 32], &queued, size());
    let total = usize::try_from(MAX_COMMAND_OUTPUT).unwrap() + 3 * TAIL + 12345;
    let byte = |n: usize| u8::try_from(n % 251).unwrap();
    let mut written = Vec::new();
    let mut at = 0;
    while at < total {
        let len = (total - at).min(1 << 20);
        let piece: Vec<u8> = (at..at + len).map(byte).collect();
        capture.output(&piece);
        capture.flush(&shared);
        drain(&shared, &received, &mut written);
        at += len;
    }
    let output = capture.finish(&shared, Some(0), true).unwrap();
    drain(&shared, &received, &mut written);
    assert!(output.cut);
    let mut records = Vec::new();
    let mut decoder = RecordDecoder::new();
    decoder.push(&written, &mut records).unwrap();
    assert!(decoder.ended());
    assert!(written.len() as u64 <= MAX_OUTPUT_FILE);
    let mut head = Vec::new();
    let mut tail = Vec::new();
    let mut cut = None;
    for record in &records {
        match record {
            OutputRecord::Bytes(b) if cut.is_none() => head.extend_from_slice(b),
            OutputRecord::Bytes(b) => tail.extend_from_slice(b),
            OutputRecord::Omitted {
                why: Omitted::Cap,
                bytes,
            } => cut = Some(*bytes),
            _ => {}
        }
    }
    let cut = usize::try_from(cut.unwrap()).unwrap();
    assert_eq!(tail.len(), TAIL);
    assert_eq!(head.len() + cut + tail.len(), total);
    assert_eq!(head.len() as u64, OUTPUT_HEAD);
    assert!(head.iter().enumerate().all(|(n, b)| *b == byte(n)));
    assert!(
        tail.iter()
            .enumerate()
            .all(|(n, b)| *b == byte(total - TAIL + n))
    );
    assert_eq!(output.bytes, (head.len() + tail.len()) as u64);
    assert_eq!(shared.queued.load(Ordering::Acquire), 0);
}

#[test]
fn the_tail_ring_keeps_the_last_bytes_in_order() {
    let mut tail = Tail::new();
    let all: Vec<u8> = (0..(3 * TAIL + 7))
        .map(|n| u8::try_from(n % 253).unwrap())
        .collect();
    // Pieces of every size: small, wrapping, and larger than the ring.
    let mut at = 0;
    for len in [1, 5, TAIL - 3, 10, TAIL + 1, 2, 300, TAIL / 2] {
        let len = len.min(all.len() - at);
        tail.push(&all[at..at + len]);
        at += len;
    }
    tail.push(&all[at..]);
    let mut out = Zeroizing::new(Vec::new());
    tail.encode(&mut out);
    // Bytes records only: tag, length, payload.
    let mut kept = Vec::new();
    let mut rest = &out[..];
    while !rest.is_empty() {
        let len = u32::from_le_bytes(rest[1..5].try_into().unwrap()) as usize;
        kept.extend_from_slice(&rest[5..5 + len]);
        rest = &rest[5 + len..];
    }
    assert_eq!(kept, all[all.len() - TAIL..]);
    assert_eq!(tail.dropped, (all.len() - TAIL) as u64);
}

#[test]
fn a_late_end_waits_for_the_files_earlier_jobs() {
    let pipe = Arc::new(Pipe::default());
    pipe.jobs.store(1, Ordering::Release);
    let (shared, _received) = shared();
    shared.set_aside(FileJob {
        id: OutputId::from_random([2; 16]),
        create: None,
        records: Zeroizing::new(Vec::new()),
        end: Some(true),
        pipe: Arc::clone(&pipe),
        queued: false,
    });
    let store = Arc::new(MemoryStore::default());
    let mut writer = Writer {
        store: Arc::clone(&store) as Arc<dyn OutputFileStore>,
        files: HashMap::new(),
        made: 0,
        written: 0,
    };
    writer.take_late(&shared);
    assert_eq!(lock(&shared.late).len(), 1);
    pipe.jobs.store(0, Ordering::Release);
    writer.take_late(&shared);
    assert!(lock(&shared.late).is_empty());
}

#[test]
fn a_writer_with_nothing_to_wait_for_is_quiet() {
    let (shared, _received) = shared();
    assert!(shared.quiet());
    lock(&shared.table).insert(
        SessionId::new(1),
        Kept {
            ended: Some(Instant::now()),
            ..Kept::default()
        },
    );
    assert!(!shared.quiet());
}

/// What a capture queued, decoded: the output kept, what it says was left
/// out, and the file's length.
fn decoded(shared: &Shared, received: &Receiver<Job>, mut written: Vec<u8>) -> (u64, u64, usize) {
    drain(shared, received, &mut written);
    let mut records = Vec::new();
    let mut decoder = RecordDecoder::new();
    decoder.push(&written, &mut records).unwrap();
    assert!(decoder.ended());
    let mut kept = 0;
    let mut omitted = 0;
    for record in records {
        match record {
            OutputRecord::Bytes(b) => kept += b.len() as u64,
            OutputRecord::Omitted { bytes, .. } => omitted += bytes,
            _ => {}
        }
    }
    (kept, omitted, written.len())
}

#[test]
fn output_resizes_and_full_screens_at_the_head_s_edge_keep_the_file_whole() {
    let piece = 64 * 1024;
    for room in 0..=40u64 {
        for (last, resizes, alt) in [
            (1, 0, 0),
            (4, 0, 0),
            (piece, 0, 0),
            (1, 10_000, 0),
            (3, 0, 7),
        ] {
            let (shared, received) = shared();
            let queued = Arc::new(AtomicUsize::new(0));
            let mut capture =
                Capture::new(1, OutputId::from_random([3; 16]), [0; 32], &queued, size());
            // Straight to `room` short of the head.
            capture.head = OUTPUT_HEAD - room;
            let mut printed = 0u64;
            let mut written = Vec::new();
            for _ in 0..3 {
                capture.output(&vec![b'a'; last]);
                printed += last as u64;
                for _ in 0..resizes {
                    capture.resize(size());
                }
                if alt > 0 {
                    capture.left_out(alt);
                    printed += alt as u64;
                }
                capture.flush(&shared);
                drain(&shared, &received, &mut written);
            }
            let output = capture.finish(&shared, Some(0), true).unwrap();
            let (kept, omitted, len) = decoded(&shared, &received, written);
            assert_eq!(kept, output.bytes, "{room} {last}");
            assert_eq!(kept + omitted, printed, "{room} {last}");
            // The head was taken as written, so only this much is new.
            assert!(
                len as u64 <= room + OUTPUT_TAIL + 1024,
                "{room} {last}: {len}"
            );
        }
    }
}

#[tokio::test]
async fn the_retention_keeps_an_hour_at_least() {
    let (shared, _received) = shared();
    let store = Arc::new(MemoryStore::default());
    let old = store.new_id();
    store.create(&old, &[0; 32]).unwrap();
    let recent = store.new_id();
    store.create(&recent, &[0; 32]).unwrap();
    let now = now_ms();
    lock(&store.files).get_mut(&old).unwrap().modified_ms = now - 2 * MIN_AGE_MS;
    *lock(&shared.retention) = Some(OutputRetention {
        max_age_ms: MIN_AGE_MS,
        max_bytes: u64::MAX,
        max_files: 1,
    });
    // Too many files: the oldest goes either way.
    let outputs = harness(quick()).await.outputs;
    outputs.set_retention(OutputRetention {
        max_age_ms: -1,
        ..OutputRetention::default()
    });
    assert_eq!(
        lock(&outputs.shared.retention).map(|r| r.max_age_ms),
        Some(MIN_AGE_MS)
    );
    assert_eq!(prune(store.as_ref(), &shared, now), Ok(1));
    assert_eq!(store.ids(), [recent]);
}

/// The records a capture queued, set aside or not, decoded.
fn all_records(
    shared: &Shared,
    received: &Receiver<Job>,
    mut written: Vec<u8>,
) -> Vec<OutputRecord> {
    drain(shared, received, &mut written);
    for job in std::mem::take(&mut *lock(&shared.late)) {
        written.extend_from_slice(&job.records);
    }
    let mut records = Vec::new();
    let mut decoder = RecordDecoder::new();
    decoder.push(&written, &mut records).unwrap();
    assert!(decoder.ended());
    records
}

/// Output kept and output said to be left out.
fn counted(records: &[OutputRecord]) -> (u64, u64) {
    records
        .iter()
        .fold((0, 0), |(kept, omitted), record| match record {
            OutputRecord::Bytes(b) => (kept + b.len() as u64, omitted),
            OutputRecord::Omitted { bytes, .. } => (kept, omitted + bytes),
            _ => (kept, omitted),
        })
}

#[test]
fn output_past_the_head_but_within_the_cap_is_whole() {
    let (shared, received) = shared();
    let queued = Arc::new(AtomicUsize::new(0));
    let mut capture = Capture::new(1, OutputId::from_random([9; 16]), [0; 32], &queued, size());
    let total = usize::try_from(OUTPUT_HEAD).unwrap() + TAIL / 2;
    let mut written = Vec::new();
    let mut at = 0;
    while at < total {
        let len = (total - at).min(1 << 20);
        capture.output(&vec![b'z'; len]);
        capture.flush(&shared);
        drain(&shared, &received, &mut written);
        at += len;
    }
    let output = capture.finish(&shared, Some(0), true).unwrap();
    let records = all_records(&shared, &received, written);
    assert_eq!(counted(&records), (total as u64, 0));
    assert!(!output.cut);
    assert!(
        !records
            .iter()
            .any(|r| matches!(r, OutputRecord::Omitted { .. }))
    );
}

#[test]
fn falling_behind_as_the_head_fills_counts_every_byte() {
    let (shared, received) = shared();
    let queued = Arc::new(AtomicUsize::new(0));
    let mut capture = Capture::new(1, OutputId::from_random([8; 16]), [0; 32], &queued, size());
    let mut written = Vec::new();
    capture.output(b"start");
    capture.flush(&shared);
    drain(&shared, &received, &mut written);
    capture.head = OUTPUT_HEAD - 100;
    let mut printed = 5;
    capture.left_out(17);
    capture.output(&[b'a'; 3000]);
    printed += 17 + 3000;
    // The writer is far behind as the batch that starts the tail goes.
    shared.queued.store(TOTAL_QUEUE, Ordering::Release);
    capture.flush(&shared);
    capture.output(&[b'b'; 50]);
    capture.left_out(9);
    printed += 50 + 9;
    shared.queued.store(0, Ordering::Release);
    let output = capture.finish(&shared, Some(0), true).unwrap();
    let (kept, omitted) = counted(&all_records(&shared, &received, written));
    assert_eq!(kept, output.bytes);
    assert_eq!(kept + omitted, printed);
    assert!(output.cut);
}

#[test]
fn an_end_set_aside_with_a_tail_counts_every_byte() {
    let (shared, received) = shared();
    let queued = Arc::new(AtomicUsize::new(0));
    let mut capture = Capture::new(1, OutputId::from_random([7; 16]), [0; 32], &queued, size());
    let mut written = Vec::new();
    capture.output(b"start");
    capture.flush(&shared);
    drain(&shared, &received, &mut written);
    capture.head = OUTPUT_HEAD - 100;
    capture.output(&vec![b'a'; 3 * TAIL]);
    capture.left_out(11);
    let printed = 5 + 3 * TAIL as u64 + 11;
    // The last job does not fit: its output is lost, its end is not.
    shared.queued.store(TOTAL_QUEUE, Ordering::Release);
    let output = capture.finish(&shared, Some(0), true).unwrap();
    shared.queued.store(0, Ordering::Release);
    let (kept, omitted) = counted(&all_records(&shared, &received, written));
    assert_eq!(kept, output.bytes);
    assert_eq!(kept + omitted, printed);
    assert!(output.cut);
}

/// `total` bytes of output in batches of `piece`, each queued as the pump
/// queues a batch: what the history names, the records, and the file's
/// length.
fn captured(
    total: usize,
    piece: usize,
    byte: impl Fn(usize) -> u8,
) -> (FullOutput, Vec<OutputRecord>, usize) {
    let (shared, received) = shared();
    let queued = Arc::new(AtomicUsize::new(0));
    let mut capture = Capture::new(1, OutputId::from_random([4; 16]), [0; 32], &queued, size());
    let mut written = Vec::new();
    let mut batch = Vec::with_capacity(piece);
    let mut at = 0;
    while at < total {
        let len = (total - at).min(piece);
        batch.clear();
        batch.extend((at..at + len).map(&byte));
        capture.output(&batch);
        capture.flush(&shared);
        drain(&shared, &received, &mut written);
        at += len;
    }
    let output = capture.finish(&shared, Some(0), true).unwrap();
    drain(&shared, &received, &mut written);
    let mut records = Vec::new();
    let mut decoder = RecordDecoder::new();
    decoder.push(&written, &mut records).unwrap();
    assert!(decoder.ended());
    (output, records, written.len())
}

/// The output records hold, before and after a cut, and how much the cut
/// says went.
fn split_at_cut(records: &[OutputRecord]) -> (Vec<u8>, Option<u64>, Vec<u8>) {
    let (mut head, mut cut, mut tail) = (Vec::new(), None, Vec::new());
    for record in records {
        match record {
            OutputRecord::Bytes(b) if cut.is_none() => head.extend_from_slice(b),
            OutputRecord::Bytes(b) => tail.extend_from_slice(b),
            OutputRecord::Omitted {
                why: Omitted::Cap,
                bytes,
            } => cut = Some(*bytes),
            OutputRecord::Omitted { .. } => panic!("only the cap leaves output out"),
            _ => {}
        }
    }
    (head, cut, tail)
}

#[test]
fn up_to_the_cap_every_byte_is_kept_however_small_the_batches() {
    let byte = |n: usize| u8::try_from(n % 251).unwrap();
    let total = usize::try_from(MAX_COMMAND_OUTPUT).unwrap();
    // One short record per batch would outgrow the framing: past its
    // floor, batches are joined into whole records.
    let (output, records, len) = captured(total, 1000, byte);
    assert!(!output.cut);
    assert_eq!(output.bytes, MAX_COMMAND_OUTPUT);
    assert!(len as u64 <= MAX_OUTPUT_FILE, "{len}");
    let (kept, cut, rest) = split_at_cut(&records);
    assert_eq!(cut, None);
    assert_eq!(rest, Vec::<u8>::new());
    assert_eq!(kept.len(), total);
    assert!(kept.iter().enumerate().all(|(n, b)| *b == byte(n)));
}

#[test]
fn past_the_cap_exactly_the_head_and_the_tail_are_kept() {
    let byte = |n: usize| u8::try_from(n % 241).unwrap();
    let total = usize::try_from(MAX_COMMAND_OUTPUT).unwrap() + 777;
    let (output, records, len) = captured(total, 1000, byte);
    assert!(output.cut);
    assert!(len as u64 <= MAX_OUTPUT_FILE, "{len}");
    let (head, cut, tail) = split_at_cut(&records);
    let head_len = usize::try_from(OUTPUT_HEAD).unwrap();
    assert_eq!(head.len(), head_len);
    assert!(head.iter().enumerate().all(|(n, b)| *b == byte(n)));
    assert_eq!(cut, Some(777));
    assert_eq!(tail.len(), TAIL);
    assert!(
        tail.iter()
            .enumerate()
            .all(|(n, b)| *b == byte(total - TAIL + n))
    );
    assert_eq!(output.bytes, MAX_COMMAND_OUTPUT);
}

#[test]
fn batches_of_one_byte_never_outgrow_the_framing() {
    let total = 200_000;
    let byte = |n: usize| b'a' + u8::try_from(n % 7).unwrap();
    let (output, records, len) = captured(total, 1, byte);
    assert_eq!(output.bytes, total as u64);
    assert!(len as u64 <= total as u64 + FRAMING, "{len}");
    let (kept, cut, _) = split_at_cut(&records);
    assert_eq!(cut, None);
    assert!(kept.iter().enumerate().all(|(n, b)| *b == byte(n)));
    assert_eq!(kept.len(), total);
}

/// The output an archiver keeps of each command in `chunks`, in the order
/// the commands ran, each chunk one batch of the pane.
fn archived(chunks: &[&[u8]]) -> Vec<Vec<u8>> {
    let (shared, received) = shared();
    let session = SessionId::new(1);
    lock(&shared.table).insert(session, Kept::default());
    let store = Arc::new(MemoryStore::default());
    let archiver = Archiver::new(
        session,
        store as Arc<dyn OutputFileStore>,
        Arc::clone(&shared),
    );
    lock(&archiver.state).public = Some([0; 32]);
    for chunk in chunks {
        archiver.output(chunk);
    }
    // Each file's records, as its own file holds them.
    let mut files: Vec<(OutputId, Vec<u8>)> = Vec::new();
    while let Ok(job) = received.try_recv() {
        if let Job::File(job) = job {
            shared.taken(&job);
            match files.iter_mut().find(|(id, _)| *id == job.id) {
                Some((_, written)) => written.extend_from_slice(&job.records),
                None => files.push((job.id.clone(), job.records.to_vec())),
            }
        }
    }
    files
        .into_iter()
        .map(|(_, written)| {
            let mut records = Vec::new();
            let mut decoder = RecordDecoder::new();
            decoder.push(&written, &mut records).unwrap();
            assert!(decoder.ended());
            records
                .into_iter()
                .filter_map(|record| match record {
                    OutputRecord::Bytes(bytes) => Some(bytes),
                    _ => None,
                })
                .flatten()
                .collect()
        })
        .collect()
}

/// `whole` keeps `expected` however the pane's batches split it: in two
/// anywhere, and byte by byte.
fn kept_at_every_split(whole: &[u8], expected: &[&[u8]]) {
    assert_eq!(archived(&[whole]), expected, "whole");
    for cut in 0..=whole.len() {
        let (head, tail) = whole.split_at(cut);
        assert_eq!(archived(&[head, tail]), expected, "cut at {cut}");
    }
    let singles: Vec<&[u8]> = whole.chunks(1).collect();
    assert_eq!(archived(&singles), expected, "byte by byte");
}

#[test]
fn a_mark_split_between_batches_is_never_kept_as_output() {
    // C and D ended by ESC and its ST, by BEL, and by the C1 ST; an OSC that
    // is no mark is output.
    kept_at_every_split(
        b"\x1b]133;A\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x1b\\one\r\n\x1b[1mtwo\
        \x1b]133;D;0\x1b\\\x1b]133;A\x1b\\$ \x1b]133;B\x07x\r\n\xc2\x9d133;C\xc2\x9cthree\
        \x1b]0;t\x07\x1b]133;D;1\x07\x1b]133;A\x07$ ",
        &[&b"one\r\n\x1b[1mtwo"[..], &b"three\x1b]0;t\x07"[..]],
    );
}

#[test]
fn a_mark_inside_a_command_s_output_is_kept_whole_however_split() {
    // A second C and a secondary prompt within one command are its output,
    // with their STs.
    kept_at_every_split(
        b"\x1b]133;A\x07$ \x1b]133;B\x07make\r\n\x1b]133;C\x07one\x1b]133;C\x1b\\two\
        \x1b]133;A;k=s\x1b\\three\x1b]133;D;0\x07\x1b]133;A\x07$ ",
        &[&b"one\x1b]133;C\x1b\\two\x1b]133;A;k=s\x1b\\three"[..]],
    );
}

#[tokio::test]
async fn forgetting_waits_for_outputs_the_table_no_longer_holds() {
    let h = harness(quick()).await;
    let (id, events, _) = h.watched().await;
    // The disk stops on the first file while more commands end, and are
    // named, than a table holds.
    h.store.hold(true);
    let total = u32::try_from(FINISHED_PER_SESSION).unwrap() + 2;
    let mut named = Vec::new();
    for n in 1..=total {
        send(&events, &command("ls")).await;
        send(&events, b"x").await;
        send(&events, &done(0)).await;
        wait_for(|| {
            lock(&h.outputs.shared.table)[&id]
                .finished
                .iter()
                .any(|f| f.ordinal == n)
        })
        .await;
        named.push(h.outputs.claim(id, n, Some(0)).unwrap().id);
    }
    // The first two left the table; the second's file is not made yet.
    assert_eq!(h.finished(id), FINISHED_PER_SESSION);
    assert!(h.store.file(&named[1]).is_none());
    let links = h.outputs.links();
    let forgotten = named[..2].to_vec();
    let forgetting = tokio::task::spawn_blocking(move || links.forgotten(forgotten));
    tokio::time::sleep(Duration::from_millis(50)).await;
    h.store.hold(false);
    forgetting.await.unwrap();
    // Neither is there, nor made after the forget.
    wait_for(|| named[2..].iter().all(|n| h.store.finished(n))).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(named[..2].iter().all(|n| h.store.file(n).is_none()));
}

#[tokio::test]
async fn the_first_prune_keeps_to_the_saved_retention() {
    let day: i64 = 24 * 60 * 60 * 1000;
    let now = now_ms();
    let store = Arc::new(MemoryStore::default());
    let made = |days: i64| {
        let id = store.new_id();
        store.create(&id, &[0; 32]).unwrap();
        lock(&store.files).get_mut(&id).unwrap().modified_ms = now - days * day;
        id
    };
    // Past the default 30 days, within the saved 90.
    let forty = made(40);
    let hundred = made(100);
    let (_, vault) = vault();
    let _outputs = CommandOutputs::new(
        Arc::clone(&store) as Arc<dyn OutputFileStore>,
        Arc::clone(&vault),
        Arc::new(SessionManager::new(SessionConfig::default())),
        quick(),
        Some(OutputRetention {
            max_age_ms: 90 * day,
            ..OutputRetention::default()
        }),
    )
    .unwrap();
    // The prune the writer starts with ran once the older one went.
    wait_for(|| store.file(&hundred).is_none()).await;
    assert!(store.file(&forty).is_some());
    // With no saved retention, nothing is pruned.
    let unknown = CommandOutputs::new(
        Arc::clone(&store) as Arc<dyn OutputFileStore>,
        vault,
        Arc::new(SessionManager::new(SessionConfig::default())),
        quick(),
        None,
    )
    .unwrap();
    assert_eq!(unknown.prune().await.unwrap(), 0);
    assert!(store.file(&forty).is_some());
}
