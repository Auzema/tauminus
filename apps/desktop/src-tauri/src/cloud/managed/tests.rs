// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

pub(in crate::cloud) async fn bind_fixture(address: &str) -> tokio::net::TcpListener {
    // A concurrent CLI fork can hold the previous listener until exec.
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            match tokio::net::TcpListener::bind(address).await {
                Ok(listener) => return listener,
                Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                Err(error) => panic!("cannot bind operator fixture at {address}: {error}"),
            }
        }
    })
    .await
    .expect("previous operator fixture did not release its address")
}

use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    net::IpAddr,
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};
use tauminus_managed::{
    Fault, Record, Service, http,
    provider::{LaunchFailure, Observed, Provider},
};

const TOKEN: &str = "local-fixture-account-token-at-least-32-bytes";
static CLOCK: AtomicU64 = AtomicU64::new(0);
fn clock() -> u64 {
    CLOCK.load(Ordering::Relaxed)
}
fn public_key(fill: u8) -> String {
    let mut wire = b"\0\0\0\x0bssh-ed25519\0\0\0\x20".to_vec();
    wire.extend([fill; 32]);
    format!("ssh-ed25519 {}", STANDARD.encode(wire))
}
struct Machine {
    instance: String,
    checkout: String,
    expiry: u64,
    terminated: bool,
}
#[derive(Default)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "The fixture independently injects transport, observation and termination failures."
)]
struct FakeState {
    machines: HashMap<String, Machine>,
    creates: usize,
    terminations: Vec<String>,
    key: String,
    lose_reply: bool,
    refusal: Option<LaunchFailure>,
    hide_next: bool,
    unverified_checkout: Option<String>,
    pause_observation: bool,
    delayed_termination: bool,
}
#[derive(Clone, Default)]
struct Fake(Rc<RefCell<FakeState>>, &'static str);
#[allow(
    clippy::unused_async_trait_impl,
    reason = "The local provider fixture implements the asynchronous operator API."
)]
impl Provider for Fake {
    fn configuration(&self) -> &str {
        self.1
    }
    async fn create(&self, r: &Record) -> Result<String, LaunchFailure> {
        let mut s = self.0.borrow_mut();
        if let Some(failure) = s.refusal.take() {
            return Err(failure);
        }
        assert!(
            !s.machines.contains_key(&r.id),
            "a replay allocated a second VM"
        );
        s.creates += 1;
        let instance = format!("vm-{}", s.creates);
        s.machines.insert(
            r.id.clone(),
            Machine {
                instance: instance.clone(),
                checkout: r.checkout.clone(),
                expiry: r.expires,
                terminated: false,
            },
        );
        if std::mem::take(&mut s.lose_reply) {
            return Err(LaunchFailure::Uncertain);
        }
        Ok(instance)
    }
    async fn observe(&self, r: &Record) -> Result<Observed, Fault> {
        assert_eq!(r.configuration, "fixture-account/old-ami");
        if self.0.borrow().pause_observation {
            std::future::pending::<()>().await;
        }
        if self.0.borrow().unverified_checkout.as_ref() == Some(&r.checkout) {
            return Err(Fault::Unavailable);
        }
        if std::mem::take(&mut self.0.borrow_mut().hide_next) {
            return Ok(Observed::Absent);
        }
        let state = self.0.borrow();
        let Some(m) = state.machines.get(&r.id) else {
            return Ok(Observed::Absent);
        };
        if m.checkout != r.checkout || m.expiry != r.expires {
            return Err(Fault::Conflict);
        }
        Ok(if m.terminated {
            Observed::Terminated(m.instance.clone())
        } else {
            Observed::Active(m.instance.clone())
        })
    }
    async fn connection(&self, r: &Record, id: &str) -> Result<(IpAddr, String), Fault> {
        let s = self.0.borrow();
        let vm = s.machines.get(&r.id).ok_or(Fault::NotFound)?;
        if vm.instance != id || vm.checkout != r.checkout || vm.terminated {
            return Err(Fault::Conflict);
        }
        Ok(("192.0.2.10".parse().unwrap(), s.key.clone()))
    }
    async fn terminate(&self, r: &Record, id: &str) -> Result<(), Fault> {
        let mut s = self.0.borrow_mut();
        let delayed = s.delayed_termination;
        let vm = s.machines.get_mut(&r.id).ok_or(Fault::NotFound)?;
        if vm.instance != id || vm.checkout != r.checkout {
            return Err(Fault::Conflict);
        }
        vm.terminated = !delayed;
        s.terminations.push(id.to_string());
        Ok(())
    }
}
// Send malformed wire messages directly to the loopback HTTP receiver.
async fn raw_status(endpoint: &Endpoint, token: &str, body: &[u8]) -> u16 {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    let url = tauri::Url::parse(endpoint.as_str()).unwrap();
    let port = url.port().unwrap();
    let mut socket = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let headers = format!(
        "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        url.path(),
        body.len()
    );
    socket.write_all(headers.as_bytes()).await.unwrap();
    socket.write_all(body).await.unwrap();
    let mut first = String::new();
    BufReader::new(socket).read_line(&mut first).await.unwrap();
    first
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap()
}

