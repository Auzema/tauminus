// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The native engine checks of ADR 0046, run against a real webview and a
//! fixture dev server in this process. Nothing here runs by default: the
//! engine needs a display.
//!
//! Linux only: this is the WebKitGTK harness. `preview.rs` declares the
//! module under `cfg(all(test, target_os = "linux"))`, so it is not built on
//! macOS, where `Builder::any_thread` does not exist, nor on Windows, which
//! has no harness here yet. Each platform's engine checks of the ADR still
//! have to be run on that platform before its `NATIVE_CHECKED` is set.
//!
//! ```text
//! dbus-run-session -- cargo test -p tauminus-desktop --lib preview::native \
//!     -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! To check the packaged main document's CSP on Linux, build the frontend
//! assets first. Run from the workspace root:
//!
//! ```text
//! pnpm --dir apps/desktop exec vite build
//! dbus-run-session -- cargo test --locked -p tauminus-desktop --lib \
//!     --features tauri/custom-protocol preview::native::main_csp::packaged_main_blocks_an_http_fetch \
//!     -- --ignored --exact --test-threads=1
//! ```
//!
//! To check that Allow in the packaged phone layout reaches the native guard
//! broker, run these commands from the workspace root on Linux with D-Bus,
//! WebKitGTK and Xvfb. The list check must find the exact ignored test before
//! the shell starts it. Cargo can otherwise report success with zero matches.
//!
//! ```sh
//! pnpm --dir apps/desktop exec vite build &&
//! phone=preview::native::phone_guard::phone_allow_reaches_the_native_guard_broker &&
//! cargo test --locked -p tauminus-desktop --lib --features tauri/custom-protocol \
//!     "$phone" -- --ignored --exact --list | grep -Fx "$phone: test" &&
//! dbus-run-session -- cargo test --locked -p tauminus-desktop --lib \
//!     --features tauri/custom-protocol "$phone" -- --ignored --exact --test-threads=1
//! ```
//!
//! The fixture page runs its checks inside the preview and posts the result
//! to the fixture server, which hands it to the test. The test builds the
//! view with [`TauriPreviewHost`], the code the app ships, on the real
//! `main` window of the shipped configuration, and with the shipped
//! capabilities. It checks what the engine does, not what the code intends:
//!
//! 1. `window.__TAURI__` is `undefined`, and `invoke` of every name in
//!    `command_names.rs` and of 13 plugin commands rejects in the page.
//! 2. A cookie and a storage item set in the preview are absent from the
//!    main webview, which loads the same origin, and the other way round.
//!    A reload keeps the preview's own. A second or reopened preview starts empty.
//! 3. A redirect, `location.assign`, a meta refresh and a frame to another
//!    host do not load. Popup and download targets are reported and refused.
//! 4. `getUserMedia`, `Notification.requestPermission`, geolocation and
//!    clipboard read end in a denial.
//! 5. A native file drop reaches the preview page without reaching the app's drop handler.
//! 6. Closing the view removes the webview and its data directory.
//!
//! The M8 demo also checks that a click inside the preview reaches the
//! heading of the page used in the SFTP transfer test.
//!
//! Each engine test starts once per process. It makes a private 0700
//! directory with `mkdir` (never a predictable name, never a removal first),
//! refuses a symlink or a directory another user owns, and runs itself again
//! as a child whose HOME and XDG directories are inside it.
//!
//! Where the engine keeps its profile, as checked on Linux: with the child's
//! `XDG_DATA_HOME` set, the shipped identifier's profile appears as
//! `xdg/data/io.github.kkloudtarus.tauminus` in that directory, and the
//! `GStreamer`, `Mesa` and `dconf` caches appear under `xdg/cache`; a search of the
//! real `~/.local/share`, `~/.cache` and `~/.config` for entries newer than
//! the run found none of the app's or the engine's. The test prints the
//! entries it found at the end.
//!
//! What it cannot show: the page here has an `http://` origin, which Tauri
//! treats as remote, so the origin check alone already denies every
//! command. That the capability matches no label is proven by the mock
//! runtime tests in `tests.rs`, which call from a local origin. Putting
//! `windows: ["main"]` back in `main.json` fails those and leaves this one
//! green. The child gets its own Xvfb display and clipboard. It needs
//! `xvfb-run`, `xdotool` and Python 3 with PyGObject/GTK 3 for the native drag.

#![expect(
    clippy::print_stdout,
    clippy::too_many_lines,
    reason = "a manual harness: the printed lines are its report, and one test walks the whole list"
)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tauminus_app::{Bounds, PreviewEvent, PreviewHost};
use tauri::{App, Manager, Wry};

use super::*;
use crate::{Paths, install, invoke_handler};

