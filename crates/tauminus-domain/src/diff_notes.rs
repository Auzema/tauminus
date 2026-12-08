// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Project-scoped notes anchored to lines in a diff.

use std::fmt::Write as _;

pub const MAX_NOTES_PER_PROJECT: usize = 200;
pub const MAX_NOTE_BYTES: usize = 4 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DiffNoteSide {
    Old,
    New,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffNote {
    pub id: String,
    pub project_id: String,
    pub path: String,
    pub side: DiffNoteSide,
    pub start_line: u32,
    pub end_line: u32,
    pub quoted: String,
    pub body: String,
    pub created_ms: i64,
    pub revision: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ValidationError {
    #[error("the path is blank or contains control characters")]
    Path,
    #[error("the line range is invalid")]
    Lines,
    #[error("the note body is blank")]
    Blank,
    #[error("the note contains NUL")]
    Nul,
    #[error("the note exceeds {MAX_NOTE_BYTES} bytes")]
    Size,
}

impl DiffNote {
    /// # Errors
    /// The line anchor or note text violates the project note constraints.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.path.len() + self.quoted.len() + self.body.len() > MAX_NOTE_BYTES {
            return Err(ValidationError::Size);
        }
        if self.path.trim().is_empty() || self.path.chars().any(char::is_control) {
            return Err(ValidationError::Path);
        }
        if self.start_line == 0 || self.end_line < self.start_line {
            return Err(ValidationError::Lines);
        }
        if self.quoted.contains('\0') || self.body.contains('\0') {
            return Err(ValidationError::Nul);
        }
        if paste_text(&self.body).trim().is_empty() {
            return Err(ValidationError::Blank);
        }
        Ok(())
    }

    fn sort_key(&self) -> (&str, u32, u32, DiffNoteSide, i64, &str) {
        (
            &self.path,
            self.start_line,
            self.end_line,
            self.side,
            self.created_ms,
            &self.id,
        )
    }
}

pub fn sort_notes(notes: &mut [DiffNote]) {
    notes.sort_unstable_by(|a, b| a.sort_key().cmp(&b.sort_key()));
}

fn paste_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        // Keep line breaks and indentation while excluding terminal controls.
        .filter(|&ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .collect()
}

#[must_use]
pub fn format_notes_for_agent(notes: &[DiffNote]) -> Option<String> {
    if notes.is_empty() {
        return None;
    }
    let mut ordered: Vec<_> = notes.iter().collect();
    ordered.sort_unstable_by(|a, b| a.sort_key().cmp(&b.sort_key()));
    let mut payload = String::new();
    for note in ordered {
        if !payload.is_empty() {
            payload.push_str("\n\n");
        }
        let _ = write!(payload, "{}:L{}", paste_text(&note.path), note.start_line);
        if note.end_line != note.start_line {
            let _ = write!(payload, "-L{}", note.end_line);
        }
        if note.side == DiffNoteSide::Old {
            payload.push_str(" (old)");
        }
        let quoted = paste_text(&note.quoted);
        for line in quoted.lines() {
            let _ = write!(payload, "\n> {line}");
        }
        let body = paste_text(&note.body);
        let body = body.trim_end_matches('\n');
        if !body.is_empty() {
            payload.push('\n');
            payload.push_str(body);
        }
    }
    payload.truncate(payload.trim_end_matches(['\r', '\n']).len());
    Some(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note() -> DiffNote {
        DiffNote {
            id: "note".into(),
            project_id: "project".into(),
            path: "src/lib.rs".into(),
            side: DiffNoteSide::New,
            start_line: 1,
            end_line: 1,
            quoted: String::new(),
            body: "Review this".into(),
            created_ms: 0,
            revision: 1,
        }
    }

    #[test]
    fn validate_rejects_blank_or_control_characters_in_paths() {
        for path in [
            "",
            "  ",
            "src/\nlib.rs",
            "src/\rlib.rs",
            "src/\x1blib.rs",
            "src/\u{85}lib.rs",
        ] {
            let note = DiffNote {
                path: path.into(),
                ..note()
            };
            assert_eq!(note.validate(), Err(ValidationError::Path), "{path:?}");
        }
    }

    #[test]
    fn validate_rejects_control_only_bodies() {
        for body in ["\x1b", " \x07 ", "\u{9b}"] {
            let note = DiffNote {
                body: body.into(),
                ..note()
            };
            assert_eq!(note.validate(), Err(ValidationError::Blank), "{body:?}");
        }
    }

    #[test]
    fn validate_rejects_invalid_line_ranges() {
        for (start_line, end_line) in [(0, 1), (3, 2)] {
            let note = DiffNote {
                start_line,
                end_line,
                ..note()
            };
            assert_eq!(note.validate(), Err(ValidationError::Lines));
        }
    }

    #[test]
    fn validate_measures_the_combined_utf8_byte_limit() {
        let mut note = note();
        note.path = "a".into();
        note.quoted = "b".into();
        note.body = "é".repeat(2047);
        assert_eq!(note.validate(), Ok(()));
        note.body.push('a');
        assert_eq!(note.validate(), Err(ValidationError::Size));
    }

    #[test]
    fn sort_notes_uses_canonical_tie_breakers() {
        use DiffNoteSide::{New, Old};
        let rows = [
            ("a", "b", 1, 1, Old, 0),
            ("b", "a", 2, 2, Old, 0),
            ("c", "a", 1, 2, Old, 0),
            ("d", "a", 1, 1, New, 0),
            ("e", "a", 1, 1, Old, 1),
            ("z", "a", 1, 1, Old, 0),
            ("y", "a", 1, 1, Old, 0),
        ];
        let mut notes = rows.map(
            |(id, path, start_line, end_line, side, created_ms)| DiffNote {
                id: id.into(),
                path: path.into(),
                start_line,
                end_line,
                side,
                created_ms,
                ..note()
            },
        );
        sort_notes(&mut notes);
        assert_eq!(
            notes.map(|note| note.id),
            ["y", "z", "e", "d", "c", "b", "a"]
        );
    }

    #[test]
    fn format_notes_for_agent_sanitizes_and_formats_quote_lines() {
        for (quoted, expected) in [
            ("one\n", "src/lib.rs:L1\n> one\nReview\tthis"),
            ("\x1b", "src/lib.rs:L1\nReview\tthis"),
            (
                "\x07one\r\n\u{9b}two\r",
                "src/lib.rs:L1\n> one\n> two\nReview\tthis",
            ),
            ("one\n\n", "src/lib.rs:L1\n> one\n> \nReview\tthis"),
        ] {
            let note = DiffNote {
                quoted: quoted.into(),
                body: "Re\x07view\tthis\u{85}\r\n\r".into(),
                ..note()
            };
            let formatted = format_notes_for_agent(&[note]).unwrap();
            assert_eq!(formatted, expected);
            assert!(!formatted.ends_with(['\r', '\n']));
        }
    }
}
