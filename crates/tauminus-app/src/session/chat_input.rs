// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A chat handoff may consume a sequence of simple, persisted prompts from this launch.
use crate::ports::{ReportComplete, TerminalInput};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use tauminus_domain::TerminalSize;

mod raw_draft;
use raw_draft::RawDraft;
#[cfg(test)]
mod turn_tests;

#[derive(Clone, Copy)]
pub struct SubmittedPrompt(pub [u8; 32]);

impl std::fmt::Debug for SubmittedPrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SubmittedPrompt(..)")
    }
}

pub const CHAT_TURN_LIMIT: usize = 32;

/// How long the CLI may stay idle after a Stop before an Enter recorded
/// earlier counts as having submitted nothing. The CLI reads input while a
/// turn runs and starts a waiting prompt as soon as the turn stops. The start
/// hook runs before that prompt's turn and is killed after its 3 s timeout.
/// ADR 0037 measured p95 174 ms from Enter to the hook's start.
pub const QUEUE_SETTLE: Duration = Duration::from_secs(5);

#[derive(Default)]
enum Phase {
    #[default]
    Empty,
    Typing {
        digest: Sha256,
        bytes: usize,
    },
    AwaitingStop,
    Complete,
    /// The native adapter verifies its own active turn and editor buffer.
    ExternallyVerified,
    Ambiguous,
    Retired,
}

enum PasteOutcome {
    Refused,
    Complete,
    Incomplete,
}

#[derive(Clone, Default)]
pub(crate) struct PasteDelivery(Arc<OnceLock<PasteOutcome>>);

impl PasteDelivery {
    pub(crate) fn refused(&self) {
        let _ = self.0.set(PasteOutcome::Refused);
    }
}

#[derive(Default)]
struct Input {
    phase: Phase,
    revision: u64,
    turns: Vec<SubmittedPrompt>,
    // Raw note delivery follows completed turns even when editing makes Chat handoff ambiguous.
    raw_epoch: u64,
    // The CLI reports when each turn starts and stops. Every Enter that may
    // have submitted holds notes until a start accounts for it: those
    // recorded before the latest Stop, and those recorded since.
    stopped_enters: u64,
    recent_enters: u64,
    running: bool,
    // When the latest Stop left no turn reported running.
    idle_since: Option<Instant>,
    raw_draft: RawDraft,
    raw_keys: vte::Parser,
    pending_paste: Option<(PasteDelivery, RawDraft)>,
    uncertain: bool,
    touched: bool,
    parser: vte::Parser,
    queries: Queries,
}

impl Input {
    // Keep the original phase until the writer decides. Never restore a phase:
    // other input, conflicting evidence or retirement may already have changed it.
    fn settle_paste(&mut self, intervening_input: bool) {
        let Some((delivery, before)) = self
            .pending_paste
            .take_if(|(delivery, _)| intervening_input || delivery.0.get().is_some())
        else {
            return;
        };
        match delivery.0.get() {
            Some(PasteOutcome::Refused) => {
                self.raw_draft = before;
                return;
            }
            Some(PasteOutcome::Complete) => {}
            Some(PasteOutcome::Incomplete) | None => self.raw_draft.forget_prefix(),
        }
        if !matches!(self.phase, Phase::Retired) {
            self.phase = Phase::Ambiguous;
        }
    }

    fn has_submission(&self) -> bool {
        self.pending_paste.is_none()
            && matches!(self.phase, Phase::Complete | Phase::ExternallyVerified)
    }

    fn raw_turn(&self) -> Option<u64> {
        (!self.uncertain
            && !self.raw_draft.pasting()
            && !self.running
            && self.unconfirmed() == 0
            && self.raw_epoch != u64::MAX
            && (self.raw_epoch != 0 || !self.touched)
            && !matches!(self.phase, Phase::Retired))
        .then_some(self.raw_epoch)
    }

    fn unconfirmed(&self) -> u64 {
        self.stopped_enters.saturating_add(self.recent_enters)
    }

    // A prompt waiting at a Stop reports its start within QUEUE_SETTLE. With
    // no start by then, the Enters recorded before that Stop submitted
    // nothing the CLI still has to start: no prompt, a command the CLI runs
    // without a turn, or prompts it merged into one.
    fn settle_queue(&mut self, now: Instant) {
        if !self.running
            && self
                .idle_since
                .is_some_and(|since| now.saturating_duration_since(since) >= QUEUE_SETTLE)
        {
            self.stopped_enters = 0;
            self.idle_since = None;
        }
    }

    // The oldest Enter that may have submitted is the one a start or an
    // unreported turn's Stop accounts for.
    fn account_for_one(&mut self) {
        if let Some(stopped) = self.stopped_enters.checked_sub(1) {
            self.stopped_enters = stopped;
        } else {
            self.recent_enters = self.recent_enters.saturating_sub(1);
        }
    }

    // A Stop counts toward a Chat handoff whichever turn it ends.
    fn stopped(&mut self) {
        self.raw_epoch = self.raw_epoch.saturating_add(1);
        self.phase = match self.phase {
            Phase::AwaitingStop => Phase::Complete,
            Phase::Retired => Phase::Retired,
            _ => Phase::Ambiguous,
        };
    }

    fn admit(&mut self) -> bool {
        if matches!(self.phase, Phase::Retired) {
            return false;
        }
        self.revision = self.revision.saturating_add(1);
        if self.revision == u64::MAX {
            self.phase = Phase::Ambiguous;
        }
        true
    }
}

#[derive(Default)]
pub struct ChatInput {
    // Only producers wait here. Output, Stop and the final handoff claim
    // use the short state lock independently of queue and writer progress.
    pub(super) admission: Arc<tokio::sync::Mutex<()>>,
    inner: Mutex<Input>,
}

impl std::fmt::Debug for ChatInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ChatInput(..)")
    }
}