async fn server(
    path: &Path,
    provider: &Fake,
    address: &str,
) -> (String, tokio::task::JoinHandle<std::io::Result<()>>) {
    server_with_token(path, provider, TOKEN, clock, address).await
}
async fn server_with_token(
    path: &Path,
    provider: &Fake,
    token: &'static str,
    time: fn() -> u64,
    address: &str,
) -> (String, tokio::task::JoinHandle<std::io::Result<()>>) {
    let listener = bind_fixture(address).await;
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let service = Service::open(path, "fixture-account", provider.clone()).unwrap();
    (
        endpoint,
        tokio::task::spawn_local(http::serve(listener, service, token, time)),
    )
}
async fn stop(server: tokio::task::JoinHandle<std::io::Result<()>>) {
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "One operator lifecycle follows the same durable lease through restarts, pinning and expiry."
)]
async fn managed_approval_restart_console_identity_and_expiry_reach_the_same_receiver() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let now = now().unwrap();
            CLOCK.store(now, Ordering::Relaxed);
            let tmp = tempfile::tempdir().unwrap();
            let db = tmp.path().join("operator");
            let original = tmp.path().join("sensitive-checkout-name");
            fs::create_dir(&original).unwrap();
            let other = tmp.path().join("other");
            fs::create_dir(&other).unwrap();
            let fake = Fake(Rc::default(),"fixture-account/old-ami");
            let (endpoint, first) = server(&db, &fake, "127.0.0.1:0").await;
            let mut desktop = Managed {
                dir: tmp.path().join("desktop"),
                endpoint: Some(endpoint.clone()),
                tokens: fixture_tokens(&[(&endpoint, TOKEN)]),
            };
            let ask = ManagedAsk {
                project_id: "project-original".to_string(),
                checkout: None,
                ttl_hours: 1,
            };
            let resolve = || std::future::ready(Ok(Checkout::fixture(original.clone())));
            let cancelled = approved_create(&desktop, &ask, resolve, async |question| {
                assert!(
                    question.contains(&endpoint)
                        && question.contains("runs your code")
                        && question.contains("1 hours")
                );
                Err(CommandError::new(ErrorCode::Cancelled, "Cancelled"))
            })
            .await;
            assert!(cancelled.is_err());
            assert_eq!(fake.0.borrow().creates, 0);
            let calls = Cell::new(0);
            assert!(
                approved_create(
                    &desktop,
                    &ask,
                    || {
                        let n = calls.replace(calls.get() + 1);
                        std::future::ready(Ok(Checkout::fixture(if n == 0 {
                            original.clone()
                        } else {
                            other.clone()
                        })))
                    },
                    async |_| Ok(())
                )
                .await
                .is_err()
            );
            assert_eq!(fake.0.borrow().creates, 0);
            let checks = Cell::new(0);
            let late_change = approved_create(&desktop, &ask, || {
                let check = checks.replace(checks.get() + 1);
                std::future::ready(Ok(Checkout::fixture(
                    if check < 2 { original.clone() } else { other.clone() }
                )))
            }, async |_| Ok(())).await.unwrap_err();
            assert!(late_change.message.contains("checkout changed"));
            assert_eq!(fake.0.borrow().creates, 0);
            let url=desktop.endpoint().unwrap();
            let bad = raw_status(&url, "wrong", &serde_json::to_vec(&Request::List).unwrap()).await;
            assert_eq!(bad, 401);
            let extra = serde_json::json!({"action":"create","checkoutId":"ab".repeat(32),"ttlHours":1,"approvalId":"cd".repeat(16),"approvedAt":now,"credentials":"synthetic"});
            assert_eq!(raw_status(&url, TOKEN, &serde_json::to_vec(&extra).unwrap()).await, 400);
            assert_eq!(fake.0.borrow().creates,0);
            fake.0.borrow_mut().lose_reply = true;
            assert!(
                approved_create(&desktop, &ask, resolve, async |_| Ok(()))
                    .await
                    .is_err()
            );
            assert_eq!(fake.0.borrow().creates, 1);
            stop(first).await;
            assert!(matches!(Service::open(&db,"another-account",fake.clone()), Err(Fault::Conflict)));
            let (endpoint, second) = server(&db, &fake, endpoint.trim_start_matches("http://")).await;
            desktop.endpoint = Some(endpoint);
            let lease = approved_create(&desktop, &ask, resolve, async |_| Ok(()))
                .await
                .unwrap();
            assert!(valid_id(&lease.checkout_id, 32));
            assert_eq!(fake.0.borrow().creates, 1);
            assert_eq!(
                fake.0.borrow().machines[&lease.lease_id].checkout,
                lease.checkout_id
            );
            assert_eq!(u64::from(lease.expires_at), now + 3600);
            let other_ask = ManagedAsk {
                project_id: "project-sibling".into(),
                checkout: None,
                ttl_hours: 2,
            };
            let sibling = approved_create(
                &desktop,
                &other_ask,
                || std::future::ready(Ok(Checkout::fixture(other.clone()))),
                async |_| Ok(()),
            )
            .await
            .unwrap();
            assert_ne!(sibling.checkout_id, lease.checkout_id);
            assert_eq!(fake.0.borrow().creates, 2);
            assert!(
                desktop
                    .call(&Request::Remove {
                        lease_id: lease.lease_id.clone(),
                        checkout_id: sibling.checkout_id.clone()
                    })
                    .await
                    .is_err()
            );
            assert_eq!(fake.0.borrow().terminations.len(), 0);
            assert!(
                connection(&desktop, &desktop.endpoint().unwrap(), &lease.lease_id, &lease.checkout_id)
                    .await
                    .is_err()
            );
            let key = public_key(7);
            fake.0.borrow_mut().key = key.clone();
            let pinned = connection(&desktop, &desktop.endpoint().unwrap(), &lease.lease_id, &lease.checkout_id)
                .await
                .unwrap();
            assert_eq!(pinned.host_key, key);
            let config = fs::read_to_string(&pinned.config_path).unwrap();
            assert!(config.contains("StrictHostKeyChecking yes") && config.contains("192.0.2.10"));
            let known = Path::new(&pinned.config_path)
                .parent()
                .unwrap()
                .join("known_hosts");
            assert!(fs::read_to_string(&known).unwrap().contains(&key));
            fake.0.borrow_mut().key = public_key(8);
            assert!(
                connection(&desktop, &desktop.endpoint().unwrap(), &lease.lease_id, &lease.checkout_id)
                    .await
                    .is_err()
            );
            assert!(fs::read_to_string(&known).unwrap().contains(&key));
            stop(second).await;
            CLOCK.store(now+5400,Ordering::Relaxed);
            let replaced=Fake(Rc::clone(&fake.0),"fixture-account/new-ami");
            let mut service=Service::open(&db,"fixture-account",replaced).unwrap();
            fake.0.borrow_mut().delayed_termination=true;
            service.reap(clock()).await.unwrap();
            fake.0.borrow_mut().hide_next=true;
            service.reap(clock()+1).await.unwrap();
            let Reply::Inventory{leases}=service.handle(Request::List,clock()).await.unwrap() else {panic!("inventory")};
            assert_eq!(leases.len(),2);
            fake.0.borrow_mut().delayed_termination=false;
            service.reap(clock()+2).await.unwrap();
            service.reap(clock()+3).await.unwrap();
            assert_eq!(fake.0.borrow().terminations,["vm-1","vm-1"]);
            let Reply::Inventory { leases } = service.handle(Request::List, clock()).await.unwrap()
            else {
                panic!("inventory")
            };
            assert_eq!(leases.len(), 1);
            assert_eq!(leases[0].lease_id, sibling.lease_id);
            assert!(!fake.0.borrow().machines[&sibling.lease_id].terminated);
        })
        .await;
}

