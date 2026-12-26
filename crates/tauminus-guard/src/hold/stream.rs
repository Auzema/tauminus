// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The output of one session and what each client is sent of it. No I/O:
//! the loop asks a [`View`] for its next frame when its socket has room.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauminus_domain::TerminalSize;
use tauminus_domain::hold::{Frame, MAX_CHUNK, MIN_WINDOW, Profile, RING, Resume, WINDOW};
use tauminus_domain::osc_status::MAX_OSC_PAYLOAD;

use super::carry::Parts;
use super::model::{Model, ModelState, Saved};
use super::pace::Pace;
use super::ring::{Next, Position, Ring, RingState};

/// The most read from the program at once.
pub(super) const READ: usize = 64 * 1024;
/// The most the model reads before the loop looks at its clients again.
const SLICE: usize = 4 * 1024;
/// How long a client may leave the program waiting without showing more.
pub(super) const STALL: Duration = Duration::from_secs(2);
// A client that takes its whole window never falls out of the ring while the
// program waits for it.
const _: () = assert!(RING >= WINDOW as usize + 2 * READ);

/// The program's output, and the screen it makes.
#[derive(Debug)]
pub(super) struct Output {
    ring: Ring,
    model: Model,
    /// What the model has read.
    read: Position,
    size: TerminalSize,
    /// Output up to here went into a model that failed, so nothing before it
    /// is on the new one's screen.
    broken: Option<u64>,
    history: usize,
}

/// The numbers of an [`Output`], for the holder's next release. Fields are
/// only ever added.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct OutputState {
    ring: RingState,
    size: (u16, u16),
    broken: Option<u64>,
    /// `None` when the screen could not be painted.
    model: Option<ModelState>,
    /// The program's status records, as text. A release before 1181 has none.
    #[serde(default)]
    status: String,
}

impl Output {
    /// Puts the bytes of this in `parts`. The model must have read all.
    pub(super) fn save(&self, parts: &mut Parts) -> Option<OutputState> {
        if self.read != self.ring.tail() {
            return None;
        }
        let (ring, bytes) = self.ring.save();
        parts.put("ring", bytes);
        parts.put("profile", self.model.profile().encode());
        // A fault in what paints the screen must not end the program.
        let paint = || self.model.save(self.ring.start());
        let saved = catch_unwind(AssertUnwindSafe(paint)).ok().flatten();
        let model = saved.map(|saved| {
            parts.put("text", saved.text);
            parts.put("lines", saved.lines);
            parts.put("paint", saved.paint);
            saved.state
        });
        Some(OutputState {
            ring,
            size: (self.size.cols(), self.size.rows()),
            broken: self.broken,
            model,
            status: self.model.records(),
        })
    }

    /// `None` when the parts do not belong together.
    pub(super) fn load(state: OutputState, parts: &mut Parts, history: usize) -> Option<Self> {
        let ring = Ring::load(&state.ring, parts.take("ring")?, RING)?;
        let size = TerminalSize::new(state.size.0, state.size.1).ok()?;
        let profile = Profile::decode(&parts.take("profile")?).ok()?;
        let (mut model, broken) =
            if let Some(state) = state.model.map(|model| (model, state.broken)) {
                let saved = Saved {
                    state: state.0,
                    text: parts.take("text")?,
                    lines: parts.take("lines")?,
                    paint: parts.take("paint")?,
                };
                let model = Model::load(saved, size, profile, |from| ring.since(from))?;
                (model, state.1)
            } else {
                let mut model = Model::new(size, profile, history, ring.end());
                // A report the hand-over cut in two ends in what follows.
                let longest = MAX_OSC_PAYLOAD as u64 + 2;
                let from = ring.end().saturating_sub(longest).max(ring.start());
                if let Some(tail) = ring.since(from) {
                    model.hear(&tail);
                }
                (model, Some(ring.end()))
            };
        // In place of what reading the paint and the output again gave.
        if !state.status.is_empty() {
            model.set_records(&state.status);
        }
        Some(Self {
            read: ring.tail(),
            ring,
            model,
            size,
            broken,
            history,
        })
    }

    /// For output that is lost up to `end`, and the screen with it.
    pub(super) fn lost(size: TerminalSize, history: usize, end: u64) -> Self {
        let ring = Ring::from(end, RING, size);
        Self {
            read: ring.tail(),
            ring,
            model: Model::new(size, Profile::default(), history, end),
            size,
            broken: Some(end),
            history,
        }
    }

    pub(super) fn history(&self) -> usize {
        self.history
    }

    pub(super) fn new(size: TerminalSize, profile: Profile, history: usize) -> Self {
        let ring = Ring::new(RING, size);
        Self {
            read: ring.tail(),
            ring,
            model: Model::new(size, profile, history, 0),
            size,
            broken: None,
            history,
        }
    }

    pub(super) fn end(&self) -> u64 {
        self.ring.end()
    }

    pub(super) fn size(&self) -> TerminalSize {
        self.size
    }

    pub(super) fn set_profile(&mut self, profile: Profile) {
        self.model.set_profile(profile);
    }

    pub(super) fn push(&mut self, bytes: &[u8]) {
        self.ring.push(bytes);
    }

    /// Notes a new size. False when it is the size the session has.
    pub(super) fn resize(&mut self, size: TerminalSize) -> bool {
        if size == self.size {
            return false;
        }
        self.size = size;
        self.ring.resize(size);
        true
    }

