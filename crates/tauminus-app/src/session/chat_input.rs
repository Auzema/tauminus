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
    /// The native adapter verifies its own active turn and editor buffer.
    ExternallyVerified,
    Ambiguous,
    Retired,
}

#[derive(Default)]
struct Input {
    phase: Phase,
    revision: u64,
    turns: Vec<SubmittedPrompt>,
    parser: vte::Parser,
    queries: Queries,
}

impl Input {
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
    /// The adapter proves the saved turn and empty prompt while the raw child is stopped.
    pub fn externally_verified() -> Self {
        Self(Mutex::new(Input {
            phase: Phase::ExternallyVerified,
            ..Input::default()
        }))
    }

    /// The PTY output pump observes queries before exposing their bytes to the view.
    pub(super) fn output(&self, bytes: &[u8]) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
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
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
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

    pub(super) fn record(&self, msg: &TerminalInput) -> bool {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.admit() {
            return false;
        }
        if matches!(state.phase, Phase::ExternallyVerified) {
            return true;
        }
        let data = match msg {
            TerminalInput::Data(v) => v.as_slice(),
            TerminalInput::Text(v) => v.as_bytes(),
            TerminalInput::Resize(_) => return true,
            _ => {
                state.phase = Phase::Ambiguous;
                return true;
            }
        };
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

    /// A launch-scoped completion must arrive before the next turn starts.
    /// The handoff additionally verifies each receipt against the saved messages.
    pub fn acknowledge(&self) {
        let mut s = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        s.phase = match s.phase {
            Phase::AwaitingStop => Phase::Complete,
            Phase::Retired => Phase::Retired,
            _ => Phase::Ambiguous,
        };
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
            if !matches!(state.phase, Phase::Complete | Phase::ExternallyVerified)
                || pending.load(Ordering::Acquire) != 0
            {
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
                || !matches!(state.phase, Phase::Complete | Phase::ExternallyVerified)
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
