// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Status reports and notifications an agent writes into its terminal
//! output: OSC 7501, OSC 9, OSC 777 and BEL (spec 2.3, ADR 0037).
//!
//! [`OscScanner`] reads output chunk by chunk and keeps the state of a
//! sequence split across chunks. It understands 7-bit sequences only: an OSC
//! starts with `ESC ]` and ends with BEL or `ESC \`. The 8-bit forms (0x9D,
//! 0x9C) are not recognised, because in UTF-8 output those bytes are
//! continuation bytes of ordinary text. The UTF-8 encoding of U+009C (`C2 9C`)
//! does not end an OSC either: its bytes stay in the payload, where they make
//! an OSC 7501 value invalid.
//!
//! As in a VT parser, an ESC inside an OSC that is not followed by `\`
//! abandons the OSC and starts a new escape sequence, and CAN or SUB abandons
//! it. DCS, SOS, PM and APC strings are skipped to their `ESC \`, so a BEL
//! inside them is not a bell. Other C0 bytes inside an OSC are kept in the
//! payload, where they make an OSC 7501 value invalid.
//!
//! An OSC payload (the bytes between `ESC ]` and the terminator) longer than
//! [`MAX_OSC_PAYLOAD`] is dropped whole, and the scanner skips to its
//! terminator without buffering it. The carried state is one mode and at most
//! [`MAX_OSC_PAYLOAD`] bytes.
//!
//! A holder of a terminal writes its records as the same sequences
//! ([`StatusRecords::encode`]), and whoever reads its picture of the session
//! takes them over ([`StatusRecords::replace`]).
//!
//! A terminal that reads reports says so: it answers the query
//! `OSC 7501 ; ? ST` with [`QUERY_ANSWER`]. [`StatusRecords`] keeps what one
//! pane's program reported, its root record and its children, and gives the
//! changes of what they show in order.
//!
//! OSC 7501 follows the Program Status Protocol, revision 0.4: a report is
//! `OSC 7501 ; key=value : key=value ... ST`. [`parse_osc`] keeps only what
//! the status machine and Explain status use: the state, the kind of
//! `blocked`, `app` and `id`. The free text in `title` and `msg` is checked
//! and discarded, except the display text of a blocked, named root record for the input list.

use std::fmt::Write as _;

use data_encoding::{BASE64, BASE64_NOPAD};
use memchr::{memchr, memchr2};

use crate::agent_status::{Evidence, HostTime, InputKind, Stamp};

/// Longest OSC payload read, in bytes. OSC 7501 revision 0.4 bounds the whole
/// sequence at 4096 bytes. With the 2-byte `ESC ]` and the 2-byte `ESC \`
/// that leaves 4092 for the payload. A BEL ends the sequence in 1 byte, and
/// the same payload cap keeps it within the bound.
pub const MAX_OSC_PAYLOAD: usize = 4096 - 4;

/// Longest OSC 7501 key, in bytes.
const MAX_KEY: usize = 16;
/// Longest `id`, its segment count and its segment length, in bytes.
const MAX_ID: usize = 128;
const MAX_ID_SEGMENTS: usize = 8;
const MAX_ID_SEGMENT: usize = 32;
/// Longest `app`, in bytes.
const MAX_APP: usize = 32;
/// Longest `msg` and `title`, encoded and decoded, in bytes.
const MAX_MSG: (usize, usize) = (2732, 2048);
const MAX_TITLE: (usize, usize) = (256, 192);

/// What a terminal that reads OSC 7501 answers to the query. One constant:
/// nothing from the program goes into it.
pub const QUERY_ANSWER: &[u8] =
    b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";

/// The most children of one pane that wait for the user at once; a further
/// one is not counted.
pub const MAX_WAITING: usize = 16;

/// The most changes that wait to be read, per pane.
pub const MAX_CHANGES: usize = 8;

const BEL: u8 = 0x07;
const ESC: u8 = 0x1b;
const CAN: u8 = 0x18;
const SUB: u8 = 0x1a;