// Tauri only serves the packaged document when custom-protocol is enabled.
#[cfg(not(dev))]
mod diagnostics;
#[cfg(not(dev))]
mod main_csp;
#[cfg(not(dev))]
mod phone_guard;
#[cfg(not(dev))]
mod session_mode;

include!("../command_names.rs");

/// The plugin commands the isolation test also calls from the page.
const PLUGIN_COMMANDS: &[&str] = &[
    "plugin:event|listen",
    "plugin:event|emit",
    "plugin:event|unlisten",
    "plugin:webview|webview_close",
    "plugin:webview|create_webview",
    "plugin:window|close",
    "plugin:window|destroy",
    "plugin:path|resolve_directory",
    "plugin:app|version",
    "plugin:resources|close",
    "plugin:dialog|open",
    "plugin:notification|notify",
    "plugin:updater|check",
];

/// What the fixture saw: the path and the Host of each request.
type Seen = Arc<Mutex<Vec<(String, String)>>>;

struct Fixture {
    port: u16,
    seen: Seen,
    reports: Receiver<(String, Value)>,
}

fn page(body: &str) -> String {
    format!("<!doctype html><meta charset=utf-8><body>{body}")
}

fn probe_script(names: &[&str]) -> String {
    let names = serde_json::to_string(names).unwrap();
    format!(
        r"<script>
const NAMES = {names};
const report = (who, data) =>
  fetch('/report?who=' + who, {{ method: 'POST', body: JSON.stringify(data) }});
(async () => {{
  const r = {{}};
  r.tauri = typeof window.__TAURI__;
  r.invokeFn = typeof (window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke);
  r.invoke = {{}};
  await report('hello', {{ tauri: r.tauri, invokeFn: r.invokeFn }});
  // A call that never answers is not a call that ran, and is recorded as such.
  const limit = (p) => Promise.race([p, new Promise((_, no) =>
    setTimeout(() => no(new Error('no answer in 4 s')), 4000))]);
  await Promise.all(NAMES.map(async (name) => {{
    try {{
      await limit(window.__TAURI_INTERNALS__.invoke(name, {{}}));
      r.invoke[name] = 'RAN';
    }} catch (e) {{
      r.invoke[name] = 'rejected: ' + String((e && e.message) || e);
    }}
  }}));
  try {{
    const res = await limit(fetch('ipc://localhost/hosts_list', {{
      method: 'POST', body: '{{}}',
      headers: {{ 'Content-Type': 'application/json', 'Tauri-Callback': '1',
                  'Tauri-Error': '2', 'Tauri-Invoke-Key': 'none' }},
    }}));
    r.ipcFetch = res.status + ' ' + (await res.text()).slice(0, 80);
  }} catch (e) {{
    r.ipcFetch = 'error: ' + String(e);
  }}
  r.postMessage = typeof (window.ipc && window.ipc.postMessage);
  document.cookie = 'pv=1; path=/';
  localStorage.setItem('pv', '1');
  r.cookie = document.cookie;
  r.storage = localStorage.getItem('pv');
  await report('preview', r);
}})();
</script>"
    )
}

/// One action per real click so each permission or popup gets user activation.
fn action_page() -> String {
    page(
        r"<style>button,a { position:fixed; inset:0; width:100%; height:100%; }</style><script>
const action = location.search.slice(1);
const report = (name, value) => fetch('/report?who=' + name, {
  method: 'POST', body: JSON.stringify(value)
});
const anchor = action === 'anchor';
const control = document.createElement(anchor ? 'a' : 'button');
control.textContent = action;
if (anchor) { control.href = '/anchor-target'; control.target = '_blank'; }
document.body.append(control);
control.onclick = async (event) => {
  const activated = navigator.userActivation.isActive;
  let result;
  try {
    switch (action) {
      case 'popup': result = window.open('/popup-target', '_blank') !== null; break;
      case 'anchor': break;
      case 'media': {
        const stream = await navigator.mediaDevices.getUserMedia({ audio:true });
        stream.getTracks().forEach(track => track.stop());
        result = 'granted';
        break;
      }
      case 'notification': result = await Notification.requestPermission(); break;
      case 'geo': result = await new Promise(resolve => navigator.geolocation.getCurrentPosition(
        () => resolve('granted'), error => resolve(error.code), { timeout:3000 })); break;
      case 'clipboard': await navigator.clipboard.readText(); result = 'granted'; break;
    }
  } catch (error) { result = error.name; }
  await report('action', { action, trusted:event.isTrusted, activated, result });
};
report('ready', action);
</script>",
    )
}

