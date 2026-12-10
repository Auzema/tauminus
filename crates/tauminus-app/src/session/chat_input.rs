// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A chat handoff may consume a sequence of simple, persisted prompts from this launch.
use crate::ports::TerminalInput;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

#[derive(Clone, Copy)]
pub struct SubmittedPrompt(pub [u8; 32]);

impl std::fmt::Debug for SubmittedPrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SubmittedPrompt(..)")
    }
}

pub const CHAT_TURN_LIMIT: usize = 32;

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
    Ambiguous,
    Retired,
}

#[derive(Default)]
struct Input {
    phase: Phase,
    revision: u64,
    turns: Vec<SubmittedPrompt>,
    // Raw note delivery follows completed turns even when editing makes Chat handoff ambiguous.
    raw_epoch: u64,
    pending_stops: u64,
    raw_backslash: bool,
    uncertain: bool,
    touched: bool,
    parser: vte::Parser,
    queries: Queries,
}

impl Input {
    fn raw_turn(&self) -> Option<u64> {
        (!self.uncertain
            && self.pending_stops == 0
            && self.raw_epoch != u64::MAX
            && (self.raw_epoch != 0 || !self.touched)
            && !matches!(self.phase, Phase::Retired))
        .then_some(self.raw_epoch)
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
pub struct ChatInput(Mutex<Input>);

impl std::fmt::Debug for ChatInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ChatInput(..)")
    }
}

impl ChatInput {
    /// The PTY output pump observes queries before exposing their bytes to the view.
    pub(super) fn output(&self, bytes: &[u8]) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(state.phase, Phase::Ambiguous | Phase::Retired) {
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
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.admit() {
            return false;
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

    pub(super) fn record(&self, msg: &TerminalInput) -> bool {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.admit() {
            return false;
        }
        let data = match msg {
            TerminalInput::Data(v) => v.as_slice(),
            TerminalInput::Text(v) => v.as_bytes(),
            TerminalInput::Resize(_) => return true,
            _ => {
                state.phase = Phase::Ambiguous;
                state.uncertain = true;
                return true;
            }
        };
        // A complete, defused bracketed paste edits the draft. Its embedded newlines
        // do not submit a turn until the user presses Enter.
        let paste = data
            .strip_prefix(b"\x1b[200~")
            .and_then(|s| s.strip_suffix(b"\x1b[201~"));
        if let Some(body) = paste.filter(|body| !body.contains(&0x1b)) {
            if !body.is_empty() {
                state.raw_backslash = false;
            }
        } else {
            state.touched |= !data.is_empty();
            let plain_keys = data
                .iter()
                .all(|b| !b.is_ascii_control() || matches!(b, b'\r' | b'\n'));
            for &byte in data {
                if matches!(byte, b'\r' | b'\n') {
                    let continuation = plain_keys
                        && match byte {
                            b'\r' => state.raw_backslash,
                            _ => matches!(msg, TerminalInput::Text(_)), // Ctrl+J
                        };
                    // A draft edit expires old write approvals. Only a submission
                    // and its Stop can establish the first verified turn.
                    if !continuation || state.raw_epoch != 0 {
                        state.raw_epoch = state.raw_epoch.saturating_add(1);
                    }
                    if continuation {
                        state.phase = Phase::Ambiguous;
                    } else {
                        state.pending_stops = state.pending_stops.saturating_add(1);
                    }
                }
                state.raw_backslash = plain_keys && byte == b'\\';
            }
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

    /// Account for one distinct launch-scoped Stop. Raw may queue prompts, while a
    /// destructive handoff also requires ordered prompts and verified saved messages.
    pub fn acknowledge(&self) {
        let mut s = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        s.raw_epoch = s.raw_epoch.saturating_add(1);
        if let Some(pending) = s.pending_stops.checked_sub(1) {
            s.pending_stops = pending;
        } else {
            s.uncertain = true;
        }
        s.phase = match s.phase {
            Phase::AwaitingStop => Phase::Complete,
            Phase::Retired => Phase::Retired,
            _ => Phase::Ambiguous,
        };
    }

    /// Conflicting or malformed evidence cannot authorize a paste or a handoff.
    pub fn invalidate_raw_turn(&self) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.uncertain = true;
        if !matches!(state.phase, Phase::Retired) {
            state.phase = Phase::Ambiguous;
        }
    }

    /// Revalidate any lease obtained before a repeated Stop narrowed the known
    /// process ancestry. It supplies no credit for another pending submission.
    pub fn replay_stop(&self) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if state.admit() {
            state.raw_epoch = state.raw_epoch.saturating_add(1);
        }
    }

    /// Epoch zero denotes an untouched launch. A completed turn is independent of
    /// whether its input could be reconstructed for a destructive Chat handoff.
    pub fn raw_turn(&self) -> Option<u64> {
        let s = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        s.raw_turn()
    }

    pub(super) fn with_raw_turn<T>(&self, epoch: u64, action: impl FnOnce() -> T) -> Option<T> {
        let s = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        (s.raw_turn() == Some(epoch)).then(action)
    }

    pub fn permanently_unavailable(&self) -> bool {
        matches!(
            self.0.lock().unwrap_or_else(PoisonError::into_inner).phase,
            Phase::Ambiguous | Phase::Retired
        )
    }
    pub fn has_submission(&self) -> bool {
        let s = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        matches!(s.phase, Phase::Complete)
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
            let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            if !matches!(state.phase, Phase::Complete) || pending.load(Ordering::Acquire) != 0 {
                return false;
            }
            (state.revision, state.turns.clone())
        };
        let mut claimed = None;
        let ended = end(&turns, &mut || {
            if claimed.is_some() {
                return false;
            }
            let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            if state.revision != revision
                || !matches!(state.phase, Phase::Complete)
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
    fn raw_binary_and_control_sequences_do_not_identify_a_ctrl_j_edit() {
        for message in [
            TerminalInput::Data(b"first\nsecond\r".to_vec()),
            TerminalInput::Text("\x1b[Afirst\nsecond\r".into()),
            TerminalInput::Text("\x03first\nsecond\r".into()),
        ] {
            let input = ChatInput::default();
            assert!(input.record(&message));
            input.acknowledge();
            assert_eq!(input.raw_turn(), None);
        }
    }

    #[test]
    fn a_fresh_paste_can_target_a_continued_draft_after_the_prior_stop() {
        let input = ChatInput::default();
        let type_keys = |s: &str| assert!(input.record(&TerminalInput::Text(s.into())));
        type_keys("first\\\r");
        assert_eq!(input.raw_turn(), None);
        type_keys("line\r");
        input.acknowledge();
        let previous = input.raw_turn().unwrap();

        type_keys("next\\");
        type_keys("\r");
        let continued = input.raw_turn().unwrap();
        assert_eq!(input.with_raw_turn(previous, || ()), None);
        type_keys("\n");
        assert_eq!(input.with_raw_turn(continued, || ()), None);
        type_keys("queued\rnext\\");
        type_keys("\r");
        assert_eq!(input.raw_turn(), None);
        input.acknowledge();
        let draft = input.raw_turn().unwrap();
        assert_eq!(input.with_raw_turn(previous, || ()), None);
        assert_eq!(input.with_raw_turn(draft, || ()), Some(()));
        type_keys("\x1b[200~note\r\n\\\x1b[201~");
        assert_eq!(input.raw_turn(), Some(draft));
        type_keys("\r");
        assert_eq!(input.raw_turn(), None);
        input.acknowledge();
        assert_eq!(input.with_raw_turn(draft, || ()), None);
        assert!(input.raw_turn().is_some());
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