    /// Whether the model is close enough to take one more resize. The ring
    /// forgets the oldest of too many.
    pub(super) fn can_resize(&self) -> bool {
        self.ring.tail().mark - self.read.mark < 32
    }

    /// Whether a read from the program still leaves the model its bytes.
    pub(super) fn has_room(&self) -> bool {
        self.lag(self.read) + READ <= RING
    }

    fn lag(&self, position: Position) -> usize {
        usize::try_from(self.end().saturating_sub(position.offset)).unwrap_or(usize::MAX)
    }

    /// Lets the model read a little. Returns whether it did, so that whoever
    /// waited for it is looked at once more, and the replies the program is
    /// owed.
    pub(super) fn step(&mut self) -> (bool, String) {
        let next = self.ring.next(self.read, SLICE);
        let model = &mut self.model;
        // A fault in the model must not end the program.
        let worked = catch_unwind(AssertUnwindSafe(|| match &next {
            Next::Bytes(bytes) => model.feed(bytes),
            Next::Resized(size) => model.resize(*size),
            Next::Nothing | Next::Lost => {}
        }));
        match next {
            Next::Bytes(bytes) => self.read.offset += bytes.len() as u64,
            Next::Resized(_) => self.read.mark += 1,
            Next::Nothing => return (false, String::new()),
            // `has_room` keeps the bytes, but a burst of resizes can push out
            // the marks.
            Next::Lost => {
                self.read = self.ring.tail();
                self.replace(self.size);
                return (true, String::new());
            }
        }
        if worked.is_err() {
            let size = self.model.size();
            self.replace(size);
            return (true, String::new());
        }
        (true, self.model.replies())
    }

    /// Starts over with a blank screen at the model's position.
    fn replace(&mut self, size: TerminalSize) {
        let profile = self.model.profile();
        let mut model = Model::new(size, profile, self.history, self.read.offset);
        // A screen that is lost says nothing about the program's status.
        model.keep_records(&mut self.model);
        self.model = model;
        self.broken = Some(self.read.offset);
    }

    /// Whether a client that gets this screen misses nothing the raw output
    /// could still show.
    fn whole(&self) -> bool {
        self.model.sees() && self.broken.is_none_or(|at| at < self.ring.start())
    }

    /// Starts the model over after it failed to paint the screen.
    pub(super) fn renew(&mut self) {
        self.replace(self.size);
    }

    /// Scrollback sent to one client in one go, before it skips to the newest:
    /// all there is, and as much that comes meanwhile.
    fn bulk(&self) -> u64 {
        2 * self.history as u64
    }

    /// The program ended: only its last screen and lines are still needed.
    /// Nothing happens before the model has all of it.
    pub(super) fn retire(&mut self) {
        if self.read.offset == self.end() && self.whole() {
            self.ring.shrink();
        }
    }

    #[cfg(test)]
    pub(super) fn poison(&mut self) {
        self.model.poison();
    }
}

/// Rows on their way to one client.
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each says one thing about the client, in any combination"
)]
struct Rows {
    fresh: bool,
    /// The next row to read.
    next: u64,
    open: bool,
    wrote: bool,
    /// The model's count of clears these rows belong to.
    clears: u64,
    sent: u64,
    /// Read from the model, not yet in a frame.
    bytes: Vec<u8>,
    at: usize,
    skipped: u64,
    done: bool,
}

impl Rows {
    fn new(output: &Output, from: Option<u64>) -> Self {
        Self {
            fresh: from.is_none(),
            next: from.unwrap_or(0),
            open: false,
            wrote: false,
            clears: output.model.clears(),
            sent: 0,
            bytes: output.model.prepare(from.is_none()).into_bytes(),
            at: 0,
            skipped: 0,
            done: false,
        }
    }

    /// The next piece, and whether it is the last.
    fn take(&mut self, output: &Output, max: usize) -> Frame {
        if self.at == self.bytes.len() && !self.done {
            self.at = 0;
            let end = output.model.rows_end();
            if self.next < end && self.sent < output.bulk() {
                let rows = output.model.rows(self.next, self.open, max);
                (self.next, self.open, self.wrote) = (rows.next, rows.open, true);
                self.skipped += rows.skipped;
                self.bytes = rows.bytes;
            } else {
                // Lines left faster than this client takes them.
                self.skipped += end.saturating_sub(self.next);
                self.done = true;
                self.bytes = if self.wrote {
                    output.model.settle(self.open).into_bytes()
                } else {
                    Vec::new()
                };
            }
        }
        let to = self.bytes.len().min(self.at + max);
        let bytes = self.bytes[self.at..to].to_vec();
        self.at = to;
        self.sent += bytes.len() as u64;
        Frame::History {
            last: self.done && self.at == self.bytes.len(),
            skipped: std::mem::take(&mut self.skipped),
            bytes,
        }
    }
}

#[derive(Debug)]
struct Paint {
    restart: bool,
    offset: u64,
    size: TerminalSize,
    bytes: Vec<u8>,
    at: usize,
}

#[derive(Debug)]
enum Step {
    /// Choose how to go on for a client that has shown the output up to
    /// here, and tell it.
    Start(Option<u64>),
    /// The screen is lost: tell the client it gets the raw output.
    Raw,
    Rows(Rows),
    Paint(Paint),
    Live,
}

