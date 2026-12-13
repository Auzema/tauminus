// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tauminus_domain::{Host, HostId, HostName, Label};
use tokio::sync::Notify;

use super::*;
use crate::fakes::FakeHostStore;
use crate::ports::ExecOutput;
use crate::vault::IdentityInput;
use crate::vault::tests::{secret, vault};

const TOKEN: &str = "sk-fixtureAgentToken0123456789";

fn ok(code: i32, out: &str) -> ExecOutput {
    ExecOutput {
        post_pin_error: None,
        code: Some(code),
        stdout: out.as_bytes().to_vec(),
        stderr: Vec::new(),
        stopped_at_cap: false,
        truncated: false,
    }
}

/// One host: answers the account probe with `users`, or with `probe` when set,
/// and the write with `write_code`, and records every request.
#[derive(Default)]
struct FakeHost {
    users: StdMutex<String>,
    probe: StdMutex<Option<ExecOutput>>,
    write_code: StdMutex<i32>,
    generation: AtomicU64,
    unreachable: AtomicBool,
    no_shell: AtomicBool,
    requests: StdMutex<Vec<ExecRequest>>,
    binds: StdMutex<Vec<bool>>,
}

impl FakeHost {
    fn writes(&self) -> Vec<ExecRequest> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.argv.get(2).is_some_and(|s| s == WRITE))
            .cloned()
            .collect()
    }

    fn set_users(&self, users: &[&str]) {
        *self.users.lock().unwrap() = probe_output(users);
    }
}

struct Bound {
    host: Arc<FakeHost>,
    generation: u64,
}

impl BoundHostExec for Bound {
    fn ssh_connection_generation(&self) -> Option<u64> {
        Some(self.generation)
    }

    fn run_cancellable(
        &self,
        request: ExecRequest,
        cancel: Option<watch::Receiver<bool>>,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        let host = Arc::clone(&self.host);
        let alive = self.generation == host.generation.load(Ordering::SeqCst);
        Box::pin(async move {
            host.requests.lock().unwrap().push(request.clone());
            if host.no_shell.load(Ordering::SeqCst) {
                return Err(ExecError::Spawn("sh: not found".into()));
            }
            if !alive {
                return Err(ExecError::Unreachable("the connection was lost".into()));
            }
            if cancel.as_ref().is_some_and(|c| *c.borrow()) {
                return Err(ExecError::Cancelled);
            }
            if request.argv[2] == PROBE {
                if let Some(out) = host.probe.lock().unwrap().clone() {
                    return Ok(out);
                }
                Ok(ok(0, &host.users.lock().unwrap()))
            } else {
                Ok(ok(*host.write_code.lock().unwrap(), ""))
            }
        })
    }
}

impl HostExec for FakeHost {
    fn run<'a>(
        &'a self,
        _host: &'a HostRef,
        _request: ExecRequest,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        Box::pin(async { Err(ExecError::Unreachable("bind first".into())) })
    }
}

/// Binds through the shared host, so the rig can hand out bindings.
struct Exec(Arc<FakeHost>);

impl HostExec for Exec {
    fn run<'a>(
        &'a self,
        host: &'a HostRef,
        request: ExecRequest,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        self.0.run(host, request)
    }

    fn bind<'a>(
        &'a self,
        _host: &'a HostRef,
        live_only: bool,
    ) -> BoxFuture<'a, Result<Arc<dyn BoundHostExec>, ExecError>> {
        self.0.binds.lock().unwrap().push(live_only);
        let host = Arc::clone(&self.0);
        Box::pin(async move {
            if host.unreachable.load(Ordering::SeqCst) {
                return Err(ExecError::Unreachable("down".into()));
            }
            let generation = host.generation.load(Ordering::SeqCst);
            Ok(Arc::new(Bound { host, generation }) as Arc<dyn BoundHostExec>)
        })
    }
}

/// The native dialog: records each question and gives `answer`, after
/// `hold` is notified when it is set.
#[derive(Default)]
struct Consent {
    answer: AtomicBool,
    asked: StdMutex<Vec<String>>,
    hold: StdMutex<Option<Arc<Notify>>>,
    entered: Notify,
}

impl CopyConsent for Consent {
    fn confirm(&self, question: String) -> BoxFuture<'_, bool> {
        self.asked.lock().unwrap().push(question);
        let hold = self.hold.lock().unwrap().clone();
        Box::pin(async move {
            self.entered.notify_one();
            if let Some(hold) = hold {
                hold.notified().await;
            }
            self.answer.load(Ordering::SeqCst)
        })
    }
}

struct Rig {
    tokens: AgentTokens,
    host: Arc<FakeHost>,
    consent: Arc<Consent>,
    vault: Arc<Vault>,
    record: String,
    web: HostRef,
}

async fn rig() -> Rig {
    let (_, vault) = vault();
    vault.create(secret("fixture master 2")).await.unwrap();
    let record = vault
        .save_identity(IdentityInput {
            name: "Codex key".into(),
            password: Some(secret(TOKEN)),
            ..IdentityInput::default()
        })
        .await
        .unwrap();
    let hosts = Arc::new(
        HostBook::open(Arc::new(FakeHostStore::default()))
            .await
            .unwrap(),
    );
    let id = HostId::parse("web").unwrap();
    hosts
        .edit(|i| {
            i.put_host(Host::new(
                id.clone(),
                Label::parse("build-01").unwrap(),
                HostName::parse("build.example.com").unwrap(),
            ))
        })
        .await
        .unwrap();
    let host = Arc::new(FakeHost::default());
    host.set_users(&[]);
    *host.write_code.lock().unwrap() = 0;
    let consent = Arc::new(Consent::default());
    consent.answer.store(true, Ordering::SeqCst);
    let tokens = AgentTokens::new(
        Arc::clone(&vault),
        Arc::new(Exec(Arc::clone(&host))),
        hosts,
        Arc::clone(&consent) as Arc<dyn CopyConsent>,
        Arc::new(|| [7; 16]),
    );
    Rig {
        tokens,
        host,
        consent,
        vault,
        record,
        web: HostRef::Saved(id),
    }
}

