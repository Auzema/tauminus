// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Sessions on a host: the real helper behind a real OpenSSH server, whose
//! connections break. Skipped without sshd, except in CI.
#![cfg(unix)]

#[path = "../../tauminus-ssh/tests/support/mod.rs"]
mod support;

use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use support::*;
use tauminus_app::agents::AgentSessions;
use tauminus_app::held::{
    DialError, Dialled, HeldSession, HeldTerminal, HolderDial, attach, attach_later,
};
use tauminus_app::held_host::{
    HostAgent, HostHolders, HostLinks, HostSessionStore as _, HostShells, HostWay, NoHelper,
    NotKept, Reached,
};
use tauminus_app::ports::{
    AdmissionFence, BoxFuture, ConnectError, HeldAgent, HeldNote, KeptState, OutputSink, Repaint,
    SinkClosed, SshConnection, SshConnector as _, TerminalEvent, TerminalInput, TerminalStream,
};
use tauminus_app::{ScreenSnapshot, SessionConfig, SessionManager};
use tauminus_domain::agent_launch::{AgentCli, LaunchToken};
use tauminus_domain::agent_status::HostTime;
use tauminus_domain::hold::{HeldId, Launch, Launched, Nonce, Profile, Secret};
use tauminus_domain::{
    HostId, HostPath, HostRef, OsFamily, Route, SavedHost, SessionId, SessionOptions, SshTarget,
    TerminalSize,
};
use tauminus_ssh::{AgentSource, HostKeyStore, RusshConnector};
use tauminus_store::HostSessionFiles;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const GUARD: &str = env!("CARGO_BIN_EXE_tauminus-guard");
const SOON: Duration = Duration::from_secs(30);

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    let mut source = std::fs::File::open("/dev/urandom").unwrap();
    source.read_exact(&mut bytes).unwrap();
    bytes
}

/// A host with an account of its own: a home folder and the helper.
struct Host {
    sshd: Sshd,
    home: PathBuf,
    helper: PathBuf,
    client: Scratch,
    target: SshTarget,
}

impl Host {
    fn start(extra: &[&str]) -> Option<Self> {
        let sshd_bin = sshd_binary()?;
        let client = Scratch::new("held");
        keygen(
            &client.0,
            &["-q", "-t", "ed25519", "-N", "", "-f", "id", "-C", "test"],
        );
        let sshd = Sshd::start(
            &sshd_bin,
            &[&client.path("id.pub")],
            None,
            SshdOptions {
                extra: extra.iter().map(ToString::to_string).collect(),
                ..SshdOptions::default()
            },
        );
        // Short, for the path of a socket.
        let home = PathBuf::from(format!("/tmp/th-{:08x}", u32::from_be_bytes(random())));
        std::fs::create_dir(&home).unwrap();
        let home = home.canonicalize().unwrap();
        // sshd signs in as the user of these tests, whose home stays as it is.
        let helper = home.join("guard");
        let script = format!(
            "#!/bin/sh\nHOME={} SHELL=/bin/sh exec {GUARD} \"$@\"\n",
            home.display()
        );
        std::fs::write(&helper, script).unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        let auth = key_auth(&[client.path("id")]);
        let target = target(sshd.endpoint(), vec![], Route::Direct, auth);
        Some(Self {
            sshd,
            home,
            helper,
            client,
            target,
        })
    }

    /// An app that signs in when it has no connection.
    fn app(&self) -> Arc<App> {
        let known = self.client.path("known_hosts");
        let own = self.client.path("own_known_hosts");
        let store = HostKeyStore::new(vec![known], own);
        Arc::new(App {
            connector: RusshConnector::new(store, Some(self.client.0.clone()), AgentSource::None),
            target: self.target.clone(),
            helper: self.helper.to_str().unwrap().to_owned(),
            now: tokio::sync::Mutex::default(),
            down: AtomicBool::new(false),
            tries: Mutex::default(),
            unlinked: AtomicBool::new(false),
            looks: Mutex::default(),
            older: Mutex::default(),
        })
    }

    fn helper(&self, args: &[&str]) -> String {
        #[expect(clippy::disallowed_methods, reason = "a test on its own thread")]
        let out = std::process::Command::new(&self.helper)
            .args(args)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    /// The lines of the list, without the one that names the folder.
    fn sessions(&self) -> String {
        let list = self.helper(&["hold-list"]);
        let lines = list.split_inclusive('\n');
        lines.filter(|line| line.contains("\"id\"")).collect()
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        for line in self.sessions().lines() {
            let line: serde_json::Value = serde_json::from_str(line).unwrap();
            if let Some(id) = line["id"].as_str() {
                self.helper(&["hold-stop", id]);
            }
        }
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

struct App {
    connector: RusshConnector,
    target: SshTarget,
    helper: String,
    now: tokio::sync::Mutex<Option<Arc<dyn SshConnection>>>,
    /// The network is gone.
    down: AtomicBool,
    tries: Mutex<u32>,
    /// The host has no link but the terminals' own.
    unlinked: AtomicBool,
    /// Each look for the helper: whether a terminal's connection was given.
    looks: Mutex<Vec<bool>>,
    /// The only release on the host, when it is not this app's.
    older: Mutex<Option<&'static str>>,
}

impl HostWay for App {
    fn link(&self) -> BoxFuture<'_, Result<Arc<dyn SshConnection>, String>> {
        Box::pin(async move {
            *self.tries.lock().unwrap() += 1;
            if self.down.load(Ordering::Relaxed) {
                return Err("the network is gone".into());
            }
            let mut now = self.now.lock().await;
            let open = now.clone().filter(|connection| connection.is_open());
            let connection = if let Some(open) = open {
                open
            } else {
                let made = self.connector.connection(
                    &self.target,
                    ScriptedPrompter::trust(),
                    Arc::default(),
                    false,
                );
                let made = made.await.map_err(|error| error.to_string())?;
                now.insert(made).clone()
            };
            Ok(connection)
        })
    }

    fn helper(&self) -> BoxFuture<'_, Result<Reached, String>> {
        Box::pin(async move {
            Ok(Reached {
                connection: HostWay::link(self).await?,
                helper: self.helper.clone(),
            })
        })
    }

    fn nonce(&self) -> std::io::Result<Nonce> {
        Ok(random())
    }
}

const KEY: Secret = Secret::from_bytes([5; 32]);

fn session(id: HeldId, size: Option<TerminalSize>) -> HeldSession {
    HeldSession {
        id,
        secret: KEY.of_session(id),
        size,
        client: random(),
        profile: None,
    }
}

/// The account's shell.
fn launch(id: HeldId) -> Launch {
    Launch {
        session: id,
        secret: KEY.of_session(id),
        argv: Vec::new(),
        arg0: None,
        cwd: Vec::new(),
        account: true,
        env: vec![(b"TERM".to_vec(), b"xterm-256color".to_vec())],
        size: TerminalSize::default(),
        folder: Vec::new(),
        profile: Profile::default(),
        full_access: false,
        history: Launch::HISTORY,
        note: b"mine".to_vec(),
    }
}

/// Opens the account's shell as the app would.
async fn open(app: &Arc<App>) -> (HeldId, HeldTerminal) {
    let id = HeldId::from_bytes(random());
    let holders = HostHolders::new(app.clone());
    let waiting = holders.start(&launch(id)).await.unwrap();
    let dial = holders.dial(id, Some(waiting.socket));
    let size = Some(TerminalSize::default());
    let held = attach(dial, session(id, size)).await.unwrap();
    (id, held)
}

/// What the terminal shows, as its events come.
struct Screen {
    stream: TerminalStream,
    text: String,
}

impl Screen {
    fn new(held: HeldTerminal) -> Self {
        Self {
            stream: held.stream,
            text: String::new(),
        }
    }

