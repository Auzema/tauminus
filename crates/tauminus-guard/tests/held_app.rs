// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The app's own side of a held session against the real helper: an app
//! starts shells, goes away without a word, and the next one finds them.
#![cfg(unix)]
#![expect(
    clippy::disallowed_methods,
    reason = "the tests wait for other processes on their own threads"
)]

use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use tauminus_app::agents::AgentSessions;
use tauminus_app::held::{DialError, Dialled, HeldSession, HolderDial, attach};
use tauminus_app::ports::{
    BoxFuture, Foreground, HeldAgent, HeldNote, KeptShells, KeptState, LaunchError, OutputSink,
    PtyLauncher, Repaint, SinkClosed, TerminalEvent, TerminalInput, TerminalStream,
};
use tauminus_app::{FIRST_VIEW, LocalShells, ScreenSnapshot, SessionConfig, SessionManager};
use tauminus_domain::agent_launch::{AgentCli, LaunchToken};
use tauminus_domain::agent_status::{Activity, HostTime, InputKind};
use tauminus_domain::hold::{
    Attached, Decoder, Details, Frame, Greeting, HeldId, Hello, Info, Launch, MAX_CHUNK, Nonce,
    RING, Resume, Role, Secret, SessionState, Side, VERSIONS,
};
use tauminus_domain::osc_status::{StatusChange, StatusState};
use tauminus_domain::{HostRef, LocalShell, SessionId, TerminalSize};
use tauminus_pty::held::HeldPtyLauncher;
use tauminus_pty::{IntegratedPtyLauncher, ShellIntegration};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, ReadBuf};
use tokio::net::UnixStream;

const GUARD: &str = env!("CARGO_BIN_EXE_tauminus-guard");
const SOON: Duration = Duration::from_secs(30);

fn eventually<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + SOON;
    loop {
        if let Some(found) = check() {
            return found;
        }
        assert!(Instant::now() < until, "{what} did not happen");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A home folder. What a failed test left running ends with it.
struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        let mut name = [0_u8; 6];
        io::Read::read_exact(&mut std::fs::File::open("/dev/urandom").unwrap(), &mut name).unwrap();
        let name = name
            .iter()
            .fold(String::new(), |all, b| format!("{all}{b:02x}"));
        let root = PathBuf::from("/tmp").join(format!("ta-{name}"));
        std::fs::create_dir(&root).unwrap();
        Self(root.canonicalize().unwrap())
    }

    /// The folder with the holders' files.
    fn folder(&self) -> PathBuf {
        let top = self.0.join(".tauminus/hold");
        if cfg!(target_os = "macos") {
            return top;
        }
        // Below it is one for this machine, once there was a holder.
        let mut below = std::fs::read_dir(&top).into_iter().flatten().flatten();
        below.next().map_or(top, |machine| machine.path())
    }

    fn holder(&self, id: SessionId) -> i32 {
        let record = std::fs::read(self.folder().join(format!("{}.json", id.hex()))).unwrap();
        let record: serde_json::Value = serde_json::from_slice(&record).unwrap();
        i32::try_from(record["holder"].as_i64().unwrap()).unwrap()
    }

    fn signal(&self, id: SessionId, signal: nix::sys::signal::Signal) {
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(self.holder(id)), signal).unwrap();
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let Ok(files) = std::fs::read_dir(self.folder()) else {
            return;
        };
        for file in files.flatten().map(|file| file.path()) {
            if let Some(id) = file.file_stem().and_then(|name| name.to_str())
                && file.extension().is_some_and(|end| end == "json")
            {
                let _ = std::process::Command::new(GUARD)
                    .args(["hold-stop", "--folder"])
                    .arg(self.folder())
                    .arg(id)
                    .output();
            }
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Exit(Option<u32>);

/// What one view got.
#[derive(Default)]
struct Seen {
    text: String,
    /// All bytes that came, also those a new screen replaced.
    came: usize,
    answered: bool,
    exit: Option<Exit>,
    lost: bool,
    /// Whole screens, each in place of what the view showed.
    screens: usize,
}

impl Seen {
    fn push(&mut self, text: &str) {
        self.text.push_str(text);
        self.came += text.len();
    }
}

#[derive(Clone, Default)]
struct View(Arc<Mutex<Seen>>);

impl View {
    fn wait(&self, words: &str) {
        eventually(words, || {
            self.0.lock().unwrap().text.contains(words).then_some(())
        });
    }
}

impl OutputSink for View {
    fn send_output(&self, _at: u64, batch: Vec<u8>) -> Result<(), SinkClosed> {
        let text = String::from_utf8_lossy(&batch).into_owned();
        self.0.lock().unwrap().push(&text);
        Ok(())
    }

    fn send_exit(&self, code: Option<u32>) {
        self.0.lock().unwrap().exit = Some(Exit(code));
    }

    fn send_lost(&self) {
        self.0.lock().unwrap().lost = true;
    }

    fn send_screen(&self, _at: u64, snapshot: ScreenSnapshot) -> bool {
        let mut seen = self.0.lock().unwrap();
        if let Some(above) = snapshot.above {
            if above.fresh {
                seen.text.clear();
                seen.screens += 1;
            }
            seen.push(&above.rows);
        }
        seen.push(&snapshot.contents);
        true
    }

    fn send_answered(&self) {
        self.0.lock().unwrap().answered = true;
    }
}

/// One run of the app. Dropping it ends its tasks as a killed app's end.
struct App {
    runtime: tokio::runtime::Runtime,
    launcher: Arc<HeldPtyLauncher>,
    sessions: Arc<SessionManager>,
    shells: LocalShells,
}

const KEY: [u8; 32] = [7; 32];

fn launcher(home: &Path, helper: Option<&'static str>, key: [u8; 32]) -> HeldPtyLauncher {
    launcher_with(home, helper, key, Launch::HISTORY)
}

fn launcher_with(
    home: &Path,
    helper: Option<&'static str>,
    key: [u8; 32],
    history: u32,
) -> HeldPtyLauncher {
    HeldPtyLauncher::new(
        IntegratedPtyLauncher::new(ShellIntegration::new(home.join("integration"))),
        home,
        Arc::new(move || helper.map(PathBuf::from)),
        Arc::new(move || Ok(Secret::from_bytes(key))),
        Arc::new(move |_| history),
    )
    .unwrap()
}

impl App {
    fn start(home: &Home) -> Self {
        Self::with(launcher(&home.0, Some(GUARD), KEY))
    }

    fn with(launcher: HeldPtyLauncher) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let launcher = Arc::new(launcher);
        let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
        let shells = LocalShells::new(launcher.clone(), Arc::clone(&sessions));
        Self {
            runtime,
            launcher,
            sessions,
            shells,
        }
    }

    /// Runs on a blocking thread, as the desktop's commands do.
    fn blocking<T: Send + 'static>(&self, job: impl FnOnce() -> T + Send + 'static) -> T {
        self.runtime
            .block_on(async { tokio::task::spawn_blocking(job).await.unwrap() })
    }

    fn try_open(&self, shell: LocalShell) -> Result<(SessionId, View), LaunchError> {
        self.try_open_at(shell, TerminalSize::default())
    }

    fn try_open_at(
        &self,
        shell: LocalShell,
        size: TerminalSize,
    ) -> Result<(SessionId, View), LaunchError> {
        let slot = self.sessions.reserve().unwrap().with_size(size);
        let id = slot.id();
        let launcher = Arc::clone(&self.launcher);
        let stream =
            self.blocking(move || launcher.launch_kept(id, &shell, size, &HeldNote::default()))?;
        let view = View::default();
        let _in_runtime = self.runtime.enter();
        let opened = self.sessions.attach(
            slot,
            stream,
            view.clone(),
            tauminus_domain::SessionMeta::local(),
        );
        assert_eq!(opened, id);
        Ok((id, view))
    }

    fn open(&self, script: &str) -> (SessionId, View) {
        self.try_open(sh(script)).unwrap()
    }

    /// Gives the ids of those that still run.
    fn restore(&self) -> Vec<SessionId> {
        let (shells, launcher) = (self.shells.clone(), Arc::clone(&self.launcher));
        self.blocking(move || shells.restore(&*launcher, None));
        let all = self.sessions.list().into_iter();
        all.filter(|one| one.end.is_none())
            .map(|one| one.id)
            .collect()
    }

    fn show(&self, id: SessionId) -> View {
        self.show_numbered(id).0
    }

    /// Also gives the number that the view acknowledges with.
    fn show_numbered(&self, id: SessionId) -> (View, u32) {
        let view = View::default();
        let attached = self
            .runtime
            .block_on(self.sessions.attach_view(id, view.clone()))
            .unwrap();
        (view, attached.view)
    }

    /// Waits for `words` in a view that says what it showed, as the page does:
    /// the program waits for a view that does not.
    fn read_until(&self, id: SessionId, view: &View, number: u32, words: &str) -> String {
        let mut shown = 0;
        eventually(words, || {
            let (text, came) = {
                let seen = view.0.lock().unwrap();
                (seen.text.clone(), seen.came)
            };
            if came > shown {
                self.sessions.acknowledge(id, number, came - shown).unwrap();
                shown = came;
            }
            text.contains(words).then_some(text)
        })
    }

    fn write(&self, id: SessionId, words: &str) {
        self.runtime
            .block_on(self.sessions.write(id, words.as_bytes().to_vec()))
            .unwrap();
    }

    fn kept(&self) -> Vec<(SessionId, KeptState)> {
        let launcher = Arc::clone(&self.launcher);
        let list = self.blocking(move || launcher.list()).unwrap();
        list.into_iter().map(|one| (one.id, one.state)).collect()
    }
}

