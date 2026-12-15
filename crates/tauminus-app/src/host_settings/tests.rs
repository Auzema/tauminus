// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use tauminus_domain::settings::Registry;

use super::*;
use crate::ports::{BoxFuture, ExecOutput};
use crate::settings::MemorySettingsStore;
use crate::state::MemoryStateStore;

const RUNTIME: &str = "agents.defaultRuntime";

/// One saved host: its settings file, and whether a connection to it is
/// open. It answers only the two scripts of this module, and only over an
/// open connection, as `live_only` asks. A write replaces the file only
/// while it still has the checksum the writer read, as the script does.
#[derive(Default)]
struct Host {
    file: Mutex<Option<Vec<u8>>>,
    offline: AtomicBool,
    requests: Mutex<Vec<ExecRequest>>,
    /// Reads answered so far.
    reads: AtomicUsize,
    /// Another device's writes: after the read numbered first (from 1), the
    /// file becomes the bytes.
    others: Mutex<Vec<(usize, Vec<u8>)>>,
}

/// What `cksum` stands for in the fake: any value that changes with the file.
fn checksum(file: Option<&[u8]>) -> String {
    file.map_or_else(
        || NO_FILE.to_owned(),
        |bytes| {
            let mut hasher = DefaultHasher::new();
            bytes.hash(&mut hasher);
            format!("{} {}", hasher.finish(), bytes.len())
        },
    )
}

impl Host {
    /// Another device stores `settings` on the host right after read `after`.
    fn other_writes_after(&self, after: usize, settings: &str) {
        let bytes = format!(r#"{{"version":1,"settings":{settings}}}"#).into_bytes();
        self.others.lock().unwrap().push((after, bytes));
    }

    fn writes(&self) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.argv.get(2).map(String::as_str) == Some(WRITE))
            .count()
    }

    fn file(&self) -> Option<String> {
        self.file
            .lock()
            .unwrap()
            .as_ref()
            .map(|bytes| String::from_utf8(bytes.clone()).unwrap())
    }
}

fn finished(stdout: Vec<u8>) -> ExecOutput {
    ExecOutput {
        code: Some(0),
        post_pin_error: None,
        stdout,
        stderr: Vec::new(),
        truncated: false,
        stopped_at_cap: false,
    }
}

struct Exec(Arc<Host>);

impl HostExec for Exec {
    fn run<'a>(
        &'a self,
        host: &'a HostRef,
        request: ExecRequest,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        Box::pin(async move {
            assert_eq!(host, &HostRef::Saved(id()));
            assert!(request.live_only, "a setting never logs in to a host");
            self.0.requests.lock().unwrap().push(request.clone());
            if self.0.offline.load(Ordering::SeqCst) {
                return Err(ExecError::Unreachable("not connected".into()));
            }
            let script = request.argv.get(2).map(String::as_str);
            match script {
                Some(READ) => {
                    let mut file = self.0.file.lock().unwrap();
                    let mut out = checksum(file.as_deref()).into_bytes();
                    out.push(b'\n');
                    out.extend(file.clone().unwrap_or_default());
                    let read = self.0.reads.fetch_add(1, Ordering::SeqCst) + 1;
                    let mut others = self.0.others.lock().unwrap();
                    if let Some(at) = others.iter().position(|(after, _)| *after == read) {
                        *file = Some(others.remove(at).1);
                    }
                    Ok(finished(out))
                }
                Some(WRITE) => {
                    let mut file = self.0.file.lock().unwrap();
                    if request.argv.get(4) != Some(&checksum(file.as_deref())) {
                        return Ok(ExecOutput {
                            code: Some(MOVED),
                            ..finished(Vec::new())
                        });
                    }
                    *file = request.stdin.clone();
                    Ok(finished(Vec::new()))
                }
                other => panic!("unexpected script {other:?}"),
            }
        })
    }
}

fn id() -> HostId {
    HostId::parse("build").unwrap()
}

/// A device: its own settings book, over its own files.
async fn device() -> SettingsBook {
    SettingsBook::open(
        Registry::builtin(),
        Arc::new(MemorySettingsStore::new()),
        Arc::new(MemoryStateStore::new()),
    )
    .await
    .unwrap()
}

