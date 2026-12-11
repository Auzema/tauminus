// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

use tauminus_app::agents::AgentError;
use tauminus_app::ports::{AgentTmuxCreated, CancelKey, FoundAgent, HelperLocator, InventoryError};
use tauminus_domain::{HostId, LaunchPane, PaneId, ProjectId, RuntimeId, RuntimeInstance};

use super::*;

/// The pane an agent was launched in, with a pid that follows its id.
fn launch_pane(id: u32) -> LaunchPane {
    LaunchPane {
        id: PaneId(id),
        pid: 5000 + id,
    }
}

/// An inventory that answers from a table.
#[derive(Default)]
struct Inventory {
    found: Mutex<HashMap<AgentCli, FoundAgent>>,
    broken: Mutex<Option<InventoryError>>,
}

impl AgentInventory for Inventory {
    fn find<'a>(
        &'a self,
        _host: &'a HostRef,
        cli: AgentCli,
    ) -> BoxFuture<'a, Result<Option<FoundAgent>, InventoryError>> {
        let broken = self.broken.lock().unwrap().clone();
        let found = self.found.lock().unwrap().get(&cli).cloned();
        Box::pin(async move { broken.map_or(Ok(found), Err) })
    }

    fn refresh<'a>(
        &'a self,
        host: &'a HostRef,
        cli: AgentCli,
    ) -> BoxFuture<'a, Result<Option<FoundAgent>, InventoryError>> {
        self.find(host, cli)
    }
}

/// What the host's tmux does: counts sessions up from `$1` like a server
/// does, and records what it was asked.
#[derive(Default)]
struct Tmux {
    login: Mutex<String>,
    next: AtomicU8,
    starts: Mutex<Vec<(HostRef, AgentTmuxStart)>>,
    keys: Mutex<Vec<(SessionKey, Option<LaunchPane>, CancelKey)>>,
    /// The launch key each cancel and each pane lookup carried.
    launches: Mutex<Vec<LaunchToken>>,
    pane_asks: Mutex<Vec<LaunchToken>>,
    answer: Mutex<Option<AgentRuntimeError>>,
    /// Makes the session on this host whatever host was asked.
    elsewhere: Mutex<Option<HostRef>>,
    /// Each SSH login lists only the sessions created on it.
    made: Mutex<Vec<(LaunchToken, AgentTmuxCreated, Option<String>)>>,
    /// The next starts make their session and answer that the reply is lost.
    lose_reply: Mutex<bool>,
    /// The host cannot be asked to look for a session.
    lookup_fails: Mutex<bool>,
    finds: Mutex<usize>,
    /// Looks for a session fail once this many have been answered.
    fail_finds_after: Mutex<Option<usize>>,
    /// Looks for a session wait here until released: a retry mid-lookup.
    hold_finds: Mutex<bool>,
    find_entered: tokio::sync::Notify,
    find_release: tokio::sync::Notify,
    /// Starts wait here after the host made the session, until released: a
    /// start with its request out.
    hold_starts: Mutex<bool>,
    start_entered: tokio::sync::Notify,
    start_release: tokio::sync::Notify,
}

impl Tmux {
    fn on_login(&self, host: &HostRef, binding: Option<&str>) -> bool {
        match host {
            HostRef::Local => binding.is_none(),
            HostRef::Saved(_) => Some(self.login.lock().unwrap().as_str()) == binding,
        }
    }
}

impl AgentTmux for Tmux {
    fn login_binding<'a>(
        &'a self,
        _host: &'a HostId,
    ) -> BoxFuture<'a, Result<String, AgentRuntimeError>> {
        Box::pin(async { Ok(self.login.lock().unwrap().clone()) })
    }

    fn start<'a>(
        &'a self,
        host: &'a HostRef,
        _link: Option<&'a AgentLink>,
        host_binding: Option<&'a str>,
        start: &'a AgentTmuxStart,
    ) -> BoxFuture<'a, Result<AgentTmuxCreated, AgentRuntimeError>> {
        if !self.on_login(host, host_binding)
            || start
                .checked_checkout
                .as_ref()
                .is_some_and(|checkout| checkout.host_binding() != host_binding)
        {
            return Box::pin(async { Err(AgentRuntimeError::Unavailable("login changed".into())) });
        }
        self.starts
            .lock()
            .unwrap()
            .push((host.clone(), start.clone()));
        let failed = self.answer.lock().unwrap().clone();
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let on = self
            .elsewhere
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| host.clone());
        let lost = *self.lose_reply.lock().unwrap();
        let session = start.session.clone();
        Box::pin(async move {
            if let Some(error) = failed {
                return Err(error);
            }
            let created = AgentTmuxCreated {
                key: SessionKey::new(
                    on,
                    RuntimeInstance::tmux(4242, 1_700_000_000),
                    RuntimeId::parse(&format!("${id}")).unwrap(),
                ),
                witness: 1_700_000_100,
                created_millis: 0,
                pane: Some(launch_pane(if start.worker_dispatch.is_some() {
                    u32::from(id) + 10
                } else {
                    7
                })),
            };
            self.made.lock().unwrap().push((
                session,
                created.clone(),
                host_binding.map(str::to_owned),
            ));
            if *self.hold_starts.lock().unwrap() {
                self.start_entered.notify_one();
                self.start_release.notified().await;
            }
            if lost {
                return Err(AgentRuntimeError::MayExist("reply lost".into()));
            }
            Ok(created)
        })
    }

    fn find<'a>(
        &'a self,
        host: &'a HostRef,
        _link: Option<&'a AgentLink>,
        host_binding: Option<&'a str>,
        checked_exec: bool,
        session: &'a LaunchToken,
        _agent: &'a LaunchToken,
    ) -> BoxFuture<'a, Result<Option<AgentTmuxCreated>, AgentRuntimeError>> {
        if !self.on_login(host, host_binding) {
            return Box::pin(async { Err(AgentRuntimeError::Unavailable("login changed".into())) });
        }
        if let Some((_, start)) = self
            .starts
            .lock()
            .unwrap()
            .iter()
            .find(|(_, start)| &start.session == session)
        {
            assert_eq!(checked_exec, start.checked_checkout.is_some());
        }
        let answered = {
            let mut finds = self.finds.lock().unwrap();
            *finds += 1;
            *finds - 1
        };
        let failed = *self.lookup_fails.lock().unwrap()
            || self
                .fail_finds_after
                .lock()
                .unwrap()
                .is_some_and(|after| answered >= after);
        let found = self
            .made
            .lock()
            .unwrap()
            .iter()
            .find(|(token, _, binding)| token == session && binding.as_deref() == host_binding)
            .map(|(_, created, _)| created.clone());
        Box::pin(async move {
            if *self.hold_finds.lock().unwrap() {
                self.find_entered.notify_one();
                self.find_release.notified().await;
            }
            if failed || !self.on_login(host, host_binding) {
                return Err(AgentRuntimeError::Unavailable("not connected".into()));
            }
            Ok(found)
        })
    }

    fn send_key<'a>(
        &'a self,
        session: &'a SessionKey,
        pane: Option<LaunchPane>,
        key: CancelKey,
        launch: &'a LaunchToken,
    ) -> BoxFuture<'a, Result<(), AgentRuntimeError>> {
        self.launches.lock().unwrap().push(launch.clone());
        self.keys.lock().unwrap().push((session.clone(), pane, key));
        let failed = self.answer.lock().unwrap().clone();
        Box::pin(async move { failed.map_or(Ok(()), Err) })
    }

    fn pane_of<'a>(
        &'a self,
        _session: &'a SessionKey,
        launch: &'a LaunchToken,
    ) -> BoxFuture<'a, Result<Option<LaunchPane>, AgentRuntimeError>> {
        self.pane_asks.lock().unwrap().push(launch.clone());
        Box::pin(async { Ok(Some(launch_pane(7))) })
    }
}

struct World {
    runtime: TmuxAgentRuntime,
    inventory: Arc<Inventory>,
    tmux: Arc<Tmux>,
}

/// Tokens count up from 1: `0101...` for the first, `0202...` for the second.
fn world() -> World {
    let inventory = Arc::new(Inventory::default());
    for (cli, path) in [
        (AgentCli::ClaudeCode, "/home/dev/.local/bin/claude"),
        (AgentCli::Codex, "/usr/bin/codex"),
        (AgentCli::OpenCode, "/usr/bin/opencode"),
    ] {
        inventory.found.lock().unwrap().insert(
            cli,
            FoundAgent {
                executable: path.into(),
                version: (cli == AgentCli::Codex).then(|| "0.143.0".into()),
            },
        );
    }
    let tmux = Arc::new(Tmux {
        login: Mutex::new("original-login".into()),
        ..Tmux::default()
    });
    let counter = AtomicU8::new(0);
    let runtime = TmuxAgentRuntime::with_entropy(
        Arc::clone(&inventory) as Arc<dyn AgentInventory>,
        Arc::clone(&tmux) as Arc<dyn AgentTmux>,
        move || Some([counter.fetch_add(1, Ordering::Relaxed) + 1; 16]),
    );
    World {
        runtime,
        inventory,
        tmux,
    }
}

fn web() -> HostRef {
    HostRef::Saved(HostId::parse("web-1").unwrap())
}

fn reviewed_codex(args: &[String]) -> tauminus_app::agents::ReviewedParentLaunch {
    tauminus_app::agents::ReviewedParentLaunch {
        cli: AgentCli::Codex,
        mode: AgentMode::Supervised,
        agent: FoundAgent {
            executable: "/usr/bin/codex".into(),
            version: Some("0.143.0".into()),
        },
        args: args.to_vec(),
    }
}

fn checked_checkout() -> tauminus_app::ports::CheckedAgentCheckout {
    tauminus_app::ports::CheckedAgentCheckout::for_test_directory("/srv/web")
        .with_test_binding("original-login")
}

fn start(cli: AgentCli, args: &[&str]) -> AgentStart {
    AgentStart {
        worker_dispatch: None,
        retry_binding: None,
        checked_checkout: None,
        guard: None,
        link: None,
        host: web(),
        cli,
        mode: AgentMode::Supervised,
        args: args.iter().map(|&a| a.to_owned()).collect(),
        folder: Some("/srv/web".into()),
        executable: None,
        resume: None,
        project: None,
        orchestration: None,
    }
}

/// A locator that knows the helper on the hosts it was told of.
struct Helpers(Mutex<Option<String>>);

impl HelperLocator for Helpers {
    fn path<'a>(&'a self, _host: &'a HostRef) -> BoxFuture<'a, Option<String>> {
        let path = self.0.lock().unwrap().clone();
        Box::pin(async move { path })
    }
}

