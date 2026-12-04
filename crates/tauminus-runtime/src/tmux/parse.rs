// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Reads the output of the scan script into [`ScanFacts`].
//!
//! Rules, each tested:
//!
//! 1. Output over 8 MiB or 20 000 lines, or marked truncated, is
//!    [`Reason::Overflow`] before any line is read and whatever the exit
//!    status. (The use case checks first; this is the same rule again.)
//! 2. The exit status and the `#end` trailer must agree, and the trailer must
//!    be the last line. Exit 0 with kind `ok` is a listing, with `absent` it
//!    is tmux not installed. Exit 1 with kind `noserver` is "no server
//!    running" and holds no record. Every other status is
//!    [`Reason::RuntimeFailed`]; a contradiction is [`Reason::BadOutput`].
//! 3. A line that has no valid shape is skipped and counted. A valid line
//!    that contradicts another (two sessions with one id, two server
//!    instances) is [`Reason::BadOutput`]: a scan never guesses which is true.
//! 4. A name is shown through `tauminus_cli::shown` (no control, bidi or
//!    zero-width character), cut to 128 characters, and falls back to the
//!    session id when nothing is left. Only ids, numbers and these two kinds
//!    of text are kept; no reason holds any of it.
//!
//! Cost: O(L) for L lines, with one hash map per record kind.

use std::collections::{HashMap, HashSet};

use tauminus_app::inventory::{
    MAX_LINES, MAX_NAME_CHARS, MAX_OUTPUT, MAX_PANES_PER_WINDOW, PaneRecord, Reason, RuntimeFact,
    RuntimeState, ScanFacts, SessionRecord,
};
use tauminus_app::ports::ExecOutput;
use tauminus_domain::{
    DiscoveredSession, HostRef, MAX_PATH, OsFamily, RuntimeId, RuntimeInstance, RuntimeKind,
    SessionKey, TmuxVersion, Window,
};

const MARK_WINDOWS: &str = "=W=";
const MARK_PANES: &str = "=P=";

/// What the trailer says about how tmux ended.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Ok,
    Absent,
    NoServer,
    Error,
}

struct Trailer {
    status: i32,
    kind: Kind,
}

/// A line sorted into the section it was found in.
struct Record<'a> {
    tag: u8,
    text: &'a str,
}

struct Scan<'a> {
    version: Option<&'a str>,
    trailer: Option<Trailer>,
    records: Vec<Record<'a>>,
    skipped: u32,
}

pub(super) fn parse(
    host: &HostRef,
    family: OsFamily,
    output: &ExecOutput,
) -> Result<ScanFacts, Reason> {
    if output.truncated
        || output.stdout.len() > MAX_OUTPUT
        || output.stdout.split(|b| *b == b'\n').count() > MAX_LINES + 1
    {
        return Err(Reason::Overflow);
    }
    let scan = sort_lines(&output.stdout)?;
    let version = scan.version.and_then(version_token);
    let runtime = |state| RuntimeFact {
        kind: RuntimeKind::Tmux,
        state,
        version: version.clone(),
    };
    let status = output.code.ok_or(Reason::RuntimeFailed)?;
    match (status, scan.trailer.as_ref()) {
        (0 | 1, Some(trailer)) if trailer.status != status => Err(Reason::BadOutput),
        (0, Some(Trailer { kind: Kind::Ok, .. })) => listing(host, family, &scan, &runtime),
        (
            0,
            Some(Trailer {
                kind: Kind::Absent, ..
            }),
        ) if scan.records.is_empty() => Ok(ScanFacts {
            runtimes: vec![RuntimeFact {
                kind: RuntimeKind::Tmux,
                state: RuntimeState::Absent,
                version: None,
            }],
            sessions: Vec::new(),
            skipped: scan.skipped,
        }),
        (
            1,
            Some(Trailer {
                kind: Kind::NoServer,
                ..
            }),
        ) if scan.records.is_empty() => Ok(ScanFacts {
            runtimes: vec![runtime(RuntimeState::NotRunning)],
            sessions: Vec::new(),
            skipped: scan.skipped,
        }),
        (
            _,
            Some(Trailer {
                kind: Kind::Error, ..
            })
            | None,
        ) if status != 0 => Err(Reason::RuntimeFailed),
        (0 | 1, _) => Err(Reason::BadOutput),
        _ => Err(Reason::RuntimeFailed),
    }
}

