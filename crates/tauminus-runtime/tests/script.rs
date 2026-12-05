// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The scan script run by a real `sh`, against a stand-in `tmux` for every
//! way tmux can end, and against a real tmux on a socket of its own. Unix
//! only: the script is POSIX and needs `sh`.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Stdio;

use std::sync::atomic::{AtomicU32, Ordering};
use tokio::process::Command;

use tauminus_app::inventory::{Reason, RuntimeState, ScanFacts, SessionScanner};
use tauminus_app::ports::ExecOutput;
use tauminus_domain::{HostId, HostRef, OsFamily};
use tauminus_runtime::{SCAN_SCRIPT, TmuxScanner};

const LISTING: &str = include_str!("fixtures/tmux-3.4.txt");

/// A scratch directory that is removed with its owner.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let path = std::env::temp_dir().join(format!(
            "tmx-rt-{label}-{}-{nanos}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn host() -> HostRef {
    HostRef::Saved(HostId::parse("web").unwrap())
}

/// Runs the script with `path` as the only place programs are found and
/// `tmpdir` as where tmux sockets live, as the host's shell would.
async fn run_script(path: &str, tmpdir: &Path) -> ExecOutput {
    let out = Command::new("/bin/sh")
        .arg("-c")
        .arg(SCAN_SCRIPT)
        .env_clear()
        .env("PATH", path)
        .env("TMUX_TMPDIR", tmpdir)
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    ExecOutput {
        post_pin_error: None,
        code: out.status.code(),
        stdout: out.stdout,
        stderr: Vec::new(),
        stopped_at_cap: false,
        truncated: false,
    }
}

fn parse(output: &ExecOutput) -> Result<ScanFacts, Reason> {
    TmuxScanner.parse(&host(), OsFamily::Posix, output)
}

/// A directory holding a `tmux` that runs `body` with `-V` answered.
fn stand_in(scratch: &Scratch, body: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch.path().join("bin");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("tmux");
    std::fs::write(
        &file,
        format!("#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = -V ] && {{ echo 'tmux 3.4'; exit 0; }}; done\n{body}\n"),
    )
    .unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    // The script needs id, head and tr as well.
    format!("{}:/usr/bin:/bin", dir.display())
}

fn listing_body() -> String {
    let mut lines = String::new();
    for line in LISTING.lines().filter(|l| !l.starts_with('#')) {
        lines.push_str(line);
        lines.push('\n');
    }
    format!("cat <<'EOF'\n{lines}EOF")
}

#[tokio::test]
async fn without_tmux_the_scan_says_absent() {
    let scratch = Scratch::new("absent");
    let empty = scratch.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let output = run_script(empty.to_str().unwrap(), scratch.path()).await;
    assert_eq!(output.code, Some(0));
    let facts = parse(&output).unwrap();
    assert_eq!(facts.runtimes[0].state, RuntimeState::Absent);
}

#[tokio::test]
async fn every_way_tmux_can_end_reads_as_what_it_is() {
    let cases: [(&str, String, Result<RuntimeState, Reason>); 8] = [
        (
            "no server",
            "echo 'no server running on /tmp/tmux-1000/default' >&2; exit 1".into(),
            Ok(RuntimeState::NotRunning),
        ),
        (
            "no socket",
            "echo 'error connecting to /tmp/tmux-1000/default (No such file or directory)' >&2; exit 1".into(),
            Ok(RuntimeState::NotRunning),
        ),
        (
            "permission denied",
            "echo 'error connecting to /tmp/tmux-1000/default (Permission denied)' >&2; exit 1".into(),
            Err(Reason::RuntimeFailed),
        ),
        (
            "the message on two lines",
            "printf 'no server running on /tmp/tmux-1000/default\\nsecond\\n' >&2; exit 1".into(),
            Err(Reason::RuntimeFailed),
        ),
        (
            "another socket",
            "echo 'no server running on /tmp/tmux-1000/other' >&2; exit 1".into(),
            Err(Reason::RuntimeFailed),
        ),
        ("exit 2", "echo 'usage: tmux' >&2; exit 2".into(), Err(Reason::RuntimeFailed)),
        (
            "an unbounded error stream",
            "head -c 5000000 /dev/zero | tr '\\0' x >&2; exit 1".into(),
            Err(Reason::RuntimeFailed),
        ),
        ("a good listing", listing_body(), Ok(RuntimeState::Running)),
    ];
    for (label, body, expected) in cases {
        let scratch = Scratch::new("shim");
        let path = stand_in(&scratch, &body);
        let output = run_script(&path, scratch.path()).await;
        assert!(
            output.stdout.len() < 4096,
            "{label}: an error stream must not reach the output"
        );
        let got = parse(&output).map(|facts| facts.runtimes[0].state);
        assert_eq!(got, expected, "{label}");
    }
}

