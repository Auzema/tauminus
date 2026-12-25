// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a program set in its terminal that the screen model does not keep,
//! and the replies to its queries. Both follow xterm.js 6, which is what the
//! user looks at.
//!
//! Every reply is a fixed template with numbers or profile fields. A string
//! the program chose never goes back to it: it could be a command line.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;

use avt::{Param, Sequence};
use tauminus_domain::TerminalSize;
use tauminus_domain::hold::{Profile, Rgb};

/// Longest title, folder or link kept.
const TEXT: usize = 2048;
/// Private modes kept that nothing here knows.
const OTHER: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Colour {
    Palette(u8),
    Foreground,
    Background,
    Cursor,
}

impl Colour {
    const SPECIAL: [Self; 3] = [Self::Foreground, Self::Background, Self::Cursor];

    fn code(self) -> String {
        match self {
            Self::Palette(index) => format!("4;{index}"),
            Self::Foreground => "10".into(),
            Self::Background => "11".into(),
            Self::Cursor => "12".into(),
        }
    }

    fn of(self, profile: &Profile) -> Option<Rgb> {
        match self {
            Self::Palette(index) => profile.palette.get(usize::from(index)).copied(),
            Self::Foreground => profile.foreground,
            Self::Background => profile.background,
            Self::Cursor => profile.cursor,
        }
    }
}

/// The modes a soft reset returns to their defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is one terminal mode, set and reset on its own"
)]
struct Private {
    cursor_keys: bool,
    origin: bool,
    wraparound: bool,
    insert: bool,
    hidden: bool,
    reverse_wraparound: bool,
    keypad: bool,
    focus: bool,
    paste: bool,
    synchronized: bool,
    /// The parameter of `CSI Ps SP q`, zero for the user's own cursor.
    shape: u8,
}