fn sh(script: &str) -> LocalShell {
    LocalShell {
        program: Some("/bin/sh".into()),
        args: vec!["-c".into(), script.into()],
        ..LocalShell::default()
    }
}

#[test]
fn the_next_app_goes_on_with_a_shell() {
    let home = Home::new();
    let first = App::start(&home);
    let (id, view) = first.open("read a; echo got=$a; read b; echo both=$a$b; exit 3");
    first.write(id, "one\n");
    view.wait("got=one");
    assert!(view.0.lock().unwrap().answered);
    // A pane may show what came before this shell, which a screen replaces.
    assert_eq!(view.0.lock().unwrap().screens, 0);
    drop(first);

    let second = App::start(&home);
    assert_eq!(second.restore(), [id]);
    let listed = second.sessions.list();
    assert!(listed.len() == 1 && listed[0].outlives && listed[0].end.is_none());
    let view = second.show(id);
    view.wait("got=one");
    assert!(view.0.lock().unwrap().answered);
    second.write(id, "two\n");
    view.wait("both=onetwo");
    let code = eventually("the exit", || view.0.lock().unwrap().exit);
    assert_eq!(code, Exit(Some(3)));
    eventually("nothing left", || second.kept().is_empty().then_some(()));
}

/// As when the first look failed: what this app opened meanwhile, and what it
/// went on with, is listed too.
#[test]
fn another_look_leaves_the_sessions_of_this_app_alone() {
    let home = Home::new();
    let echo = "while read a; do echo got=$a; \
                [ $a = flood ] && seq 1 300000 && echo over; done";
    let first = App::start(&home);
    let (old, view) = first.open(echo);
    first.write(old, "one\n");
    view.wait("got=one");
    drop(first);

    let app = App::start(&home);
    let (new, opened) = app.open(echo);
    let mut both = [old, new];
    both.sort_by_key(|id| id.get());
    let mut last = None;
    for look in 0..2 {
        let mut found = app.restore();
        found.sort_by_key(|id| id.get());
        assert_eq!(found, both);
        let (kept, number) = app.show_numbered(old);
        for (id, view) in [(old, &kept), (new, &opened)] {
            app.write(id, &format!("look{look}\n"));
            view.wait(&format!("got=look{look}"));
        }
        last = Some((kept, number));
    }
    app.restore();
    // Taken up twice, the page would confirm to one connection what the other
    // had sent it, and the other would stop.
    let (kept, number) = last.unwrap();
    for (id, view, number) in [(old, &kept, number), (new, &opened, FIRST_VIEW)] {
        app.write(id, "flood\n");
        app.read_until(id, view, number, "over");
    }
}

/// The numbered lines of `view` go up to `last` without a gap or a double.
/// `whole`: from the first one. It may get more than its holder keeps, as the
/// holder can still be reading what the program wrote.
fn shows_the_last(last: usize, whole: bool, app: &App, id: SessionId) {
    let (view, number) = app.show_numbered(id);
    eventually("the scrollback", || {
        let text = view.0.lock().unwrap().text.clone();
        (text.matches("-abcdefghij").count() > 100).then_some(())
    });
    let text = app.read_until(id, &view, number, "all out");
    // The screen may end within a line, and what is written next goes on there.
    let mut parts = text.split("\x1b[");
    let mut plain = parts.next().unwrap().to_owned();
    for part in parts {
        let end = part.find(|c: char| ('@'..='~').contains(&c)).unwrap();
        plain.push_str(&part[end + 1..]);
    }
    let text = plain;
    let numbers: Vec<usize> = text
        .match_indices("-abcdefghij")
        .map(|(at, _)| text[at - 5..at].parse().unwrap())
        .collect();
    let first = numbers[0];
    assert!(
        numbers.iter().copied().eq(first..=last),
        "{} lines from {first}",
        numbers.len()
    );
    assert_eq!(first == 1, whole);
    assert!(numbers.len() > 9_000, "{} lines", numbers.len());
    assert_eq!(text.contains("earlier lines were not kept"), !whole);
}

/// 40,000 lines and 3 MiB: more than the default keeps, in lines and in bytes.
#[test]
fn the_next_app_shows_as_much_history_as_was_set() {
    const LINES: usize = 40_000;
    let script = format!(
        "awk 'BEGIN {{ for (n = 1; n <= {LINES}; n++) \
         printf \"n%05d-{}\\n\", n }}'; echo all out; exec sleep 1000",
        "abcdefghij".repeat(7)
    );
    for (history, whole) in [(Launch::HISTORY, false), (Launch::MAX_HISTORY, true)] {
        let home = Home::new();
        let app = App::with(launcher_with(&home.0, Some(GUARD), KEY, history));
        let size = TerminalSize::new(100, 30).unwrap();
        let (id, view) = app.try_open_at(sh(&script), size).unwrap();
        app.read_until(id, &view, FIRST_VIEW, "all out");
        drop((app, view));
        let app = App::start(&home);
        app.restore();
        // The screen comes first, then all of it.
        shows_the_last(LINES, whole, &app, id);
        // A page that loads again has nothing, and gets all of it once more.
        shows_the_last(LINES, whole, &app, id);
        app.sessions.close(id).unwrap();
        eventually("nothing left", || app.kept().is_empty().then_some(()));
    }
}

#[test]
fn a_full_screen_program_comes_back_whole() {
    let home = Home::new();
    let app = App::start(&home);
    // Not the size a session has before its window says one.
    let size = TerminalSize::new(90, 38).unwrap();
    let script = concat!(
        "trap 'echo RESIZED' WINCH; printf '\\033[?1049h\\033[H\\033[2JTOP-ROW",
        "\\033[37;1Hrow-37\\033[38;1HLAST-ROW\\033[5;5H'; while :; do sleep 0.05; done",
    );
    let (id, view) = app.try_open_at(sh(script), size).unwrap();
    view.wait("LAST-ROW");
    drop(app);
    let app = App::start(&home);
    app.restore();
    let view = app.show(id);
    view.wait("TOP-ROW");
    std::thread::sleep(Duration::from_millis(300));
    let text = view.0.lock().unwrap().text.clone();
    assert!(
        text.contains("row-37") && text.contains("LAST-ROW"),
        "{text:?}"
    );
    assert!(!text.contains("RESIZED"), "{text:?}");
}

#[test]
fn a_shell_that_ended_meanwhile_says_how() {
    let home = Home::new();
    let first = App::start(&home);
    let (id, view) = first.open("echo up; sleep 1; echo last words; exit 7");
    view.wait("up");
    drop((first, view));
    std::thread::sleep(Duration::from_millis(1500));

    let second = App::start(&home);
    // Its end may be known before anyone asks.
    second.restore();
    assert_eq!(second.sessions.list().len(), 1);
    let view = second.show(id);
    view.wait("last words");
    let code = eventually("the exit", || view.0.lock().unwrap().exit);
    assert_eq!(code, Exit(Some(7)));
    eventually("nothing left", || second.kept().is_empty().then_some(()));
    drop(second);
    assert_eq!(App::start(&home).restore(), []);
}

#[test]
fn closing_a_tab_ends_its_program() {
    let home = Home::new();
    let app = App::start(&home);
    let (id, view) = app.open("echo up; exec sleep 1000");
    view.wait("up");
    app.sessions.close(id).unwrap();
    eventually("nothing left", || app.kept().is_empty().then_some(()));
}

#[test]
fn quitting_for_good_ends_everything_that_was_kept() {
    let home = Home::new();
    let app = App::start(&home);
    let views: Vec<_> = [
        "echo up; exec sleep 1000",
        "trap '' HUP TERM; echo up; while :; do sleep 0.1; done",
        "echo up; read a",
    ]
    .into_iter()
    .map(|script| app.open(script))
    .collect();
    for (_, view) in &views {
        view.wait("up");
    }
    // One nobody looks at, from the app before.
    drop((views, app));
    let app = App::start(&home);
    let all = app.restore();
    assert_eq!(all.len(), 3);
    let began = Instant::now();
    // One that the question did not name goes on.
    let (other, view) = app.open("echo up; read a");
    view.wait("up");
    app.runtime.block_on(app.sessions.close_outliving(&all));
    // The app exits right after this.
    assert!(began.elapsed() < Duration::from_secs(4));
    drop((view, app));
    let app = App::start(&home);
    eventually("one left", || (app.kept().len() == 1).then_some(()));
    assert_eq!(app.restore(), [other]);
}