    async fn type_in(&self, words: &str) {
        let input = TerminalInput::Data(words.as_bytes().to_vec());
        self.stream.input.send(input).await.unwrap();
    }

    /// The last event, or none while the text comes.
    async fn until(&mut self, words: &str) -> Option<TerminalEvent> {
        let come = async {
            while !self.text.contains(words) {
                match self.stream.events.recv().await {
                    Some(
                        TerminalEvent::Output(bytes)
                        | TerminalEvent::Repaint(Repaint::Rows(bytes) | Repaint::Bytes(bytes)),
                    ) => {
                        self.text.push_str(&String::from_utf8_lossy(&bytes));
                    }
                    Some(
                        TerminalEvent::Resized(_)
                        | TerminalEvent::Repaint(_)
                        | TerminalEvent::Away(_),
                    ) => {}
                    last => return last,
                }
            }
            None
        };
        let come = tokio::time::timeout(SOON, come).await;
        come.unwrap_or_else(|_| panic!("no {words:?} in {:?}", self.text))
    }
}

fn runtime() -> tokio::runtime::Runtime {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder.worker_threads(2).enable_all().build().unwrap()
}

fn shown(id: HeldId) -> SessionId {
    SessionId::new(u128::from_be_bytes(*id.as_bytes()))
}

/// Everything a user does with a shell on a host, over a link that breaks.
fn a_shell_outlives_its_connections(host: &Host) {
    runtime().block_on(async {
        let app = host.app();
        let (id, held) = open(&app).await;
        assert_eq!(held.note, b"mine");
        let mut screen = Screen::new(held);
        screen.type_in("kept=yes; echo \"in $PWD\"\n").await;
        let home = host.home.to_str().unwrap().to_owned();
        assert!(screen.until(&format!("in {home}")).await.is_none());

        // The connection breaks while the program prints. No line is lost.
        let count = "n=0; while [ $n -lt 300 ]; do n=$((n+1)); echo \"<$n>\"; sleep 0.01; done\n";
        screen.type_in(count).await;
        screen.until("<50>").await;
        host.sshd.kill_sessions();
        assert!(screen.until("<300>").await.is_none());
        let lines: Vec<u32> = (screen.text.split('<').skip(1))
            .filter_map(|part| part.split_once('>')?.0.parse().ok())
            .collect();
        assert_eq!(lines, (1..=300).collect::<Vec<_>>());

        // What is typed without a network arrives with it.
        app.down.store(true, Ordering::Relaxed);
        host.sshd.kill_sessions();
        screen.type_in("echo \"still $kept\"\n").await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        let tries = *app.tries.lock().unwrap();
        app.down.store(false, Ordering::Relaxed);
        assert!(screen.until("still yes").await.is_none());
        assert!(tries < 30, "{tries} tries in two seconds");

        // The app dies. The next one finds the shell and its screen.
        drop(screen);
        drop(app);
        let next = host.app();
        let holders = HostHolders::new(next.clone());
        let kept = holders.list().await.unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!((kept[0].id, kept[0].state), (shown(id), KeptState::Here));
        let held = attach(holders.dial(id, None), session(id, None)).await;
        let mut screen = Screen::new(held.unwrap());
        assert!(screen.until("still yes").await.is_none());
        screen.type_in("echo \"again $kept\"; exit 3\n").await;
        let end = screen.until("nothing more comes").await;
        assert!(screen.text.contains("again yes"), "{:?}", screen.text);
        assert!(
            matches!(end, Some(TerminalEvent::Exited { code: Some(3) })),
            "{end:?}"
        );
        // Its end is known, so nothing stays on the host.
        drop(screen);
        tokio::time::timeout(SOON, async {
            while !holders.list().await.unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
    });
}

#[test]
fn a_shell_on_a_host_outlives_its_connections() {
    let Some(host) = Host::start(&[]) else { return };
    a_shell_outlives_its_connections(&host);
}

#[test]
fn a_shell_outlives_its_connections_where_sockets_are_forbidden() {
    let Some(host) = Host::start(&["AllowStreamLocalForwarding no"]) else {
        return;
    };
    a_shell_outlives_its_connections(&host);
}

#[test]
fn a_dead_holder_on_a_host_is_told_as_lost() {
    let Some(host) = Host::start(&[]) else { return };
    runtime().block_on(async {
        let app = host.app();
        let (id, held) = open(&app).await;
        let mut screen = Screen::new(held);
        screen.type_in("echo up\n").await;
        screen.until("up").await;
        let line: serde_json::Value = serde_json::from_str(host.sessions().trim()).unwrap();
        assert_eq!(line["id"], id.to_string());
        let holder = i32::try_from(line["record"]["holder"].as_i64().unwrap()).unwrap();
        let holder = nix::unistd::Pid::from_raw(holder);
        nix::sys::signal::kill(holder, nix::sys::signal::Signal::SIGKILL).unwrap();
        let end = screen.until("nothing more comes").await;
        assert!(matches!(end, Some(TerminalEvent::Lost)), "{end:?}");
        // What is left goes once the app has noted the loss.
        drop(screen);
        let gone = async {
            while !host.sessions().is_empty() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tokio::time::timeout(SOON, gone).await.unwrap();
    });
}

/// As the app's own dial, which remembers what to end later.
struct Remembering {
    dial: Arc<dyn HolderDial>,
    later: AtomicBool,
}

impl HolderDial for Remembering {
    fn dial(&self) -> BoxFuture<'_, Result<Dialled, DialError>> {
        self.dial.dial()
    }

    fn patience(&self) -> Duration {
        self.dial.patience()
    }

    fn nonce(&self) -> Result<Nonce, DialError> {
        self.dial.nonce()
    }

    fn end_later(&self) -> BoxFuture<'_, bool> {
        self.later.store(true, Ordering::Relaxed);
        Box::pin(std::future::ready(true))
    }
}

#[test]
fn a_session_waits_for_its_host_when_the_app_starts() {
    let Some(host) = Host::start(&[]) else { return };
    runtime().block_on(async {
        let app = host.app();
        let (id, held) = open(&app).await;
        let mut screen = Screen::new(held);
        screen.type_in("kept=yes; echo up\n").await;
        screen.until("up").await;
        drop(screen);

        let next = host.app();
        next.down.store(true, Ordering::Relaxed);
        let holders = HostHolders::new(next.clone());
        let stream = attach_later(holders.dial(id, None), session(id, None));
        let mut screen = Screen {
            stream,
            text: String::new(),
        };
        screen.type_in("echo \"still $kept\"\n").await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        // It is told once that the host is away, and then that it is back.
        assert_eq!(
            screen.stream.events.try_recv(),
            Ok(TerminalEvent::Away(true))
        );
        assert!(screen.stream.events.try_recv().is_err());
        next.down.store(false, Ordering::Relaxed);
        let back = tokio::time::timeout(SOON, screen.stream.events.recv()).await;
        assert_eq!(back.unwrap(), Some(TerminalEvent::Away(false)));
        assert!(screen.until("still yes").await.is_none());
        // The session ends though nobody reads its last words.
        screen.stream.terminator.terminate();
        drop(screen);
        let gone = async {
            while !host.sessions().is_empty() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tokio::time::timeout(SOON, gone).await.unwrap();
    });
}

#[test]
fn a_session_closed_without_a_network_is_ended_later() {
    let Some(host) = Host::start(&[]) else { return };
    runtime().block_on(async {
        let app = host.app();
        let (id, held) = open(&app).await;
        drop(held);
        app.down.store(true, Ordering::Relaxed);
        host.sshd.kill_sessions();
        let dial = Arc::new(Remembering {
            dial: HostHolders::new(app.clone()).dial(id, None),
            later: AtomicBool::new(false),
        });
        let mut stream = attach_later(dial.clone(), session(id, None));
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!dial.later.load(Ordering::Relaxed));
        stream.terminator.terminate();
        let end = async {
            loop {
                match stream.events.recv().await {
                    Some(TerminalEvent::Away(_)) => {}
                    last => return last,
                }
            }
        };
        let end = tokio::time::timeout(Duration::from_secs(3), end).await;
        assert_eq!(end.unwrap(), Some(TerminalEvent::Closed));
        assert!(dial.later.load(Ordering::Relaxed));
        assert!(host.sessions().contains(&id.to_string()));
    });
}

impl HostLinks for App {
    fn link<'a>(&'a self, _: &'a HostId) -> BoxFuture<'a, Result<Arc<dyn SshConnection>, String>> {
        HostWay::link(self)
    }

    fn helper<'a>(
        &'a self,
        _: &'a HostId,
        own: Option<&'a Arc<dyn SshConnection>>,
    ) -> BoxFuture<'a, Result<String, NoHelper>> {
        self.looks.lock().unwrap().push(own.is_some());
        let unlinked = self.unlinked.load(Ordering::Relaxed);
        let seen = if own.is_none() && unlinked {
            Err(NoHelper::Unknown)
        } else if self.older.lock().unwrap().is_some() {
            Err(NoHelper::Absent)
        } else if std::path::Path::new(&self.helper).exists() {
            Ok(self.helper.clone())
        } else {
            Err(NoHelper::Absent)
        };
        Box::pin(std::future::ready(seen))
    }

