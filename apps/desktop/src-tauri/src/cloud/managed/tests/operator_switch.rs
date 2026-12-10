// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::sync::oneshot;

const ALIAS_TOKEN: &str = "alias-only-credential-for-receiver-tests";
const B_TOKEN: &str = "second-operator-only-credential-for-tests";

#[derive(Clone, Copy)]
enum ProofFault {
    Unsupported,
    Partial,
}

#[derive(Default)]
struct Relay {
    lose_create_reply: Cell<bool>,
    lost_lease: RefCell<Option<Lease>>,
    proof_fault: Cell<Option<ProofFault>>,
    last_inspection: RefCell<Option<Value>>,
    fail_inventory: Cell<bool>,
    partial_inventory: Cell<bool>,
    pause_proof: RefCell<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
    received: RefCell<Vec<String>>,
}

type Server = tokio::task::JoinHandle<std::io::Result<()>>;

// Two separately credentialed routes may forward to the same operator.
// Forward real messages and record only the action at the receiving route.
async fn relay(backend: &str, relay: Rc<Relay>) -> (String, Server) {
    let endpoint = Managed::parse_endpoint(backend).unwrap();
    let listener = bind_fixture("127.0.0.1:0").await;
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::task::spawn_local(async move {
        loop {
            let (socket, _) = listener.accept().await?;
            let mut reader = BufReader::new(socket);
            let mut length = None;
            let mut authorized = false;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).await? == 0 || line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse::<usize>().ok();
                    }
                    if name.eq_ignore_ascii_case("authorization") {
                        authorized = value.trim() == format!("Bearer {ALIAS_TOKEN}");
                    }
                }
            }
            let mut bytes = vec![0; length.expect("fixture HTTP content length")];
            reader.read_exact(&mut bytes).await?;
            let request: Request = serde_json::from_slice(&bytes).unwrap();
            let action = serde_json::from_slice::<Value>(&bytes).unwrap()["action"]
                .as_str()
                .unwrap()
                .to_owned();
            if action == "inspectApproval" {
                relay
                    .last_inspection
                    .replace(Some(serde_json::from_slice(&bytes).unwrap()));
            }
            let inventory = matches!(action.as_str(), "list" | "operatorInventory");
            let (status, body) = if !authorized {
                ("401 Unauthorized", Vec::new())
            } else {
                relay.received.borrow_mut().push(action.clone());
                if action == "inspectApproval"
                    && let Some(fault) = relay.proof_fault.get()
                {
                    match fault {
                        ProofFault::Unsupported => ("400 Bad Request", Vec::new()),
                        ProofFault::Partial => {
                            ("200 OK", b"{\"result\":\"approvalStatus\",".to_vec())
                        }
                    }
                } else if inventory && relay.fail_inventory.get() {
                    ("503 Unavailable", Vec::new())
                } else if inventory && relay.partial_inventory.get() {
                    ("200 OK", b"{\"result\":\"operatorInventory\",".to_vec())
                } else {
                    match tauminus_cloud::managed_http::call(&endpoint, TOKEN.as_bytes(), &request)
                        .await
                    {
                        Ok(Reply::Lease { lease })
                            if action == "create" && relay.lose_create_reply.replace(false) =>
                        {
                            relay.lost_lease.replace(Some(lease));
                            continue; // The receiver created the lease. Drop the socket before replying.
                        }
                        Ok(reply) => ("200 OK", serde_json::to_vec(&reply).unwrap()),
                        Err(_) => ("409 Conflict", Vec::new()),
                    }
                }
            };
            if action == "inspectApproval" {
                let gate = relay.pause_proof.borrow_mut().take();
                if let Some((seen, resume)) = gate {
                    seen.send(()).unwrap();
                    resume.await.unwrap();
                }
            }
            let headers = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            reader.get_mut().write_all(headers.as_bytes()).await?;
            reader.get_mut().write_all(&body).await?;
        }
    });
    (url, task)
}

fn desktop(root: &Path, endpoints: &[(&str, &str)]) -> Managed {
    Managed {
        dir: root.join("desktop"),
        endpoint: None,
        tokens: fixture_tokens(endpoints),
    }
}

async fn create(managed: &Managed, source: &Path) -> Result<ManagedLease, CommandError> {
    approved_create(
        managed,
        &ManagedAsk {
            project_id: "project".into(),
            checkout: None,
            ttl_hours: 1,
        },
        || std::future::ready(Ok(Checkout::fixture(source))),
        async |_| Ok(()),
    )
    .await
}