fn runtime(book: &SettingsBook) -> (Value, ValueSource) {
    book.get(RUNTIME, Some(&id())).unwrap()
}

#[tokio::test]
async fn a_second_device_reads_the_runtime_the_first_stored_on_the_host() {
    let host = Arc::new(Host::default());
    let settings = HostSettings::new(Arc::new(Exec(Arc::clone(&host))));
    let (first, second) = (device().await, device().await);

    settings
        .write(&first, &id(), RUNTIME, Some(Value::Text("tmux".into())))
        .await
        .unwrap();
    assert_eq!(
        runtime(&first),
        (Value::Text("tmux".into()), ValueSource::Host)
    );
    let saved: Json = serde_json::from_str(&host.file().unwrap()).unwrap();
    assert_eq!(saved["version"], 1);
    assert_eq!(saved["settings"][RUNTIME], "tmux");

    // The second device has never seen the edit until it reads the host.
    assert_eq!(runtime(&second).1, ValueSource::Default);
    settings.refresh(&second, &id()).await.unwrap();
    assert_eq!(
        runtime(&second),
        (Value::Text("tmux".into()), ValueSource::Host)
    );

    // Removing the host's value reaches the other device the same way.
    settings.write(&second, &id(), RUNTIME, None).await.unwrap();
    assert_eq!(runtime(&second).1, ValueSource::Default);
    settings.refresh(&first, &id()).await.unwrap();
    assert_eq!(
        runtime(&first),
        (Value::Text("plain".into()), ValueSource::Default)
    );
}

#[tokio::test]
async fn an_offline_write_is_refused_and_changes_neither_the_host_nor_the_device() {
    let host = Arc::new(Host::default());
    let settings = HostSettings::new(Arc::new(Exec(Arc::clone(&host))));
    let book = device().await;
    settings
        .write(&book, &id(), RUNTIME, Some(Value::Text("tmux".into())))
        .await
        .unwrap();
    let before = host.file();

    host.offline.store(true, Ordering::SeqCst);
    let refused = settings
        .write(&book, &id(), RUNTIME, Some(Value::Text("plain".into())))
        .await
        .unwrap_err();
    assert!(matches!(refused, HostSettingsError::Offline), "{refused}");
    let cleared = settings
        .write(&book, &id(), RUNTIME, None)
        .await
        .unwrap_err();
    assert!(matches!(cleared, HostSettingsError::Offline), "{cleared}");
    let reset = settings
        .reset_group(&book, &id(), "agents")
        .await
        .unwrap_err();
    assert!(matches!(reset, HostSettingsError::Offline), "{reset}");
    assert_eq!(host.file(), before);
    assert_eq!(
        runtime(&book),
        (Value::Text("tmux".into()), ValueSource::Host)
    );

    // A refresh while offline keeps the last value read.
    let stale = settings.refresh(&book, &id()).await.unwrap_err();
    assert!(matches!(stale, HostSettingsError::Offline), "{stale}");
    assert_eq!(
        runtime(&book),
        (Value::Text("tmux".into()), ValueSource::Host)
    );
}

#[tokio::test]
async fn other_settings_and_bad_values_ask_nothing_of_the_host() {
    let host = Arc::new(Host::default());
    let settings = HostSettings::new(Arc::new(Exec(Arc::clone(&host))));
    let book = device().await;
    let other = settings
        .write(
            &book,
            &id(),
            "agents.claudeArgs",
            Some(Value::Text("-v".into())),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(other, HostSettingsError::NotStoredOnHost(_)),
        "{other}"
    );
    let bad = settings
        .write(&book, &id(), RUNTIME, Some(Value::Text("screen".into())))
        .await
        .unwrap_err();
    assert!(matches!(bad, HostSettingsError::Book(_)), "{bad}");
    // A group without a setting stored on the host has nothing to reset there.
    settings
        .reset_group(&book, &id(), "notifications")
        .await
        .unwrap();
    assert!(host.requests.lock().unwrap().is_empty());
    assert_eq!(host.file(), None);
}