    fn older_helper<'a>(
        &'a self,
        _: &'a HostId,
        _: Option<&'a Arc<dyn SshConnection>>,
        version: &'a str,
    ) -> BoxFuture<'a, Result<String, NoHelper>> {
        let there = *self.older.lock().unwrap() == Some(version);
        let found = there.then(|| self.helper.clone());
        Box::pin(std::future::ready(found.ok_or(NoHelper::Absent)))
    }
}

/// One run of the app, whose files are in `host.client`.
struct Run {
    app: Arc<App>,
    shells: HostShells,
    files: HostSessionFiles,
    saved: SavedHost,
}

impl Host {
    fn run(&self) -> Run {
        self.run_with(self.helper.to_str().unwrap())
    }

    /// The same where the host's name leads to `helper`.
    fn run_with(&self, helper: &str) -> Run {
        let mut app = self.app();
        helper.clone_into(&mut Arc::get_mut(&mut app).unwrap().helper);
        let folder = self.client.path("hosts");
        let shells = HostShells::new(
            app.clone(),
            Arc::new(HostSessionFiles::new(folder.clone())),
            Arc::new(|id| Ok(KEY.of_session(id))),
            Arc::new(|| Ok(random())),
            Arc::new(|_| Launch::HISTORY),
        );
        Run {
            app,
            shells: shells.unwrap(),
            files: HostSessionFiles::new(folder),
            saved: SavedHost {
                id: HostId::parse("web").unwrap(),
                identity: None,
                login: self.sshd.endpoint(),
            },
        }
    }
}

impl Run {
    async fn open(
        &self,
        id: SessionId,
        options: &SessionOptions,
    ) -> Result<TerminalStream, NotKept> {
        let connection = HostWay::link(&*self.app).await.unwrap();
        let size = TerminalSize::default();
        let note = HeldNote::default();
        (self.shells)
            .open(id, &self.saved, connection, options, size, &note)
            .await
    }
}