async fn startup(managed: Managed) -> Value {
    tokio::task::spawn_blocking(move || {
        let app = tauri::test::mock_builder()
            .manage(managed)
            .invoke_handler(crate::bounded_invoke_handler(crate::invoke_handler()))
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        crate::ipc_tests::call(&app, "managed_machine_previous_leases", json!({})).unwrap()
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn alias_inventory_counts_actual_receipts_after_selected_inventory_failure() {
    tokio::task::LocalSet::new().run_until(async {
        let tmp = tempfile::tempdir().unwrap();
        let provider = Fake(Rc::default(), "fixture-account/old-ami");
        let (a, server_a) = server_with_token(&tmp.path().join("a"), &provider, TOKEN, http::unix_seconds, "127.0.0.1:0").await;
        let control = Rc::new(Relay::default());
        let (selected, selected_server) = relay(&a, control.clone()).await;
        let reconnect = || desktop(tmp.path(), &[(&a,TOKEN),(&selected,ALIAS_TOKEN)]);
        let managed = reconnect();
        managed.save_selection(Some(a.clone())).unwrap();
        create(&managed,tmp.path()).await.unwrap();
        managed.save_selection(Some(selected.clone())).unwrap();
        control.fail_inventory.set(true);
        // The panel's independent List must also fail at this route.
        assert!(managed.call(&Request::List).await.is_err());
        let partial = startup(reconnect()).await;
        control.fail_inventory.set(false);
        let complete = startup(reconnect()).await;
        assert_eq!((partial, complete), (
            json!({"selectedCount":0,"selectedIncomplete":true,"count":1,"incomplete":false}),
            json!({"selectedCount":1,"selectedIncomplete":false,"count":0,"incomplete":false})
        ), "selected route receipts: {:?}", control.received.borrow());
        assert_eq!(control.received.borrow().as_slice(), ["list","identity","operatorInventory","identity","operatorInventory"]);
        assert_eq!(provider.0.borrow().creates,1);
        stop(selected_server).await;
        stop(server_a).await;
    }).await;
}

struct Switching {
    tmp: tempfile::TempDir,
    a: String,
    b: String,
    backend: String,
    a_backend: Server,
    a_relay: Server,
    b_server: Server,
    control: Rc<Relay>,
    first: Fake,
    second: Fake,
    lease: ManagedLease,
}

impl Switching {
    async fn start() -> Self {
        Self::with_create_reply(http::unix_seconds, false).await
    }
    async fn with_create_reply(owner_clock: fn() -> u64, lose_reply: bool) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let first = Fake(Rc::default(), "fixture-account/old-ami");
        let second = Fake(Rc::default(), "fixture-account/old-ami");
        let (backend, a_backend) = server_with_token(
            &tmp.path().join("a"),
            &first,
            TOKEN,
            owner_clock,
            "127.0.0.1:0",
        )
        .await;
        let control = Rc::new(Relay::default());
        control.lose_create_reply.set(lose_reply);
        let (a, a_relay) = relay(&backend, control.clone()).await;
        let (b, b_server) = server_with_token(
            &tmp.path().join("b"),
            &second,
            B_TOKEN,
            http::unix_seconds,
            "127.0.0.1:0",
        )
        .await;
        let managed = desktop(tmp.path(), &[(&a, ALIAS_TOKEN), (&b, B_TOKEN)]);
        managed.save_selection(Some(a.clone())).unwrap();
        let result = create(&managed, tmp.path()).await;
        let lease = if lose_reply {
            assert!(result.is_err());
            ManagedLease::try_from(control.lost_lease.borrow_mut().take().unwrap()).unwrap()
        } else {
            result.unwrap()
        };
        managed.save_selection(Some(b.clone())).unwrap();
        Self {
            tmp,
            a,
            b,
            backend,
            a_backend,
            a_relay,
            b_server,
            control,
            first,
            second,
            lease,
        }
    }
    fn restart(&self) -> Managed {
        desktop(
            self.tmp.path(),
            &[(&self.a, ALIAS_TOKEN), (&self.b, B_TOKEN)],
        )
    }
    fn file(&self) -> PathBuf {
        self.tmp.path().join("desktop/admission.json")
    }
    fn terminated(&self) {
        self.first
            .0
            .borrow_mut()
            .machines
            .get_mut(&self.lease.lease_id)
            .unwrap()
            .terminated = true;
    }
}

#[tokio::test]
async fn settled_startup_claim_allows_one_launch_after_restart_with_original_owner_offline() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let f = Switching::start().await;
            assert_eq!(startup(f.restart()).await["count"], 1);
            f.terminated();
            assert_eq!(startup(f.restart()).await["count"], 0);
            let rows: Vec<Value> = serde_json::from_slice(&fs::read(f.file()).unwrap()).unwrap();
            let restarted = f.restart();
            stop(f.a_relay).await;
            stop(f.a_backend).await;
            let result = create(&restarted, f.tmp.path()).await;
            assert_eq!(
                (
                    rows.len(),
                    result.is_ok(),
                    f.first.0.borrow().creates,
                    f.second.0.borrow().creates
                ),
                (0, true, 1, 1),
                "(saved claims, B accepted, paid creates at A, paid creates at B)"
            );
            assert_eq!(
                create(&restarted, f.tmp.path()).await.unwrap().lease_id,
                result.unwrap().lease_id
            );
            assert_eq!(f.second.0.borrow().creates, 1);
            stop(f.b_server).await;
        })
        .await;
}

