// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::VecDeque;
use std::sync::atomic::AtomicUsize;

use tauminus_app::ports::{BoxFuture, JournalStream};
use tauminus_domain::HostId;
use tauminus_domain::agent_journal::ReadFrom;

use super::*;

const AGENT: &str = "0123456789abcdef0123456789abcdef";
const OTHER: &str = "fedcba9876543210fedcba9876543210";

fn token(text: &str) -> LaunchToken {
    LaunchToken::parse(text).unwrap()
}

fn watched(agents: &[&str]) -> Watched {
    let watched = Watched::default();
    for agent in agents {
        watched.watch(token(agent));
    }
    watched
}

fn header(generation: u64) -> String {
    format!("{{\"generation\":{generation},\"created_ms\":1}}\n")
}

fn event(agent: &str, seq: u64, name: &str) -> String {
    format!(
        "{{\"agent\":\"{agent}\",\"seq\":{seq},\"ms\":{},\"event\":\"{name}\"}}\n",
        100 + seq
    )
}

fn hook(seq: u64, report: HookReport) -> Evidence {
    Evidence::Hook(
        Stamp {
            seq,
            at: HostTime(100 + seq),
        },
        report,
    )
}

fn feed(decoder: &mut Decoder, text: &str) -> Vec<JournalItem> {
    let mut out = Vec::new();
    decoder.feed(text.as_bytes(), &mut out);
    out
}

fn at(generation: u64, offset: usize) -> Position {
    Position {
        generation,
        offset: offset as u64,
    }
}

#[test]
fn hook_events_map_to_the_evidence_of_adr_0037() {
    let cases = [
        ("SessionStart", None, Some(HookReport::Idle)),
        ("UserPromptSubmit", None, Some(HookReport::Working)),
        ("PreToolUse", None, Some(HookReport::Working)),
        ("PostToolUse", None, Some(HookReport::Working)),
        (
            "PermissionRequest",
            Some("permission"),
            Some(HookReport::NeedsInput(Some(InputKind::Permission))),
        ),
        (
            "Notification",
            Some("permission"),
            Some(HookReport::NeedsInput(Some(InputKind::Permission))),
        ),
        ("Notification", None, None),
        (
            "Stop",
            None,
            Some(HookReport::TurnEnded(Outcome::Completed)),
        ),
        ("Interrupt", None, Some(HookReport::Cancelled)),
        ("SessionEnd", None, Some(HookReport::SessionEnded)),
        ("SubagentStop", None, None),
    ];
    for (name, kind, expected) in cases {
        assert_eq!(hook_report(name, kind), expected, "{name} {kind:?}");
    }
}

#[test]
fn a_stream_becomes_evidence_with_the_position_after_each_line() {
    let mut decoder = Decoder::new(watched(&[AGENT]), None);
    let first = event(AGENT, 1, "SessionStart");
    let second = event(AGENT, 2, "UserPromptSubmit");
    let text = format!(
        "{{\"start\":\"restart\"}}\n{}{first}{second}{{\"caught_up\":true}}\n",
        header(1)
    );
    let end = header(1).len() + first.len() + second.len();
    assert_eq!(
        feed(&mut decoder, &text),
        [
            JournalItem::Restarted,
            JournalItem::Evidence {
                agent: token(AGENT),
                evidence: hook(1, HookReport::Idle),
                position: at(1, header(1).len() + first.len()),
            },
            JournalItem::Evidence {
                agent: token(AGENT),
                evidence: hook(2, HookReport::Working),
                position: at(1, end),
            },
            JournalItem::CaughtUp {
                position: at(1, end)
            },
        ]
    );
    assert_eq!(decoder.position(), Some(at(1, end)));
}