fn agent_note() -> HeldNote {
    HeldNote {
        agent: Some(HeldAgent::new(
            &LaunchToken::from_bytes([7; 16]),
            AgentCli::Codex,
            None,
            None,
            None,
        )),
        full_access: false,
    }
}

/// The passive observer looks at a kept shell as at any other (ADR 0051), also
/// after the app started again.
#[cfg(target_os = "linux")]
#[test]
fn the_observer_can_look_at_a_kept_shell() {
    use tauminus_app::ports::{ForegroundRead, Unavailable};
    let home = Home::new();
    let first = App::start(&home);
    let probe = tauminus_pty::local_probe();
    let keep = |id: u128, typed: bool, note: HeldNote| {
        let launcher = Arc::clone(&first.launcher);
        let shell = LocalShell {
            typed,
            ..sh("echo up; read a; sleep 60; read b")
        };
        let id = SessionId::new(id);
        let start = move || launcher.launch_kept(id, &shell, TerminalSize::default(), &note);
        first.blocking(start).unwrap()
    };
    let mut typed = keep(1, true, HeldNote::default());
    let root = typed.terminator.probe_root().unwrap();
    assert_eq!(typed.terminator.probe_root(), Some(root));
    assert_eq!(probe.read(&[root]), [ForegroundRead::NoForeground]);
    // One that the app started for something else, and an agent of its own.
    let mut task = keep(2, false, HeldNote::default());
    assert_eq!(task.terminator.probe_root(), None);
    let mut agent = keep(3, false, agent_note());
    assert_eq!(agent.terminator.probe_root(), None);
    for stream in [&mut typed, &mut task, &mut agent] {
        let come = first.runtime.block_on(stream.events.recv());
        assert!(come.is_some());
    }
    drop((typed, task, agent, first));

    let next = App::start(&home);
    let again = |id: u128| {
        let launcher = Arc::clone(&next.launcher);
        let attach = move || launcher.attach(SessionId::new(id));
        next.blocking(attach).unwrap().2
    };
    let typed = again(1);
    let new = typed.terminator.probe_root().unwrap();
    assert_eq!(probe.read(&[new]), [ForegroundRead::NoForeground]);
    assert_eq!(again(3).terminator.probe_root(), None);
    drop((typed, next));
    // Nobody shows it any more.
    eventually("the end of the root", || {
        let gone = [ForegroundRead::Unavailable(Unavailable::RootUnknown)];
        (probe.read(&[new]) == gone).then_some(())
    });
}

#[test]
fn an_agent_is_in_the_list_again_and_a_shell_is_not() {
    let home = Home::new();
    let first = App::start(&home);
    let (shell, view) = first.open("echo up; read a");
    view.wait("up");
    let agent = SessionId::new(77);
    let note = agent_note();
    let launcher = Arc::clone(&first.launcher);
    let script = sh("echo ready; read a; echo heard $a; read b; exit 6");
    let size = TerminalSize::default();
    let mut stream = first
        .blocking(move || launcher.launch_kept(agent, &script, size, &note))
        .unwrap();
    // Its program runs from here on.
    let come = first.runtime.block_on(stream.events.recv());
    assert!(come.is_some());
    drop((stream, view, first));

    let next = App::start(&home);
    let agents = Arc::new(AgentSessions::new(Arc::clone(&next.sessions), || {
        HostTime(7)
    }));
    let screens = tauminus_agents::AgentScreens::new(
        tauminus_agents::RuleBook::built_in(),
        next.runtime.handle().clone(),
    );
    let (shells, launcher) = (next.shells.clone(), Arc::clone(&next.launcher));
    let list = Arc::clone(&agents);
    next.blocking(move || shells.restore(&*launcher, Some((&list, &screens))));
    let rows = agents.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].attached, Some(agent));
    assert_eq!(
        (&rows[0].key.host, rows[0].cli),
        (&HostRef::Local, Some(AgentCli::Codex))
    );
    let marked = |id| {
        let all = next.sessions.list();
        all.iter().find(|one| one.id == id).unwrap().meta.agent
    };
    assert!(marked(agent) && !marked(shell));
    let view = next.show(agent);
    view.wait("ready");
    next.write(agent, "go\n");
    view.wait("heard go");
    next.write(agent, "\n");
    let end = eventually("the exit", || view.0.lock().unwrap().exit);
    assert_eq!(end, Exit(Some(6)));
    eventually("leaving the list", || {
        let there = agents.rows().iter().any(|row| row.attached.is_some());
        (!there).then_some(())
    });
}

#[test]
fn a_lost_holder_is_told_once() {
    use nix::sys::signal::Signal::SIGKILL;
    let home = Home::new();
    let app = App::start(&home);
    let (seen, view) = app.open("echo up; exec sleep 1000");
    view.wait("up");
    let killed = Instant::now();
    home.signal(seen, SIGKILL);
    eventually("the loss", || view.0.lock().unwrap().lost.then_some(()));
    // Not only when the app has tried for as long as it waits for an answer.
    assert!(killed.elapsed() < Duration::from_secs(4));
    // It was told, so the next start has nothing to tell.
    eventually("nothing left", || app.kept().is_empty().then_some(()));
    let (unseen, view) = app.open("echo up; exec sleep 1000");
    view.wait("up");
    drop(app);
    home.signal(unseen, SIGKILL);
    eventually("the end of the holder", || {
        let app = App::start(&home);
        let states = app.kept();
        let lost = KeptState::Lost { restarted: false };
        states.iter().all(|(_, state)| *state == lost).then_some(())
    });

    let app = App::start(&home);
    assert_eq!(app.restore(), []);
    let view = app.show(unseen);
    view.wait("was lost");
    assert!(view.0.lock().unwrap().lost);
    drop(app);
    let app = App::start(&home);
    app.restore();
    assert_eq!(app.sessions.list(), []);
}

#[test]
fn a_program_that_cannot_start_says_why() {
    let home = Home::new();
    let app = App::start(&home);
    let missing = LocalShell {
        program: Some("/no/such/program".into()),
        ..LocalShell::default()
    };
    assert!(matches!(
        app.try_open(missing),
        Err(LaunchError::Spawn { program, .. }) if program == "/no/such/program"
    ));
    let nowhere = LocalShell {
        cwd: Some("/no/such/folder".into()),
        ..sh("true")
    };
    assert!(matches!(
        app.try_open(nowhere),
        Err(LaunchError::FolderUnavailable { .. })
    ));
    assert_eq!(app.kept(), []);
}

#[test]
fn a_shell_starts_even_without_a_holder() {
    let home = Home::new();
    // A helper that is not there, one that is no helper, and one that hangs
    // up at once.
    for helper in [None, Some("/no/such/helper"), Some("/usr/bin/true")] {
        let app = App::with(launcher(&home.0, helper, KEY));
        let (_, view) = app.open("echo here; exit 4");
        view.wait("here");
        let code = eventually("the exit", || view.0.lock().unwrap().exit);
        assert_eq!(code, Exit(Some(4)));
        assert!(!view.0.lock().unwrap().answered);
    }
}

#[test]
fn another_key_reaches_nothing_and_ends_nothing() {
    let home = Home::new();
    let first = App::start(&home);
    let (id, view) = first.open("echo up; read a; echo got=$a");
    view.wait("up");
    drop(first);
    let stranger = App::with(launcher(&home.0, Some(GUARD), [8; 32]));
    assert_eq!(stranger.restore(), []);
    stranger.show(id).wait("may still run");
    drop(stranger);
    let app = App::start(&home);
    assert_eq!(app.restore().len(), 1);
    app.write(id, "me\n");
    app.show(id).wait("got=me");
}

#[test]
fn the_program_gets_the_apps_terminal_and_environment() {
    let home = Home::new();
    let app = App::start(&home);
    let shell = LocalShell {
        env: vec![("OWN_WORD".into(), "a b".into())],
        cwd: Some(home.0.clone()),
        ..sh("echo \"[$OWN_WORD|$TERM|$(pwd)|$(stty size)]\"; ulimit -n")
    };
    let (_, view) = app.try_open(shell).unwrap();
    let want = format!("[a b|xterm-256color|{}|24 80]", home.0.display());
    view.wait(&want);
}

/// Reaches a holder over connections that break again and again.
struct Breaking {
    socket: PathBuf,
    /// Bytes each connection carries before it breaks.
    after: usize,
    dials: AtomicU32,
    /// Those that reached the holder.
    joined: AtomicU32,
    /// Nothing gets through.
    cut: Arc<AtomicBool>,
}

impl Breaking {
    fn new(home: &Home, id: SessionId, after: usize) -> Arc<Self> {
        Arc::new(Self {
            socket: home.folder().join(format!("{}.sock", id.hex())),
            after,
            dials: AtomicU32::new(0),
            joined: AtomicU32::new(0),
            cut: Arc::default(),
        })
    }
}

struct Thin {
    stream: UnixStream,
    left: Arc<AtomicUsize>,
    cut: Arc<AtomicBool>,
}