async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let come = async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let come = tokio::time::timeout(SOON, come).await;
    come.unwrap_or_else(|_| panic!("{what} did not happen"));
}

fn screen(stream: TerminalStream) -> Screen {
    Screen {
        stream,
        text: String::new(),
    }
}

#[test]
fn the_app_finds_its_shells_on_a_host_again() {
    let Some(host) = Host::start(&[]) else { return };
    runtime().block_on(async {
        let run = host.run();
        let folder = host.home.join("a b'c");
        std::fs::create_dir(&folder).unwrap();
        let options = SessionOptions {
            folder: Some(HostPath::parse(OsFamily::Posix, folder.to_str().unwrap()).unwrap()),
            env: vec![tauminus_domain::EnvVar::parse("MINE", "it is").unwrap()],
            ..SessionOptions::default()
        };
        let mut first = screen(run.open(SessionId::new(1), &options).await.unwrap());
        first.type_in("echo \"$MINE in $PWD\"\n").await;
        first.until(&format!("it is in {}", folder.display())).await;
        let mut second = screen(run.open(SessionId::new(2), &options).await.unwrap());
        second.type_in("exit 4\n").await;
        let end = second.until("nothing more comes").await;
        assert!(
            matches!(end, Some(TerminalEvent::Exited { code: Some(4) })),
            "{end:?} after {:?}",
            second.text
        );
        drop(second);
        eventually("forgetting the ended one", || {
            run.files.load().unwrap().len() == 1
        })
        .await;
        drop((first, run));

        // The host is away when the app starts again.
        let run = host.run();
        run.app.down.store(true, Ordering::Relaxed);
        let sessions = SessionManager::new(SessionConfig::default());
        assert_eq!(run.shells.outlive(&run.saved.id), None);
        run.shells.restore(&sessions, None).await;
        assert_eq!(run.shells.outlive(&run.saved.id), Some(Ok(())));
        // Another look, as when a page asks again, takes nothing up twice.
        run.shells.restore(&sessions, None).await;
        let shown = sessions.list();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].id, SessionId::new(1));
        assert_eq!(shown[0].meta.host, Some(run.saved.clone()));
        assert!(shown[0].outlives && shown[0].end.is_none());

        // It is closed before the host is back, and ends once it is.
        sessions.close(SessionId::new(1)).unwrap();
        eventually("writing down that it ends", || {
            run.files.load().unwrap().iter().all(|one| one.ending)
        })
        .await;
        assert_ne!(host.sessions(), "");
        drop((sessions, run));

        // Even by the next run of the app, which shows it no more.
        let run = host.run();
        let sessions = SessionManager::new(SessionConfig::default());
        run.shells.restore(&sessions, None).await;
        assert_eq!(sessions.list().len(), 0);
        eventually("ending it", || host.sessions().is_empty()).await;
        eventually("forgetting it", || run.files.load().unwrap().is_empty()).await;
    });
}

/// The screens a page was given.
#[derive(Clone, Default)]
struct Page(Arc<Mutex<Vec<ScreenSnapshot>>>, Arc<Mutex<Vec<u8>>>);

impl OutputSink for Page {
    fn send_output(&self, _: u64, bytes: Vec<u8>) -> Result<(), SinkClosed> {
        self.1.lock().unwrap().extend(bytes);
        Ok(())
    }

    fn send_exit(&self, _: Option<u32>) {}

    fn send_screen(&self, _: u64, snapshot: ScreenSnapshot) -> bool {
        self.0.lock().unwrap().push(snapshot);
        true
    }
}

/// Until the host answers nobody knows the size its terminal has. A screen
/// drawn for another one lacks rows.
#[test]
fn a_session_found_on_a_host_has_the_size_it_had() {
    let Some(host) = Host::start(&[]) else { return };
    runtime().block_on(async {
        let run = host.run();
        let id = SessionId::new(1);
        let opened = run.open(id, &SessionOptions::default()).await.unwrap();
        let mut first = screen(opened);
        let size = TerminalSize::new(90, 38).unwrap();
        let input = &first.stream.input;
        input.send(TerminalInput::Resize(size)).await.unwrap();
        let count = "i=0; while [ $i -lt 50 ]; do i=$((i+1)); echo \"line $i.\"; done\n";
        first.type_in(count).await;
        first.until("line 50.").await;
        drop((first, run));

        let run = host.run();
        let sessions = SessionManager::new(SessionConfig::default());
        run.shells.restore(&sessions, None).await;
        let grid = sessions.watch_local_control(id).unwrap();
        eventually("its size", || grid.borrow().2 == size).await;
        // A page that loads now gets the whole screen.
        let page = Page::default();
        sessions.attach_view(id, page.clone()).await.unwrap();
        eventually("its screen", || {
            page.0.lock().unwrap().iter().any(|shot| {
                let whole = (14..=50).all(|n| shot.contents.contains(&format!("line {n}.")));
                shot.size == size && whole
            })
        })
        .await;
        // Another look leaves it alone: the page still hears it.
        run.shells.restore(&sessions, None).await;
        for n in 1..=3 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let words = format!("echo again$(({n}*11))\n").into_bytes();
            sessions.write(id, words).await.unwrap();
            let answer = format!("again{}", n * 11);
            eventually("its answer", || {
                String::from_utf8_lossy(&page.1.lock().unwrap()).contains(&answer)
            })
            .await;
        }
        sessions.close(id).unwrap();
        eventually("ending it", || host.sessions().is_empty()).await;
    });
}