#[test]
fn a_truncated_last_line_is_skipped_and_read_again_when_complete() {
    let start = header(1).len();
    let mut decoder = Decoder::new(watched(&[AGENT]), Some(at(1, start)));
    let line = event(AGENT, 1, "Stop");
    let (head, tail) = line.split_at(20);
    // Within one stream the rest completes it.
    let mut items = feed(&mut decoder, &format!("{{\"start\":\"continue\"}}\n{head}"));
    assert_eq!(items, []);
    assert_eq!(decoder.position(), Some(at(1, start)));
    items = feed(&mut decoder, tail);
    assert_eq!(items.len(), 1);

    // A stream that ends inside a line: the next one starts at the stored
    // offset, and the whole line is read once.
    let mut decoder = Decoder::new(watched(&[AGENT]), Some(at(1, start)));
    let cut = feed(&mut decoder, &format!("{{\"start\":\"continue\"}}\n{head}"));
    assert_eq!(cut, []);
    decoder.begin();
    let items = feed(&mut decoder, &format!("{{\"start\":\"continue\"}}\n{line}"));
    assert_eq!(
        items,
        [JournalItem::Evidence {
            agent: token(AGENT),
            evidence: hook(1, HookReport::TurnEnded(Outcome::Completed)),
            position: at(1, start + line.len()),
        }]
    );
}

#[test]
fn a_long_line_or_an_unknown_key_is_dropped_and_counted() {
    let start = header(1).len();
    let mut decoder = Decoder::new(watched(&[AGENT]), Some(at(1, start)));
    let long = format!("{}\n", "x".repeat(MAX_LINE));
    let stranger = event(OTHER, 1, "SessionStart");
    let malformed = "{\"agent\":1}\n";
    let good = event(AGENT, 1, "SessionStart");
    let mut items = feed(&mut decoder, "{\"start\":\"continue\"}\n");
    // The long line arrives in pieces, so it is never held whole.
    for piece in long.as_bytes().chunks(1000) {
        decoder.feed(piece, &mut items);
    }
    items.extend(feed(&mut decoder, &format!("{stranger}{malformed}{good}")));
    let dropped = decoder.dropped();
    assert_eq!(dropped.too_long.load(Ordering::Relaxed), 1);
    assert_eq!(dropped.unknown_agent.load(Ordering::Relaxed), 1);
    assert_eq!(dropped.malformed.load(Ordering::Relaxed), 1);
    // The offset still moves past every dropped line.
    let end = start + long.len() + stranger.len() + malformed.len() + good.len();
    assert_eq!(
        items,
        [JournalItem::Evidence {
            agent: token(AGENT),
            evidence: hook(1, HookReport::Idle),
            position: at(1, end),
        }]
    );
    // A line of exactly the limit is read.
    let mut decoder = Decoder::new(watched(&[AGENT]), Some(at(1, start)));
    let padded = format!(
        "{{\"agent\":\"{AGENT}\",\"seq\":1,\"ms\":0,\"event\":\"Stop\",\"tool\":\"{}\"}}\n",
        "t".repeat(MAX_LINE - 85)
    );
    assert_eq!(padded.len(), MAX_LINE);
    let items = feed(
        &mut decoder,
        &format!("{{\"start\":\"continue\"}}\n{padded}"),
    );
    assert_eq!(items.len(), 1);
}

#[test]
fn a_repeated_number_is_dropped_and_a_skipped_one_is_a_gap() {
    let start = header(1).len();
    let mut decoder = Decoder::new(watched(&[AGENT]), Some(at(1, start)));
    let text = format!(
        "{{\"start\":\"continue\"}}\n{}{}{}",
        event(AGENT, 1, "SessionStart"),
        event(AGENT, 1, "SessionStart"),
        event(AGENT, 4, "Stop"),
    );
    let items = feed(&mut decoder, &text);
    assert_eq!(decoder.dropped().repeated.load(Ordering::Relaxed), 1);
    assert!(matches!(items[0], JournalItem::Evidence { .. }));
    assert_eq!(
        items[1],
        JournalItem::Gap {
            agent: token(AGENT),
            last: 1,
            next: 4
        }
    );
    assert!(matches!(items[2], JournalItem::Evidence { .. }));
}

#[test]
fn a_rotation_resets_the_offset_and_a_restart_forgets_the_numbers() {
    let start = header(1).len();
    let mut decoder = Decoder::new(watched(&[AGENT]), Some(at(1, start)));
    let text = format!(
        "{{\"start\":\"continue\"}}\n{}{}{}",
        event(AGENT, 5, "SessionStart"),
        header(2),
        event(AGENT, 6, "Stop"),
    );
    feed(&mut decoder, &text);
    assert_eq!(
        decoder.position(),
        Some(at(2, header(2).len() + event(AGENT, 6, "Stop").len()))
    );
    // The journal was recreated: numbers start again at 1.
    decoder.begin();
    let text = format!(
        "{{\"start\":\"restart\"}}\n{}{}",
        header(1),
        event(AGENT, 1, "SessionStart"),
    );
    let items = feed(&mut decoder, &text);
    assert_eq!(items[0], JournalItem::Restarted);
    assert!(matches!(items[1], JournalItem::Evidence { .. }));
    assert_eq!(decoder.dropped().repeated.load(Ordering::Relaxed), 0);
}