/// A session that an [`App`] started, as another client knows it.
fn session_of(id: SessionId) -> HeldSession {
    let id = HeldId::from_bytes(id.get().to_be_bytes());
    HeldSession {
        id,
        secret: Secret::from_bytes(KEY).of_session(id),
        size: None,
        client: [9; 16],
        profile: None,
    }
}

impl Thin {
    fn carry(&self, n: usize) -> io::Result<()> {
        let left = self.left.load(Ordering::Relaxed);
        if left < n || self.cut.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::ConnectionReset.into());
        }
        self.left.store(left - n, Ordering::Relaxed);
        Ok(())
    }
}

impl AsyncRead for Thin {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        std::task::ready!(Pin::new(&mut self.stream).poll_read(cx, buf))?;
        let n = buf.filled().len() - before;
        Poll::Ready(self.carry(n))
    }
}

impl AsyncWrite for Thin {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if let Err(error) = self.carry(buf.len()) {
            // Nor does anything come any more.
            let _ = Pin::new(&mut self.stream).poll_shutdown(cx);
            return Poll::Ready(Err(error));
        }
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

impl HolderDial for Breaking {
    fn dial(&self) -> BoxFuture<'_, Result<Dialled, DialError>> {
        Box::pin(async move {
            self.dials.fetch_add(1, Ordering::Relaxed);
            if self.cut.load(Ordering::Relaxed) {
                return Err(io::Error::from(io::ErrorKind::NotConnected).into());
            }
            let stream = match UnixStream::connect(&self.socket).await {
                Ok(stream) => stream,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Err(DialError::Gone);
                }
                Err(error) => return Err(error.into()),
            };
            let process = stream.peer_cred()?.pid().unwrap().cast_unsigned();
            self.joined.fetch_add(1, Ordering::Relaxed);
            Ok(Dialled {
                stream: Box::new(Thin {
                    stream,
                    left: Arc::new(AtomicUsize::new(self.after)),
                    cut: Arc::clone(&self.cut),
                }),
                process,
            })
        })
    }

    fn patience(&self) -> Duration {
        SOON
    }

    fn nonce(&self) -> Result<Nonce, DialError> {
        let mut nonce = Nonce::default();
        io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut nonce)?;
        Ok(nonce)
    }

    fn foreground(&self, _pid: u32) -> Foreground {
        Foreground::Idle
    }
}

/// Every byte once, both ways, over connections that keep breaking.
#[test]
fn nothing_is_lost_or_doubled_over_broken_connections() {
    let home = Home::new();
    let app = App::start(&home);
    // Echo off, so what comes back is what the program read.
    let (id, view) = app.open(
        "stty -echo; echo ready; i=0; while [ $i -lt 400 ]; do read a; echo \"<$a>\"; i=$((i+1)); done; echo flood; seq 1 60000; echo end",
    );
    view.wait("ready");
    drop(app);

    // Enough for the largest frame, or no connection brings anything.
    let dial = Breaking::new(&home, id, 100_000);
    let session = session_of(id);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let text = runtime.block_on(async {
        let held = attach(dial.clone(), session).await.unwrap();
        let (input, mut events) = (held.stream.input, held.stream.events);
        tokio::spawn(async move {
            for i in 0..400 {
                let line = format!("k{i}\n").into_bytes();
                if input.send(TerminalInput::Data(line)).await.is_err() {
                    return;
                }
            }
            // Dropping the queue would only say that nobody types any more.
            std::future::pending::<()>().await;
        });
        let mut text = Vec::new();
        loop {
            match tokio::time::timeout(SOON, events.recv()).await.unwrap() {
                Some(TerminalEvent::Output(bytes)) => text.extend_from_slice(&bytes),
                Some(TerminalEvent::Exited { code }) => {
                    assert_eq!(code, Some(0));
                    return text;
                }
                Some(_) => {}
                None => panic!("the stream ended without an exit"),
            }
        }
    });
    let text = String::from_utf8(text).unwrap();
    // A macOS terminal repeats the CR of a line end when its queue is full
    // just then, with a holder or without one.
    let typed: Vec<&str> = text
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| line.starts_with('<'))
        .collect();
    let want: Vec<String> = (0..400).map(|i| format!("<k{i}>")).collect();
    assert_eq!(typed, want);
    let flood = text.split_once("flood").unwrap().1;
    let numbers: Vec<u32> = flood
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect();
    assert_eq!(numbers.len(), 60_000);
    assert!(numbers.iter().zip(1..).all(|(&got, want)| got == want));
    assert!(
        dial.dials.load(Ordering::Relaxed) > 3,
        "no connection broke"
    );
}

/// The app runs, and its page takes nothing any more: no agent waits for it.
#[test]
fn a_page_that_hangs_holds_a_program_up_only_for_a_moment() {
    let home = Home::new();
    let app = App::start(&home);
    let done = home.0.join("done");
    let (id, view) = app.open(&format!(
        "stty -echo; echo ready; read a; awk 'BEGIN {{ for (n = 1; n <= 300000; n++) \
         printf \"n%06d-abcdefghij\\n\", n }}'; touch {}; echo all out; read b; echo got=$b; read c",
        done.display()
    ));
    view.wait("ready");
    // This view never says that it showed anything.
    let start = Instant::now();
    app.write(id, "go\n");
    eventually("the program going on", || done.exists().then_some(()));
    let took = start.elapsed();
    assert!(took < Duration::from_secs(10), "{took:?}");
    let shown = view.0.lock().unwrap().text.clone();
    assert!(!shown.contains("all out"), "the page got everything");

    // The page comes back, reads on and goes on to the end.
    let text = app.read_until(id, &view, FIRST_VIEW, "all out");
    assert!(text.contains("n300000-abcdefghij"));
    app.write(id, "hello\n");
    app.read_until(id, &view, FIRST_VIEW, "got=hello");
    assert!(!view.0.lock().unwrap().lost);
}

/// More than anything here keeps, printed as fast as the app takes it.
#[test]
fn a_hundred_megabytes_arrive_whole() {
    const LINES: u32 = 1_000_000;
    let home = Home::new();
    let app = App::start(&home);
    let file = home.0.join("big");
    // 100 bytes with its line end, which the terminal makes one longer.
    let rest = "0123456789".repeat(9);
    let lines: Vec<String> = (0..LINES).map(|n| format!("{n:08} {rest}\n")).collect();
    let lines = lines.concat();
    std::fs::write(&file, &lines).unwrap();
    assert_eq!(lines.len(), 100_000_000);
    drop(lines);
    let (id, view) = app.open(&format!(
        "stty -echo; echo ready; read a; cat {}; echo end",
        file.display()
    ));
    view.wait("ready");
    drop(app);
    let dial = Breaking::new(&home, id, usize::MAX);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (next, left) = runtime.block_on(async {
        let mut held = attach(dial, session_of(id)).await.unwrap();
        let go = TerminalInput::Data(b"go\n".to_vec());
        held.stream.input.send(go).await.unwrap();
        let (mut text, mut next) = (Vec::new(), 0);
        loop {
            match tokio::time::timeout(SOON, held.stream.events.recv()).await {
                Ok(Some(TerminalEvent::Output(bytes))) => text.extend_from_slice(&bytes),
                Ok(Some(TerminalEvent::Exited { code })) => {
                    assert_eq!(code, Some(0));
                    return (next, text);
                }
                Ok(Some(_)) => {}
                other => panic!("{other:?} after line {next}"),
            }
            let whole = text.iter().rposition(|&byte| byte == b'\n');
            let Some(whole) = whole else { continue };
            for line in text.drain(..=whole).as_slice().split(|&byte| byte == b'\n') {
                // A macOS terminal repeats the CR when its queue is full.
                let line = std::str::from_utf8(line).unwrap().trim_end_matches('\r');
                if let Some(number) = line.strip_suffix(&rest) {
                    assert_eq!(number, format!("{next:08} "));
                    next += 1;
                }
            }
        }
    });
    assert_eq!(next, LINES, "{}", String::from_utf8_lossy(&left));
}

/// Editors and shells ask the terminal when they start, and wait for seconds
/// if nobody answers.
#[test]
fn programs_that_ask_the_terminal_start_at_once_with_nobody_there() {
    let mut tried = 0;
    for program in [
        "vim --clean -c q",
        "nvim --clean -c q",
        "fish --no-config -i -C exit",
    ] {
        let name = program.split(' ').next().unwrap();
        let there = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .any(|folder| folder.join(name).is_file());
        if !there {
            continue;
        }
        tried += 1;
        let home = Home::new();
        let app = App::start(&home);
        let (alone, done) = (home.0.join("alone"), home.0.join("done"));
        let (_, view) = app.open(&format!(
            "echo ready; while [ ! -e {} ]; do sleep 0.02; done; {program}; echo $? > {}; read a",
            alone.display(),
            done.display()
        ));
        view.wait("ready");
        drop((app, view));
        std::thread::sleep(Duration::from_millis(300));
        let start = Instant::now();
        std::fs::write(&alone, "").unwrap();
        eventually(name, || done.exists().then_some(()));
        let took = start.elapsed();
        eventually(name, || {
            std::fs::read_to_string(&done)
                .ok()
                .filter(|code| code == "0\n")
        });
        assert!(took < Duration::from_millis(1500), "{name}: {took:?}");
    }
    // CI has them.
    assert!(tried > 0 || std::env::var_os("TAUMINUS_REQUIRE_SHELLS").is_none());
}