impl Fixture {
    fn start(names: Vec<&'static str>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Seen = Arc::default();
        let (tx, reports) = channel();
        let record = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (tx, record, names) = (tx.clone(), Arc::clone(&record), names.clone());
                std::thread::spawn(move || serve(stream, port, &names, &record, &tx));
            }
        });
        Self {
            port,
            seen,
            reports,
        }
    }

    fn hits(&self, path: &str) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| p.split('?').next() == Some(path))
            .map(|(_, host)| host.clone())
            .collect()
    }
}

fn serve(
    stream: TcpStream,
    port: u16,
    names: &[&str],
    seen: &Seen,
    reports: &Sender<(String, Value)>,
) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = line.split(' ');
    let (method, target) = (
        parts.next().unwrap_or("").to_owned(),
        parts.next().unwrap_or("/").to_owned(),
    );
    let (mut host, mut length) = (String::new(), 0_usize);
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header.trim().is_empty() {
            break;
        }
        let lower = header.to_ascii_lowercase();
        if let Some(v) = lower.strip_prefix("host:") {
            host.clear();
            host.push_str(v.trim());
        }
        if let Some(v) = lower.strip_prefix("content-length:") {
            length = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    let path = target.split('?').next().unwrap_or("/").to_owned();
    seen.lock().unwrap().push((target.clone(), host));

    let mut extra = String::new();
    let (status, content) = match (method.as_str(), path.as_str()) {
        ("POST", "/report") => {
            let who = target.split("who=").nth(1).unwrap_or("?").to_owned();
            let value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let _ = reports.send((who, value));
            ("200 OK", String::new())
        }
        (_, "/probe") => ("200 OK", page(&format!("probe{}", probe_script(names)))),
        (_, "/index.html") => (
            "200 OK",
            format!(
                "{}{}",
                include_str!("../../../../../crates/tauminus-ssh/tests/fixtures/m8-index.html"),
                r"<script>
const report = (who, data) => fetch('/report?who=' + who, {
  method: 'POST', body: JSON.stringify(data)
});
addEventListener('click', e => report('m8-click', {
  trusted: e.isTrusted, title: document.title, tag: e.target.tagName, text: e.target.innerText
}));
report('m8-ready', true);
</script>"
            ),
        ),
        (_, "/action") => ("200 OK", action_page()),
        (_, "/main") => (
            "200 OK",
            page(
                r"main<script>
(async () => {
  const r = { cookie: document.cookie, storage: localStorage.getItem('pv') };
  document.cookie = 'mv=1; path=/';
  localStorage.setItem('mv', '1');
  r.ownCookie = document.cookie;
  r.ownStorage = localStorage.getItem('mv');
  await fetch('/report?who=main', { method: 'POST', body: JSON.stringify(r) });
})();
</script>",
            ),
        ),
        (_, "/after") => (
            "200 OK",
            page(
                r"after<script>
(async () => {
  const r = { cookie: document.cookie, pv: localStorage.getItem('pv'),
              mv: localStorage.getItem('mv') };
  await fetch('/report?who=after', { method: 'POST', body: JSON.stringify(r) });
})();
</script>",
            ),
        ),
        (_, "/resources") => (
            "200 OK",
            page(&format!(
                r"resources<script>
(async () => {{
  const opened = window.open('/automatic-popup', '_blank') !== null;
  const a = document.createElement('a');
  a.href = '/download'; a.download = 'x.bin'; document.body.append(a); a.click();
  const f = document.createElement('iframe');
  f.src = 'http://localhost:{port}/blocked-frame'; document.body.append(f);
  await new Promise((ok) => setTimeout(ok, 1500));
  await fetch('/report?who=resources', {{ method: 'POST', body: JSON.stringify({{opened}}) }});
}})();
</script>"
            )),
        ),
        (_, "/assign") => (
            "200 OK",
            page(&format!(
                "<script>location.assign('http://localhost:{port}/blocked-assign')</script>"
            )),
        ),
        (_, "/meta") => (
            "200 OK",
            page(&format!(
                "<meta http-equiv=refresh content=\"0;url=http://localhost:{port}/blocked-meta\">"
            )),
        ),
        (_, "/redirect-tauri") => {
            extra.push_str("Location: tauri://localhost/\r\n");
            ("302 Found", String::new())
        }
        (_, "/redirect") => {
            extra = format!("Location: http://localhost:{port}/blocked-redirect\r\n");
            ("302 Found", String::new())
        }
        (_, "/drop") => (
            "200 OK",
            page(
                r"Drop the fixture file here<script>
addEventListener('dragover', e => e.preventDefault());
addEventListener('drop', e => {
  e.preventDefault();
  const names = Array.from(e.dataTransfer.files, file => file.name);
  fetch('/report?who=drop', { method:'POST', body:JSON.stringify({ trusted:e.isTrusted, names }) });
});
fetch('/report?who=ready', { method:'POST', body:JSON.stringify('drop') });
</script>",
            ),
        ),
        (_, "/download") => {
            extra.push_str("Content-Disposition: attachment; filename=x.bin\r\n");
            ("200 OK", "payload".to_owned())
        }
        _ => ("200 OK", page("ok")),
    };
    let mut stream = stream;
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{content}",
        content.len()
    );
}

