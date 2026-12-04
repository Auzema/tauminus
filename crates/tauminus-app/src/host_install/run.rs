// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The run of an approved plan: the claim, the checks right before each command, the commands,
//! the stop, and the one place that decides what a finished run publishes.
//!
//! Check then act. Each value a decision rests on is read by the function that acts on it, in the
//! same step as the act, and handed to a pure function that decides:
//!
//! | Value | Read | Acted on |
//! |---|---|---|
//! | the claim | `claim`, under the slot lock | the lock holds it until the phase changes |
//! | guard, binding, claim | [`HostInstalls::gate`], right before each command | [`decide_dispatch`] |
//! | facts, inventory, plan text | `assess` at the claim | [`differs`] before the first command |
//! | publish or not | inside the writer lock of the probe | [`publication`] |
//!
//! The publication rule is [`publication`]: the inventory is stored only for a run whose commands
//! all exited 0 and whose fresh probe found a valid tmux version, and only while the run is still
//! claimed. No other code path stores an install's inventory.

use super::*;
use crate::ports::Run;

/// Bytes of a step's output kept for reading, for the step that is read.
const SCOPE_CAPTURE: usize = 64 * 1024;
/// How long one confirmation that a stopped installer is gone may take, all attempts together.
pub(super) const CONFIRM_BOUND: Duration = Duration::from_secs(60);
/// The wait between two checks while confirming.
const CONFIRM_EVERY: Duration = Duration::from_secs(2);
/// The wait between two checks of the watcher of a held slot.
const WATCH_EVERY: Duration = Duration::from_secs(10);
/// One check that no package manager runs.
const IDLE_TIMEOUT: Duration = Duration::from_secs(15);

/// What a finished run publishes and shows. The one place the rule lives.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Publication {
    pub(super) outcome: Outcome,
    /// Whether the fresh inventory is stored: only after a verified success.
    pub(super) publish: bool,
}

/// The publication rule. `failure` is the first command that did not exit 0 (or could not
/// start), `None` when every command exited 0. The inventory is stored only when every command
/// exited 0 and the fresh probe found a valid version of tmux. A failure is never published,
/// even when the probe finds a working tmux: the probe is shown in the log for diagnosis only.
pub(super) fn publication(
    failure: Option<(FailCause, Option<i32>)>,
    probe: &Verified,
) -> Publication {
    if let Some((cause, exit)) = failure {
        return Publication {
            outcome: Outcome::Failed { cause, exit },
            publish: false,
        };
    }
    match probe {
        Verified::Current(version) => Publication {
            outcome: Outcome::Succeeded {
                version: version.clone(),
            },
            publish: true,
        },
        Verified::TooOld(version) => Publication {
            outcome: Outcome::TooOld {
                version: version.clone(),
            },
            publish: true,
        },
        Verified::Missing => Publication {
            outcome: Outcome::Failed {
                cause: FailCause::NotFoundAfter,
                exit: Some(0),
            },
            publish: false,
        },
        Verified::Unknown => Publication {
            outcome: Outcome::CheckFailed,
            publish: false,
        },
    }
}

/// What the check right before a command decides.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Gate {
    Go,
    Rejected(Difference),
    /// The run is no longer claimed: it was stopped.
    Stop,
}

/// Decides whether the command may be sent, from values read just now.
pub(super) fn decide_dispatch(
    plan: &InstallPlan,
    guard: Option<&GuardRead>,
    binding_current: bool,
    claimed: bool,
) -> Gate {
    if !claimed {
        return Gate::Stop;
    }
    let Some(guard) = guard else {
        return Gate::Rejected(Difference::Host);
    };
    if !binding_current {
        Gate::Rejected(Difference::Binding)
    } else if *guard != plan.guard {
        Gate::Rejected(Difference::GuardPolicy)
    } else {
        Gate::Go
    }
}

/// What a refused gate ends the run as, `None` when the command may go. A refusal before the first
/// command is a rejection; after one, the run is interrupted by the policy.
pub(super) fn declined(index: usize, gate: &Gate) -> Option<Ending> {
    match gate {
        Gate::Go => None,
        Gate::Stop => Some(Ending::Stopped {
            why: None,
            adapter_confirmed: true,
        }),
        Gate::Rejected(difference) => Some(Ending::Done(if index == 0 {
            Outcome::Rejected(*difference)
        } else {
            Outcome::Interrupted(Interruption::PolicyChanged)
        })),
    }
}