/// What the probe prints on a host whose accounts are local files, with
/// `users` as its other accounts.
fn probe_output(users: &[&str]) -> String {
    let mut text = String::from("me tester\nnss-read\nnss files systemd\nuser 1000 tester\n");
    for user in users {
        let _ = writeln!(text, "user 1001 {user}");
    }
    text.push_str("tauminus-users-end\n");
    text
}

fn no_token_in(request: &ExecRequest) {
    assert!(request.argv.iter().all(|a| !a.contains(TOKEN)));
    assert!(request.env.iter().all(|(_, v)| !v.contains(TOKEN)));
}

#[tokio::test]
async fn a_review_names_the_host_and_file_and_writes_nothing() {
    let r = rig().await;
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    assert_eq!(review.host_label, "build-01");
    assert_eq!(review.record_name, "Codex key");
    assert_eq!(review.destination, "~/.codex/auth.json");
    assert_eq!(
        review.others,
        OtherUsers::Known {
            count: 0,
            names: vec![],
            sessions: 0,
        }
    );
    assert!(!review.others.shared());
    assert_eq!(review.review, "07".repeat(16));
    assert!(!format!("{review:?}").contains(TOKEN));
    assert_eq!(r.host.writes(), Vec::<ExecRequest>::new());
    assert!(
        r.consent.asked.lock().unwrap().is_empty(),
        "no copy asked yet"
    );
}

#[tokio::test]
async fn a_confirmed_copy_writes_the_token_once_through_stdin() {
    let r = rig().await;
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    r.tokens
        .copy(&review.review, &r.web, AgentCli::Codex)
        .await
        .unwrap();
    let asked = r.consent.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].contains("build-01"), "{}", asked[0]);
    assert!(asked[0].contains("~/.codex/auth.json"));
    assert!(asked[0].contains("Tauminus found no other local accounts on this host."));
    assert!(!asked[0].contains(TOKEN));
    let writes = r.host.writes();
    assert_eq!(writes.len(), 1);
    let write = &writes[0];
    assert_eq!(
        write.stdin.as_deref(),
        Some(format!("{{\"OPENAI_API_KEY\":\"{TOKEN}\"}}\n").as_bytes())
    );
    assert!(
        !write.atomic_stdin,
        "never buffered in the host's temporary folder"
    );
    let length = format!("{{\"OPENAI_API_KEY\":\"{TOKEN}\"}}\n")
        .len()
        .to_string();
    assert_eq!(write.argv[4..], [".codex", "auth.json", length.as_str()]);
    for request in r.host.requests.lock().unwrap().iter() {
        no_token_in(request);
    }
    assert!(!format!("{write:?}").contains(TOKEN));
    // The review is spent.
    assert_eq!(
        r.tokens.copy(&review.review, &r.web, AgentCli::Codex).await,
        Err(AgentTokenError::Expired)
    );
    assert_eq!(r.host.writes().len(), 1);
}

#[tokio::test]
async fn a_shared_host_is_named_in_the_warning() {
    let r = rig().await;
    r.host.set_users(&["alice", "bob", "x\u{1b}[31m"]);
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    assert_eq!(
        review.others,
        OtherUsers::Known {
            count: 3,
            names: vec!["alice".into(), "bob".into()],
            sessions: 0,
        }
    );
    assert!(review.others.shared());
    let question = review.question();
    assert!(
        question.contains("Warning: this host has 3 other accounts: alice, bob and 1 more"),
        "{question}"
    );
    assert!(!question.contains('\u{1b}'));
    r.tokens
        .copy(&review.review, &r.web, AgentCli::Codex)
        .await
        .unwrap();
    assert_eq!(r.consent.asked.lock().unwrap()[0], question);
    assert_eq!(
        r.host.writes()[0].stdin.as_deref(),
        Some(format!("{{\"OPENAI_API_KEY\":\"{TOKEN}\"}}\n").as_bytes())
    );
}

#[tokio::test]
async fn an_unreadable_account_list_warns_as_unknown() {
    let r = rig().await;
    *r.host.users.lock().unwrap() = "me tester\nnss-read\nuser 1001 alice\n".into();
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    assert_eq!(review.others, OtherUsers::Unknown);
    assert!(review.others.shared());
    assert!(
        review
            .question()
            .contains("could not tell whether other people")
    );
}