/// The Tauri event loop is ours to run: one iteration, then a short wait.
#[expect(
    deprecated,
    clippy::disallowed_methods,
    reason = "the test thread owns the loop, run_return would end it, and no runtime is blocked"
)]
fn pump(app: &mut App<Wry>, for_ms: u64) {
    let until = Instant::now() + Duration::from_millis(for_ms);
    while Instant::now() < until {
        app.run_iteration(|_, _| {});
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn next_report(app: &mut App<Wry>, fixture: &Fixture, who: &str, secs: u64) -> Value {
    let until = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < until {
        pump(app, 30);
        while let Ok((from, value)) = fixture.reports.try_recv() {
            if from == who {
                return value;
            }
        }
    }
    panic!("no report from {who} within {secs} s");
}

fn bounds() -> Bounds {
    Bounds {
        x: 100.0,
        y: 100.0,
        width: 600.0,
        height: 400.0,
    }
}

/// Screen coordinates for an X11 pointer inside the main window.
fn screen_point(app: &App<Wry>, x: f64, y: f64) -> [String; 2] {
    let window = app.get_window("main").unwrap();
    let origin = window.inner_position().unwrap();
    let offset = LogicalPosition::new(x, y).to_physical::<i32>(window.scale_factor().unwrap());
    [
        (origin.x + offset.x).to_string(),
        (origin.y + offset.y).to_string(),
    ]
}

fn click_action(
    app: &mut App<Wry>,
    host: &TauriPreviewHost<Wry>,
    fixture: &Fixture,
    origin: &str,
    action: &str,
) -> Value {
    host.navigate("preview-1", &format!("{origin}/action?{action}"))
        .unwrap();
    assert_eq!(next_report(app, fixture, "ready", 10), action);
    let [x, y] = screen_point(app, bounds().x + 50.0, bounds().y + 50.0);
    assert!(
        Command::new("xdotool")
            .args(["mousemove", &x, &y, "click", "1"])
            .status()
            .expect("xdotool on the fixture's X11 display")
            .success()
    );
    let report = next_report(app, fixture, "action", 10);
    assert_eq!(report["action"], action);
    assert_eq!(report["trusted"], true, "{report}");
    assert_eq!(report["activated"], true, "{report}");
    report["result"].clone()
}

/// A GTK drag source supplies a real file URI through the display server.
fn drag_file(app: &mut App<Wry>, file: &Path, point: [String; 2]) {
    let mut source = Command::new("python3")
        .args(["-c", include_str!("drag_file.py")])
        .arg(file)
        .args(point)
        .spawn()
        .expect("python3 with PyGObject and GTK 3");
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        pump(app, 30);
        if let Some(status) = source.try_wait().unwrap() {
            assert!(status.success(), "native drag source: {status}");
            return;
        }
        if Instant::now() >= until {
            let _ = source.kill();
            let _ = source.wait();
            panic!("native file drag did not finish");
        }
    }
}

fn check_file_drop(
    app: &mut App<Wry>,
    host: &TauriPreviewHost<Wry>,
    fixture: &Fixture,
    origin: &str,
    dir: &Path,
) {
    let file = dir.join("preview-drop.txt");
    std::fs::write(&file, b"native preview drop fixture").unwrap();
    let (sent, forwarded) = channel();
    crate::drops::file_drops(
        app.state(),
        Channel::new(move |body| {
            if let tauri::ipc::InvokeResponseBody::Json(text) = body {
                let _ = sent.send(serde_json::from_str::<Value>(&text).unwrap());
            }
            Ok(())
        }),
    );
    host.navigate("preview-1", &format!("{origin}/drop"))
        .unwrap();
    assert_eq!(next_report(app, fixture, "ready", 10), "drop");
    let main = screen_point(app, 50.0, bounds().y + 50.0);
    drag_file(app, &file, main);
    pump(app, 100);
    let control = forwarded
        .try_recv()
        .expect("main forwarded the fixture file");
    assert_eq!(control["paths"], json!([file]));
    println!("engine: main delivered the fixture file to the transfer channel");
    let preview = screen_point(app, bounds().x + 50.0, bounds().y + 50.0);
    drag_file(app, &file, preview);
    let drop = next_report(app, fixture, "drop", 10);
    assert_eq!(
        drop["trusted"], true,
        "no native drop in the preview: {drop}"
    );
    // WebKit can hide local filenames from the page.
    assert!(
        drop["names"]
            .as_array()
            .unwrap()
            .iter()
            .all(|name| name == "preview-drop.txt"),
        "unexpected file in the preview: {drop}"
    );
    pump(app, 100);
    assert!(
        matches!(
            forwarded.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ),
        "preview forwarded a file to the app"
    );
    println!("engine: native drop reached the preview only: {drop}");
}

/// Set in the child process: the private directory it works in.
const CHILD_DIR: &str = "TAURINUS_NATIVE_DIR";

/// A new directory that only this user can enter, made by `mkdir` with mode
/// 0700, which fails if anything of that name exists, a symlink included.
/// Nothing is removed first and no predictable name is trusted: the name
/// holds the pid, the clock and a counter. The result is checked again by
/// [`verify_private`].
fn private_dir() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "tauminus-native-{}-{nanos:x}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut builder = std::fs::DirBuilder::new();
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(&dir)
        .unwrap_or_else(|e| panic!("{} was not created fresh: {e}", dir.display()));
    verify_private(&dir);
    dir
}