/// How a run ended, before the slot learns of it.
pub(super) enum Ending {
    /// No command is alive: the slot takes this outcome.
    Done(Outcome),
    /// A command may be alive. `why` is `None` when a cancel already moved the slot to
    /// `Stopping`. `adapter_confirmed` is true when the adapter knows everything is gone.
    Stopped {
        why: Option<Interruption>,
        adapter_confirmed: bool,
    },
}

impl HostInstalls {
    /// Runs an approved plan: one claim, a recompute, the commands, a fresh check. Returns the
    /// slot as it stands afterwards. A refusal before the claim runs nothing and changes nothing.
    pub async fn run(
        self: &Arc<Self>,
        host: &HostRef,
        plan_id: &str,
        typed: Option<&str>,
        events: &dyn InstallEvents,
    ) -> Result<StatusView, Refused> {
        let claimed = self.claim(host, plan_id, typed)?;
        let ending = if self.clock.unix_ms() > claimed.plan.built_ms + PLAN_TTL_MS {
            Ending::Done(Outcome::Rejected(Difference::Expired))
        } else {
            match self.reassess(host, &claimed).await {
                Ok(Some(ending)) => ending,
                Ok(None) => self.execute(host, &claimed, events).await,
                Err(refused) => {
                    // The host no longer allows what the plan stood on, for a cause with its own
                    // fixed message (sudo asks for a password, a manual copy appeared, tmux is
                    // there). Nothing was sent. The slot is released and the plan is withdrawn,
                    // and the person gets that cause and its manual guidance, as at plan time.
                    self.withdraw(host, &claimed);
                    return Err(refused);
                }
            }
        };
        match ending {
            Ending::Done(outcome) => {
                let kind = record::stored_outcome(&outcome);
                let interrupted = match &outcome {
                    Outcome::Interrupted(why) => Some(*why),
                    _ => None,
                };
                let finished = {
                    let mut slots = locked(&self.slots);
                    slots.get_mut(host).map(|slot| {
                        let result = slot.phase.apply(Event::Finish {
                            plan: claimed.plan.id.clone(),
                            binding: claimed.plan.binding.clone(),
                            outcome,
                        });
                        slot.stop = None;
                        slot.committing = false;
                        result
                    })
                };
                if finished == Some(Ok(())) {
                    // An interrupted run leaves the host unknown until a check: its row stays
                    // open.
                    let id = &claimed.plan.id;
                    // A run that inherited an interruption and was not ended by a check that
                    // read the runtimes keeps the host unknown: its row awaits a check, with the
                    // original time. Only a qualifying check ends it, never this run's end.
                    let pending = locked(&self.slots).get(host).and_then(|slot| slot.awaiting);
                    match interrupted.or(pending) {
                        Some(why) => self.record_awaiting(host, id, why).await,
                        None => {
                            self.record(host, id, RunPhase::Ended, Some(kind), None)
                                .await;
                        }
                    }
                }
                // A cancel that came in while the last check ran moved the slot to `Stopping`
                // with no command alive: settle it at once.
                if finished == Some(Err(Refusal::PlanGone))
                    && self.is_stopping(host, &claimed.plan.id)
                {
                    self.settle(host, &claimed.plan.id, None, true).await;
                }
            }
            Ending::Stopped {
                why,
                adapter_confirmed,
            } => {
                self.settle(host, &claimed.plan.id, why, adapter_confirmed)
                    .await;
            }
        }
        Ok(self.status(host))
    }

    fn is_stopping(&self, host: &HostRef, plan: &PlanId) -> bool {
        locked(&self.slots)
            .get(host)
            .is_some_and(|slot| matches!(&slot.phase, Phase::Stopping { plan: p, .. } if p == plan))
    }

    /// Whether the run still holds its claim: the phase is `Running` for this plan.
    fn is_claimed(&self, host: &HostRef, plan: &PlanId) -> bool {
        locked(&self.slots)
            .get(host)
            .is_some_and(|slot| matches!(&slot.phase, Phase::Running { plan: p, .. } if p == plan))
    }