/// Two copies of the helper, each in a folder of its own as an install makes
/// them. The holders start from the first.
fn installed(home: &Home) -> (HeldPtyLauncher, HeldPtyLauncher) {
    let program = std::fs::read(GUARD).unwrap();
    let digest = tauminus_app::project_files::sha256_hex(&program);
    let [old, new] = ["old", &digest[..16]].map(|name| {
        let folder = home.0.join("holder").join(name);
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("tauminus-guard");
        std::fs::copy(GUARD, &file).unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        std::fs::set_permissions(&file, mode).unwrap();
        let file: &'static str = Box::leak(file.to_str().unwrap().into());
        launcher(&home.0, Some(file), KEY)
    });
    (old, new)
}

#[test]
fn a_session_goes_on_with_a_new_release_and_the_view_sees_nothing_of_it() {
    let home = Home::new();
    let (old, new) = installed(&home);
    let app = App::with(old);
    let (id, view) =
        app.open("stty -echo; echo ready; seq 1 30000; while read a; do echo \"<$a>\"; done");
    view.wait("ready");
    let holder = home.holder(id);
    let kept = app.sessions.list().remove(0).keeper;
    assert_eq!(kept.as_deref(), Some(env!("CARGO_PKG_VERSION")));

    let release = new.release().unwrap();
    let other = tauminus_domain::hold::Upgrade {
        sha256: [1; 32],
        ..release.clone()
    };
    let renew = |to| app.runtime.block_on(app.sessions.renew(id, to));
    assert_eq!(renew(vec![]), Err("no release is known".to_owned()));
    let missing = renew(vec![other.clone()]).unwrap_err();
    assert_eq!(missing, "the new version is not installed");
    // Built for several machines, and only one of them is this one.
    assert_eq!(renew(vec![other, release.clone()]), Ok(()));
    assert_eq!(renew(vec![release]), Ok(()));

    app.write(id, "still here\n");
    view.wait("<still here>");
    assert_eq!(home.holder(id), holder);
    let seen = view.0.lock().unwrap();
    assert!(!seen.lost && seen.exit.is_none());
    let numbers = seen
        .text
        .lines()
        .filter_map(|line| line.trim().parse::<u32>().ok());
    assert!(numbers.eq(1..=30_000));
}

#[test]
fn an_older_release_is_told_by_its_numbers() {
    use tauminus_app::held::is_older;
    assert!(is_older("0.0.6", "0.0.7") && is_older("0.9.9", "0.10.0"));
    assert!(!is_older("0.0.7", "0.0.7") && !is_older("0.1.0", "0.0.9"));
    assert!(!is_older("", "0.0.7") && !is_older("0.0.6.1", "0.0.7"));
}

/// A program may ask while nobody looks, so the holder must know.
#[test]
fn a_program_asks_for_the_colours_the_app_has_now() {
    use tauminus_app::held::Looks;
    use tauminus_domain::hold::Rgb;
    let looks = |shade| Looks {
        background: Some(Rgb(shade, shade, shade)),
        ..Looks::default()
    };
    let home = Home::new();
    let app = App::start(&home);
    app.launcher.set_looks(&looks(0x12));
    // Shows the reply without its escape characters.
    let ask = r"printf '\033]11;?\033\\'; dd bs=1 count=24 2>/dev/null | tr -d '\033\\'; echo";
    let (id, view) = app.open(&format!(
        "stty raw -echo; echo in $TAUMINUS_SESSION; {ask}; n=0; while :; do {ask}; echo \"#$((n+=1))#\"; sleep 0.02; done"
    ));
    view.wait(&format!("in {}", id.hex()));
    view.wait("rgb:1212/1212/1212");
    app.launcher.set_looks(&looks(0xfa));
    view.wait("rgb:fafa/fafa/fafa");

    // The next app does not know its colours yet, and takes none away.
    drop(app);
    let next = App::start(&home);
    assert_eq!(next.restore(), [id]);
    let view = next.show(id);
    view.wait("#100#");
}

/// The link breaks before it carried the screen, each time.
#[test]
fn a_link_that_carries_nothing_whole_is_not_tried_without_a_pause() {
    let home = Home::new();
    let app = App::start(&home);
    let (id, view) = app.open("seq 1 20000; echo up; read a");
    view.wait("up");
    drop(app);
    let dial = Breaking::new(&home, id, 20_000);
    let session = session_of(id);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let held = attach(dial.clone(), session).await.unwrap();
        let mut events = held.stream.events;
        let watch = async { while events.recv().await.is_some() {} };
        let ended = tokio::time::timeout(Duration::from_secs(3), watch).await;
        assert!(ended.is_err(), "it goes on trying");
    });
    // At 50, 100, 200, 400, 800 and 1600 ms.
    let dials = dial.dials.load(Ordering::Relaxed);
    assert!((3..=8).contains(&dials), "{dials} connections");
}

/// Stops the first holder in `folder` as soon as it writes down that its
/// program starts.
fn stall_the_first(folder: impl Fn() -> PathBuf) -> i32 {
    eventually("the start of a program", || {
        // The record exists for a moment before the app is told.
        let until = Instant::now() + Duration::from_millis(20);
        while Instant::now() < until {
            let files = std::fs::read_dir(folder()).into_iter().flatten().flatten();
            for file in files.map(|file| file.path()) {
                let kind = file.extension().and_then(|kind| kind.to_str());
                let record = matches!(kind, Some("json" | "new"))
                    .then(|| std::fs::read(&file).ok())
                    .flatten()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
                if let Some(holder) = record.and_then(|record| record["holder"].as_i64()) {
                    let holder = i32::try_from(holder).unwrap();
                    let pid = nix::unistd::Pid::from_raw(holder);
                    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGSTOP).unwrap();
                    return Some(holder);
                }
            }
        }
        None
    })
}

/// The holder says nothing after it was asked to start the program, which
/// then may run. A shell gets another terminal once the first is gone, and
/// an agent does not run twice.
#[test]
fn a_program_whose_holder_stands_still_never_runs_twice() {
    for (note, agent) in [(HeldNote::default(), false), (agent_note(), true)] {
        // It takes a few milliseconds to start a program, so the holder has
        // often answered before it was stopped.
        let stalled = (0..40).any(|_| {
            let home = Home::new();
            let app = App::start(&home);
            let log = home.0.join("ran");
            let script = sh(&format!("echo $$ >> {}; exec sleep 60", log.display()));
            let (launcher, note) = (Arc::clone(&app.launcher), note.clone());
            let folder = home.0.join(".tauminus/hold");
            let stall = std::thread::spawn(move || {
                stall_the_first(|| {
                    let mut below = std::fs::read_dir(&folder).into_iter().flatten().flatten();
                    let machine = below.find(|entry| entry.path().is_dir());
                    machine.map_or_else(|| folder.clone(), |entry| entry.path())
                })
            });
            let size = TerminalSize::default();
            let id = SessionId::new(77);
            let opened = app.blocking(move || launcher.launch_kept(id, &script, size, &note));
            stall.join().unwrap();
            if opened
                .as_ref()
                .is_ok_and(|stream| stream.terminator.outlives())
            {
                return false;
            }
            assert_eq!(opened.is_err(), agent, "{:?}", opened.err());
            let live = || {
                let ran = std::fs::read_to_string(&log).unwrap_or_default();
                let pids = ran
                    .lines()
                    .map(|pid| nix::unistd::Pid::from_raw(pid.parse().unwrap()));
                pids.filter(|&pid| nix::sys::signal::kill(pid, None).is_ok())
                    .count()
            };
            eventually("one program or none", || {
                (live() == usize::from(!agent)).then_some(())
            });
            assert_eq!(app.kept(), []);
            true
        });
        assert!(stalled, "no holder was stopped in time");
    }
}

/// A busy computer, or a holder somebody stopped: a page that loads again
/// asks it for everything, and what was open goes on once it answers.
#[test]
fn a_holder_that_stands_still_for_a_while_loses_nothing() {
    use nix::sys::signal::Signal::{SIGCONT, SIGSTOP};
    let home = Home::new();
    let app = App::start(&home);
    let (id, view) = app.open("echo up; read a; echo got=$a; read b");
    view.wait("up");
    home.signal(id, SIGSTOP);
    let view = app.show(id);
    app.write(id, "it\n");
    // Longer than the app waits for a new connection.
    std::thread::sleep(Duration::from_secs(12));
    assert!(app.sessions.list().iter().all(|one| one.end.is_none()));
    home.signal(id, SIGCONT);
    view.wait("got=it");

    // Closing its tab ends it even while it does not answer.
    home.signal(id, SIGSTOP);
    app.sessions.close(id).unwrap();
    eventually("nothing left", || app.kept().is_empty().then_some(()));
}