/// A hook is planned only where the host's helper is known, by the helper's
/// absolute path and its `status` mode, and the reader watches the launch key
/// before the agent starts. Without the helper nothing is planned and nothing
/// is watched; a start that fails for good forgets its key.
#[tokio::test]
async fn a_status_hook_is_planned_only_where_the_helper_is_known() {
    let helper = Arc::new(Helpers(Mutex::new(None)));
    let watched = Watched::default();
    let world = world();
    let world = World {
        runtime: world.runtime.with_journal(
            Arc::clone(&helper) as Arc<dyn HelperLocator>,
            watched.clone(),
        ),
        ..world
    };
    let settings_of = |world: &World| {
        let starts = world.tmux.starts.lock().unwrap();
        let (_, last) = starts.last().unwrap();
        last.argv
            .iter()
            .position(|word| word == "--settings")
            .map(|at| last.argv[at + 1].clone())
    };
    // No helper known: no hook, nothing watched.
    let started = world
        .runtime
        .start(&start(AgentCli::ClaudeCode, &[]))
        .await
        .unwrap();
    assert_eq!(settings_of(&world), None);
    assert!(!watched.contains(&started.agent));

    // The helper is known: the hook runs it by path, in status mode, for the
    // events of the journal, and the key is watched.
    *helper.0.lock().unwrap() = Some("/home/dev/.local/bin/tauminus-guard".into());
    let started = world
        .runtime
        .start(&start(AgentCli::ClaudeCode, &["--more"]))
        .await
        .unwrap();
    let settings = settings_of(&world).expect("a hook is planned");
    assert!(
        settings.contains("'/home/dev/.local/bin/tauminus-guard' 'status'"),
        "{settings}"
    );
    assert!(watched.contains(&started.agent));

    // A start the host refused for good forgets its key.
    *world.tmux.answer.lock().unwrap() = Some(AgentRuntimeError::Failed("no".into()));
    let refused = world
        .runtime
        .start(&start(AgentCli::ClaudeCode, &["--other"]))
        .await;
    assert!(refused.is_err());
    let keys: Vec<LaunchToken> = world
        .tmux
        .starts
        .lock()
        .unwrap()
        .last()
        .map(|(_, start)| vec![start.agent.clone()])
        .unwrap();
    assert!(!watched.contains(&keys[0]), "a failed start is not watched");
}

/// A helper path that is not absolute and plain is refused before anything is
/// planned or sent: no hook found through a PATH, nothing watched, no session.
#[tokio::test]
async fn a_helper_path_that_is_not_absolute_and_plain_plans_no_hook_and_starts_nothing() {
    let helper = Arc::new(Helpers(Mutex::new(None)));
    let watched = Watched::default();
    let world = world();
    let world = World {
        runtime: world.runtime.with_journal(
            Arc::clone(&helper) as Arc<dyn HelperLocator>,
            watched.clone(),
        ),
        ..world
    };
    for bad in [
        "tauminus-guard",
        "./tauminus-guard",
        "~/bin/tauminus-guard",
        "/opt/my tools/tauminus-guard",
        "/opt/guard;",
        "/opt/a\nb/guard",
        "",
    ] {
        *helper.0.lock().unwrap() = Some(bad.to_owned());
        let refused = world.runtime.start(&start(AgentCli::ClaudeCode, &[])).await;
        assert!(
            matches!(refused, Err(AgentRuntimeError::Failed(_))),
            "{bad:?}: {refused:?}"
        );
    }
    assert!(
        world.tmux.starts.lock().unwrap().is_empty(),
        "nothing was sent"
    );
}

#[tokio::test]
async fn a_start_passes_the_plan_as_words_and_answers_with_the_key_the_host_gave() {
    let world = world();
    // Words a shell or tmux would read as more than one: they stay one each.
    let args = ["--model", "opus 4; rm -rf /", "$(touch x)", "it's", "*", ""];
    let started = world
        .runtime
        .start(&start(AgentCli::ClaudeCode, &args))
        .await
        .unwrap();

    let starts = world.tmux.starts.lock().unwrap();
    let [(host, sent)] = starts.as_slice() else {
        panic!("one start expected, got {starts:?}");
    };
    assert_eq!(host, &web());
    // The third random draw is the conversation's UUID, with the version and
    // variant bits of a version 4 UUID set on it.
    let conversation = "03030303-0303-4303-8303-030303030303";
    let mut planned = vec![
        "/home/dev/.local/bin/claude",
        "--permission-mode",
        "default",
        "--session-id",
        conversation,
    ];
    planned.extend(args);
    assert_eq!(sent.argv, planned);
    assert_eq!(
        started.conversation.as_ref().map(AgentRef::as_str),
        Some(conversation)
    );
    assert_eq!(sent.folder.as_deref(), Some("/srv/web"));
    // The tokens are the ones the launch carries, and the name is a label
    // made from the session's.
    assert_eq!(sent.agent.as_str(), "01".repeat(16));
    // The session records which CLI it runs, by id, for a later run of the app.
    assert_eq!(sent.cli, AgentCli::ClaudeCode);
    assert_eq!(sent.session.as_str(), "02".repeat(16));
    assert_eq!(sent.name.as_str(), "tauminus-agent-02020202");
    // The key is the host's: its server and the id it gave, not the name.
    assert_eq!(started.agent, sent.agent);
    // The pane the host made the agent's is kept for the cancel.
    assert_eq!(started.pane, Some(launch_pane(7)));
    assert_eq!(started.key.runtime_id.as_str(), "$1");
    assert_eq!(started.key.instance.as_str(), "tmux:4242:1700000000");
    assert_eq!(started.key.host, web());
}

#[tokio::test]
async fn codex_without_verified_thread_permissions_is_refused_before_tmux_starts() {
    let world = world();
    for version in ["0.149.0", "0.172.0", "0.174.0"] {
        world
            .inventory
            .found
            .lock()
            .unwrap()
            .get_mut(&AgentCli::Codex)
            .unwrap()
            .version = Some(version.into());
        let mut resume = start(AgentCli::Codex, &[]);
        resume.resume = Some(AgentRef::parse("11111111-1111-4111-8111-111111111111").unwrap());
        for request in [
            start(AgentCli::Codex, &[]),
            start(AgentCli::Codex, &["--no-daemon"]),
            resume,
        ] {
            let result = world.runtime.start(&request).await;
            assert!(
                matches!(&result, Err(AgentRuntimeError::Unavailable(why)) if why.contains("Host tools")),
                "{result:?}"
            );
        }
    }
    assert!(world.tmux.starts.lock().unwrap().is_empty());
    let runtime = world.runtime.with_journal(
        Arc::new(Helpers(Mutex::new(Some("/verified/helper".into())))),
        Watched::default(),
    );
    for args in [
        &["--no-daemon"][..],
        &["app"],
        &["--config", "approval_policy=never"],
    ] {
        assert!(runtime.start(&start(AgentCli::Codex, args)).await.is_err());
    }
    assert!(world.tmux.starts.lock().unwrap().is_empty());
    let args = ["--model", "o3", "resume", "weekly planning", "--", "app"];
    runtime.start(&start(AgentCli::Codex, &args)).await.unwrap();
    let starts = world.tmux.starts.lock().unwrap();
    let mut expected = vec![
        "/verified/helper",
        "codex-supervised",
        "--codex",
        "/usr/bin/codex",
        "--",
    ];
    expected.extend(args);
    assert_eq!(starts[0].1.argv, expected);
}

#[tokio::test]
async fn the_guarded_runtime_requires_codex_and_a_verified_helper() {
    let world = world();
    let paths = tauminus_app::ports::GuardSession {
        socket: "/guard/broker.sock".into(),
        spool: "/guard/denials.jsonl".into(),
    };
    let mut request = start(AgentCli::Codex, &[]);
    request.guard = Some(paths);
    let error = world.runtime.start(&request).await.unwrap_err();
    assert!(matches!(error, AgentRuntimeError::Unavailable(reason) if reason.contains("helper")));
    let runtime = world.runtime.with_journal(
        Arc::new(Helpers(Mutex::new(Some("/usr/bin/tauminus-guard".into())))),
        Watched::default(),
    );
    request.cli = AgentCli::OpenCode;
    assert!(matches!(
        runtime.start(&request).await,
        Err(AgentRuntimeError::Unavailable(_))
    ));
    assert!(world.tmux.starts.lock().unwrap().is_empty());

    request.cli = AgentCli::Codex;
    world
        .inventory
        .found
        .lock()
        .unwrap()
        .get_mut(&AgentCli::Codex)
        .unwrap()
        .version = Some("0.172.0".into());
    let started = runtime.start(&request).await.unwrap();
    let starts = world.tmux.starts.lock().unwrap();
    assert_eq!(
        starts[0].1.argv[0..3],
        ["/usr/bin/tauminus-guard", "codex", "--socket"]
    );
    assert_eq!(started.session.as_ref(), Some(&starts[0].1.session));
}

#[tokio::test]
async fn two_starts_of_one_agent_are_two_sessions_with_their_own_tokens() {
    let world = world();
    let first = world
        .runtime
        .start(&start(AgentCli::Codex, &[]))
        .await
        .unwrap();
    let second = world
        .runtime
        .start(&start(AgentCli::Codex, &[]))
        .await
        .unwrap();
    assert_ne!(first.key, second.key);
    assert_ne!(first.agent, second.agent);
    let starts = world.tmux.starts.lock().unwrap();
    assert_ne!(starts[0].1.name, starts[1].1.name);
    assert_ne!(starts[0].1.session, starts[1].1.session);
}