#[tokio::test]
async fn cancelling_a_review_writes_nothing() {
    let r = rig().await;
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    assert!(r.tokens.cancel(&review.review));
    assert!(!r.tokens.cancel(&review.review));
    assert_eq!(
        r.tokens.copy(&review.review, &r.web, AgentCli::Codex).await,
        Err(AgentTokenError::Expired)
    );
    assert_eq!(r.host.writes(), Vec::<ExecRequest>::new());
    assert!(r.consent.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_no_in_the_native_dialog_writes_nothing() {
    let r = rig().await;
    r.consent.answer.store(false, Ordering::SeqCst);
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    assert_eq!(
        r.tokens.copy(&review.review, &r.web, AgentCli::Codex).await,
        Err(AgentTokenError::Cancelled)
    );
    assert_eq!(r.host.writes(), Vec::<ExecRequest>::new());
}

#[tokio::test]
async fn a_cancel_while_the_dialog_is_open_writes_nothing() {
    let r = rig().await;
    let hold = Arc::new(Notify::new());
    *r.consent.hold.lock().unwrap() = Some(Arc::clone(&hold));
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    let copy = r.tokens.copy(&review.review, &r.web, AgentCli::Codex);
    let cancel = async {
        r.consent.entered.notified().await;
        assert!(r.tokens.cancel(&review.review));
        // The person then says yes in the dialog.
        hold.notify_one();
    };
    let (outcome, ()) = tokio::join!(copy, cancel);
    assert_eq!(outcome, Err(AgentTokenError::Cancelled));
    assert_eq!(r.host.writes(), Vec::<ExecRequest>::new());
}

#[tokio::test]
async fn a_reconnect_after_the_review_writes_nothing() {
    let r = rig().await;
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    r.host.generation.fetch_add(1, Ordering::SeqCst);
    assert_eq!(
        r.tokens.copy(&review.review, &r.web, AgentCli::Codex).await,
        Err(AgentTokenError::Changed)
    );
    assert_eq!(r.host.writes(), Vec::<ExecRequest>::new());
    // The copy only checks the connection it reviewed: it never logs in again.
    assert_eq!(r.host.binds.lock().unwrap().as_slice(), [false, true]);
}

#[tokio::test]
async fn a_new_account_after_the_review_writes_nothing() {
    let r = rig().await;
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    r.host.set_users(&["mallory"]);
    assert_eq!(
        r.tokens.copy(&review.review, &r.web, AgentCli::Codex).await,
        Err(AgentTokenError::Changed)
    );
    assert_eq!(r.host.writes(), Vec::<ExecRequest>::new());
}

#[tokio::test]
async fn a_copy_must_name_the_reviewed_host_and_cli() {
    let r = rig().await;
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    assert_eq!(
        r.tokens
            .copy(&review.review, &HostRef::Local, AgentCli::Codex)
            .await,
        Err(AgentTokenError::Changed)
    );
    assert_eq!(
        r.tokens.copy(&review.review, &r.web, AgentCli::Codex).await,
        Err(AgentTokenError::Expired),
        "a mismatched copy spends the review"
    );
    assert_eq!(r.host.writes(), Vec::<ExecRequest>::new());
}

#[tokio::test(start_paused = true)]
async fn an_old_review_expires() {
    let r = rig().await;
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    tokio::time::advance(REVIEW_LIFETIME).await;
    assert_eq!(
        r.tokens.copy(&review.review, &r.web, AgentCli::Codex).await,
        Err(AgentTokenError::Expired)
    );
    assert_eq!(r.host.writes(), Vec::<ExecRequest>::new());
}

#[tokio::test]
async fn a_locked_vault_reviews_and_copies_nothing() {
    let r = rig().await;
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    r.vault.lock().await;
    assert_eq!(
        r.tokens
            .review(r.web.clone(), AgentCli::Codex, &r.record)
            .await,
        Err(AgentTokenError::Locked)
    );
    assert_eq!(
        r.tokens.copy(&review.review, &r.web, AgentCli::Codex).await,
        Err(AgentTokenError::Locked)
    );
    assert_eq!(r.host.writes(), Vec::<ExecRequest>::new());
}

#[tokio::test]
async fn a_synced_record_never_reaches_a_host() {
    let r = rig().await;
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    // Sync turned on between the review and the copy.
    r.vault
        .save_identity(IdentityInput {
            id: Some(r.record.clone()),
            name: "Codex key".into(),
            sync: Some(true),
            ..IdentityInput::default()
        })
        .await
        .unwrap();
    assert_eq!(
        r.tokens.copy(&review.review, &r.web, AgentCli::Codex).await,
        Err(AgentTokenError::Synced)
    );
    assert_eq!(
        r.tokens
            .review(r.web.clone(), AgentCli::Codex, &r.record)
            .await,
        Err(AgentTokenError::Synced)
    );
    assert_eq!(r.host.writes(), Vec::<ExecRequest>::new());
}

#[tokio::test]
async fn a_copied_token_stays_out_of_sync() {
    let r = rig().await;
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    r.tokens
        .copy(&review.review, &r.web, AgentCli::Codex)
        .await
        .unwrap();
    let synced = r.vault.synced_identities().await.unwrap();
    assert!(synced.iter().all(|identity| identity.id != r.record));
    let summary = r.vault.peek(&r.record).await.unwrap().unwrap();
    assert!(!summary.sync);
    assert!(summary.device_only, "the record stays on this device");
    assert!(
        r.tokens.reviews().is_empty(),
        "nothing about the copy is kept"
    );
    // The identity editor later asks to share the record: refused, and it is not exported.
    assert_eq!(
        r.vault
            .save_identity(IdentityInput {
                id: Some(r.record.clone()),
                name: "Codex key".into(),
                sync: Some(true),
                ..IdentityInput::default()
            })
            .await,
        Err(VaultError::DeviceOnly)
    );
    let synced = r.vault.synced_identities().await.unwrap();
    assert!(synced.iter().all(|identity| identity.id != r.record));
    assert!(!r.vault.peek(&r.record).await.unwrap().unwrap().sync);
}

#[tokio::test]
async fn a_declined_copy_leaves_the_record_as_it_was() {
    let r = rig().await;
    r.consent.answer.store(false, Ordering::SeqCst);
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    assert_eq!(
        r.tokens.copy(&review.review, &r.web, AgentCli::Codex).await,
        Err(AgentTokenError::Cancelled)
    );
    assert!(!r.vault.peek(&r.record).await.unwrap().unwrap().device_only);
}

#[tokio::test]
async fn an_existing_file_is_never_replaced() {
    let r = rig().await;
    *r.host.write_code.lock().unwrap() = 72;
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    let error = r
        .tokens
        .copy(&review.review, &r.web, AgentCli::Codex)
        .await
        .unwrap_err();
    assert_eq!(error, AgentTokenError::Exists("~/.codex/auth.json".into()));
    assert!(!error.to_string().contains(TOKEN));
}

#[tokio::test]
async fn unsupported_clis_and_bad_records_are_refused_before_the_host() {
    let r = rig().await;
    for cli in [AgentCli::ClaudeCode, AgentCli::OpenCode, AgentCli::Custom] {
        assert_eq!(
            r.tokens.review(r.web.clone(), cli, &r.record).await,
            Err(AgentTokenError::Unsupported(cli))
        );
    }
    assert_eq!(
        r.tokens
            .review(r.web.clone(), AgentCli::Codex, "no-such-record")
            .await,
        Err(AgentTokenError::Missing)
    );
    let quoted = r
        .vault
        .save_identity(IdentityInput {
            name: "Two words".into(),
            password: Some(secret("fixture two words")),
            ..IdentityInput::default()
        })
        .await
        .unwrap();
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &quoted)
        .await
        .unwrap();
    let error = r
        .tokens
        .copy(&review.review, &r.web, AgentCli::Codex)
        .await
        .unwrap_err();
    assert_eq!(error, AgentTokenError::NotToken);
    assert!(!error.to_string().contains("two words"));
    // No token left the vault: the record may still be shared later.
    assert!(!r.vault.peek(&quoted).await.unwrap().unwrap().device_only);
    assert_eq!(r.host.writes(), Vec::<ExecRequest>::new());
    assert!(
        r.host.requests.lock().unwrap().len() <= 3,
        "only probes ran"
    );
}

#[tokio::test]
async fn a_host_without_a_shell_or_connection_is_reported() {
    let r = rig().await;
    r.host.no_shell.store(true, Ordering::SeqCst);
    assert_eq!(
        r.tokens
            .review(HostRef::Local, AgentCli::Codex, &r.record)
            .await,
        Err(AgentTokenError::NoShell)
    );
    r.host.no_shell.store(false, Ordering::SeqCst);
    r.host.unreachable.store(true, Ordering::SeqCst);
    assert_eq!(
        r.tokens
            .review(r.web.clone(), AgentCli::Codex, &r.record)
            .await,
        Err(AgentTokenError::Unreachable)
    );
}

#[test]
fn the_account_list_is_parsed_only_when_complete() {
    assert_eq!(
        parse_users(probe_output(&[]).as_bytes()),
        OtherUsers::Known {
            count: 0,
            names: vec![],
            sessions: 0,
        }
    );
    assert_eq!(parse_users(b"tauminus-users-end\n"), OtherUsers::Unknown);
    assert_eq!(
        parse_users(b"me tester\nnss-read\nuser 1001 alice\n"),
        OtherUsers::Unknown
    );
    assert_eq!(
        parse_users(b"me tester\nnss-read\n\xff\ntauminus-users-end\n"),
        OtherUsers::Unknown
    );
    let many: Vec<String> = (0..30).map(|n| format!("user{n:02}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let OtherUsers::Known { count, names, .. } = parse_users(probe_output(&many).as_bytes()) else {
        panic!("known");
    };
    assert_eq!(count, 30);
    assert_eq!(names.len(), MAX_LISTED_USERS);
}

/// The probe's output with `lines` between the login and the end marker.
fn probe(lines: &str) -> OtherUsers {
    parse_users(format!("me tester\n{lines}tauminus-users-end\n").as_bytes())
}

/// Known accounts and sessions, with no names shown.
fn known(count: usize, sessions: usize) -> OtherUsers {
    OtherUsers::Known {
        count,
        names: Vec::new(),
        sessions,
    }
}

#[test]
fn accounts_kept_in_a_directory_are_unknown() {
    // Only local files and systemd's own users can all be listed.
    for local in [
        "nss files\n",
        "nss compat\n",
        "nss  files systemd # nis\n",
        "nss files [NOTFOUND=return] systemd\n",
        // No `passwd:` line: the C library reads the local files.
        "",
    ] {
        assert_eq!(probe(&format!("nss-read\n{local}")), known(0, 0), "{local}");
    }
    for directory in [
        "nss files sss\n",
        "nss files ldap\n",
        "nss compat nis\n",
        "nss files [NOTFOUND=return] winbind\n",
        "nss files\nnss sss\n",
    ] {
        let others = probe(&format!("nss-read\n{directory}user 1001 alice\n"));
        assert_eq!(others, OtherUsers::Unknown, "{directory}");
        assert!(others.shared());
    }
    // `/etc/nsswitch.conf` could not be read.
    assert_eq!(probe("user 1001 alice\n"), OtherUsers::Unknown);
    // macOS keeps accounts in directory services.
    assert_eq!(
        probe("os darwin\nnss-read\nnss files\n"),
        OtherUsers::Unknown
    );
    // An unknown tag is an answer Tauminus does not understand.
    assert_eq!(probe("nss-read\nextra line\n"), OtherUsers::Unknown);
}

#[test]
fn every_account_that_can_log_in_counts_whatever_its_uid() {
    // `old` sits below the host's `UID_MIN` with a login shell and no session: a person
    // with an account made before `UID_MIN` moved still reads the host.
    let accounts = "user 0 root\nuser 00 toor\nuser 600 old\nuser 1000 tester\nuser 1001 alice\nuser 65000 high\nuser x odd\n";
    let OtherUsers::Known { count, names, .. } = probe(&format!("nss-read\n{accounts}")) else {
        panic!("known");
    };
    // UID 0 is the administrator the question names already; a UID that does not parse counts.
    assert_eq!(count, 4);
    assert_eq!(names, ["alice", "high", "odd", "old"]);
    // A line about `UID_MIN` is not part of the probe's answer any more.
    assert_eq!(
        probe("nss-read\nuidmin 500\nuser 600 old\n"),
        OtherUsers::Unknown
    );
}

/// The probe's account filter, run under `sh` against a fixture `passwd`: a shell that
/// refuses logins is left out by its file name, every other shell (none is `/bin/sh`) is
/// listed, and no UID bound applies.
#[cfg(unix)]
#[tokio::test]
async fn the_probe_lists_every_account_with_a_login_shell() {
    let program = PROBE
        .lines()
        .find_map(|line| {
            line.strip_prefix("bounded '")?
                .strip_suffix("' accounts || exit 74")
        })
        .unwrap();
    assert!(!PROBE.contains("UID_MIN"), "{PROBE}");
    let passwd = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        passwd.path(),
        concat!(
            "root:x:0:0:root:/root:/bin/bash\n",
            "daemon:x:1:1:daemon:/usr/sbin:/usr/sbin/nologin\n",
            "sync:x:4:65534:sync:/bin:/bin/sync\n",
            "shutdown:x:6:0:shutdown:/sbin:/sbin/shutdown\n",
            "halt:x:7:0:halt:/sbin:/sbin/halt\n",
            "svc:x:120:120::/var/lib/svc:/bin/false\n",
            "old:x:600:600:Old Person:/home/old:/bin/bash\n",
            "async:x:601:601::/home/async:/opt/bin/async\n",
            "blank:x:602:602::/home/blank:\n",
            "alice:x:1001:1001::/home/alice:/bin/zsh\n",
        ),
    )
    .unwrap();
    let out = tokio::process::Command::new("awk")
        .arg(program)
        .arg(passwd.path())
        .output()
        .await
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "user 0 root\nuser 600 old\nuser 601 async\nuser 602 blank\nuser 1001 alice\n"
    );
}

