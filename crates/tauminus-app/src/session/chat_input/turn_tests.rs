// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The CLI's start and Stop reports bound how long any keystroke guess can
//! hold Raw notes. These tests drive `ChatInput` with those reports.
use super::*;

fn pane() -> ChatInput {
    let input = ChatInput::new(TerminalSize::new(120, 38).unwrap());
    // Begin after one completed turn, as a user would.
    assert!(input.record(&TerminalInput::Text("verified\r".into())));
    input.prompt_started();
    input.acknowledge();
    assert!(input.raw_turn().is_some());
    input
}

fn record(input: &ChatInput, keys: &str) {
    assert!(input.record(&TerminalInput::Text(keys.into())));
}

#[test]
fn the_reviewed_long_draft_leaves_no_submission() {
    for erase in ["\x7f", "\x08"] {
        let input = pane();
        let idle = input.raw_turn().unwrap();
        record(&input, &"é".repeat(400));
        for _ in 0..6 {
            record(&input, "\x15");
        }
        record(&input, "界");
        record(&input, erase);
        record(&input, "\x15");
        record(&input, "\r");
        assert_eq!(input.state().unconfirmed(), 0, "{erase:?}");
        assert_eq!(input.with_raw_turn(idle, || ()), Some(()));
    }
}

#[test]
fn a_guessed_enter_holds_notes_only_until_the_next_reported_turn() {
    // Six deletions clear 400 narrow glyphs, so this Enter submits nothing
    // if they take one cell, and 57 wide glyphs if they take two.
    let guess = format!("{}{}\x7f\r", "é".repeat(400), "\x15".repeat(6));
    let input = pane();
    record(&input, &guess);
    assert_eq!(input.state().unconfirmed(), 1);
    assert!(input.raw_turn().is_none());
    // The CLI reported no start: the Enter submitted nothing. The next
    // ordinary turn settles the guess with its own start and Stop.
    record(&input, "next\r");
    assert!(input.raw_turn().is_none());
    input.prompt_started();
    assert!(input.raw_turn().is_none());
    input.acknowledge();
    assert!(input.raw_turn().is_some());

    // Had the guessed Enter started a turn, its Stop reopens notes the same way.
    let input = pane();
    record(&input, &guess);
    input.prompt_started();
    assert!(input.raw_turn().is_none());
    input.acknowledge();
    assert!(input.raw_turn().is_some());
}

#[test]
fn an_unpredicted_or_interrupted_turn_ends_at_the_next_stop() {
    // A Stop the keystrokes did not predict leaves notes available.
    let input = pane();
    input.prompt_started();
    input.acknowledge();
    assert!(input.raw_turn().is_some());
    input.acknowledge();
    assert!(input.raw_turn().is_some());

    // An interrupted turn sends no Stop. The next turn's Stop ends both.
    record(&input, "interrupted\r");
    input.prompt_started();
    assert!(input.raw_turn().is_none());
    record(&input, "next\r");
    input.prompt_started();
    assert!(input.raw_turn().is_none());
    input.acknowledge();
    assert!(input.raw_turn().is_some());
}

#[test]
fn each_enter_during_a_turn_holds_notes_for_one_later_start() {
    let guess = format!("{}{}\x7f\r", "é".repeat(400), "\x15".repeat(6));
    let input = pane();
    record(&input, "a\r");
    input.prompt_started();
    // A guessed Enter and a real follow-up, both typed during the turn.
    record(&input, &guess);
    record(&input, "b\r");
    input.acknowledge();
    assert!(input.raw_turn().is_none());
    input.prompt_started();
    input.acknowledge();
    // Either Enter may still wait behind the CLI.
    assert!(input.raw_turn().is_none());
    // The next start settles it, and Enters typed while idle with it.
    record(&input, "c\r");
    input.prompt_started();
    assert!(input.raw_turn().is_none());
    input.acknowledge();
    assert!(input.raw_turn().is_some());
}

#[test]
fn a_prompt_queued_during_a_turn_keeps_notes_closed_until_its_own_stop() {
    let input = pane();
    record(&input, "first\r");
    input.prompt_started();
    record(&input, "queued\r");
    // A late Stop for an earlier turn says nothing about either prompt.
    input.acknowledge_earlier();
    assert!(input.raw_turn().is_none());
    input.acknowledge();
    assert!(
        input.raw_turn().is_none(),
        "the queued prompt is still waiting"
    );
    input.prompt_started();
    assert!(input.raw_turn().is_none());
    input.acknowledge();
    assert!(input.raw_turn().is_some());
}

// The CLI's editor at a 120-column pane, as the PTY fixture implements it:
// Backspace erases one glyph, Ctrl+U the cursor's last row, and Enter after
// a backslash continues the draft. The cursor stays at the end.
struct Editor {
    draft: Vec<char>,
    wide_accent: bool,
}

impl Editor {
    const WIDTH: usize = 116;

    fn cells(&self, glyph: char) -> usize {
        match glyph {
            '界' => 2,
            'é' if self.wide_accent => 2,
            _ => 1,
        }
    }

