// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The packaged phone frame, Tauri commands and GuardBroker are real. Only the
//! remote helper and its host are simulated; the fixture never executes a command.
use super::{main_csp::wait_for_value, native_app_with, on_private_display};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauminus_app::guard_broker::audit::{AuditError, GuardAudit, GuardBatch};
use tauminus_app::guard_broker::{
    BrokerTransport, Expected, ExpectedHelper, GuardBroker, GuardDeps, OpenError, Opened,
    PolicyError, PolicySource, Snapshot, Unavailable,
};
use tauminus_app::ports::{BoxFuture, TerminalEvent, TerminalInput, TerminalStream, Terminator};
use tauminus_domain::HostId;
use tauminus_domain::agent_journal::{HELPER_PROTOCOL, HELPER_VERSION};
use tauri::Manager as _;
use tokio::sync::mpsc;

const HOST: &str = "phone-test";
const AGENT: &str = "00000000000000000000000000000001";
const SOCKET: &str = "/run/user/1000/tauminus/guard/aaaaaaaaaaaaaaaa-bbbbbbbbbbbbbbbb.sock";
const REVISION: u64 = 17;
const ID: u64 = 23;

struct Remote(Mutex<Option<TerminalStream>>);
struct End;
impl Terminator for End {
    fn terminate(&self) {}
}
impl BrokerTransport for Remote {
    fn open<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Result<Opened, OpenError>> {
        Box::pin(async move {
            assert_eq!(host.as_str(), HOST);
            self.0
                .lock()
                .unwrap()
                .take()
                .map(|stream| Opened {
                    stream,
                    socket: SOCKET.into(),
                })
                .ok_or(OpenError::NoLink)
        })
    }
}
impl PolicySource for Remote {
    fn snapshot<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Result<Snapshot, PolicyError>> {
        Box::pin(async move {
            assert_eq!(host.as_str(), HOST);
            Ok(Snapshot {
                revision: REVISION,
                active: true,
                allow: vec![],
                deny: vec![],
                confirm_name: None,
            })
        })
    }
}
impl ExpectedHelper for Remote {
    fn expected<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Result<Expected, Unavailable>> {
        Box::pin(async move {
            assert_eq!(host.as_str(), HOST);
            Ok(Expected {
                version: HELPER_VERSION.into(),
                protocol: HELPER_PROTOCOL,
                sha256: "a".repeat(64),
                os: "linux".into(),
                arch: "x86_64".into(),
                socket: SOCKET.into(),
            })
        })
    }
}
impl GuardAudit for Remote {
    fn append(&self, _: GuardBatch) -> BoxFuture<'_, Result<(), AuditError>> {
        Box::pin(async { Ok(()) })
    }
}