#[tokio::test]
async fn the_native_confirmation_warns_about_an_account_below_uid_min() {
    let r = rig().await;
    *r.host.users.lock().unwrap() = concat!(
        "me tester\nnss-read\nnss files systemd\n",
        "user 0 root\nuser 600 old\nuser 1000 tester\n",
        "tauminus-users-end\n",
    )
    .into();
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    assert_eq!(
        review.others,
        OtherUsers::Known {
            count: 1,
            names: vec!["old".into()],
            sessions: 0,
        }
    );
    r.tokens
        .copy(&review.review, &r.web, AgentCli::Codex)
        .await
        .unwrap();
    let asked = r.consent.asked.lock().unwrap().clone();
    assert!(
        asked[0].contains("Warning: this host has 1 other account: old."),
        "{}",
        asked[0]
    );
    assert!(!asked[0].contains("found no other local accounts"));
}

#[test]
fn other_sessions_of_the_same_login_count_as_shared() {
    let who = |rest: &str| format!("nss-read\n{rest}");
    // The terminal the probe ran on is this session, and no other.
    assert_eq!(
        probe(&who(
            "tty pts/0\nwho tester   pts/0        2026-12-11 10:00 (10.0.0.5)\n"
        )),
        known(0, 0)
    );
    // The same login from the same address, from another, and at the console.
    let others = probe(&who(concat!(
        "tty pts/0\n",
        "who tester   pts/0        2026-12-11 10:00 (10.0.0.5)\n",
        "who tester   pts/2        2026-12-11 10:00 (10.0.0.5)\n",
        "who tester   pts/1        2026-12-11 10:01 (192.0.2.7)\n",
        "who tester   tty1         2026-12-11 09:00\n",
    )));
    assert_eq!(others, known(0, 3));
    assert!(others.shared());
    // A terminal listed twice leaves out one session, never both.
    assert_eq!(
        probe(&who(concat!(
            "tty pts/0\n",
            "who tester   pts/0        2026-12-11 10:00 (10.0.0.5)\n",
            "who tester   pts/0        2026-12-11 10:00 (10.0.0.5)\n",
        ))),
        known(0, 1)
    );
    // Without a terminal of its own the probe names no session: every one counts.
    assert_eq!(
        probe(&who(concat!(
            "who tester   pts/0        2026-12-11 10:00 (10.0.0.5)\n",
            "who tester   tty2         2026-12-11 09:00 (:0)\n",
        ))),
        known(0, 2)
    );
    // A terminal no session uses leaves them all counted.
    assert_eq!(
        probe(&who(
            "tty pts/7\nwho tester   pts/0        2026-12-11 10:00 (10.0.0.5)\n"
        )),
        known(0, 1)
    );
    // An address no longer names a session.
    assert_eq!(probe(&who("from 10.0.0.5\n")), OtherUsers::Unknown);
    // Another account's session names that account.
    let OtherUsers::Known {
        count,
        names,
        sessions,
    } = probe(&who(
        "tty pts/0\nwho bob      pts/0        2026-12-11 10:02 (10.0.0.9)\n",
    ))
    else {
        panic!("known");
    };
    assert_eq!(
        (count, names.as_slice(), sessions),
        (1, ["bob".to_owned()].as_slice(), 0)
    );
}