    // Returns whether the key submitted the draft.
    fn key(&mut self, key: char) -> bool {
        match key {
            '\x7f' | '\x08' => {
                self.draft.pop();
            }
            '\x15' => {
                let line = self
                    .draft
                    .iter()
                    .rposition(|&glyph| glyph == '\n')
                    .map_or(0, |at| at + 1);
                let (mut row, mut columns) = (line, 0);
                for at in line..self.draft.len() {
                    let cells = self.cells(self.draft[at]);
                    if columns + cells > Self::WIDTH {
                        row = at;
                        columns = 0;
                    }
                    columns += cells;
                }
                self.draft.truncate(row);
            }
            '\r' if self.draft.iter().all(|&glyph| glyph == '\n') => self.draft.clear(),
            '\r' if self.draft.last() == Some(&'\\') => *self.draft.last_mut().unwrap() = '\n',
            '\r' => {
                self.draft.clear();
                return true;
            }
            glyph => self.draft.push(glyph),
        }
        false
    }
}

// The CLI runs one turn at a time and starts queued prompts in order. Its
// start report can arrive later than the Enter that started the turn.
#[derive(Default)]
struct Turns {
    running: bool,
    unreported: bool,
    queued: usize,
    // Enters pressed during a turn, real or not, that no later start has
    // settled. Each may be a queued prompt, so each holds notes for one start.
    owed: usize,
}

impl Turns {
    fn report(&mut self, input: &ChatInput) {
        self.unreported = false;
        self.owed = self.owed.saturating_sub(1);
        input.prompt_started();
    }
}

struct Random(u64);

impl Random {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % bound
    }
}

fn edit(random: &mut Random) -> String {
    match random.below(10) {
        0..=2 => {
            let glyphs = ['x', 'é', '界'];
            let mixed = random.below(2) == 0;
            let first = glyphs[usize::try_from(random.below(3)).unwrap()];
            let longest = if random.below(3) == 0 { 420 } else { 12 };
            let length = 1 + random.below(longest);
            (0..length)
                .map(|_| {
                    if mixed {
                        glyphs[usize::try_from(random.below(3)).unwrap()]
                    } else {
                        first
                    }
                })
                .collect()
        }
        3 => "\\".into(),
        4 | 5 => "\x15".into(),
        6 => "\x7f".into(),
        7 => "\x08".into(),
        _ => "\r".into(),
    }
}

// Random edits of mixed-width drafts, with turns that start when the CLI
// reads a submission, start reports that arrive late, and Stops at random
// later points. Send notes must stay closed while a submitted prompt is
// unread, unreported, running or queued, including between a Stop and the
// next queued start. A Stop that leaves the CLI idle must reopen notes once
// later starts have settled every Enter pressed during a turn, whatever the
// keystroke model guessed about Enters pressed while idle.
#[test]
fn random_mixed_width_edits_never_wedge_or_admit_notes_into_a_turn() {
    for seed in 1..=160_u64 {
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let input = pane();
        let mut editor = Editor {
            draft: Vec::new(),
            wide_accent: random.below(2) == 0,
        };
        let mut turns = Turns::default();
        let mut log = Vec::new();
        for _ in 0..64 {
            let keys = edit(&mut random);
            // A report on its way when another Enter is read is the one
            // documented gap, so the report lands first here.
            if turns.unreported && (keys.contains('\r') || random.below(2) == 0) {
                turns.report(&input);
            }
            log.push(keys.clone());
            record(&input, &keys);
            let mut submitted = false;
            for key in keys.chars() {
                submitted |= editor.key(key);
            }
            if keys == "\r" && turns.running {
                turns.owed += 1;
            }
            if submitted {
                assert!(input.raw_turn().is_none(), "seed {seed}: unread {log:?}");
                if turns.running {
                    turns.queued += 1;
                } else {
                    turns.running = true;
                    turns.unreported = true;
                }
            }
            if turns.running && !turns.unreported && random.below(3) == 0 {
                input.acknowledge();
                if turns.queued > 0 {
                    // The next prompt starts before its report arrives.
                    assert!(input.raw_turn().is_none(), "seed {seed}: gap {log:?}");
                    turns.queued -= 1;
                    turns.unreported = true;
                } else {
                    turns.running = false;
                    if turns.owed == 0 {
                        assert!(input.raw_turn().is_some(), "seed {seed}: wedged {log:?}");
                    }
                }
            }
            if input.raw_turn().is_some() {
                assert!(!turns.running, "seed {seed}: notes during a turn {log:?}");
            }
        }
        // Finish the turns, then ordinary prompts until every Enter pressed
        // during a turn is settled: the CLI is idle again.
        while turns.running {
            if turns.unreported {
                turns.report(&input);
            }
            input.acknowledge();
            turns.running = turns.queued > 0;
            if turns.running {
                turns.queued -= 1;
                turns.unreported = true;
            }
        }
        for _ in 0..=turns.owed {
            record(&input, "x\r");
            editor.key('x');
            assert!(editor.key('\r'));
            turns.report(&input);
            input.acknowledge();
        }
        assert!(input.raw_turn().is_some(), "seed {seed}: wedged {log:?}");
    }
}