#[tokio::test]
async fn definitive_refusals_free_capacity_but_an_uncertain_dispatch_survives_retry() {
    let temp = tempfile::tempdir().unwrap();
    let fake = Fake(Rc::default(), "fixture-account/old-ami");
    let mut service = Service::open(temp.path(), "fixture-account", fake.clone()).unwrap();
    let now = 1_800_000_000;
    let ask = |n: u128| Request::Create {
        operator_id: None,
        checkout_id: format!("{n:064x}"),
        ttl_hours: 1,
        approval_id: format!("{n:032x}"),
        approved_at: now,
    };
    for n in 1..=4 {
        fake.0.borrow_mut().refusal = Some(LaunchFailure::Rejected);
        assert!(service.handle(ask(n), now).await.is_err());
    }
    fake.0.borrow_mut().refusal = Some(LaunchFailure::Uncertain);
    assert!(service.handle(ask(5), now).await.is_err());
    drop(service);
    let mut service = Service::open(temp.path(), "fixture-account", fake.clone()).unwrap();
    fake.0.borrow_mut().refusal = Some(LaunchFailure::Rejected);
    assert!(service.handle(ask(5), now).await.is_err());
    for n in 6..=8 {
        assert!(matches!(
            service.handle(ask(n), now).await.unwrap(),
            Reply::Lease { .. }
        ));
    }
    assert_eq!(service.handle(ask(9), now).await, Err(Fault::Conflict));
    let Reply::Inventory { leases } = service.handle(Request::List, now).await.unwrap() else {
        panic!("inventory")
    };
    assert_eq!(leases.len(), 4);
    assert_eq!(
        leases
            .iter()
            .filter(|l| l.status == WireStatus::Pending)
            .count(),
        1
    );
    let external = leases
        .iter()
        .find(|l| l.checkout_id == format!("{:064x}", 6))
        .unwrap();
    fake.0
        .borrow_mut()
        .machines
        .get_mut(&external.lease_id)
        .unwrap()
        .terminated = true;
    assert_eq!(service.handle(ask(6), now).await, Err(Fault::Conflict));
    let another = leases
        .iter()
        .find(|l| l.checkout_id == format!("{:064x}", 7))
        .unwrap();
    fake.0
        .borrow_mut()
        .machines
        .get_mut(&another.lease_id)
        .unwrap()
        .terminated = true;
    let Reply::Inventory { leases } = service.handle(Request::List, now).await.unwrap() else {
        panic!("inventory")
    };
    assert_eq!(leases.len(), 2);
    assert_eq!(fake.0.borrow().creates, 3);
}

#[tokio::test]
async fn desktop_recovers_after_its_successful_http_reply_is_lost() {
    use tokio::{
        io::AsyncReadExt as _,
        net::{TcpListener, TcpStream},
    };
    tokio::task::LocalSet::new().run_until(async {
        let temp = tempfile::tempdir().unwrap();
        let checkout = temp.path().join("checkout");
        fs::create_dir(&checkout).unwrap();
        let db = temp.path().join("operator");
        let fake = Fake(Rc::default(), "fixture-account/old-ami");
        let bind = || TcpListener::bind("127.0.0.1:0");
        let upstream = bind().await.unwrap();
        let backend = upstream.local_addr().unwrap();
        let service = Service::open(&db, "fixture-account", fake.clone()).unwrap();
        let first = tokio::task::spawn_local(http::serve(upstream, service, TOKEN, http::unix_seconds));
        let relay = bind().await.unwrap();
        let endpoint = format!("http://{}", relay.local_addr().unwrap());
        let desktop = Managed { dir: temp.path().join("desktop"), tokens: fixture_tokens(&[(&endpoint, TOKEN)]), endpoint: Some(endpoint) };
        let ask = ManagedAsk { project_id: "project".into(), checkout: None, ttl_hours: 1 };
        let resolve = || std::future::ready(Ok(Checkout::fixture(checkout.clone())));

        // Forward the desktop request. Read the operator's full response, then close the
        // downstream socket before it receives a status line or any of the response body.
        let drop_reply = tokio::task::spawn_local(async move {
            let (mut identity, _) = relay.accept().await.unwrap();
            let mut service = TcpStream::connect(backend).await.unwrap();
            tokio::io::copy_bidirectional(&mut identity,&mut service).await.unwrap();
            let (mut client, _) = relay.accept().await.unwrap();
            let upstream = TcpStream::connect(backend).await.unwrap();
            let (mut input, mut output) = upstream.into_split();
            let (mut downstream_input, _) = client.split();
            let mut response = Vec::new();
            tokio::select! {
                sent = tokio::io::copy(&mut downstream_input, &mut output) => panic!("downstream closed before first response: {sent:?}"),
                read = input.read_to_end(&mut response) => { read.unwrap(); }
            }
            drop(client);
            let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
            assert!(response.starts_with(b"HTTP/1.1 200"));
            let Reply::Lease { lease } = serde_json::from_slice(&response[split+4..]).unwrap() else { panic!("lease") };
            (relay, lease)
        });
        assert!(approved_create(&desktop, &ask, resolve, async |_| Ok(())).await.is_err());
        let (relay, committed) = drop_reply.await.unwrap();
        assert_eq!(fake.0.borrow().creates, 1);
        stop(first).await;

        // A missing provider observation must not cause redispatch after the restart.
        let upstream = bind().await.unwrap();
        let backend = upstream.local_addr().unwrap();
        let service = Service::open(&db, "fixture-account", fake.clone()).unwrap();
        let second = tokio::task::spawn_local(http::serve(upstream, service, TOKEN, http::unix_seconds));
        let pass_replies = tokio::task::spawn_local(async move {
            for _ in 0..3 {
                let (mut client, _) = relay.accept().await.unwrap();
                let mut upstream = TcpStream::connect(backend).await.unwrap();
                tokio::io::copy_bidirectional(&mut client, &mut upstream).await.unwrap();
            }
        });
        fake.0.borrow_mut().hide_next = true;
        // Reconciliation first sees the committed lease as pending. The
        // following create rechecks the original instance before replying.
        let recovered = approved_create(&desktop, &ask, resolve, async |_| Ok(())).await.unwrap();
        assert_eq!(recovered.lease_id, committed.lease_id);
        assert_eq!(recovered.checkout_id, committed.checkout_id);
        assert_eq!(u64::from(recovered.expires_at), committed.expires_at);
        assert_eq!(fake.0.borrow().creates, 1);
        pass_replies.await.unwrap();
        stop(second).await;
    }).await;
}