#[test]
fn the_question_names_accounts_and_sessions_and_never_claims_nobody() {
    let review = |others| CopyReview {
        review: "r".into(),
        host: HostRef::Local,
        host_label: "build-01".into(),
        cli: AgentCli::Codex,
        record_name: "Codex key".into(),
        destination: "~/.codex/auth.json".into(),
        others,
    };
    let alone = review(known(0, 0)).question();
    assert!(
        alone.ends_with("\n\nTauminus found no other local accounts on this host."),
        "{alone}"
    );
    assert!(!alone.contains("Warning"));
    let sessions = review(known(0, 2)).question();
    assert!(
        sessions.contains("Warning: your account has 2 other login sessions on this host. Anyone using them can read the token."),
        "{sessions}"
    );
    let one = review(OtherUsers::Known {
        count: 1,
        names: vec!["alice".into()],
        sessions: 1,
    })
    .question();
    assert!(
        one.contains("Warning: this host has 1 other account: alice."),
        "{one}"
    );
    assert!(one.contains("1 other login session on this host. Anyone using it"));
    assert!(
        review(OtherUsers::Unknown)
            .question()
            .contains("could not tell whether other people use this host")
    );
}

/// The command an SSH host runs for a copy reads standard input straight into
/// the destination folder: none of the atomic wrapper's buffering in
/// `${TMPDIR:-/tmp}`.
#[test]
fn a_token_copy_is_never_buffered_in_the_hosts_temporary_folder() {
    let destination = TokenDestination::for_cli(AgentCli::Codex).unwrap();
    let request = write_request(
        destination,
        format!("{{\"OPENAI_API_KEY\":\"{TOKEN}\"}}\n").as_bytes(),
    );
    assert!(!request.atomic_stdin);
    let command = crate::host_access::remote_command(&request).unwrap();
    for buffering in ["TMPDIR", "tm-in.", "tmpsrc"] {
        assert!(!command.contains(buffering), "{buffering}: {command}");
    }
    assert!(!command.contains(TOKEN));
    // The same request made atomic would buffer there: the check can fail.
    let mut atomic = write_request(destination, b"x");
    atomic.atomic_stdin = true;
    assert!(
        crate::host_access::remote_command(&atomic)
            .unwrap()
            .contains("TMPDIR")
    );
}

