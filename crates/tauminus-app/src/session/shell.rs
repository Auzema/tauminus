// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a session's output says beyond its screen: the title, the folder the
//! shell reported, and where its command marks (OSC 133) are. A checkpoint
//! draws the screen only, so a view that attaches late learns the rest here.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use tauminus_domain::shell_marks::{CommandCounter, Mark, MarkScanner, ScanEvent};

/// Marks kept: about the last 64 commands, more than a screen shows.
const MAX_MARKS: usize = 256;
/// The longest shell integration report read, as the view reads it.
const MAX_PROGRAM: usize = 96;

/// What a view that attaches late cannot read from the checkpoint.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShellState {
    /// The last title set (OSC 0 or 2), as written.
    pub title: Option<String>,
    /// The last folder reported (OSC 7) that no mark has followed yet, as
    /// written.
    pub folder: Option<String>,
    /// The last shell integration version reported (OSC 1337), as written.
    pub program: Option<String>,
    /// The shell marked a prompt with its input at least once.
    pub prompted: bool,
    /// The folder reported at the first marked prompt, if no line was sent
    /// before it: how this shell spells its own machine's name.
    pub first_folder: Option<String>,
    /// Commands numbered before the first of `marks`.
    pub numbered: u32,
    /// The latest marks, oldest first.
    pub marks: Vec<ShellMark>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellMark {
    pub mark: Mark,
    /// The folder reported between the mark before and this one.
    pub folder: Option<String>,
    /// Its row and column on the shell's own screen; `None` once that cell
    /// scrolled off or was erased.
    pub at: Option<(u16, u16)>,
    /// How long ago it came.
    pub age: Duration,
}

struct Placed {
    mark: Mark,
    folder: Option<String>,
    anchor: Option<avt::Anchor>,
    came: Instant,
}

/// Reads marks and reports as the screen model is fed. Bounded by
/// [`MAX_MARKS`] and the longest OSC the model keeps.
pub(super) struct ShellTracker {
    scanner: MarkScanner,
    heard: Heard,
    before: CommandCounter,
    marks: VecDeque<Placed>,
    prompted: bool,
    /// The last mark that was no continuation was a prompt.
    at_prompt: bool,
    first_folder: Option<String>,
}

/// Reports the model's parser finished.
#[derive(Default)]
pub(super) struct Heard {
    title: Option<String>,
    folder: Option<String>,
    program: Option<String>,
}

impl avt::Observer for Heard {
    type Output = ();

    fn sequence(&mut self, _: avt::Cursor, sequence: &avt::Sequence<'_>) {
        let avt::Sequence::Osc(text) = sequence else {
            return;
        };
        let Some((number, value)) = text.split_once(';') else {
            return;
        };
        match number {
            "0" | "2" => self.title = Some(value.to_owned()),
            "7" => self.folder = Some(value.to_owned()),
            "1337" if value.starts_with("ShellIntegrationVersion=") => {
                self.program = (value.len() <= MAX_PROGRAM).then(|| value.to_owned());
            }
            _ => {}
        }
    }

    fn end(&mut self, _: &mut avt::Observation<'_>) {}
}

impl ShellTracker {
    pub(super) fn new() -> Self {
        Self {
            scanner: MarkScanner::new(),
            heard: Heard::default(),
            before: CommandCounter::new(),
            marks: VecDeque::new(),
            prompted: false,
            at_prompt: false,
            first_folder: None,
        }
    }

    /// What the model reports to while it is fed.
    pub(super) fn heard(&mut self) -> &mut Heard {
        &mut self.heard
    }

    /// The marks that end in `bytes`, each with the byte after it. O(n).
    pub(super) fn scan(&mut self, bytes: &[u8]) -> Vec<(usize, Mark)> {
        let mut events = Vec::new();
        self.scanner.scan(bytes, &mut events);
        events
            .into_iter()
            .filter_map(|event| match event {
                ScanEvent::Mark { mark, end, .. } => Some((end, mark)),
                ScanEvent::AltScreen { .. } => None,
            })
            .collect()
    }

    /// `mark` came at `came`, with the model's cursor where it is now.
    /// `untouched`: no line was sent to the session before it.
    pub(super) fn mark(
        &mut self,
        mark: Mark,
        model: &mut avt::Terminal,
        came: Instant,
        untouched: bool,
    ) {
        let folder = self.heard.folder.take();
        if mark == Mark::Input && self.at_prompt && !self.prompted {
            self.prompted = true;
            if untouched {
                // A shell may report its folder before the prompt or in it.
                self.first_folder = folder
                    .clone()
                    .or_else(|| self.marks.back().and_then(|last| last.folder.clone()));
            }
        }
        match mark {
            Mark::Prompt { secondary: false } => self.at_prompt = true,
            Mark::Prompt { secondary: true } => {}
            _ => self.at_prompt = false,
        }
        let shell_screen = model.cursor_position().screen == avt::ScreenKind::Primary;
        self.marks.push_back(Placed {
            mark,
            folder,
            anchor: shell_screen.then(|| model.anchor_at_cursor()),
            came,
        });
        if self.marks.len() > MAX_MARKS {
            self.drop_oldest();
        }
    }

    /// Drops whole commands, so the first mark kept starts one and the
    /// count before it is enough to number those after. O(marks dropped).
    fn drop_oldest(&mut self) {
        while let Some(oldest) = self.marks.pop_front() {
            self.before.on_mark(oldest.mark);
            if matches!(
                self.marks.front(),
                Some(Placed {
                    mark: Mark::Prompt { secondary: false },
                    ..
                })
            ) {
                break;
            }
        }
    }

    /// The state now, for the checkpoint of `model`. O(marks).
    pub(super) fn state(&self, model: &avt::Terminal) -> ShellState {
        ShellState {
            title: self.heard.title.clone(),
            folder: self.heard.folder.clone(),
            program: self.heard.program.clone(),
            prompted: self.prompted,
            first_folder: self.first_folder.clone(),
            numbered: self.before.ordinal(),
            marks: self
                .marks
                .iter()
                .map(|placed| ShellMark {
                    mark: placed.mark,
                    folder: placed.folder.clone(),
                    at: placed.anchor.as_ref().and_then(|anchor| {
                        let position = model.resolve(anchor)?;
                        Some((
                            u16::try_from(position.row).ok()?,
                            u16::try_from(position.col).ok()?,
                        ))
                    }),
                    age: placed.came.elapsed(),
                })
                .collect(),
        }
    }
}