#[tokio::test]
async fn an_argument_that_turns_approvals_off_starts_nothing() {
    let world = world();
    for (cli, args) in [
        (
            AgentCli::ClaudeCode,
            &["--dangerously-skip-permissions"][..],
        ),
        (AgentCli::ClaudeCode, &["--permission-mode", "plan"]),
        (AgentCli::Codex, &["--yolo"]),
        (AgentCli::Codex, &["-c", "approval_policy=never"]),
    ] {
        let error = world.runtime.start(&start(cli, args)).await.unwrap_err();
        assert!(matches!(error, AgentRuntimeError::Failed(_)), "{error:?}");
    }
    assert!(world.tmux.starts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_agent_the_host_lacks_or_an_inventory_that_cannot_say_is_unavailable() {
    let world = world();
    let error = world
        .runtime
        .start(&start(AgentCli::GeminiCli, &[]))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        AgentRuntimeError::Unavailable("Gemini CLI is not installed on this host".into())
    );
    *world.inventory.broken.lock().unwrap() = Some(InventoryError("never checked".into()));
    let error = world
        .runtime
        .start(&start(AgentCli::Codex, &[]))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, AgentRuntimeError::Unavailable(why) if why.contains("never checked")),
        "{error:?}"
    );
    assert!(world.tmux.starts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_custom_command_runs_the_executable_the_user_gave() {
    let world = world();
    let mut request = start(AgentCli::Custom, &["--flag"]);
    request.executable = Some("/opt/agent/run".into());
    world.runtime.start(&request).await.unwrap();
    assert_eq!(
        world.tmux.starts.lock().unwrap()[0].1.argv,
        ["/opt/agent/run", "--flag"]
    );
}

#[tokio::test]
async fn what_the_host_cannot_do_reaches_the_caller_as_it_is() {
    let world = world();
    for error in [
        AgentRuntimeError::Unavailable("the host is not connected".into()),
        AgentRuntimeError::Failed("tmux did not create the session".into()),
    ] {
        *world.tmux.answer.lock().unwrap() = Some(error.clone());
        assert_eq!(
            world
                .runtime
                .start(&start(AgentCli::Codex, &[]))
                .await
                .unwrap_err(),
            error
        );
    }
}

#[tokio::test]
async fn a_session_the_host_made_elsewhere_is_never_taken_for_this_one_and_never_ended() {
    let world = world();
    *world.tmux.elsewhere.lock().unwrap() = Some(HostRef::Saved(HostId::parse("db-1").unwrap()));
    let error = world
        .runtime
        .start(&start(AgentCli::Codex, &[]))
        .await
        .unwrap_err();
    // The start is in doubt, not failed: the session exists, it is not ended,
    // and its entry stays for the retry.
    assert!(matches!(error, AgentRuntimeError::MayExist(_)), "{error:?}");
    assert_eq!(world.runtime.registry().entries.len(), 1);
}

#[tokio::test]
async fn without_random_numbers_or_with_a_repeated_one_nothing_starts() {
    let tmux = Arc::new(Tmux::default());
    let inventory = Arc::new(Inventory::default());
    for entropy in [
        Box::new(|| None) as Box<dyn Fn() -> Option<[u8; 16]> + Send + Sync>,
        Box::new(|| Some([7; 16])),
    ] {
        let runtime = TmuxAgentRuntime::with_entropy(
            Arc::clone(&inventory) as Arc<dyn AgentInventory>,
            Arc::clone(&tmux) as Arc<dyn AgentTmux>,
            entropy,
        );
        let error = runtime
            .start(&start(AgentCli::Codex, &[]))
            .await
            .unwrap_err();
        assert!(matches!(error, AgentRuntimeError::Failed(_)), "{error:?}");
    }
    assert!(tmux.starts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_resume_names_the_conversation_for_the_agents_that_take_one() {
    let world = world();
    let uuid = "11111111-1111-4111-8111-111111111111";
    let id = AgentRef::parse(uuid).unwrap();
    for (cli, words) in [
        (AgentCli::ClaudeCode, ["--resume", uuid]),
        (AgentCli::Codex, ["resume", uuid]),
    ] {
        let mut request = start(cli, &[]);
        request.resume = Some(id.clone());
        let started = world.runtime.start(&request).await.unwrap();
        let starts = world.tmux.starts.lock().unwrap();
        let argv = &starts.last().unwrap().1.argv;
        assert_eq!(&argv[argv.len() - 2..], words, "{cli}");
        // A resume gives the conversation no new id, and names the old one.
        assert!(!argv.iter().any(|word| word == "--session-id"), "{cli}");
        assert_eq!(started.conversation, Some(id.clone()), "{cli}");
    }
    let before = world.tmux.starts.lock().unwrap().len();
    // An agent with no resume starts nothing: a new conversation is not a
    // resumed one.
    let mut request = start(AgentCli::OpenCode, &[]);
    request.resume = Some(id);
    assert!(matches!(
        world.runtime.start(&request).await,
        Err(AgentRuntimeError::Unavailable(_))
    ));
    // An id that reads as a flag, or that is not a UUID for the agent that
    // resumes by UUID, never reaches the command line.
    for bad in [
        "--dangerously-skip-permissions",
        "abc-123",
        "11111111-1111-4111-8111-11111111111",
        "11111111-1111-4111-8111-1111111111111",
        "11111111-1111-4111-8111-11111111111G",
        "11111111-1111-4111-8111-11111111111A",
        "11111111-1111-4111-8111-111111111111; rm -rf /",
        "$(touch x)",
    ] {
        let mut request = start(AgentCli::ClaudeCode, &[]);
        request.resume = Some(AgentRef::parse(bad).unwrap());
        assert!(
            matches!(
                world.runtime.start(&request).await,
                Err(AgentRuntimeError::Failed(_))
            ),
            "{bad}"
        );
    }
    assert_eq!(world.tmux.starts.lock().unwrap().len(), before);
}

#[tokio::test]
async fn foreground_and_tmux_launches_record_the_conversation_their_arguments_select() {
    let uuid = "11111111-1111-4111-8111-111111111111";
    for (cli, args, expected) in [
        (AgentCli::ClaudeCode, vec!["--resume", uuid], Some(uuid)),
        (AgentCli::ClaudeCode, vec!["-r", uuid], Some(uuid)),
        (AgentCli::Codex, vec!["resume", uuid], Some(uuid)),
        (AgentCli::ClaudeCode, vec!["--continue"], None),
        (
            AgentCli::ClaudeCode,
            vec!["--resume", "weekly planning"],
            None,
        ),
        (
            AgentCli::ClaudeCode,
            vec!["--resume", uuid, "--fork-session"],
            None,
        ),
        (AgentCli::ClaudeCode, vec!["--no-session-persistence"], None),
        (AgentCli::Codex, vec!["resume", "--last"], None),
        (AgentCli::Codex, vec!["resume", "weekly planning"], None),
    ] {
        let world = world();
        let request = start(cli, &args);
        let foreground = plain_conversation(cli, &request.args).unwrap();
        assert_eq!(foreground.new_id(), None);
        assert_eq!(
            foreground.reference().as_ref().map(AgentRef::as_str),
            expected
        );
        let tmux = world.runtime.start(&request).await.unwrap();
        assert_eq!(tmux.conversation.as_ref().map(AgentRef::as_str), expected);
        let launches = world.tmux.starts.lock().unwrap();
        let received = &launches[0].1.argv;
        assert!(!received.iter().any(|arg| arg == "--session-id"));
        assert!(received.ends_with(&request.args));
    }
}

/// Claude Code's new conversation gets a UUID the launch chose; the others
/// give none, since nothing verified says what theirs will be.
#[tokio::test]
async fn only_a_new_claude_code_conversation_gets_an_id_at_launch() {
    let world = world();
    for cli in [AgentCli::Codex, AgentCli::OpenCode] {
        let started = world.runtime.start(&start(cli, &[])).await.unwrap();
        assert_eq!(started.conversation, None, "{cli}");
        let starts = world.tmux.starts.lock().unwrap();
        assert!(
            !starts
                .last()
                .unwrap()
                .1
                .argv
                .iter()
                .any(|w| w == "--session-id")
        );
    }
    let first = world
        .runtime
        .start(&start(AgentCli::ClaudeCode, &[]))
        .await
        .unwrap();
    let second = world
        .runtime
        .start(&start(AgentCli::ClaudeCode, &[]))
        .await
        .unwrap();
    let (first, second) = (first.conversation.unwrap(), second.conversation.unwrap());
    assert_ne!(first, second);
    for id in [first, second] {
        assert!(is_conversation_uuid(id.as_str()));
        // Version 4, variant 1.
        assert_eq!(&id.as_str()[14..15], "4");
        assert!(matches!(&id.as_str()[19..20], "8" | "9" | "a" | "b"));
    }
    // A user argument cannot set the id: the launch's own would be undone.
    let error = world
        .runtime
        .start(&start(AgentCli::ClaudeCode, &["--session-id", "x"]))
        .await;
    assert!(
        matches!(error, Err(AgentRuntimeError::Failed(_))),
        "{error:?}"
    );
}

fn key() -> SessionKey {
    SessionKey::new(
        web(),
        RuntimeInstance::tmux(4242, 1_700_000_000),
        RuntimeId::parse("$3").unwrap(),
    )
}

#[tokio::test]
async fn a_cancel_sends_escape_by_the_key_to_the_agents_that_stop_on_it() {
    let world = world();
    for cli in [
        AgentCli::ClaudeCode,
        AgentCli::Codex,
        AgentCli::OpenCode,
        AgentCli::GeminiCli,
    ] {
        world
            .runtime
            .cancel(&key(), Some(cli), Some(launch_pane(7)), Some(&token_of(1)))
            .await
            .unwrap();
    }
    let keys = world.tmux.keys.lock().unwrap();
    assert_eq!(keys.len(), 4);
    // Each key goes to the pane the start gave, and to that session only.
    assert!(
        keys.iter()
            .all(|(session, pane, key)| session == &self::key()
                && *pane == Some(launch_pane(7))
                && *key == CancelKey::Escape)
    );
}

#[tokio::test]
async fn a_cancel_of_an_agent_with_no_known_cancel_key_sends_nothing() {
    let world = world();
    for cli in [Some(AgentCli::Custom), None] {
        assert!(matches!(
            world
                .runtime
                .cancel(&key(), cli, Some(launch_pane(7)), Some(&token_of(1)))
                .await,
            Err(AgentRuntimeError::Unavailable(_))
        ));
    }
    assert!(world.tmux.keys.lock().unwrap().is_empty());
    // A session that no CLI was recorded for says why: an earlier version
    // started it.
    let Err(AgentRuntimeError::Unavailable(why)) = world
        .runtime
        .cancel(&key(), None, Some(launch_pane(7)), Some(&token_of(1)))
        .await
    else {
        panic!("a cancel with no CLI is unavailable");
    };
    assert!(why.contains("earlier version"), "{why}");
}

#[tokio::test]
async fn a_cancel_of_a_session_the_host_no_longer_holds_is_not_found() {
    let world = world();
    *world.tmux.answer.lock().unwrap() = Some(AgentRuntimeError::NotFound);
    assert_eq!(
        world
            .runtime
            .cancel(
                &key(),
                Some(AgentCli::ClaudeCode),
                Some(launch_pane(7)),
                Some(&token_of(1)),
            )
            .await,
        Err(AgentRuntimeError::NotFound)
    );
}

/// The case the review named: tmux starts the agent, the reply is lost and the
/// lookup fails. A retry must settle that start before it starts another.
#[tokio::test]
async fn a_lost_reply_with_a_failed_lookup_is_settled_by_the_retry_and_starts_one_agent() {
    let world = world();
    *world.tmux.lose_reply.lock().unwrap() = true;
    *world.tmux.lookup_fails.lock().unwrap() = true;
    let first = world.runtime.start(&start(AgentCli::Codex, &[])).await;
    assert!(
        matches!(first, Err(AgentRuntimeError::MayExist(_))),
        "{first:?}"
    );
    assert_eq!(world.tmux.starts.lock().unwrap().len(), 1);

    // The host still cannot be asked: nothing is started, and it says so.
    let again = world.runtime.start(&start(AgentCli::Codex, &[])).await;
    assert!(
        matches!(again, Err(AgentRuntimeError::MayExist(_))),
        "{again:?}"
    );
    assert_eq!(world.tmux.starts.lock().unwrap().len(), 1);

    // The link is back: the retry finds the session by the first attempt's
    // token and adopts it, with that attempt's launch key.
    *world.tmux.lookup_fails.lock().unwrap() = false;
    *world.tmux.lose_reply.lock().unwrap() = false;
    let adopted = world
        .runtime
        .start(&start(AgentCli::Codex, &[]))
        .await
        .unwrap();
    {
        let starts = world.tmux.starts.lock().unwrap();
        assert_eq!(starts.len(), 1, "exactly one agent was started");
        assert_eq!(adopted.agent, starts[0].1.agent);
    }
    assert_eq!(adopted.key.runtime_id.as_str(), "$1");
    assert_eq!(adopted.pane, Some(launch_pane(7)));

    // The attempt is settled: the next start is a new one.
    let next = world
        .runtime
        .start(&start(AgentCli::Codex, &[]))
        .await
        .unwrap();
    assert_ne!(next.key, adopted.key);
    assert_eq!(world.tmux.starts.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_retry_whose_listing_finds_no_session_starts_fresh_and_drops_the_attempt() {
    let world = world();
    *world.tmux.lose_reply.lock().unwrap() = true;
    *world.tmux.lookup_fails.lock().unwrap() = true;
    assert!(
        world
            .runtime
            .start(&start(AgentCli::Codex, &[]))
            .await
            .is_err()
    );
    // The session never existed: the host lists and none carries the token.
    world.tmux.made.lock().unwrap().clear();
    *world.tmux.lookup_fails.lock().unwrap() = false;
    *world.tmux.lose_reply.lock().unwrap() = false;
    let started = world
        .runtime
        .start(&start(AgentCli::Codex, &[]))
        .await
        .unwrap();
    let starts = world.tmux.starts.lock().unwrap();
    assert_eq!(starts.len(), 2);
    assert_ne!(starts[0].1.session, starts[1].1.session);
    assert_eq!(started.agent, starts[1].1.agent);
    assert!(world.runtime.registry().entries.is_empty());
}

#[tokio::test]
async fn an_unenforceable_mode_cannot_start_resume_or_adopt_a_saved_host_process() {
    let world = world();
    let mut request = start(AgentCli::ClaudeCode, &[]);
    *world.tmux.lose_reply.lock().unwrap() = true;
    *world.tmux.lookup_fails.lock().unwrap() = true;
    assert!(world.runtime.start(&request).await.is_err());
    *world.tmux.lose_reply.lock().unwrap() = false;
    *world.tmux.lookup_fails.lock().unwrap() = false;
    request.mode = AgentMode::FullAccess;
    for resume in [None, Some(AgentRef::parse("previous").unwrap())] {
        request.resume = resume;
        let error = world.runtime.start(&request).await.unwrap_err();
        assert!(error.to_string().contains("cannot enforce"));
        assert_eq!(world.tmux.starts.lock().unwrap().len(), 1);
        assert_eq!(world.runtime.registry().entries.len(), 1);
    }
    request.resume = None;
    request.mode = AgentMode::Supervised;
    let adopted = world.runtime.start(&request).await.unwrap();
    assert_eq!(adopted.mode, Some(request.mode));
    assert_eq!(world.tmux.starts.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_local_retry_with_different_mode_cannot_adopt_another_process() {
    let world = world();
    let mut request = start(AgentCli::ClaudeCode, &[]);
    request.host = HostRef::Local;
    *world.tmux.lose_reply.lock().unwrap() = true;
    *world.tmux.lookup_fails.lock().unwrap() = true;
    assert!(world.runtime.start(&request).await.is_err());
    *world.tmux.lose_reply.lock().unwrap() = false;
    *world.tmux.lookup_fails.lock().unwrap() = false;
    request.mode = AgentMode::FullAccess;
    let second = world.runtime.start(&request).await.unwrap();
    let original = world
        .runtime
        .reconcile_one(&HostRef::Local, None)
        .await
        .unwrap()
        .unwrap();
    let calls = world.tmux.starts.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_ne!(original.started.agent, second.agent);
    assert_eq!(original.started.agent, calls[0].1.agent);
    assert_eq!(original.started.mode, Some(AgentMode::Supervised));
    assert_eq!(second.agent, calls[1].1.agent);
    assert_eq!(second.mode, Some(AgentMode::FullAccess));
}

#[tokio::test]
async fn a_parent_requires_the_reviewed_executable_arguments_and_an_enforced_mode() {
    use tauminus_app::agents::OrchestrationStart;
    use tauminus_app::ports::AgentOrchestration::Parent;

    let world = world();
    let mut parent = start(AgentCli::Codex, &["--model", "reviewed"]);
    let launch = reviewed_codex(&parent.args);
    let approved = |launch| {
        Some(Parent(OrchestrationStart {
            reviewed_launch: Some(launch),
            host_binding: Some("original-login".into()),
            ..OrchestrationStart::default()
        }))
    };
    parent.checked_checkout = Some(checked_checkout());
    parent.orchestration = approved(launch.clone());
    let mut different_args = parent.clone();
    different_args.args[1] = "changed".into();
    assert!(
        world
            .runtime
            .start(&different_args)
            .await
            .unwrap_err()
            .to_string()
            .contains("changed")
    );
    let installed = |cli, program: &str, version| {
        world.inventory.found.lock().unwrap().insert(
            cli,
            FoundAgent {
                executable: program.to_owned(),
                version,
            },
        );
    };
    installed(
        AgentCli::Codex,
        "/opt/other/codex",
        launch.agent.version.clone(),
    );
    assert!(
        world
            .runtime
            .start(&parent)
            .await
            .unwrap_err()
            .to_string()
            .contains("changed")
    );
    let mut unenforced = parent.clone();
    unenforced.cli = AgentCli::OpenCode;
    let mut review = launch.clone();
    review.cli = AgentCli::OpenCode;
    review.agent = FoundAgent {
        executable: "/usr/bin/opencode".into(),
        version: None,
    };
    unenforced.orchestration = approved(review);
    assert!(
        world
            .runtime
            .start(&unenforced)
            .await
            .unwrap_err()
            .to_string()
            .contains("cannot enforce")
    );
    assert!(world.tmux.starts.lock().unwrap().is_empty());
    installed(
        AgentCli::Codex,
        &launch.agent.executable,
        launch.agent.version,
    );
    assert_eq!(
        world.runtime.start(&parent).await.unwrap().mode,
        Some(AgentMode::Supervised)
    );
}

#[tokio::test]
async fn a_supervised_worker_requires_enforced_approval_before_tmux_starts() {
    let world = world();
    let mut ordinary = start(AgentCli::Custom, &[]);
    ordinary.executable = Some("/usr/bin/true".into());
    let parent = world.runtime.start(&ordinary).await.unwrap();
    let mut worker = ordinary;
    worker.orchestration = Some(tauminus_app::ports::AgentOrchestration::Worker(parent.key));
    let error = world.runtime.start(&worker).await.unwrap_err();
    assert!(error.to_string().contains("cannot enforce"));
    assert_eq!(world.tmux.starts.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn an_unconfirmed_start_is_not_taken_for_another_kind_of_start() {
    let world = world();
    *world.tmux.lose_reply.lock().unwrap() = true;
    *world.tmux.lookup_fails.lock().unwrap() = true;
    assert!(
        world
            .runtime
            .start(&start(AgentCli::Codex, &[]))
            .await
            .is_err()
    );
    *world.tmux.lose_reply.lock().unwrap() = false;
    // Another agent, other arguments and another folder are other starts: they
    // start without asking about the first, which stays unsettled.
    world
        .runtime
        .start(&start(AgentCli::ClaudeCode, &[]))
        .await
        .unwrap();
    world
        .runtime
        .start(&start(AgentCli::Codex, &["--model", "x"]))
        .await
        .unwrap();
    let mut elsewhere = start(AgentCli::Codex, &[]);
    elsewhere.folder = Some("/srv/other".into());
    world.runtime.start(&elsewhere).await.unwrap();
    assert_eq!(world.tmux.starts.lock().unwrap().len(), 4);
    assert_eq!(*world.tmux.finds.lock().unwrap(), 0);
    assert_eq!(world.runtime.registry().entries.len(), 1);
}

#[tokio::test]
async fn the_unconfirmed_starts_are_bounded_and_a_removed_host_drops_its_own() {
    let world = world();
    *world.tmux.lose_reply.lock().unwrap() = true;
    *world.tmux.lookup_fails.lock().unwrap() = true;
    for n in 0..MAX_PENDING {
        let flag = format!("--n{n}");
        let error = world.runtime.start(&start(AgentCli::Codex, &[&flag])).await;
        assert!(matches!(error, Err(AgentRuntimeError::MayExist(_))));
    }
    let before = world.tmux.starts.lock().unwrap().len();
    let refused = world
        .runtime
        .start(&start(AgentCli::Codex, &["--more"]))
        .await;
    assert!(
        matches!(refused, Err(AgentRuntimeError::Full { .. })),
        "{refused:?}"
    );
    assert_eq!(world.tmux.starts.lock().unwrap().len(), before);

    world
        .runtime
        .host_removed(&HostRef::Saved(HostId::parse("db-9").unwrap()));
    assert_eq!(world.runtime.registry().entries.len(), MAX_PENDING);
    world.runtime.host_removed(&web());
    assert!(world.runtime.registry().entries.is_empty());
}

/// Two starts at the cap at once: the first reconcile claims an entry and is
/// still looking, so the second finds none to take. Its refusal says that
/// another start is settling the host's starts and to try again, not that the
/// host cannot be asked; and once the first has settled, the same start goes
/// on.
#[tokio::test]
async fn a_start_at_the_cap_beside_a_reconcile_in_progress_says_to_try_again() {
    let world = world();
    *world.tmux.lose_reply.lock().unwrap() = true;
    *world.tmux.lookup_fails.lock().unwrap() = true;
    for n in 0..MAX_PENDING {
        let flag = format!("--n{n}");
        let error = world.runtime.start(&start(AgentCli::Codex, &[&flag])).await;
        assert!(matches!(error, Err(AgentRuntimeError::MayExist(_))));
    }
    *world.tmux.lose_reply.lock().unwrap() = false;
    *world.tmux.lookup_fails.lock().unwrap() = false;
    *world.tmux.hold_finds.lock().unwrap() = true;
    let host = web();
    let reconcile = world.runtime.reconcile_one(&host, None);
    let second = async {
        // The reconcile has claimed its entry and waits for the host.
        world.tmux.find_entered.notified().await;
        let refused = world
            .runtime
            .start(&start(AgentCli::Codex, &["--more"]))
            .await;
        *world.tmux.hold_finds.lock().unwrap() = false;
        world.tmux.find_release.notify_one();
        refused
    };
    let (settled, refused) = tokio::join!(reconcile, second);
    assert!(matches!(settled, Ok(Some(_))), "{settled:?}");
    assert!(
        matches!(&refused, Err(AgentRuntimeError::Full { reason: why, .. })
            if why.contains("another start is settling") && why.contains("try again")
                && !why.contains("none could be settled")),
        "{refused:?}"
    );
    // The other reconcile is done: the entry it settled made room.
    let started = world
        .runtime
        .start(&start(AgentCli::Codex, &["--more"]))
        .await;
    assert!(started.is_ok(), "{started:?}");
}

/// The use case over the runtime and the fake host, for the tests of the cap.
fn use_case(world: World) -> (tauminus_app::agents::AgentSessions, Arc<Tmux>) {
    use tauminus_app::agents::AgentSessions;
    use tauminus_app::{SessionConfig, SessionManager};
    use tauminus_domain::agent_status::HostTime;
    let tmux = Arc::clone(&world.tmux);
    let sessions = AgentSessions::new(
        Arc::new(world.runtime),
        Arc::new(SessionManager::new(SessionConfig::default())),
        || HostTime(1),
    );
    (sessions, tmux)
}

fn request_with(flag: &str) -> tauminus_app::agents::StartRequest {
    tauminus_app::agents::StartRequest {
        args: vec![flag.to_owned()],
        project: Some(ProjectId::parse("shop").unwrap()),
        ..request()
    }
}

#[tokio::test]
async fn a_retry_cannot_give_a_recovered_run_another_projects_grant() {
    use tauminus_app::agents::OrchestrationStart;

    let (sessions, tmux) = use_case(world());
    let original = request_with("--model=default");
    *tmux.lose_reply.lock().unwrap() = true;
    *tmux.lookup_fails.lock().unwrap() = true;
    assert!(matches!(
        sessions.start(original.clone()).await,
        Err(AgentError::Runtime(AgentRuntimeError::MayExist(_)))
    ));
    let original_key = tmux.made.lock().unwrap()[0].1.key.clone();
    *tmux.lose_reply.lock().unwrap() = false;
    *tmux.lookup_fails.lock().unwrap() = false;

    for changed in [
        tauminus_app::agents::StartRequest {
            orchestration: Some(OrchestrationStart {
                reviewed_launch: Some(reviewed_codex(&original.args)),
                host_binding: Some("original-login".into()),
                ..OrchestrationStart::default()
            }),
            ..original.clone()
        },
        tauminus_app::agents::StartRequest {
            project: Some(ProjectId::parse("library").unwrap()),
            ..original.clone()
        },
    ] {
        let checked = changed.orchestration.as_ref().map(|_| checked_checkout());
        assert_ne!(
            sessions
                .start_in_checkout(changed, None, checked)
                .await
                .unwrap(),
            original_key
        );
        assert!(sessions.orchestration_grant(&original_key).is_none());
    }
    let recovered = sessions.start(original.clone()).await.unwrap();
    assert_eq!(recovered, original_key);
    assert_eq!(sessions.row(&recovered).unwrap().project, original.project);
    assert!(sessions.orchestration_grant(&recovered).is_none());
}

#[test]
fn worker_retry_keys_distinguish_parent_sessions_and_parent_launches() {
    use tauminus_app::agents::OrchestrationStart;
    use tauminus_app::ports::AgentOrchestration::{Parent, Worker};

    let parent = key();
    let other = SessionKey::new(
        parent.host.clone(),
        parent.instance.clone(),
        RuntimeId::parse("$9").unwrap(),
    );
    let attempt = |role| {
        let mut start = start(AgentCli::Codex, &[]);
        start.project = Some(ProjectId::parse("web").unwrap());
        start.checked_checkout = Some(checked_checkout());
        start.orchestration = Some(role);
        AttemptKey::of(&start, Some("original-login".into())).unwrap()
    };
    let worker = attempt(Worker(parent));
    assert_ne!(worker, attempt(Worker(other)));
    assert_ne!(worker, attempt(Parent(OrchestrationStart::default())));
}

#[tokio::test]
async fn a_parent_retry_preserves_its_root_and_setup() {
    use tauminus_app::agents::OrchestrationStart;
    use tauminus_app::ports::AgentOrchestration::Parent;

    let policy = OrchestrationStart {
        reviewed_launch: Some(reviewed_codex(&[])),
        host_binding: Some("original-login".into()),
        ..Default::default()
    };
    let changes = [
        (
            Parent(policy.clone()),
            Parent(OrchestrationStart {
                root_directories: vec![
                    tauminus_domain::agent_orchestration::OrchestrationDirectory {
                        path: "/different-repo".into(),
                        device: 2,
                        inode: 7,
                    },
                ],
                ..policy.clone()
            }),
        ),
        (
            Parent(policy.clone()),
            Parent(OrchestrationStart {
                setup_commands: vec!["/usr/bin/true".into()],
                ..policy
            }),
        ),
    ];
    for (original_role, changed_role) in changes {
        let world = world();
        let mut original = start(AgentCli::Codex, &[]);
        original.project = Some(ProjectId::parse("web").unwrap());
        original.checked_checkout = Some(checked_checkout());
        original.orchestration = Some(original_role);
        *world.tmux.lose_reply.lock().unwrap() = true;
        *world.tmux.lookup_fails.lock().unwrap() = true;
        assert!(matches!(
            world.runtime.start(&original).await,
            Err(AgentRuntimeError::MayExist(_))
        ));
        let original_key = world.tmux.made.lock().unwrap()[0].1.key.clone();
        *world.tmux.lose_reply.lock().unwrap() = false;
        *world.tmux.lookup_fails.lock().unwrap() = false;
        let mut other_launch = original.clone();
        other_launch.checked_checkout = Some(checked_checkout());
        other_launch.orchestration = Some(changed_role);
        assert_ne!(
            world.runtime.start(&other_launch).await.unwrap().key,
            original_key
        );
        assert_eq!(
            world.runtime.start(&original).await.unwrap().key,
            original_key
        );
        assert_eq!(world.tmux.starts.lock().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn a_checked_parent_retry_after_reconnect_adopts_the_original_process_without_access() {
    use tauminus_app::ports::{
        BoxFuture, CheckedAgentCheckout, ConnectError, ForwardHandle, SftpPort, SshConnection,
        TerminalStream, TunnelError,
    };
    use tauminus_domain::{Forward, SessionOptions, TerminalSize};

    struct Connection;
    impl SshConnection for Connection {
        fn open_shell<'a>(
            &'a self,
            _: TerminalSize,
            _: &'a SessionOptions,
        ) -> BoxFuture<'a, Result<TerminalStream, ConnectError>> {
            Box::pin(async { Err(ConnectError::Cancelled) })
        }
        fn start_forward<'a>(
            &'a self,
            _: &'a Forward,
        ) -> BoxFuture<'a, Result<ForwardHandle, TunnelError>> {
            Box::pin(async { Err(TunnelError::Closed) })
        }
        fn open_control<'a>(
            &'a self,
            _: &'a str,
        ) -> BoxFuture<'a, Result<TerminalStream, ConnectError>> {
            Box::pin(async { Err(ConnectError::Cancelled) })
        }
        fn open_sftp(&self) -> BoxFuture<'_, Result<Arc<dyn SftpPort>, ConnectError>> {
            Box::pin(async { Err(ConnectError::Cancelled) })
        }
        fn is_open(&self) -> bool {
            true
        }
        fn closed(&self) -> BoxFuture<'_, ()> {
            Box::pin(std::future::pending())
        }
    }

    let (sessions, tmux) = use_case(world());
    let sessions = Arc::new(sessions);
    let parent = tauminus_app::agents::StartRequest {
        orchestration: Some(tauminus_app::agents::OrchestrationStart {
            reviewed_launch: Some(reviewed_codex(&[])),
            host_binding: Some("original-login".into()),
            ..Default::default()
        }),
        project: Some(ProjectId::parse("web").unwrap()),
        ..request()
    };
    let checkout = || {
        CheckedAgentCheckout::for_test_directory("/srv/web")
            .for_test_connection(Arc::new(Connection), "original-login")
    };
    *tmux.lose_reply.lock().unwrap() = true;
    *tmux.lookup_fails.lock().unwrap() = true;
    assert!(matches!(
        sessions
            .start_with_run_receiver(parent.clone(), None, checkout(), [1; 16])
            .await,
        Err(AgentError::Runtime(AgentRuntimeError::MayExist(_)))
    ));
    let original = tmux.made.lock().unwrap()[0].1.key.clone();
    *tmux.lose_reply.lock().unwrap() = false;
    *tmux.lookup_fails.lock().unwrap() = false;
    let (recovered, receiver) = sessions
        .start_with_run_receiver(parent, None, checkout(), [2; 16])
        .await
        .unwrap();
    assert_eq!(recovered, original);
    assert!(receiver.is_none());
    assert!(!sessions.orchestration_active(&recovered));
    assert_eq!(sessions.orchestration_grant(&recovered), None);
    assert_eq!(tmux.starts.lock().unwrap().len(), 1);
}

/// Fills the host with `MAX_PENDING` unconfirmed starts whose sessions exist.
async fn fill_the_host(sessions: &tauminus_app::agents::AgentSessions, tmux: &Tmux) {
    *tmux.lose_reply.lock().unwrap() = true;
    *tmux.lookup_fails.lock().unwrap() = true;
    for n in 0..MAX_PENDING {
        let started = sessions.start(request_with(&format!("--n{n}"))).await;
        assert!(
            matches!(
                started,
                Err(AgentError::Runtime(AgentRuntimeError::MayExist(_)))
            ),
            "{started:?}"
        );
    }
    assert_eq!(sessions.rows(), []);
}

/// At the cap a different start first reconciles the earlier ones: each
/// session an unconfirmed start made is listed as a row, one the user has
/// attached already (its bare row is filled) included, and none is ended. The
/// new start goes on once there is room.
#[tokio::test]
async fn a_start_at_the_cap_lists_the_sessions_of_unconfirmed_starts_and_ends_none() {
    let (sessions, tmux) = use_case(world());
    fill_the_host(&sessions, &tmux).await;
    let sessions_made: Vec<SessionKey> = tmux
        .made
        .lock()
        .unwrap()
        .iter()
        .map(|(_, created, _)| created.key.clone())
        .collect();
    assert_eq!(sessions_made.len(), MAX_PENDING);
    // The user found the oldest in the host's sessions and attached it: the
    // use case holds a bare row for it.
    sessions
        .discovered(sessions_made[0].clone(), None, None, None)
        .unwrap();

    *tmux.lose_reply.lock().unwrap() = false;
    *tmux.lookup_fails.lock().unwrap() = false;
    let started = sessions.start(request_with("--more")).await.unwrap();
    let rows = sessions.rows();
    assert_eq!(rows.len(), MAX_PENDING + 1);
    for key in &sessions_made {
        let row = rows.iter().find(|row| &row.key == key).expect("a row");
        assert_eq!(row.cli, Some(AgentCli::Codex), "{key:?}");
        // The project the unconfirmed start was made for is the row's. The
        // oldest had a bare row of the user's own, and it is filled.
        assert_eq!(
            row.project,
            Some(ProjectId::parse("shop").unwrap()),
            "{key:?}"
        );
    }
    assert!(rows.iter().any(|row| row.key == started));
    assert_eq!(
        rows.iter()
            .filter(|row| row.key == sessions_made[0])
            .count(),
        1,
        "the attached session's row was filled, not doubled"
    );
}

/// Starts of which the host says no session exists are dropped, and that
/// makes room as well.
#[tokio::test]
async fn a_start_at_the_cap_drops_the_unconfirmed_starts_the_host_has_no_session_for() {
    let (sessions, tmux) = use_case(world());
    fill_the_host(&sessions, &tmux).await;
    tmux.made.lock().unwrap().clear();
    *tmux.lose_reply.lock().unwrap() = false;
    *tmux.lookup_fails.lock().unwrap() = false;
    sessions.start(request_with("--more")).await.unwrap();
    assert_eq!(sessions.rows().len(), 1);
}

/// A host that cannot be asked refuses the start, saying which host has
/// unconfirmed starts and what to do, and sends and ends nothing.
#[tokio::test]
async fn a_start_at_the_cap_on_a_host_that_cannot_be_asked_is_refused_and_ends_nothing() {
    let (sessions, tmux) = use_case(world());
    fill_the_host(&sessions, &tmux).await;
    let before = tmux.starts.lock().unwrap().len();
    let refused = sessions.start(request_with("--more")).await;
    assert!(
        matches!(&refused, Err(AgentError::Runtime(AgentRuntimeError::Full { reason: why, .. }))
            if why.contains("host web-1") && why.contains("start the same agent again")),
        "{refused:?}"
    );
    assert_eq!(
        tmux.starts.lock().unwrap().len(),
        before,
        "nothing was sent"
    );
    assert_eq!(sessions.rows(), []);
    // The same start, once the host can be asked, finds its own session.
    *tmux.lookup_fails.lock().unwrap() = false;
    *tmux.lose_reply.lock().unwrap() = false;
    let found = sessions.start(request_with("--n0")).await.unwrap();
    assert_eq!(sessions.rows().len(), 1);
    assert_eq!(sessions.rows()[0].key, found);
}

/// The host stops answering partway: the one listed stays listed and frees
/// a place, so the start goes on; the rest stay unconfirmed.
#[tokio::test]
async fn a_reconcile_that_loses_the_host_midway_keeps_what_it_listed_and_the_rest() {
    let (sessions, tmux) = use_case(world());
    fill_the_host(&sessions, &tmux).await;
    *tmux.lose_reply.lock().unwrap() = false;
    *tmux.lookup_fails.lock().unwrap() = false;
    let answered = *tmux.finds.lock().unwrap();
    *tmux.fail_finds_after.lock().unwrap() = Some(answered + 1);
    let started = sessions.start(request_with("--more")).await.unwrap();
    let rows = sessions.rows();
    assert_eq!(rows.len(), 2, "the one found and the new one");
    assert!(rows.iter().any(|row| row.key == started));
}

/// The cap is a host's own: a host full of unconfirmed starts does not keep
/// another from starting.
#[tokio::test]
async fn one_host_full_of_unconfirmed_starts_does_not_stop_another_from_starting() {
    let world = world();
    *world.tmux.lose_reply.lock().unwrap() = true;
    *world.tmux.lookup_fails.lock().unwrap() = true;
    for n in 0..MAX_PENDING {
        let flag = format!("--n{n}");
        assert!(
            world
                .runtime
                .start(&start(AgentCli::Codex, &[&flag]))
                .await
                .is_err()
        );
    }
    *world.tmux.lose_reply.lock().unwrap() = false;
    let mut other = start(AgentCli::Codex, &[]);
    other.host = HostRef::Saved(HostId::parse("db-1").unwrap());
    world.runtime.start(&other).await.unwrap();
    // The full host is still refused, and goes on once it is settled.
    let refused = world
        .runtime
        .start(&start(AgentCli::Codex, &["--more"]))
        .await;
    assert!(
        matches!(refused, Err(AgentRuntimeError::Full { .. })),
        "{refused:?}"
    );
}

#[tokio::test]
async fn ordinary_and_orchestrated_starts_share_one_login_limit() {
    use tauminus_app::agents::OrchestrationStart;
    use tauminus_app::ports::AgentOrchestration;

    let world = world();
    let checked_parent = |args: &[String]| {
        AgentOrchestration::Parent(OrchestrationStart {
            reviewed_launch: Some(reviewed_codex(args)),
            host_binding: Some("original-login".into()),
            ..OrchestrationStart::default()
        })
    };
    *world.tmux.lose_reply.lock().unwrap() = true;
    for i in 0..MAX_PENDING {
        let mut request = start(AgentCli::Codex, &[&format!("--n{i}")]);
        if i % 2 == 1 {
            request.project = Some(ProjectId::parse("web").unwrap());
            request.orchestration = Some(checked_parent(&request.args));
            request.checked_checkout = Some(checked_checkout());
        }
        assert!(matches!(
            world.runtime.start(&request).await,
            Err(AgentRuntimeError::MayExist(_))
        ));
    }
    let mut next = start(AgentCli::Codex, &["--more"]);
    for checked in [false, true] {
        if checked {
            next.project = Some(ProjectId::parse("web").unwrap());
            next.orchestration = Some(checked_parent(&next.args));
            next.checked_checkout = Some(checked_checkout());
        }
        assert!(matches!(
            world.runtime.start(&next).await,
            Err(AgentRuntimeError::Full { .. })
        ));
    }
    assert_eq!(world.tmux.starts.lock().unwrap().len(), MAX_PENDING);
}

#[tokio::test]
async fn unconfirmed_starts_remain_with_their_original_login_after_a_saved_host_edit() {
    let world = world();
    *world.tmux.lose_reply.lock().unwrap() = true;
    for i in 0..MAX_PENDING {
        assert!(matches!(
            world
                .runtime
                .start(&start(AgentCli::Codex, &[&format!("--n{i}")]))
                .await,
            Err(AgentRuntimeError::MayExist(_))
        ));
    }
    let original = world.tmux.made.lock().unwrap()[0].1.key.clone();
    *world.tmux.login.lock().unwrap() = "replacement".into();
    let before = *world.tmux.finds.lock().unwrap();
    *world.tmux.lose_reply.lock().unwrap() = false;
    let current = start(AgentCli::Codex, &["--n0"]);
    assert_ne!(world.runtime.start(&current).await.unwrap().key, original);
    assert!(
        world
            .runtime
            .reconcile_one(&current.host, None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        world
            .runtime
            .reconcile_one(&current.host, Some("original-login"))
            .await,
        Err(AgentRuntimeError::Unavailable(_))
    ));
    assert_eq!(*world.tmux.finds.lock().unwrap(), before);
    assert_eq!(world.tmux.starts.lock().unwrap().len(), MAX_PENDING + 1);
    assert_eq!(world.runtime.registry().entries.len(), MAX_PENDING);
    *world.tmux.login.lock().unwrap() = "original-login".into();
    assert!(matches!(
        world
            .runtime
            .start(&start(AgentCli::Codex, &["--more"]))
            .await,
        Err(AgentRuntimeError::Full { .. })
    ));
    assert_eq!(world.runtime.start(&current).await.unwrap().key, original);
    assert_eq!(world.tmux.starts.lock().unwrap().len(), MAX_PENDING + 1);
}

#[tokio::test]
async fn an_ordinary_capacity_retry_cannot_dispatch_after_a_saved_login_change() {
    let (sessions, tmux) = use_case(world());
    fill_the_host(&sessions, &tmux).await;
    *tmux.lookup_fails.lock().unwrap() = false;
    *tmux.lose_reply.lock().unwrap() = false;
    *tmux.hold_finds.lock().unwrap() = true;
    let retry = sessions.start(request_with("--more"));
    let retarget = async {
        tmux.find_entered.notified().await;
        *tmux.login.lock().unwrap() = "replacement".into();
        *tmux.hold_finds.lock().unwrap() = false;
        tmux.find_release.notify_one();
    };
    let (result, ()) = tokio::join!(retry, retarget);
    assert!(matches!(
        result,
        Err(AgentError::Runtime(AgentRuntimeError::Unavailable(_)))
    ));
    assert_eq!(
        sessions.rows(),
        Vec::<tauminus_app::agents::AgentRow>::new()
    );
    assert_eq!(tmux.starts.lock().unwrap().len(), MAX_PENDING);
    *tmux.login.lock().unwrap() = "original-login".into();
    sessions.start(request_with("--more")).await.unwrap();
    assert_eq!(sessions.rows().len(), MAX_PENDING + 1);
}

#[tokio::test]
async fn uncertain_starts_across_logins_stay_bounded_until_an_original_attempt_settles() {
    let world = world();
    *world.tmux.lose_reply.lock().unwrap() = true;
    *world.tmux.lookup_fails.lock().unwrap() = true;
    let request = |login: usize, n: usize| {
        let mut start = start(AgentCli::Codex, &[&format!("--n{n}")]);
        start.checked_checkout = Some(
            tauminus_app::ports::CheckedAgentCheckout::for_test_directory("/srv/web")
                .with_test_binding(&format!("login-{login}")),
        );
        start
    };
    for n in 0..MAX_PENDING_PER_HOST {
        *world.tmux.login.lock().unwrap() = format!("login-{}", n / MAX_PENDING);
        assert!(matches!(
            world.runtime.start(&request(n / MAX_PENDING, n)).await,
            Err(AgentRuntimeError::MayExist(_))
        ));
    }
    let next = request(MAX_PENDING_PER_HOST / MAX_PENDING, 0);
    *world.tmux.login.lock().unwrap() = format!("login-{}", MAX_PENDING_PER_HOST / MAX_PENDING);
    let sends = world.tmux.starts.lock().unwrap().len();
    let lookups = *world.tmux.finds.lock().unwrap();
    assert!(matches!(
        world.runtime.start(&next).await,
        Err(AgentRuntimeError::Full { .. })
    ));
    assert_eq!(world.tmux.starts.lock().unwrap().len(), sends);
    assert_eq!(*world.tmux.finds.lock().unwrap(), lookups);
    *world.tmux.lose_reply.lock().unwrap() = false;
    *world.tmux.lookup_fails.lock().unwrap() = false;
    *world.tmux.login.lock().unwrap() = "login-0".into();
    assert!(
        world
            .runtime
            .reconcile_one(&next.host, Some("login-0"))
            .await
            .unwrap()
            .is_some()
    );
    *world.tmux.login.lock().unwrap() = format!("login-{}", MAX_PENDING_PER_HOST / MAX_PENDING);
    world.runtime.start(&next).await.unwrap();
    assert_eq!(world.tmux.starts.lock().unwrap().len(), sends + 1);
}

#[tokio::test]
async fn a_lost_reply_then_a_reconnect_and_a_retry_leave_one_session_and_one_row() {
    use tauminus_app::agents::{AgentSessions, StartRequest};
    use tauminus_app::{SessionConfig, SessionManager};
    use tauminus_domain::agent_status::HostTime;

    let world = world();
    let tmux = Arc::clone(&world.tmux);
    let sessions = AgentSessions::new(
        Arc::new(world.runtime),
        Arc::new(SessionManager::new(SessionConfig::default())),
        || HostTime(1),
    );
    let request = StartRequest {
        host: web(),
        cli: AgentCli::Codex,
        mode: AgentMode::Supervised,
        args: Vec::new(),
        project: None,
        folder: Some("/srv/web".into()),
        executable: None,
        orchestration: None,
    };
    *tmux.lose_reply.lock().unwrap() = true;
    *tmux.lookup_fails.lock().unwrap() = true;
    assert!(sessions.start(request.clone()).await.is_err());
    assert_eq!(sessions.rows(), [], "no row for a start nobody confirmed");
    // The lookup still fails on the retry: nothing is started.
    assert!(sessions.start(request.clone()).await.is_err());
    assert_eq!(tmux.starts.lock().unwrap().len(), 1);
    assert_eq!(sessions.rows(), []);
    // Reconnected: the retry adopts the session the first start made.
    *tmux.lookup_fails.lock().unwrap() = false;
    let key = sessions.start(request).await.unwrap();
    assert_eq!(tmux.starts.lock().unwrap().len(), 1);
    assert_eq!(tmux.made.lock().unwrap().len(), 1);
    let rows = sessions.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key, key);
}

/// The restored request is already on the remote host while the previous
/// incarnation's watcher is still the registered one. Its delayed cleanup
/// must leave the new token available after the remote reply is lost.
#[tokio::test]
async fn old_watcher_cleanup_during_a_restored_start_preserves_its_lost_reply_for_retry() {
    use tauminus_app::agents::AgentSessions;
    use tauminus_app::host_links::LinkStatus;
    use tauminus_app::ports::AgentLink;
    use tauminus_app::{SessionConfig, SessionManager};
    use tauminus_domain::agent_status::HostTime;

    let world = world();
    let tmux = world.tmux;
    let sessions = Arc::new(AgentSessions::new(
        Arc::new(world.runtime),
        Arc::new(SessionManager::new(SessionConfig::default())),
        || HostTime(1),
    ));
    let request = request_with("--restored");
    let HostRef::Saved(id) = request.host.clone() else {
        panic!("expected a saved host")
    };
    let (old_sender, old_status) = tokio::sync::watch::channel(LinkStatus::Idle);
    let old = sessions.watch_link(id.clone(), old_status);
    let (_restored_sender, restored_status) = tokio::sync::watch::channel(LinkStatus::Idle);
    let (_lifetime, restored_lifetime) = tokio::sync::watch::channel(());
    let restored = AgentLink(restored_lifetime, None);
    *tmux.hold_starts.lock().unwrap() = true;
    *tmux.lose_reply.lock().unwrap() = true;
    *tmux.lookup_fails.lock().unwrap() = true;
    let starting = sessions.start_on_link(request.clone(), Some(restored.clone()));
    let retire = async {
        tmux.start_entered.notified().await;
        assert_eq!(tmux.made.lock().unwrap().len(), 1);
        drop(old_sender);
        old.await.unwrap();
        tmux.start_release.notify_one();
    };
    let (lost, ()) = tokio::join!(starting, retire);
    assert!(lost.is_err());
    assert!(sessions.rows().is_empty());
    let new = sessions.watch_link(id, restored_status);
    *tmux.hold_starts.lock().unwrap() = false;
    *tmux.lose_reply.lock().unwrap() = false;
    *tmux.lookup_fails.lock().unwrap() = false;
    let key = sessions
        .start_on_link(request, Some(restored))
        .await
        .unwrap();
    assert_eq!(tmux.starts.lock().unwrap().len(), 1);
    assert_eq!(tmux.made.lock().unwrap()[0].1.key, key);
    assert_eq!(sessions.rows().len(), 1);
    assert_eq!(sessions.rows()[0].key, key);
    new.abort();
}

#[tokio::test]
async fn a_restored_link_cannot_adopt_a_previous_incarnations_attempt() {
    use tauminus_app::ports::AgentLink;

    let world = world();
    let (old, old_status) = tokio::sync::watch::channel(());
    let (_new, new_status) = tokio::sync::watch::channel(());
    let mut request = start(AgentCli::Codex, &[]);
    request.link = Some(AgentLink(old_status, None));
    *world.tmux.lose_reply.lock().unwrap() = true;
    *world.tmux.lookup_fails.lock().unwrap() = true;
    assert!(world.runtime.start(&request).await.is_err());
    let retired = request.clone();
    request.link = Some(AgentLink(new_status, None));
    *world.tmux.lose_reply.lock().unwrap() = false;
    *world.tmux.lookup_fails.lock().unwrap() = false;
    let started = world.runtime.start(&request).await.unwrap();
    drop(old);
    assert!(matches!(
        world.runtime.start(&retired).await,
        Err(AgentRuntimeError::Unavailable(_))
    ));
    let made = world.tmux.made.lock().unwrap();
    assert_eq!(made.len(), 2);
    assert_eq!(started.key, made[1].1.key);
}

// The ordering model. The runtime keeps, for each start that may have made a
// session the list does not show, one entry with that session's own tokens,
// until the host answered about that session; a retry claims one entry at a
// time. These tests run every ordering of the events that can interleave and
// check the invariants after each event:
//
// - no session of the host exists that has neither a row nor an entry of its
//   own (unless its host was removed, which drops its entries);
// - no session has two rows, and no row is for a session that does not exist;
// - no entry is left claimed or in flight when nothing is running;
// - no entry stands for a session that a successful lookup could find and
//   that has a row.

#[derive(Clone, Copy, Debug)]
enum Event {
    /// A start whose reply arrives.
    StartOk,
    /// A start whose session is made and whose reply is lost.
    StartLost,
    /// A start the host refuses: nothing is made.
    StartRefused,
    /// Two starts of the one request with their requests out together, each
    /// making a session and losing its reply.
    StartLostTwice,
    LookupDown,
    LookupUp,
    HostRemoved,
}

const EVENTS: [Event; 7] = [
    Event::StartOk,
    Event::StartLost,
    Event::StartRefused,
    Event::StartLostTwice,
    Event::LookupDown,
    Event::LookupUp,
    Event::HostRemoved,
];

fn request() -> tauminus_app::agents::StartRequest {
    tauminus_app::agents::StartRequest {
        host: web(),
        cli: AgentCli::Codex,
        mode: AgentMode::Supervised,
        args: Vec::new(),
        project: None,
        folder: Some("/srv/web".into()),
        executable: None,
        orchestration: None,
    }
}

/// Every sequence of up to `length` events.
fn orderings(length: usize) -> Vec<Vec<Event>> {
    let mut all = vec![Vec::new()];
    let mut layer = vec![Vec::new()];
    for _ in 0..length {
        let mut next = Vec::new();
        for sequence in &layer {
            for event in EVENTS {
                let mut longer = sequence.clone();
                longer.push(event);
                next.push(longer);
            }
        }
        all.extend(next.iter().cloned());
        layer = next;
    }
    all
}

async fn replay(sequence: &[Event]) {
    use std::collections::HashSet;
    use tauminus_app::agents::AgentSessions;
    use tauminus_app::{SessionConfig, SessionManager};
    use tauminus_domain::agent_status::HostTime;

    let world = world();
    let tmux = Arc::clone(&world.tmux);
    let runtime = Arc::new(world.runtime);
    let sessions = Arc::new(AgentSessions::new(
        Arc::clone(&runtime) as Arc<dyn AgentRuntime>,
        Arc::new(SessionManager::new(SessionConfig::default())),
        || HostTime(1),
    ));
    let mut forgotten: HashSet<String> = HashSet::new();
    let mut sent = 0;
    for (at, event) in sequence.iter().enumerate() {
        let step = format!("{sequence:?} at {at}");
        match event {
            Event::StartOk | Event::StartLost | Event::StartRefused => {
                *tmux.lose_reply.lock().unwrap() = matches!(event, Event::StartLost);
                *tmux.answer.lock().unwrap() = matches!(event, Event::StartRefused)
                    .then(|| AgentRuntimeError::Failed("refused".into()));
                let before = tmux.starts.lock().unwrap().len();
                let _ = sessions.start(request()).await;
                sent += tmux.starts.lock().unwrap().len() - before;
            }
            Event::StartLostTwice => {
                *tmux.lose_reply.lock().unwrap() = true;
                *tmux.answer.lock().unwrap() = None;
                *tmux.hold_starts.lock().unwrap() = true;
                let before = tmux.starts.lock().unwrap().len();
                let calls: Vec<_> = (0..2)
                    .map(|_| {
                        let sessions = Arc::clone(&sessions);
                        tokio::spawn(async move { sessions.start(request()).await })
                    })
                    .collect();
                // Each is held with its request out, unless it was refused at
                // once because an earlier one it must settle first cannot be
                // asked about: those end without sending.
                for _ in 0..30 {
                    tokio::task::yield_now().await;
                }
                *tmux.hold_starts.lock().unwrap() = false;
                for _ in 0..2 {
                    tmux.start_release.notify_one();
                }
                for call in calls {
                    let _ = call.await;
                }
                sent += tmux.starts.lock().unwrap().len() - before;
            }
            Event::LookupDown => *tmux.lookup_fails.lock().unwrap() = true,
            Event::LookupUp => *tmux.lookup_fails.lock().unwrap() = false,
            Event::HostRemoved => {
                runtime.host_removed(&web());
                forgotten.extend(
                    tmux.made
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|(token, _, _)| token.as_str().to_owned()),
                );
            }
        }
        let rows: Vec<_> = sessions.rows().into_iter().map(|row| row.key).collect();
        let made = tmux.made.lock().unwrap().clone();
        let entries = runtime.registry().entries.clone();
        for (token, created, _) in &made {
            let has_row = rows.contains(&created.key);
            let has_entry = entries.iter().any(|e| &e.tokens.session == token);
            assert!(
                has_row || has_entry || forgotten.contains(token.as_str()),
                "a session with neither a row nor an entry: {step}"
            );
            assert!(
                !(has_row && has_entry),
                "a session with a row still has an entry: {step}"
            );
        }
        let unique: HashSet<_> = rows.iter().collect();
        assert_eq!(unique.len(), rows.len(), "two rows for one session: {step}");
        assert!(
            rows.iter()
                .all(|key| made.iter().any(|(_, created, _)| &created.key == key)),
            "a row for a session that does not exist: {step}"
        );
        assert!(
            entries.iter().all(|e| e.phase == Phase::Unsettled),
            "an entry is left claimed or in flight: {step}"
        );
        assert!(made.len() <= sent, "a session no start made: {step}");
    }
}

#[tokio::test]
async fn every_ordering_of_starts_lost_replies_and_lookups_keeps_the_invariants() {
    let all = orderings(5);
    assert_eq!(all.len(), 1 + 7 + 49 + 343 + 2401 + 16807);
    for sequence in all {
        replay(&sequence).await;
    }
}

/// With the lookup up, one retry settles one start: the sessions of two lost
/// starts of one request are adopted by two retries, one each, and nothing is
/// started on top of them.
#[tokio::test]
async fn two_lost_starts_of_one_request_are_settled_by_their_own_tokens_one_retry_each() {
    use tauminus_app::agents::AgentSessions;
    use tauminus_app::{SessionConfig, SessionManager};
    use tauminus_domain::agent_status::HostTime;

    let world = world();
    let tmux = Arc::clone(&world.tmux);
    let runtime = Arc::new(world.runtime);
    let sessions = Arc::new(AgentSessions::new(
        Arc::clone(&runtime) as Arc<dyn AgentRuntime>,
        Arc::new(SessionManager::new(SessionConfig::default())),
        || HostTime(1),
    ));
    *tmux.lose_reply.lock().unwrap() = true;
    *tmux.lookup_fails.lock().unwrap() = true;
    // Two starts at once, each making a session and losing its reply: both
    // have their request out before either answers.
    *tmux.hold_starts.lock().unwrap() = true;
    let a = tokio::spawn({
        let sessions = Arc::clone(&sessions);
        async move { sessions.start(request()).await }
    });
    let b = tokio::spawn({
        let sessions = Arc::clone(&sessions);
        async move { sessions.start(request()).await }
    });
    tmux.start_entered.notified().await;
    tmux.start_entered.notified().await;
    assert_eq!(runtime.registry().entries.len(), 2);
    *tmux.hold_starts.lock().unwrap() = false;
    tmux.start_release.notify_one();
    tmux.start_release.notify_one();
    assert!(a.await.unwrap().is_err() && b.await.unwrap().is_err());
    assert_eq!(tmux.made.lock().unwrap().len(), 2);
    assert_eq!(runtime.registry().entries.len(), 2);

    // The lookup works again; both retries look at once and are held there.
    *tmux.lose_reply.lock().unwrap() = false;
    *tmux.lookup_fails.lock().unwrap() = false;
    *tmux.hold_finds.lock().unwrap() = true;
    let first = tokio::spawn({
        let sessions = Arc::clone(&sessions);
        async move { sessions.start(request()).await }
    });
    tmux.find_entered.notified().await;
    let second = tokio::spawn({
        let sessions = Arc::clone(&sessions);
        async move { sessions.start(request()).await }
    });
    tmux.find_entered.notified().await;
    // Each holds a different entry: both are claimed.
    assert!(
        runtime
            .registry()
            .entries
            .iter()
            .all(|e| e.phase == Phase::Claimed)
    );
    tmux.find_release.notify_waiters();
    tmux.find_release.notify_one();
    tmux.find_release.notify_one();
    let (first, second) = (
        first.await.unwrap().unwrap(),
        second.await.unwrap().unwrap(),
    );
    assert_ne!(first, second, "one session each");
    assert_eq!(
        tmux.starts.lock().unwrap().len(),
        2,
        "nothing was started on top"
    );
    assert_eq!(sessions.rows().len(), 2);
    assert!(runtime.registry().entries.is_empty());
}

/// A retry that is dropped while it looks puts its claim back, and a start
/// that is dropped with its request out leaves its entry for a retry.
#[tokio::test]
async fn a_dropped_retry_or_start_leaves_its_entry_for_the_next_retry() {
    use tauminus_app::agents::AgentSessions;
    use tauminus_app::{SessionConfig, SessionManager};
    use tauminus_domain::agent_status::HostTime;

    let world = world();
    let tmux = Arc::clone(&world.tmux);
    let runtime = Arc::new(world.runtime);
    let sessions = Arc::new(AgentSessions::new(
        Arc::clone(&runtime) as Arc<dyn AgentRuntime>,
        Arc::new(SessionManager::new(SessionConfig::default())),
        || HostTime(1),
    ));
    // A start with its request out: the host made the session, the task ends.
    *tmux.hold_starts.lock().unwrap() = true;
    let started = tokio::spawn({
        let sessions = Arc::clone(&sessions);
        async move { sessions.start(request()).await }
    });
    tmux.start_entered.notified().await;
    assert_eq!(runtime.registry().entries[0].phase, Phase::InFlight);
    started.abort();
    let _ = started.await;
    *tmux.hold_starts.lock().unwrap() = false;
    assert_eq!(runtime.registry().entries.len(), 1);
    assert_eq!(runtime.registry().entries[0].phase, Phase::Unsettled);
    assert_eq!(sessions.rows(), []);

    // A retry that is dropped mid-lookup gives its claim back.
    *tmux.hold_finds.lock().unwrap() = true;
    let retry = tokio::spawn({
        let sessions = Arc::clone(&sessions);
        async move { sessions.start(request()).await }
    });
    tmux.find_entered.notified().await;
    assert_eq!(runtime.registry().entries[0].phase, Phase::Claimed);
    retry.abort();
    let _ = retry.await;
    *tmux.hold_finds.lock().unwrap() = false;
    assert_eq!(runtime.registry().entries[0].phase, Phase::Unsettled);

    // The next retry adopts the session the dropped start made: one row.
    let key = sessions.start(request()).await.unwrap();
    assert_eq!(tmux.starts.lock().unwrap().len(), 1);
    assert_eq!(sessions.rows().len(), 1);
    assert_eq!(sessions.rows()[0].key, key);
    assert!(runtime.registry().entries.is_empty());
}

/// One retry settles one start and leaves the other's entry for the next.
#[tokio::test]
async fn a_retry_that_adopts_one_session_leaves_the_entry_of_the_other() {
    use tauminus_app::agents::AgentSessions;
    use tauminus_app::{SessionConfig, SessionManager};
    use tauminus_domain::agent_status::HostTime;

    let world = world();
    let tmux = Arc::clone(&world.tmux);
    let runtime = Arc::new(world.runtime);
    let sessions = Arc::new(AgentSessions::new(
        Arc::clone(&runtime) as Arc<dyn AgentRuntime>,
        Arc::new(SessionManager::new(SessionConfig::default())),
        || HostTime(1),
    ));
    *tmux.lose_reply.lock().unwrap() = true;
    *tmux.hold_starts.lock().unwrap() = true;
    let calls: Vec<_> = (0..2)
        .map(|_| {
            let sessions = Arc::clone(&sessions);
            tokio::spawn(async move { sessions.start(request()).await })
        })
        .collect();
    tmux.start_entered.notified().await;
    tmux.start_entered.notified().await;
    *tmux.hold_starts.lock().unwrap() = false;
    tmux.start_release.notify_one();
    tmux.start_release.notify_one();
    for call in calls {
        assert!(call.await.unwrap().is_err());
    }
    assert_eq!(tmux.made.lock().unwrap().len(), 2);
    *tmux.lose_reply.lock().unwrap() = false;

    let first = sessions.start(request()).await.unwrap();
    assert_eq!(
        runtime.registry().entries.len(),
        1,
        "the other is not forgotten"
    );
    let second = sessions.start(request()).await.unwrap();
    assert_ne!(first, second);
    assert!(runtime.registry().entries.is_empty());
    // Two sessions, two rows, and nothing was started on top of them.
    assert_eq!(tmux.starts.lock().unwrap().len(), 2);
    assert_eq!(sessions.rows().len(), 2);
}

#[tokio::test]
async fn the_runtime_asks_the_host_for_the_pane_that_carries_the_launch_key() {
    let world = world();
    let launch = token_of(9);
    assert_eq!(
        world.runtime.locate_pane(&key(), Some(&launch)).await,
        Ok(Some(launch_pane(7)))
    );
    assert_eq!(*world.tmux.pane_asks.lock().unwrap(), [launch]);
}

/// A record with no launch key cannot be proven a pane: the host is not
/// asked, and a cancel with none sends nothing.
#[tokio::test]
async fn a_pane_and_a_cancel_need_the_launch_key_and_without_it_nothing_is_asked_or_sent() {
    let world = world();
    assert_eq!(world.runtime.locate_pane(&key(), None).await, Ok(None));
    assert!(world.tmux.pane_asks.lock().unwrap().is_empty());
    let refused = world
        .runtime
        .cancel(
            &key(),
            Some(AgentCli::ClaudeCode),
            Some(launch_pane(7)),
            None,
        )
        .await;
    assert!(
        matches!(refused, Err(AgentRuntimeError::Unavailable(_))),
        "{refused:?}"
    );
    assert!(world.tmux.keys.lock().unwrap().is_empty());
    // With the key it goes, and the key goes with it to the host.
    let launch = token_of(4);
    world
        .runtime
        .cancel(
            &key(),
            Some(AgentCli::ClaudeCode),
            Some(launch_pane(7)),
            Some(&launch),
        )
        .await
        .unwrap();
    assert_eq!(*world.tmux.launches.lock().unwrap(), [launch]);
}

fn token_of(n: u8) -> LaunchToken {
    LaunchToken::from_bytes([n; 16])
}
