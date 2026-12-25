// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Holds the screen model to xterm.js: the backend answers cursor queries from
//! the model while the user looks at xterm.js. The vectors are xterm.js's own
//! screens, checked against it by the desktop's `model-parity.test.ts`.

use std::collections::BTreeMap;

use serde::Deserialize;

#[derive(Deserialize)]
struct Vectors {
    scrollback: usize,
    groups: BTreeMap<String, Vec<Case>>,
}

#[derive(Deserialize)]
struct Case {
    size: (usize, usize),
    ops: Vec<Op>,
    #[serde(flatten)]
    screen: Screen,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Op {
    Output(String),
    Resize(usize, usize),
}

#[derive(Debug, Deserialize, PartialEq)]
struct Screen {
    /// Column and row on the screen; the column is the width while a glyph
    /// waits to wrap.
    cursor: (usize, usize),
    /// How many of `rows` are above the screen.
    history: usize,
    /// Text without its blank end, `\` after a row the next one continues, and
    /// no empty rows at the end.
    rows: Vec<String>,
}

/// The screen of a model that keeps `kept` rows above it, for a terminal that
/// keeps `scrollback`.
fn screen(size: (usize, usize), ops: &[Op], kept: usize, scrollback: usize) -> Screen {
    let mut terminal = avt::Terminal::with_scrollback(size.0, size.1, Some(kept)).unwrap();
    terminal.count_scrollback(scrollback);
    // xterm.js as the desktop sets it up drops a screen that ED 2 erases.
    terminal.keep_erased_screen(false);
    for op in ops {
        match op {
            Op::Output(text) => terminal.feed(text),
            Op::Resize(cols, rows) => terminal.resize(*cols, *rows),
        }
    }

    let mut rows: Vec<_> = terminal
        .screen()
        .all_lines()
        .map(|line| {
            let end = if line.is_wrapped() { "\\" } else { "" };
            format!("{}{end}", line.text().trim_end())
        })
        .collect();
    let history = rows.len() - terminal.size().1;
    while rows.last().is_some_and(String::is_empty) {
        rows.pop();
    }
    let cursor = terminal.cursor();
    Screen {
        cursor: (cursor.col, cursor.row),
        history,
        rows,
    }
}

#[test]
fn the_screen_model_shows_what_xterm_js_shows() {
    let vectors: Vectors =
        serde_json::from_str(include_str!("../../../vendor/avt/tests/xterm/vectors.json")).unwrap();
    let mut different = Vec::new();
    let mut count = 0;

    for (group, cases) in &vectors.groups {
        for case in cases {
            count += 1;
            let screen = screen(case.size, &case.ops, vectors.scrollback, vectors.scrollback);
            if screen != case.screen {
                different.push(format!(
                    "{group}: {:?} {:?}\n  xterm.js {:?}\n  model    {screen:?}",
                    case.size, case.ops, case.screen
                ));
            }
        }
    }

    assert!(count >= 200, "only {count} cases");
    assert!(
        different.is_empty(),
        "{} of {count} cases differ\n{}",
        different.len(),
        different.join("\n")
    );
}

/// The models keep fewer rows than the user's terminal, and still answer where
/// its cursor is. After a resize the rows that come back differ.
#[test]
fn a_model_with_less_history_has_the_cursor_in_the_same_place() {
    let vectors: Vectors =
        serde_json::from_str(include_str!("../../../vendor/avt/tests/xterm/vectors.json")).unwrap();
    let mut count = 0;
    for (group, cases) in &vectors.groups {
        for case in cases {
            // Where no saved row is among those that are kept here, only a
            // resize that finds the scrollback full leaves all alike.
            let resized = case.ops.iter().any(|op| matches!(op, Op::Resize(..)));
            if resized && !(group == "saved cursors" && case.screen.history == vectors.scrollback) {
                continue;
            }
            count += 1;
            for kept in [0, 1, 3] {
                let screen = screen(case.size, &case.ops, kept, vectors.scrollback);
                let about = format!("{group}, {kept} kept: {:?} {:?}", case.size, case.ops);
                assert_eq!(screen.cursor, case.screen.cursor, "{about}");
            }
        }
    }
    assert!(count >= 20, "only {count} cases");
}