#[tokio::test]
async fn failed_initial_observations_free_capacity_and_unverified_siblings_allow_exact_cleanup() {
    let temp = tempfile::tempdir().unwrap();
    let fake = Fake(Rc::default(), "fixture-account/old-ami");
    let mut service = Service::open(temp.path(), "fixture-account", fake.clone()).unwrap();
    let now = 1_800_000_000;
    let ask = |n: u128| Request::Create {
        operator_id: None,
        checkout_id: format!("{n:064x}"),
        ttl_hours: 1,
        approval_id: format!("{n:032x}"),
        approved_at: now,
    };
    for n in 1..=4 {
        fake.0.borrow_mut().unverified_checkout = Some(format!("{n:064x}"));
        assert_eq!(service.handle(ask(n), now).await, Err(Fault::Unavailable));
    }
    assert_eq!(fake.0.borrow().creates, 0);
    drop(service);
    let mut service = Service::open(temp.path(), "fixture-account", fake.clone()).unwrap();
    let Reply::Lease { lease: healthy } = service.handle(ask(5), now).await.unwrap() else {
        panic!("first lease")
    };
    let Reply::Lease { lease: unknown } = service.handle(ask(6), now).await.unwrap() else {
        panic!("second lease")
    };
    fake.0.borrow_mut().unverified_checkout = Some(unknown.checkout_id.clone());
    assert_eq!(service.handle(ask(6), now).await, Err(Fault::Unavailable));
    fake.0.borrow_mut().unverified_checkout = None;
    for terminated in [false, true] {
        {
            let mut state = fake.0.borrow_mut();
            let vm = state.machines.get_mut(&unknown.lease_id).unwrap();
            vm.instance = "wrong-vm".into();
            vm.terminated = terminated;
        }
        let Reply::Inventory { leases } = service.handle(Request::List, now).await.unwrap() else {
            panic!("inventory")
        };
        assert!(
            leases
                .iter()
                .any(|l| l.lease_id == unknown.lease_id && l.status == WireStatus::Unverified)
        );
        assert!(leases.contains(&healthy));
        assert_eq!(
            service
                .handle(
                    Request::Remove {
                        lease_id: unknown.lease_id.clone(),
                        checkout_id: unknown.checkout_id.clone()
                    },
                    now
                )
                .await,
            Err(Fault::Conflict)
        );
        assert_eq!(fake.0.borrow().terminations.len(), 0);
    }
    fake.0
        .borrow_mut()
        .machines
        .get_mut(&unknown.lease_id)
        .unwrap()
        .terminated = false;
    let Reply::Inventory { leases } = service.handle(Request::List, now).await.unwrap() else {
        panic!("inventory")
    };
    assert_eq!(leases.len(), 2);
    assert!(leases.contains(&healthy));
    assert!(
        leases
            .iter()
            .any(|l| l.lease_id == unknown.lease_id && l.status == WireStatus::Unverified)
    );
    assert_eq!(
        service
            .handle(
                Request::Remove {
                    lease_id: healthy.lease_id,
                    checkout_id: healthy.checkout_id
                },
                now
            )
            .await
            .unwrap(),
        Reply::Removed
    );
    assert_eq!(fake.0.borrow().terminations, ["vm-1"]);
    let Reply::Inventory { leases } = service.handle(Request::List, now).await.unwrap() else {
        panic!("inventory")
    };
    assert_eq!(leases.len(), 1);
    assert_eq!(leases[0].lease_id, unknown.lease_id);
    assert_eq!(leases[0].status, WireStatus::Unverified);
    assert!(!fake.0.borrow().machines[&unknown.lease_id].terminated);
}