/// An OSC 7501 state. `kind` exists only with `blocked`, as the protocol
/// says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatusState {
    Idle,
    Working,
    /// `blocked`, with `kind` `permission`, `question` or `auth` when sent.
    Blocked(Option<InputKind>),
    Done,
    Error,
    /// Not a state: the program withdraws its record.
    Clear,
}

/// Display text and optional single-key answers supplied by the status source.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AgentQuestion {
    pub text: String,
    pub keys: Vec<(char, String)>,
}

/// A parsed OSC 7501 report.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StatusReport {
    pub state: StatusState,
    /// Display text explicitly supplied by a blocked, named root record.
    pub question: Option<AgentQuestion>,
    /// The program's name, 1 to 32 letters, digits or `_ . + -`; `None` when
    /// absent or outside that set.
    pub app: Option<String>,
    /// The record's path, `/`-separated; `None` is the root record. An empty
    /// `id` is the root record too.
    pub id: Option<String>,
}

/// One change of what a pane's [`StatusRecords`] show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusChange {
    /// The state shown from `at` on, as a report of the root record. Its
    /// `app` is the records' program.
    Report { report: StatusReport, at: HostTime },
    /// Changes before the next one were dropped.
    Gap,
    /// The program said `working` while the records showed it already.
    StillWorking { at: HostTime },
}

/// A root record's state and the question it asks.
type Root = (StatusState, Option<AgentQuestion>);

/// A child that waits, with the number of its last report.
#[derive(Debug, Clone)]
struct Child {
    id: String,
    kind: Option<InputKind>,
    number: u64,
}

/// When it last reported says nothing of which child it is.
impl PartialEq for Child {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.kind == other.kind
    }
}

/// The OSC 7501 records of one pane: the root record and at most
/// [`MAX_WAITING`] waiting children of one program (`app`).
///
/// A `working` said again is no change either; it is given once, as
/// [`StatusChange::StillWorking`], when no change waits, since it answers a
/// question a hook may still hold (#1181).
///
/// A child counts only while it is `blocked`, and then it shows over the
/// root's state; when the last one leaves, the root's own state shows again,
/// a `done` or `error` already given as plain `idle`, so it is not a second
/// result. A root `clear` also drops the children. The same root state, kind
/// and question again is no change.
///
/// At most [`MAX_CHANGES`] changes wait for [`Self::drain`]. When more come,
/// the first eight in order stay, because they say how the burst began, such
/// as the `working` that starts a turn or the prompt that asked first. Of the
/// rest only the latest is kept, so the reader ends at what the records show,
/// and the drain marks the loss between them with [`StatusChange::Gap`].
#[derive(Debug, Default, Clone)]
pub struct StatusRecords {
    app: Option<String>,
    /// The program known to run in the pane: another's reports are dropped.
    expected: Option<String>,
    root: Option<Root>,
    /// The root's `done` or `error` was already given.
    ended: bool,
    /// Waiting children in the order they started to wait.
    waiting: Vec<Child>,
    /// Reports taken, which numbers them. It outlives a reset.
    taken: u64,
    /// The number of the root's last report.
    root_number: u64,
    /// The state of the last change.
    shown: Option<StatusState>,
    /// When the last change was made.
    last_at: Option<HostTime>,
    /// When `working` was last said again, with no change waiting.
    again: Option<HostTime>,
    /// A report was taken at some time.
    seen: bool,
    changes: Vec<(StatusReport, HostTime, u64)>,
    /// The latest change past [`MAX_CHANGES`].
    latest: Option<(StatusReport, HostTime, u64)>,
}

impl StatusRecords {
    /// The program the records are of.
    pub fn app(&self) -> Option<&str> {
        self.app.as_deref()
    }

