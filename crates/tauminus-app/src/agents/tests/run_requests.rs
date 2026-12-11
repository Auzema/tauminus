// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::agents::run_requests::{RunOperation, RunOutcome, VerifiedRunCaller};

#[test]
fn run_outcomes_distinguish_a_sent_mutation_from_a_refusal() {
    let error = crate::TaskWorktreeError::Interrupted {
        branch: "task/review".into(),
        path: "/project-task-review".into(),
        source: crate::ports::ExecError::Cancelled,
    };
    assert_eq!(RunOutcome::from(&error), RunOutcome::Unconfirmed);
    let incomplete = crate::TaskWorktreeError::CheckoutIncomplete {
        branch: "task/review".into(),
        path: "/project-task-review".into(),
        source: Box::new(error),
    };
    assert_eq!(
        RunOutcome::from(&incomplete),
        RunOutcome::CheckoutIncomplete
    );
    assert_eq!(
        RunOutcome::from(&crate::TaskWorktreeError::BranchExists),
        RunOutcome::Refused
    );
    assert_eq!(
        RunOutcome::from(&AgentError::Runtime(AgentRuntimeError::MayExist(
            "private".into()
        ))),
        RunOutcome::Unconfirmed
    );
    assert_eq!(
        RunOutcome::from(&AgentError::Duplicate),
        RunOutcome::Unconfirmed
    );
    let full = AgentError::Runtime(AgentRuntimeError::Full {
        reason: "private".into(),
        host_binding: None,
    });
    assert_eq!(RunOutcome::from(&full), RunOutcome::Refused);
}

fn input(sessions: &AgentSessions, parent: &SessionKey) -> (watch::Sender<()>, VerifiedRunCaller) {
    let launch = sessions.book().records[parent].agent.clone().unwrap();
    let (connection, registered) = watch::channel(());
    (
        connection,
        VerifiedRunCaller::from_test_receiver(sessions, parent.clone(), launch, registered),
    )
}

fn worker() -> RunOperation {
    RunOperation::StartWorker {
        cli: AgentCli::Codex,
        requested_mode: Some(AgentMode::Supervised),
    }
}

fn worktree() -> RunOperation {
    RunOperation::CreateWorktree {
        name: "review-42".into(),
        run_setup: true,
    }
}