/// The app was updated, and the helper on the host was not.
#[test]
fn a_session_is_reached_with_the_release_that_started_it() {
    let Some(host) = Host::start(&["AllowStreamLocalForwarding no"]) else {
        return;
    };
    runtime().block_on(async {
        let run = host.run();
        let options = SessionOptions::default();
        for id in [1, 2] {
            let opened = run.open(SessionId::new(id), &options).await.unwrap();
            let mut first = screen(opened);
            first.type_in("kept=yes; echo up\n").await;
            first.until("up").await;
        }
        let mut records = run.files.load().unwrap();
        for record in &mut records {
            let now = record.helper.replace("0.0.1".into());
            assert_eq!(now.as_deref(), Some(env!("CARGO_PKG_VERSION")));
            run.files.save(record).unwrap();
        }
        drop(run);

        let run = host.run();
        *run.app.older.lock().unwrap() = Some("0.0.1");
        let sessions = SessionManager::new(SessionConfig::default());
        run.shells.restore(&sessions, None).await;
        eventually("reaching both", || {
            sessions
                .list()
                .iter()
                .filter(|one| one.keeper.is_some())
                .count()
                == 2
        })
        .await;
        // It is ended with that one too, by this run or by a later one.
        sessions.close(SessionId::new(1)).unwrap();
        run.app.down.store(true, Ordering::Relaxed);
        host.sshd.kill_sessions();
        sessions.close(SessionId::new(2)).unwrap();
        eventually("writing down that it ends", || {
            run.files.load().unwrap().iter().all(|one| one.ending)
        })
        .await;
        drop((sessions, run));
        let run = host.run();
        *run.app.older.lock().unwrap() = Some("0.0.1");
        let sessions = SessionManager::new(SessionConfig::default());
        run.shells.restore(&sessions, None).await;
        eventually("ending both", || host.sessions().is_empty()).await;
        eventually("forgetting both", || run.files.load().unwrap().is_empty()).await;
    });
}

/// The same process over an update, with a connection for each step.
#[test]
fn a_session_on_a_host_goes_on_with_a_new_release() {
    let Some(mut host) = Host::start(&[]) else {
        return;
    };
    let program = std::fs::read(GUARD).unwrap();
    // An install makes a folder for each release.
    let install = |folder: &str| {
        let folder = host.home.join("r").join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("tauminus");
        std::fs::write(&file, &program).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
        file
    };
    let old = install("0.0.1");
    install(env!("CARGO_PKG_VERSION"));
    let script = format!(
        "#!/bin/sh\nHOME={} SHELL=/bin/sh exec {} \"$@\"\n",
        host.home.display(),
        old.display()
    );
    host.helper = host.home.join("old");
    std::fs::write(&host.helper, script).unwrap();
    std::fs::set_permissions(&host.helper, std::fs::Permissions::from_mode(0o755)).unwrap();

    runtime().block_on(async {
        let run = host.run();
        let options = SessionOptions::default();
        let id = SessionId::new(1);
        drop(run.open(id, &options).await.unwrap());
        drop(run);
        // The next run of the app.
        let run = host.run();
        let sessions = SessionManager::new(SessionConfig::default());
        run.shells.restore(&sessions, None).await;
        eventually("reaching it", || sessions.list()[0].keeper.is_some()).await;
        let holder = || {
            let list = host.sessions();
            let line: serde_json::Value = serde_json::from_str(list.trim()).unwrap();
            line["record"]["holder"].as_u64().unwrap()
        };
        let before = holder();
        let digest = tauminus_app::project_files::sha256_hex(&program);
        let mut sha256 = [0; 32];
        for (n, byte) in sha256.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&digest[2 * n..2 * n + 2], 16).unwrap();
        }
        let version = env!("CARGO_PKG_VERSION").to_owned();
        let release = tauminus_domain::hold::Upgrade { version, sha256 };
        assert_eq!(sessions.renew(id, vec![release]).await, Ok(()));
        assert_eq!(holder(), before);
        sessions.write(id, b"exit 3\n".to_vec()).await.unwrap();
        eventually("its end", || {
            let end = sessions.list()[0].end;
            end.is_some_and(|end| end.code == Some(3) && !end.lost)
        })
        .await;
    });
}

#[test]
fn an_agent_on_a_host_outlives_the_app() {
    let Some(host) = Host::start(&[]) else { return };
    runtime().block_on(async {
        let run = host.run();
        let folder = host.home.join("work");
        std::fs::create_dir(&folder).unwrap();
        let script =
            r#"printf 'at %s as %s with [%s]\n' "$PWD" "$MINE" "$1"; read -r line; echo "heard $line"; read -r line; exit 6"#;
        let agent = HostAgent {
            argv: ["sh", "-c", script, "sh", "a 'b' $c"]
                .map(str::to_owned)
                .into(),
            env: vec![("MINE".into(), "it's".into())],
            folder: Some(folder.to_str().unwrap().into()),
        };
        let token = LaunchToken::from_bytes([7; 16]);
        let note = HeldNote {
            agent: Some(HeldAgent::new(&token, AgentCli::Codex, None, None, None)),
            full_access: true,
        };
        let start = async |id, agent: &HostAgent, fence: &AdmissionFence| {
            let connection = HostWay::link(&*run.app).await.unwrap();
            let (id, size) = (SessionId::new(id), TerminalSize::default());
            (run.shells)
                .open_agent(id, &run.saved, connection, agent, size, &note, fence)
                .await
        };

        // The saved hosts change after somebody decided to start it.
        let revision = tokio::sync::watch::Sender::new(0);
        let fence = AdmissionFence::new(revision.subscribe(), Arc::default());
        revision.send_replace(1);
        let refused = start(1, &agent, &fence).await;
        assert!(
            matches!(refused, Err(NotKept::Failed(_))),
            "{:?}",
            refused.err()
        );
        assert_eq!(run.files.load().unwrap(), []);
        let fence = AdmissionFence::new(revision.subscribe(), Arc::default());
        let nowhere = HostAgent {
            folder: Some("/no/such/folder".into()),
            ..agent.clone()
        };
        let refused = start(2, &nowhere, &fence).await;
        assert!(
            matches!(refused, Err(NotKept::Failed(_))),
            "{:?}",
            refused.err()
        );

        let mut shown = screen(start(3, &agent, &fence).await.unwrap());
        let place = folder.canonicalize().unwrap();
        let words = format!("at {} as it's with [a 'b' $c]", place.display());
        assert!(shown.until(&words).await.is_none(), "{}", shown.text);
        drop((shown, run));

        // The next run of the app has it in the list of agents again.
        let run = host.run();
        run.app.down.store(true, Ordering::Relaxed);
        let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
        let agents = Arc::new(AgentSessions::new(Arc::clone(&sessions), || HostTime(7)));
        let screens = tauminus_agents::AgentScreens::new(
            tauminus_agents::RuleBook::built_in(),
            tokio::runtime::Handle::current(),
        );
        run.shells
            .restore(&sessions, Some((&agents, &screens)))
            .await;
        let rows = agents.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].key.host, HostRef::Saved(run.saved.id.clone()));
        assert_eq!(rows[0].attached, Some(SessionId::new(3)));
        assert_eq!(rows[0].cli, Some(AgentCli::Codex));
        let shown = sessions.list();
        assert!(shown.len() == 1 && shown[0].outlives && shown[0].meta.agent);
        // Its host is known by name only: the vault types nothing for it.
        assert_eq!(shown[0].meta.host, None);
        assert_eq!(shown[0].meta.saved_host(), Some(&run.saved.id));
        run.app.down.store(false, Ordering::Relaxed);
        let id = SessionId::new(3);
        // Typed while its host is still on the way back.
        sessions.write(id, b"go\r".to_vec()).await.unwrap();
        eventually("its answer", || {
            let (tail, _) = sessions.tail(id).unwrap();
            String::from_utf8_lossy(&tail).contains("heard go")
        })
        .await;
        sessions.write(id, b"\r".to_vec()).await.unwrap();
        eventually("its end", || {
            sessions
                .list()
                .iter()
                .all(|one| one.end.is_some_and(|end| end.code == Some(6)))
        })
        .await;
        eventually("leaving the list", || {
            agents.rows().iter().all(|row| row.attached.is_none())
        })
        .await;
        eventually("forgetting it", || run.files.load().unwrap().is_empty()).await;
    });
}

