// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The reader of a host's hook journal (ADR 0037, "One journal per host").
//!
//! `tauminus-guard journal` streams the journal over one exec channel per
//! host (D47). The [`Decoder`] turns those bytes into [`JournalItem`]s:
//!
//! - It tracks the position from the header lines and the line lengths, so
//!   a reconnect continues after the last complete line.
//! - A truncated last line waits until it is complete; after a reconnect it
//!   is read again from the stored offset.
//! - A line over 4 KiB, one that does not parse, or one of an agent this
//!   device does not watch is dropped and counted.
//! - A number not above the agent's last is a repeat and is dropped; a
//!   number that skips is lost evidence, passed on as a gap.
//!
//! [`JournalReader::read`] runs one stream into a channel bounded at
//! [`EVIDENCE_CAPACITY`]. It reads the next bytes only once the items of the
//! last ones are sent, so a full channel holds back the reader and the exec
//! channel, never a hook on the host, which only appends to a file.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde::Deserialize;
use tauminus_app::ports::{AgentEventSource, EventSourceError, JournalItem};
use tauminus_domain::HostRef;
use tauminus_domain::agent_journal::{
    CAUGHT_UP, EVIDENCE_CAPACITY, MAX_LINE, Position, START_CONTINUE, START_RESTART,
};
use tauminus_domain::agent_launch::LaunchToken;
use tauminus_domain::agent_status::{Evidence, HookReport, HostTime, InputKind, Outcome, Stamp};
use tokio::sync::mpsc;

/// The bounded channel between a reader and its consumer.
#[must_use]
pub fn journal_channel() -> (mpsc::Sender<JournalItem>, mpsc::Receiver<JournalItem>) {
    mpsc::channel(EVIDENCE_CAPACITY)
}

/// The agent keys this device watches on one host. The launcher adds a key
/// before the agent starts, so its first event is never unknown.
#[derive(Debug, Clone, Default)]
pub struct Watched(Arc<Mutex<HashSet<LaunchToken>>>);

impl Watched {
    pub fn watch(&self, agent: LaunchToken) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(agent);
    }

    pub fn forget(&self, agent: &LaunchToken) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(agent);
    }

    fn contains(&self, agent: &LaunchToken) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(agent)
    }
}

/// Lines the reader dropped, by cause. Shared, so a view can read them while
/// the reader runs.
#[derive(Debug, Default)]
pub struct Dropped {
    /// Over [`MAX_LINE`] bytes, the newline included.
    pub too_long: AtomicU64,
    /// Not a header, an event or a marker, or a field out of its bounds.
    pub malformed: AtomicU64,
    /// An agent key this device does not watch.
    pub unknown_agent: AtomicU64,
    /// A number not above the agent's last.
    pub repeated: AtomicU64,
}

impl Dropped {
    fn count(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

/// One event line, as `tauminus-guard status` writes it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventLine {
    agent: String,
    seq: u64,
    ms: u64,
    event: String,
    #[serde(default)]
    kind: Option<String>,
    // Read so a line with it parses; the tool is for Explain status later.
    #[serde(default)]
    #[expect(dead_code, reason = "the tool name is kept for Explain status (M5-11)")]
    tool: Option<String>,
}

/// A header line.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HeaderLine {
    generation: u64,
    #[expect(dead_code, reason = "checked as part of the header's shape")]
    created_ms: u64,
}