#[tokio::test]
async fn the_stand_in_listing_reads_through_the_script_trailer() {
    let scratch = Scratch::new("listing");
    let path = stand_in(&scratch, &listing_body());
    let facts = parse(&run_script(&path, scratch.path()).await).unwrap();
    assert_eq!(facts.sessions.len(), 2);
    assert_eq!(facts.runtimes[0].version.as_deref(), Some("3.4"));
}

// ---- a real tmux, on a socket of its own ----

/// A tmux server in a scratch directory under the socket name `default`, so
/// the script reaches it through `TMUX_TMPDIR` and never the account's own.
/// Sessions are ended one by one, never the server by name.
struct Isolated {
    scratch: Scratch,
    ids: Vec<String>,
}

/// Says why a test did nothing, so a skip is visible in the output.
#[expect(clippy::print_stderr, reason = "names the skipped test's reason")]
fn skip(why: &str) {
    eprintln!("skipped: {why}");
}

fn tmux_installed() -> bool {
    std::process::Command::new("tmux")
        .arg("-V")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

impl Isolated {
    fn new() -> Self {
        Self {
            scratch: Scratch::new("real"),
            ids: Vec::new(),
        }
    }

    async fn tmux(&self, args: &[&str]) -> String {
        let out = Command::new("tmux")
            .args(["-L", "default"])
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("TMUX_TMPDIR", self.scratch.path())
            .stdin(Stdio::null())
            .output()
            .await
            .unwrap();
        assert!(
            out.status.success(),
            "tmux {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    async fn session(&mut self, name: &str, dir: &Path) -> String {
        let id = self
            .tmux(&[
                "new-session",
                "-d",
                "-P",
                "-F",
                "#{session_id}",
                "-s",
                name,
                "-c",
                dir.to_str().unwrap(),
                "sleep",
                "600",
            ])
            .await;
        self.ids.push(id.clone());
        id
    }

    fn dir(&self, name: &str) -> PathBuf {
        let dir = self.scratch.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }
}

impl Drop for Isolated {
    fn drop(&mut self) {
        for id in &self.ids {
            // The last session ends the server too.
            let _ = std::process::Command::new("tmux")
                .args(["-L", "default", "kill-session", "-t", id])
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("TMUX_TMPDIR", self.scratch.path())
                .stderr(Stdio::null())
                .status();
        }
    }
}

#[tokio::test]
async fn a_real_tmux_with_odd_names_and_splits_reads_into_sessions_windows_and_panes() {
    if !tmux_installed() {
        skip("tmux is not installed");
        return;
    }
    let mut tmux = Isolated::new();
    let api = tmux.dir("api");
    let notes = tmux.dir("notes dir");
    let long = "n".repeat(300);
    let build = tmux.session("build", &api).await;
    let tabbed = tmux.session("tab\there", &notes).await;
    tmux.session("quote\"s'", &notes).await;
    tmux.session("dự án", &api).await;
    tmux.session(&long, &api).await;
    tmux.session("bell\u{7}", &api).await;
    tmux.tmux(&[
        "new-window",
        "-t",
        &build,
        "-c",
        notes.to_str().unwrap(),
        "sleep",
        "600",
    ])
    .await;
    tmux.tmux(&[
        "split-window",
        "-t",
        &build,
        "-c",
        api.to_str().unwrap(),
        "sleep",
        "600",
    ])
    .await;

    let path = "/usr/bin:/bin";
    let output = run_script(path, tmux.scratch.path()).await;
    assert_eq!(
        output.code,
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let facts = parse(&output).unwrap();
    assert_eq!(facts.skipped, 0);
    assert_eq!(facts.sessions.len(), 6);
    assert_eq!(facts.runtimes[0].state, RuntimeState::Running);

    let names: Vec<&str> = facts
        .sessions
        .iter()
        .map(|s| s.session.name.as_str())
        .collect();
    assert!(
        names.contains(&"build") && names.contains(&"dự án"),
        "{names:?}"
    );
    // tmux writes the tab as an escape, which is plain text here.
    assert!(names.contains(&r"tab\there"), "{names:?}");
    assert!(
        names
            .iter()
            .all(|n| n.chars().count() <= 128 && !n.chars().any(char::is_control))
    );

    let record = facts
        .sessions
        .iter()
        .find(|s| s.session.name == "build")
        .unwrap();
    assert_eq!(record.session.key.runtime_id.as_str(), build);
    assert_eq!(record.session.windows.len(), 2, "two windows");
    assert_eq!(record.panes.len(), 3, "the first window has two panes");
    let api_dir = api.to_str().unwrap();
    let notes_dir = notes.to_str().unwrap();
    assert_eq!(
        record.session.windows[0].start_dir.as_deref(),
        Some(api_dir)
    );
    assert_eq!(
        record.session.windows[1].start_dir.as_deref(),
        Some(notes_dir)
    );
    assert_eq!(
        record.session.windows[1].current_dir.as_deref(),
        Some(notes_dir)
    );
    // The version of the script's own line is the one tmux reports.
    let reported = tmux.tmux(&["-V"]).await;
    assert_eq!(
        format!("tmux {}", facts.runtimes[0].version.as_deref().unwrap()),
        reported
    );
    let tabbed_record = facts
        .sessions
        .iter()
        .find(|s| s.session.key.runtime_id.as_str() == tabbed)
        .unwrap();
    assert_eq!(
        tabbed_record.session.windows[0].start_dir.as_deref(),
        Some(notes_dir)
    );
}

#[tokio::test]
async fn a_scan_never_starts_a_server_and_a_missing_one_is_not_running() {
    if !tmux_installed() {
        skip("tmux is not installed");
        return;
    }
    let scratch = Scratch::new("none");
    let output = run_script("/usr/bin:/bin", scratch.path()).await;
    let facts = parse(&output).unwrap();
    assert_eq!(facts.runtimes[0].state, RuntimeState::NotRunning);
    assert_eq!(facts.sessions.len(), 0);
    // No socket or socket directory was made for a listing.
    let made: Vec<_> = std::fs::read_dir(scratch.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert!(made.is_empty(), "the scan created {made:?}");
}

#[tokio::test]
async fn a_window_linked_into_another_session_and_at_a_second_index_is_listed_under_each() {
    if !tmux_installed() {
        skip("tmux is not installed");
        return;
    }
    let mut tmux = Isolated::new();
    let dir = tmux.dir("shared");
    let first = tmux.session("first", &dir).await;
    let second = tmux.session("second", &dir).await;
    // `first`'s window 0 goes into `second` at index 5, and into `first`
    // itself at index 7: one window id, three memberships, one pane id.
    let source = format!("{first}:0");
    tmux.tmux(&["link-window", "-s", &source, "-t", &format!("{second}:5")])
        .await;
    tmux.tmux(&["link-window", "-s", &source, "-t", &format!("{first}:7")])
        .await;
    let output = run_script("/usr/bin:/bin", tmux.scratch.path()).await;
    assert_eq!(output.code, Some(0));
    let facts = parse(&output).unwrap();
    assert_eq!(facts.skipped, 0, "tmux's own output skips nothing");
    assert_eq!(facts.sessions.len(), 2);
    let find = |id: &str| {
        facts
            .sessions
            .iter()
            .find(|s| s.session.key.runtime_id.as_str() == id)
            .unwrap()
    };
    let indices =
        |id: &str| -> Vec<u32> { find(id).session.windows.iter().map(|w| w.index).collect() };
    assert_eq!(indices(&first), [0, 7]);
    assert_eq!(indices(&second), [0, 5]);
    // The shared pane is under both memberships of `first` and one of `second`.
    let shared: Vec<(u32, &str)> = find(&first)
        .panes
        .iter()
        .map(|p| (p.window, p.id.as_str()))
        .collect();
    assert_eq!(shared.len(), 2);
    assert_eq!(shared[0].1, shared[1].1);
    let dir_text = dir.to_str().unwrap();
    for record in &facts.sessions {
        for pane in &record.panes {
            assert_eq!(pane.start_dir.as_deref(), Some(dir_text));
        }
        for window in &record.session.windows {
            assert_eq!(window.start_dir.as_deref(), Some(dir_text));
        }
    }
    assert_eq!(find(&second).panes.len(), 2);
}