#[tokio::test]
async fn lost_create_reply_retires_only_after_cleanup_and_operator_expiry() {
    static OPERATOR_NOW: AtomicU64 = AtomicU64::new(0);
    fn operator_now() -> u64 {
        match OPERATOR_NOW.load(Ordering::Relaxed) {
            0 => http::unix_seconds(),
            at => at,
        }
    }
    tokio::task::LocalSet::new()
        .run_until(async {
            let tmp = tempfile::tempdir().unwrap();
            let first = Fake(Rc::default(), "fixture-account/old-ami");
            let second = Fake(Rc::default(), "fixture-account/old-ami");
            let (backend, original_server) = server_with_token(
                &tmp.path().join("a"),
                &first,
                TOKEN,
                operator_now,
                "127.0.0.1:0",
            )
            .await;
            let control = Rc::new(Relay::default());
            let (a, route) = relay(&backend, control.clone()).await;
            let (b, second_server) = server_with_token(
                &tmp.path().join("b"),
                &second,
                B_TOKEN,
                http::unix_seconds,
                "127.0.0.1:0",
            )
            .await;
            let restart = || desktop(tmp.path(), &[(&a, ALIAS_TOKEN), (&b, B_TOKEN)]);
            let client = restart();
            client.save_selection(Some(a.clone())).unwrap();
            control.lose_create_reply.set(true);
            assert!(create(&client, tmp.path()).await.is_err());
            assert_eq!(first.0.borrow().creates, 1);
            let file = client.dir.join("admission.json");
            let saved = fs::read(&file).unwrap();
            let rows: Vec<Value> = serde_json::from_slice(&saved).unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["lease"], Value::Null);
            let deadline = rows[0]["approvedAt"].as_u64().unwrap() + 300;
            let Reply::Inventory { mut leases } = client.call(&Request::List).await.unwrap() else {
                panic!("expected the original operator's inventory");
            };
            assert_eq!(leases.len(), 1);
            let lease = leases.pop().unwrap();
            client.save_selection(Some(b.clone())).unwrap();
            assert_eq!(startup(restart()).await["count"], 1);
            assert_eq!(fs::read(&file).unwrap(), saved);
            approved_remove(
                &client,
                &Managed::parse_endpoint(&a).unwrap(),
                lease.lease_id,
                lease.checkout_id,
                async |_| Ok(()),
            )
            .await
            .unwrap();
            OPERATOR_NOW.store(deadline, Ordering::Relaxed);
            assert_eq!(startup(restart()).await["count"], 0);
            assert_eq!(fs::read(&file).unwrap(), saved);
            OPERATOR_NOW.store(deadline + 1, Ordering::Relaxed);
            assert_eq!(startup(restart()).await["incomplete"], false);
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read(file).unwrap()).unwrap(),
                json!([])
            );
            stop(route).await;
            stop(original_server).await;
            let restarted = restart();
            let replacement = create(&restarted, tmp.path()).await.unwrap();
            assert_eq!(
                create(&restarted, tmp.path()).await.unwrap().lease_id,
                replacement.lease_id
            );
            assert_eq!(
                (first.0.borrow().creates, second.0.borrow().creates),
                (1, 1)
            );
            stop(second_server).await;
        })
        .await;
}