#[test]
fn a_program_that_outlives_its_holder_is_told_with_its_process() {
    let home = Home::new();
    let app = App::start(&home);
    let (id, view) =
        app.open("trap '' HUP; echo \"pid=$$.\"; while :; do sleep 0.1; done 2>/dev/null");
    let pid = eventually("the program", || {
        let text = view.0.lock().unwrap().text.clone();
        let pid = text.split_once("pid=")?.1.split_once('.')?.0;
        pid.parse::<i32>().ok()
    });
    drop((app, view));
    home.signal(id, nix::sys::signal::Signal::SIGKILL);
    eventually("the end of the holder", || {
        let app = App::start(&home);
        let state = app.kept().into_iter().next()?.1;
        let pid = Some(pid.cast_unsigned());
        (state == KeptState::Orphaned { pid }).then_some(())
    });
    let app = App::start(&home);
    assert_eq!(app.restore(), []);
    let view = app.show(id);
    view.wait(&format!("still runs (process {pid})"));
    assert!(view.0.lock().unwrap().lost);
    let program = nix::unistd::Pid::from_raw(pid);
    nix::sys::signal::kill(program, nix::sys::signal::Signal::SIGKILL).unwrap();
}

/// The holder dies in front of the user.
#[test]
fn a_program_that_goes_on_is_told_while_the_app_runs() {
    let home = Home::new();
    let app = App::start(&home);
    let script = "trap '' HUP; echo \"pid=$$.\"; while :; do sleep 0.1; done 2>/dev/null";
    let mut pids = Vec::new();
    for closed in [false, true] {
        let (id, view) = app.open(script);
        let pid = eventually("the program", || {
            let text = view.0.lock().unwrap().text.clone();
            let pid = text.split_once("pid=")?.1.split_once('.')?.0;
            pid.parse::<i32>().ok()
        });
        let pid = nix::unistd::Pid::from_raw(pid);
        pids.push(pid);
        home.signal(id, nix::sys::signal::Signal::SIGKILL);
        if closed {
            // Whoever closes the tab does not want it to go on.
            app.sessions.close(id).unwrap();
            eventually("the end of the program", || {
                // A container without a real init keeps what is left of it.
                let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"));
                let ended = stat.is_ok_and(|stat| stat.contains(") Z "));
                (ended || nix::sys::signal::kill(pid, None).is_err()).then_some(())
            });
        } else {
            view.wait(&format!("still runs (process {pid})"));
            eventually("word", || view.0.lock().unwrap().lost.then_some(()));
            nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGKILL).unwrap();
        }
    }
    // One that ends with its terminal is just lost.
    let (id, view) = app.open("echo up; read a");
    view.wait("up");
    home.signal(id, nix::sys::signal::Signal::SIGKILL);
    eventually("word", || view.0.lock().unwrap().lost.then_some(()));
    assert!(!view.0.lock().unwrap().text.contains("still runs"));
}

/// A holder that is gone, and what the place where it was says of its program.
struct Left {
    there: Arc<Breaking>,
    program: Result<Option<u32>, String>,
    cleared: AtomicBool,
}

impl HolderDial for Left {
    fn dial(&self) -> BoxFuture<'_, Result<Dialled, DialError>> {
        if self.there.cut.load(Ordering::Relaxed) {
            return Box::pin(std::future::ready(Err(DialError::Gone)));
        }
        self.there.dial()
    }

    fn patience(&self) -> Duration {
        self.there.patience()
    }

    fn nonce(&self) -> Result<Nonce, DialError> {
        self.there.nonce()
    }

    fn orphan(&self) -> BoxFuture<'_, Result<Option<u32>, String>> {
        Box::pin(std::future::ready(self.program.clone()))
    }

    fn clear(&self) -> BoxFuture<'_, ()> {
        self.cleared.store(true, Ordering::Relaxed);
        Box::pin(std::future::ready(()))
    }
}

/// A holder that a new connection reaches and gets no word from.
struct Silent {
    there: Arc<Breaking>,
    /// The other ends of those connections.
    open: Mutex<Vec<tokio::io::DuplexStream>>,
    ending: AtomicBool,
}

impl HolderDial for Silent {
    fn dial(&self) -> BoxFuture<'_, Result<Dialled, DialError>> {
        if !self.there.cut.load(Ordering::Relaxed) {
            return self.there.dial();
        }
        let (ours, theirs) = tokio::io::duplex(1024);
        self.open.lock().unwrap().push(theirs);
        Box::pin(std::future::ready(Ok(Dialled {
            stream: Box::new(ours),
            process: 5,
        })))
    }

    fn nonce(&self) -> Result<Nonce, DialError> {
        self.there.nonce()
    }

    fn patience(&self) -> Duration {
        Duration::from_secs(60)
    }

    fn ending(&self) -> BoxFuture<'_, ()> {
        self.ending.store(true, Ordering::Relaxed);
        Box::pin(std::future::ready(()))
    }
}

/// The app ends before such a holder answers, and the next one has to know.
#[test]
fn the_wish_to_end_a_session_is_noted_while_its_holder_is_silent() {
    let home = Home::new();
    let app = App::start(&home);
    let (id, view) = app.open("echo up; read a");
    view.wait("up");
    let there = Breaking::new(&home, id, usize::MAX);
    let dial = Arc::new(Silent {
        there: Arc::clone(&there),
        open: Mutex::default(),
        ending: AtomicBool::new(false),
    });
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let held = attach(dial.clone(), session_of(id)).await.unwrap();
        there.cut.store(true, Ordering::Relaxed);
        let data = TerminalInput::Data(b"x".to_vec());
        held.stream.input.send(data).await.unwrap();
        eventually("another try", || {
            (!dial.open.lock().unwrap().is_empty()).then_some(())
        });
        assert!(!dial.ending.load(Ordering::Relaxed));
        held.stream.terminator.terminate();
        let noted = async {
            while !dial.ending.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let noted = tokio::time::timeout(Duration::from_secs(1), noted).await;
        assert!(noted.is_ok(), "only once the holder answers");
    });
}

/// The next start of the app tells then.
#[test]
fn what_is_left_stays_while_nobody_can_tell_whether_its_program_runs() {
    let home = Home::new();
    let app = App::start(&home);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    for (program, kept) in [(Ok(None), false), (Err("no answer".to_owned()), true)] {
        let (id, view) = app.open("echo up; read a");
        view.wait("up");
        let there = Breaking::new(&home, id, usize::MAX);
        let dial = Arc::new(Left {
            there: Arc::clone(&there),
            program,
            cleared: AtomicBool::new(false),
        });
        runtime.block_on(async {
            let mut held = attach(dial.clone(), session_of(id)).await.unwrap();
            let input = held.stream.input.clone();
            there.cut.store(true, Ordering::Relaxed);
            let _ = input.send(TerminalInput::Data(b"x".to_vec())).await;
            loop {
                let event = tokio::time::timeout(SOON, held.stream.events.recv()).await;
                if matches!(event.unwrap(), Some(TerminalEvent::Lost) | None) {
                    break;
                }
            }
            drop(held);
            tokio::time::sleep(Duration::from_millis(500)).await;
        });
        assert_eq!(dial.cleared.load(Ordering::Relaxed), !kept);
    }
}

/// The scrollback comes on the connection that is there, and every byte of
/// output once.
#[test]
fn everything_can_be_asked_for_again_while_output_comes() {
    let home = Home::new();
    let app = App::start(&home);
    let (id, view) = app.open("echo ready; read a; seq 1 30000; echo end; read a");
    view.wait("ready");
    drop(app);
    let dial = Breaking::new(&home, id, usize::MAX);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (text, same) = runtime.block_on(async {
        let held = attach(dial.clone(), session_of(id)).await.unwrap();
        let TerminalStream {
            input,
            mut events,
            terminator,
        } = held.stream;
        let go = TerminalInput::Data(b"go\n".to_vec());
        input.send(go).await.unwrap();
        let (mut text, mut same, mut rows, mut outputs) = (Vec::new(), 0, 0, 0);
        while !text.ends_with(b"end\r\n") || same < 3 {
            let event = tokio::time::timeout(SOON, events.recv()).await.unwrap();
            match event.expect("an event") {
                TerminalEvent::Output(bytes) => {
                    text.extend_from_slice(&bytes);
                    outputs += 1;
                    if outputs % 3 == 0 {
                        terminator.replay();
                    }
                }
                TerminalEvent::Repaint(Repaint::Start { fresh }) => {
                    assert!(fresh);
                    rows = 0;
                }
                TerminalEvent::Repaint(Repaint::Rows(bytes)) => rows += bytes.len(),
                TerminalEvent::Repaint(Repaint::End { same: true }) => {
                    assert!(rows > 0);
                    same += 1;
                    if text.ends_with(b"end\r\n") {
                        terminator.replay();
                    }
                }
                TerminalEvent::Exited { .. } | TerminalEvent::Lost => panic!("it ended"),
                _ => {}
            }
        }
        (String::from_utf8(text).unwrap(), same)
    });
    let numbers: Vec<u32> = text
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect();
    assert!(numbers.iter().copied().eq(1..=30_000), "{}", numbers.len());
    assert!(same >= 3);
    assert_eq!(dial.dials.load(Ordering::Relaxed), 1);
}