    /// The checks right before a command is sent, read now and decided by [`decide_dispatch`].
    /// Every await comes first and the guard is the last of them: the binding, then the guard,
    /// then the claim under the slot lock. The command is sent by the caller in the next
    /// statements, with no await in between, so the guard decided on is the last one read
    /// before the send.
    async fn gate(&self, host: &HostRef, plan: &InstallPlan) -> Gate {
        let binding_current = self
            .preflight
            .binding_is_current(host, plan.binding.as_deref())
            .await;
        let guard = self.read_guard(host).await.ok();
        let claimed = self.is_claimed(host, &plan.id);
        decide_dispatch(plan, guard.as_ref(), binding_current, claimed)
    }

    /// Ends a claimed run that sent nothing and leaves the slot as if no plan had been offered.
    fn withdraw(&self, host: &HostRef, claimed: &Claimed) {
        if let Some(slot) = locked(&self.slots).get_mut(host) {
            let _ = slot.phase.apply(Event::Finish {
                plan: claimed.plan.id.clone(),
                binding: claimed.plan.binding.clone(),
                outcome: Outcome::Rejected(Difference::Host),
            });
            let _ = slot.phase.apply(Event::Dismiss);
            slot.plan = None;
            slot.stop = None;
            slot.committing = false;
        }
    }

    /// Everything the approval stood on, read again before any command. `Ok(Some(ending))` is a
    /// difference with its own fixed message (the link, the binding, the account, the guard, the
    /// inventory, the manager, the commands); `Err` is the host refusing the install now, with the
    /// cause and the manual guidance a plan would have been refused with.
    async fn reassess(&self, host: &HostRef, claimed: &Claimed) -> Result<Option<Ending>, Refused> {
        let plan = &claimed.plan;
        let Ok(lease) = self.leases.lease(host).await else {
            return Ok(Some(Ending::Done(Outcome::Rejected(Difference::Link))));
        };
        if lease.binding != plan.binding {
            return Ok(Some(Ending::Done(Outcome::Rejected(Difference::Binding))));
        }
        let now = self.assess(host, plan.runtime, &lease).await?;
        Ok(differs(plan, &now).map(|d| Ending::Done(Outcome::Rejected(d))))
    }