#[test]
fn a_restart_while_following_forgets_the_position_and_the_numbers() {
    let mut decoder = Decoder::new(watched(&[AGENT]), None);
    let text = format!(
        "{{\"start\":\"restart\"}}\n{}{}{{\"caught_up\":true}}\n",
        header(1),
        event(AGENT, 1, "SessionStart"),
    );
    feed(&mut decoder, &text);
    // Generation 2 was rotated away before the stream reached it.
    let text = format!(
        "{{\"start\":\"restart\"}}\n{}{}{}{}{{\"caught_up\":true}}\n",
        header(3),
        event(AGENT, 7, "UserPromptSubmit"),
        header(4),
        event(AGENT, 8, "Stop"),
    );
    let items = feed(&mut decoder, &text);
    let position = at(4, header(4).len() + event(AGENT, 8, "Stop").len());
    assert_eq!(items[0], JournalItem::Restarted);
    // No gap from 1 to 7: the numbers before the restart are forgotten.
    assert!(
        !items
            .iter()
            .any(|item| matches!(item, JournalItem::Gap { .. })),
        "{items:?}"
    );
    assert_eq!(items.last(), Some(&JournalItem::CaughtUp { position }));
    assert_eq!(decoder.position(), Some(position));
    assert_eq!(decoder.dropped().malformed.load(Ordering::Relaxed), 0);
}

/// A host's journal files, streamed the way `tauminus-guard journal` does,
/// in small pieces. Each stream ends after the backlog: the link drops.
#[derive(Default)]
struct FakeHost {
    /// Oldest first: the previous file, then the current one.
    files: Mutex<Vec<(u64, String)>>,
    opened: Mutex<Vec<Option<Position>>>,
    /// Bytes per piece.
    piece: usize,
    /// Every `next` call, across streams.
    reads: Arc<AtomicUsize>,
    /// Keep the stream open after the backlog instead of ending it.
    hold: bool,
}

impl FakeHost {
    fn new(piece: usize) -> Self {
        Self {
            files: Mutex::new(vec![(1, header(1))]),
            piece,
            ..Self::default()
        }
    }

    fn append(&self, line: &str) {
        self.files
            .lock()
            .unwrap()
            .last_mut()
            .unwrap()
            .1
            .push_str(line);
    }

    fn rotate(&self) {
        let mut files = self.files.lock().unwrap();
        let generation = files.last().unwrap().0 + 1;
        files.push((generation, header(generation)));
        if files.len() > 2 {
            files.remove(0);
        }
    }

    fn stream_bytes(&self, from: Option<Position>) -> String {
        let files = self.files.lock().unwrap();
        let (generation, current) = files.last().unwrap();
        let previous = files.len().checked_sub(2).map(|i| &files[i].1);
        let mut out = String::new();
        match ReadFrom::plan(from, *generation) {
            ReadFrom::Current { offset } => {
                out.push_str("{\"start\":\"continue\"}\n");
                out.push_str(&current[usize::try_from(offset).unwrap()..]);
            }
            ReadFrom::Previous { offset } => {
                out.push_str("{\"start\":\"continue\"}\n");
                out.push_str(&previous.unwrap()[usize::try_from(offset).unwrap()..]);
                out.push_str(current);
            }
            ReadFrom::Restart => {
                out.push_str("{\"start\":\"restart\"}\n");
                out.push_str(previous.map_or("", String::as_str));
                out.push_str(current);
            }
        }
        out.push_str("{\"caught_up\":true}\n");
        out
    }
}

struct FakeStream {
    pieces: VecDeque<Vec<u8>>,
    reads: Arc<AtomicUsize>,
    hold: bool,
}

impl JournalStream for FakeStream {
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, EventSourceError>> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        let piece = self.pieces.pop_front();
        let hold = self.hold;
        Box::pin(async move {
            if piece.is_none() && hold {
                std::future::pending::<()>().await;
            }
            Ok(piece)
        })
    }
}