#[tokio::test]
async fn interrupted_first_observation_releases_only_undispatched_capacity_on_restart() {
    let temp = tempfile::tempdir().unwrap();
    let fake = Fake(Rc::default(), "fixture-account/old-ami");
    let mut service = Service::open(temp.path(), "fixture-account", fake.clone()).unwrap();
    let now = 1_800_000_000;
    let ask = |n: u128| Request::Create {
        operator_id: None,
        checkout_id: format!("{n:064x}"),
        ttl_hours: 1,
        approval_id: format!("{n:032x}"),
        approved_at: now,
    };
    fake.0.borrow_mut().refusal = Some(LaunchFailure::Uncertain);
    assert_eq!(service.handle(ask(1), now).await, Err(Fault::Unavailable));
    fake.0.borrow_mut().unverified_checkout = Some(format!("{:064x}", 1));
    assert_eq!(service.handle(ask(1), now).await, Err(Fault::Unavailable));
    for n in [2, 3] {
        assert!(matches!(
            service.handle(ask(n), now).await.unwrap(),
            Reply::Lease { .. }
        ));
    }
    fake.0.borrow_mut().pause_observation = true;
    tokio::select! {
        biased;
        result = service.handle(ask(4), now) => panic!("lookup should remain pending: {result:?}"),
        () = std::future::ready(()) => {}
    }
    fake.0.borrow_mut().pause_observation = false;
    assert_eq!(service.handle(ask(5), now).await, Err(Fault::Conflict));
    drop(service);
    let mut service = Service::open(temp.path(), "fixture-account", fake.clone()).unwrap();
    assert!(matches!(
        service.handle(ask(5), now).await.unwrap(),
        Reply::Lease { .. }
    ));
    assert_eq!(service.handle(ask(6), now).await, Err(Fault::Conflict));
    let Reply::Inventory { leases } = service.handle(Request::List, now).await.unwrap() else {
        panic!("inventory")
    };
    assert_eq!(leases.len(), 4);
    assert!(
        leases
            .iter()
            .any(|l| l.checkout_id == format!("{:064x}", 1) && l.status == WireStatus::Unverified)
    );
    assert!(
        leases
            .iter()
            .all(|l| l.checkout_id != format!("{:064x}", 4))
    );
    assert_eq!(fake.0.borrow().creates, 3);
}

fn fixture_tokens(endpoints: &[(&str, &str)]) -> HashMap<String, String> {
    endpoints
        .iter()
        .map(|(base, token)| {
            let url = Managed::parse_endpoint(base).unwrap();
            (Managed::credential_name(&url), (*token).to_owned())
        })
        .collect()
}

fn desktop_app(managed: Managed) -> tauri::App<tauri::test::MockRuntime> {
    tauri::test::mock_builder()
        .manage(managed)
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap()
}

#[test]
fn native_settings_distinguish_unset_invalid_and_persisted_selections() {
    use tauri::Manager as _;
    let tmp = tempfile::tempdir().unwrap();
    let app = |fallback: Option<&str>| {
        desktop_app(Managed {
            dir: tmp.path().to_owned(),
            endpoint: fallback.map(str::to_owned),
            tokens: HashMap::new(),
        })
    };
    let absent = app(None);
    let no_endpoint = managed_machine_settings(absent.state()).unwrap();
    assert!(no_endpoint.endpoint.is_none());
    let fallback = "https://fallback.example.test/api";
    let invalid = "http://outside.example.test";
    let invalid_app = app(Some(invalid));
    assert!(managed_machine_settings(invalid_app.state()).is_err());
    let with_fallback = app(Some(fallback));
    assert_eq!(
        managed_machine_settings(with_fallback.state())
            .unwrap()
            .endpoint
            .as_deref(),
        Some(fallback)
    );
    let path = tmp.path().join("endpoint.json");
    fs::write(&path, serde_json::to_vec(invalid).unwrap()).unwrap();
    assert!(managed_machine_settings(with_fallback.state()).is_err());
    fs::write(&path, b"truncated").unwrap();
    assert!(managed_machine_settings(with_fallback.state()).is_err());
    let saved = "https://self-hosted.example.test/base";
    managed_machine_set_endpoint(with_fallback.state(), Some(saved.to_owned())).unwrap();
    assert!(managed_machine_set_endpoint(with_fallback.state(), Some(invalid.to_owned())).is_err());
    assert_eq!(
        managed_machine_settings(app(Some(invalid)).state())
            .unwrap()
            .endpoint
            .as_deref(),
        Some(saved)
    );
    managed_machine_set_endpoint(with_fallback.state(), None).unwrap();
    assert!(
        managed_machine_settings(app(Some(fallback)).state())
            .unwrap()
            .endpoint
            .is_none()
    );
}

/// Serves `provider` on a loopback port with the real clock.
async fn listen(
    path: &Path,
    provider: &Fake,
    token: &'static str,
) -> (String, tokio::task::JoinHandle<std::io::Result<()>>) {
    server_with_token(path, provider, token, http::unix_seconds, "127.0.0.1:0").await
}

async fn previous_count(app: &tauri::App<tauri::test::MockRuntime>) -> u32 {
    use tauri::Manager as _;
    managed_machine_previous_leases(app.state())
        .await
        .unwrap()
        .count
}

/// Approves a launch from `source`; the prompt must name `endpoint`.
async fn approve_at(
    managed: &Managed,
    ask: &ManagedAsk,
    source: &Path,
    endpoint: &str,
) -> Result<ManagedLease, CommandError> {
    approved_create(
        managed,
        ask,
        || std::future::ready(Ok(Checkout::fixture(source))),
        async |prompt| {
            assert!(prompt.contains(endpoint));
            Ok(())
        },
    )
    .await
}

/// Approves a launch at `from` while the prompt switches the selection to `to`.
async fn approve_while_switching(
    app: &tauri::App<tauri::test::MockRuntime>,
    ask: &ManagedAsk,
    source: &Path,
    from: &str,
    to: &str,
) -> ManagedLease {
    use tauri::Manager as _;
    approved_create(
        &app.state::<Managed>(),
        ask,
        || std::future::ready(Ok(Checkout::fixture(source))),
        async |prompt| {
            assert!(prompt.contains(from));
            managed_machine_set_endpoint(app.state(), Some(to.to_owned()))?;
            Ok(())
        },
    )
    .await
    .unwrap()
}