    /// The state the records show: a waiting child's `blocked`, else the
    /// root's state; `None` with no record.
    pub fn effective(&self) -> Option<StatusState> {
        match self.waiting.first() {
            Some(child) => Some(StatusState::Blocked(child.kind)),
            None => self.root.as_ref().map(|&(state, _)| state),
        }
    }

    /// Takes one report. Returns whether a change now waits that did not
    /// before. A report that names no program counts only as a `clear`.
    /// O([`MAX_WAITING`]).
    pub fn apply(&mut self, report: StatusReport, at: HostTime) -> bool {
        let StatusReport {
            state,
            question,
            app,
            id,
        } = report;
        let blocked = matches!(state, StatusState::Blocked(_));
        match app {
            Some(app) => {
                if self.expected.as_ref().is_some_and(|known| *known != app) {
                    return false;
                }
                if self.app.as_ref() != Some(&app) {
                    if state == StatusState::Clear || (id.is_some() && !blocked) {
                        return false;
                    }
                    self.forget();
                    self.app = Some(app);
                }
            }
            None if state == StatusState::Clear => {}
            None => return false,
        }
        self.seen = true;
        self.taken += 1;
        if let Some(id) = id {
            let had = !self.waiting.is_empty();
            let place = self.waiting.iter().position(|one| one.id == id);
            let number = self.taken;
            match (state, place) {
                (StatusState::Blocked(kind), Some(place)) => {
                    let child = &mut self.waiting[place];
                    (child.kind, child.number) = (kind, number);
                }
                (StatusState::Blocked(kind), None) if self.waiting.len() < MAX_WAITING => {
                    self.waiting.push(Child { id, kind, number });
                }
                (_, Some(place)) => {
                    self.waiting.remove(place);
                }
                (_, None) => {}
            }
            return match self.waiting.first() {
                Some(child) => {
                    let state = StatusState::Blocked(child.kind);
                    self.shown != Some(state) && self.change(state, None, at)
                }
                None if had => self.show_root(at),
                None => false,
            };
        }
        if state == StatusState::Clear {
            self.root = None;
            self.ended = false;
            self.waiting.clear();
            return self.change(state, None, at);
        }
        let root = Some((state, question));
        self.root_number = self.taken;
        if self.root == root {
            if state == StatusState::Working && self.waiting.is_empty() && self.changes.is_empty() {
                self.again = Some(at);
            }
            return false;
        }
        self.root = root;
        self.ended = false;
        self.waiting.is_empty() && self.show_root(at)
    }

    fn show_root(&mut self, at: HostTime) -> bool {
        let Some((state, question)) = self.root.clone() else {
            return self.change(StatusState::Clear, None, at);
        };
        if matches!(state, StatusState::Done | StatusState::Error)
            && std::mem::replace(&mut self.ended, true)
        {
            return self.change(StatusState::Idle, None, at);
        }
        self.change(state, question, at)
    }

    fn change(
        &mut self,
        state: StatusState,
        question: Option<AgentQuestion>,
        at: HostTime,
    ) -> bool {
        self.shown = Some(state);
        self.last_at = Some(at);
        self.again = None;
        let report = StatusReport {
            state,
            question,
            app: self.app.clone(),
            id: None,
        };
        let last = self.latest.as_ref().or_else(|| self.changes.last());
        // Only a `clear` of no record can repeat the change that waits.
        if last.is_some_and(|(last, ..)| *last == report) {
            return false;
        }
        if self.changes.len() < MAX_CHANGES {
            self.changes.push((report, at, self.taken));
        } else {
            self.latest = Some((report, at, self.taken));
        }
        true
    }

    /// The changes that wait, oldest first.
    pub fn drain(&mut self) -> Vec<StatusChange> {
        let report = |(report, at, _)| StatusChange::Report { report, at };
        let mut out: Vec<_> = self.changes.drain(..).map(report).collect();
        if let Some(latest) = self.latest.take() {
            out.extend([StatusChange::Gap, report(latest)]);
        }
        if let Some(at) = self.again.take() {
            out.push(StatusChange::StillWorking { at });
        }
        out
    }