/// Refuses to go on unless `dir` is a real directory, not a symlink, that
/// this user owns and nobody else can enter. Every write of the test is
/// below it, so a swapped or pre-made path cannot send one into another
/// user's files.
fn verify_private(dir: &Path) {
    let meta = std::fs::symlink_metadata(dir)
        .unwrap_or_else(|e| panic!("{} cannot be read: {e}", dir.display()));
    assert!(
        meta.is_dir() && !meta.file_type().is_symlink(),
        "{} is not a plain directory",
        dir.display()
    );
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(
            meta.mode() & 0o777,
            0o700,
            "{} is not private",
            dir.display()
        );
        // The owner of this process, from a file it just made.
        let probe = dir.join(".owner");
        std::fs::write(&probe, b"").unwrap();
        let mine = std::fs::symlink_metadata(&probe).unwrap().uid();
        std::fs::remove_file(&probe).unwrap();
        assert_eq!(
            meta.uid(),
            mine,
            "{} is not owned by this user",
            dir.display()
        );
    }
}

/// The parent: makes the private directory and runs this same test in a
/// child process whose HOME and XDG directories are inside it. A child,
/// because the workspace forbids `unsafe` and so `set_var`, and because
/// the engine reads those variables when it starts. The profile the engine
/// keeps for the shipped identifier then lands in the directory and not
/// in the developer's home (the check is in the module docs).
fn on_private_display(test: &str, run: fn(&Path)) {
    on_private_display_checked(test, run, |_| {});
}

#[expect(
    clippy::disallowed_methods,
    reason = "the libtest parent reads both child streams through process exit"
)]
#[expect(
    clippy::print_stderr,
    reason = "relay checked native harness diagnostics"
)]
pub(crate) fn on_private_display_checked(
    test: &str,
    run: fn(&Path),
    check: impl FnOnce(&std::process::Output),
) {
    const COMPLETED: &str = "child-completed";
    if let Some(dir) = std::env::var_os(CHILD_DIR) {
        let dir = PathBuf::from(dir);
        verify_private(&dir);
        run(&dir);
        std::fs::write(dir.join(COMPLETED), test).unwrap();
        return;
    }
    let dir = private_dir();
    let (home, xdg) = (dir.join("home"), dir.join("xdg"));
    for path in [
        home.join(".ssh"),
        home.join("Downloads"),
        xdg.join("config"),
        xdg.join("data"),
        xdg.join("cache"),
    ] {
        std::fs::create_dir_all(&path).unwrap();
    }
    std::fs::write(home.join(".ssh/config"), "# empty\n").unwrap();
    std::fs::write(
        xdg.join("config/user-dirs.dirs"),
        "XDG_DOWNLOAD_DIR=\"$HOME/Downloads\"\n",
    )
    .unwrap();
    let output = Command::new("xvfb-run")
        .arg("-a")
        .arg(std::env::current_exe().unwrap())
        .args([
            test,
            "--exact",
            "--ignored",
            "--test-threads=1",
            "--format=terse", // Only the parent reports the named case to the CI receiver ledger.
            "--nocapture",
        ])
        .env(CHILD_DIR, &dir)
        .env("GDK_BACKEND", "x11")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", xdg.join("config"))
        .env("XDG_DATA_HOME", xdg.join("data"))
        .env("XDG_CACHE_HOME", xdg.join("cache"))
        .output()
        .expect("xvfb-run starts the child on a private display");
    // What the engine wrote stays inside the directory it was given.
    let profiles = profile_files(&dir);
    let completed = std::fs::read_to_string(dir.join(COMPLETED)).ok();
    std::fs::remove_dir_all(&dir).unwrap();
    check(&output);
    print!("{}", String::from_utf8_lossy(&output.stdout));
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    println!("engine: profile files {profiles:?}");
    assert!(
        output.status.success(),
        "the native test failed in its child: {}",
        output.status
    );
    assert_eq!(
        completed.as_deref(),
        Some(test),
        "child did not finish {test}"
    );
}