impl ChatInput {
    /// The adapter proves the saved turn and empty prompt while the raw child is stopped.
    pub fn externally_verified() -> Self {
        Self {
            admission: Arc::default(),
            inner: Mutex::new(Input {
                phase: Phase::ExternallyVerified,
                ..Input::default()
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, Input> {
        let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        state.settle_paste(false);
        state.settle_queue(Instant::now());
        state
    }

    pub fn new(size: TerminalSize) -> Self {
        Self {
            admission: Arc::default(),
            inner: Mutex::new(Input {
                raw_draft: RawDraft::new(size),
                ..Input::default()
            }),
        }
    }

    /// The PTY output pump observes queries before exposing their bytes to the view.
    pub(super) fn output(&self, bytes: &[u8]) {
        let mut state = self.state();
        if matches!(
            state.phase,
            Phase::ExternallyVerified | Phase::Ambiguous | Phase::Retired
        ) {
            return;
        }
        let Input {
            parser, queries, ..
        } = &mut *state;
        parser.advance(queries, bytes);
        if queries.overflow {
            state.phase = Phase::Ambiguous;
        }
    }

    /// Only xterm's response-specific input path can answer a pending query.
    pub(super) fn record_reply(&self, msg: &TerminalInput) -> bool {
        let mut state = self.state();
        if !state.admit() {
            return false;
        }
        if matches!(state.phase, Phase::ExternallyVerified) {
            return true;
        }
        let reply = match msg {
            TerminalInput::Text(data) => Query::from_reply(data.as_bytes()),
            _ => None,
        };
        if reply.is_none() || state.queries.pending.pop_front() != reply {
            state.phase = Phase::Ambiguous;
        }
        true
    }

    /// A guarded paste can be refused after queue admission. Only trust its
    /// effect on the cursor once the transport has written the complete frame.
    pub(super) fn paste_completion(
        text: &str,
        complete: &mut Option<ReportComplete>,
        admission: &mut Option<tokio::sync::OwnedMutexGuard<()>>,
    ) -> Option<PasteDelivery> {
        let body = text.strip_prefix("\x1b[200~")?.strip_suffix("\x1b[201~")?;
        if body.contains('\x1b') {
            return None;
        }
        let delivered = PasteDelivery::default();
        let mark = delivered.clone();
        // The delivery owns admission even if its caller is cancelled. Its
        // drop path also completes a refused or abandoned write with false.
        let admission = admission.take();
        let previous = complete.take();
        *complete = Some(Box::new(move |sent| {
            // A failed completion may have written a partial frame.
            let _ = mark.0.set(if sent {
                PasteOutcome::Complete
            } else {
                PasteOutcome::Incomplete
            });
            drop(admission);
            if let Some(report) = previous {
                report(sent);
            }
        }));
        Some(delivered)
    }

    pub(super) fn record(&self, msg: &TerminalInput) -> bool {
        self.record_delivery(msg, None)
    }

    pub(super) fn record_delivery(
        &self,
        msg: &TerminalInput,
        delivered: Option<PasteDelivery>,
    ) -> bool {
        let mut state = self.state();
        if !state.admit() {
            return false;
        }
        if matches!(state.phase, Phase::ExternallyVerified) {
            return true;
        }
        let data = match msg {
            TerminalInput::Data(v) => v.as_slice(),
            TerminalInput::Text(v) => v.as_bytes(),
            TerminalInput::Resize(size) => {
                state.raw_draft.resize(*size);
                if let Some((_, before)) = &mut state.pending_paste {
                    before.resize(*size);
                }
                return true;
            }
            _ => {
                state.pending_paste = None;
                state.phase = Phase::Ambiguous;
                state.uncertain = true;
                return true;
            }
        };
        // Guarded pastes have a separate write outcome. A manual paste can span
        // several ordinary writes, including a split inside either delimiter.
        let paste = data
            .strip_prefix(b"\x1b[200~")
            .and_then(|s| s.strip_suffix(b"\x1b[201~"));
        if !data.is_empty() {
            state.settle_paste(true);
        }
        let standalone = delivered.is_some() || !state.raw_draft.pasting();
        if let Some(body) = paste.filter(|body| standalone && !body.contains(&0x1b)) {
            state.pending_paste = delivered.map(|delivery| (delivery, state.raw_draft.clone()));
            state.raw_draft.paste(body);
            if state.pending_paste.is_some() {
                // A refused frame never reaches the editor, including its ESC.
                return true;
            }
        } else {
            state.touched |= !data.is_empty();
            let Input {
                raw_keys,
                raw_draft,
                ..
            } = &mut *state;
            let submissions = raw_draft.keys(raw_keys, data);
            state.raw_epoch = state.raw_epoch.saturating_add(submissions);
            state.recent_enters = state.recent_enters.saturating_add(submissions);
        }
        for &byte in data {
            if matches!(state.phase, Phase::Ambiguous) {
                break;
            }
            match (&mut state.phase, byte) {
                (
                    Phase::Empty | Phase::Complete,
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | 0xc2..=0xf4,
                ) => {
                    let mut digest = Sha256::new();
                    digest.update([byte]);
                    state.phase = Phase::Typing { digest, bytes: 1 };
                }
                (Phase::Typing { digest, bytes }, b' '..=b'~' | 0x80..=0xf4) if *bytes < 4096 => {
                    digest.update([byte]);
                    *bytes += 1;
                }
                (Phase::Typing { digest, .. }, b'\r') => {
                    let turn = SubmittedPrompt(digest.clone().finalize().into());
                    if state.turns.len() >= CHAT_TURN_LIMIT {
                        state.phase = Phase::Ambiguous;
                        break;
                    }
                    state.turns.push(turn);
                    state.phase = Phase::AwaitingStop;
                }
                _ => {
                    state.phase = Phase::Ambiguous;
                    break;
                }
            }
        }
        true
    }

    /// The CLI reports that a submitted prompt starts a turn. It reads input in
    /// order and runs one turn at a time, so this turn is for the oldest Enter
    /// that may have submitted. Any later Enter may still wait behind it, so
    /// each needs a start of its own.
    pub fn prompt_started(&self) {
        let mut s = self.state();
        s.raw_epoch = s.raw_epoch.saturating_add(1);
        s.running = true;
        s.idle_since = None;
        s.account_for_one();
    }

    /// Account for one distinct launch-scoped Stop that ends the latest turn.
    /// Without a reported start, the Stop also accounts for one Enter. The CLI
    /// then starts any prompt that waits, or stays idle.
    pub fn acknowledge(&self) {
        let mut s = self.state();
        s.stopped();
        if !s.running {
            s.account_for_one();
        }
        s.running = false;
        s.stopped_enters = s.stopped_enters.saturating_add(s.recent_enters);
        s.recent_enters = 0;
        s.idle_since = Some(Instant::now());
    }

    /// A distinct Stop for a turn that started before the latest one. It says
    /// nothing about the latest turn or any Enter recorded since.
    pub fn acknowledge_earlier(&self) {
        self.state().stopped();
    }

    /// Conflicting or malformed evidence cannot authorize a paste or a handoff.
    pub fn invalidate_raw_turn(&self) {
        let mut state = self.state();
        state.pending_paste = None;
        state.uncertain = true;
        if !matches!(state.phase, Phase::Retired) {
            state.phase = Phase::Ambiguous;
        }
    }

    /// Revalidate any lease obtained before a repeated Stop narrowed the known
    /// process ancestry. It supplies no credit for another pending submission.
    pub fn replay_stop(&self) {
        let mut state = self.state();
        if state.admit() {
            state.raw_epoch = state.raw_epoch.saturating_add(1);
        }
    }

    /// Epoch zero denotes an untouched launch. A completed turn is independent of
    /// whether its input could be reconstructed for a destructive Chat handoff.
    pub fn raw_turn(&self) -> Option<u64> {
        self.state().raw_turn()
    }

    pub(super) fn with_raw_turn<T>(&self, epoch: u64, action: impl FnOnce() -> T) -> Option<T> {
        let s = self.state();
        (s.raw_turn() == Some(epoch)).then(action)
    }

    pub fn permanently_unavailable(&self) -> bool {
        matches!(self.state().phase, Phase::Ambiguous | Phase::Retired)
    }
    pub fn has_submission(&self) -> bool {
        self.state().has_submission()
    }
    /// Verify a bounded snapshot without blocking the PTY pump or writers. The child
    /// calls `claim` after checking the suspended process, immediately before signalling
    /// it. Hold that short claim until the adapter reports whether its signal succeeded.
    pub fn end_if(
        &self,
        pending: &AtomicUsize,
        end: impl FnOnce(&[SubmittedPrompt], &mut dyn FnMut() -> bool) -> bool,
    ) -> bool {
        let (revision, turns) = {
            let state = self.state();
            if !state.has_submission() || pending.load(Ordering::Acquire) != 0 {
                return false;
            }
            (state.revision, state.turns.clone())
        };
        let mut claimed = None;
        let ended = end(&turns, &mut || {
            if claimed.is_some() {
                return false;
            }
            let state = self.state();
            if state.revision != revision
                || !state.has_submission()
                || pending.load(Ordering::Acquire) != 0
            {
                return false;
            }
            claimed = Some(state);
            true
        });
        if let Some(mut state) = claimed
            && ended
        {
            state.phase = Phase::Retired;
            return true;
        }
        false
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Query {
    PrimaryAttributes,
    SecondaryAttributes,
    Cursor,
    DecCursor,
}

impl Query {
    fn from_reply(frame: &[u8]) -> Option<Self> {
        match frame {
            b"\x1b[?1;2c" | b"\x1b[?1;0c" => return Some(Self::PrimaryAttributes),
            b"\x1b[>0;276;0c" | b"\x1b[>0;0;0c" => return Some(Self::SecondaryAttributes),
            _ => {}
        }
        let pos = frame.strip_prefix(b"\x1b[")?.strip_suffix(b"R")?;
        let (kind, pos) = pos
            .strip_prefix(b"?")
            .map_or((Self::Cursor, pos), |p| (Self::DecCursor, p));
        let split = pos.iter().position(|b| *b == b';')?;
        let coord = |n: &[u8]| (1..=5).contains(&n.len()) && n.iter().all(u8::is_ascii_digit);
        (coord(&pos[..split]) && coord(&pos[split + 1..])).then_some(kind)
    }
}

#[derive(Default)]
struct Queries {
    pending: VecDeque<Query>,
    overflow: bool,
}

impl vte::Perform for Queries {
    fn csi_dispatch(
        &mut self,
        params: &vte::Params,
        intermediates: &[u8],
        ignore: bool,
        action: char,
    ) {
        if ignore || params.len() != 1 {
            return;
        }
        let query = match (intermediates, action, params.iter().next()) {
            (b"", 'c', Some([0])) => Query::PrimaryAttributes,
            (b">", 'c', Some([0])) => Query::SecondaryAttributes,
            (b"", 'n', Some([6])) => Query::Cursor,
            (b"?", 'n', Some([6])) => Query::DecCursor,
            _ => return,
        };
        if self.pending.len() < 32 {
            self.pending.push_back(query);
        } else {
            self.overflow = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn end(fence: &ChatInput, verify: impl FnOnce(&[SubmittedPrompt]) -> bool) -> bool {
        fence.end_if(&AtomicUsize::new(0), |turns, claim| {
            verify(turns) && claim()
        })
    }

    fn check_edited_empty_enter(keys: &str) {
        let input = ChatInput::default();
        let record = |text: &str| input.record(&TerminalInput::Text(text.into()));
        record("verified\r");
        input.acknowledge();
        let idle = input.raw_turn().unwrap();
        record(keys);
        assert_eq!(input.state().unconfirmed(), 0, "idle after {keys:?}");
        assert_eq!(input.with_raw_turn(idle, || ()), Some(()));
        record("ordinary\r");
        record(keys);
        assert_eq!(input.state().unconfirmed(), 1);
        assert!(input.raw_turn().is_none());
        input.acknowledge();
        assert_eq!(input.state().unconfirmed(), 0);
        assert!(input.raw_turn().is_some_and(|turn| turn != idle));
    }

    #[test]
    fn ctrl_u_then_enter_preserves_pending_stops() {
        check_edited_empty_enter("scratch\x15\r");
    }

    #[test]
    fn ctrl_a_then_enter_preserves_pending_stops() {
        check_edited_empty_enter("\x01\r");
    }

    #[test]
    fn manual_paste_across_the_input_queue_limit_needs_only_one_stop() {
        const CHUNK: usize = 256 * 1024;
        for count in [262_126, 262_127] {
            let input = ChatInput::default();
            let record = |text: &str| assert!(input.record(&TerminalInput::Text(text.into())));
            record("verified\r");
            input.acknowledge();
            let idle = input.raw_turn().unwrap();
            // The queue isolates the paste behind the blocked "s" and queued "c".
            // xterm has already converted the clipboard LF to CR.
            record("s");
            record("c");
            let frame = format!("\x1b[200~ratch\r{}\x1b[201~", "x".repeat(count));
            let (head, tail) = frame.split_at(CHUNK);
            record(head);
            if !tail.is_empty() {
                assert_eq!(tail, "~");
                assert_eq!(input.state().unconfirmed(), 0);
                assert!(input.with_raw_turn(idle, || ()).is_none());
                record(tail);
            }
            assert_eq!(input.raw_turn(), Some(idle));
            record("\r");
            assert_eq!(input.state().unconfirmed(), 1);
            assert!(input.with_raw_turn(idle, || ()).is_none());
            input.acknowledge();
            let next = input.raw_turn().unwrap();
            assert_ne!(next, idle);
            assert!(input.with_raw_turn(idle, || ()).is_none());
            record("ordinary\r");
            assert!(input.with_raw_turn(next, || ()).is_none());
            input.acknowledge();
            assert!(input.raw_turn().is_some());
        }
    }

    #[test]
    fn fragmented_pastes_keep_editing_and_outstanding_stops_independent() {
        let inline = format!("{}😀\\", "x".repeat(797));
        let collapsed = format!("x{inline}");
        for (body, edit, submits) in [
            ("ratch", "\x15\r", false),
            ("x\r\ny\rz\\", "\r", false),
            ("x\r\ny\rz\r\\", "\r", true),
            ("a\\👩‍💻", "\x7f\r", false),
            ("one\rtwo", "\r", true),
            (inline.as_str(), "\r", false),
            (collapsed.as_str(), "\r", true),
        ] {
            let keys = format!("sc\x1b[200~{body}\x1b[201~{edit}");
            for split in 0..=keys.len() {
                let input = ChatInput::new(TerminalSize::new(120, 38).unwrap());
                assert!(input.record(&TerminalInput::Text("pending\r".into())));
                let (first, second) = keys.as_bytes().split_at(split);
                for part in [first, second] {
                    assert!(input.record(&TerminalInput::Data(part.to_vec())));
                }
                assert!(input.raw_turn().is_none());
                input.acknowledge();
                assert_eq!(input.raw_turn().is_none(), submits, "split at {split}");
                if submits {
                    input.acknowledge();
                }
                assert!(input.raw_turn().is_some());
                assert!(input.permanently_unavailable());
            }
        }
    }

    #[test]
    fn incomplete_manual_paste_fences_notes_even_after_a_stop_or_refusal() {
        let input = ChatInput::default();
        let record = |text: &str| assert!(input.record(&TerminalInput::Text(text.into())));
        record("pending\r");
        record("\x1b[200~first\r");
        input.acknowledge();
        assert!(input.raw_turn().is_none());
        let (paste, complete) = queue_paste(&input);
        assert!(input.raw_turn().is_none());
        paste.refused();
        complete(false);
        assert!(input.raw_turn().is_none());
        record("second\x1b[201");
        assert!(input.raw_turn().is_none());
        record("~\r");
        assert!(input.raw_turn().is_none());
        input.acknowledge();
        assert!(input.raw_turn().is_some());
    }

    #[test]
    fn wrapped_edits_reserve_their_own_stop_before_any_callback() {
        for (cols, count, submits) in [
            (120, 115, false),
            (120, 116, false),
            (120, 117, true),
            (160, 117, false),
        ] {
            let input = ChatInput::new(TerminalSize::new(cols, 38).unwrap());
            let record = |text: &str| assert!(input.record(&TerminalInput::Text(text.into())));
            record("verified\r");
            input.acknowledge();
            let prior = input.raw_turn().unwrap();
            record(&"x".repeat(count));
            record("\x15\r");
            assert_eq!(input.with_raw_turn(prior, || ()), (!submits).then_some(()));
            record("second\r");
            if submits {
                input.acknowledge();
                assert!(input.raw_turn().is_none());
                input.replay_stop();
            }
            assert!(input.raw_turn().is_none());
            input.acknowledge();
            assert!(input.raw_turn().is_some());
            assert!(input.with_raw_turn(prior, || ()).is_none());
            record("next\r");
            assert!(input.raw_turn().is_none());
            input.acknowledge();
            assert!(input.raw_turn().is_some());
        }
    }

    #[test]
    fn each_prompt_submitted_before_the_first_start_needs_its_own_turn() {
        let input = ChatInput::new(TerminalSize::new(120, 38).unwrap());
        let record = |text: &str| assert!(input.record(&TerminalInput::Text(text.into())));
        record("verified\r");
        input.prompt_started();
        input.acknowledge();
        let prior = input.raw_turn().unwrap();
        // Ctrl+U leaves the first row of 116 glyphs, so both Enters submit.
        record(&"x".repeat(117));
        record("\x15\r");
        record("second\r");
        // The first start is reported only after the second Enter.
        input.prompt_started();
        assert!(input.raw_turn().is_none());
        input.acknowledge();
        assert!(input.raw_turn().is_none(), "the second prompt still waits");
        assert!(input.with_raw_turn(prior, || ()).is_none());
        input.prompt_started();
        assert!(input.raw_turn().is_none());
        input.acknowledge();
        let lease = input.raw_turn().unwrap();
        assert_ne!(lease, prior);
        assert_eq!(input.with_raw_turn(lease, || ()), Some(()));
        let revision = input.state().revision;
        let (_, complete) = queue_paste(&input);
        complete(true);
        assert_eq!(input.state().revision, revision + 1);
        assert_eq!(input.state().unconfirmed(), 0);
        assert_eq!(input.raw_turn(), Some(lease));
    }

    #[test]
    fn clearing_both_wide_rows_keeps_the_idle_lease_and_any_real_pending_stop() {
        // The accented glyph starts the second row at either of its widths
        // in the second draft. In the third, only its wide form wraps. The
        // fourth takes one row or two. Two deletions clear each of them.
        let drafts = [
            "界".repeat(59),
            format!("{}é", "界".repeat(58)),
            format!("x{}é", "界".repeat(57)),
            "é".repeat(66),
        ];
        for draft in &drafts {
            for (edits, submits) in [("\x15\r", true), ("\x15\x15\r", false)] {
                let input = ChatInput::new(TerminalSize::new(120, 38).unwrap());
                let record = |text: &str| assert!(input.record(&TerminalInput::Text(text.into())));
                record("verified\r");
                input.acknowledge();
                let prior = input.raw_turn().unwrap();
                record(draft.as_str());
                record(edits);
                assert_eq!(input.state().unconfirmed(), u64::from(submits), "{draft}");
                assert_eq!(input.with_raw_turn(prior, || ()), (!submits).then_some(()));
                if submits {
                    input.acknowledge();
                    assert!(input.with_raw_turn(prior, || ()).is_none());
                }
                let lease = input.raw_turn().unwrap();
                let (_, complete) = queue_paste(&input);
                complete(true);
                assert_eq!(input.with_raw_turn(lease, || ()), Some(()));
                record("\r");
                record(draft.as_str());
                record("\x15");
                record("\x15\r");
                assert_eq!(input.state().unconfirmed(), 1);
                assert!(input.with_raw_turn(lease, || ()).is_none());
                input.acknowledge();
                let next = input.raw_turn().unwrap();
                assert_ne!(next, lease);
                record("ordinary\r");
                assert!(input.raw_turn().is_none());
                input.acknowledge();
                assert!(input.raw_turn().is_some_and(|turn| turn != next));
            }
        }
    }

    #[test]
    fn wrapped_ctrl_e_only_continues_after_a_backslash_at_the_line_end() {
        for (tail, finish, continues) in [
            ("\\q", "\x05\r", false),
            ("q\\", "\x05\r", true),
            ("\\é", "\x05\r", false),
            ("é\\", "\x05\r", true),
            ("\\é", "\x01\x05\r", false),
            ("é\\", "\x01\x05\r", true),
            ("\\é", "\x01\x1b[D\x05\r", false),
            ("é\\", "\x01\x1b[D\x05\r", true),
            ("\\é", "\x01\x1b[C\x05\r", false),
            ("é\\", "\x01\x1b[C\x05\r", true),
            ("\\e\u{301}", "\x05\r", false),
            ("e\u{301}\\", "\x05\r", true),
        ] {
            let input = ChatInput::new(TerminalSize::new(120, 38).unwrap());
            let record = |text: &str| assert!(input.record(&TerminalInput::Text(text.into())));
            record("verified\r");
            input.acknowledge();
            let prior = input.raw_turn().unwrap();
            record(&"x".repeat(115));
            record(tail);
            record("\x1b[D\x1b[D");
            record(finish);
            let expected = continues.then_some(prior);
            assert_eq!(input.raw_turn(), expected, "{tail:?} {finish:?}");
            assert_eq!(input.with_raw_turn(prior, || ()), continues.then_some(()));
            if continues {
                record("\x1b[200~row-end note\x1b[201~");
                assert_eq!(input.raw_turn(), Some(prior));
                record("\r");
            }
            assert!(input.raw_turn().is_none());
            input.acknowledge();
            assert!(input.raw_turn().is_some_and(|turn| turn != prior));
            record("ordinary\r");
            assert!(input.raw_turn().is_none());
            input.acknowledge();
            assert!(input.raw_turn().is_some());
        }
    }

    #[test]
    fn wrapped_navigation_preserves_each_real_pending_stop() {
        for (tail, submits) in [("é\\", false), ("\\é", true)] {
            let input = ChatInput::new(TerminalSize::new(120, 38).unwrap());
            let record = |text: &str| assert!(input.record(&TerminalInput::Text(text.into())));
            record("pending\r");
            record(&"x".repeat(115));
            record(tail);
            record("\x1b[D\x1b[D\x01");
            record("\x1b[D\x05\r");
            assert!(input.raw_turn().is_none());
            input.acknowledge();
            input.replay_stop();
            assert_eq!(input.raw_turn().is_none(), submits);
            if submits {
                input.acknowledge();
            }
            let idle = input.raw_turn().unwrap();
            record("\x1b[200~row-end note\x1b[201~");
            assert_eq!(input.raw_turn(), Some(idle));
            record("\r");
            assert!(input.raw_turn().is_none());
            input.acknowledge();
            assert!(input.raw_turn().is_some_and(|turn| turn != idle));
        }
    }

    #[test]
    fn row_edits_reflow_inline_pastes_at_the_current_pane_width() {
        for (before, after, submits) in [(160, 120, true), (120, 160, false)] {
            let input = ChatInput::new(TerminalSize::new(before, 38).unwrap());
            assert!(input.record(&TerminalInput::Text("prior\r".into())));
            input.acknowledge();
            let prior = input.raw_turn().unwrap();
            let paste = format!("\x1b[200~{}\x1b[201~", "x".repeat(117));
            assert!(input.record(&TerminalInput::Text(paste)));
            assert!(input.record(&TerminalInput::Resize(
                TerminalSize::new(after, 38).unwrap()
            )));
            assert!(input.record(&TerminalInput::Text("\x15\r".into())));
            assert_eq!(input.raw_turn(), (!submits).then_some(prior));
        }
    }

    #[test]
    fn empty_enter_preserves_the_idle_lease_and_cannot_clear_an_in_flight_turn() {
        let input = ChatInput::default();
        let record = |text: &str| input.record(&TerminalInput::Text(text.into()));
        record("verified\r");
        input.acknowledge();
        let idle = input.raw_turn().unwrap();
        record("\r");
        assert_eq!(input.with_raw_turn(idle, || ()), Some(()));
        record("\u{feff}\r");
        assert_eq!(input.with_raw_turn(idle, || ()), Some(()));
        record("\u{feff}ordinary\r");
        record("\u{feff}\r");
        record("\r");
        assert_eq!(input.with_raw_turn(idle, || ()), None);
        assert!(input.raw_turn().is_none());
        input.acknowledge();
        assert!(input.raw_turn().is_some_and(|epoch| epoch != idle));
    }

    #[test]
    fn a_continuation_keeps_the_verified_turn_until_submission() {
        let input = ChatInput::default();
        assert!(input.record(&TerminalInput::Text("prior\r".into())));
        assert!(input.record(&TerminalInput::Text("first line\\".into())));
        assert!(input.record(&TerminalInput::Text("\r".into())));
        assert!(input.raw_turn().is_none(), "prior turn is still pending");
        input.acknowledge();
        let verified = input.raw_turn().expect("prior turn completed");
        assert!(input.record(&TerminalInput::Text("next line\\\r".into())));
        assert_eq!(input.raw_turn(), Some(verified));
        assert!(input.record(&TerminalInput::Text("\x1b[200~note\nbody\x1b[201~".into())));
        assert_eq!(input.raw_turn(), Some(verified));
        assert!(input.record(&TerminalInput::Text("\r".into())));
        assert!(input.with_raw_turn(verified, || ()).is_none());
        input.acknowledge();
        assert!(input.raw_turn().is_some());
    }

    #[test]
    fn a_proven_zero_byte_refusal_preserves_only_the_existing_handoff() {
        let input = ChatInput::default();
        assert!(input.record(&TerminalInput::Text("saved\r".into())));
        input.acknowledge();
        let epoch = input.raw_turn().unwrap();
        let (paste, complete) = queue_paste(&input);
        assert!(!input.has_submission());
        assert!(!end(&input, |_| panic!("the paste is still undecided")));
        assert_eq!(input.with_raw_turn(epoch, || ()), Some(()));

        // The gate reports refusal before the transport drops the delivery.
        paste.refused();
        assert!(!input.permanently_unavailable());
        assert!(input.has_submission());
        assert_eq!(input.raw_turn(), Some(epoch));
        let pending = AtomicUsize::new(1);
        assert!(!input.end_if(&pending, |_, _| panic!("writer lease still held")));
        complete(false);
        assert!(end(&input, |turns| {
            assert_eq!(turns.len(), 1);
            turns[0].0 == <[u8; 32]>::from(Sha256::digest(b"saved"))
        }));
        paste.refused();
        assert!(input.permanently_unavailable());
        assert!(!input.record(&TerminalInput::Text("retired".into())));
    }

    fn queue_paste(input: &ChatInput) -> (PasteDelivery, ReportComplete) {
        let text = "\x1b[200~note\x1b[201~";
        let mut complete = None;
        let paste = ChatInput::paste_completion(text, &mut complete, &mut None).unwrap();
        assert!(input.record_delivery(&TerminalInput::Text(text.into()), Some(paste.clone())));
        (paste, complete.unwrap())
    }

    #[test]
    fn unknown_or_delivered_bytes_never_authorize_a_chat_handoff() {
        for sent in [false, true] {
            let input = ChatInput::default();
            assert!(input.record(&TerminalInput::Text("saved\r".into())));
            input.acknowledge();
            let (paste, complete) = queue_paste(&input);
            complete(sent);
            paste.refused();
            assert!(input.permanently_unavailable());
            assert!(!input.has_submission());
            assert!(!end(&input, |_| panic!("the writer may have sent bytes")));
        }
    }

    #[test]
    fn an_outstanding_stop_during_a_refused_paste_keeps_the_empty_draft() {
        let input = ChatInput::default();
        assert!(input.record(&TerminalInput::Text("saved\r".into())));
        let (paste, complete) = queue_paste(&input);
        assert!(input.raw_turn().is_none());
        input.acknowledge();
        assert!(!input.has_submission());
        paste.refused();
        complete(false);
        assert!(input.has_submission());
        let idle = input.raw_turn().unwrap();
        assert!(input.record(&TerminalInput::Text("\x01\r".into())));
        assert_eq!(input.raw_turn(), Some(idle));
    }

    #[test]
    fn a_late_refusal_cannot_reverse_a_stop_or_invalidation() {
        for stop in [false, true] {
            let input = ChatInput::default();
            assert!(input.record(&TerminalInput::Text("saved\r".into())));
            input.acknowledge();
            let lease = input.raw_turn().unwrap();
            let (paste, complete) = queue_paste(&input);
            if stop {
                input.acknowledge();
            } else {
                input.invalidate_raw_turn();
            }
            paste.refused();
            complete(false);
            assert!(input.permanently_unavailable());
            assert!(!input.has_submission());
            // An unpredicted Stop ends the earlier lease. It leaves the CLI
            // idle, so Raw notes need only a new check.
            assert_eq!(input.raw_turn().is_some_and(|turn| turn != lease), stop);
            assert!(!end(&input, |_| panic!("the original proof is invalid")));
        }
    }

    #[test]
    fn refused_paste_preserves_the_draft_and_the_next_real_submission() {
        let wrapped = "x".repeat(117);
        for (draft, keys, submits) in [
            (wrapped.as_str(), "\x15\r", true),
            ("", "\x01\r", false),
            ("earlier", "\r", true),
            ("earlier\\", "\r", false),
            ("earlier\\q\x1b[D", "\r", false),
        ] {
            let input = ChatInput::new(TerminalSize::new(160, 38).unwrap());
            let record = |keys: &str| assert!(input.record(&TerminalInput::Text(keys.into())));
            record("prior\r");
            input.acknowledge();
            let idle = input.raw_turn().unwrap();
            record(draft);
            let (paste, complete) = queue_paste(&input);
            assert!(input.record(&TerminalInput::Resize(TerminalSize::new(120, 38).unwrap())));
            paste.refused();
            // The caller can type immediately, before the delivery drops.
            record(keys);
            assert_eq!(input.raw_turn(), (!submits).then_some(idle), "{draft:?}");
            complete(false);
            if !submits {
                record("ordinary\r");
            }
            assert!(input.raw_turn().is_none());
            input.acknowledge();
            assert!(input.raw_turn().is_some_and(|epoch| epoch != idle));
        }
    }

    #[test]
    fn late_refusal_cannot_undo_intervening_input() {
        let input = ChatInput::default();
        let record = |keys: &str| assert!(input.record(&TerminalInput::Text(keys.into())));
        record("prior\r");
        input.acknowledge();
        let (paste, complete) = queue_paste(&input);
        record("later");
        paste.refused();
        complete(false);
        record("\r");
        assert!(input.raw_turn().is_none());
        input.acknowledge();
        assert!(input.raw_turn().is_some());
        assert!(input.permanently_unavailable());
        assert!(!end(&input, |_| panic!("there was an intervening edit")));
    }

    #[test]
    fn only_a_complete_paste_can_supply_a_continuation_backslash() {
        let text = "\x1b[200~note\\\x1b[201~";
        for sent in [false, true] {
            let input = ChatInput::default();
            input.record(&TerminalInput::Text("prior\r".into()));
            input.acknowledge();
            let verified = input.raw_turn();
            let mut complete = None;
            let delivered = ChatInput::paste_completion(text, &mut complete, &mut None);
            input.record_delivery(&TerminalInput::Text(text.into()), delivered);
            complete.unwrap()(sent);
            input.record(&TerminalInput::Text("\r".into()));
            assert_eq!(input.raw_turn(), if sent { verified } else { None });
        }
    }

    #[test]
    fn erased_or_collapsed_backslashes_do_not_hide_submissions() {
        for data in [
            "draft\\\x7f".to_owned(),
            "draft\\q\x08\x08".to_owned(),
            format!("\x1b[200~{}\\\x1b[201~", "x".repeat(800)),
            "\x1b[200~first\nsecond\nthird\n\\\x1b[201~".to_owned(),
        ] {
            let input = ChatInput::default();
            input.record(&TerminalInput::Text("prior\r".into()));
            input.acknowledge();
            let prior = input.raw_turn().unwrap();
            input.record(&TerminalInput::Text(data));
            input.record(&TerminalInput::Text("\r".into()));
            assert!(input.with_raw_turn(prior, || ()).is_none());
            input.acknowledge();
            assert!(input.raw_turn().is_some());
        }
    }

    #[test]
    fn continued_raw_input_shares_one_stop_across_packets_and_overlapping_turns() {
        let keys = b"one\\\rtwo\\\rthree\r";
        for split in 0..=keys.len() {
            let input = ChatInput::default();
            assert!(input.record(&TerminalInput::Text("prior\r".into())));
            assert!(input.record(&TerminalInput::Data(keys[..split].to_vec())));
            assert!(input.record(&TerminalInput::Data(keys[split..].to_vec())));
            input.acknowledge();
            assert!(input.raw_turn().is_none());
            input.acknowledge();
            assert!(input.raw_turn().is_some());
            assert!(input.record(&TerminalInput::Text("next\r".into())));
            assert!(input.raw_turn().is_none());
            input.acknowledge();
            assert!(input.raw_turn().is_some());
        }
    }

    #[test]
    fn raw_first_write_compares_the_turn_even_after_handoff_history_fills() {
        let input = ChatInput::default();
        assert_eq!(input.raw_turn(), Some(0));
        for _ in 0..=CHAT_TURN_LIMIT {
            assert!(input.record(&TerminalInput::Text("editedX\x7f\r".into())));
            assert_eq!(input.raw_turn(), None);
            input.acknowledge();
        }
        let checked = input.raw_turn().unwrap();
        let mut bytes = Vec::new();
        assert_eq!(input.with_raw_turn(checked, || bytes.push(b'A')), Some(()));
        assert!(input.record(&TerminalInput::Text("next\r".into())));
        assert_eq!(input.with_raw_turn(checked, || bytes.push(b'B')), None);
        input.acknowledge();
        assert_eq!(input.with_raw_turn(checked, || bytes.push(b'B')), None);
        let next = input.raw_turn().unwrap();
        input.invalidate_raw_turn();
        assert_eq!(input.with_raw_turn(next, || bytes.push(b'B')), None);
        assert_eq!(bytes, b"A");
    }

    #[test]
    fn an_external_verifier_must_claim_undisturbed_input_before_the_child_exits() {
        let input = ChatInput::externally_verified();
        let pending = AtomicUsize::new(1);
        assert!(!input.end_if(&pending, |_, _| panic!("a writer is still active")));
        pending.store(0, Ordering::Release);
        assert!(!input.end_if(&pending, |_, claim| {
            assert!(input.record(&TerminalInput::Text("draft".into())));
            claim()
        }));
        assert!(!input.end_if(&pending, |_, claim| {
            assert!(input.record_reply(&TerminalInput::Text("\x1b[1;1R".into())));
            claim()
        }));
        assert!(!input.end_if(&pending, |_, claim| {
            assert!(claim());
            false
        }));
        assert!(input.record(&TerminalInput::Text("still writable".into())));
        assert!(input.end_if(&pending, |_, claim| claim()));
        assert!(!input.record(&TerminalInput::Text("retired".into())));
    }

    #[test]
    fn ordinary_fragmented_turn_is_consumed_only_after_proof() {
        let fence = ChatInput::default();
        for s in ["Hello ", "world", "\r"] {
            assert!(fence.record(&TerminalInput::Text(s.into())));
        }
        assert!(!end(&fence, |_| panic!("must wait for Stop")));
        fence.acknowledge();
        assert!(!end(&fence, |_| false));
        assert!(end(&fence, |p| p[0].0
            == <[u8; 32]>::from(Sha256::digest(b"Hello world"))));
        assert!(!fence.record(&TerminalInput::Data(vec![b'x'])));
    }

    #[test]
    fn xterm_reply_boundaries_and_split_unicode_preserve_distinct_completed_turns() {
        let queries = b"\x1b[c\x1b[>c\x1b[6n\x1b[?6n";
        let replies = ["\x1b[?1;2c", "\x1b[>0;276;0c", "\x1b[1;1R", "\x1b[?1;1R"];
        let unicode = "Xin ch\u{00e0}o Vi\u{1ec7}t Nam\r".as_bytes();
        for split in 0..=queries.len() {
            for at in 0..=unicode.len() {
                let fence = ChatInput::default();
                fence.output(&queries[..split]);
                fence.output(&queries[split..]);
                for reply in replies {
                    assert!(fence.record_reply(&TerminalInput::Text(reply.into())));
                }
                assert!(fence.record(&TerminalInput::Text("First turn\r".into())));
                fence.acknowledge();
                for packet in [&unicode[..at], &unicode[at..]] {
                    assert!(fence.record(&TerminalInput::Data(packet.to_vec())));
                }
                fence.acknowledge();
                assert!(end(&fence, |p| p.len() == 2
                    && p[0].0 == <[u8; 32]>::from(Sha256::digest(b"First turn"))
                    && p[1].0
                        == <[u8; 32]>::from(Sha256::digest(
                            &unicode[..unicode.len() - 1]
                        ))));
            }
        }
    }

    #[test]
    fn user_f3_never_acknowledges_a_cursor_query_even_while_one_is_outstanding() {
        for phase in 0..4 {
            for queried in [false, true] {
                let fence = ChatInput::default();
                if phase > 0 {
                    assert!(fence.record(&TerminalInput::Text("First".into())));
                }
                if phase > 1 {
                    assert!(fence.record(&TerminalInput::Text("\r".into())));
                }
                if phase > 2 {
                    fence.acknowledge();
                }
                if queried {
                    fence.output(b"\x1b[6n");
                }
                assert!(fence.record(&TerminalInput::Data(b"\x1b[1;2R".to_vec())));
                assert!(fence.permanently_unavailable());
                assert!(fence.record(&TerminalInput::Text("raw stays writable".into())));
            }
        }
        let answer = TerminalInput::Text("\x1b[1;2R".into());
        for output in [b"".as_slice(), b"\x1b[?6n", b"\x1b]0;[6n\x07"] {
            let fence = ChatInput::default();
            fence.output(output);
            assert!(fence.record_reply(&answer));
            assert!(fence.permanently_unavailable());
        }
        let fence = ChatInput::default();
        fence.output(b"\x1b[6n");
        assert!(fence.record_reply(&answer));
        assert!(!fence.permanently_unavailable());
        assert!(fence.record_reply(&answer));
        assert!(fence.permanently_unavailable());
    }

    #[test]
    fn last_handoff_check_covers_writer_leases_empty_writes_and_terminal_replies() {
        let fence = ChatInput::default();
        let pending = AtomicUsize::new(0);
        assert!(fence.record(&TerminalInput::Text("Saved\r".into())));
        fence.acknowledge();
        assert!(!fence.end_if(&pending, |_, claim| {
            fence.replay_stop();
            claim()
        }));
        assert!(!fence.end_if(&pending, |_, claim| {
            pending.store(1, Ordering::Release);
            claim()
        }));
        pending.store(0, Ordering::Release);
        assert!(!fence.end_if(&pending, |_, claim| {
            assert!(fence.record(&TerminalInput::Text(String::new())));
            claim()
        }));
        fence.output(b"\x1b[6n");
        assert!(!fence.end_if(&pending, |_, claim| {
            assert!(fence.record_reply(&TerminalInput::Text("\x1b[1;2R".into())));
            claim()
        }));
        assert!(fence.end_if(&pending, |_, claim| claim()));
    }

    #[test]
    fn failed_child_signal_leaves_raw_input_writable_and_handoff_retryable() {
        let fence = ChatInput::default();
        let pending = AtomicUsize::new(0);
        assert!(fence.record(&TerminalInput::Text("First\r".into())));
        fence.acknowledge();
        assert!(!fence.end_if(&pending, |_, claim| {
            assert!(claim(), "the check immediately before the signal succeeds");
            false
        }));
        assert!(fence.record(&TerminalInput::Text("After failed signal\r".into())));
        fence.acknowledge();
        assert!(fence.end_if(&pending, |turns, claim| turns.len() == 2 && claim()));
        assert!(!fence.record(&TerminalInput::Text("after a successful signal".into())));
    }

    #[test]
    fn drafts_slash_edits_and_queued_input_refuse_without_losing_input() {
        for bytes in [
            &b"draft"[..],
            b"/branch x\r",
            b"foo\x7f\r",
            b"foo\rbar",
            b"foo\rbar\r",
            b"foo\n",
            b"\x1b[A\r",
        ] {
            let fence = ChatInput::default();
            assert!(fence.record(&TerminalInput::Data(bytes.to_vec())));
            assert!(!end(&fence, |_| panic!(
                "ambiguous input must not reach the verifier"
            )));
            assert!(fence.record(&TerminalInput::Text("still usable".into())));
        }
    }
}