/// A page that is loaded again in the middle of a picture asks for everything,
/// and the holder starts over at the first byte of the unfinished sequence.
#[test]
fn a_new_page_in_a_long_unfinished_sequence_goes_on() {
    const LONG: usize = 300_000;
    let home = Home::new();
    let app = App::start(&home);
    let (id, view) = app.open(&format!(
        "stty -echo; echo ready; read a; printf '\\033]1337;File=:'; \
         head -c {LONG} /dev/zero | tr '\\0' x; read a; printf '\\007'; echo after; read a"
    ));
    view.wait("ready");
    drop(app);
    let dial = Breaking::new(&home, id, usize::MAX);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let TerminalStream {
            input,
            mut events,
            terminator,
        } = attach(dial.clone(), session_of(id)).await.unwrap().stream;
        let enter = || TerminalInput::Data(b"\n".to_vec());
        input.send(enter()).await.unwrap();
        let (mut came, mut text, mut whole) = (0, String::new(), 0);
        while !text.contains("after") {
            let event = tokio::time::timeout(SOON, events.recv()).await;
            match event.expect("the output stopped").expect("an event") {
                TerminalEvent::Output(bytes) => {
                    let had = came >= LONG;
                    came += bytes.split(|&byte| byte == b'x').count() - 1;
                    if came >= LONG && !had {
                        terminator.replay();
                    }
                    text = String::from_utf8_lossy(&bytes).into_owned();
                }
                TerminalEvent::Repaint(Repaint::End { .. }) => {
                    whole += 1;
                    if came >= LONG {
                        input.send(enter()).await.unwrap();
                    }
                }
                TerminalEvent::Exited { .. } | TerminalEvent::Lost => panic!("it ended"),
                _ => {}
            }
        }
        assert_eq!(came, LONG, "each byte once");
        assert!(whole >= 1);
    });
    assert_eq!(dial.dials.load(Ordering::Relaxed), 1);
}

/// A long paste into a program that says nothing leaves nothing to answer.
#[test]
fn typing_goes_on_after_a_long_paste() {
    const PASTE: usize = 3 * 1024 * 1024;
    let home = Home::new();
    let app = App::start(&home);
    let (id, view) = app.open(&format!(
        "stty raw -echo; echo ready; head -c {PASTE} >/dev/null; stty cooked; read a; echo got=$a"
    ));
    view.wait("ready");
    drop(app);
    let dial = Breaking::new(&home, id, usize::MAX);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let mut held = attach(dial, session_of(id)).await.unwrap();
        let input = held.stream.input.clone();
        let mut text = String::new();
        tokio::spawn(async move {
            input
                .send(TerminalInput::Data(vec![b'p'; PASTE]))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
            let line = TerminalInput::Data(b"more\n".to_vec());
            input.send(line).await.unwrap();
            std::future::pending::<()>().await;
        });
        while !text.contains("got=more") {
            let event = tokio::time::timeout(SOON, held.stream.events.recv()).await;
            if let Some(TerminalEvent::Output(bytes)) = event.expect("nothing was typed") {
                text.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
    });
}

/// It was asked while the host was away, and whoever asked heard that it did
/// not work.
#[test]
fn an_update_that_was_given_up_does_not_come_later() {
    let home = Home::new();
    let (old, new) = installed(&home);
    let app = App::with(old);
    let (id, view) = app.open("stty -echo; echo ready; while read a; do echo \"<$a>\"; done");
    view.wait("ready");
    drop(app);
    let release = new.release().unwrap();
    let dial = Breaking::new(&home, id, usize::MAX);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let mut held = attach(dial.clone(), session_of(id)).await.unwrap();
        let input = held.stream.input.clone();
        let say = async |words: &str| {
            let line = TerminalInput::Data(format!("{words}\n").into_bytes());
            input.send(line).await.unwrap();
        };
        dial.cut.store(true, Ordering::Relaxed);
        say("lost").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let renewal = held.stream.terminator.renew(vec![release]);
        let given_up = tokio::time::timeout(Duration::from_millis(100), renewal).await;
        assert!(given_up.is_err());
        dial.cut.store(false, Ordering::Relaxed);
        say("back").await;
        let mut text = String::new();
        while !text.contains("<back>") {
            let event = tokio::time::timeout(SOON, held.stream.events.recv()).await;
            if let Some(TerminalEvent::Output(bytes)) = event.unwrap() {
                text.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
        // An update takes a connection of its own.
        let later = async { while held.stream.events.recv().await.is_some() {} };
        let _ = tokio::time::timeout(Duration::from_secs(2), later).await;
        assert_eq!(dial.joined.load(Ordering::Relaxed), 2);
    });
}

/// What asked for a password may be gone when the link is back.
#[test]
fn a_password_is_not_typed_late() {
    let home = Home::new();
    let app = App::start(&home);
    let (id, view) = app.open("stty -echo; echo ready; while read a; do echo \"<$a>\"; done");
    view.wait("ready");
    drop(app);
    let dial = Breaking::new(&home, id, usize::MAX);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let mut held = attach(dial.clone(), session_of(id)).await.unwrap();
        let input = held.stream.input.clone();
        let secret = |words: &str| TerminalInput::Secret(words.to_owned().into());
        let line = |words: &str| TerminalInput::Data(words.as_bytes().to_vec());
        let mut text = String::new();
        let mut until = async |words: &str| {
            while !text.contains(words) {
                let event = tokio::time::timeout(SOON, held.stream.events.recv()).await;
                if let Some(TerminalEvent::Output(bytes)) = event.unwrap() {
                    text.push_str(&String::from_utf8_lossy(&bytes));
                }
            }
            text.clone()
        };
        for (away, late, noticed) in [(1, false, false), (7, true, false), (7, true, true)] {
            dial.cut.store(true, Ordering::Relaxed);
            if noticed {
                // The link is known to be broken when it is typed.
                input.send(line("lost\n")).await.unwrap();
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            input.send(secret("hush\n")).await.unwrap();
            let after = format!("after {away} {noticed}");
            input.send(line(&format!("{after}\n"))).await.unwrap();
            tokio::time::sleep(Duration::from_secs(away)).await;
            dial.cut.store(false, Ordering::Relaxed);
            let text = until(&format!("<{after}>")).await;
            // The first one arrived, and the second did not.
            assert_eq!(text.matches("<hush>").count(), 1, "{late}: {text:?}");
        }
    });
}

/// A program that knows the secret and never stops painting.
struct Endless {
    given: Arc<AtomicUsize>,
    what: Paints,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Paints {
    Rows,
    /// Nothing but the word that rows are missing.
    Missing,
    Output,
}

impl Endless {
    async fn answer(
        mut stream: tokio::io::DuplexStream,
        id: HeldId,
        given: &AtomicUsize,
        what: Paints,
    ) {
        let mut frames = Decoder::default();
        let mut next = async |stream: &mut tokio::io::DuplexStream| {
            loop {
                if let Some(frame) = frames.next_frame().unwrap() {
                    return Some(frame);
                }
                let mut bytes = [0; 4096];
                let n = stream.read(&mut bytes).await.ok().filter(|&n| n > 0)?;
                frames.push(&bytes[..n]);
            }
        };
        let holder = [3; 32];
        let Some(Frame::Hello(hello)) = next(&mut stream).await else {
            return;
        };
        let ours = Frame::Hello(Hello {
            versions: VERSIONS,
            features: Vec::new(),
            nonce: holder,
        });
        let greeting = Greeting {
            session: id,
            client: hello.nonce,
            holder,
            process: 5,
        };
        let key = Secret::from_bytes(KEY).of_session(id).key(Role::Control);
        let proof = Frame::Proof {
            role: Role::Control,
            mac: key.proof(Side::Holder, Role::Control, &greeting),
        };
        let attached = Frame::Attached(Attached {
            resume: if what == Paints::Output {
                Resume::Raw
            } else {
                Resume::Fresh
            },
            control: true,
            size: TerminalSize::default(),
            pid: 1,
            input: 0,
            failure: None,
        });
        // The output that came before would never end.
        let info = Frame::Info(Info {
            session: id,
            state: SessionState::Running,
            holder: "0.0.7".into(),
            details: Some(Details {
                pid: 1,
                size: TerminalSize::default(),
                started: 0,
                full_access: false,
                offset: u64::MAX,
                note: Vec::new(),
            }),
        });
        for frame in [ours, proof, info, attached] {
            let _ = stream.write_all(&frame.encode()).await;
        }
        let mut offset = 0;
        loop {
            let bytes = vec![b'x'; MAX_CHUNK];
            let last = false;
            let frame = match what {
                Paints::Output => Frame::Data { offset, bytes },
                Paints::Rows => Frame::History {
                    last,
                    skipped: 0,
                    bytes,
                },
                Paints::Missing => Frame::History {
                    last,
                    skipped: u64::MAX,
                    bytes: Vec::new(),
                },
            };
            if stream.write_all(&frame.encode()).await.is_err() {
                return;
            }
            offset += MAX_CHUNK as u64;
            given.fetch_add(MAX_CHUNK, Ordering::Relaxed);
        }
    }
}

impl HolderDial for Endless {
    fn dial(&self) -> BoxFuture<'_, Result<Dialled, DialError>> {
        Box::pin(async move {
            let (ours, theirs) = tokio::io::duplex(64 * 1024);
            let given = Arc::clone(&self.given);
            let id = session_of(SessionId::new(5)).id;
            let what = self.what;
            tokio::spawn(async move { Self::answer(theirs, id, &given, what).await });
            Ok(Dialled {
                stream: Box::new(ours),
                process: 5,
            })
        })
    }