/// The write script itself, under `sh` with a scratch home.
#[cfg(unix)]
#[test]
fn the_write_script_creates_a_private_file_and_never_replaces_one() {
    use std::os::unix::fs::PermissionsExt as _;
    let home = tempfile::tempdir().unwrap();
    let run = |contents: &str, length: usize| {
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", WRITE, SCRIPT_NAME, ".codex", "auth.json"])
            .arg(length.to_string())
            .env("HOME", home.path())
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        feed(&mut child, contents);
        child.wait().unwrap().code()
    };
    let file = home.path().join(".codex/auth.json");
    let contents = format!("{{\"OPENAI_API_KEY\":\"{TOKEN}\"}}\n");
    // A short stdin publishes nothing.
    assert_eq!(run(&contents[..10], contents.len()), Some(73));
    assert!(!file.exists());
    assert_eq!(run(&contents, contents.len()), Some(0));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), contents);
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&file), 0o600);
    assert_eq!(mode(&home.path().join(".codex")), 0o700);
    // A second copy leaves the first file as it was.
    assert_eq!(run("{\"OPENAI_API_KEY\":\"other\"}\n", 27), Some(72));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), contents);
    let left: Vec<_> = std::fs::read_dir(home.path().join(".codex"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["auth.json"], "no temporary file is left");
}

/// Runs [`WRITE`] under `sh` with `home` as `HOME` and `path` first in
/// `PATH`, writing `contents` to `~/.codex/auth.json`. The exit code and
/// standard error.
#[cfg(unix)]
fn write_script(
    home: &std::path::Path,
    path: Option<&std::path::Path>,
    contents: &str,
) -> (Option<i32>, String) {
    let mut command = std::process::Command::new("/bin/sh");
    command
        .args(["-c", WRITE, SCRIPT_NAME, ".codex", "auth.json"])
        .arg(contents.len().to_string())
        .env("HOME", home)
        .stdin(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if let Some(path) = path {
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let mut joined = std::ffi::OsString::from(path);
        joined.push(":");
        joined.push(inherited);
        command.env("PATH", joined);
    }
    let mut child = command.spawn().unwrap();
    feed(&mut child, contents);
    let out = child.wait_with_output().unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Writes `contents` to the standard input of [`WRITE`] and closes it. The
/// script refuses an unsafe folder or an existing file before it reads a
/// byte, and may have exited already: a closed pipe is that refusal, which
/// its exit code reports, as the host exec does for a request whose input
/// is not atomic.
#[cfg(unix)]
fn feed(child: &mut std::process::Child, contents: &str) {
    use std::io::Write as _;
    let mut stdin = child.stdin.take().unwrap();
    match stdin.write_all(contents.as_bytes()) {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
        written => written.unwrap(),
    }
}

/// What the write left in `~/.codex`.
#[cfg(unix)]
fn left_in(home: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(home.join(".codex"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The write refuses a folder that another account owns or can write to,
/// before any token byte lands in it.
#[cfg(unix)]
#[test]
fn the_write_script_refuses_a_folder_others_can_change() {
    use std::os::unix::fs::PermissionsExt as _;
    let contents = format!("{{\"OPENAI_API_KEY\":\"{TOKEN}\"}}\n");
    let mode = |p: &std::path::Path, m: u32| {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    };

    // Writable by its group, or by everyone.
    for open in [0o770, 0o707, 0o777] {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".codex");
        std::fs::create_dir(&dir).unwrap();
        mode(&dir, open);
        let (code, stderr) = write_script(home.path(), None, &contents);
        assert_eq!(code, Some(71), "{open:o}");
        assert!(
            stderr.contains("can be written by other accounts"),
            "{stderr}"
        );
        assert_eq!(left_in(home.path()), Vec::<String>::new(), "{open:o}");
    }

    // Owned by another account: this account's `id -u` says another number.
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join(".codex")).unwrap();
    mode(&home.path().join(".codex"), 0o700);
    let bin = tempfile::tempdir().unwrap();
    let id = bin.path().join("id");
    std::fs::write(&id, "#!/bin/sh\necho 4242424\n").unwrap();
    mode(&id, 0o755);
    let (code, stderr) = write_script(home.path(), Some(bin.path()), &contents);
    assert_eq!(code, Some(71));
    assert!(stderr.contains("owned by another account"), "{stderr}");
    assert_eq!(left_in(home.path()), Vec::<String>::new());

    // A folder that is a link is refused too.
    let home = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), home.path().join(".codex")).unwrap();
    assert_eq!(write_script(home.path(), None, &contents).0, Some(71));
    assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);

    // This account's own private folder takes the file, and no temporary
    // file stays beside it.
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join(".codex")).unwrap();
    mode(&home.path().join(".codex"), 0o755);
    assert_eq!(
        write_script(home.path(), None, &contents),
        (Some(0), String::new())
    );
    assert_eq!(left_in(home.path()), ["auth.json"]);
    assert_eq!(
        std::fs::read_to_string(home.path().join(".codex/auth.json")).unwrap(),
        contents
    );
}

#[tokio::test]
async fn an_unsafe_folder_is_reported_without_the_token() {
    let r = rig().await;
    *r.host.write_code.lock().unwrap() = 71;
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    let error = r
        .tokens
        .copy(&review.review, &r.web, AgentCli::Codex)
        .await
        .unwrap_err();
    assert_eq!(error, AgentTokenError::UnsafeFolder("~/.codex".into()));
    assert!(error.to_string().contains("Check ~/.codex on the host"));
    assert!(!error.to_string().contains(TOKEN));
}