    /// What shows now: the state, and the question of a root that shows.
    fn view(&self) -> (Option<StatusState>, Option<AgentQuestion>) {
        let question = self
            .root
            .as_ref()
            .filter(|_| self.waiting.is_empty())
            .and_then(|(_, question)| question.clone());
        (self.effective(), question)
    }

    /// Replaces the records with those a holder painted. One change waits
    /// when what shows differs, so a `clear` that came meanwhile stays, and a
    /// `done` or `error` already given is not given again. Returns whether a
    /// change now waits that did not before.
    pub fn replace(&mut self, painted: Self, at: HostTime) -> bool {
        if let (Some(known), Some(app)) = (&self.expected, &painted.app)
            && known != app
        {
            return false;
        }
        let before = self.view();
        self.ended = self.ended && self.root == painted.root;
        self.seen |= painted.seen;
        if painted.app.is_some() {
            self.app = painted.app;
        }
        // What a picture shows is as of now.
        self.taken += 1;
        self.root_number = self.taken;
        self.root = painted.root;
        self.waiting = painted.waiting;
        for child in &mut self.waiting {
            child.number = self.taken;
        }
        if self.view() == before {
            return false;
        }
        self.show(at)
    }

    /// A change to what the records show now.
    fn show(&mut self, at: HostTime) -> bool {
        match self.waiting.first() {
            Some(child) => self.change(StatusState::Blocked(child.kind), None, at),
            None => self.show_root(at),
        }
    }

    /// The number of the last report taken. Never goes back.
    pub const fn mark(&self) -> u64 {
        self.taken
    }

    /// Drops what came with the reports up to `mark`: a read that found
    /// nothing in front was issued after them, so their program is gone.
    /// What came later stays, and waits again if the run that ended had it.
    /// The program is expected no more. O([`MAX_WAITING`] + [`MAX_CHANGES`]).
    pub fn forget_until(&mut self, mark: u64) {
        if self.root_number <= mark {
            self.root = None;
            self.ended = false;
        }
        self.waiting.retain(|child| child.number > mark);
        if self.root.is_none() && self.waiting.is_empty() {
            return self.reset();
        }
        self.expected = None;
        self.changes.retain(|&(.., number)| number > mark);
        self.latest = self.latest.take().filter(|&(.., number)| number > mark);
        if self.changes.is_empty()
            && self.latest.is_none()
            && let Some(at) = self.last_at
        {
            (self.shown, self.ended) = (None, false);
            self.show(at);
        }
    }

    /// The records as OSC 7501 text that [`OscScanner`] reads back: a root
    /// `clear`, which tells the reader to take these in place of its own, then
    /// the waiting children in order and the root. Empty while no report ever
    /// came. At most [`MAX_WAITING`] and two sequences.
    pub fn encode(&self) -> String {
        if !self.seen {
            return String::new();
        }
        let mut out = String::from("\x1b]7501;state=clear\x1b\\");
        let Some(app) = &self.app else {
            return out;
        };
        for Child { id, kind, .. } in &self.waiting {
            let state = state_pairs(StatusState::Blocked(*kind));
            let _ = write!(out, "\x1b]7501;{state}:app={app}:id={id}\x1b\\");
        }
        if let Some((state, question)) = &self.root {
            let _ = write!(out, "\x1b]7501;{}:app={app}", state_pairs(*state));
            if let Some(question) = question {
                question_pairs(&mut out, question);
            }
            out.push_str("\x1b\\");
        }
        out
    }

    /// The program the pane is known to run: records of another one go, and
    /// its later reports are dropped. Changes that wait stay.
    pub fn expect(&mut self, app: &str) {
        if self.app.as_deref() != Some(app) {
            self.forget();
            self.app = Some(app.to_owned());
        }
        self.expected = Some(app.to_owned());
    }

    fn forget(&mut self) {
        self.root = None;
        self.ended = false;
        self.waiting.clear();
        self.shown = None;
        self.again = None;
    }

