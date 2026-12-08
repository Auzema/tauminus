// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Native Linux session-load benchmark. Only the host inventory and the journal
//! contents are fixtures. SSH, PTYs, screen workers, list IPC and React all run.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use tauminus_app::agents::{AgentError, StreamHandle};
use tauminus_app::host_links::{
    CheckedSnapshot, HerdrScan, HostLinks, HostSnapshot, LinkFailure, LinkSource, LinkStatus,
    TmuxSessionScan, TmuxVersionRead,
};
use tauminus_app::ports::{
    AgentEventSource, BoxFuture, EventSourceError, JournalStream, SshConnection, TerminalEvent,
    TerminalInput, TerminalStream,
};
use tauminus_app::{Connections, LocalShells, Login, SessionError, SessionManager};
use tauminus_domain::agent_journal::Position;
use tauminus_domain::agent_launch::{AgentCli, LaunchToken};
use tauminus_domain::{
    AuthMethod, AuthOptions, Endpoint, HostId, HostName, HostRef, LaunchPane, LocalShell, PaneId,
    Route, RuntimeId, RuntimeInstance, SessionId, SessionKey, SshTarget, TerminalSize, UserName,
};
use tauri::{AppHandle, Manager, Webview, Wry};
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, timeout};

use super::{AgentsState, Watched};

const ATTACHED: usize = 64;
const DETACHED: usize = 500;
const HOSTS: usize = 20;
const PROBES: usize = 40;
const ROWS: &str = r#"section[aria-label="Agents"] button[data-flyout-row]"#;

pub(crate) fn configure(builder: tauri::Builder<Wry>) -> tauri::Builder<Wry> {
    let Some(dir) = std::env::var_os("TAUMINUS_SESSION_LOAD").map(PathBuf::from) else {
        return builder;
    };
    let start = Once::new();
    builder.plugin(
        tauri::plugin::Builder::<Wry, ()>::new("session-load")
            .js_init_script("window.__sessionLoad = {};")
            .on_page_load(move |view, payload| {
                if view.label() != "main"
                    || payload.event() != tauri::webview::PageLoadEvent::Finished
                {
                    return;
                }
                start.call_once(|| {
                    let dir = dir.clone();
                    let view = view.clone();
                    tauri::async_runtime::spawn(async move {
                        let app = view.app_handle();
                        let result = run(app, &view, &dir).await;
                        let report =
                            result.unwrap_or_else(|error| json!({"error": format!("{error:#}")}));
                        if let Err(error) =
                            std::fs::write(dir.join("native.json"), report.to_string())
                        {
                            tracing::error!(%error, "could not save session load report");
                        }
                        app.exit(i32::from(report.get("error").is_some()));
                    });
                });
            })
            .build(),
    )
}

struct Source {
    target: SshTarget,
    revision: watch::Sender<u64>,
}

impl Source {
    fn login_for(&self, host: &HostId) -> Login {
        Login::new(host.clone(), self.target.clone(), None, Arc::default())
            .with_sign_in_sources([self.revision.subscribe()])
    }
}

impl LinkSource for Source {
    fn revisions(&self, _: &HostId) -> watch::Receiver<u64> {
        self.revision.subscribe()
    }

    fn login<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Result<Login, LinkFailure>> {
        Box::pin(async move { Ok(self.login_for(host)) })
    }

    fn refresh<'a>(
        &'a self,
        _: &'a HostId,
        _: &'a Arc<dyn SshConnection>,
    ) -> BoxFuture<'a, Result<CheckedSnapshot, String>> {
        Box::pin(async {
            Ok(CheckedSnapshot::new(
                Ok(HostSnapshot {
                    tmux: TmuxSessionScan::NotRunning,
                    tmux_version: TmuxVersionRead::NotAsked,
                    herdr: HerdrScan::Absent,
                    journal: None,
                }),
                [self.revision.subscribe()],
            ))
        })
    }
}

// Each loopback SSH exec channel runs cat: the test controls exactly when a
// hook line arrives. The production JournalReader and its follower consume it.
struct Journal(Mutex<Option<TerminalStream>>);
struct Bytes(TerminalStream);