struct Peer {
    output: mpsc::Sender<TerminalEvent>,
    input: mpsc::Receiver<TerminalInput>,
}
impl Peer {
    fn new() -> (Arc<GuardBroker>, Self) {
        let (input, rx) = mpsc::channel(16);
        let (output, events) = mpsc::channel(16);
        let remote = Arc::new(Remote(Mutex::new(Some(TerminalStream {
            input,
            events,
            terminator: Box::new(End),
        }))));
        let broker = GuardBroker::new(
            GuardDeps {
                audit: remote.clone(),
                policy: remote.clone(),
                helper: remote.clone(),
                transport: remote,
                jitter: Arc::new(|| 0.5),
                stable: Duration::from_secs(60),
            },
            100,
        );
        (broker, Self { output, input: rx })
    }
    async fn send(&self, message: Value) {
        let raw = serde_json::to_vec(&message).unwrap();
        let mut frame = u32::try_from(raw.len()).unwrap().to_be_bytes().to_vec();
        frame.extend(raw);
        self.output
            .send(TerminalEvent::Output(frame))
            .await
            .unwrap();
    }
    async fn read(&mut self, kind: &str) -> Value {
        loop {
            let received = tokio::time::timeout(Duration::from_secs(10), self.input.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for helper frame {kind}"));
            let Some(TerminalInput::Data(bytes)) = received else {
                panic!("helper stream ended before {kind}")
            };
            assert_eq!(
                u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize,
                bytes.len() - 4
            );
            let frame: Value = serde_json::from_slice(&bytes[4..]).unwrap();
            if frame["type"] == "heartbeat" {
                self.send(json!({"type":"heartbeat","seq":frame["seq"]}))
                    .await;
                continue;
            }
            assert_eq!(frame["type"], kind);
            return frame;
        }
    }
    async fn hold(&mut self, broker: &Arc<GuardBroker>) {
        let host = HostId::parse(HOST).unwrap();
        broker.start(&host, 1);
        self.read("hello").await;
        assert_eq!(self.read("policy").await["revision"], REVISION);
        self.send(json!({"type":"hello","protocol":HELPER_PROTOCOL,"version":HELPER_VERSION,"os":"linux","arch":"x86_64",
            "spool":"/home/demo/.local/state/tauminus/agents/spool","helper":{"sha256":"a".repeat(64),"inode":"1","mtime":"2"}})).await;
        self.send(json!({"type":"bound","socket":SOCKET})).await;
        self.send(json!({"type":"applied","revision":REVISION}))
            .await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while !matches!(
                broker.availability(&host),
                tauminus_app::guard_broker::Availability::Live(_)
            ) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the native broker accepted the fixture policy");
        let registered = broker.register(&host, AGENT, None, "Phone fixture");
        let responds = async {
            self.read("register").await;
            self.send(json!({"type":"registered","agent":AGENT})).await;
        };
        let (result, ()) = tokio::join!(registered, responds);
        result.unwrap();
        self.send(json!({"type":"held","id":ID,"request":format!("{ID:032x}"),"revision":REVISION,"agent":AGENT,"session":null,
            "cwd":"/home/demo","command":"pwd","findings":[]})).await;
    }
    async fn confirm(&mut self) {
        assert_eq!(
            self.read("answer").await,
            json!({"type":"answer","id":ID,"revision":REVISION,"decision":"allow"})
        );
        let request = format!("{ID:032x}");
        self.send(json!({"type":"call","id":ID,"request":request,"revision":REVISION,"agent":AGENT,"session":null,
            "cwd":"/home/demo","command":"pwd","findings":[],"outcome":"allowed","reason":""})).await;
        assert_eq!(self.read("call-ack").await["status"], "recorded");
        self.send(json!({"type":"call-finished","id":ID,"request":request,"revision":REVISION,"agent":AGENT,
            "session":null,"outcome":"allowed","reason":""})).await;
    }
}

#[test]
#[ignore = "needs packaged assets, WebKitGTK and Xvfb"]
#[expect(
    clippy::print_stderr,
    reason = "show which step the WebKitGTK child reached when the parent times out"
)]
fn phone_allow_reaches_the_native_guard_broker() {
    on_private_display(
        "preview::native::phone_guard::phone_allow_reaches_the_native_guard_broker",
        |dir| {
            let (broker, mut peer) = Peer::new();
            let configured = broker.clone();
            let mut context = tauri::generate_context!(test = true);
            let window = context
                .config_mut()
                .app
                .windows
                .iter_mut()
                .find(|window| window.label == "main")
                .unwrap();
            window.min_width = Some(320.);
            window.width = 390.;
            window.height = 844.;
            let mut app = native_app_with(dir, context, move |app| {
                assert!(app.manage(configured));
            });
            eprintln!("Phone fixture launched the packaged window");
            assert_eq!(
                wait_for_value(
                    &mut app,
                    "document.querySelector('.tm-phone-frame') && innerWidth < 760 ? location.href : null"
                ),
                "tauri://localhost/"
            );
            tauri::async_runtime::block_on(async {
                tokio::time::timeout(Duration::from_secs(15), peer.hold(&broker))
                    .await
                    .expect("timed out establishing the synthetic held call");
            });
            eprintln!(
                "Phone fixture submitted held call {ID} for {HOST} under revision {REVISION}"
            );
            let click = |selector: &str, label: &str| {
                format!(
                    "(() => {{ const el=Array.from(document.querySelectorAll({selector:?})).find(b=>b.textContent.includes({label:?}) && b.getBoundingClientRect().width>0); if(!el)return null; el.click(); return true; }})()"
                )
            };
            assert_eq!(
                wait_for_value(
                    &mut app,
                    &click(".tm-phone-frame button", "1 held tool call")
                ),
                true
            );
            assert_eq!(
                wait_for_value(
                    &mut app,
                    &click("dialog[aria-label='Needs input'] button", HOST)
                ),
                true
            );
            assert_eq!(
                wait_for_value(
                    &mut app,
                    "document.querySelector('[aria-label=\"Review held tool call\"]')?.textContent.includes('pwd') || null"
                ),
                true
            );
            assert_eq!(
                wait_for_value(
                    &mut app,
                    &click("[aria-label='Review held tool call'] button", "Allow")
                ),
                true
            );
            // Pump the Wry loop while the native command waits for the helper's receipt.
            let done = tauri::async_runtime::spawn(async move {
                peer.confirm().await;
            });
            let end = std::time::Instant::now() + Duration::from_secs(15);
            while !done.inner().is_finished() && std::time::Instant::now() < end {
                super::pump(&mut app, 30);
            }
            if !done.inner().is_finished() {
                done.abort();
                panic!(
                    "the phone decision did not complete the native helper exchange in 15 seconds"
                );
            }
            tauri::async_runtime::block_on(done).unwrap();
            assert_eq!(
                wait_for_value(
                    &mut app,
                    "document.querySelector('[aria-label=\"Review held tool call\"]') ? null : true"
                ),
                true
            );
        },
    );
}