    /// The reports go: the records, the changes that wait and the program.
    pub fn reset(&mut self) {
        *self = Self {
            taken: self.taken,
            ..Self::default()
        };
    }
}

/// `state=` and, when blocked, `kind=`.
fn state_pairs(state: StatusState) -> &'static str {
    match state {
        StatusState::Idle => "state=idle",
        StatusState::Working => "state=working",
        StatusState::Blocked(None) => "state=blocked",
        StatusState::Blocked(Some(InputKind::Permission)) => "state=blocked:kind=permission",
        StatusState::Blocked(Some(InputKind::Question)) => "state=blocked:kind=question",
        StatusState::Blocked(Some(InputKind::SignIn)) => "state=blocked:kind=auth",
        StatusState::Done => "state=done",
        StatusState::Error => "state=error",
        StatusState::Clear => "state=clear",
    }
}

/// `msg=` and the answer keys, in base64 without padding, so the sequence is
/// no longer than the one they were read from.
fn question_pairs(out: &mut String, question: &AgentQuestion) {
    let _ = write!(
        out,
        ":msg={}",
        BASE64_NOPAD.encode(question.text.as_bytes())
    );
    for (index, (key, label)) in question.keys.iter().enumerate() {
        out.push_str(if index == 0 { ":tauminuskeys=" } else { "," });
        let _ = write!(out, "{key}.{}", BASE64_NOPAD.encode(label.as_bytes()));
    }
}

/// Which notification sequence an agent wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Notifier {
    /// `OSC 9 ; text`.
    Osc9,
    /// `OSC 777 ; notify ; title ; body`.
    Osc777,
}

/// What the scanner found in the output.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum OscSignal {
    /// `OSC 7501 ; ?`: the program asks whether the terminal reads reports.
    StatusQuery,
    Status(StatusReport),
    /// A desktop notification. Its text is not kept.
    Notification(Notifier),
    /// A BEL outside any string sequence.
    Bell,
}

impl OscSignal {
    /// The evidence this signal is: an OSC 7501 report of the root record,
    /// or weak evidence of Needs input for a notification or a bell.
    ///
    /// A report with an `id` is about a child record, such as a worker the
    /// agent started, and is not evidence of the agent's own status: a child
    /// `done` does not end the agent's turn and a child `clear` does not
    /// withdraw its status. Revision 0.4 lets root and child records exist
    /// side by side and says nothing of how a child bears on the root, so
    /// child reports give no evidence until an ADR decides what they show.
    pub const fn evidence(&self, stamp: Stamp) -> Option<Evidence> {
        match self {
            Self::Status(report) if report.id.is_none() => {
                Some(Evidence::Osc7501(stamp, report.state))
            }
            Self::Status(_) | Self::StatusQuery => None,
            Self::Notification(_) | Self::Bell => Some(Evidence::Weak(stamp)),
        }
    }
}

/// Where the scanner stands between bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Text and controls.
    Ground,
    /// After ESC.
    Escape,
    /// Inside an OSC, buffering its payload.
    Osc,
    /// After ESC inside an OSC.
    OscEscape,
    /// Inside a string not read: an OSC over the cap (`bel_ends`), or a DCS,
    /// SOS, PM or APC string, which only ST ends.
    Skip { bel_ends: bool },
    /// After ESC inside a skipped string.
    SkipEscape,
}

/// Finds OSC 7501, OSC 9, OSC 777 and BEL in terminal output, across chunk
/// boundaries.
///
/// [`OscScanner::feed`] reads each byte once: O(n) time for a chunk of n
/// bytes, with `memchr` to find ESC or BEL in plain text. A finished OSC is
/// parsed once more, so each byte is touched at most twice. Memory between
/// chunks is bounded by [`MAX_OSC_PAYLOAD`].
#[derive(Debug, Clone)]
pub struct OscScanner {
    mode: Mode,
    payload: Vec<u8>,
}