/// Splits the output into control lines and records, and counts what has no
/// shape. Errors on a repeated or misplaced control line.
fn sort_lines(stdout: &[u8]) -> Result<Scan<'_>, Reason> {
    let mut scan = Scan {
        version: None,
        trailer: None,
        records: Vec::new(),
        skipped: 0,
    };
    // 0: sessions, 1: windows, 2: panes.
    let mut section = 0_u8;
    for raw in stdout.split(|b| *b == b'\n') {
        if raw.is_empty() {
            continue;
        }
        if scan.trailer.is_some() {
            // Anything after the trailer: the output is not what the script wrote.
            return Err(Reason::BadOutput);
        }
        let Ok(line) = std::str::from_utf8(raw) else {
            scan.skipped = scan.skipped.saturating_add(1);
            continue;
        };
        if let Some(control) = line.strip_prefix('#') {
            control_line(&mut scan, control)?;
        } else if line == MARK_WINDOWS || line == MARK_PANES {
            let wanted = if line == MARK_WINDOWS { 1 } else { 2 };
            if section + 1 != wanted {
                return Err(Reason::BadOutput);
            }
            section = wanted;
        } else {
            let tag = line.as_bytes()[0];
            let fits = match section {
                0 => matches!(tag, b'S' | b'D'),
                1 => tag == b'W',
                _ => matches!(tag, b'P' | b'Q'),
            };
            if fits && line.as_bytes().get(1) == Some(&b' ') {
                scan.records.push(Record {
                    tag,
                    text: &line[2..],
                });
            } else {
                scan.skipped = scan.skipped.saturating_add(1);
            }
        }
    }
    Ok(scan)
}

fn control_line<'a>(scan: &mut Scan<'a>, control: &'a str) -> Result<(), Reason> {
    if let Some(text) = control.strip_prefix("version\t") {
        if scan.version.replace(text).is_some() {
            return Err(Reason::BadOutput);
        }
    } else if let Some(rest) = control.strip_prefix("end\t") {
        let (status, kind) = rest.split_once('\t').ok_or(Reason::BadOutput)?;
        let status = number::<u64>(status)
            .and_then(|n| i32::try_from(n).ok())
            .ok_or(Reason::BadOutput)?;
        let kind = match kind {
            "ok" => Kind::Ok,
            "absent" => Kind::Absent,
            "noserver" => Kind::NoServer,
            "error" => Kind::Error,
            _ => return Err(Reason::BadOutput),
        };
        scan.trailer = Some(Trailer { status, kind });
    } else {
        scan.skipped = scan.skipped.saturating_add(1);
    }
    Ok(())
}

/// `tmux 3.4`, `tmux next-3.5`, `tmux 3.2a` as the token after the name.
fn version_token(text: &str) -> Option<String> {
    let token = text.strip_prefix("tmux ")?.trim();
    let shaped = !token.is_empty()
        && token.len() <= 32
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_'));
    (shaped && TmuxVersion::parse(token).is_some()).then(|| token.to_owned())
}

/// A canonical unsigned number: digits only, no sign, no leading zero.
fn number<T: std::str::FromStr>(text: &str) -> Option<T> {
    let digits = !text.is_empty()
        && text.len() <= 20
        && text.bytes().all(|b| b.is_ascii_digit())
        && (text.len() == 1 || !text.starts_with('0'));
    if digits { text.parse().ok() } else { None }
}

/// `$3`, `@2` or `%7`: the prefix and a canonical number.
fn id_of(prefix: char, text: &str) -> Option<&str> {
    let digits = text.strip_prefix(prefix)?;
    number::<u64>(digits).map(|_| text)
}

/// A name as it is shown: no control, bidi or zero-width character, at most
/// 128 characters.
fn shown_name(text: &str) -> String {
    tauminus_cli::shown(text, MAX_NAME_CHARS)
}

/// A directory the host wrote: kept only when it is shown as it is, so no
/// control or hidden character can ride in it, and fits the path limit.
fn directory(text: &str) -> Option<String> {
    let usable =
        !text.is_empty() && text.len() <= MAX_PATH && tauminus_cli::shown(text, usize::MAX) == text;
    usable.then(|| text.to_owned())
}

struct Pane<'a> {
    id: &'a str,
    pid: u32,
    dead: bool,
    current: Option<String>,
    start: Option<String>,
}

struct Win<'a> {
    index: u32,
    /// `#{window_panes}`: how many panes tmux says the window has.
    declared: u32,
    name: String,
    panes: Vec<Pane<'a>>,
}

struct Sess<'a> {
    id: &'a str,
    /// `#{session_windows}`: how many windows tmux says the session has.
    declared: u32,
    name: String,
    witness: u64,
    attached: u32,
    path: Option<String>,
    windows: Vec<Win<'a>>,
}