async fn parent(sessions: &AgentSessions) -> SessionKey {
    sessions
        .start(StartRequest {
            orchestration: Some(OrchestrationStart::default()),
            ..request(&host("build"))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn both_operations_use_only_the_registered_parents_grant() {
    let w = world();
    let first = parent(&w.agents).await;
    let second = parent(&w.agents).await;
    for (key, make_operation) in [
        (&first, worker as fn() -> RunOperation),
        (&second, worktree),
    ] {
        let (_connection, caller) = input(&w.agents, key);
        let request = w
            .agents
            .receive_run_operation(Some(caller), make_operation())
            .unwrap();
        let grant = request.caller().grant(&w.agents).unwrap();
        assert_eq!(grant.parent_session, *key);
        assert_eq!(grant.host_id, host("build"));
        assert_eq!(grant.project_id, project());
        assert_eq!(request.operation(), &make_operation());
    }
}

#[tokio::test]
async fn five_live_workers_use_the_same_registered_parent_and_approved_mode() {
    let w = world();
    let original = parent(&w.agents).await;
    let other = parent(&w.agents).await;
    let (_connection, caller) = input(&w.agents, &original);
    let grant = caller.grant(&w.agents).unwrap();
    let request = WorkerStartRequest {
        parent_session: original.clone(),
        host: grant.host_id.clone(),
        project: grant.project_id.clone(),
        cli: AgentCli::Codex,
        requested_mode: None,
        args: Vec::new(),
        folder: None,
        executable: None,
    };
    let spawn = |request| {
        w.agents
            .spawn_worker_checked(request, None, None, Some(&caller))
    };
    let mut workers = HashSet::new();
    for _ in 0..5 {
        assert!(workers.insert(spawn(request.clone()).await.unwrap()));
    }
    for worker in &workers {
        w.agents
            .process(
                worker,
                Stamp {
                    seq: 1,
                    at: HostTime(8),
                },
                ProcessReport::Running,
            )
            .unwrap();
        let row = row(&w.agents, worker);
        assert!(!row.state.has_exited());
        assert_eq!(worker.host, grant.host_id);
        assert_eq!(row.project.as_ref(), Some(&grant.project_id));
        assert_eq!(row.launch_mode, Some(grant.parent_mode));
        assert!(w.agents.orchestration_grant(worker).is_none());
    }
    assert_eq!(caller.grant(&w.agents).unwrap(), grant);
    let mut permit = w.agents.test_worker_permit(&original);
    permit.bind_caller(&caller).unwrap();
    assert_eq!(permit.dispatch(|| ()), Ok(()));
    {
        let starts = w.runtime.starts.lock().unwrap();
        assert_eq!(starts.len(), 7);
        for start in &starts[2..] {
            assert_eq!(
                start.orchestration,
                Some(crate::ports::AgentOrchestration::Worker(original.clone()))
            );
            assert_eq!(start.worker_dispatch.as_ref().unwrap().permit, permit);
        }
    }
    assert!(matches!(
        spawn(WorkerStartRequest {
            parent_session: other.clone(),
            ..request.clone()
        })
        .await,
        Err(AgentError::Orchestration(OrchestrationError::NotAuthorized))
    ));
    assert!(matches!(
        spawn(WorkerStartRequest {
            requested_mode: Some(AgentMode::FullAccess),
            ..request.clone()
        })
        .await,
        Err(AgentError::Orchestration(
            OrchestrationError::ModeExceedsParent
        ))
    ));
    assert!(w.agents.revoke_orchestration(&original));
    assert!(matches!(
        spawn(request).await,
        Err(AgentError::Orchestration(OrchestrationError::Revoked))
    ));
    assert!(w.agents.orchestration_grant(&other).is_some());
    assert_eq!(permit.dispatch(|| ()), Err(crate::ports::Withheld::Stale));
    assert_eq!(w.runtime.starts.lock().unwrap().len(), 7);
}

#[tokio::test]
async fn a_live_grant_does_not_authorize_an_unattributed_sibling_or_worker() {
    let w = world();
    let granted = parent(&w.agents).await;
    let sibling = w.agents.start(request(&granted.host)).await.unwrap();
    let child = w
        .agents
        .spawn_worker(WorkerStartRequest {
            parent_session: granted.clone(),
            host: granted.host.clone(),
            project: project(),
            cli: AgentCli::Codex,
            requested_mode: Some(AgentMode::Supervised),
            args: Vec::new(),
            folder: None,
            executable: None,
        })
        .await
        .unwrap();
    for key in [&sibling, &child] {
        let (_connection, caller) = input(&w.agents, key);
        assert!(matches!(
            w.agents.receive_run_operation(Some(caller), worker()),
            Err(AgentError::Orchestration(OrchestrationError::NotAuthorized))
        ));
    }
    assert!(w.agents.receive_run_operation(None, worktree()).is_err());
    assert!(w.agents.orchestration_grant(&granted).is_some());
}

#[tokio::test]
async fn revocation_exit_replacement_and_disconnect_invalidate_received_requests() {
    #[derive(Debug)]
    enum Change {
        Revoke,
        End,
        Exit,
        Replace,
        Disconnect,
        Reconnect,
    }
    let w = world();
    let other = parent(&w.agents).await;
    for change in [
        Change::Revoke,
        Change::End,
        Change::Exit,
        Change::Replace,
        Change::Disconnect,
        Change::Reconnect,
    ] {
        let original = parent(&w.agents).await;
        let (connection, caller) = input(&w.agents, &original);
        let received = w
            .agents
            .receive_run_operation(Some(caller), worktree())
            .unwrap();
        match change {
            Change::Revoke => assert!(w.agents.revoke_orchestration(&original)),
            Change::End => w.agents.end_run(&original).unwrap(),
            Change::Exit => {
                w.agents
                    .process(
                        &original,
                        Stamp {
                            seq: 1,
                            at: HostTime(20),
                        },
                        ProcessReport::Exited(ExitCause::Exited { code: 0 }),
                    )
                    .unwrap();
            }
            Change::Replace => {
                w.agents.book().records.get_mut(&original).unwrap().agent = Some(token(222));
            }
            Change::Disconnect => drop(connection),
            Change::Reconnect => {
                connection.send(()).unwrap();
            }
        }
        assert!(received.caller().grant(&w.agents).is_err(), "{change:?}");
        assert!(w.agents.orchestration_grant(&other).is_some());
    }
}

#[tokio::test]
async fn a_registration_is_local_to_the_original_session_book() {
    let a = world();
    let b = world();
    let first = parent(&a.agents).await;
    let same_key = parent(&b.agents).await;
    assert_eq!(first, same_key);
    let (_connection, caller) = input(&a.agents, &first);
    assert!(
        b.agents
            .receive_run_operation(Some(caller), worker())
            .is_err()
    );
}

#[tokio::test]
async fn dispatch_refuses_a_dropped_registration_while_another_parent_remains_live() {
    let w = world();
    let expected = parent(&w.agents).await;
    let survivor = parent(&w.agents).await;
    for mode in [None, Some(AgentMode::Supervised)] {
        let (connection, caller) = input(&w.agents, &expected);
        let mut permit = w
            .agents
            .orchestration_permit(&w.agents.book(), &expected, mode)
            .unwrap();
        permit.bind_caller(&caller).unwrap();
        assert_eq!(permit.dispatch(|| 1), Ok(1));
        drop(connection);
        let mut calls = 0;
        assert_eq!(
            permit.dispatch(|| calls += 1),
            Err(crate::ports::Withheld::Stale)
        );
        assert_eq!(calls, 0);
        assert!(w.agents.orchestration_grant(&survivor).is_some());
    }
}