    fn patience(&self) -> Duration {
        Duration::from_millis(100)
    }

    fn nonce(&self) -> Result<Nonce, DialError> {
        Ok([4; 32])
    }
}

#[test]
fn an_app_takes_only_as_much_as_a_holder_can_keep() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let history = 2 * Launch::MAX_HISTORY as usize;
        for (what, most) in [
            (Paints::Rows, history),
            (Paints::Missing, history),
            (Paints::Output, RING),
        ] {
            let given = Arc::new(AtomicUsize::new(0));
            let dial = Arc::new(Endless { given, what });
            let held = attach(dial, session_of(SessionId::new(5))).await.unwrap();
            let mut events = held.stream.events;
            let mut taken = 0;
            // One connection's worth: the next one starts over.
            let mut starts = 0;
            while starts < 2 && taken <= 2 * most {
                match tokio::time::timeout(SOON, events.recv()).await.unwrap() {
                    Some(TerminalEvent::Repaint(Repaint::Start { .. })) => starts += 1,
                    Some(TerminalEvent::Repaint(Repaint::Rows(bytes) | Repaint::Bytes(bytes))) => {
                        taken += bytes.len();
                    }
                    Some(TerminalEvent::Lost) | None => break,
                    Some(_) => {}
                }
            }
            assert!(
                taken > 0 && taken <= most + 4 * MAX_CHUNK,
                "{what:?}: {taken}"
            );
        }
    });
}

/// A kept agent's status is there for the next app, after the output that
/// said it is gone, and the query is answered once, by the holder (#1181).
#[test]
fn a_kept_agents_status_comes_back_with_its_screen() {
    let home = Home::new();
    let first = App::start(&home);
    let agent = SessionId::new(78);
    let [typed, flood, flooded, clear] =
        ["typed", "flood", "flooded", "clear"].map(|name| home.0.join(name));
    let script = sh(&format!(
        "stty raw -echo; exec 3<&0; cat <&3 > {typed} & \
         printf '\\033]7501;?\\033\\\\'; \
         printf '\\033]7501;state=blocked:app=codex:kind=permission\\033\\\\'; \
         printf '\\033]7501;state=blocked:app=codex:kind=question:id=w\\033\\\\'; \
         while [ ! -e {flood} ]; do sleep 0.02; done; \
         head -c 3000000 /dev/zero | tr '\\0' x; echo > {flooded}; \
         while [ ! -e {clear} ]; do sleep 0.02; done; \
         printf '\\033]7501;state=clear\\033\\\\'; echo > {flooded}.cleared; sleep 600",
        typed = typed.display(),
        flood = flood.display(),
        flooded = flooded.display(),
        clear = clear.display(),
    ));
    let launcher = Arc::clone(&first.launcher);
    let note = agent_note();
    let size = TerminalSize::default();
    let mut stream = first
        .blocking(move || launcher.launch_kept(agent, &script, size, &note))
        .unwrap();
    let answer = tauminus_domain::osc_status::QUERY_ANSWER;
    let answered = || std::fs::read(&typed).is_ok_and(|read| read == answer);
    // The first app drains what comes, as a pane would.
    first
        .runtime
        .spawn(async move { while stream.events.recv().await.is_some() {} });
    eventually("the holder's answer", || answered().then_some(()));
    drop(first);
    std::fs::write(&flood, "").unwrap();
    eventually("more output than the ring holds", || {
        flooded.exists().then_some(())
    });

    let shown = |app: &App| {
        let agents = Arc::new(AgentSessions::new(Arc::clone(&app.sessions), || {
            HostTime(7)
        }));
        let screens = tauminus_agents::AgentScreens::new(
            tauminus_agents::RuleBook::built_in(),
            app.runtime.handle().clone(),
        );
        let (shells, launcher) = (app.shells.clone(), Arc::clone(&app.launcher));
        let list = Arc::clone(&agents);
        app.blocking(move || shells.restore(&*launcher, Some((&list, &screens))));
        agents
    };
    let activity = |agents: &AgentSessions| {
        agents
            .rows()
            .first()
            .map(|row| (row.state.activity(), row.state.input_kind()))
    };
    let waiting = Some((Activity::NeedsInput, Some(InputKind::Question)));
    let second = App::start(&home);
    let agents = shown(&second);
    eventually("the waiting child", || {
        (activity(&agents) == waiting).then_some(())
    });
    assert_eq!(agents.rows()[0].state.result(), None);
    drop((agents, second));

    // Cleared with nobody there: the next app does not bring it back.
    std::fs::write(&clear, "").unwrap();
    let cleared = home.0.join("flooded.cleared");
    eventually("the clear", || cleared.exists().then_some(()));
    let third = App::start(&home);
    let agents = shown(&third);
    let view = third.show(agent);
    view.wait("xxx");
    std::thread::sleep(Duration::from_millis(300));
    assert_ne!(
        activity(&agents).map(|one| one.0),
        Some(Activity::NeedsInput)
    );
    assert!(answered(), "no second answer");
}

/// A link that breaks for longer than the holder keeps output: the picture it
/// comes back with gives no status twice, and a `clear` sent meanwhile is
/// not undone (#1181).
#[test]
fn a_reconnect_gives_no_status_twice_and_undoes_no_clear() {
    let home = Home::new();
    let app = App::start(&home);
    let [first, clear] = ["first", "clear"].map(|name| home.0.join(name));
    // Each flood is more than the holder keeps of the raw output.
    let (id, view) = app.open(&format!(
        "printf '\\033]7501;state=done:app=codex\\033\\\\'; \
         printf '\\033]7501;state=blocked:app=codex:id=w\\033\\\\'; echo ready; \
         while [ ! -e {first} ]; do echo tick; sleep 0.05; done; \
         head -c 3000000 /dev/zero | tr '\\0' x; echo > {first}.done; \
         while [ ! -e {clear} ]; do echo tick; sleep 0.05; done; \
         printf '\\033]7501;state=clear\\033\\\\'; \
         head -c 3000000 /dev/zero | tr '\\0' x; echo > {clear}.done; \
         while :; do echo tick; sleep 0.05; done",
        first = first.display(),
        clear = clear.display(),
    ));
    view.wait("ready");
    drop(app);

    let next = App::start(&home);
    let dial = Breaking::new(&home, id, usize::MAX);
    let held = next
        .runtime
        .block_on(attach(dial.clone(), session_of(id)))
        .unwrap();
    let _in_runtime = next.runtime.enter();
    let slot = next.sessions.reserve().unwrap();
    let meta = tauminus_domain::SessionMeta::local();
    let shown = next.sessions.attach_kept(slot, held.stream, meta, None);
    let status = next.sessions.status(shown).unwrap();
    let changes = || -> Vec<StatusState> {
        let changes = status.records().drain().into_iter();
        changes
            .map(|change| match change {
                StatusChange::Report { report, .. } => report.state,
                StatusChange::Gap => panic!("gap"),
                StatusChange::StillWorking { .. } => StatusState::Working,
            })
            .collect()
    };
    let effective = || status.records().effective();
    let waiting = Some(StatusState::Blocked(None));
    eventually("the picture", || (effective() == waiting).then_some(()));
    assert_eq!(changes(), [StatusState::Blocked(None)]);

    // The program goes on while the link is down.
    let away = |go: &Path| {
        let tries = dial.dials.load(Ordering::Relaxed);
        dial.cut.store(true, Ordering::Relaxed);
        eventually("the break", || {
            (dial.dials.load(Ordering::Relaxed) > tries).then_some(())
        });
        std::fs::write(go, "").unwrap();
        let done = go.with_extension("done");
        eventually("the flood", || done.exists().then_some(()));
        let had = next.sessions.received(shown).unwrap();
        dial.cut.store(false, Ordering::Relaxed);
        // Live output follows the picture.
        eventually("the way back", || {
            (next.sessions.received(shown).unwrap() > had).then_some(())
        });
    };
    away(&first);
    assert_eq!(changes(), [], "the same picture");
    assert_eq!(effective(), waiting);
    away(&clear);
    assert_eq!(changes(), [StatusState::Clear]);
    assert_eq!(effective(), None);
}