/// After a restart the saved selection is `b`, the lease at A counts as
/// history, and `wrong_token` cannot read that history completely.
async fn assert_restart_selects(
    app: &tauri::App<tauri::test::MockRuntime>,
    b: &str,
    wrong_token: Managed,
) {
    use tauri::Manager as _;
    assert_eq!(
        managed_machine_settings(app.state())
            .unwrap()
            .endpoint
            .as_deref(),
        Some(b)
    );
    assert!(
        managed_machine_list(app.state(), b.to_owned())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(previous_count(app).await, 1);
    let wrong_token = desktop_app(wrong_token);
    assert!(
        managed_machine_previous_leases(wrong_token.state())
            .await
            .unwrap()
            .incomplete
    );
}

/// Each endpoint lists and connects only the lease it received, with its own credential.
async fn assert_endpoints_stay_separate(
    app: &tauri::App<tauri::test::MockRuntime>,
    (a, lease_a): (&str, &ManagedLease),
    (b, lease_b): (&str, &ManagedLease),
    receiver_a: &Fake,
) {
    use tauri::Manager as _;
    let list_b = managed_machine_list(app.state(), b.to_owned())
        .await
        .unwrap();
    assert_eq!(list_b.len(), 1);
    assert_eq!(list_b[0].lease_id, lease_b.lease_id);
    managed_machine_set_endpoint(app.state(), Some(a.to_owned())).unwrap();
    let list_a = managed_machine_list(app.state(), a.to_owned())
        .await
        .unwrap();
    assert_eq!(list_a.len(), 1);
    assert_eq!(list_a[0].lease_id, lease_a.lease_id);
    assert!(
        managed_machine_list(app.state(), b.to_owned())
            .await
            .is_err()
    );
    assert!(
        managed_machine_ssh(
            app.state(),
            b.to_owned(),
            lease_b.lease_id.clone(),
            lease_b.checkout_id.clone()
        )
        .await
        .is_err()
    );
    receiver_a.0.borrow_mut().key = public_key(42);
    let ssh_a = managed_machine_ssh(
        app.state(),
        a.to_owned(),
        lease_a.lease_id.clone(),
        lease_a.checkout_id.clone(),
    )
    .await
    .unwrap();
    assert_eq!(ssh_a.host_key, public_key(42));
}

/// Upgrades a claim written before its canonical endpoint was retained.
fn forget_claim_endpoint(ledger: &Path, lease_id: &str) {
    let mut rows: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(ledger).unwrap()).unwrap();
    for row in &mut rows {
        if row["lease"] == lease_id {
            row.as_object_mut().unwrap().remove("endpoint");
        }
    }
    fs::write(ledger, serde_json::to_vec(&rows).unwrap()).unwrap();
}

#[tokio::test]
async fn endpoint_switch_persists_and_keeps_approval_and_credentials_at_their_receivers() {
    use tauri::Manager as _;
    const OTHER_TOKEN: &str = "fixture-second-account-key-of-sufficient-length";
    tokio::task::LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().unwrap();
            let receiver_a = Fake(Rc::default(), "fixture-account/old-ami");
            let receiver_b = Fake(Rc::default(), "fixture-account/old-ami");
            let (a, first) = listen(&tmp.path().join("a"), &receiver_a, TOKEN).await;
            let (b, second) = listen(&tmp.path().join("b"), &receiver_b, OTHER_TOKEN).await;
            let app = || {
                desktop_app(Managed {
                    dir: tmp.path().join("desktop"),
                    endpoint: None,
                    tokens: fixture_tokens(&[(&a, TOKEN), (&b, OTHER_TOKEN)]),
                })
            };
            let before_restart = app();
            managed_machine_set_endpoint(before_restart.state(), Some(a.clone())).unwrap();
            let ask = ManagedAsk {
                project_id: "project".into(),
                checkout: None,
                ttl_hours: 1,
            };
            let source_a = tmp.path().join("checkout-a");
            let source_b = tmp.path().join("checkout-b");
            fs::create_dir(&source_a).unwrap();
            fs::create_dir(&source_b).unwrap();
            let lease_a = approve_while_switching(&before_restart, &ask, &source_a, &a, &b).await;
            assert_eq!(receiver_a.0.borrow().creates, 1);
            assert_eq!(receiver_b.0.borrow().creates, 0);
            drop(before_restart);
            let after_restart = app();
            assert_restart_selects(
                &after_restart,
                &b,
                Managed {
                    dir: tmp.path().join("desktop"),
                    endpoint: None,
                    tokens: fixture_tokens(&[(&a, OTHER_TOKEN), (&b, OTHER_TOKEN)]),
                },
            )
            .await;
            assert_eq!(receiver_b.0.borrow().creates, 0);
            managed_machine_set_endpoint(after_restart.state(), None).unwrap();
            assert_eq!(previous_count(&after_restart).await, 1);
            managed_machine_set_endpoint(after_restart.state(), Some(b.clone())).unwrap();
            let selected = after_restart.state::<Managed>().inner();
            let try_same_checkout = || approve_at(selected, &ask, &source_a, &b);
            assert!(try_same_checkout().await.is_err());
            assert_eq!(receiver_b.0.borrow().creates, 0);
            let lease_b = approve_at(selected, &ask, &source_b, &b).await.unwrap();
            assert_ne!(lease_a.checkout_id, lease_b.checkout_id);
            assert_eq!(receiver_b.0.borrow().creates, 1);
            assert_endpoints_stay_separate(
                &after_restart,
                (&a, &lease_a),
                (&b, &lease_b),
                &receiver_a,
            )
            .await;
            forget_claim_endpoint(&selected.dir.join("admission.json"), &lease_a.lease_id);
            receiver_a.0.borrow_mut().delayed_termination = true;
            approved_remove(
                selected,
                &selected.displayed_endpoint(&a).unwrap(),
                lease_a.lease_id.clone(),
                lease_a.checkout_id.clone(),
                async |prompt| {
                    assert!(prompt.contains(&a));
                    managed_machine_set_endpoint(after_restart.state(), Some(b.clone()))?;
                    Ok(())
                },
            )
            .await
            .unwrap();
            assert_eq!(receiver_a.0.borrow().terminations, ["vm-1"]);
            assert_eq!(receiver_b.0.borrow().terminations, Vec::<String>::new());
            assert_eq!(previous_count(&after_restart).await, 1);
            assert!(try_same_checkout().await.is_err());
            assert_eq!(receiver_b.0.borrow().creates, 1);
            receiver_a
                .0
                .borrow_mut()
                .machines
                .get_mut(&lease_a.lease_id)
                .unwrap()
                .terminated = true;
            let replacement = try_same_checkout().await.unwrap();
            assert_eq!(replacement.checkout_id, lease_a.checkout_id);
            assert_ne!(replacement.lease_id, lease_a.lease_id);
            assert_eq!(receiver_a.0.borrow().creates, 1);
            assert_eq!(receiver_b.0.borrow().creates, 2);
            assert_eq!(previous_count(&after_restart).await, 0);
            stop(first).await;
            stop(second).await;
        })
        .await;
}