/// A link to `port` that carries `speed` bytes in a second to this side.
async fn slow_link(port: u16, speed: u32) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let here = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((near, _)) = listener.accept().await {
            let far = tokio::net::TcpStream::connect(("127.0.0.1", port)).await;
            let far = far.unwrap();
            // As one router would: it holds nothing back.
            near.set_nodelay(true).unwrap();
            far.set_nodelay(true).unwrap();
            let (mut from, mut to) = far.into_split();
            let (mut typed, mut shown) = near.into_split();
            tokio::spawn(async move { tokio::io::copy(&mut typed, &mut to).await });
            tokio::spawn(async move {
                let mut bytes = [0; 2048];
                let mut free = tokio::time::Instant::now();
                while let Ok(n @ 1..) = from.read(&mut bytes).await {
                    let takes = Duration::from_secs(1) * u32::try_from(n).unwrap() / speed;
                    // A timer that fires late makes the link no slower.
                    let late = tokio::time::Instant::now() - Duration::from_millis(10);
                    free = free.max(late) + takes;
                    tokio::time::sleep_until(free).await;
                    if shown.write_all(&bytes[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    here
}

#[test]
fn a_flood_in_one_session_does_not_hold_up_the_keys_of_another() {
    const SPEED: u32 = 1_000_000;
    let Some(mut host) = Host::start(&[]) else {
        return;
    };
    runtime().block_on(async {
        let mut endpoint = host.sshd.endpoint();
        endpoint.port = slow_link(endpoint.port, SPEED).await;
        let auth = key_auth(&[host.client.path("id")]);
        host.target = target(endpoint, vec![], Route::Direct, auth);
        let app = host.app();
        let (_, flood) = open(&app).await;
        let (_, typed) = open(&app).await;
        let mut flood = Screen::new(flood);
        let mut typed = Screen::new(typed);
        typed
            .type_in("stty -icanon -echo; echo rea''dy; cat\n")
            .await;
        typed.until("ready").await;
        flood
            .type_in("yes 0123456789012345678901234567890123456789\n")
            .await;
        flood.until("0123456789\r\n0123").await;
        let shown = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = Arc::clone(&shown);
        tokio::spawn(async move {
            while let Some(event) = flood.stream.events.recv().await {
                if let TerminalEvent::Output(bytes) = event {
                    count.fetch_add(bytes.len(), Ordering::Relaxed);
                }
            }
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        let (began, before) = (std::time::Instant::now(), shown.load(Ordering::Relaxed));
        let mut waits = Vec::new();
        for _ in 0..100 {
            typed.text.clear();
            let at = std::time::Instant::now();
            typed.type_in("k").await;
            typed.until("k").await;
            waits.push(at.elapsed());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let bytes = shown.load(Ordering::Relaxed) - before;
        let speed = f64::from(u32::try_from(bytes).unwrap()) / began.elapsed().as_secs_f64();
        waits.sort_unstable();
        // A queue that fills up holds every key up. A busy machine does so to a
        // few of them.
        assert!(
            waits[50] <= Duration::from_millis(50) && waits[98] <= Duration::from_millis(150),
            "{waits:?}, {speed} B/s"
        );
        assert!(speed > 0.7 * f64::from(SPEED), "{speed} B/s");
    });
}

/// A server closes the input of a command as soon as that ends, and on a slow
/// network the launch comes later than the command.
#[test]
fn a_launch_may_come_long_after_its_command() {
    let Some(host) = Host::start(&[]) else { return };
    runtime().block_on(async {
        let app = host.app();
        let connection = HostWay::link(&*app).await.unwrap();
        let command = format!("{} hold", app.helper);
        let mut pipe = connection.open_pipe(&command).await.unwrap();
        let id = HeldId::from_bytes(random());
        let launch = launch(id).encode();
        for part in launch.chunks(launch.len() / 3 + 1) {
            tokio::time::sleep(Duration::from_millis(400)).await;
            pipe.write_all(part).await.unwrap();
            pipe.flush().await.unwrap();
        }
        let len = tokio::time::timeout(SOON, pipe.read_u32()).await.unwrap();
        let mut said = vec![0; usize::try_from(len.unwrap()).unwrap()];
        pipe.read_exact(&mut said).await.unwrap();
        let said = Launched::decode(&said).unwrap();
        assert!(matches!(said, Launched::Ready { .. }), "{said:?}");
        // Nothing of the holder keeps the command's channel open.
        let mut more = Vec::new();
        let end = tokio::time::timeout(Duration::from_secs(3), pipe.read_to_end(&mut more));
        assert_eq!(end.await.unwrap().unwrap(), 0);
    });
}

/// The connection is dead and nobody knows yet, as the network just went.
#[test]
fn a_quit_right_after_the_network_went_still_ends_the_session() {
    let Some(host) = Host::start(&[]) else { return };
    runtime().block_on(async {
        let run = host.run();
        let options = SessionOptions::default();
        let stream = run.open(SessionId::new(1), &options).await.unwrap();
        let mut shell = screen(stream);
        shell.type_in("echo up\n").await;
        shell.until("up").await;
        let line: serde_json::Value = serde_json::from_str(host.sessions().trim()).unwrap();
        let holder = i32::try_from(line["record"]["holder"].as_i64().unwrap()).unwrap();
        let holder = nix::unistd::Pid::from_raw(holder);
        nix::sys::signal::kill(holder, nix::sys::signal::Signal::SIGSTOP).unwrap();
        shell.stream.terminator.terminate();
        // The app waits no longer than two seconds for a session to end.
        let known = async {
            while !run.files.load().unwrap().iter().all(|one| one.ending) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let known = tokio::time::timeout(Duration::from_secs(1), known).await;
        run.app.down.store(true, Ordering::Relaxed);
        host.sshd.kill_sessions();
        drop((shell, run));
        nix::sys::signal::kill(holder, nix::sys::signal::Signal::SIGCONT).unwrap();
        known.expect("the wish to end it is written down");

        let run = host.run();
        let sessions = SessionManager::new(SessionConfig::default());
        run.shells.restore(&sessions, None).await;
        assert_eq!(sessions.list().len(), 0);
        eventually("ending it", || host.sessions().is_empty()).await;
        eventually("forgetting it", || run.files.load().unwrap().is_empty()).await;
    });
}

/// The user closes the tab while it still opens.
#[test]
fn an_open_that_is_given_up_leaves_nothing_on_the_host() {
    let Some(host) = Host::start(&[]) else { return };
    runtime().block_on(async {
        let run = host.run();
        let options = SessionOptions::default();
        let mut given_up = 0;
        for (n, after) in [0, 2, 5, 10, 20, 35, 50, 80, 120, 200, 400]
            .into_iter()
            .enumerate()
        {
            let id = SessionId::new(100 + n as u128);
            let open = run.open(id, &options);
            let opened = tokio::time::timeout(Duration::from_millis(after), open).await;
            match opened {
                Err(_) => given_up += 1,
                Ok(stream) => stream.unwrap().terminator.terminate(),
            }
        }
        assert!(given_up > 2, "{given_up}");
        eventually("ending all of them", || host.sessions().is_empty()).await;
        eventually("forgetting them", || run.files.load().unwrap().is_empty()).await;
    });
}

#[test]
fn what_a_holder_cannot_give_is_left_to_the_app() {
    let Some(host) = Host::start(&[]) else { return };
    runtime().block_on(async {
        let run = host.run();
        let folder = |path: &str| SessionOptions {
            folder: Some(HostPath::parse(OsFamily::Posix, path).unwrap()),
            ..SessionOptions::default()
        };
        let missing = run
            .open(SessionId::new(1), &folder("/no/such/folder"))
            .await;
        // That says nothing of other terminals there.
        assert_eq!(run.shells.outlive(&run.saved.id), None);
        match missing {
            Err(NotKept::Failed(ConnectError::FolderUnavailable(_))) => {}
            Err(why) => panic!("it failed for another reason: {why}"),
            Ok(_) => panic!("a shell opened in another folder"),
        }
        let keys = SessionOptions {
            forward_agent: true,
            ..SessionOptions::default()
        };
        let shell = SessionOptions {
            shell: Some(("/no/such/shell".into(), Vec::new())),
            ..SessionOptions::default()
        };
        for options in [keys, shell] {
            let plain = run.open(SessionId::new(2), &options).await;
            assert!(matches!(plain, Err(NotKept::Plain(_))), "{options:?}");
            assert!(matches!(run.shells.outlive(&run.saved.id), Some(Err(_))));
        }
        assert_eq!(run.files.load().unwrap(), []);
        eventually("nothing staying", || host.sessions().is_empty()).await;
    });
}

#[test]
fn a_terminal_looks_for_a_helper_only_where_one_was_seen() {
    let Some(host) = Host::start(&[]) else { return };
    runtime().block_on(async {
        let options = SessionOptions::default();
        // A host this computer knows nothing of, and which has no link yet.
        let run = host.run();
        run.app.unlinked.store(true, Ordering::Relaxed);
        let plain = run.open(SessionId::new(1), &options).await;
        assert!(matches!(plain, Err(NotKept::Plain(_))));
        assert_eq!(*run.app.looks.lock().unwrap(), [false]);
        // Its link shows the helper, and the next run of the app knows.
        run.app.unlinked.store(false, Ordering::Relaxed);
        drop(run.open(SessionId::new(2), &options).await.unwrap());
        assert_eq!(run.shells.outlive(&run.saved.id), Some(Ok(())));
        drop(run);
        let run = host.run();
        run.app.unlinked.store(true, Ordering::Relaxed);
        drop(run.open(SessionId::new(3), &options).await.unwrap());
        assert!(run.app.looks.lock().unwrap()[0]);
        assert_eq!(run.files.load().unwrap().len(), 2);

        // It was removed from the host.
        let script = std::fs::read(&host.helper).unwrap();
        std::fs::remove_file(&host.helper).unwrap();
        for given in [true, false] {
            run.app.looks.lock().unwrap().clear();
            let plain = run.open(SessionId::new(4), &options).await;
            assert!(matches!(plain, Err(NotKept::Plain(_))));
            assert_eq!(*run.app.looks.lock().unwrap(), [given]);
        }
        std::fs::write(&host.helper, script).unwrap();
        std::fs::set_permissions(&host.helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    });
}

/// The same name leads to another machine, or the home folder is not there:
/// neither says that the session is over.
#[test]
fn a_session_is_not_lost_because_another_machine_does_not_know_it() {
    // A socket of another machine cannot be reached, as here none can.
    let Some(host) = Host::start(&["AllowStreamLocalForwarding no"]) else {
        return;
    };
    runtime().block_on(async {
        let run = host.run();
        let opened = run
            .open(SessionId::new(1), &SessionOptions::default())
            .await;
        let mut first = screen(opened.unwrap());
        first.type_in("echo up\n").await;
        first.until("up").await;
        drop((first, run));

        for made in [false, true] {
            let other = host.home.join(format!("other-{made}"));
            std::fs::create_dir(&other).unwrap();
            let guard = other.join("guard");
            let script = format!(
                "#!/bin/sh\nHOME={} SHELL=/bin/sh exec {GUARD} \"$@\"\n",
                other.display()
            );
            std::fs::write(&guard, script).unwrap();
            std::fs::set_permissions(&guard, std::fs::Permissions::from_mode(0o755)).unwrap();
            let run = host.run_with(guard.to_str().unwrap());
            if made {
                // It keeps sessions of its own.
                let options = SessionOptions::default();
                let opened = run.open(SessionId::new(2), &options).await;
                screen(opened.unwrap()).stream.terminator.terminate();
            }
            let sessions = SessionManager::new(SessionConfig::default());
            run.shells.restore(&sessions, None).await;
            tokio::time::sleep(Duration::from_secs(3)).await;
            let shown = sessions.list();
            let one = shown
                .iter()
                .find(|one| one.id == SessionId::new(1))
                .unwrap();
            assert_eq!(one.end, None);
            let records = run.files.load().unwrap();
            let id = HeldId::from_bytes(1_u128.to_be_bytes()).to_string();
            assert!(records.iter().any(|record| record.id == id));
            assert!(host.sessions().contains("running"));
        }
        // On its own machine it is there again.
        let run = host.run();
        let sessions = SessionManager::new(SessionConfig::default());
        run.shells.restore(&sessions, None).await;
        sessions.close(SessionId::new(1)).unwrap();
        eventually("ending it", || host.sessions().is_empty()).await;
    });
}

#[test]
fn a_host_that_is_removed_takes_its_sessions_along() {
    let Some(host) = Host::start(&[]) else { return };
    runtime().block_on(async {
        let run = host.run();
        let mut screens = Vec::new();
        // More than the server lets one connection do at once.
        for id in 1..=14 {
            let opened = run
                .open(SessionId::new(id), &SessionOptions::default())
                .await;
            let mut one = screen(opened.unwrap());
            one.type_in("echo up\n").await;
            one.until("up").await;
            screens.push(one);
        }
        let other = HostId::parse("other").unwrap();
        assert_eq!(run.shells.removing(&other).await.end().await, 0);
        assert_eq!(run.files.load().unwrap().len(), 14);
        // The app could not write that the host is gone.
        drop(run.shells.removing(&run.saved.id).await);
        assert_eq!(host.sessions().lines().count(), 14);
        assert_eq!(run.files.load().unwrap().len(), 14);
        // Once it is, nothing leads there any more.
        let removing = run.shells.removing(&run.saved.id).await;
        run.app.down.store(true, Ordering::Relaxed);
        assert_eq!(removing.end().await, 0);
        run.app.down.store(false, Ordering::Relaxed);
        assert_eq!(host.sessions(), "");
        assert_eq!(run.files.load().unwrap(), []);

        // The link may just be coming back.
        let opened = run
            .open(SessionId::new(3), &SessionOptions::default())
            .await;
        let mut one = screen(opened.unwrap());
        one.type_in("echo up\n").await;
        one.until("up").await;
        drop(one);
        run.app.down.store(true, Ordering::Relaxed);
        host.sshd.kill_sessions();
        let back = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            run.app.down.store(false, Ordering::Relaxed);
        };
        let (removing, ()) = tokio::join!(run.shells.removing(&run.saved.id), back);
        assert_eq!(removing.end().await, 0);
        assert_eq!(host.sessions(), "");

        // One that cannot be reached is forgotten, and holds up nothing.
        let opened = run
            .open(SessionId::new(4), &SessionOptions::default())
            .await;
        let mut one = screen(opened.unwrap());
        one.type_in("echo up\n").await;
        one.until("up").await;
        run.app.down.store(true, Ordering::Relaxed);
        host.sshd.kill_sessions();
        let began = std::time::Instant::now();
        assert_eq!(run.shells.removing(&run.saved.id).await.end().await, 1);
        assert!(began.elapsed() < Duration::from_secs(12));
        assert_eq!(run.files.load().unwrap(), []);
        // Its tab closes at once, though nobody can end it any more.
        one.stream.terminator.terminate();
        let end = one.until("nothing more comes").await;
        assert!(matches!(end, Some(TerminalEvent::Closed)), "{end:?}");
    });
}

/// Three are ended at once, and three that cannot end must not keep the rest
/// from it.
#[test]
fn sessions_that_do_not_end_hold_up_no_other_on_a_removed_host() {
    let Some(host) = Host::start(&[]) else { return };
    let guard = host.home.join("stuck");
    let stuck: Vec<_> = (1..=3_u128)
        .map(|id| HeldId::from_bytes(id.to_be_bytes()).to_string())
        .collect();
    let script = format!(
        "#!/bin/sh\ncase \"$1 $2\" in \"hold-stop {}\") exit 1;; esac\nexec {} \"$@\"\n",
        stuck.join("\" | \"hold-stop "),
        host.helper.display(),
    );
    std::fs::write(&guard, script).unwrap();
    std::fs::set_permissions(&guard, std::fs::Permissions::from_mode(0o755)).unwrap();
    runtime().block_on(async {
        let run = host.run_with(guard.to_str().unwrap());
        for id in 1..=7 {
            let opened = run
                .open(SessionId::new(id), &SessionOptions::default())
                .await;
            let mut one = screen(opened.unwrap());
            one.type_in("echo up\n").await;
            one.until("up").await;
        }
        assert_eq!(run.shells.removing(&run.saved.id).await.end().await, 3);
        let left = host.sessions();
        assert_eq!(left.lines().count(), 3, "{left}");
        assert!(stuck.iter().all(|id| left.contains(id)), "{left}");
        assert_eq!(run.files.load().unwrap(), []);
    });
}

#[test]
fn a_session_without_its_key_is_shown_and_not_forgotten() {
    let Some(host) = Host::start(&[]) else { return };
    runtime().block_on(async {
        let run = host.run();
        let opened = run
            .open(SessionId::new(1), &SessionOptions::default())
            .await;
        let mut one = screen(opened.unwrap());
        one.type_in("echo up\n").await;
        one.until("up").await;
        drop((one, run));
        let mut run = host.run();
        run.shells = HostShells::new(
            run.app.clone(),
            Arc::new(HostSessionFiles::new(host.client.path("hosts"))),
            Arc::new(|_| Err("the keychain is locked".into())),
            Arc::new(|| Ok(random())),
            Arc::new(|_| Launch::HISTORY),
        )
        .unwrap();
        let sessions = SessionManager::new(SessionConfig::default());
        run.shells.restore(&sessions, None).await;
        let end = sessions.list()[0].end.unwrap();
        assert!(end.lost && end.code.is_none());
        assert_eq!(run.files.load().unwrap().len(), 1);
        assert!(host.sessions().contains("running"));
    });
}