#[tokio::test]
async fn startup_retains_unresolved_mismatched_partial_and_concurrently_changed_claims() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let f = Switching::start().await;
            let file = f.file();
            let saved: Vec<Value> = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
            f.terminated();
            for (key, value) in [
                ("lease", Value::Null),
                ("approval", json!("ef".repeat(16))),
                ("operatorId", json!("ae".repeat(16))),
            ] {
                let mut changed = saved.clone();
                changed[0][key] = value;
                let bytes = serde_json::to_vec(&changed).unwrap();
                fs::write(&file, &bytes).unwrap();
                startup(f.restart()).await;
                assert_eq!(fs::read(&file).unwrap(), bytes, "{key}");
            }
            let bytes = serde_json::to_vec(&saved).unwrap();
            fs::write(&file, &bytes).unwrap();
            f.control.partial_inventory.set(true);
            assert_eq!(startup(f.restart()).await["incomplete"], true);
            assert_eq!(fs::read(&file).unwrap(), bytes);
            f.control.partial_inventory.set(false);
            let wrong_token = desktop(f.tmp.path(), &[(&f.a, B_TOKEN), (&f.b, B_TOKEN)]);
            assert_eq!(startup(wrong_token).await["incomplete"], true);
            assert_eq!(fs::read(&file).unwrap(), bytes);
            let (seen, received) = oneshot::channel();
            let (resume, resumed) = oneshot::channel();
            f.control.pause_proof.replace(Some((seen, resumed)));
            let racing_change = async {
                received.await.unwrap();
                let locks = crate::cloud::quota::Directories::new(f.tmp.path())
                    .lock()
                    .expect("startup must release admission locks before inspection");
                let mut concurrent = saved.clone();
                concurrent[0]["ttl"] = json!(2);
                let bytes = serde_json::to_vec(&concurrent).unwrap();
                fs::write(&file, &bytes).unwrap();
                drop(locks);
                resume.send(()).unwrap();
                bytes
            };
            let (_, concurrent) = tokio::time::timeout(std::time::Duration::from_secs(12), async {
                tokio::join!(startup(f.restart()), racing_change)
            })
            .await
            .unwrap();
            assert_eq!(fs::read(&file).unwrap(), concurrent);
            assert_eq!(f.first.0.borrow().creates, 1);
            assert_eq!(f.second.0.borrow().creates, 0);
            stop(f.a_relay).await;
            stop(f.a_backend).await;
            stop(f.b_server).await;
        })
        .await;
}