/// One client's place in the output.
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each says one thing about the client, in any combination"
)]
pub(super) struct View {
    window: u64,
    /// For a client whose link carries other sessions too.
    pace: Option<Pace>,
    screen_first: bool,
    /// The client wants the scrollback and the screen, whatever it has.
    all: bool,
    /// The end of what such a client was sent, up to where its screen starts.
    before: Option<Position>,
    step: Step,
    /// Scrollback that follows a first screen while output goes on.
    later: Option<Rows>,
    /// Whose turn it is when both have something.
    later_next: bool,
    at: Position,
    /// The end of what the client has shown.
    shown: u64,
    /// `HISTORY` and `SNAPSHOT` bytes sent and taken on this connection.
    bulk: (u64, u64),
    /// When the client last showed more, or the program began to wait for it.
    moved: Instant,
    waited: bool,
    stalled: bool,
}

impl View {
    pub(super) fn new(resume: Option<u64>, window: u32, screen_first: bool, now: Instant) -> Self {
        Self {
            window: u64::from(window.clamp(MIN_WINDOW, WINDOW)),
            pace: None,
            screen_first,
            all: false,
            before: None,
            step: Step::Start(resume),
            later: None,
            later_next: false,
            at: Position { offset: 0, mark: 0 },
            shown: 0,
            bulk: (0, 0),
            moved: now,
            waited: false,
            stalled: false,
        }
    }

    /// Keeps little on its way, for a link that carries other sessions too.
    pub(super) fn shared(self) -> Self {
        let pace = Some(Pace::new(self.window));
        Self { pace, ..self }
    }

    /// Sends the scrollback and the screen also to a client that could just
    /// go on, and the output it does not have before the screen. `last` is
    /// what this connection carried before.
    pub(super) fn whole(self, last: Option<&Self>) -> Self {
        let live = last.filter(|last| matches!(last.step, Step::Live));
        Self {
            all: true,
            before: live.map(|last| last.at),
            ..self
        }
    }

    /// Of what was sent before, only scrollback and screens are still
    /// answered.
    fn restart_pace(&mut self) {
        if let Some(pace) = &mut self.pace {
            pace.restart(self.bulk.0 - self.bulk.1);
        }
    }

    /// Chooses the shortest way for a client that has shown the output up to
    /// `resume`, and takes the first step.
    fn start(&mut self, output: &Output, resume: Option<u64>) -> Resume {
        self.later = None;
        let all = std::mem::take(&mut self.all) && output.whole();
        self.before = self
            .before
            .or_else(|| output.ring.near(resume?))
            .filter(|_| all);
        if all {
            // It may have to start over, and still wants it then.
            self.all = true;
        } else if let Some(position) = resume.and_then(|offset| output.ring.at(offset)) {
            self.at = position;
            self.shown = position.offset;
            self.step = Step::Live;
            self.restart_pace();
            return Resume::Exact;
        }
        if !output.whole() {
            return self.raw(output);
        }
        if let Some(missed) = resume
            .filter(|_| !all)
            .and_then(|offset| output.model.missed(offset))
        {
            self.step = Step::Rows(Rows::new(output, Some(missed)));
            return Resume::CatchUp;
        }
        let rows = Rows::new(output, None);
        if self.screen_first {
            self.later = Some(rows);
            self.paint(output, true);
            if matches!(self.step, Step::Raw) {
                return self.raw(output);
            }
        } else {
            self.step = Step::Rows(rows);
        }
        Resume::Fresh
    }

    /// Whether a client that wants everything was sent output that the model
    /// has not read. Scrollback from the model would end before the screen
    /// this client has, without the lines in between.
    fn is_ahead(&self, output: &Output, resume: Option<u64>) -> bool {
        let position = self.before.or_else(|| output.ring.near(resume?));
        let read = output.read;
        output.whole() && position.is_some_and(|at| at.offset > read.offset || at.mark > read.mark)
    }

    fn announced(&self, output: &Output, resume: Resume) -> Sent {
        let size = match resume {
            Resume::Exact | Resume::Raw => output.ring.size_at(self.at),
            Resume::CatchUp | Resume::Fresh => None,
        };
        Sent::Announced(resume, size.unwrap_or(output.size))
    }

    fn raw(&mut self, output: &Output) -> Resume {
        self.at = output.ring.head();
        self.shown = self.at.offset;
        (self.all, self.before) = (false, None);
        self.step = Step::Live;
        self.restart_pace();
        Resume::Raw
    }

    /// The client has shown the output up to `offset`.
    pub(super) fn acknowledge(&mut self, offset: u64, bulk: u64, now: Instant) {
        let offset = offset.min(self.at.offset);
        let bulk = bulk.min(self.bulk.0);
        if offset > self.shown || bulk > self.bulk.1 {
            self.moved = now;
            self.stalled = false;
        }
        let taken = offset.saturating_sub(self.shown) + bulk.saturating_sub(self.bulk.1);
        self.shown = self.shown.max(offset);
        self.bulk.1 = self.bulk.1.max(bulk);
        if let Some(pace) = &mut self.pace {
            pace.taken(taken, now);
        }
    }

    fn room(&self) -> usize {
        let waiting = self.at.offset.saturating_sub(self.shown) + (self.bulk.0 - self.bulk.1);
        let waiting = if matches!(self.step, Step::Live) {
            waiting
        } else {
            // `at` is where the client was, not what it was sent.
            self.bulk.0 - self.bulk.1
        };
        let window = self.pace.as_ref().map_or(self.window, Pace::window);
        usize::try_from(window.saturating_sub(waiting)).unwrap_or(0)
    }