#[tokio::test]
async fn keys_of_a_newer_build_survive_and_unfit_values_are_left_out() {
    let host = Arc::new(Host::default());
    *host.file.lock().unwrap() = Some(
        br#"{"version":1,"settings":{"agents.defaultRuntime":"screen","agents.future":7}}"#
            .to_vec(),
    );
    let settings = HostSettings::new(Arc::new(Exec(Arc::clone(&host))));
    let book = device().await;
    settings.refresh(&book, &id()).await.unwrap();
    assert_eq!(runtime(&book).1, ValueSource::Default);

    settings
        .write(&book, &id(), RUNTIME, Some(Value::Text("tmux".into())))
        .await
        .unwrap();
    let saved: Json = serde_json::from_str(&host.file().unwrap()).unwrap();
    assert_eq!(saved["settings"]["agents.future"], 7);
    assert_eq!(saved["settings"][RUNTIME], "tmux");

    *host.file.lock().unwrap() = Some(br#"{"version":2,"settings":{}}"#.to_vec());
    let newer = settings
        .write(&book, &id(), RUNTIME, None)
        .await
        .unwrap_err();
    assert!(matches!(newer, HostSettingsError::Unreadable(_)), "{newer}");
    assert_eq!(
        runtime(&book),
        (Value::Text("tmux".into()), ValueSource::Host)
    );
}

#[tokio::test]
async fn an_upgrade_moves_an_existing_override_to_the_host_and_a_later_clear_still_clears() {
    let host = Arc::new(Host::default());
    let settings = HostSettings::new(Arc::new(Exec(Arc::clone(&host))));
    let (upgraded, other, late) = (device().await, device().await, device().await);
    // Before settings moved to the host, each device kept its own override.
    for (book, value) in [(&upgraded, "tmux"), (&late, "plain")] {
        book.write(&Scope::Host(id()), RUNTIME, Value::Text(value.into()))
            .await
            .unwrap();
    }

    // The first read of a host that has no file keeps the override and
    // stores it on the host.
    settings.refresh(&upgraded, &id()).await.unwrap();
    assert_eq!(
        runtime(&upgraded),
        (Value::Text("tmux".into()), ValueSource::Host)
    );
    let saved: Json = serde_json::from_str(&host.file().unwrap()).unwrap();
    assert_eq!(saved["settings"][RUNTIME], "tmux");
    settings.refresh(&other, &id()).await.unwrap();
    assert_eq!(
        runtime(&other),
        (Value::Text("tmux".into()), ValueSource::Host)
    );

    // A deliberate clear from another device reaches the upgraded one.
    settings.write(&other, &id(), RUNTIME, None).await.unwrap();
    let saved: Json = serde_json::from_str(&host.file().unwrap()).unwrap();
    assert!(saved["settings"][RUNTIME].is_null());
    settings.refresh(&upgraded, &id()).await.unwrap();
    assert_eq!(
        runtime(&upgraded),
        (Value::Text("plain".into()), ValueSource::Default)
    );

    // A device upgraded after that clear drops its old override rather than
    // moving it to the host.
    settings.refresh(&late, &id()).await.unwrap();
    assert_eq!(runtime(&late).1, ValueSource::Default);
    let saved: Json = serde_json::from_str(&host.file().unwrap()).unwrap();
    assert!(saved["settings"][RUNTIME].is_null());
}

#[tokio::test]
async fn a_refresh_that_moves_an_override_while_offline_keeps_it_on_the_device() {
    let host = Arc::new(Host::default());
    let settings = HostSettings::new(Arc::new(Exec(Arc::clone(&host))));
    let book = device().await;
    book.write(&Scope::Host(id()), RUNTIME, Value::Text("tmux".into()))
        .await
        .unwrap();
    host.offline.store(true, Ordering::SeqCst);
    let refused = settings.refresh(&book, &id()).await.unwrap_err();
    assert!(matches!(refused, HostSettingsError::Offline), "{refused}");
    assert_eq!(
        runtime(&book),
        (Value::Text("tmux".into()), ValueSource::Host)
    );
    assert_eq!(host.file(), None);
}

/// A device with its own override from before settings moved to the host,
/// on a host that has never held the setting.
async fn upgraded(value: &str) -> (Arc<Host>, HostSettings, SettingsBook) {
    let host = Arc::new(Host::default());
    let settings = HostSettings::new(Arc::new(Exec(Arc::clone(&host))));
    let book = device().await;
    book.write(&Scope::Host(id()), RUNTIME, Value::Text(value.into()))
        .await
        .unwrap();
    (host, settings, book)
}

#[tokio::test]
async fn a_clear_between_the_reads_of_a_move_wins_over_the_device_override() {
    let (host, settings, book) = upgraded("tmux").await;
    // Another device clears the setting after the refresh's first read and
    // before the read the move is made on.
    host.other_writes_after(1, r#"{"agents.defaultRuntime":null}"#);
    settings.refresh(&book, &id()).await.unwrap();
    assert_eq!(
        runtime(&book),
        (Value::Text("plain".into()), ValueSource::Default),
        "the same refresh drops the override"
    );
    let saved: Json = serde_json::from_str(&host.file().unwrap()).unwrap();
    assert!(saved["settings"][RUNTIME].is_null());
    assert_eq!(host.writes(), 0, "nothing was moved, so nothing is written");
}

#[tokio::test]
async fn a_value_stored_between_the_reads_of_a_move_wins_over_the_device_override() {
    let (host, settings, book) = upgraded("tmux").await;
    host.other_writes_after(1, r#"{"agents.defaultRuntime":"plain"}"#);
    settings.refresh(&book, &id()).await.unwrap();
    assert_eq!(
        runtime(&book),
        (Value::Text("plain".into()), ValueSource::Host)
    );
    let saved: Json = serde_json::from_str(&host.file().unwrap()).unwrap();
    assert_eq!(saved["settings"][RUNTIME], "plain");
    assert_eq!(host.writes(), 0);
}

#[tokio::test]
async fn a_clear_between_the_last_read_and_the_write_of_a_move_still_wins() {
    let (host, settings, book) = upgraded("tmux").await;
    // The move reads a host with no value, and another device clears it
    // before the write lands: the host refuses the write, and the read
    // after it finds the clear.
    host.other_writes_after(2, r#"{"agents.defaultRuntime":null}"#);
    settings.refresh(&book, &id()).await.unwrap();
    assert_eq!(
        runtime(&book),
        (Value::Text("plain".into()), ValueSource::Default)
    );
    let saved: Json = serde_json::from_str(&host.file().unwrap()).unwrap();
    assert!(saved["settings"][RUNTIME].is_null());
    assert_eq!(host.writes(), 1, "the one write was refused");
}

#[tokio::test]
async fn a_write_keeps_a_setting_another_device_stored_after_its_read() {
    let host = Arc::new(Host::default());
    let settings = HostSettings::new(Arc::new(Exec(Arc::clone(&host))));
    let book = device().await;
    host.other_writes_after(1, r#"{"agents.future":7}"#);
    settings
        .write(&book, &id(), RUNTIME, Some(Value::Text("tmux".into())))
        .await
        .unwrap();
    let saved: Json = serde_json::from_str(&host.file().unwrap()).unwrap();
    assert_eq!(saved["settings"]["agents.future"], 7);
    assert_eq!(saved["settings"][RUNTIME], "tmux");
    assert_eq!(host.writes(), 2);

    // A host that changes under every attempt refuses the change, and the
    // device keeps what it had.
    let done = host.reads.load(Ordering::SeqCst);
    for after in done + 1..=done + ATTEMPTS {
        host.other_writes_after(after, &format!(r#"{{"agents.future":{after}}}"#));
    }
    let busy = settings
        .write(&book, &id(), RUNTIME, None)
        .await
        .unwrap_err();
    assert!(matches!(busy, HostSettingsError::Unwritable(_)), "{busy}");
    assert_eq!(
        runtime(&book),
        (Value::Text("tmux".into()), ValueSource::Host)
    );
}

#[test]
fn the_write_script_matches_its_constants() {
    for code in [MOVED, BUSY, NO_LOCK, NOT_FILE] {
        assert!(WRITE.contains(&format!("exit {code};")), "{code}: {WRITE}");
    }
    assert!(READ.contains(&format!("exit {NOT_FILE};")), "{READ}");
    let tries = format!(r#"[ "$n" -ge {} ]"#, LOCK_WAIT.as_secs());
    assert!(WRITE.contains(&tries), "{WRITE}");
}

/// The real scripts, run by `sh` on this machine as on a host, once with
/// each lock tool the machine has: writers that overlap, a lock holder
/// killed with SIGKILL, and a host with no lock tool.
#[cfg(unix)]
mod on_a_shell {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    use std::path::{Path, PathBuf};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    use tokio::io::AsyncWriteExt as _;

    use super::*;

    /// The tools the scripts run, besides the lock tool.
    const TOOLS: &[&str] = &["sh", "cat", "cksum", "mkdir", "mv", "rm", "sleep"];

    fn find(tool: &str) -> Option<PathBuf> {
        ["/bin", "/usr/bin", "/usr/local/bin"]
            .iter()
            .map(|dir| Path::new(dir).join(tool))
            .find(|path| path.exists())
    }

    fn system(tool: &str) -> PathBuf {
        find(tool).unwrap_or_else(|| panic!("{tool} is not on this machine"))
    }

    /// The lock tools this machine has: each test runs once with each.
    fn lockers() -> Vec<&'static str> {
        let lockers: Vec<_> = ["flock", "perl"]
            .into_iter()
            .filter(|tool| find(tool).is_some())
            .collect();
        assert!(
            !lockers.is_empty(),
            "this machine has neither flock nor perl"
        );
        lockers
    }

    /// Runs `tool`, but stops the first writer that reaches `when` until
    /// the test creates `$TM_STOP/go`, or ends it with `$TM_STOP/drop`:
    /// `mv` onto the settings file (holding the lock, between the checksum
    /// check and the rename), or `cat` from standard input (before the
    /// lock). The stopped wrapper closes the lock's descriptor, so only the
    /// writer's shell holds the lock, and writes the shell's id to
    /// `$TM_STOP/holder`.
    fn wrapper(tool: &str, when: &str) -> String {
        format!(
            r#"#!{sh}
if [ "${{TM_STOP_AT:-}}" = {tool} ] && {when}; then
  if {mkdir} "$TM_STOP/taken" 2>/dev/null; then
    exec 9>&-
    echo "$PPID" > "$TM_STOP/holder"
    : > "$TM_STOP/stopped"
    while [ ! -e "$TM_STOP/go" ]; do
      if [ -e "$TM_STOP/drop" ]; then exit 1; fi
      {sleep} 0.05
    done
  fi
fi
exec {real} "$@"
"#,
            sh = system("sh").display(),
            mkdir = system("mkdir").display(),
            sleep = system("sleep").display(),
            real = system(tool).display(),
        )
    }

    /// A host on this machine: its home, and a PATH with only the tools the
    /// scripts use and the lock tools given.
    struct Machine {
        dir: tempfile::TempDir,
    }

    impl Machine {
        fn new(lockers: &[&str]) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let bin = dir.path().join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            std::fs::create_dir_all(dir.path().join("home")).unwrap();
            for tool in TOOLS.iter().chain(lockers) {
                let path = bin.join(tool);
                let when = match *tool {
                    "mv" => {
                        r#"{ for last; do :; done; case "$last" in */host-settings.json) true;; *) false;; esac; }"#
                    }
                    "cat" => r#"[ "$#" -eq 0 ]"#,
                    _ => {
                        symlink(system(tool), &path).unwrap();
                        continue;
                    }
                };
                std::fs::write(&path, wrapper(tool, when)).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            Self { dir }
        }

        /// A device's way to the host; `stop` names the tool its first
        /// writer stops at, and the stop's folder.
        fn device(&self, stop: Option<(&'static str, &str)>) -> (Arc<HostSettings>, Stop) {
            let folder = self
                .dir
                .path()
                .join("stops")
                .join(stop.map_or("none", |s| s.1));
            std::fs::create_dir_all(&folder).unwrap();
            let shell = Shell {
                root: self.dir.path().to_owned(),
                stop: stop.map(|s| (s.0, folder.clone())),
            };
            (Arc::new(HostSettings::new(Arc::new(shell))), Stop(folder))
        }

        fn folder(&self) -> PathBuf {
            self.dir.path().join("home/.config/tauminus")
        }

        fn saved(&self) -> Option<Json> {
            let text = std::fs::read(self.folder().join("host-settings.json")).ok()?;
            let doc: Json = serde_json::from_slice(&text).unwrap();
            Some(doc["settings"].clone())
        }

        /// New files written and not yet renamed.
        fn written(&self) -> usize {
            std::fs::read_dir(self.folder()).map_or(0, |entries| {
                entries
                    .filter(|e| {
                        let name = e.as_ref().unwrap().file_name();
                        name.to_string_lossy().starts_with(".host-settings.json.")
                    })
                    .count()
            })
        }
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "waited for {what}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Where one device's first writer stops.
    struct Stop(PathBuf);

    impl Stop {
        async fn reached(&self) {
            until("the stop", || self.0.join("stopped").exists()).await;
        }

        fn go(&self) {
            std::fs::write(self.0.join("go"), b"").unwrap();
        }

        /// Kills the stopped writer's shell with SIGKILL, so nothing of it
        /// runs again, and ends the wrapper that stopped it.
        async fn kill(&self) {
            let pid = std::fs::read_to_string(self.0.join("holder")).unwrap();
            let killed = tokio::process::Command::new(system("sh"))
                .args(["-c", r#"kill -9 "$1""#, "sh", pid.trim()])
                .status()
                .await
                .unwrap();
            assert!(killed.success());
            std::fs::write(self.0.join("drop"), b"").unwrap();
        }
    }

    /// Runs each request with `sh` on this machine, in the machine's home.
    struct Shell {
        root: PathBuf,
        stop: Option<(&'static str, PathBuf)>,
    }

    impl HostExec for Shell {
        fn run<'a>(
            &'a self,
            _host: &'a HostRef,
            request: ExecRequest,
        ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
            Box::pin(async move {
                let bin = self.root.join("bin");
                let mut command = tokio::process::Command::new(bin.join(&request.argv[0]));
                command
                    .args(&request.argv[1..])
                    .env_clear()
                    .env("HOME", self.root.join("home"))
                    .env("PATH", &bin)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .kill_on_drop(true);
                if let Some((tool, folder)) = &self.stop {
                    command.env("TM_STOP_AT", tool).env("TM_STOP", folder);
                }
                let mut child = command.spawn().unwrap();
                let mut stdin = child.stdin.take().unwrap();
                stdin
                    .write_all(request.stdin.as_deref().unwrap_or_default())
                    .await
                    .unwrap();
                drop(stdin);
                let output = child.wait_with_output().await.unwrap();
                Ok(ExecOutput {
                    code: output.status.code(),
                    stderr: output.stderr,
                    ..finished(output.stdout)
                })
            })
        }
    }

    fn add(
        settings: &Arc<HostSettings>,
        key: &'static str,
    ) -> tokio::task::JoinHandle<Result<(), HostSettingsError>> {
        let settings = Arc::clone(settings);
        tokio::spawn(async move {
            settings
                .change(&id(), |file| {
                    file.insert(key.to_owned(), Json::from(key));
                    true
                })
                .await
        })
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_writer_between_its_check_and_its_rename_holds_off_another_and_neither_is_lost() {
        for locker in lockers() {
            let machine = Machine::new(&[locker]);
            let (stopped, stop) = machine.device(Some(("mv", "first")));
            let (other, _) = machine.device(None);
            let first = add(&stopped, "first");
            stop.reached().await;
            // Both read a host with no file. The second has its file ready
            // while the first, past its check, has not renamed yet.
            let second = add(&other, "second");
            until("the second writer's file", || machine.written() == 2).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert_eq!(
                machine.saved(),
                None,
                "{locker}: nothing commits under the lock"
            );
            stop.go();
            first.await.unwrap().unwrap();
            second.await.unwrap().unwrap();
            let saved = machine.saved().unwrap();
            assert_eq!(saved["first"], "first", "{locker}");
            assert_eq!(
                saved["second"], "second",
                "{locker}: made again on the first"
            );
            assert_eq!(machine.written(), 0, "{locker}: no new file is left");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_lock_holder_killed_with_sigkill_frees_the_lock_at_once() {
        for locker in lockers() {
            let machine = Machine::new(&[locker]);
            let (holder, stop) = machine.device(Some(("mv", "holder")));
            let (next, _) = machine.device(None);
            let held = add(&holder, "killed");
            stop.reached().await;
            stop.kill().await;
            assert!(
                held.await.unwrap().is_err(),
                "{locker}: the killed write failed"
            );
            // The kernel dropped the lock with the shell: the next writer
            // takes it on its first try, with no wait and no recovery.
            let start = Instant::now();
            add(&next, "next").await.unwrap().unwrap();
            assert!(
                start.elapsed() < Duration::from_secs(1),
                "{locker}: waited for the lock"
            );
            let saved = machine.saved().unwrap();
            assert_eq!(saved["next"], "next", "{locker}");
            assert!(
                saved.get("killed").is_none(),
                "{locker}: the killed write never landed"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn two_writers_waiting_on_a_killed_holder_both_commit() {
        for locker in lockers() {
            let machine = Machine::new(&[locker]);
            let (holder, stop) = machine.device(Some(("mv", "holder")));
            let (one, _) = machine.device(None);
            let (two, _) = machine.device(None);
            let held = add(&holder, "killed");
            stop.reached().await;
            let waiting = [add(&one, "one"), add(&two, "two")];
            until("both waiters' files", || machine.written() == 3).await;
            stop.kill().await;
            assert!(held.await.unwrap().is_err(), "{locker}");
            for waiter in waiting {
                waiter.await.unwrap().unwrap();
            }
            let saved = machine.saved().unwrap();
            assert_eq!(saved["one"], "one", "{locker}");
            assert_eq!(saved["two"], "two", "{locker}");
            assert!(saved.get("killed").is_none(), "{locker}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_clear_committed_after_a_holder_died_survives_a_move_in_flight() {
        for locker in lockers() {
            let machine = Machine::new(&[locker]);
            let (holder, holding) = machine.device(Some(("mv", "holder")));
            let (moving, move_stop) = machine.device(Some(("cat", "move")));
            let (clearing, _) = machine.device(None);
            let (mover, other) = (Arc::new(device().await), device().await);
            mover
                .write(&Scope::Host(id()), RUNTIME, Value::Text("tmux".into()))
                .await
                .unwrap();
            // A writer holds the lock. A device moving its old override has
            // read a host that never held the setting, and its write is on
            // its way; another device's clear waits for the lock.
            let held = add(&holder, "killed");
            holding.reached().await;
            let move_done = tokio::spawn({
                let mover = Arc::clone(&mover);
                async move { moving.refresh(&mover, &id()).await }
            });
            move_stop.reached().await;
            let clear =
                tokio::spawn(async move { clearing.write(&other, &id(), RUNTIME, None).await });
            until("the clear's file", || machine.written() == 3).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(
                machine.saved(),
                None,
                "{locker}: nothing commits under the lock"
            );
            // The holder dies; the clear commits first.
            holding.kill().await;
            assert!(held.await.unwrap().is_err(), "{locker}");
            clear.await.unwrap().unwrap();
            assert!(machine.saved().unwrap()[RUNTIME].is_null(), "{locker}");
            move_stop.go();
            move_done.await.unwrap().unwrap();
            let saved = machine.saved().unwrap();
            assert!(
                saved[RUNTIME].is_null(),
                "{locker}: the clear stays in the file"
            );
            assert!(saved.get("killed").is_none(), "{locker}");
            assert_eq!(
                runtime(&mover),
                (Value::Text("plain".into()), ValueSource::Default),
                "{locker}: the mover's book takes the clear"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_lock_file_that_cannot_be_opened_refuses_the_write_and_leaves_nothing() {
        for locker in lockers() {
            let machine = Machine::new(&[locker]);
            let (settings, _) = machine.device(None);
            // A folder where the lock file belongs: opening it fails.
            std::fs::create_dir_all(machine.folder().join(".host-settings.flock")).unwrap();
            let book = device().await;
            for _ in 0..2 {
                let refused = settings
                    .write(&book, &id(), RUNTIME, Some(Value::Text("tmux".into())))
                    .await
                    .unwrap_err();
                assert!(
                    matches!(refused, HostSettingsError::Unwritable(_)),
                    "{locker}: {refused}"
                );
            }
            assert_eq!(machine.saved(), None, "{locker}");
            assert_eq!(machine.written(), 0, "{locker}: no new file is left");
            assert_eq!(runtime(&book).1, ValueSource::Default, "{locker}");
        }
    }

    /// What a test puts at the settings path instead of a regular file.
    fn not_a_file(machine: &Machine, kind: &str) -> PathBuf {
        let path = machine.folder().join("host-settings.json");
        std::fs::create_dir_all(machine.folder()).unwrap();
        match kind {
            "folder" => std::fs::create_dir(&path).unwrap(),
            "link to a folder" => {
                let target = machine.folder().join("elsewhere");
                std::fs::create_dir(&target).unwrap();
                symlink(&target, &path).unwrap();
            }
            "link to a file" => {
                let target = machine.folder().join("elsewhere.json");
                std::fs::write(&target, br#"{"version":1,"settings":{}}"#).unwrap();
                symlink(&target, &path).unwrap();
            }
            other => unreachable!("{other}"),
        }
        path
    }

    /// Nothing was put inside a folder at the settings path, or the folder
    /// a link there names, and no file or link was replaced.
    fn untouched(machine: &Machine, kind: &str, path: &Path) {
        match kind {
            "folder" => assert_eq!(std::fs::read_dir(path).unwrap().count(), 0, "{kind}"),
            "link to a folder" => {
                assert!(
                    std::fs::symlink_metadata(path).unwrap().is_symlink(),
                    "{kind}"
                );
                let target = machine.folder().join("elsewhere");
                assert_eq!(std::fs::read_dir(target).unwrap().count(), 0, "{kind}");
            }
            _ => {
                assert!(
                    std::fs::symlink_metadata(path).unwrap().is_symlink(),
                    "{kind}"
                );
                let target = std::fs::read(machine.folder().join("elsewhere.json")).unwrap();
                assert_eq!(target, br#"{"version":1,"settings":{}}"#, "{kind}");
            }
        }
        assert_eq!(machine.written(), 0, "{kind}: no new file is left");
    }

    const NOT_FILES: [&str; 3] = ["folder", "link to a folder", "link to a file"];

    #[tokio::test(flavor = "multi_thread")]
    async fn something_other_than_a_file_at_the_settings_path_refuses_the_save() {
        for locker in lockers() {
            for kind in NOT_FILES {
                let machine = Machine::new(&[locker]);
                let (settings, _) = machine.device(None);
                let path = not_a_file(&machine, kind);
                let book = device().await;
                let refused = settings
                    .write(&book, &id(), RUNTIME, Some(Value::Text("tmux".into())))
                    .await
                    .unwrap_err();
                assert!(
                    matches!(refused, HostSettingsError::Unreadable(_)),
                    "{locker} {kind}: {refused}"
                );
                let stale = settings.refresh(&book, &id()).await.unwrap_err();
                assert!(
                    matches!(stale, HostSettingsError::Unreadable(_)),
                    "{locker} {kind}"
                );
                untouched(&machine, kind, &path);
                assert_eq!(runtime(&book).1, ValueSource::Default, "{locker} {kind}");
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_folder_made_at_the_settings_path_during_a_save_is_refused_under_the_lock() {
        for locker in lockers() {
            for kind in NOT_FILES {
                let machine = Machine::new(&[locker]);
                // Stopped before the lock, after the read found no file.
                let (settings, stop) = machine.device(Some(("cat", "writer")));
                let book = Arc::new(device().await);
                let saving = tokio::spawn({
                    let book = Arc::clone(&book);
                    async move {
                        settings
                            .write(&book, &id(), RUNTIME, Some(Value::Text("tmux".into())))
                            .await
                    }
                });
                stop.reached().await;
                let path = not_a_file(&machine, kind);
                stop.go();
                let refused = saving.await.unwrap().unwrap_err();
                assert!(
                    matches!(refused, HostSettingsError::Unwritable(_)),
                    "{locker} {kind}: {refused}"
                );
                untouched(&machine, kind, &path);
                assert_eq!(runtime(&book).1, ValueSource::Default, "{locker} {kind}");
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_host_without_flock_or_perl_refuses_to_write_unlocked() {
        let machine = Machine::new(&[]);
        let (settings, _) = machine.device(None);
        let book = device().await;
        let refused = settings
            .write(&book, &id(), RUNTIME, Some(Value::Text("tmux".into())))
            .await
            .unwrap_err();
        assert!(
            matches!(refused, HostSettingsError::Unwritable(_)),
            "{refused}"
        );
        assert_eq!(machine.saved(), None);
        assert_eq!(machine.written(), 0);
        assert_eq!(runtime(&book).1, ValueSource::Default);
    }
}