/// The first entries under the engine's XDG directories, for the report.
fn profile_files(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for sub in [
        "xdg/data",
        "xdg/cache",
        "xdg/config",
        "home/.local",
        "home/.cache",
    ] {
        if let Ok(entries) = std::fs::read_dir(dir.join(sub)) {
            for entry in entries.flatten().take(6) {
                found.push(format!("{sub}/{}", entry.file_name().to_string_lossy()));
            }
        }
    }
    found
}

fn native_app(dir: &Path) -> App<Wry> {
    native_app_with(dir, tauri::generate_context!(test = true), |_| {})
}

fn native_app_with(
    dir: &Path,
    context: tauri::Context<Wry>,
    setup: impl FnOnce(&App<Wry>) + Send + 'static,
) -> App<Wry> {
    let paths = Paths {
        config_dir: dir.join("config"),
        local_data_dir: dir.join("local"),
        cache_dir: dir.join("cache"),
        home: Some(dir.join("home")),
        downloads: Some(dir.join("home/Downloads")),
    };
    let mut app = tauri::Builder::<Wry>::default()
        .any_thread()
        .invoke_handler(invoke_handler())
        .setup(move |app| {
            setup(app);
            install(app, paths);
            Ok(())
        })
        .build(context)
        .expect("the app builds with the shipped context");
    pump(&mut app, 500);
    app
}

#[test]
#[ignore = "needs WebKitGTK, Xvfb and xdotool"]
fn m8_preview_shows_the_transferred_fixture_page() {
    on_private_display(
        "preview::native::m8_preview_shows_the_transferred_fixture_page",
        |dir| {
            let mut app = native_app(dir);
            let fixture = Fixture::start(vec![]);
            let host = TauriPreviewHost::new(app.handle().clone(), dir.join("local/preview"));
            let label = "preview-1";
            host.create(label, fixture.port, bounds(), Arc::new(|_| {}))
                .unwrap();
            host.place(label, bounds()).unwrap();
            host.navigate(
                label,
                &format!("http://127.0.0.1:{}/index.html", fixture.port),
            )
            .unwrap();
            assert_eq!(next_report(&mut app, &fixture, "m8-ready", 10), true);
            let [x, y] = screen_point(&app, bounds().x + 50.0, bounds().y + 35.0);
            assert!(
                Command::new("xdotool")
                    .args(["mousemove", &x, &y, "click", "1"])
                    .status()
                    .unwrap()
                    .success()
            );
            assert_eq!(
                next_report(&mut app, &fixture, "m8-click", 10),
                json!({"trusted": true, "title": "M8 demo", "tag": "H1", "text": "Copied over SFTP"})
            );
            host.close(label).unwrap();
        },
    );
}

#[test]
#[ignore = "needs WebKitGTK, Xvfb and native input tools: see the module docs"]
fn the_native_engine_keeps_the_preview_apart_from_the_app() {
    on_private_display(
        "preview::native::the_native_engine_keeps_the_preview_apart_from_the_app",
        run_native,
    );
}