impl AgentEventSource for Journal {
    fn open<'a>(
        &'a self,
        _: &'a HostRef,
        _: Option<Position>,
    ) -> BoxFuture<'a, Result<Box<dyn JournalStream>, EventSourceError>> {
        let stream = self.0.lock().expect("fixture journal lock").take();
        Box::pin(async move {
            Ok(
                Box::new(Bytes(stream.ok_or(EventSourceError::NotConnected)?))
                    as Box<dyn JournalStream>,
            )
        })
    }
}

impl JournalStream for Bytes {
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, EventSourceError>> {
        Box::pin(async {
            match self.0.events.recv().await {
                Some(TerminalEvent::Output(bytes)) => Ok(Some(bytes)),
                other => Err(EventSourceError::Failed(format!(
                    "fixture journal ended: {other:?}"
                ))),
            }
        })
    }
}

struct Host {
    id: HostId,
    status: watch::Receiver<LinkStatus>,
    journal: mpsc::Sender<TerminalInput>,
}

async fn connect(
    connections: &Connections,
    links: &HostLinks,
    source: &Source,
    state: &AgentsState,
    watched: &Watched,
    n: usize,
) -> Result<Host> {
    let id = HostId::parse(&format!("load-{n}"))?;
    let mut status = links.status(&id);
    ensure!(links.start(&id).await, "link {id} retired");
    let diagnostic = status.clone();
    drop(
        timeout(
            Duration::from_secs(30),
            status.wait_for(|s| matches!(s, LinkStatus::Connected(_))),
        )
        .await
        .with_context(|| format!("link {id} did not connect: {:?}", *diagnostic.borrow()))??,
    );
    state.sessions.watch_link(id.clone(), status.clone());
    let connection = connections
        .live(&source.login_for(&id))
        .context("missing SSH connection")?;
    let stream = connection.open_stdout_control("cat").await?;
    let journal = stream.input.clone();
    tokio::spawn(super::read_journal(
        Arc::downgrade(&state.sessions),
        HostRef::Saved(id.clone()),
        Arc::new(Journal(Mutex::new(Some(stream)))),
        watched.clone(),
        super::JOURNAL_RETRY,
        Arc::default(),
    ));
    journal
        .send(TerminalInput::Data(
            b"{\"start\":\"restart\"}\n{\"generation\":1,\"created_ms\":1}\n{\"caught_up\":true}\n"
                .to_vec(),
        ))
        .await?;
    Ok(Host {
        id,
        status,
        journal,
    })
}

async fn evaluate(view: &Webview, expression: &str) -> Result<Value> {
    let (send, mut receive) = mpsc::channel(1);
    view.eval_with_callback(expression, move |value| {
        let _ = send.try_send(value);
    })?;
    let raw = timeout(Duration::from_secs(10), receive.recv())
        .await
        .with_context(|| format!("webview callback timed out for {expression}"))?
        .with_context(|| format!("webview evaluation dropped for {expression}"))?;
    Ok(serde_json::from_str(&raw)?)
}

async fn until(view: &Webview, expression: &str, limit: Duration) -> Result<Value> {
    timeout(limit, async {
        loop {
            let value = evaluate(view, expression).await?;
            if value != Value::Null && value != Value::Bool(false) {
                return Ok(value);
            }
            sleep(Duration::from_millis(4)).await;
        }
    })
    .await
    .with_context(|| format!("timed out waiting for {expression}"))?
}

#[derive(Deserialize)]
struct Pane {
    id: u64,
    cols: u16,
    rows: u16,
}