#[tokio::test]
async fn replacement_ledger_at_the_approved_address_cannot_receive_a_paid_launch() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().unwrap();
            let original = Fake(Rc::default(), "fixture-account/old-ami");
            let replacement = Fake(Rc::default(), "fixture-account/old-ami");
            let (address, first) = server_with_token(
                &tmp.path().join("original"),
                &original,
                TOKEN,
                http::unix_seconds,
                "127.0.0.1:0",
            )
            .await;
            let managed = Managed {
                dir: tmp.path().join("desktop"),
                endpoint: Some(address.clone()),
                tokens: fixture_tokens(&[(&address, TOKEN)]),
            };
            let folder = tmp.path().join("checkout");
            fs::create_dir(&folder).unwrap();
            let ask = ManagedAsk {
                project_id: "project".into(),
                checkout: None,
                ttl_hours: 1,
            };
            let replacement_server = RefCell::new(None);
            let result = approved_create(
                &managed,
                &ask,
                || std::future::ready(Ok(Checkout::fixture(folder.clone()))),
                async |prompt| {
                    assert!(prompt.contains(&address));
                    stop(first).await;
                    let (_, next) = server_with_token(
                        &tmp.path().join("replacement"),
                        &replacement,
                        TOKEN,
                        http::unix_seconds,
                        address.trim_start_matches("http://"),
                    )
                    .await;
                    replacement_server.replace(Some(next));
                    Ok(())
                },
            )
            .await;
            assert!(result.is_err());
            assert_eq!(original.0.borrow().creates, 0);
            assert_eq!(replacement.0.borrow().creates, 0);
            stop(replacement_server.into_inner().unwrap()).await;
        })
        .await;
}

// Invoke the three startup commands through the real command dispatcher.
// The blocking mock webview runs separately from the two loopback servers.
async fn scan(
    managed: Managed,
) -> (
    String,
    serde_json::Value,
    Result<serde_json::Value, serde_json::Value>,
) {
    use serde_json::json;
    tokio::task::spawn_blocking(move || {
        use crate::ipc_tests::call;
        let app = tauri::test::mock_builder()
            .manage(managed)
            .invoke_handler(crate::bounded_invoke_handler(crate::invoke_handler()))
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let settings = call(&app, "managed_machine_settings", json!({})).unwrap();
        let selected = settings["endpoint"].as_str().unwrap().to_owned();
        let current = call(&app, "managed_machine_list", json!({"endpoint": selected})).unwrap();
        let previous = call(&app, "managed_machine_previous_leases", json!({}));
        (selected, current, previous)
    })
    .await
    .unwrap()
}

/// Startup at B counts the lease at A once, whatever the local admission
/// ledger holds.
async fn assert_admission_rows_do_not_change_the_count(
    restart: impl Fn() -> Managed,
    file: &Path,
    tracked: &[u8],
    b: &str,
) {
    use serde_json::json;
    for admission in [None, Some(b"[]".as_slice()), Some(tracked)] {
        if let Some(bytes) = admission {
            fs::write(file, bytes).unwrap();
        }
        let (selected, current, previous) = scan(restart()).await;
        assert_eq!(selected, b);
        assert_eq!(current, json!([]));
        assert_eq!(
            previous.unwrap(),
            json!({"count":1,"incomplete":false,"selectedCount":0,"selectedIncomplete":false}),
            "startup missed or double-counted the lease at A"
        );
    }
}

/// A slow historical operator does not hold the paid admission locks while
/// startup waits on HTTP.
async fn assert_slow_origin_holds_no_locks(
    root: &Path,
    mut desktop: Managed,
    origins: &Path,
    (known, c_id): (&serde_json::Value, &str),
    token: &str,
) {
    use serde_json::json;
    let slow = bind_fixture("127.0.0.1:0").await;
    let slow_url = format!("http://{}", slow.local_addr().unwrap());
    fs::write(
        origins,
        json!([known, {"endpoint":slow_url,"operatorId":c_id}]).to_string(),
    )
    .unwrap();
    desktop.tokens.insert(
        Managed::credential_name(&Managed::parse_endpoint(&slow_url).unwrap()),
        token.into(),
    );
    let slow_receiver = async {
        let (socket, _) = slow.accept().await.unwrap();
        let locks = crate::cloud::quota::Directories::new(root)
            .lock()
            .expect("startup held paid admission locks during HTTP");
        drop(locks);
        drop(socket);
    };
    let ((_, _, previous), ()) = tokio::join!(scan(desktop), slow_receiver);
    assert_eq!(
        previous.unwrap(),
        json!({"count":1,"incomplete":true,"selectedCount":0,"selectedIncomplete":false})
    );
}

/// Launches one lease from `source` at `a`, and returns it with the operator
/// IDs of `a` and `c`.
async fn lease_at(
    app: &tauri::App<tauri::test::MockRuntime>,
    source: &Path,
    a: &str,
    c: &str,
) -> (ManagedLease, String, String) {
    use tauri::Manager as _;
    managed_machine_set_endpoint(app.state(), Some(a.to_owned())).unwrap();
    let owner = app.state::<Managed>();
    let ask = ManagedAsk {
        project_id: "project".into(),
        checkout: None,
        ttl_hours: 1,
    };
    fs::create_dir(source).unwrap();
    let lease = approved_create(
        &owner,
        &ask,
        || std::future::ready(Ok(Checkout::fixture(source))),
        async |_| Ok(()),
    )
    .await
    .unwrap();
    let id = owner
        .operator_id(&Managed::parse_endpoint(a).unwrap())
        .await
        .unwrap();
    let c_id = owner
        .operator_id(&Managed::parse_endpoint(c).unwrap())
        .await
        .unwrap();
    (lease, id, c_id)
}