/// A `getent passwd` that fails after printing part of its list: the probe under `sh`
/// exits without its marker, the review does not know the host's other accounts, and the
/// native confirmation warns that they could not be determined (27-R9).
#[cfg(unix)]
#[tokio::test]
async fn a_failed_account_listing_warns_that_other_users_are_unknown() {
    let probed = run_probe(
        &[(
            "getent",
            "printf 'alice:x:1001:1001::/home/alice:/bin/bash\\n'\nexit 2\n",
        )],
        &[],
    )
    .await;
    assert_eq!(probed.code, Some(74));
    let stdout = String::from_utf8(probed.stdout.clone()).unwrap();
    // The listing streams out before its status is known; the missing
    // marker is what makes it unknown.
    assert!(stdout.contains("user 1001 alice"), "{stdout}");
    assert!(!stdout.contains(PROBE_END), "{stdout}");
    assert_eq!(probed_users(&probed), OtherUsers::Unknown);

    let r = rig().await;
    *r.host.probe.lock().unwrap() = Some(probed);
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    assert_eq!(review.others, OtherUsers::Unknown);
    assert!(review.others.shared());
    r.tokens
        .copy(&review.review, &r.web, AgentCli::Codex)
        .await
        .unwrap();
    let asked = r.consent.asked.lock().unwrap().clone();
    assert!(
        asked[0].contains("Warning: Tauminus could not tell whether other people use this host."),
        "{}",
        asked[0]
    );
    assert!(!asked[0].contains("found no other local accounts"));
}

/// The account probe under `sh` on this machine ends with its marker.
#[cfg(unix)]
#[tokio::test]
async fn the_probe_script_runs_under_sh() {
    let out = tokio::process::Command::new("/bin/sh")
        .args(["-c", PROBE, SCRIPT_NAME])
        .output()
        .await
        .unwrap();
    // Without a session database this machine's sessions are unknown.
    let sessions = SESSION_DATABASES
        .split(' ')
        .any(|db| std::fs::File::open(db).is_ok());
    if sessions {
        assert_eq!(out.status.code(), Some(0));
        assert!(matches!(parse_users(&out.stdout), OtherUsers::Known { .. }));
    } else {
        assert_eq!(out.status.code(), Some(74));
        assert_eq!(parse_users(&out.stdout), OtherUsers::Unknown);
    }
}

/// Where the probe looks for a session database, as [`PROBE`] spells it.
#[cfg(unix)]
const SESSION_DATABASES: &str = "/run/utmp /var/run/utmp /var/run/utx.active /var/adm/utmpx";

/// Runs the real probe under `sh` with `stubs` (name, script) ahead of
/// `PATH`, `env` set and `SSH_TTY` unset unless `env` sets it, on a host whose
/// session database exists (the stubbed `who` reads it). Standard input is
/// not a terminal, as on an SSH exec channel.
#[cfg(unix)]
async fn run_probe(stubs: &[(&str, &str)], env: &[(&str, &str)]) -> ExecOutput {
    let utmp = tempfile::NamedTempFile::new().unwrap();
    run_probe_with(stubs, env, utmp.path()).await
}

/// [`run_probe`] with the session database looked for at `utmp` alone.
#[cfg(unix)]
async fn run_probe_with(
    stubs: &[(&str, &str)],
    env: &[(&str, &str)],
    utmp: &std::path::Path,
) -> ExecOutput {
    use std::os::unix::fs::PermissionsExt as _;
    assert!(PROBE.contains(SESSION_DATABASES), "{PROBE}");
    let script = PROBE.replace(SESSION_DATABASES, utmp.to_str().unwrap());
    let bin = tempfile::tempdir().unwrap();
    for (name, script) in stubs {
        let path = bin.path().join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{script}")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::join_paths(
        std::iter::once(bin.path().to_owned())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let mut command = tokio::process::Command::new("/bin/sh");
    command
        .args(["-c", &script, SCRIPT_NAME])
        .env("PATH", path)
        .env_remove("SSH_TTY")
        .stdin(std::process::Stdio::null());
    for (name, value) in env {
        command.env(name, value);
    }
    let out = command.output().await.unwrap();
    ExecOutput {
        code: out.status.code(),
        stdout: out.stdout,
        ..ok(0, "")
    }
}

/// Reviews a copy whose probe printed `probed`, confirms it, and returns
/// what the review found and the question the native dialog asked.
#[cfg(unix)]
async fn confirmed_question(probed: ExecOutput) -> (OtherUsers, String) {
    let r = rig().await;
    *r.host.probe.lock().unwrap() = Some(probed);
    let review = r
        .tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    r.tokens
        .copy(&review.review, &r.web, AgentCli::Codex)
        .await
        .unwrap();
    let asked = r.consent.asked.lock().unwrap().clone();
    (review.others, asked[0].clone())
}

/// One login from the same address twice, as `who` lists it.
#[cfg(target_os = "linux")]
const SHARED_LOGIN: &[(&str, &str)] = &[
    (
        "who",
        "printf 'tester   pts/0        2026-12-11 10:00 (10.0.0.5)\\n'\nprintf 'tester   pts/1        2026-12-11 10:01 (10.0.0.5)\\n'\n",
    ),
    (
        "id",
        "case \"$1\" in -un) echo tester ;; *) echo 1000 ;; esac\n",
    ),
    (
        "getent",
        "printf 'tester:x:1000:1000::/home/tester:/bin/sh\\n'\n",
    ),
];

/// A `who` that fails leaves the host's sessions unknown, and the native
/// confirmation says the other users could not be determined (27-R9).
#[cfg(unix)]
#[tokio::test]
async fn a_failed_session_listing_warns_that_other_users_are_unknown() {
    let probed = run_probe(
        &[("who", "printf 'tester pts/0 2026-12-11 10:00\\n'\nexit 1\n")],
        &[],
    )
    .await;
    assert_eq!(probed.code, Some(74));
    let stdout = String::from_utf8(probed.stdout.clone()).unwrap();
    assert!(!stdout.contains(PROBE_END), "{stdout}");
    assert_eq!(probed_users(&probed), OtherUsers::Unknown);
    // No `who` at all is the same.
    let missing = run_probe(&[("who", "exit 127\n")], &[]).await;
    assert_eq!(probed_users(&missing), OtherUsers::Unknown);

    let (others, asked) = confirmed_question(probed).await;
    assert_eq!(others, OtherUsers::Unknown);
    assert!(
        asked.contains("Warning: Tauminus could not tell whether other people use this host."),
        "{asked}"
    );
    assert!(!asked.contains("found no other local accounts"), "{asked}");
}

/// Two sessions of one login from one address: the probe's own terminal
/// is left out, and the other session is warned about.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_second_session_from_the_callers_address_is_warned_about() {
    let probed = run_probe(SHARED_LOGIN, &[("SSH_TTY", "/dev/pts/0")]).await;
    assert_eq!(
        probed.code,
        Some(0),
        "{:?}",
        String::from_utf8_lossy(&probed.stdout)
    );
    let (others, asked) = confirmed_question(probed).await;
    assert_eq!(others, known(0, 1));
    assert!(
        asked.contains("Warning: your account has 1 other login session on this host. Anyone using it can read the token."),
        "{asked}"
    );
    assert!(!asked.contains("could not tell"), "{asked}");
}