impl Default for OscScanner {
    fn default() -> Self {
        Self::new()
    }
}

impl OscScanner {
    pub const fn new() -> Self {
        Self {
            mode: Mode::Ground,
            payload: Vec::new(),
        }
    }

    /// The signals that end in `chunk`, in output order. Consecutive bells
    /// with nothing found between them in this chunk count once.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<OscSignal> {
        let mut out = Vec::new();
        self.scan(chunk, &mut out);
        out.into_iter().map(|(_, signal)| signal).collect()
    }

    /// As [`Self::feed`], each signal with the offset in `chunk` just past
    /// the byte that ended it, appended to `out`: for a caller merging it
    /// with other scanners' findings in output order.
    pub fn scan(&mut self, chunk: &[u8], out: &mut Vec<(usize, OscSignal)>) {
        let first = out.len();
        let mut at = 0;
        while at < chunk.len() {
            match self.mode {
                Mode::Ground => {
                    let Some(found) = memchr2(ESC, BEL, &chunk[at..]) else {
                        break;
                    };
                    at += found;
                    at += 1;
                    if chunk[at - 1] == BEL {
                        bell(out, first, at);
                    } else {
                        self.mode = Mode::Escape;
                    }
                }
                Mode::Escape => {
                    let byte = chunk[at];
                    at += 1;
                    self.mode = match byte {
                        b']' => {
                            self.payload.clear();
                            // Allocated once, at the cap, so it never grows
                            // past it.
                            self.payload.reserve_exact(MAX_OSC_PAYLOAD);
                            Mode::Osc
                        }
                        b'P' | b'X' | b'^' | b'_' => Mode::Skip { bel_ends: false },
                        CAN | SUB => Mode::Ground,
                        BEL => {
                            // A C0 control inside an escape runs and the
                            // escape goes on.
                            bell(out, first, at);
                            Mode::Escape
                        }
                        0x00..=0x1f => Mode::Escape,
                        _ => Mode::Ground,
                    };
                }
                Mode::Osc | Mode::Skip { .. } => {
                    let rest = &chunk[at..];
                    let stop = rest
                        .iter()
                        .position(|&byte| matches!(byte, BEL | ESC | CAN | SUB));
                    let run = &rest[..stop.unwrap_or(rest.len())];
                    if self.mode == Mode::Osc {
                        if self.payload.len() + run.len() > MAX_OSC_PAYLOAD {
                            self.payload.clear();
                            self.mode = Mode::Skip { bel_ends: true };
                        } else {
                            self.payload.extend_from_slice(run);
                        }
                    }
                    at += run.len();
                    if stop.is_none() {
                        break;
                    }
                    let byte = chunk[at];
                    at += 1;
                    self.mode = match (self.mode, byte) {
                        (Mode::Osc, BEL) => {
                            self.dispatch(out, at);
                            Mode::Ground
                        }
                        (Mode::Osc, ESC) => Mode::OscEscape,
                        (Mode::Skip { bel_ends: true }, BEL) => Mode::Ground,
                        (mode @ Mode::Skip { bel_ends: false }, BEL) => mode,
                        (_, ESC) => Mode::SkipEscape,
                        _ => {
                            self.payload.clear();
                            Mode::Ground
                        }
                    };
                }
                Mode::OscEscape | Mode::SkipEscape => {
                    if chunk[at] == b'\\' {
                        at += 1;
                        if self.mode == Mode::OscEscape {
                            self.dispatch(out, at);
                        }
                        self.mode = Mode::Ground;
                    } else {
                        // The ESC abandons the string and starts a new escape
                        // sequence; this byte is read again in it.
                        self.payload.clear();
                        self.mode = Mode::Escape;
                    }
                }
            }
        }
    }

    fn dispatch(&mut self, out: &mut Vec<(usize, OscSignal)>, end: usize) {
        if let Some(signal) = parse_osc(&self.payload) {
            out.push((end, signal));
        }
        self.payload.clear();
    }
}