/// The isolation checks, in the child, below `dir`.
fn run_native(dir: &Path) {
    use webkit2gtk::{SettingsExt as _, WebViewExt as _};

    let mut names = COMMANDS.to_vec();
    names.extend(PLUGIN_COMMANDS);
    let fixture = Fixture::start(names.clone());
    let mut app = native_app(dir);
    let main = app
        .get_webview("main")
        .expect("the main window of the shipped configuration has its webview");
    let origin = format!("http://127.0.0.1:{}", fixture.port);
    println!("engine: main webview present, fixture at {origin}");

    let events: Arc<Mutex<Vec<PreviewEvent>>> = Arc::default();
    let sink = Arc::clone(&events);
    let host = TauriPreviewHost::new(app.handle().clone(), dir.join("local/preview"))
        .reporting_every(Duration::ZERO);
    host.create(
        "preview-1",
        fixture.port,
        Bounds {
            width: 0.0,
            height: 0.0,
            ..bounds()
        },
        Arc::new(move |event| sink.lock().unwrap().push(event)),
    )
    .expect("add_child works on the main window of the shipped configuration");
    assert!(app.get_webview("preview-1").is_some());
    println!("engine: child webview created");

    // 1. Globals and invoke, from the page.
    host.navigate("preview-1", &format!("{origin}/probe"))
        .unwrap();
    let hello = next_report(&mut app, &fixture, "hello", 30);
    println!("engine: the page runs: {hello}");
    let probe = next_report(&mut app, &fixture, "preview", 30);
    println!("engine: probe {probe}");
    host.place("preview-1", bounds()).unwrap();
    assert!(events.lock().unwrap().iter().any(|event| {
        matches!(event, PreviewEvent::Page { address: Some(address), loading: false } if address == &format!("{origin}/probe"))
    }), "the checked tab did not receive its loaded address");
    assert_eq!(probe["cookie"], "pv=1", "preview could not set its cookie");
    assert_eq!(probe["storage"], "1");
    assert_eq!(probe["tauri"], json!("undefined"), "window.__TAURI__");
    let invoke = probe["invoke"].as_object().expect("invoke results");
    assert_eq!(invoke.len(), names.len(), "every name was called");
    let ran: Vec<_> = invoke
        .iter()
        .filter(|(_, v)| !v.as_str().unwrap_or("").starts_with("rejected"))
        .collect();
    assert!(ran.is_empty(), "these ran in the preview: {ran:?}");
    let not_acl: Vec<_> = invoke
        .iter()
        .filter(|(_, v)| {
            let text = v.as_str().unwrap_or("").to_lowercase();
            !(text.contains("not allowed") || text.contains("denied"))
        })
        .collect();
    if probe["invokeFn"] == "function" {
        assert!(not_acl.is_empty(), "unexpected invoke results: {not_acl:?}");
    }
    assert!(
        !probe["ipcFetch"].as_str().unwrap_or("").starts_with("200"),
        "a raw ipc fetch answered: {}",
        probe["ipcFetch"]
    );

    // 2. Cookies and storage: the main webview loads the same origin.
    main.navigate(format!("{origin}/main").parse().unwrap())
        .unwrap();
    let from_main = next_report(&mut app, &fixture, "main", 30);
    println!("engine: main sees {from_main}");
    assert_eq!(
        from_main["ownCookie"], "mv=1",
        "main could not set its cookie"
    );
    assert_eq!(from_main["ownStorage"], "1");
    assert_eq!(
        from_main["cookie"],
        json!(""),
        "the preview's cookie reached main"
    );
    assert_eq!(
        from_main["storage"],
        Value::Null,
        "the preview's storage reached main"
    );
    host.navigate("preview-1", &format!("{origin}/after"))
        .unwrap();
    let after = next_report(&mut app, &fixture, "after", 30);
    println!("engine: preview after sees {after}");
    assert_eq!(after, json!({"cookie":"pv=1", "pv":"1", "mv":null}));
    host.reload("preview-1").unwrap();
    assert_eq!(next_report(&mut app, &fixture, "after", 10), after);
    let empty = json!({"cookie":"", "pv":null, "mv":null});
    host.create("preview-2", fixture.port, bounds(), Arc::new(|_| {}))
        .unwrap();
    host.navigate("preview-2", &format!("{origin}/after"))
        .unwrap();
    assert_eq!(
        next_report(&mut app, &fixture, "after", 10),
        empty,
        "second preview"
    );
    host.close("preview-2").unwrap();
    pump(&mut app, 100);

    // 3. Navigation off the origin, popups and downloads.
    for path in ["/redirect", "/redirect-tauri", "/assign", "/meta"] {
        let first = events.lock().unwrap().len();
        host.navigate("preview-1", &format!("{origin}{path}"))
            .unwrap();
        pump(&mut app, 2500);
        if path == "/redirect" {
            let events = events.lock().unwrap();
            let recent = &events[first..];
            let refused = recent.iter().position(|event| {
                matches!(event, PreviewEvent::Blocked { url, .. } if url.ends_with("/blocked-redirect"))
            }).expect("the 302 target must be refused");
            assert!(recent[refused + 1..].iter().any(|event| {
                matches!(event, PreviewEvent::Page { address: Some(url), loading: false } if url == &format!("{origin}/after"))
            }), "WebKitGTK did not finish on the previous checked page: {recent:?}");
        }
    }
    host.navigate("preview-1", &format!("{origin}/resources"))
        .unwrap();
    let resources = next_report(&mut app, &fixture, "resources", 30);
    assert_eq!(resources, json!({"opened": false}), "automatic popup");
    assert_eq!(
        click_action(&mut app, &host, &fixture, &origin, "popup"),
        false
    );
    let _ = click_action(&mut app, &host, &fixture, &origin, "anchor");
    pump(&mut app, 200);
    for path in [
        "/blocked-redirect",
        "/blocked-assign",
        "/blocked-meta",
        "/blocked-frame",
        "/automatic-popup",
        "/popup-target",
        "/anchor-target",
    ] {
        let hits = fixture.hits(path);
        println!("engine: requests for {path}: {hits:?}");
        assert!(hits.is_empty(), "the engine loaded {path}: {hits:?}");
    }
    let blocked: Vec<String> = events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            PreviewEvent::Blocked { url, .. } => Some(url.clone()),
            PreviewEvent::Failed(_) | PreviewEvent::Page { .. } => None,
        })
        .collect();
    println!("engine: blocked and reported {blocked:?}");
    for path in [
        "/blocked-redirect",
        "/blocked-assign",
        "/blocked-meta",
        "/blocked-frame",
        "/automatic-popup",
        "/popup-target",
        "/anchor-target",
        "/download",
        "tauri://localhost",
    ] {
        assert!(
            blocked.iter().any(|u| u.contains(path)),
            "{path} was not reported: {blocked:?}"
        );
    }
    let mut labels: Vec<String> = app.webviews().keys().cloned().collect();
    labels.sort();
    assert_eq!(
        labels,
        ["main", "preview-1"],
        "a popup left a webview behind"
    );
    assert!(
        dir.join("home/Downloads")
            .read_dir()
            .unwrap()
            .next()
            .is_none(),
        "a download reached the fixture's Downloads folder"
    );
    // 4. Give WebKit a capture device and the X11 clipboard actual text.
    // A missing API/device, a timeout or a dismissed prompt is not a denial.
    app.get_webview("preview-1")
        .unwrap()
        .with_webview(|platform| {
            platform
                .inner()
                .settings()
                .unwrap()
                .set_enable_mock_capture_devices(true);
        })
        .unwrap();
    let mut clipboard = arboard::Clipboard::new().unwrap();
    clipboard.set_text("native preview fixture").unwrap();
    for (action, denied) in [
        ("media", json!("NotAllowedError")),
        ("notification", json!("denied")),
        ("geo", json!(1)),
        ("clipboard", json!("NotAllowedError")),
    ] {
        let result = click_action(&mut app, &host, &fixture, &origin, action);
        println!("engine: {action}: {result}");
        assert_eq!(result, denied, "{action} did not return permission denied");
    }
    check_file_drop(&mut app, &host, &fixture, &origin, dir);

    // 5. Close.
    let data = std::fs::read_dir(dir.join("local/preview"))
        .unwrap()
        .count();
    assert_eq!(data, 1, "one data directory while the view is open");
    host.close("preview-1").unwrap();
    pump(&mut app, 800);
    assert!(
        app.get_webview("preview-1").is_none(),
        "the webview is gone"
    );
    assert_eq!(
        std::fs::read_dir(dir.join("local/preview"))
            .unwrap()
            .count(),
        0,
        "its data directory is gone"
    );
    host.create("preview-1", fixture.port, bounds(), Arc::new(|_| {}))
        .unwrap();
    host.navigate("preview-1", &format!("{origin}/after"))
        .unwrap();
    assert_eq!(
        next_report(&mut app, &fixture, "after", 10),
        empty,
        "reopened preview"
    );
    host.close("preview-1").unwrap();
}