async fn idle_window(dir: &Path, phase: &str) -> Result<()> {
    std::fs::write(dir.join(phase), b"ready")?;
    sleep(Duration::from_secs(60)).await;
    let sampled = dir.join(format!("{phase}-sampled"));
    timeout(Duration::from_secs(15), async {
        while !sampled.exists() {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .with_context(|| format!("CPU sampler did not finish {phase}"))?;
    Ok(())
}

fn rss_kib() -> Result<u64> {
    let status = std::fs::read_to_string("/proc/self/status")?;
    let rss = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .context("missing VmRSS")?;
    Ok(rss
        .trim()
        .strip_suffix(" kB")
        .context("invalid VmRSS unit")?
        .trim()
        .parse()?)
}

#[expect(
    clippy::too_many_lines,
    reason = "one ordered fixture keeps the original sessions alive"
)]
async fn run(app: &AppHandle, view: &Webview, dir: &Path) -> Result<Value> {
    ensure!(
        app.state::<crate::Paths>().home.as_deref() == Some(dir.join("home").as_path()),
        "session load requires its scratch HOME"
    );
    let first = until(view, "window.__sessionLoad?.error || window.__sessionLoad?.baseline != null && window.__sessionLoad.baseline",
        Duration::from_secs(60)).await?;
    let first = first
        .as_u64()
        .with_context(|| format!("one-tab setup: {first}"))?;
    let manager = app.state::<Arc<SessionManager>>();
    ensure!(
        manager.open_count() == 1,
        "baseline needs exactly one local PTY"
    );
    sleep(Duration::from_secs(3)).await;
    let first = SessionId::new(first);
    let received = manager.received(first)?;
    idle_window(dir, "baseline").await?;
    ensure!(
        manager.received(first)? == received,
        "output during the single-tab baseline"
    );
    view.eval("window.dispatchEvent(new Event('session-load-baseline'))")?;
    let ready = until(
        view,
        "window.__sessionLoad?.error || window.__sessionLoad?.panes || false",
        Duration::from_secs(150),
    )
    .await?;
    if let Some(error) = ready.as_str() {
        bail!("terminal setup: {error}");
    }
    let panes: Vec<Pane> = serde_json::from_value(ready)?;
    let ids: HashSet<_> = panes.iter().map(|p| SessionId::new(p.id)).collect();
    ensure!(
        panes.len() == ATTACHED && ids.len() == ATTACHED,
        "expected 64 distinct terminal tabs"
    );
    let state = app.state::<AgentsState>();
    let terminals_rss = rss_kib()?;
    tracing::info!(tabs = ids.len(), "terminal tabs ready");
    let connections = app.state::<Arc<Connections>>();
    let endpoint = Endpoint::new(
        UserName::parse(std::env::var("USER")?.as_str())?,
        HostName::parse("127.0.0.1")?,
        std::fs::read_to_string(dir.join("port"))?.trim().parse()?,
    )?;
    let source = Arc::new(Source {
        target: SshTarget::new(
            endpoint,
            vec![],
            Route::Direct,
            AuthOptions {
                methods: vec![AuthMethod::PublicKey],
                identity_files: vec![dir.join("client")],
                identities_only: true,
                ..AuthOptions::default()
            },
        )?,
        revision: watch::Sender::new(0),
    });
    let links = HostLinks::new(Arc::clone(&connections), source.clone());
    let watched = Watched::default();
    let mut hosts = Vec::new();
    for n in 0..HOSTS {
        hosts.push(connect(&connections, &links, &source, &state, &watched, n).await?);
    }
    let links_rss = rss_kib()?;
    tracing::info!(channels = hosts.len(), "SSH journal channels open");
    let mut keys = Vec::new();
    for n in 0..ATTACHED + DETACHED {
        let number = u32::try_from(n)?;
        let key = SessionKey::new(
            HostRef::Saved(hosts[n % HOSTS].id.clone()),
            RuntimeInstance::tmux(1, 1),
            RuntimeId::parse(&format!("${n}"))?,
        );
        let token = LaunchToken::from_bytes(u128::from(number).to_be_bytes());
        watched.watch(token.clone());
        state.sessions.restored(
            key.clone(),
            token,
            LaunchPane {
                id: PaneId(number),
                pid: 1000 + number,
            },
            Some(AgentCli::ClaudeCode),
            1,
        )?;
        if let Some(pane) = panes.get(n) {
            let session = SessionId::new(pane.id);
            state.sessions.stream_started_replaying(
                state.sessions.reserve(&key)?,
                session,
                &StreamHandle::default(),
                &*state.screens,
                TerminalSize::new(pane.cols, pane.rows)?,
                None,
            )?;
            // Both screens see output before the idle window. The already-open
            // PTY is exclusively the fixture's and cannot produce a later prompt.
            manager
                .write_text(
                    session,
                    "printf '\\033[?1049hload-ready\\r\\n'; exec /bin/sleep 600\r".into(),
                )
                .await?;
        }
        keys.push(key);
    }
    let original = || -> Result<Vec<u64>> {
        let rows = state.sessions.rows();
        ensure!(
            rows.len() == keys.len() && rows.iter().all(|r| r.tracking.hooks),
            "expected all 564 agent records with live journal readers"
        );
        ensure!(
            hosts
                .iter()
                .all(|h| matches!(*h.status.borrow(), LinkStatus::Connected(_))
                    && !h.journal.is_closed()),
            "a host link or journal ended"
        );
        let attached: HashSet<_> = rows.iter().filter_map(|r| r.attached).collect();
        ensure!(
            attached == ids && manager.open_count() == ATTACHED,
            "an original terminal was lost"
        );
        Ok(panes
            .iter()
            .map(|p| manager.received(SessionId::new(p.id)))
            .collect::<Result<_, _>>()?)
    };
    let row_count = format!(
        "document.querySelectorAll('{ROWS}').length === {}",
        keys.len()
    );
    tracing::info!(records = keys.len(), "agent records restored");
    until(view, &row_count, Duration::from_secs(90)).await?;
    tracing::info!(rows = keys.len(), "Agents rows present");
    let cap = state
        .sessions
        .reserve(&keys[ATTACHED])
        .err()
        .context("65th agent stream admitted")?;
    ensure!(
        matches!(cap, AgentError::Cap),
        "unexpected agent refusal: {cap}"
    );
    let terminal_cap = app
        .state::<LocalShells>()
        .open(
            &LocalShell::default(),
            TerminalSize::default(),
            crate::ipc::ChannelSink {
                output: tauri::ipc::Channel::new(|_| Ok(())),
                exit: tauri::ipc::Channel::new(|_| Ok(())),
            },
        )
        .err()
        .context("65th PTY admitted")?;
    ensure!(
        matches!(terminal_cap, SessionError::LimitReached { max: ATTACHED }),
        "{terminal_cap}"
    );
    sleep(Duration::from_secs(3)).await;
    let quiet = original()?;
    idle_window(dir, "idle").await?;
    ensure!(
        original()? == quiet,
        "terminal output during the idle CPU sample"
    );

    let mut latency = Vec::new();
    for n in ATTACHED..ATTACHED + PROBES {
        let token = LaunchToken::from_bytes((n as u128).to_be_bytes());
        let line = format!(
            "{{\"agent\":\"{token}\",\"seq\":1,\"ms\":1,\"event\":\"UserPromptSubmit\"}}\n"
        );
        let label = format!("${n}. ");
        let expression = format!(
            r#"(() => {{const b = document.querySelector('{ROWS}[aria-label^="{label}"]'); return !!b && b.getBoundingClientRect().height > 0 && b.getAttribute('aria-label').includes('. Working');}})()"#
        );
        ensure!(
            evaluate(view, &expression).await? == false,
            "probe row already working"
        );
        let start = Instant::now();
        hosts[n % HOSTS]
            .journal
            .send(TerminalInput::Data(line.into_bytes()))
            .await?;
        until(view, &expression, Duration::from_secs(10)).await?;
        latency.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    original()?;
    Ok(
        json!({"attached": ids.len(), "detached": keys.len() - ids.len(), "hosts": hosts.len(),
        "journal_readers": hosts.len(), "cap_reason": cap.to_string(), "terminal_cap_reason": terminal_cap.to_string(),
        "after_tabs_rss_kib": terminals_rss, "after_links_rss_kib": links_rss, "status_ms": latency}),
    )
}