impl Default for Private {
    fn default() -> Self {
        Self {
            cursor_keys: false,
            origin: false,
            wraparound: true,
            insert: false,
            hidden: false,
            reverse_wraparound: false,
            keypad: false,
            focus: false,
            paste: false,
            synchronized: false,
            shape: 0,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Modes {
    private: Private,
    newline: bool,
    /// 9, 1000, 1002 or 1003: setting one replaces the others.
    mouse: Option<u16>,
    /// 1006 or 1016.
    mouse_encoding: Option<u16>,
    blink: Option<bool>,
    /// Set private modes that nothing here knows, the newest last, for a
    /// terminal that will.
    other: VecDeque<u16>,
    colours: BTreeMap<Colour, Rgb>,
    title: String,
    /// The body of the last OSC 7.
    folder: String,
    /// The body of the open OSC 8.
    link: String,
}

/// What a reply may depend on besides the modes.
#[derive(Debug, Clone, Copy)]
pub(super) struct Facts<'a> {
    pub(super) profile: &'a Profile,
    pub(super) size: TerminalSize,
    /// Zero-based, and equal to the width after a full line.
    pub(super) cursor: (usize, usize),
    /// Zero-based, inclusive.
    pub(super) margins: (usize, usize),
    pub(super) alternate: bool,
}

impl Modes {
    /// Takes in one sequence. A query puts its reply in `out`.
    pub(super) fn sequence(&mut self, sequence: &Sequence<'_>, facts: Facts<'_>, out: &mut String) {
        match *sequence {
            Sequence::Esc {
                intermediate: None,
                action,
            } => match action {
                '=' => self.private.keypad = true,
                '>' => self.private.keypad = false,
                'c' => self.reset(),
                _ => {}
            },
            Sequence::Csi {
                marker,
                intermediate,
                params,
                action,
            } => self.control(marker, intermediate, params, action, facts, out),
            Sequence::Osc(body) => self.command(body, facts, out),
            Sequence::Dcs {
                intermediate: '$',
                action: 'q',
                payload,
            } => self.status(payload, facts, out),
            Sequence::Dcs {
                intermediate: '+',
                action: 'q',
                payload,
            } => capability(payload, out),
            _ => {}
        }
    }

    /// RIS keeps the title and the colours, as xterm.js does.
    fn reset(&mut self) {
        *self = Self {
            blink: self.blink,
            colours: std::mem::take(&mut self.colours),
            title: std::mem::take(&mut self.title),
            folder: std::mem::take(&mut self.folder),
            newline: self.newline,
            ..Self::default()
        };
    }

    fn control(
        &mut self,
        marker: Option<char>,
        intermediate: Option<char>,
        params: &[Param],
        action: char,
        facts: Facts<'_>,
        out: &mut String,
    ) {
        let first = params.first().map_or(0, Param::as_u16);
        let Facts { size, cursor, .. } = facts;
        match (marker, intermediate, action) {
            // A question has one number at most. An answer has more, and a
            // terminal that echoes sends it back here.
            (None, None, 'c') if first == 0 && params.len() <= 1 => {
                attributes(out, "?", &facts.profile.primary);
            }
            (Some('>'), None, 'c') if first == 0 && params.len() <= 1 => {
                attributes(out, ">", &facts.profile.secondary);
            }
            (Some('>'), None, 'q') if first == 0 && !facts.profile.version.is_empty() => {
                let _ = write!(out, "\x1bP>|{}\x1b\\", facts.profile.version);
            }
            (None, None, 'n') if first == 5 => out.push_str("\x1b[0n"),
            (None | Some('?'), None, 'n') if first == 6 => {
                let mark = marker.map_or("", |_| "?");
                let col = cursor.0.min(usize::from(size.cols()) - 1) + 1;
                let _ = write!(out, "\x1b[{mark}{};{col}R", cursor.1 + 1);
            }
            (None | Some('?'), Some('$'), 'p') => {
                let known = marker.is_none() || facts.profile.modes.contains(&first);
                let value = if known {
                    self.value(marker.is_some(), first, facts.alternate)
                } else {
                    0
                };
                let mark = marker.map_or("", |_| "?");
                let _ = write!(out, "\x1b[{mark}{first};{value}$y");
            }
            (None, None, 't') => match (first, facts.profile.cell) {
                (14, Some((w, h))) if params.get(1).map_or(0, Param::as_u16) != 2 => {
                    let (w, h) = (
                        u32::from(w) * u32::from(size.cols()),
                        u32::from(h) * u32::from(size.rows()),
                    );
                    let _ = write!(out, "\x1b[4;{h};{w}t");
                }
                (16, Some((w, h))) => {
                    let _ = write!(out, "\x1b[6;{h};{w}t");
                }
                (18, _) => {
                    let _ = write!(out, "\x1b[8;{};{}t", size.rows(), size.cols());
                }
                _ => {}
            },
            (None, Some('!'), 'p') => {
                self.private = Private::default();
                self.other.clear();
            }
            (None, Some(' '), 'q') => {
                // No parameter means 1 to xterm.js, but the parser reports it
                // as zero, the user's own cursor. Both are a visible block or
                // the user's choice.
                if let Ok(shape @ 0..=6) = u8::try_from(first) {
                    self.private.shape = shape;
                }
            }
            (Some('?') | None, None, 'h' | 'l') => {
                for param in params {
                    self.set(marker.is_some(), param.as_u16(), action == 'h');
                }
            }
            _ => {}
        }
    }

    fn set(&mut self, private: bool, mode: u16, on: bool) {
        let p = &mut self.private;
        match (private, mode) {
            (false, 4) => p.insert = on,
            (false, 20) => self.newline = on,
            (true, 1) => p.cursor_keys = on,
            (true, 6) => p.origin = on,
            (true, 7) => p.wraparound = on,
            (true, 12) => self.blink = Some(on),
            (true, 25) => p.hidden = !on,
            (true, 45) => p.reverse_wraparound = on,
            (true, 66) => p.keypad = on,
            (true, 9 | 1000 | 1002 | 1003) => self.mouse = on.then_some(mode),
            (true, 1004) => p.focus = on,
            (true, 1006 | 1016) => self.mouse_encoding = on.then_some(mode),
            (true, 2004) => p.paste = on,
            (true, 2026) => p.synchronized = on,
            // These act at once, or the screen model keeps them.
            (true, 2 | 3 | 5 | 8 | 40 | 47 | 1047..=1049) | (false, _) => {}
            (true, _) => {
                self.other.retain(|&known| known != mode);
                if on {
                    if self.other.len() == OTHER {
                        self.other.pop_front();
                    }
                    self.other.push_back(mode);
                }
            }
        }
    }

    /// The answer to a mode request: 0 unknown, 1 set, 2 reset, 3 always
    /// set, 4 always reset.
    fn value(&self, private: bool, mode: u16, alternate: bool) -> u8 {
        let p = &self.private;
        let on = match (private, mode) {
            (false, 2) | (true, 67 | 1005 | 1015) => return 4,
            (false, 12) | (true, 8) => return 3,
            (true, 1048) => return 1,
            (false, 4) => p.insert,
            (false, 20) => self.newline,
            (true, 1) => p.cursor_keys,
            (true, 6) => p.origin,
            (true, 7) => p.wraparound,
            (true, 12) => self.blink.unwrap_or(false),
            (true, 25) => !p.hidden,
            (true, 45) => p.reverse_wraparound,
            (true, 47 | 1047 | 1049) => alternate,
            (true, 66) => p.keypad,
            (true, 9 | 1000 | 1002 | 1003) => self.mouse == Some(mode),
            (true, 1004) => p.focus,
            (true, 1006 | 1016) => self.mouse_encoding == Some(mode),
            (true, 2004) => p.paste,
            (true, 2026) => p.synchronized,
            _ => return 0,
        };
        if on { 1 } else { 2 }
    }

    fn command(&mut self, body: &str, facts: Facts<'_>, out: &mut String) {
        let (code, rest) = body.split_once(';').unwrap_or((body, ""));
        match code {
            "0" | "2" => clip(rest).clone_into(&mut self.title),
            "4" => {
                let mut slots = rest.split(';');
                while let (Some(index), Some(spec)) = (slots.next(), slots.next()) {
                    if index.bytes().all(|b| b.is_ascii_digit())
                        && let Ok(index) = index.parse()
                    {
                        self.colour(Colour::Palette(index), spec, facts, out);
                    }
                }
            }
            "7" => clip(rest).clone_into(&mut self.folder),
            "8" => {
                // Ending a link is `8;;`. A cut link would lead elsewhere.
                let open = rest.split_once(';').is_some_and(|(_, uri)| !uri.is_empty());
                self.link.clear();
                if open && rest.len() <= TEXT && printable(rest) {
                    self.link.push_str(rest);
                }
            }
            "10" | "11" | "12" => {
                let from = usize::from(code.as_bytes()[1] - b'0');
                for (spec, colour) in rest.split(';').zip(&Colour::SPECIAL[from..]) {
                    self.colour(*colour, spec, facts, out);
                }
            }
            "104" if rest.is_empty() => {
                self.colours.retain(|c, _| !matches!(c, Colour::Palette(_)));
            }
            "104" => {
                for index in rest.split(';').filter_map(|i| i.parse().ok()) {
                    self.colours.remove(&Colour::Palette(index));
                }
            }
            "110" | "111" | "112" => {
                let index = usize::from(code.as_bytes()[2] - b'0');
                self.colours.remove(&Colour::SPECIAL[index]);
            }
            _ => {}
        }
    }

    fn colour(&mut self, colour: Colour, spec: &str, facts: Facts<'_>, out: &mut String) {
        if spec == "?" {
            let value = self.colours.get(&colour).copied();
            if let Some(Rgb(r, g, b)) = value.or_else(|| colour.of(facts.profile)) {
                let _ = write!(
                    out,
                    "\x1b]{};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}\x1b\\",
                    colour.code()
                );
            }
        } else if let Some(value) = parse_colour(spec) {
            self.colours.insert(colour, value);
        }
    }

    /// DECRQSS.
    fn status(&self, request: &str, facts: Facts<'_>, out: &mut String) {
        let (top, bottom) = facts.margins;
        let _ = match request {
            "\"q" => write!(out, "\x1bP1$r0\"q\x1b\\"),
            "\"p" => write!(out, "\x1bP1$r61;1\"p\x1b\\"),
            "r" => write!(out, "\x1bP1$r{};{}r\x1b\\", top + 1, bottom + 1),
            // xterm.js never reports the real attributes.
            "m" => write!(out, "\x1bP1$r0m\x1b\\"),
            " q" => write!(out, "\x1bP1$r{} q\x1b\\", self.private.shape.max(1)),
            _ => write!(out, "\x1bP0$r\x1b\\"),
        };
    }

    /// The sequences that set all of this again after the screen model's own.
    pub(super) fn restore(&self, out: &mut String) {
        let p = &self.private;
        for (colour, Rgb(r, g, b)) in &self.colours {
            let _ = write!(
                out,
                "\x1b]{};rgb:{r:02x}/{g:02x}/{b:02x}\x1b\\",
                colour.code()
            );
        }
        if printable(&self.title) && !self.title.is_empty() {
            let _ = write!(out, "\x1b]2;{}\x1b\\", self.title);
        }
        if printable(&self.folder) && !self.folder.is_empty() {
            let _ = write!(out, "\x1b]7;{}\x1b\\", self.folder);
        }
        if p.keypad {
            out.push_str("\x1b=");
        }
        if p.shape != 0 {
            let _ = write!(out, "\x1b[{} q", p.shape);
        }
        if let Some(blink) = self.blink {
            out.push_str(if blink { "\x1b[?12h" } else { "\x1b[?12l" });
        }
        let modes = [
            p.reverse_wraparound.then_some(45),
            self.mouse,
            self.mouse_encoding,
            p.focus.then_some(1004),
            p.paste.then_some(2004),
        ];
        for mode in modes
            .into_iter()
            .flatten()
            .chain(self.other.iter().copied())
        {
            let _ = write!(out, "\x1b[?{mode}h");
        }
        if !self.link.is_empty() {
            let _ = write!(out, "\x1b]8;{}\x1b\\", self.link);
        }
        // Last: from here on the terminal waits for the program's end mark.
        if p.synchronized {
            out.push_str("\x1b[?2026h");
        }
    }
}

fn attributes(out: &mut String, marker: &str, params: &[u16]) {
    if params.is_empty() {
        return;
    }
    let _ = write!(out, "\x1b[{marker}");
    for (index, param) in params.iter().enumerate() {
        let separator = if index == 0 { "" } else { ";" };
        let _ = write!(out, "{separator}{param}");
    }
    out.push('c');
}

/// XTGETTCAP for the names programs ask for. The names come as hex and the
/// reply repeats one only when it is on this list.
fn capability(payload: &str, out: &mut String) {
    for name in payload.split(';').take(16) {
        let known = match name.to_ascii_lowercase().as_str() {
            // Co, colors
            "436f" => Some("436f=323536"),
            "636f6c6f7273" => Some("636f6c6f7273=323536"),
            // RGB
            "524742" => Some("524742=382f382f38"),
            // TN
            "544e" => Some("544e=787465726d2d323536636f6c6f72"),
            _ => None,
        };
        match known {
            Some(answer) => {
                let _ = write!(out, "\x1bP1+r{answer}\x1b\\");
            }
            None => out.push_str("\x1bP0+r\x1b\\"),
        }
    }
}

/// `text` cut to what this keeps, at a character's edge.
fn clip(text: &str) -> &str {
    &text[..text.floor_char_boundary(TEXT)]
}

/// Whether `text` can go inside an OSC without ending it.
fn printable(text: &str) -> bool {
    !text.chars().any(char::is_control)
}

/// The colour forms xterm.js reads: `rgb:` with one to four digits a part,
/// and `#` with the same.
fn parse_colour(spec: &str) -> Option<Rgb> {
    let hex = |part: &str| -> Option<u32> {
        part.bytes()
            .all(|b| b.is_ascii_hexdigit())
            .then(|| u32::from_str_radix(part, 16).ok())?
    };
    let spec = spec.get(..32).unwrap_or(spec).to_ascii_lowercase();
    let mut out = [0_u8; 3];
    if let Some(parts) = spec.strip_prefix("rgb:") {
        let parts: Vec<&str> = parts.split('/').collect();
        let [first, ..] = parts[..] else { return None };
        let digits = first.len();
        if parts.len() != 3 || !(1..=4).contains(&digits) {
            return None;
        }
        let base = (1 << (4 * digits)) - 1;
        for (value, part) in out.iter_mut().zip(&parts) {
            if part.len() != digits {
                return None;
            }
            *value = u8::try_from((hex(part)? * 255 + base / 2) / base).ok()?;
        }
    } else {
        let parts = spec.strip_prefix('#')?;
        let digits = parts.len() / 3;
        if !parts.len().is_multiple_of(3) || !(1..=4).contains(&digits) || !parts.is_ascii() {
            return None;
        }
        for (index, value) in out.iter_mut().enumerate() {
            let part = hex(&parts[index * digits..(index + 1) * digits])?;
            *value = u8::try_from(match digits {
                1 => part << 4,
                2 => part,
                3 => part >> 4,
                _ => part >> 8,
            })
            .ok()?;
        }
    }
    Some(Rgb(out[0], out[1], out[2]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds `input` to a terminal and returns what goes back.
    fn answer(modes: &mut Modes, input: &str) -> String {
        struct Watch<'a>(&'a mut Modes, &'a Profile, String);
        impl avt::Observer for Watch<'_> {
            type Output = ();
            fn sequence(&mut self, cursor: avt::Cursor, sequence: &Sequence<'_>) {
                let facts = Facts {
                    profile: self.1,
                    size: TerminalSize::new(80, 24).unwrap(),
                    cursor: (cursor.col, cursor.row),
                    margins: (2, 20),
                    alternate: true,
                };
                self.0.sequence(sequence, facts, &mut self.2);
            }
            fn end(&mut self, _: &mut avt::Observation<'_>) {}
        }
        let profile = Profile {
            primary: vec![1, 2],
            secondary: vec![0, 276, 0],
            version: "Test(1.0)".into(),
            foreground: Some(Rgb(1, 2, 255)),
            palette: vec![Rgb(0, 0, 0), Rgb(0xcd, 0, 0)],
            modes: vec![1, 25, 1000, 1002, 1005, 1049, 2004, 2026, 9999],
            cell: Some((9, 18)),
            ..Profile::default()
        };
        let mut watch = Watch(modes, &profile, String::new());
        avt::Terminal::new(80, 24)
            .unwrap()
            .feed_with(input, &mut watch);
        watch.2.replace('\x1b', "^")
    }

    #[test]
    fn queries_get_the_replies_xterm_js_gives() {
        for (query, reply) in [
            ("\x1b[c", "^[?1;2c"),
            ("\x1b[0c", "^[?1;2c"),
            ("\x1b[1c", ""),
            ("\x1b[>c", "^[>0;276;0c"),
            ("\x1b[=c", ""),
            ("\x1b[>q", "^P>|Test(1.0)^\\"),
            ("\x1b[5n", "^[0n"),
            ("ab\r\nc\x1b[6n", "^[2;2R"),
            ("\x1b[?6n", "^[?1;1R"),
            ("\x1b[24;80Hx\x1b[6n", "^[24;80R"),
            ("\x1b[?25$p", "^[?25;1$y"),
            ("\x1b[?2004$p", "^[?2004;2$y"),
            ("\x1b[?1049$p", "^[?1049;1$y"),
            ("\x1b[?1005$p", "^[?1005;4$y"),
            // Not in the profile, then in it but unknown here.
            ("\x1b[?7$p", "^[?7;0$y"),
            ("\x1b[?9999$p", "^[?9999;0$y"),
            ("\x1b[4$p", "^[4;2$y"),
            ("\x1b[18t", "^[8;24;80t"),
            ("\x1b[14t", "^[4;432;720t"),
            ("\x1b[14;2t", ""),
            ("\x1b[16t", "^[6;18;9t"),
            ("\x1b[21t", ""),
            ("\x1b]10;?\x07", "^]10;rgb:0101/0202/ffff^\\"),
            ("\x1b]11;?\x1b\\", ""),
            (
                "\x1b]4;1;?;0;?\x07",
                "^]4;1;rgb:cdcd/0000/0000^\\^]4;0;rgb:0000/0000/0000^\\",
            ),
            ("\x1b]4;200;?\x07", ""),
            ("\x1bP$qr\x1b\\", "^P1$r3;21r^\\"),
            ("\x1bP$qm\x1b\\", "^P1$r0m^\\"),
            ("\x1bP$qrm -rf\x1b\\", "^P0$r^\\"),
            ("\x1bP+q436F;1234\x1b\\", "^P1+r436f=323536^\\^P0+r^\\"),
        ] {
            assert_eq!(answer(&mut Modes::default(), query), reply, "{query:?}");
        }
    }

    #[test]
    fn a_reply_never_holds_text_the_program_chose() {
        let mut modes = Modes::default();
        let evil = "\x1b]0;evil\x07\x1b]2;evil\x07\x1b[21t\x1b[20t\x1b]7;evil\x07\
            \x1bP$qevil\x1b\\\x1bP+qevil\x1b\\\x1b]4;1;evil\x07\x1b]4;evil;?\x07\x1b]52;c;?\x07";
        assert!(!answer(&mut modes, evil).contains("evil"));
    }

    #[test]
    fn colours_the_program_set_are_reported_and_restored() {
        let mut modes = Modes::default();
        let set = "\x1b]10;#abc;rgb:f/8/0\x07\x1b]4;1;rgb:1234/ffff/0000;300;#fff\x07";
        assert_eq!(answer(&mut modes, set), "");
        assert_eq!(
            answer(&mut modes, "\x1b]10;?;?\x07\x1b]4;1;?\x07"),
            "^]10;rgb:a0a0/b0b0/c0c0^\\^]11;rgb:ffff/8888/0000^\\^]4;1;rgb:1212/ffff/0000^\\"
        );
        let mut out = String::new();
        modes.restore(&mut out);
        assert_eq!(
            out,
            "\x1b]4;1;rgb:12/ff/00\x1b\\\x1b]10;rgb:a0/b0/c0\x1b\\\x1b]11;rgb:ff/88/00\x1b\\"
        );
        answer(&mut modes, "\x1b]104\x07\x1b]110\x07\x1b]111\x07");
        out.clear();
        modes.restore(&mut out);
        assert_eq!(out, "");
        for bad in [
            "rgb:1/2",
            "rgb:12/3/4",
            "#12345",
            "red",
            "#ééé",
            "rgb:é/é/é",
            "#-1-1-1",
        ] {
            assert_eq!(parse_colour(bad), None, "{bad}");
        }
    }

    #[test]
    fn modes_nobody_knows_yet_come_back_within_a_bound() {
        let mut modes = Modes::default();
        answer(&mut modes, "\x1b[?2048;2031;2048h\x1b[?2031l\x1b[?1049;3h");
        assert_eq!(modes.other, [2048]);
        for mode in 3000..4000 {
            answer(&mut modes, &format!("\x1b[?{mode}h"));
        }
        assert_eq!((modes.other.len(), modes.other[255]), (OTHER, 3999));
        let mut out = String::new();
        modes.restore(&mut out);
        assert!(out.ends_with("\x1b[?3999h"));
        answer(&mut modes, "\x1b[!p");
        assert!(modes.other.is_empty());
    }

    #[test]
    fn modes_come_back_and_resets_clear_them() {
        let restored = |modes: &Modes| {
            let mut out = String::new();
            modes.restore(&mut out);
            out.replace('\x1b', "^")
        };
        let mut modes = Modes::default();
        let set = "\x1b=\x1b[5 q\x1b[?1000;1002;1006;1004;2004;45h\x1b[?12l\x1b]0;hi\x07\
            \x1b]7;file://h/tmp\x07\x1b]8;id=1;https://a.b/c;d\x07\x1b[?2026h";
        answer(&mut modes, set);
        let all = "^]2;hi^\\^]7;file://h/tmp^\\^=^[5 q^[?12l^[?45h^[?1002h^[?1006h^[?1004h\
            ^[?2004h^]8;id=1;https://a.b/c;d^\\^[?2026h";
        assert_eq!(restored(&modes), all);
        assert_eq!(answer(&mut modes, "\x1b[?1000$p"), "^[?1000;2$y");
        assert_eq!(answer(&mut modes, "\x1b[?1002$p"), "^[?1002;1$y");
        answer(&mut modes, "\x1b[!p");
        assert_eq!(
            restored(&modes),
            "^]2;hi^\\^]7;file://h/tmp^\\^[?12l^[?1002h^[?1006h^]8;id=1;https://a.b/c;d^\\"
        );
        answer(&mut modes, "\x1bc");
        assert_eq!(restored(&modes), "^]2;hi^\\^]7;file://h/tmp^\\^[?12l");
        answer(&mut modes, "\x1b]8;;https://a.b\x07\x1b]8;;\x07");
        assert!(!restored(&modes).contains("]8;"));
        // Text that could end its own string is not repeated.
        answer(&mut modes, &format!("\x1b]2;{}\x07", "é".repeat(5000)));
        assert!(restored(&modes).len() < 3 * TEXT);
    }
}