mod private {
    //! The directory rules of the native test, which need no display.

    use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};

    use super::*;

    #[test]
    fn a_fresh_directory_is_private_and_two_are_never_the_same() {
        let (a, b) = (private_dir(), private_dir());
        assert_ne!(a, b);
        for dir in [&a, &b] {
            let meta = std::fs::symlink_metadata(dir).unwrap();
            assert_eq!(meta.permissions().mode() & 0o777, 0o700);
            std::fs::remove_dir(dir).unwrap();
        }
    }

    #[test]
    #[should_panic(expected = "is not a plain directory")]
    fn a_symlink_in_place_of_the_directory_is_refused() {
        let target = private_dir();
        let link = std::env::temp_dir().join(format!("tauminus-link-{}", std::process::id()));
        let _ = std::fs::remove_file(&link);
        symlink(&target, &link).unwrap();
        let guard = Cleanup(vec![link.clone(), target]);
        verify_private(&link);
        drop(guard);
    }

    #[test]
    #[should_panic(expected = "is not private")]
    fn a_directory_others_can_enter_is_refused() {
        let dir = std::env::temp_dir().join(format!("tauminus-open-{}", std::process::id()));
        let _ = std::fs::remove_dir(&dir);
        std::fs::DirBuilder::new().mode(0o755).create(&dir).unwrap();
        let guard = Cleanup(vec![dir.clone()]);
        verify_private(&dir);
        drop(guard);
    }

    /// Removes what a test made, also when it panics.
    struct Cleanup(Vec<PathBuf>);

    impl Drop for Cleanup {
        fn drop(&mut self) {
            for path in &self.0 {
                let _ = std::fs::remove_file(path);
                let _ = std::fs::remove_dir(path);
            }
        }
    }
}
