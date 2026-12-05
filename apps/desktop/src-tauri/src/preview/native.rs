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
//! xvfb-run -a cargo test -p tauminus-desktop --lib preview::native \
//!     -- --ignored --test-threads=1 --nocapture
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
//!    A reload keeps the preview's own.
//! 3. A redirect, `location.assign`, a meta refresh and a frame to another
//!    host do not load, and a popup and a download open and save nothing.
//! 4. `getUserMedia`, `Notification.requestPermission`, geolocation and
//!    clipboard read end in a denial.
//! 5. Closing the view removes the webview and its data directory.
//!
//! One test: the engine starts once per process. It makes a private 0700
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
//! green. A click or a drop by a person is not simulated either: popups here
//! are script-initiated, and dropping a file is not tried.

#![expect(
    clippy::print_stdout,
    clippy::too_many_lines,
    reason = "a manual harness: the printed lines are its report, and one test walks the whole list"
)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tauminus_app::{Bounds, PreviewEvent, PreviewHost};
use tauri::{App, Manager, Wry};

use super::*;
use crate::{Paths, install, specta_builder};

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

fn permission_script() -> &'static str {
    r"<script>
(async () => {
  const r = {};
  const settle = async (name, run) => {
    try { r[name] = 'granted: ' + String(await run()); }
    catch (e) { r[name] = 'denied: ' + String((e && e.name) || e) + ' ' + String((e && e.message) || ''); }
  };
  await settle('getUserMedia', () => navigator.mediaDevices.getUserMedia({ audio: true }));
  await settle('notification', async () => {
    const answer = await Notification.requestPermission();
    if (answer !== 'granted') throw new Error('answer=' + answer);
    return answer;
  });
  await settle('geolocation', () => new Promise((ok, no) =>
    navigator.geolocation.getCurrentPosition(ok, (e) => no(new Error('code ' + e.code)),
      { timeout: 3000 })));
  await settle('clipboard', () => navigator.clipboard.readText());
  await fetch('/report?who=perms', { method: 'POST', body: JSON.stringify(r) });
})();
</script>"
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
            .filter(|(p, _)| p.starts_with(path))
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
        (_, "/perms") => ("200 OK", page(&format!("perms{}", permission_script()))),
        (_, "/main") => (
            "200 OK",
            page(
                r"main<script>
(async () => {
  const r = { cookie: document.cookie, storage: localStorage.getItem('pv') };
  document.cookie = 'mv=1; path=/';
  localStorage.setItem('mv', '1');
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
        (_, "/popups") => (
            "200 OK",
            page(&format!(
                r"popups<script>
(async () => {{
  const r = {{}};
  const w = window.open('http://127.0.0.1:{port}/popup', '_blank');
  r.opened = w !== null;
  r.openedOther = window.open('http://localhost:{port}/blocked-popup', '_blank') !== null;
  const t = document.createElement('a');
  t.href = 'http://localhost:{port}/blocked-anchor'; t.target = '_blank';
  document.body.append(t); t.click();
  const a = document.createElement('a');
  a.href = '/download'; a.download = 'x.bin'; document.body.append(a); a.click();
  const f = document.createElement('iframe');
  f.src = 'http://localhost:{port}/blocked-frame'; document.body.append(f);
  await new Promise((ok) => setTimeout(ok, 1500));
  await fetch('/report?who=popups', {{ method: 'POST', body: JSON.stringify(r) }});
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
        (_, "/popup") => (
            "200 OK",
            page(
                r"popup<script>
(async () => {
  const r = { href: location.href, opener: String(window.opener), name: window.name,
              tauri: typeof window.__TAURI__,
              internals: typeof window.__TAURI_INTERNALS__, top: window === window.top };
  try { await window.__TAURI_INTERNALS__.invoke('hosts_list', {}); r.invoke = 'RAN'; }
  catch (e) { r.invoke = String((e && e.message) || e).slice(0, 90); }
  await fetch('/report?who=popup', { method: 'POST', body: JSON.stringify(r) });
})();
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
#[test]
#[ignore = "needs a display and a native engine: run under xvfb-run, see the module docs"]
fn the_native_engine_keeps_the_preview_apart_from_the_app() {
    if let Some(dir) = std::env::var_os(CHILD_DIR) {
        let dir = PathBuf::from(dir);
        verify_private(&dir);
        run_native(&dir);
        return;
    }
    let dir = private_dir();
    let (home, xdg) = (dir.join("home"), dir.join("xdg"));
    for path in [
        home.join(".ssh"),
        xdg.join("config"),
        xdg.join("data"),
        xdg.join("cache"),
    ] {
        std::fs::create_dir_all(&path).unwrap();
    }
    std::fs::write(home.join(".ssh/config"), "# empty\n").unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "preview::native::the_native_engine_keeps_the_preview_apart_from_the_app",
            "--exact",
            "--ignored",
            "--test-threads=1",
            "--nocapture",
        ])
        .env(CHILD_DIR, &dir)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", xdg.join("config"))
        .env("XDG_DATA_HOME", xdg.join("data"))
        .env("XDG_CACHE_HOME", xdg.join("cache"))
        .status()
        .expect("the child test process starts");
    // What the engine wrote stays inside the directory it was given.
    println!("engine: profile files {:?}", profile_files(&dir));
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(
        status.success(),
        "the native test failed in its child: {status}"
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

/// The checks, in the child, below `dir`.
fn run_native(dir: &Path) {
    let mut names: Vec<&'static str> = COMMANDS.to_vec();
    names.extend(PLUGIN_COMMANDS);
    let fixture = Fixture::start(names.clone());

    let mut app = tauri::Builder::<Wry>::default()
        .any_thread()
        .invoke_handler(specta_builder().invoke_handler())
        .build(tauri::generate_context!(test = true))
        .expect("the app builds with the shipped context");
    install(
        &app,
        Paths {
            config_dir: dir.join("config"),
            local_data_dir: dir.join("local"),
            cache_dir: dir.join("cache"),
            home: Some(dir.join("home")),
            downloads: Some(dir.join("downloads")),
        },
    );
    pump(&mut app, 500);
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
        bounds(),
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
    println!("engine: rejected for a reason other than the ACL: {not_acl:?}");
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
    assert!(
        after["cookie"].as_str().unwrap().contains("pv=1"),
        "a navigation keeps cookies"
    );
    assert!(
        !after["cookie"].as_str().unwrap().contains("mv"),
        "main's cookie reached the preview"
    );
    assert_eq!(
        after["mv"],
        Value::Null,
        "main's storage reached the preview"
    );

    // 3. Navigation off the origin, popups and downloads.
    for path in ["/redirect", "/redirect-tauri", "/assign", "/meta"] {
        host.navigate("preview-1", &format!("{origin}{path}"))
            .unwrap();
        pump(&mut app, 2500);
    }
    host.navigate("preview-1", &format!("{origin}/popups"))
        .unwrap();
    let popups = next_report(&mut app, &fixture, "popups", 30);
    while let Ok((from, value)) = fixture.reports.try_recv() {
        println!("engine: late report from {from}: {value}");
    }
    println!("engine: popups {popups}");
    println!(
        "engine: webviews after the popup {:?}",
        app.webviews().keys().collect::<Vec<_>>()
    );
    pump(&mut app, 1500);
    while let Ok((from, value)) = fixture.reports.try_recv() {
        println!("engine: late report from {from}: {value}");
    }
    let mut requested = Vec::new();
    for path in [
        "/blocked-redirect",
        "/blocked-assign",
        "/blocked-meta",
        "/blocked-frame",
        "/blocked-popup",
        "/blocked-anchor",
        "/popup",
    ] {
        let hits = fixture.hits(path);
        println!("engine: requests for {path}: {hits:?}");
        // `/popup` is on the preview's own origin, which the view may load
        // anyway. Every other path names another host and must not be
        // requested.
        if !hits.is_empty() && path != "/popup" {
            requested.push(path);
        }
    }
    let blocked: Vec<String> = events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            PreviewEvent::Blocked { url, .. } => Some(url.clone()),
            PreviewEvent::Failed(_) => None,
        })
        .collect();
    println!("engine: blocked and reported {blocked:?}");
    for path in [
        "/blocked-redirect",
        "/blocked-assign",
        "/blocked-meta",
        "/blocked-frame",
        "/download",
        "tauri://localhost",
    ] {
        assert!(
            blocked.iter().any(|u| u.contains(path)),
            "{path} was not reported: {blocked:?}"
        );
    }
    // A popup that no user gesture asked for is stopped by the engine
    // before the handler runs, so it is not reported. Recorded, not
    // asserted: a real click on a `target=_blank` link was not tried.
    for path in ["/popup", "/blocked-popup", "/blocked-anchor"] {
        println!(
            "engine: popup to {path} reported: {}",
            blocked.iter().any(|u| u.contains(path))
        );
    }
    assert_eq!(
        popups["opened"],
        json!(false),
        "window.open returned a window"
    );
    assert_eq!(
        popups["openedOther"],
        json!(false),
        "window.open returned a window"
    );
    let mut labels: Vec<String> = app.webviews().keys().cloned().collect();
    labels.sort();
    assert_eq!(
        labels,
        ["main", "preview-1"],
        "a popup left a webview behind"
    );
    assert!(requested.is_empty(), "the engine requested {requested:?}");

    // 4. Permission prompts.
    host.navigate("preview-1", &format!("{origin}/perms"))
        .unwrap();
    let perms = next_report(&mut app, &fixture, "perms", 40);
    println!("engine: permissions {perms}");
    for kind in ["getUserMedia", "notification", "geolocation", "clipboard"] {
        let answer = perms[kind].as_str().unwrap_or("");
        assert!(answer.starts_with("denied"), "{kind}: {answer}");
    }
    // The engine's own answers: a geolocation error 1 is PERMISSION_DENIED,
    // and a notification answer is `denied` or `default`, never granted.
    assert!(perms["geolocation"].as_str().unwrap().contains("code 1"));
    assert!(perms["notification"].as_str().unwrap().contains("answer="));
    // No microphone exists on a test machine, so an error that says "no
    // device" would be the same with or without our denial.
    let media = perms["getUserMedia"].as_str().unwrap();
    println!(
        "engine: getUserMedia ended in {media}, which is {}",
        if media.contains("NotAllowedError") {
            "a denial"
        } else {
            "inconclusive here (no capture device)"
        }
    );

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