/// What a hook event says (ADR 0037, spike `M5-01`): the events both
/// measured CLIs send. Another event, such as `SubagentStop`, is not
/// evidence. `Stop` ends a turn the agent finished itself; Codex `Interrupt`
/// is the user asking it to stop.
#[must_use]
pub fn hook_report(event: &str, kind: Option<&str>) -> Option<HookReport> {
    let kind = match kind {
        Some("permission") => Some(InputKind::Permission),
        Some("question") => Some(InputKind::Question),
        Some("auth") => Some(InputKind::SignIn),
        _ => None,
    };
    Some(match event {
        "SessionStart" => HookReport::Idle,
        "UserPromptSubmit" | "PreToolUse" | "PostToolUse" => HookReport::Working,
        "PermissionRequest" => HookReport::NeedsInput(kind.or(Some(InputKind::Permission))),
        "Notification" if kind.is_some() => HookReport::NeedsInput(kind),
        "Stop" => HookReport::TurnEnded(Outcome::Completed),
        "Interrupt" => HookReport::Cancelled,
        "SessionEnd" => HookReport::SessionEnded,
        _ => return None,
    })
}

/// Turns the journal stream of one host into items. Keeps the position and
/// each agent's last number across streams.
#[derive(Debug)]
pub struct Decoder {
    watched: Watched,
    dropped: Arc<Dropped>,
    position: Option<Position>,
    last: HashMap<LaunchToken, u64>,
    /// The bytes of a line not complete yet.
    partial: Vec<u8>,
    /// The line being read is over the limit: skip to its end.
    skipping: bool,
    /// Bytes of the line being skipped, for the position.
    skipped: u64,
    /// The next line is the stream's start line.
    at_start: bool,
}

impl Decoder {
    /// `from` is the stored position, if any.
    #[must_use]
    pub fn new(watched: Watched, from: Option<Position>) -> Self {
        Self {
            watched,
            dropped: Arc::default(),
            position: from,
            last: HashMap::new(),
            partial: Vec::new(),
            skipping: false,
            skipped: 0,
            at_start: true,
        }
    }

    /// The position after the last complete line read: what to store, and
    /// where the next stream starts.
    #[must_use]
    pub fn position(&self) -> Option<Position> {
        self.position
    }

    #[must_use]
    pub fn dropped(&self) -> Arc<Dropped> {
        Arc::clone(&self.dropped)
    }

    /// A new stream starts from [`position`](Self::position): a partial line
    /// of the last stream is read again from there.
    pub fn begin(&mut self) {
        self.partial.clear();
        self.skipping = false;
        self.skipped = 0;
        self.at_start = true;
    }