    async fn execute(
        self: &Arc<Self>,
        host: &HostRef,
        claimed: &Claimed,
        events: &dyn InstallEvents,
    ) -> Ending {
        let plan = &claimed.plan;
        let Ok(lease) = self.leases.lease(host).await else {
            return Ending::Done(Outcome::Rejected(Difference::Link));
        };
        // The run is written before its first command. Without the row a restart could not know
        // that a command may be running, so a store that refuses it stops the run here.
        if !self.begin_record(host, plan).await {
            return Ending::Done(Outcome::Rejected(Difference::Record));
        }
        let deadline = tokio::time::Instant::now() + RUN_DEADLINE;
        let total = plan.steps.len();
        let ring = &claimed.log;
        // What the running step printed, kept for a step whose output is read (Homebrew's dry run).
        let capture: Mutex<Vec<u8>> = Mutex::new(Vec::new());
        let sink = |bytes: &[u8]| {
            let lines = locked(ring).push(bytes);
            for line in lines {
                events.log(&line);
            }
            let mut held = locked(&capture);
            let room = SCOPE_CAPTURE.saturating_sub(held.len());
            held.extend_from_slice(&bytes[..bytes.len().min(room)]);
        };
        // A program started through `sudo` is never killed: it is asked to end and the kill is
        // left to nobody, because a killed `sudo` cannot pass the request on.
        let escalate = plan.privilege != Privilege::Sudo;
        let mut failure = None;
        for (index, step) in plan.steps.iter().enumerate() {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Ending::Stopped {
                    why: Some(Interruption::Deadline),
                    adapter_confirmed: index == 0,
                };
            }
            let gate = self.gate(host, plan).await;
            if let Some(ending) = declined(index, &gate) {
                return ending;
            }
            locked(&capture).clear();
            let text = display(step);
            self.set_step(host, index + 1, total);
            events.step(index + 1, total, &text);
            let header = locked(ring).note(&format!("$ {text}"));
            events.log(&header);
            // The adapter may wait for a channel or a permit after the gate above. It awaits this
            // once the program can start and sends in the next statement: the same checks, read
            // again, decide that last moment.
            let decided = Arc::new(Mutex::new(None));
            let dispatch = self.dispatch(host, claimed, &decided);
            let called = tokio::time::timeout_at(
                deadline,
                lease.exec.run_stoppable(
                    host,
                    request(step, remaining),
                    &sink,
                    claimed.stopped.clone(),
                    escalate,
                    dispatch,
                ),
            )
            .await;
            if let Some(line) = locked(ring).finish() {
                events.log(&line);
            }
            // The adapter took the step unless it said nothing was sent: from here a command
            // may have run, and the host is no longer exactly as it was.
            if !matches!(called, Ok(Ok(Run::NotSent)))
                && let Some(slot) = locked(&self.slots).get_mut(host)
            {
                slot.sent = true;
            }
            if matches!(called, Ok(Ok(Run::NotSent))) {
                // Nothing was sent. A refusal the check left unrecorded denies.
                let gate = locked(&decided)
                    .take()
                    .unwrap_or(Gate::Rejected(Difference::Host));
                return declined(index, &gate)
                    .unwrap_or(Ending::Done(Outcome::Rejected(Difference::Host)));
            }
            match after_call(step, called) {
                Step::Next => {
                    // The dry run repeated as a first step: a list that is not the approved
                    // scope ends the run before the install command.
                    if step.role == StepRole::Scope
                        && facts::parse_dry_run(&locked(&capture))
                            != facts::DryRun::Install(plan.scope.clone())
                    {
                        return Ending::Done(Outcome::Rejected(Difference::Scope));
                    }
                }
                Step::Failed(why) => {
                    failure = Some(why);
                    break;
                }
                Step::End(ending) => return ending,
            }
        }
        Ending::Done(self.conclude(host, claimed, &lease, failure, events).await)
    }

    /// The check the adapter awaits right before it sends a command. It reads what [`gate`]
    /// reads, in the same order (binding, guard, then the claim last and synchronously), keeps the
    /// decision for the caller and answers whether to send.
    ///
    /// [`gate`]: HostInstalls::gate
    fn dispatch(
        self: &Arc<Self>,
        host: &HostRef,
        claimed: &Claimed,
        decided: &Arc<Mutex<Option<Gate>>>,
    ) -> crate::ports::Dispatch {
        let this = Arc::clone(self);
        let host = host.clone();
        let plan = Arc::clone(&claimed.plan);
        let decided = Arc::clone(decided);
        Arc::new(move || {
            let this = Arc::clone(&this);
            let host = host.clone();
            let plan = Arc::clone(&plan);
            let decided = Arc::clone(&decided);
            Box::pin(async move {
                let gate = this.gate(&host, &plan).await;
                let go = gate == Gate::Go;
                *locked(&decided) = Some(gate);
                go
            })
        })
    }

    fn set_step(&self, host: &HostRef, index: usize, total: usize) {
        if let Some(slot) = locked(&self.slots).get_mut(host) {
            slot.step = Some((index, total));
        }
    }

    /// The fresh probe and what the run publishes. The probe, the decision of [`publication`]
    /// and the write are one step under the writer lock of the inventory. The decision also
    /// takes the claim, under the slot lock, and marks the run as committing, so a cancel that
    /// comes after it is refused and one that came before it stops the write.
    async fn conclude(
        &self,
        host: &HostRef,
        claimed: &Claimed,
        lease: &InstallLease,
        failure: Option<(FailCause, Option<i32>)>,
        events: &dyn InstallEvents,
    ) -> Outcome {
        let plan = &claimed.plan;
        let decide = |inventory: &HostInventory| {
            let decided = publication(failure, &verdict(inventory));
            if !decided.publish {
                return false;
            }
            let mut slots = locked(&self.slots);
            match slots.get_mut(host) {
                Some(slot) if matches!(&slot.phase, Phase::Running { plan: p, .. } if *p == plan.id) =>
                {
                    slot.committing = true;
                    true
                }
                _ => false,
            }
        };
        let checked = self
            .preflight
            .run_gated(
                host,
                lease.family,
                i64::try_from(self.clock.unix_ms()).unwrap_or(i64::MAX),
                plan.binding.clone(),
                &*lease.exec,
                &decide,
            )
            .await;
        let inventory = match checked {
            Ok((inventory, _)) => inventory,
            Err(_)
                if !self
                    .preflight
                    .binding_is_current(host, plan.binding.as_deref())
                    .await =>
            {
                return Outcome::Interrupted(Interruption::HostChanged);
            }
            Err(_) => {
                return failure.map_or(Outcome::CheckFailed, |(cause, exit)| Outcome::Failed {
                    cause,
                    exit,
                });
            }
        };
        let decided = publication(failure, &verdict(&inventory));
        if !decided.publish {
            // Diagnosis only: what the fresh probe saw is in the log, and nothing is stored.
            let line = locked(&claimed.log).note(diagnosis(&verdict(&inventory)));
            events.log(&line);
        }
        decided.outcome
    }

    /// Ends a run whose command may still be alive: asks the slot to hold, confirms the
    /// installer gone (the adapter's word, or a fresh check of the host), and frees the slot
    /// only on a confirmation. Without one the slot stays held and a watcher keeps checking.
    async fn settle(
        self: &Arc<Self>,
        host: &HostRef,
        plan: &PlanId,
        why: Option<Interruption>,
        adapter_confirmed: bool,
    ) {
        if let Some(why) = why
            && let Some(slot) = locked(&self.slots).get_mut(host)
        {
            let _ = slot.phase.apply(Event::Stop {
                plan: plan.clone(),
                why,
            });
        }
        // The binding the run was claimed under, as the slot remembers it. No slot, or a slot of
        // another plan, leaves nothing to confirm against: the checks read it as not gone.
        let held = self.held_run(host, plan);
        let gone = adapter_confirmed
            || match &held {
                Some(held) => self.confirm_gone(host, held).await,
                None => false,
            };
        self.apply_settled(host, plan, gone);
        if gone {
            // The installer is gone, but the host has not been checked: the row stays open.
            let why = self
                .interruption_of(host, plan)
                .unwrap_or(Interruption::AppClosed);
            self.record_awaiting(host, plan, why).await;
        } else {
            self.record(host, plan, RunPhase::Held, None, None).await;
        }
        // A slot that is gone has nothing to watch.
        if let (false, Some(held)) = (gone, held) {
            let installs = Arc::clone(self);
            let host = host.clone();
            let plan = plan.clone();
            tokio::spawn(async move { installs.watch_held(&host, &plan, held).await });
        }
    }

    /// Why the run `plan`, which has just ended in the slot, was interrupted.
    fn interruption_of(&self, host: &HostRef, plan: &PlanId) -> Option<Interruption> {
        match &locked(&self.slots).get(host)?.phase {
            Phase::Ended {
                plan: ended,
                outcome: Outcome::Interrupted(why),
            } if ended == plan => Some(*why),
            _ => None,
        }
    }

    fn apply_settled(&self, host: &HostRef, plan: &PlanId, confirmed: bool) {
        if let Some(slot) = locked(&self.slots).get_mut(host) {
            let _ = slot.phase.apply(Event::Settled {
                plan: plan.clone(),
                confirmed,
            });
            if !slot.phase.holds_slot() {
                slot.stop = None;
                slot.committing = false;
            }
        }
    }

    /// What a held slot stands for: the endpoint the run was claimed under and whether its
    /// installer ran as root. `None` when the slot holds no run of `plan`.
    fn held_run(&self, host: &HostRef, plan: &PlanId) -> Option<Held> {
        let slots = locked(&self.slots);
        let slot = slots.get(host)?;
        let binding = match &slot.phase {
            Phase::Running { plan: p, binding }
            | Phase::Stopping {
                plan: p, binding, ..
            }
            | Phase::Unconfirmed {
                plan: p, binding, ..
            } if p == plan => binding.clone(),
            _ => return None,
        };
        // A run with no record is judged as root: the stricter view.
        let root = slot.record.as_ref().is_none_or(|r| r.root);
        Some(Held { binding, root })
    }

    /// One check that no package manager is running where the run was: through a fresh lease
    /// for the run's own `binding`. A lease for another endpoint (the saved host was edited to
    /// point elsewhere), no lease, and a binding that changed while the check ran all read as
    /// not gone, so an idle answer from another machine never frees the slot.
    async fn installer_gone(&self, host: &HostRef, held: &Held) -> bool {
        let binding = &held.binding;
        let Ok(lease) = self.leases.lease(host).await else {
            return false;
        };
        if lease.binding != *binding {
            return false;
        }
        let mut idle = crate::ports::ExecRequest::new(vec![
            "sh".to_owned(),
            "-c".to_owned(),
            facts::idle_script(held.root),
        ]);
        idle.max_output = 64;
        idle.timeout = IDLE_TIMEOUT;
        idle.live_only = true;
        let idle = match tokio::time::timeout(IDLE_TIMEOUT, lease.exec.run(host, idle)).await {
            Ok(Ok(output)) if output.code == Some(0) && !output.truncated => {
                facts::parse_idle(&output.stdout) == Some(true)
            }
            _ => false,
        };
        // The answer counts only if the host still points where the run was when it ends.
        idle && self
            .preflight
            .binding_is_current(host, binding.as_deref())
            .await
    }

    async fn confirm_gone(&self, host: &HostRef, held: &Held) -> bool {
        let until = tokio::time::Instant::now() + CONFIRM_BOUND;
        loop {
            if self.installer_gone(host, held).await {
                return true;
            }
            if tokio::time::Instant::now() + CONFIRM_EVERY > until {
                return false;
            }
            tokio::time::sleep(CONFIRM_EVERY).await;
        }
    }

    /// Keeps checking a held slot until the installer is gone. It ends with the app: a restart
    /// starts with no held slot, which is the other way out.
    pub(super) async fn watch_held(&self, host: &HostRef, plan: &PlanId, held: Held) {
        loop {
            tokio::time::sleep(WATCH_EVERY).await;
            let unconfirmed = locked(&self.slots).get(host).is_some_and(
                |slot| matches!(&slot.phase, Phase::Unconfirmed { plan: p, .. } if p == plan),
            );
            if !unconfirmed {
                return;
            }
            if self.installer_gone(host, &held).await {
                self.apply_settled(host, plan, true);
                let why = self
                    .interruption_of(host, plan)
                    .unwrap_or(Interruption::AppClosed);
                self.record_awaiting(host, plan, why).await;
                return;
            }
        }
    }
}