/// The same two sessions when the probe has no terminal to name its own:
/// both count.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn sessions_count_when_the_callers_own_cannot_be_named() {
    let probed = run_probe(SHARED_LOGIN, &[]).await;
    assert_eq!(
        probed.code,
        Some(0),
        "{:?}",
        String::from_utf8_lossy(&probed.stdout)
    );
    let (others, asked) = confirmed_question(probed).await;
    assert_eq!(others, known(0, 2));
    assert!(
        asked.contains("Warning: your account has 2 other login sessions on this host. Anyone using them can read the token."),
        "{asked}"
    );
}

/// An account listing past the limit is cut on the host and reads as
/// unknown: the shell never holds the whole listing.
#[cfg(unix)]
#[tokio::test]
async fn an_oversized_account_listing_is_cut_on_the_host_and_unknown() {
    // The bound is in the script, and no listing is captured whole.
    assert!(
        PROBE.contains(&format!("head -c {}", LISTING_LIMIT + 1)),
        "{PROBE}"
    );
    assert!(PROBE.contains(&format!("max={LISTING_LIMIT}")), "{PROBE}");
    assert!(!PROBE.contains("accounts=$("), "{PROBE}");
    // About 3 MB of accounts.
    let probed = run_probe(
        &[(
            "getent",
            "yes 'person:x:1001:1001::/home/person:/bin/sh' | head -n 80000\n",
        )],
        &[],
    )
    .await;
    assert_eq!(probed.code, Some(74));
    assert!(
        probed.stdout.len() <= LISTING_LIMIT,
        "{}",
        probed.stdout.len()
    );
    assert!(!String::from_utf8_lossy(&probed.stdout).contains(PROBE_END));
    assert_eq!(probed_users(&probed), OtherUsers::Unknown);
    // A session listing past the limit is unknown as well.
    let sessions = run_probe(
        &[(
            "who",
            "yes 'person   pts/0        2026-12-11 10:00 (10.0.0.5)' | head -n 80000\n",
        )],
        &[],
    )
    .await;
    assert_eq!(sessions.code, Some(74));
    assert_eq!(probed_users(&sessions), OtherUsers::Unknown);
    // A producer that succeeds still overflows: the byte guard, not SIGPIPE,
    // refuses one byte past the limit.
    let listing = tempfile::NamedTempFile::new().unwrap();
    let line = "person:x:1001:1001::/home/person:/bin/sh\n";
    let mut text = line.repeat(LISTING_LIMIT / line.len() + 1);
    text.truncate(LISTING_LIMIT);
    text.replace_range(LISTING_LIMIT - 1.., "\n");
    std::fs::write(listing.path(), &text).unwrap();
    let cat = format!("cat '{}'\n", listing.path().display());
    let exact = run_probe(&[("getent", &cat)], &[]).await;
    assert_eq!(
        exact.code,
        Some(0),
        "a listing of exactly the limit is read"
    );
    text.insert(0, 'x');
    std::fs::write(listing.path(), &text).unwrap();
    let over = run_probe(&[("getent", &cat)], &[]).await;
    assert_eq!(over.code, Some(74));
    assert_eq!(probed_users(&over), OtherUsers::Unknown);
    // An empty account listing that claims success is unknown too.
    let empty = run_probe(&[("getent", "exit 0\n")], &[]).await;
    assert_eq!(empty.code, Some(74));
    assert_eq!(probed_users(&empty), OtherUsers::Unknown);
    // A listing just under the limit is read whole.
    let fits = run_probe(
        &[(
            "getent",
            "yes 'person:x:1001:1001::/home/person:/bin/sh' | head -n 1400\n",
        )],
        &[],
    )
    .await;
    assert_eq!(fits.code, Some(0));
}

/// A host that keeps no session database: `who` prints nothing and
/// succeeds, so the probe reports its sessions unknown.
#[cfg(unix)]
#[tokio::test]
async fn a_host_without_a_session_database_is_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let probed = run_probe_with(&[("who", "exit 0\n")], &[], &dir.path().join("no-utmp")).await;
    assert_eq!(probed.code, Some(74));
    let (others, asked) = confirmed_question(probed).await;
    assert_eq!(others, OtherUsers::Unknown);
    assert!(
        asked.contains("could not tell whether other people use this host"),
        "{asked}"
    );
}

/// A terminal name with characters outside a device name is ignored, so it
/// cannot add tagged lines or leave out a session.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_odd_terminal_name_leaves_out_no_session() {
    let probed = run_probe(SHARED_LOGIN, &[("SSH_TTY", "/dev/pts/0\nuser 0 root")]).await;
    let stdout = String::from_utf8_lossy(&probed.stdout).into_owned();
    assert!(!stdout.contains("tty "), "{stdout}");
    assert_eq!(probed_users(&probed), known(0, 2));
}

/// On this computer the probe runs without `SSH_TTY`, which the app may
/// have inherited from a session that ended; over SSH it is left alone.
#[tokio::test]
async fn the_local_probe_drops_an_inherited_ssh_tty() {
    let r = rig().await;
    r.tokens
        .review(HostRef::Local, AgentCli::Codex, &r.record)
        .await
        .unwrap();
    r.tokens
        .review(r.web.clone(), AgentCli::Codex, &r.record)
        .await
        .unwrap();
    let removed: Vec<bool> = r
        .host
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| request.env_remove.iter().any(|name| name == "SSH_TTY"))
        .collect();
    assert_eq!(removed, [true, false]);
}