/// A bell, unless the last signal of this chunk (from `first` on) was one.
fn bell(out: &mut Vec<(usize, OscSignal)>, first: usize, end: usize) {
    let after_bell = out.len() > first && out.last().is_some_and(|(_, s)| *s == OscSignal::Bell);
    if !after_bell {
        out.push((end, OscSignal::Bell));
    }
}

/// Parses one OSC payload: the bytes between `ESC ]` and the terminator.
/// Returns `None` for any OSC that is not the OSC 7501 query, a well-formed
/// OSC 7501 report, an OSC 9 notification or an OSC 777 `notify`. The command number must match
/// exactly (`7501`, `9`, `777`). O(n) in the payload.
pub fn parse_osc(payload: &[u8]) -> Option<OscSignal> {
    if payload.len() > MAX_OSC_PAYLOAD {
        return None;
    }
    let split = memchr(b';', payload)?;
    let (code, rest) = (&payload[..split], &payload[split + 1..]);
    match code {
        b"7501" if rest == b"?" => Some(OscSignal::StatusQuery),
        b"7501" => parse_status(rest).map(OscSignal::Status),
        b"9" if !is_conemu(rest) => Some(OscSignal::Notification(Notifier::Osc9)),
        b"777" if rest.split(|&byte| byte == b';').next() == Some(b"notify") => {
            Some(OscSignal::Notification(Notifier::Osc777))
        }
        _ => None,
    }
}

/// `ConEmu`'s OSC 9 commands (`9;4;1;50` is progress, `9;9;path` the working
/// folder) start with a number and a `;` or end there. They are not
/// notifications, and neither is a notification whose whole text is a number.
fn is_conemu(rest: &[u8]) -> bool {
    let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
    digits > 0 && matches!(rest.get(digits), None | Some(b';'))
}

/// Parses the pairs of an OSC 7501 report, after `7501;`.
///
/// Follows the protocol: pairs are separated by `:`; a key is lower-case
/// letters; a value is letters, digits and `_ . , + / = -`; whitespace around
/// either is removed; a malformed pair is skipped; an unknown key is ignored;
/// the last of a repeated key wins; a report with no known `state` is
/// ignored; `kind` outside `blocked` or with an unknown value is none. A key
/// over 16 bytes, an `id` over its bounds or with a byte outside the value
/// set, and a `title` or `msg` over its bounds, not base64 of UTF-8, or
/// holding a control character discard the whole report. A query (`?`) is
/// not a report. O(n).
fn parse_status(rest: &[u8]) -> Option<StatusReport> {
    if rest.first() == Some(&b'?') {
        return None;
    }
    let mut state: Option<&[u8]> = None;
    let mut kind: Option<&[u8]> = None;
    let mut app: Option<&[u8]> = None;
    let mut id: Option<&[u8]> = None;
    let mut title = None;
    let mut message = None;
    let mut keys = None;
    for pair in rest.split(|&byte| byte == b':') {
        let Some(eq) = memchr(b'=', pair) else {
            continue;
        };
        let key = pair[..eq].trim_ascii();
        let value = pair[eq + 1..].trim_ascii();
        if key.len() > MAX_KEY {
            return None;
        }
        if key.is_empty() || !key.iter().all(u8::is_ascii_lowercase) {
            continue;
        }
        let legal = value.iter().all(|&byte| is_value_byte(byte));
        match key {
            b"tauminuskeys" => keys = Some(value),
            b"id" => {
                if !legal || !is_id(value) {
                    return None;
                }
                id = Some(value);
            }
            b"msg" | b"title" => {
                let bounds = if key == b"msg" { MAX_MSG } else { MAX_TITLE };
                let text = decode_text(value, bounds)?;
                let text = (!text.trim().is_empty()).then_some(text);
                if key == b"msg" {
                    message = text;
                } else {
                    title = text;
                }
            }
            _ if !legal || value.is_empty() => {}
            b"state" => state = Some(value),
            b"kind" => kind = Some(value),
            b"app" => app = Some(value),
            _ => {}
        }
    }
    let state = match state? {
        b"idle" => StatusState::Idle,
        b"working" => StatusState::Working,
        b"blocked" => StatusState::Blocked(kind.and_then(input_kind)),
        b"done" => StatusState::Done,
        b"error" => StatusState::Error,
        b"clear" => StatusState::Clear,
        _ => return None,
    };
    let text = |value: &[u8]| String::from_utf8_lossy(value).into_owned();
    let app = app.filter(|app| is_app(app)).map(text);
    let id = id.filter(|id| !id.is_empty()).map(text);
    let question = if app.is_some() && id.is_none() && matches!(state, StatusState::Blocked(_)) {
        message.or(title).map(|text| AgentQuestion {
            text,
            keys: if state == StatusState::Blocked(Some(InputKind::Question)) {
                keys.and_then(answer_keys).unwrap_or_default()
            } else {
                Vec::new()
            },
        })
    } else {
        None
    };
    Some(StatusReport {
        state,
        question,
        app,
        id,
    })
}