impl AgentEventSource for FakeHost {
    fn open<'a>(
        &'a self,
        _host: &'a HostRef,
        from: Option<Position>,
    ) -> BoxFuture<'a, Result<Box<dyn JournalStream>, EventSourceError>> {
        self.opened.lock().unwrap().push(from);
        let bytes = self.stream_bytes(from).into_bytes();
        let pieces = bytes.chunks(self.piece).map(<[u8]>::to_vec).collect();
        let stream = FakeStream {
            pieces,
            reads: Arc::clone(&self.reads),
            hold: self.hold,
        };
        Box::pin(async move { Ok(Box::new(stream) as Box<dyn JournalStream>) })
    }
}

fn host() -> HostRef {
    HostRef::Saved(HostId::parse("web-1").unwrap())
}

fn drain(rx: &mut mpsc::Receiver<JournalItem>) -> Vec<JournalItem> {
    let mut items = Vec::new();
    while let Ok(item) = rx.try_recv() {
        items.push(item);
    }
    items
}

fn seqs(items: &[JournalItem]) -> Vec<u64> {
    items
        .iter()
        .filter_map(|item| match item {
            JournalItem::Evidence { evidence, .. } => Some(evidence.stamp().seq),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn events_written_while_the_link_was_down_arrive_in_order_after_reconnect() {
    let host_journal = FakeHost::new(7);
    host_journal.append(&event(AGENT, 1, "SessionStart"));
    let (tx, mut rx) = journal_channel();
    let mut reader = JournalReader::new(host(), watched(&[AGENT]), None);
    assert_eq!(reader.read(&host_journal, &tx).await, ReadEnd::Ended);
    let first = drain(&mut rx);
    assert_eq!(first[0], JournalItem::Restarted);
    assert_eq!(seqs(&first), [1]);
    assert!(matches!(first.last(), Some(JournalItem::CaughtUp { .. })));

    // The link is down: the agent goes on, and the journal rotates once.
    host_journal.append(&event(AGENT, 2, "UserPromptSubmit"));
    host_journal.append(&event(AGENT, 3, "PreToolUse"));
    host_journal.rotate();
    host_journal.append(&event(AGENT, 4, "Stop"));

    assert_eq!(reader.read(&host_journal, &tx).await, ReadEnd::Ended);
    let second = drain(&mut rx);
    assert!(!second.contains(&JournalItem::Restarted));
    assert_eq!(seqs(&second), [2, 3, 4]);
    // The second stream asked for the stored position, one generation back.
    let opened = host_journal.opened.lock().unwrap().clone();
    assert_eq!(opened[0], None);
    assert_eq!(opened[1].map(|p| p.generation), Some(1));
    assert_eq!(
        reader.position(),
        Some(at(2, header(2).len() + event(AGENT, 4, "Stop").len()))
    );
}

#[tokio::test]
async fn a_full_channel_holds_the_reader_back_and_never_the_host() {
    let mut host_journal = FakeHost::new(usize::MAX);
    host_journal.hold = true;
    let total = EVIDENCE_CAPACITY * 3;
    for seq in 1..=total as u64 {
        host_journal.append(&event(AGENT, seq, "PreToolUse"));
    }
    // One line per piece.
    host_journal.piece = event(AGENT, 1, "PreToolUse").len();
    let host_journal = Arc::new(host_journal);
    let reads = Arc::clone(&host_journal.reads);
    let (tx, mut rx) = journal_channel();
    let reader_host = Arc::clone(&host_journal);
    let task = tokio::spawn(async move {
        let mut reader = JournalReader::new(host(), watched(&[AGENT]), None);
        reader.read(reader_host.as_ref(), &tx).await
    });
    // Nobody receives: the reader stops at the channel's capacity.
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    let read_while_full = reads.load(Ordering::Relaxed);
    assert!(read_while_full < total / 2, "{read_while_full}");
    assert!(!task.is_finished());
    // The host still appends: a hook never waits on the reader.
    host_journal.append(&event(OTHER, 1, "SessionStart"));
    // Draining lets every line through, in order.
    let mut got = Vec::new();
    while got.len() < total {
        if let Some(JournalItem::Evidence { evidence, .. }) = rx.recv().await {
            got.push(evidence.stamp().seq);
        }
    }
    assert_eq!(got, (1..=total as u64).collect::<Vec<_>>());
    task.abort();
}