    /// Reads `bytes` and appends what they say to `out`. O(bytes).
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<JournalItem>) {
        let mut rest = bytes;
        while !rest.is_empty() {
            let end = rest.iter().position(|&b| b == b'\n');
            let (piece, complete) = match end {
                Some(i) => (&rest[..=i], true),
                None => (rest, false),
            };
            rest = &rest[piece.len()..];
            if self.skipping {
                self.skipped += piece.len() as u64;
                if complete {
                    let length = self.skipped;
                    self.skipping = false;
                    self.skipped = 0;
                    Dropped::count(&self.dropped.too_long);
                    self.advance(length);
                }
                continue;
            }
            if self.partial.len() + piece.len() > MAX_LINE {
                self.skipping = true;
                self.skipped = (self.partial.len() + piece.len()) as u64;
                self.partial.clear();
                if complete {
                    let length = self.skipped;
                    self.skipping = false;
                    self.skipped = 0;
                    Dropped::count(&self.dropped.too_long);
                    self.advance(length);
                }
                continue;
            }
            self.partial.extend_from_slice(piece);
            if complete {
                let line = std::mem::take(&mut self.partial);
                self.line(&line, out);
            }
        }
    }

    fn advance(&mut self, length: u64) {
        if let Some(position) = &mut self.position {
            position.offset = position.offset.saturating_add(length);
        }
    }

    /// One complete line, its newline included.
    fn line(&mut self, line: &[u8], out: &mut Vec<JournalItem>) {
        // A restart can also come while following, when the generation
        // after the one being read was rotated away.
        if line == START_RESTART {
            self.at_start = false;
            self.position = None;
            self.last.clear();
            out.push(JournalItem::Restarted);
            return;
        }
        if self.at_start {
            self.at_start = false;
            if line == START_CONTINUE {
                return;
            }
            // Not a start line, so not the helper's stream: count it.
            Dropped::count(&self.dropped.malformed);
            return;
        }
        if line == CAUGHT_UP {
            if let Some(position) = self.position {
                out.push(JournalItem::CaughtUp { position });
            }
            return;
        }
        let length = line.len() as u64;
        let body = &line[..line.len() - 1];
        if let Ok(header) = serde_json::from_slice::<HeaderLine>(body) {
            self.position = Some(Position {
                generation: header.generation,
                offset: length,
            });
            return;
        }
        self.advance(length);
        let Ok(event) = serde_json::from_slice::<EventLine>(body) else {
            Dropped::count(&self.dropped.malformed);
            return;
        };
        let Ok(agent) = LaunchToken::parse(&event.agent) else {
            Dropped::count(&self.dropped.malformed);
            return;
        };
        if !self.watched.contains(&agent) {
            Dropped::count(&self.dropped.unknown_agent);
            return;
        }
        if let Some(&last) = self.last.get(&agent) {
            if event.seq <= last {
                Dropped::count(&self.dropped.repeated);
                return;
            }
            if event.seq > last.saturating_add(1) {
                out.push(JournalItem::Gap {
                    agent: agent.clone(),
                    last,
                    next: event.seq,
                });
            }
        }
        self.last.insert(agent.clone(), event.seq);
        let (Some(report), Some(position)) = (
            hook_report(&event.event, event.kind.as_deref()),
            self.position,
        ) else {
            return;
        };
        out.push(JournalItem::Evidence {
            agent,
            evidence: Evidence::Hook(
                Stamp {
                    seq: event.seq,
                    at: HostTime(event.ms),
                },
                report,
            ),
            position,
        });
    }
}

/// Why a read ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadEnd {
    /// The stream ended: the link dropped. Read again after a reconnect.
    Ended,
    /// The consumer dropped its receiver.
    Closed,
    Failed(EventSourceError),
}

impl fmt::Display for ReadEnd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ended => f.write_str("the journal stream ended"),
            Self::Closed => f.write_str("nothing reads the journal any more"),
            Self::Failed(error) => error.fmt(f),
        }
    }
}

/// Reads one host's journal, one stream per connection.
#[derive(Debug)]
pub struct JournalReader {
    host: HostRef,
    decoder: Decoder,
}

impl JournalReader {
    /// `from` is the position stored for this host, if any.
    #[must_use]
    pub fn new(host: HostRef, watched: Watched, from: Option<Position>) -> Self {
        Self {
            host,
            decoder: Decoder::new(watched, from),
        }
    }

    #[must_use]
    pub fn position(&self) -> Option<Position> {
        self.decoder.position()
    }

    #[must_use]
    pub fn dropped(&self) -> Arc<Dropped> {
        self.decoder.dropped()
    }

    /// Opens the stream from the stored position and passes its items on in
    /// order until it ends. After a reconnect, call it again: it continues
    /// after the last complete line, so events written while the link was
    /// down arrive in order and none twice.
    pub async fn read(
        &mut self,
        source: &dyn AgentEventSource,
        to: &mpsc::Sender<JournalItem>,
    ) -> ReadEnd {
        let mut stream = match source.open(&self.host, self.decoder.position()).await {
            Ok(stream) => stream,
            Err(error) => return ReadEnd::Failed(error),
        };
        self.decoder.begin();
        let mut items = Vec::new();
        loop {
            let bytes = match stream.next().await {
                Ok(Some(bytes)) => bytes,
                Ok(None) => return ReadEnd::Ended,
                Err(error) => return ReadEnd::Failed(error),
            };
            self.decoder.feed(&bytes, &mut items);
            for item in items.drain(..) {
                // A full channel waits here, before the next bytes are read.
                if to.send(item).await.is_err() {
                    return ReadEnd::Closed;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