/// Optional Tauminus extension: up to nine distinct, explicitly supplied ASCII
/// hotkeys paired with base64 display labels. A malformed list offers no keys.
fn answer_keys(value: &[u8]) -> Option<Vec<(char, String)>> {
    let mut keys = Vec::new();
    for choice in value.split(|&b| b == b',') {
        let [key, b'.', label @ ..] = choice else {
            return None;
        };
        let key = char::from(*key);
        if keys.len() == 9 || !key.is_ascii_alphanumeric() || keys.iter().any(|(k, _)| *k == key) {
            return None;
        }
        let label = decode_text(label, MAX_TITLE)?;
        if label.trim().is_empty() || label.chars().any(is_format) {
            return None;
        }
        keys.push((key, label));
    }
    Some(keys)
}

/// Unicode's format characters (general category `Cf`), which can hide or
/// reorder a label. Spelled out so that the holder, which reads reports, does
/// not link a regex engine for them.
const fn is_format(ch: char) -> bool {
    matches!(
        ch,
        '\u{ad}'
            | '\u{600}'..='\u{605}'
            | '\u{61c}'
            | '\u{6dd}'
            | '\u{70f}'
            | '\u{890}'..='\u{891}'
            | '\u{8e2}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    )
}

fn input_kind(value: &[u8]) -> Option<InputKind> {
    match value {
        b"permission" => Some(InputKind::Permission),
        b"question" => Some(InputKind::Question),
        b"auth" => Some(InputKind::SignIn),
        _ => None,
    }
}

const fn is_value_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b',' | b'+' | b'/' | b'=' | b'-')
}

fn is_app(value: &[u8]) -> bool {
    value.len() <= MAX_APP
        && value
            .iter()
            .all(|&byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'+' | b'-'))
}

/// An `id` within its bounds. Empty is the root record.
fn is_id(value: &[u8]) -> bool {
    value.len() <= MAX_ID
        && value.split(|&byte| byte == b'/').count() <= MAX_ID_SEGMENTS
        && value
            .split(|&byte| byte == b'/')
            .all(|segment| segment.len() <= MAX_ID_SEGMENT)
}

/// A `title` or `msg`: base64 with optional padding, within `(encoded,
/// decoded)` bytes, decoding to UTF-8 with no control character.
fn decode_text(value: &[u8], (encoded, decoded): (usize, usize)) -> Option<String> {
    if value.len() > encoded {
        return None;
    }
    let engine = if value.ends_with(b"=") {
        &BASE64
    } else {
        &BASE64_NOPAD
    };
    let bytes = engine.decode(value).ok()?;
    if bytes.len() > decoded {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    (!text.chars().any(char::is_control)).then_some(text)
}

#[cfg(test)]
mod tests;
