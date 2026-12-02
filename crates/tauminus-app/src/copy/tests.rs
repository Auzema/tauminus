// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tauminus_domain::tail_start;
use tokio::sync::watch;

use super::*;
use crate::fakes::{FakeFile, FakeSftp};

const MIB: usize = 1024 * 1024;

/// Bytes no two blocks of which are alike, so a block in the wrong place
/// changes the result.
fn pattern(size: usize) -> Vec<u8> {
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut out = Vec::with_capacity(size);
    while out.len() < size {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.extend_from_slice(&state.to_le_bytes());
    }
    out.truncate(size);
    out
}

fn job(from: &str, to: &str) -> HostCopy {
    HostCopy {
        from: from.into(),
        from_host: "db".into(),
        to: to.into(),
        to_host: "web".into(),
        overwrite: true,
        state: "/state".into(),
        resume: true,
    }
}

struct World {
    src: FakeSftp,
    dst: FakeSftp,
}

fn world(data: Vec<u8>, modified: Option<u64>, mode: Option<u32>) -> World {
    let (src, dst) = (FakeSftp::default(), FakeSftp::default());
    // One meter for both, so the bytes in memory between them are counted.
    *dst.store.meter.lock().unwrap() = Arc::clone(&src.store.meter.lock().unwrap());
    src.store.files.lock().unwrap().insert(
        "/srv/a.bin".into(),
        FakeFile {
            data,
            modified,
            mode,
        },
    );
    World { src, dst }
}

fn never() -> watch::Receiver<()> {
    let (stop, receiver) = watch::channel(());
    std::mem::forget(stop);
    receiver
}

fn channel() -> (
    watch::Sender<TransferProgress>,
    watch::Receiver<TransferProgress>,
) {
    watch::channel(TransferProgress::default())
}

async fn run(w: &World, copy_job: &HostCopy) -> Result<u64, SftpError> {
    copy(&w.src, &w.dst, copy_job, channel().0, never()).await
}

fn stored(w: &World, path: &str) -> FakeFile {
    w.dst
        .store
        .files
        .lock()
        .unwrap()
        .get(path)
        .cloned()
        .unwrap()
}