fn listing(
    host: &HostRef,
    family: OsFamily,
    scan: &Scan<'_>,
    runtime: &dyn Fn(RuntimeState) -> RuntimeFact,
) -> Result<ScanFacts, Reason> {
    let mut skipped = scan.skipped;
    let (instance, mut sessions) = read_sessions(scan, &mut skipped)?;
    let Some(instance) = instance else {
        // No `S` line at all under exit 0: not an empty list.
        return Err(Reason::BadOutput);
    };
    attach(scan, &mut sessions, &mut skipped)?;
    let records = sessions
        .into_iter()
        .map(|s| {
            let key = SessionKey::new(
                host.clone(),
                instance.clone(),
                RuntimeId::parse(s.id).map_err(|_| Reason::BadOutput)?,
            );
            Ok(record(key, family, s))
        })
        .collect::<Result<Vec<_>, Reason>>()?;
    Ok(ScanFacts {
        runtimes: vec![runtime(RuntimeState::Running)],
        sessions: records,
        skipped,
    })
}

/// The `S` lines: one record each, all from one server instance.
fn read_sessions<'a>(
    scan: &Scan<'a>,
    skipped: &mut u32,
) -> Result<(Option<RuntimeInstance>, Vec<Sess<'a>>), Reason> {
    let mut instance: Option<RuntimeInstance> = None;
    let mut sessions: Vec<Sess<'a>> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for record in scan.records.iter().filter(|r| r.tag == b'S') {
        let parts: Vec<&str> = record.text.splitn(7, ' ').collect();
        let parsed = (|| {
            let [pid, start, id, created, windows, attached, name] = parts[..] else {
                return None;
            };
            let pid = number::<u32>(pid).filter(|n| *n > 0)?;
            let start = number::<u64>(start).filter(|n| *n > 0)?;
            let created = number::<u64>(created).filter(|n| *n > 0)?;
            let attached = number::<u32>(attached)?;
            let windows = number::<u32>(windows)?;
            Some((
                RuntimeInstance::tmux(pid, start),
                id_of('$', id)?,
                (created, attached, windows),
                name,
            ))
        })();
        let Some((this, id, (witness, attached, declared), name)) = parsed else {
            *skipped = skipped.saturating_add(1);
            continue;
        };
        if instance.as_ref().is_some_and(|known| *known != this) {
            return Err(Reason::BadOutput);
        }
        instance = Some(this);
        if !seen.insert(id) {
            return Err(Reason::BadOutput);
        }
        let name = shown_name(name);
        sessions.push(Sess {
            id,
            declared,
            name: if name.is_empty() { id.to_owned() } else { name },
            witness,
            attached,
            path: None,
            windows: Vec::new(),
        });
    }
    Ok((instance, sessions))
}

/// The sessions, windows and panes found so far, by id, and the lines that
/// found no place.
struct Tree<'a, 'b> {
    sessions: &'b mut [Sess<'a>],
    session_at: HashMap<&'a str, usize>,
    window_at: HashMap<(&'a str, &'a str), (usize, usize)>,
    pane_at: HashMap<&'a str, (usize, usize, usize)>,
    skipped: &'b mut u32,
}