    /// Whether the program must wait for this client, which controls it, and
    /// until when. It waits once a little is unsent: all that waits here is
    /// in front of the echo of a key.
    pub(super) fn holds(&mut self, output: &Output, now: Instant) -> Option<Instant> {
        let behind =
            matches!(self.step, Step::Live) && output.lag(self.at) >= READ && !self.stalled;
        if !behind {
            self.waited = false;
            return None;
        }
        if !self.waited {
            self.waited = true;
            self.moved = now;
        }
        let until = self.moved + STALL;
        if now >= until {
            self.stalled = true;
            self.waited = false;
            return None;
        }
        Some(until)
    }

    /// Whether the client was sent everything.
    pub(super) fn is_done(&self, output: &Output) -> bool {
        matches!(self.step, Step::Live) && self.later.is_none() && self.at == output.ring.tail()
    }

    /// The next frame, or `None` until there is more output or an
    /// acknowledgement. The caller completes an [`Announced`](Sent::Announced).
    pub(super) fn next(&mut self, output: &Output, now: Instant) -> Option<Sent> {
        let sent = self.choose(output);
        if let Some(pace) = &mut self.pace
            && let Some(Sent::Frame(
                Frame::Data { bytes, .. }
                | Frame::History { bytes, .. }
                | Frame::Snapshot { bytes, .. },
            )) = &sent
        {
            pace.sent(bytes.len(), now);
        }
        sent
    }

    fn choose(&mut self, output: &Output) -> Option<Sent> {
        if matches!(self.step, Step::Rows(_) | Step::Paint(_)) && !output.whole() {
            self.step = Step::Raw;
        }
        let most = self.pace.as_ref().map_or(MAX_CHUNK, Pace::frame);
        let room = self.room().min(most).min(MAX_CHUNK);
        match &mut self.step {
            Step::Start(resume) => {
                let resume = *resume;
                if self.all && self.is_ahead(output, resume) {
                    return None;
                }
                let resume = self.start(output, resume);
                Some(self.announced(output, resume))
            }
            Step::Raw => {
                let resume = self.raw(output);
                Some(self.announced(output, resume))
            }
            _ if room == 0 => {
                // With nothing left to send, the window is not what waits.
                if (self.at != output.ring.tail() || !matches!(self.step, Step::Live))
                    && let Some(pace) = &mut self.pace
                {
                    pace.full();
                }
                None
            }
            Step::Rows(rows) => {
                if rows.clears != output.model.clears() {
                    self.step = Step::Start(None);
                    return self.choose(output);
                }
                let frame = rows.take(output, room);
                let fresh = rows.fresh;
                self.count(&frame);
                if matches!(frame, Frame::History { last: true, .. }) {
                    self.paint(output, fresh);
                }
                Some(Sent::Frame(frame))
            }
            Step::Paint(paint) => {
                // The output it did not have yet, up to this screen.
                if let Some(at) = self.before {
                    let left = usize::try_from(paint.offset.saturating_sub(at.offset));
                    let left = left.unwrap_or(usize::MAX);
                    match output.ring.next(at, room.min(left)) {
                        Next::Bytes(bytes) if left > 0 => {
                            let offset = at.offset;
                            let next = offset + bytes.len() as u64;
                            self.before = Some(Position { offset: next, ..at });
                            self.bulk.0 += bytes.len() as u64;
                            return Some(Sent::Frame(Frame::Data { offset, bytes }));
                        }
                        Next::Resized(size) if left > 0 => {
                            self.before = Some(Position {
                                mark: at.mark + 1,
                                ..at
                            });
                            return Some(Sent::Frame(Frame::Resized {
                                offset: at.offset,
                                size,
                            }));
                        }
                        // All of it, or some of it is gone.
                        _ => self.before = None,
                    }
                }
                let to = paint.bytes.len().min(paint.at + room);
                let last = to == paint.bytes.len();
                let frame = Frame::Snapshot {
                    last,
                    restart: paint.restart,
                    offset: paint.offset,
                    size: paint.size,
                    bytes: paint.bytes[paint.at..to].to_vec(),
                };
                paint.at = to;
                if last {
                    self.step = Step::Live;
                    self.all = false;
                }
                self.count(&frame);
                Some(Sent::Frame(frame))
            }
            Step::Live => self.live(output, room),
        }
    }

    fn live(&mut self, output: &Output, room: usize) -> Option<Sent> {
        if self.later_next || self.at == output.ring.tail() {
            self.later_next = false;
            if let Some(sent) = self.scrollback(output, room) {
                return Some(sent);
            }
        }
        match output.ring.next(self.at, room) {
            Next::Nothing => None,
            Next::Bytes(bytes) => {
                let offset = self.at.offset;
                self.at.offset += bytes.len() as u64;
                self.later_next = true;
                Some(Sent::Frame(Frame::Data { offset, bytes }))
            }
            Next::Resized(size) => {
                self.at.mark += 1;
                Some(Sent::Frame(Frame::Resized {
                    offset: self.at.offset,
                    size,
                }))
            }
            Next::Lost => {
                // It has everything it was sent, or will, before what follows.
                // Without the scrollback that was to follow its first screen,
                // it cannot just go on.
                let resume = self.later.is_none().then_some(self.at.offset);
                self.step = Step::Start(resume);
                self.choose(output)
            }
        }
    }