/// An unreachable historical operator marks history incomplete in either order.
async fn assert_unavailable_origin_is_incomplete(
    restart: impl Fn() -> Managed,
    origins: &Path,
    [known, unavailable]: [&serde_json::Value; 2],
    b: &str,
) {
    use serde_json::json;
    for mixed in [json!([known, unavailable]), json!([unavailable, known])] {
        fs::write(origins, mixed.to_string()).unwrap();
        let (selected, current, previous) = scan(restart()).await;
        assert_eq!(selected, b);
        assert_eq!(current, json!([]));
        assert_eq!(
            previous.unwrap(),
            json!({"count":1,"incomplete":true,"selectedCount":0,"selectedIncomplete":false})
        );
    }
}

/// Startup at B must not fence a separately approved old-client create at A.
async fn assert_old_client_create_is_not_fenced(managed: &Managed, a: &str) {
    let legacy = Request::Create {
        operator_id: None,
        checkout_id: "ce".repeat(32),
        ttl_hours: 1,
        approval_id: "fd".repeat(16),
        approved_at: http::unix_seconds(),
    };
    assert!(matches!(
        managed
            .call_at(&Managed::parse_endpoint(a).unwrap(), &legacy)
            .await
            .unwrap(),
        Reply::Lease { .. }
    ));
}

#[tokio::test]
async fn startup_reports_legacy_inventory_without_admission_and_counts_overlapping_leases_once() {
    use serde_json::json;
    use tauri::Manager as _;

    const TOKEN_B: &str = "fixture-second-account-key-of-sufficient-length";
    tokio::task::LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().unwrap();
            let first = Fake(Rc::default(), "fixture-account/old-ami");
            let second = Fake(Rc::default(), "fixture-account/old-ami");
            let (a, server_a) = listen(&tmp.path().join("a"), &first, TOKEN).await;
            let (b, server_b) = listen(&tmp.path().join("b"), &second, TOKEN_B).await;
            let offline = Fake(Rc::default(), "fixture-account/old-ami");
            let (c, server_c) = listen(&tmp.path().join("c"), &offline, TOKEN_B).await;
            let dir = tmp.path().join("desktop");
            let restart = || Managed {
                dir: dir.clone(),
                endpoint: None,
                tokens: fixture_tokens(&[(&a, TOKEN), (&b, TOKEN_B), (&c, TOKEN_B)]),
            };
            let initial = desktop_app(restart());
            let (lease, id, c_id) = lease_at(&initial, &tmp.path().join("checkout"), &a, &c).await;
            stop(server_c).await;
            let origins = serde_json::json!([{"endpoint":a,"operatorId":id}]);
            fs::write(dir.join("legacy-operators.json"), origins.to_string()).unwrap();
            managed_machine_set_endpoint(initial.state(), Some(b.clone())).unwrap();
            drop(initial);
            let file = dir.join("admission.json");
            let tracked = fs::read(&file).unwrap();
            fs::remove_file(dir.join("quota-tracked")).unwrap();
            fs::remove_file(&file).unwrap();
            assert_admission_rows_do_not_change_the_count(restart, &file, &tracked, &b).await;
            fs::remove_file(&file).unwrap();
            let unavailable = json!({"endpoint":c,"operatorId":c_id});
            assert_unavailable_origin_is_incomplete(
                restart,
                &dir.join("legacy-operators.json"),
                [&origins[0], &unavailable],
                &b,
            )
            .await;
            fs::write(dir.join("legacy-operators.json"), origins.to_string()).unwrap();
            assert_slow_origin_holds_no_locks(
                tmp.path(),
                restart(),
                &dir.join("legacy-operators.json"),
                (&origins[0], &c_id),
                TOKEN_B,
            )
            .await;
            fs::write(dir.join("legacy-operators.json"), origins.to_string()).unwrap();
            fs::write(&file, &tracked).unwrap();
            let app = desktop_app(restart());
            managed_machine_set_endpoint(app.state(), Some(a.clone())).unwrap();
            let (_, current, previous) = scan(restart()).await;
            assert_eq!(current.as_array().unwrap().len(), 1);
            assert_eq!(current[0]["leaseId"], lease.lease_id);
            assert_eq!(
                previous.unwrap(),
                json!({"count":0,"incomplete":false,"selectedCount":1,"selectedIncomplete":false})
            );
            managed_machine_set_endpoint(app.state(), Some(b.clone())).unwrap();
            fs::remove_file(&file).unwrap();
            let mut wrong_credential = restart();
            wrong_credential.tokens = fixture_tokens(&[(&a, TOKEN_B), (&b, TOKEN_B)]);
            let (_, current, previous) = scan(wrong_credential).await;
            assert_eq!(current, json!([]));
            assert_eq!(
                previous.unwrap(),
                json!({"count":0,"incomplete":true,"selectedCount":0,"selectedIncomplete":false})
            );
            assert_old_client_create_is_not_fenced(&restart(), &a).await;
            stop(server_a).await;
            let (_, current, previous) = scan(restart()).await;
            assert_eq!(current, json!([]));
            assert_eq!(
                previous.unwrap(),
                json!({"count":0,"incomplete":true,"selectedCount":0,"selectedIncomplete":false}),
                "unreachable legacy owner must request a retry"
            );
            assert_eq!(first.0.borrow().creates, 2);
            assert_eq!(second.0.borrow().creates, 0);
            stop(server_b).await;
        })
        .await;
}

mod operator_switch;