/// The run a held slot stands for.
#[derive(Debug, Clone)]
pub(super) struct Held {
    pub(super) binding: Binding,
    /// The installer ran as root (uid 0 or `sudo -n`), so the check must see root's processes.
    pub(super) root: bool,
}

/// What one command's result means for the run.
enum Step {
    Next,
    Failed((FailCause, Option<i32>)),
    End(Ending),
}

fn stopped(why: Option<Interruption>, adapter_confirmed: bool) -> Step {
    Step::End(Ending::Stopped {
        why,
        adapter_confirmed,
    })
}

/// Reads the result of a command: a clean exit goes on, another exit or a program that could
/// not start fails the run, and anything that may have left the command alive ends it as
/// stopped, to be confirmed.
fn after_call(
    step: &commands::Step,
    called: Result<Result<Run, ExecError>, tokio::time::error::Elapsed>,
) -> Step {
    match called {
        Err(_) | Ok(Err(ExecError::TimedOut)) => stopped(Some(Interruption::Deadline), false),
        Ok(Err(ExecError::Unreachable(_))) => stopped(Some(Interruption::LinkLost), false),
        Ok(Ok(Run::Stopped { confirmed })) => stopped(None, confirmed),
        // `execute` ends the run on `NotSent` before it gets here; nothing was sent, so it fails.
        Ok(Err(ExecError::Spawn(_)) | Ok(Run::NotSent)) => {
            Step::Failed((FailCause::CommandFailed, None))
        }
        Ok(Ok(Run::Finished(output))) if output.code == Some(0) => Step::Next,
        // The guard of a writing step found a manual tmux and exited before the manager ran.
        Ok(Ok(Run::Finished(output)))
            if step.role == StepRole::Install
                && output.code == Some(facts::MANAGED_OUTSIDE_EXIT) =>
        {
            Step::Failed((FailCause::ManagedOutside, output.code))
        }
        Ok(Ok(Run::Finished(output))) => {
            let cause = if step.role == StepRole::SudoCheck {
                FailCause::NeedsRoot
            } else {
                FailCause::CommandFailed
            };
            Step::Failed((cause, output.code))
        }
    }
}

/// The fixed line the log gets for what the probe saw after a run that was not published.
fn diagnosis(probe: &Verified) -> &'static str {
    match probe {
        Verified::Current(_) | Verified::TooOld(_) => {
            "The check after this run found a usable tmux. The result was not saved because the install did not finish cleanly."
        }
        Verified::Missing => "The check after this run found no tmux.",
        Verified::Unknown => "The check after this run could not read the host.",
    }
}