#[tokio::test]
async fn the_bytes_between_reader_and_writer_never_exceed_8_mib() {
    let size = 48 * MIB;
    let w = world(pattern(size), Some(1_700_000_000), Some(0o644));
    // Big requests and a writer that is slow: an unbounded reader would
    // have the whole file in memory long before the writer is done.
    w.src.store.chunk.store(256 * 1024, Ordering::SeqCst);
    w.dst.store.chunk.store(256 * 1024, Ordering::SeqCst);
    *w.dst.store.write_delay.lock().unwrap() = Duration::from_millis(3);
    let moved = run(&w, &job("/srv/a.bin", "/out/a.bin")).await.unwrap();
    assert_eq!(moved, size as u64);
    let meter = Arc::clone(&w.src.store.meter.lock().unwrap());
    let peak = meter.peak.load(Ordering::SeqCst);
    assert!(peak <= BUDGET, "{peak} bytes in memory at once");
    assert!(
        peak >= BUDGET / 2,
        "the pipeline fills its budget, so the bound is the budget's: {peak}"
    );
    assert_eq!(meter.held.load(Ordering::SeqCst), 0, "nothing is left held");
    assert_eq!(
        w.dst.store.checkpoints.load(Ordering::SeqCst),
        1,
        "the prefix is saved every 32 MiB"
    );
    assert_eq!(stored(&w, "/out/a.bin").data, pattern(size));
    assert!(w.dst.store.parts.lock().unwrap().is_empty());
    assert_eq!(w.src.store.closed_reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn mtime_and_mode_arrive_and_a_0600_file_stays_0600() {
    let w = world(pattern(300_000), Some(1_650_000_123), Some(0o600));
    run(&w, &job("/srv/a.bin", "/out/a.bin")).await.unwrap();
    let file = stored(&w, "/out/a.bin");
    assert_eq!(file.mode, Some(0o600));
    assert_eq!(file.modified, Some(1_650_000_123));
    let (_, meta) = w.dst.store.finished.lock().unwrap()[0].clone();
    assert_eq!(meta.mode, Some(0o600));
}

#[tokio::test]
async fn a_replaced_file_keeps_the_narrower_mode_and_no_special_bits() {
    let w = world(pattern(1000), Some(5), Some(0o4755));
    w.dst.store.files.lock().unwrap().insert(
        "/out/a.bin".into(),
        FakeFile {
            data: b"old".to_vec(),
            modified: Some(1),
            mode: Some(0o640),
        },
    );
    run(&w, &job("/srv/a.bin", "/out/a.bin")).await.unwrap();
    assert_eq!(stored(&w, "/out/a.bin").mode, Some(0o640), "never widened");
    let fresh = world(pattern(1000), Some(5), Some(0o4755));
    run(&fresh, &job("/srv/a.bin", "/out/b.bin")).await.unwrap();
    assert_eq!(stored(&fresh, "/out/b.bin").mode, Some(0o755));
}

#[tokio::test]
async fn nothing_replaces_an_existing_file_unless_asked() {
    let w = world(pattern(10), Some(5), Some(0o644));
    w.dst.store.files.lock().unwrap().insert(
        "/out/a.bin".into(),
        FakeFile {
            data: b"mine".to_vec(),
            ..FakeFile::default()
        },
    );
    let mut refusing = job("/srv/a.bin", "/out/a.bin");
    refusing.overwrite = false;
    let result = run(&w, &refusing).await;
    assert!(matches!(result, Err(SftpError::Exists(_))), "{result:?}");
    assert_eq!(stored(&w, "/out/a.bin").data, b"mine");
    assert_eq!(w.src.store.closed_reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_interrupted_copy_resumes_from_the_destination_part_file() {
    let size = 6 * MIB;
    let w = world(pattern(size), Some(42), Some(0o644));
    let copy_job = job("/srv/a.bin", "/out/a.bin");
    // The connection drops once 2 MiB are in place.
    *w.dst.store.cut_at.lock().unwrap() = Some(2 * MIB as u64);
    let first = run(&w, &copy_job).await;
    assert!(matches!(first, Err(SftpError::Closed)), "{first:?}");
    assert!(
        !w.dst.store.files.lock().unwrap().contains_key("/out/a.bin"),
        "not in place until whole"
    );
    let acked = w.dst.store.parts.lock().unwrap()["/out/a.bin"].acked;
    assert!(acked > 0 && acked < size as u64, "{acked}");
    w.src.store.reads.lock().unwrap().clear();
    let (tx, rx) = channel();
    let moved = copy(&w.src, &w.dst, &copy_job, tx, never()).await.unwrap();
    assert_eq!(rx.borrow().resumed_from, acked);
    assert_eq!(moved, size as u64 - acked, "only the rest moved");
    assert_eq!(stored(&w, "/out/a.bin").data, pattern(size));
    let reads = w.src.store.reads.lock().unwrap().clone();
    let floor = tail_start(acked);
    assert!(
        reads.iter().all(|(at, _)| *at >= floor),
        "nothing before the tail check was read again"
    );
    assert_eq!(w.dst.store.restarts.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_part_file_that_does_not_match_the_source_starts_over() {
    let size = 3 * MIB;
    let w = world(pattern(size), Some(42), Some(0o644));
    let copy_job = job("/srv/a.bin", "/out/a.bin");
    *w.dst.store.cut_at.lock().unwrap() = Some(MIB as u64);
    let _ = run(&w, &copy_job).await;
    // Someone changed the bytes before the resume point.
    {
        let mut parts = w.dst.store.parts.lock().unwrap();
        let part = parts.get_mut("/out/a.bin").unwrap();
        let end = usize::try_from(part.acked).unwrap();
        part.data[end - 10] ^= 0xff;
    }
    let (tx, rx) = channel();
    let moved = copy(&w.src, &w.dst, &copy_job, tx, never()).await.unwrap();
    assert_eq!(w.dst.store.restarts.load(Ordering::SeqCst), 1);
    assert_eq!(rx.borrow().resumed_from, 0);
    assert_eq!(moved, size as u64);
    assert_eq!(stored(&w, "/out/a.bin").data, pattern(size));
}

#[tokio::test]
async fn a_source_that_changed_during_the_copy_is_not_a_complete_copy() {
    let w = world(pattern(2 * MIB), Some(42), Some(0o644));
    *w.dst.store.write_delay.lock().unwrap() = Duration::from_millis(100);
    let touch = async {
        tokio::time::sleep(Duration::from_millis(30)).await;
        w.src
            .store
            .files
            .lock()
            .unwrap()
            .get_mut("/srv/a.bin")
            .unwrap()
            .modified = Some(43);
    };
    let copy_job = job("/srv/a.bin", "/out/a.bin");
    let (result, ()) = tokio::join!(run(&w, &copy_job), touch);
    assert!(matches!(result, Err(SftpError::Changed)), "{result:?}");
    assert!(!w.dst.store.files.lock().unwrap().contains_key("/out/a.bin"));
}

#[tokio::test]
async fn a_cancel_stops_it_and_leaves_the_part_file_for_a_resume() {
    let w = world(pattern(8 * MIB), Some(42), Some(0o644));
    *w.dst.store.write_delay.lock().unwrap() = Duration::from_millis(50);
    let (stop, cancel) = watch::channel(());
    let copy_job = job("/srv/a.bin", "/out/a.bin");
    let stopper = async {
        tokio::time::sleep(Duration::from_millis(120)).await;
        drop(stop);
    };
    let (result, ()) = tokio::join!(
        copy(&w.src, &w.dst, &copy_job, channel().0, cancel),
        stopper
    );
    assert!(matches!(result, Err(SftpError::Cancelled)), "{result:?}");
    assert!(w.dst.store.parts.lock().unwrap().contains_key("/out/a.bin"));
    assert_eq!(w.src.store.closed_reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_empty_file_and_one_that_is_not_a_chunk_multiple_copy_whole() {
    for size in [0, 1, 65_536, 65_537, 3 * 65_536 - 1] {
        let w = world(pattern(size), Some(7), Some(0o644));
        let moved = run(&w, &job("/srv/a.bin", "/out/a.bin")).await.unwrap();
        assert_eq!(moved, size as u64);
        assert_eq!(stored(&w, "/out/a.bin").data, pattern(size), "{size}");
    }
}

#[tokio::test]
async fn a_source_without_a_time_never_resumes() {
    let size = 3 * MIB;
    let w = world(pattern(size), None, Some(0o644));
    let copy_job = job("/srv/a.bin", "/out/a.bin");
    *w.dst.store.cut_at.lock().unwrap() = Some(MIB as u64);
    let _ = run(&w, &copy_job).await;
    let (tx, rx) = channel();
    copy(&w.src, &w.dst, &copy_job, tx, never()).await.unwrap();
    assert_eq!(
        rx.borrow().resumed_from,
        0,
        "a changed file cannot be told apart"
    );
    assert_eq!(stored(&w, "/out/a.bin").data, pattern(size));
}