#[tokio::test]
async fn lost_create_reply_releases_only_after_authoritative_cleanup_and_expiry() {
    // This clock belongs only to this test's two successive A receivers.
    static OWNER_CLOCK: AtomicU64 = AtomicU64::new(0);
    fn owner_clock() -> u64 {
        OWNER_CLOCK.load(Ordering::SeqCst)
    }
    tokio::task::LocalSet::new().run_until(async {
        for (clean_before_expiry, rollback_before_startup) in [(true, false), (false, false), (true, true)] {
            OWNER_CLOCK.store(http::unix_seconds(), Ordering::SeqCst);
            let mut f = Switching::with_create_reply(owner_clock, true).await;
            let saved = fs::read(f.file()).unwrap();
            let rows: Vec<Value> = serde_json::from_slice(&saved).unwrap();
            let claim = &rows[0];
            assert!(claim["lease"].is_null());
            assert_eq!(claim["checkout"], f.lease.checkout_id);
            assert_eq!(f.first.0.borrow().creates, 1);
            let deadline = claim["approvedAt"].as_u64().unwrap() + 300;
            OWNER_CLOCK.store(if clean_before_expiry { deadline } else { deadline + 1 }, Ordering::SeqCst);
            assert_eq!(startup(f.restart()).await["count"], 1, "A still owns the VM");
            assert_eq!(fs::read(f.file()).unwrap(), saved);
            let owner = Managed::parse_endpoint(&f.a).unwrap();
            assert!(matches!(f.restart().call_at(&owner, &Request::Remove {
                checkout_id: f.lease.checkout_id.clone(), lease_id: f.lease.lease_id.clone(),
            }).await.unwrap(), Reply::Removed));
            assert_eq!(f.first.0.borrow().terminations, ["vm-1"]);
            if clean_before_expiry {
                assert_eq!(startup(f.restart()).await["count"], 0);
                assert_eq!(fs::read(f.file()).unwrap(), saved, "Create can still arrive at the exact cutoff");
            }
            OWNER_CLOCK.store(deadline + 1, Ordering::SeqCst);
            if rollback_before_startup {
                stop(f.a_backend).await;
                {
                    let mut maintenance = Service::open(&f.tmp.path().join("a"), "fixture-account", f.first.clone()).unwrap();
                    maintenance.reap(deadline + 1).await.unwrap();
                }
                OWNER_CLOCK.store(deadline, Ordering::SeqCst);
                let (_, server) = server_with_token(&f.tmp.path().join("a"), &f.first, TOKEN, owner_clock,
                    f.backend.strip_prefix("http://").unwrap()).await;
                f.a_backend = server;
            }
            assert_eq!(startup(f.restart()).await["count"], 0);
            let remaining: Vec<Value> = serde_json::from_slice(&fs::read(f.file()).unwrap()).unwrap();
            let inspected = f.control.last_inspection.borrow().clone();
            let restarted = f.restart();
            stop(f.a_relay).await;
            stop(f.a_backend).await;
            let at_b = create(&restarted, f.tmp.path()).await;
            let retry = create(&restarted, f.tmp.path()).await;
            assert_eq!((remaining.len(), at_b.is_ok(), retry.is_ok(), f.first.0.borrow().creates, f.second.0.borrow().creates),
                (0, true, true, 1, 1), "(saved rows, B accepted, B retry accepted, A creates, B creates)");
            assert_eq!(at_b.unwrap().lease_id, retry.unwrap().lease_id);
            assert_eq!(inspected.unwrap(), json!({"action":"inspectApproval","operatorId":claim["operatorId"],
                "receipt":{"checkoutId":claim["checkout"],"approvalId":claim["approval"],"approvedAt":claim["approvedAt"]}}));
            // Reopen A's actual ledger at the last valid second and deliver the
            // original approval again after the desktop has switched to B.
            // The normal expiry sweep discards the original admission row.
            {
                let mut maintenance = Service::open(&f.tmp.path().join("a"), "fixture-account", f.first.clone()).unwrap();
                maintenance.reap(deadline + 1).await.unwrap();
            }
            OWNER_CLOCK.store(deadline, Ordering::SeqCst);
            let (url, reopened_a) = server_with_token(&f.tmp.path().join("a"), &f.first, TOKEN, owner_clock, "127.0.0.1:0").await;
            let queued = Request::Create {
                operator_id: Some(claim["operatorId"].as_str().unwrap().into()),
                checkout_id: f.lease.checkout_id.clone(),
                approval_id: claim["approval"].as_str().unwrap().into(),
                approved_at: claim["approvedAt"].as_u64().unwrap(),
                ttl_hours: 1,
            };
            let endpoint = Managed::parse_endpoint(&url).unwrap();
            assert_eq!(raw_status(&endpoint, TOKEN, &serde_json::to_vec(&queued).unwrap()).await, 409);
            assert_eq!((f.first.0.borrow().creates, f.second.0.borrow().creates), (1, 1));
            stop(reopened_a).await;
            stop(f.b_server).await;
        }
    }).await;
}