impl<'a> Tree<'a, '_> {
    fn skip(&mut self) {
        *self.skipped = self.skipped.saturating_add(1);
    }

    /// `D <session id> <path>`.
    fn path(&mut self, text: &'a str) -> Result<(), Reason> {
        let Some(&s) = text
            .split_once(' ')
            .and_then(|(id, _)| self.session_at.get(id))
        else {
            self.skip();
            return Ok(());
        };
        if self.sessions[s].path.is_some() {
            return Err(Reason::BadOutput);
        }
        self.sessions[s].path = text.split_once(' ').and_then(|(_, path)| directory(path));
        Ok(())
    }

    /// `W <session id> <window id> <index> <panes> <name>`.
    fn window(&mut self, text: &'a str) -> Result<(), Reason> {
        let parts: Vec<&str> = text.splitn(5, ' ').collect();
        let [sid, wid, index, panes, name] = parts[..] else {
            self.skip();
            return Ok(());
        };
        let (Some(&s), Some(wid), Some(index), Some(declared)) = (
            self.session_at.get(sid),
            id_of('@', wid),
            number::<u32>(index),
            number::<u32>(panes),
        ) else {
            self.skip();
            return Ok(());
        };
        let at = (s, self.sessions[s].windows.len());
        if self.window_at.insert((sid, wid), at).is_some() {
            return Err(Reason::BadOutput);
        }
        self.sessions[s].windows.push(Win {
            index,
            declared,
            name: shown_name(name),
            panes: Vec::new(),
        });
        Ok(())
    }

    /// `P <session id> <window id> <pane id> <pid> <dead> <path>`.
    fn pane(&mut self, text: &'a str) -> Result<(), Reason> {
        let parts: Vec<&str> = text.splitn(6, ' ').collect();
        let [sid, wid, pane, pid, dead, path] = parts[..] else {
            self.skip();
            return Ok(());
        };
        let dead = match dead {
            "0" => Some(false),
            "1" => Some(true),
            _ => None,
        };
        let (Some(&(s, w)), Some(pane), Some(pid), Some(dead)) = (
            self.window_at.get(&(sid, wid)),
            id_of('%', pane),
            number::<u32>(pid),
            dead,
        ) else {
            self.skip();
            return Ok(());
        };
        let p = self.sessions[s].windows[w].panes.len();
        if p >= MAX_PANES_PER_WINDOW {
            self.skip();
            return Ok(());
        }
        if self.pane_at.insert(pane, (s, w, p)).is_some() {
            return Err(Reason::BadOutput);
        }
        self.sessions[s].windows[w].panes.push(Pane {
            id: pane,
            pid,
            dead,
            current: directory(path),
            start: None,
        });
        Ok(())
    }

    /// `Q <pane id> <path>`.
    fn start(&mut self, text: &'a str) -> Result<(), Reason> {
        let Some((pane, path)) = text.split_once(' ') else {
            self.skip();
            return Ok(());
        };
        let Some(&(s, w, p)) = self.pane_at.get(pane) else {
            self.skip();
            return Ok(());
        };
        let pane = &mut self.sessions[s].windows[w].panes[p];
        // A second start directory for one pane contradicts the first.
        if pane.start.is_some() {
            return Err(Reason::BadOutput);
        }
        pane.start = directory(path);
        Ok(())
    }
}

/// Hangs the `D`, `W`, `P` and `Q` lines on their session, window and pane.
fn attach<'a>(scan: &Scan<'a>, sessions: &mut [Sess<'a>], skipped: &mut u32) -> Result<(), Reason> {
    let session_at = sessions
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id, i))
        .collect();
    let mut tree = Tree {
        sessions,
        session_at,
        window_at: HashMap::new(),
        pane_at: HashMap::new(),
        skipped,
    };
    for record in scan.records.iter().filter(|r| r.tag != b'S') {
        match record.tag {
            b'D' => tree.path(record.text)?,
            b'W' => tree.window(record.text)?,
            b'P' => tree.pane(record.text)?,
            _ => tree.start(record.text)?,
        }
    }
    // A listing that holds more windows or panes than tmux counted for them
    // holds lines the script did not write.
    let over =
        |count: usize, declared: u32| count > usize::try_from(declared).unwrap_or(usize::MAX);
    let excess = tree.sessions.iter().any(|s| {
        over(s.windows.len(), s.declared)
            || s.windows.iter().any(|w| over(w.panes.len(), w.declared))
    });
    if excess {
        return Err(Reason::BadOutput);
    }
    Ok(())
}

fn record(key: SessionKey, family: OsFamily, mut s: Sess<'_>) -> SessionRecord {
    s.windows.sort_by_key(|w| w.index);
    let mut panes = Vec::new();
    let windows = s
        .windows
        .iter()
        .map(|w| {
            // A window has no start directory of its own in tmux: the first
            // pane's, or the one the session started in.
            let start_dir = w
                .panes
                .iter()
                .find_map(|p| p.start.clone())
                .or_else(|| s.path.clone());
            let current_dir = w.panes.first().and_then(|p| p.current.clone());
            panes.extend(w.panes.iter().map(|p| PaneRecord {
                window: w.index,
                id: p.id.to_owned(),
                pid: p.pid,
                dead: p.dead,
                start_dir: p.start.clone().or_else(|| s.path.clone()),
                current_dir: p.current.clone(),
            }));
            Window {
                index: w.index,
                name: if w.name.is_empty() {
                    w.index.to_string()
                } else {
                    w.name.clone()
                },
                start_dir,
                current_dir,
            }
        })
        .collect();
    SessionRecord {
        session: DiscoveredSession {
            key,
            name: s.name,
            os: family,
            home: None,
            windows,
        },
        witness: s.witness,
        attached: s.attached,
        panes,
    }
}