    /// A piece of the scrollback that follows a first screen.
    fn scrollback(&mut self, output: &Output, room: usize) -> Option<Sent> {
        let rows = self.later.as_mut()?;
        if rows.clears != output.model.clears() || !output.whole() {
            self.later = None;
            self.step = Step::Start(None);
            return self.choose(output);
        }
        let frame = rows.take(output, room);
        self.count(&frame);
        if matches!(frame, Frame::History { last: true, .. }) {
            self.later = None;
            self.paint(output, false);
        }
        Some(Sent::Frame(frame))
    }

    fn count(&mut self, frame: &Frame) {
        if let Frame::History { bytes, .. } | Frame::Snapshot { bytes, .. } = frame {
            self.bulk.0 += bytes.len() as u64;
        }
    }

    /// Goes on with the screen, and the output after it. With `restart` and
    /// no scrollback before it, the screen clears the terminal itself.
    fn paint(&mut self, output: &Output, restart: bool) {
        let Some(screen) = output.model.screen(output.ring.start()) else {
            self.later = None;
            self.step = Step::Raw;
            return;
        };
        let mut bytes = Vec::new();
        if self.later.is_some() {
            bytes = output.model.prepare(true).into_bytes();
        }
        bytes.extend_from_slice(screen.bytes.as_bytes());
        self.at = Position {
            offset: screen.offset,
            mark: output.read.mark,
        };
        self.shown = screen.offset;
        self.restart_pace();
        self.step = Step::Paint(Paint {
            restart,
            offset: screen.offset,
            size: screen.size,
            bytes,
            at: 0,
        });
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Sent {
    /// An `ATTACHED` with this resume. For output that follows at once, the
    /// size is the terminal's where it starts.
    Announced(Resume, TerminalSize),
    Frame(Frame),
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::super::history;
    use super::super::testing::{Random, User, blank, size};
    use super::*;

    /// What the app does with the frames it gets.
    struct Client {
        view: View,
        user: User,
        /// What it has shown of the output.
        shown: u64,
        bulk: u64,
        /// Scrollback that came after a first screen, until it is complete.
        later: Option<Vec<u8>>,
        painted: bool,
        /// Scrollback came since the last `ATTACHED`.
        rows: bool,
        /// It has all of the scrollback, so it can go on from here later.
        whole: bool,
        resumes: Vec<Resume>,
        skipped: u64,
        wire: VecDeque<Sent>,
    }

    impl Client {
        fn new(user: User, resume: Option<u64>, screen_first: bool, now: Instant) -> Self {
            Self {
                view: View::new(resume, MIN_WINDOW, screen_first, now),
                user,
                shown: resume.unwrap_or(0),
                bulk: 0,
                later: None,
                painted: false,
                rows: false,
                whole: false,
                resumes: Vec::new(),
                skipped: 0,
                wire: VecDeque::new(),
            }
        }

        fn send(&mut self, output: &Output, now: Instant) -> bool {
            let sent = self.view.next(output, now);
            let some = sent.is_some();
            self.wire.extend(sent);
            some
        }

        fn take(&mut self) {
            let Some(sent) = self.wire.pop_front() else {
                return;
            };
            match sent {
                Sent::Announced(resume, size) => {
                    if matches!(resume, Resume::Exact | Resume::Raw) {
                        self.user.resize(size);
                    }
                    self.resumes.push(resume);
                    self.later = None;
                    self.painted = false;
                    self.rows = false;
                    self.whole = resume == Resume::Exact;
                    if resume == Resume::Raw {
                        self.shown = u64::MAX;
                    }
                }
                Sent::Frame(Frame::History { skipped, bytes, .. }) => {
                    self.skipped += skipped;
                    self.rows = true;
                    self.bulk += bytes.len() as u64;
                    if self.painted {
                        self.later.get_or_insert_default().extend(bytes);
                    } else {
                        self.user.write(&bytes);
                    }
                }
                Sent::Frame(Frame::Snapshot {
                    last,
                    offset,
                    bytes,
                    size,
                    ..
                }) => {
                    self.bulk += bytes.len() as u64;
                    if let Some(later) = &mut self.later {
                        later.extend(bytes);
                        if last {
                            let later = self.later.take().unwrap();
                            self.user.resize(size);
                            self.user.write(&later);
                        }
                    } else {
                        self.user.resize(size);
                        self.user.write(&bytes);
                    }
                    self.painted |= last;
                    self.whole |= last && self.rows;
                    self.shown = offset;
                }
                Sent::Frame(Frame::Data { offset, bytes }) => {
                    if self.shown == u64::MAX {
                        self.shown = offset;
                    }
                    assert_eq!(offset, self.shown, "a hole in the output");
                    self.shown += bytes.len() as u64;
                    self.user.write(&bytes);
                }
                Sent::Frame(Frame::Resized { offset, size }) => {
                    assert_eq!(offset, self.shown);
                    self.user.resize(size);
                }
                Sent::Frame(other) => panic!("{other:?}"),
            }
        }

        fn acknowledge(&mut self, now: Instant) {
            if self.shown != u64::MAX {
                self.view.acknowledge(self.shown, self.bulk, now);
            }
        }

        /// Everything there is, to the end.
        fn settle(&mut self, output: &Output, now: Instant) {
            for _ in 0..100_000 {
                while self.send(output, now) {}
                while !self.wire.is_empty() {
                    self.take();
                }
                self.acknowledge(now);
                if self.view.is_done(output) {
                    return;
                }
            }
            panic!("never done: {:?}", self.view);
        }
    }

    fn output(cols: u16, rows: u16) -> Output {
        Output::new(size(cols, rows), Profile::default(), history::BYTES)
    }

    fn drain(output: &mut Output) {
        while output.step().0 {}
    }

    #[test]
    #[expect(clippy::too_many_lines, reason = "one random session, step by step")]
    fn every_client_ends_up_with_the_same_screen() {
        let now = Instant::now();
        let mut ways = std::collections::BTreeMap::new();
        for seed in 1..=30_u64 {
            let mut random = Random::new(seed);
            let mut output = output(20, 8);
            let mut always = User(blank(20, 8));
            let mut clients: Vec<Client> = Vec::new();
            let mut resized = false;
            for _ in 0..random.below(4000) {
                match random.below(100) {
                    0 if clients.len() < 4 => {
                        clients.push(Client::new(
                            User(blank(20, 8)),
                            None,
                            random.below(2) == 0,
                            now,
                        ));
                    }
                    1 if !clients.is_empty() => {
                        // The connection drops and comes back.
                        let n = random.below(clients.len());
                        let old = clients.remove(n);
                        let shown = old.whole.then_some(old.shown);
                        let skipped = if shown.is_some() { old.skipped } else { 0 };
                        let user = if shown.is_some() {
                            old.user
                        } else {
                            User(blank(20, 8))
                        };
                        let mut client = Client::new(user, shown, random.below(2) == 0, now);
                        client.skipped = skipped;
                        clients.push(client);
                    }
                    2 if seed % 2 == 0 && random.below(8) == 0 && output.can_resize() => {
                        let to = size(
                            u16::try_from(random.below(30) + 2).unwrap(),
                            u16::try_from(random.below(12) + 2).unwrap(),
                        );
                        if output.resize(to) {
                            always.resize(to);
                            resized = true;
                        }
                    }
                    3 if random.below(20) == 0 => {
                        let mut line = random.piece().repeat(3000);
                        line.truncate(line.floor_char_boundary(READ));
                        for _ in 0..random.below(100) {
                            if !output.has_room() {
                                drain(&mut output);
                            }
                            output.push(line.as_bytes());
                            always.write(line.as_bytes());
                        }
                    }
                    4..=40 => {
                        let piece = random.piece();
                        output.push(piece.as_bytes());
                        always.write(piece.as_bytes());
                    }
                    41..=60 => {
                        output.step();
                    }
                    _ if clients.is_empty() => {}
                    n => {
                        let index = random.below(clients.len());
                        let client = &mut clients[index];
                        match n {
                            61..=75 => {
                                client.send(&output, now);
                            }
                            76..=90 => client.take(),
                            _ => client.acknowledge(now),
                        }
                    }
                }
                if !output.has_room() {
                    drain(&mut output);
                }
            }
            drain(&mut output);
            let probe = |t: &avt::Terminal| {
                (
                    t.cursor().col,
                    t.cursor().row,
                    t.screen()
                        .visible_lines()
                        .map(avt::Line::text)
                        .collect::<Vec<_>>(),
                )
            };
            output.model.finish();
            always.0.finish();
            assert_eq!(
                probe(output.model.terminal()),
                probe(always.0.terminal()),
                "seed {seed} the model itself"
            );
            for client in &mut clients {
                client.settle(&output, now);
                for resume in &client.resumes {
                    *ways.entry(format!("{resume:?}")).or_insert(0) += 1;
                }
                let about = format!("seed {seed}, {:?}", client.resumes);
                assert_eq!(client.user.screen(), always.screen(), "{about}");
                if !resized && client.skipped == 0 {
                    assert_eq!(client.user.above(), always.above(), "{about}");
                }
            }
        }
        // Each way was really taken.
        for way in ["Exact", "CatchUp", "Fresh"] {
            assert!(ways.get(way).is_some_and(|&n| n > 0), "{ways:?}");
        }
        assert!(!ways.contains_key("Raw"));
    }

    /// A client that shows its output twice: in a terminal that only ever goes
    /// on, and in one that starts over whenever it asks for everything.
    struct Twice {
        view: View,
        on: User,
        over: User,
        /// The end of what `on` has.
        end: u64,
        /// The same when it asked, without a glyph or a sequence the model
        /// may still wait for the rest of.
        asked: u64,
        shown: u64,
        bulk: u64,
        painting: bool,
        paints: u32,
    }

    impl Twice {
        fn ask(&mut self, now: Instant) {
            let new = View::new(Some(self.end), MIN_WINDOW, false, now);
            self.view = new.whole(Some(&self.view));
            (self.painting, self.bulk) = (true, 0);
            self.asked = self.end.saturating_sub(64);
        }

        fn step(&mut self, output: &Output, now: Instant) -> bool {
            match self.view.next(output, now) {
                None => return false,
                Some(Sent::Announced(Resume::Exact, _)) => {}
                Some(Sent::Announced(resume, _)) => assert_eq!(resume, Resume::Fresh),
                Some(Sent::Frame(Frame::History { bytes, .. })) => {
                    self.bulk += bytes.len() as u64;
                    self.over.write(&bytes);
                }
                Some(Sent::Frame(Frame::Snapshot {
                    last,
                    offset,
                    size,
                    bytes,
                    ..
                })) => {
                    self.bulk += bytes.len() as u64;
                    self.on.resize(size);
                    self.over.resize(size);
                    self.over.write(&bytes);
                    if last {
                        assert!(offset <= self.end, "a hole before the screen");
                        // The app keeps its own screen, which is newer, and
                        // would miss the lines in between.
                        assert!(offset >= self.asked, "a hole after the scrollback");
                        (self.painting, self.shown) = (false, offset);
                        self.paints += 1;
                    }
                }
                Some(Sent::Frame(Frame::Data { offset, bytes })) => {
                    let to = offset + bytes.len() as u64;
                    if to > self.end {
                        let new = usize::try_from(self.end - offset).unwrap();
                        self.on.write(&bytes[new..]);
                        self.end = to;
                    }
                    if self.painting {
                        self.bulk += bytes.len() as u64;
                    } else {
                        self.over.write(&bytes);
                        self.shown = to;
                    }
                }
                Some(Sent::Frame(Frame::Resized { size, .. })) => {
                    self.on.resize(size);
                    if !self.painting {
                        self.over.resize(size);
                    }
                }
                Some(Sent::Frame(other)) => panic!("{other:?}"),
            }
            true
        }

        fn settle(&mut self, output: &Output, now: Instant) {
            loop {
                while self.step(output, now) {}
                if self.view.is_done(output) {
                    return;
                }
                self.view.acknowledge(self.shown, self.bulk, now);
            }
        }
    }

    #[test]
    fn a_client_that_asks_for_everything_misses_no_output() {
        let now = Instant::now();
        let mut paints = 0;
        for seed in 1..=60_u64 {
            let mut random = Random::new(seed);
            let mut output = output(20, 8);
            let mut client = Twice {
                view: View::new(Some(0), MIN_WINDOW, false, now),
                on: User(blank(20, 8)),
                over: User(blank(20, 8)),
                end: 0,
                asked: 0,
                shown: 0,
                bulk: 0,
                painting: false,
                paints: 0,
            };
            let mut always = User(blank(20, 8));
            for _ in 0..2000 {
                match random.below(100) {
                    0..=2 if !client.painting => client.ask(now),
                    3 if seed % 2 == 0 && output.can_resize() => {
                        let cols = u16::try_from(random.below(30) + 2).unwrap();
                        if output.resize(size(cols, 8)) {
                            always.resize(size(cols, 8));
                        }
                    }
                    4..=40 => {
                        let piece = random.piece();
                        output.push(piece.as_bytes());
                        always.write(piece.as_bytes());
                    }
                    41..=70 => {
                        output.step();
                    }
                    71..=95 => {
                        client.step(&output, now);
                    }
                    _ => (client.view).acknowledge(client.shown, client.bulk, now),
                }
                if output.end() - client.end > RING as u64 / 4 {
                    drain(&mut output);
                    client.settle(&output, now);
                }
            }
            drain(&mut output);
            client.settle(&output, now);
            assert_eq!(client.end, output.end(), "seed {seed}");
            if seed % 2 == 1 {
                // After a resize a line that starts above a painted screen
                // breaks elsewhere: the painted one does not join it.
                assert_eq!(client.over.screen(), always.screen(), "seed {seed}");
            }
            assert_eq!(client.on.screen(), always.screen(), "seed {seed}");
            paints += client.paints;
        }
        assert!(paints > 500, "{paints}");
    }

    #[test]
    fn a_client_gets_no_more_than_its_window_until_it_answers() {
        let now = Instant::now();
        let mut output = output(80, 24);
        output.push(&vec![b'a'; 100_000]);
        let mut client = Client::new(User(blank(80, 24)), Some(0), false, now);
        let mut bytes = 0;
        while let Some(sent) = client.view.next(&output, now) {
            if let Sent::Frame(Frame::Data { bytes: data, .. }) = sent {
                bytes += data.len();
            }
        }
        assert_eq!(bytes, MIN_WINDOW as usize);
        client.view.acknowledge(1000, 0, now);
        assert!(matches!(
            client.view.next(&output, now),
            Some(Sent::Frame(Frame::Data { offset: 16_384, bytes })) if bytes.len() == 1000
        ));
        // Nonsense from a client changes nothing it was not sent.
        client.view.acknowledge(u64::MAX, u64::MAX, now);
        assert_eq!(client.view.shown, 17_384);
    }

    #[test]
    fn the_program_waits_for_a_reader_that_moves_and_two_seconds_for_one_that_does_not() {
        let start = Instant::now();
        let mut output = output(80, 24);
        let mut view = View::new(Some(0), WINDOW, false, start);
        assert_eq!(
            view.next(&output, start),
            Some(Sent::Announced(Resume::Exact, size(80, 24)))
        );
        assert_eq!(view.holds(&output, start), None);
        while view.holds(&output, start).is_none() {
            drain(&mut output);
            assert!(output.has_room());
            output.push(&vec![b'x'; READ]);
        }
        // Nothing it still needs has left the ring.
        assert_eq!(output.ring.start(), 0);
        let later = start + Duration::from_millis(1900);
        assert_eq!(view.holds(&output, later), Some(start + STALL));
        // It moves, so the program waits for it again.
        view.next(&output, later);
        drain(&mut output);
        output.push(&vec![b'x'; READ]);
        view.acknowledge(10, 0, later);
        assert_eq!(view.holds(&output, later), Some(later + STALL));
        assert_eq!(view.holds(&output, later + STALL), None);
        assert_eq!(
            view.holds(&output, later + 2 * STALL),
            None,
            "once is enough"
        );
        // It is left behind, then catches up without the part in between.
        for _ in 0..=RING / READ {
            drain(&mut output);
            output.push(&vec![b'x'; READ]);
        }
        drain(&mut output);
        view.acknowledge(view.at.offset, 0, later);
        assert_eq!(
            view.next(&output, later),
            Some(Sent::Announced(Resume::CatchUp, size(80, 24)))
        );
    }

    #[test]
    fn a_long_history_is_shown_whole() {
        let now = Instant::now();
        let mut output = Output::new(size(80, 24), Profile::default(), 8 * history::BYTES);
        let line = format!("{}\r\n", "x".repeat(78));
        for _ in 0..70_000 {
            output.push(line.as_bytes());
            if !output.has_room() {
                drain(&mut output);
            }
        }
        drain(&mut output);
        let mut client = Client::new(User(blank(80, 24)), None, false, now);
        while !client.painted {
            client.send(&output, now);
            client.take();
            client.acknowledge(now);
        }
        assert_eq!(client.skipped, 0);
        assert!(client.bulk > 5 * history::BYTES as u64);
    }

    #[test]
    fn a_reader_much_slower_than_the_program_skips_lines_and_ends() {
        let now = Instant::now();
        let mut output = output(80, 24);
        let line = format!("{}\r\n", "x".repeat(70));
        let mut client = Client::new(User(blank(80, 24)), None, false, now);
        let mut rounds = 0;
        while !client.painted {
            for _ in 0..1000 {
                output.push(line.as_bytes());
                if !output.has_room() {
                    drain(&mut output);
                }
            }
            drain(&mut output);
            client.send(&output, now);
            client.take();
            client.acknowledge(now);
            rounds += 1;
            assert!(rounds < 1000, "never ends");
        }
        assert!(client.skipped > 0);
        assert!(client.bulk < 2 * output.bulk());
    }

    #[test]
    fn a_fault_in_the_model_leaves_the_program_and_its_output() {
        let now = Instant::now();
        let mut output = output(80, 24);
        output.push(b"before ");
        drain(&mut output);
        output.poison();
        output.push(b"fault ");
        drain(&mut output);
        output.push(b"after\x1b[6n");
        let (_, replies) = output.step();
        assert!(replies.starts_with("\x1b[1;"));
        let mut client = Client::new(User(blank(80, 24)), None, false, now);
        client.settle(&output, now);
        assert_eq!(client.resumes, [Resume::Raw]);
        assert_eq!(client.user.screen().0[0], "before fault after");
        // Once the faulty part is out of the ring, screens work again.
        while output.ring.start() <= 13 {
            output.push(&vec![b'y'; READ]);
            drain(&mut output);
        }
        let mut client = Client::new(User(blank(80, 24)), None, false, now);
        client.settle(&output, now);
        assert_eq!(client.resumes, [Resume::Fresh]);
    }

    #[test]
    fn the_status_records_go_to_the_next_release_and_outlast_a_lost_screen() {
        let mut output = Output::new(size(80, 24), Profile::default(), 100);
        output.push(b"\x1b]7501;state=blocked:app=codex:kind=permission\x07");
        output.push(b"\x1b]7501;state=blocked:app=codex:kind=question:id=w\x07");
        while output.step().0 {}
        // More than the ring holds: the reports are gone from the raw output.
        let piece = vec![b'x'; READ];
        for _ in 0..=RING / READ {
            output.push(&piece);
            while output.step().0 {}
        }
        let records = output.model.records();
        for one in ["kind=permission:app=codex", "app=codex:id=w"] {
            assert!(records.contains(one), "{records:?}");
        }
        let screen = output.model.screen(output.ring.start()).unwrap();
        assert!(screen.bytes.contains(&records));

        // As the next release reads it, also with no screen to go with it.
        for screen in [true, false] {
            let mut parts = Parts::default();
            let state = output.save(&mut parts).unwrap();
            let mut state = serde_json::to_value(&state).unwrap();
            if !screen {
                state["model"] = serde_json::Value::Null;
            }
            let state = serde_json::from_value(state).unwrap();
            let loaded = Output::load(state, &mut parts, 100).unwrap();
            assert_eq!(loaded.model.records(), records, "screen: {screen}");
        }
        // A release before this one wrote no records.
        let mut parts = Parts::default();
        let mut old = serde_json::to_value(output.save(&mut parts).unwrap()).unwrap();
        old.as_object_mut().unwrap().remove("status");
        let old = serde_json::from_value(old).unwrap();
        assert!(Output::load(old, &mut parts, 100).is_some());
        // A fault in the screen is none in the records.
        output.renew();
        assert_eq!(output.model.records(), records);
    }

    /// With no screen to hand over, a report that had only half come is still
    /// read whole by the next release.
    #[test]
    fn a_report_cut_by_a_hand_over_with_no_screen_is_read_whole() {
        let mut output = Output::new(size(80, 24), Profile::default(), 100);
        output.push(b"\x1b]7501;state=working:app=codex\x07\x1b]7501;state=done:ap");
        while output.step().0 {}
        let mut parts = Parts::default();
        let mut state = serde_json::to_value(output.save(&mut parts).unwrap()).unwrap();
        state["model"] = serde_json::Value::Null;
        let state = serde_json::from_value(state).unwrap();
        let mut next = Output::load(state, &mut parts, 100).unwrap();
        next.push(b"p=codex\x07");
        while next.step().0 {}
        let records = next.model.records();
        assert!(records.contains("state=done:app=codex"), "{records:?}");
    }
}