#[tokio::test]
async fn first_inspection_after_rollback_before_approval_releases_a_reaped_claim() {
    static OWNER_CLOCK: AtomicU64 = AtomicU64::new(0);
    fn owner_clock() -> u64 {
        OWNER_CLOCK.load(Ordering::SeqCst)
    }
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut f = Switching::with_create_reply(http::unix_seconds, true).await;
            let [claim]: [Value; 1] = serde_json::from_slice(&fs::read(f.file()).unwrap()).unwrap();
            assert!(claim["lease"].is_null());
            let approved_at = claim["approvedAt"].as_u64().unwrap();
            let owner = Managed::parse_endpoint(&f.a).unwrap();
            let remove = Request::Remove {
                checkout_id: f.lease.checkout_id.clone(),
                lease_id: f.lease.lease_id.clone(),
            };
            assert!(matches!(
                f.restart().call_at(&owner, &remove).await.unwrap(),
                Reply::Removed
            ));
            assert_eq!(f.first.0.borrow().terminations, ["vm-1"]);
            stop(f.a_backend).await;
            let directory = f.tmp.path().join("a");
            Service::open(&directory, "fixture-account", f.first.clone())
                .unwrap()
                .reap(approved_at + 301)
                .await
                .unwrap();

            OWNER_CLOCK.store(approved_at - 60, Ordering::SeqCst);
            let (_, backend) = server_with_token(
                &directory,
                &f.first,
                TOKEN,
                owner_clock,
                f.backend.strip_prefix("http://").unwrap(),
            )
            .await;
            f.a_backend = backend;
            assert!(f.control.last_inspection.borrow().is_none());
            let inventory = startup(f.restart()).await;
            let remaining: Vec<Value> =
                serde_json::from_slice(&fs::read(f.file()).unwrap()).unwrap();

            // A future receipt whose deadline is exactly the persisted cutoff has no expiry proof.
            let mut future = f.control.last_inspection.borrow().clone().unwrap();
            future["receipt"]["approvedAt"] = (approved_at + 1).into();
            let endpoint = Managed::parse_endpoint(&f.backend).unwrap();
            assert_eq!(
                raw_status(&endpoint, TOKEN, &serde_json::to_vec(&future).unwrap()).await,
                400
            );
            let paid = Request::Create {
                operator_id: Some(claim["operatorId"].as_str().unwrap().into()),
                checkout_id: f.lease.checkout_id.clone(),
                approval_id: claim["approval"].as_str().unwrap().into(),
                approved_at,
                ttl_hours: 1,
            };
            assert_eq!(
                raw_status(&endpoint, TOKEN, &serde_json::to_vec(&paid).unwrap()).await,
                400
            );

            let desktop = f.restart();
            stop(f.a_relay).await;
            stop(f.a_backend).await;
            let at_b = create(&desktop, f.tmp.path()).await;
            let retry = create(&desktop, f.tmp.path()).await;
            assert_eq!(
                (
                    remaining.len(),
                    at_b.is_ok(),
                    retry.is_ok(),
                    f.first.0.borrow().creates,
                    f.second.0.borrow().creates
                ),
                (0, true, true, 1, 1),
                "(saved claims, B create, B retry, A creates, B creates)"
            );
            assert_eq!(inventory["incomplete"], false);
            assert_eq!(at_b.unwrap().lease_id, retry.unwrap().lease_id);
            stop(f.b_server).await;
        })
        .await;
}

#[tokio::test]
async fn expired_lost_reply_claim_survives_incomplete_proof_or_concurrent_acknowledgement() {
    static OWNER_CLOCK: AtomicU64 = AtomicU64::new(0);
    fn owner_clock() -> u64 {
        OWNER_CLOCK.load(Ordering::SeqCst)
    }
    tokio::task::LocalSet::new()
        .run_until(async {
            OWNER_CLOCK.store(http::unix_seconds(), Ordering::SeqCst);
            let f = Switching::with_create_reply(owner_clock, true).await;
            let file = f.file();
            let saved = fs::read(&file).unwrap();
            let mut rows: Vec<Value> = serde_json::from_slice(&saved).unwrap();
            assert!(rows[0]["lease"].is_null());
            f.terminated();
            OWNER_CLOCK.store(
                rows[0]["approvedAt"].as_u64().unwrap() + 301,
                Ordering::SeqCst,
            );
            for fault in [ProofFault::Unsupported, ProofFault::Partial] {
                f.control.proof_fault.set(Some(fault));
                assert_eq!(startup(f.restart()).await["incomplete"], true);
                assert_eq!(fs::read(&file).unwrap(), saved);
            }
            f.control.proof_fault.set(None);
            let (seen, received) = oneshot::channel();
            let (resume, resumed) = oneshot::channel();
            f.control.pause_proof.replace(Some((seen, resumed)));
            let acknowledge = async {
                received.await.unwrap();
                let locks = crate::cloud::quota::Directories::new(f.tmp.path())
                    .lock()
                    .unwrap();
                rows[0]["lease"] = json!(f.lease.lease_id);
                let updated = serde_json::to_vec(&rows).unwrap();
                fs::write(&file, &updated).unwrap();
                drop(locks);
                resume.send(()).unwrap();
                updated
            };
            let (_, updated) = tokio::time::timeout(std::time::Duration::from_secs(12), async {
                tokio::join!(startup(f.restart()), acknowledge)
            })
            .await
            .unwrap();
            assert_eq!(fs::read(&file).unwrap(), updated);
            assert_eq!(f.first.0.borrow().creates, 1);
            assert_eq!(f.second.0.borrow().creates, 0);
            stop(f.a_relay).await;
            stop(f.a_backend).await;
            stop(f.b_server).await;
        })
        .await;
}
