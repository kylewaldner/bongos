//! The checks of a run's success end (feature 53, D11), a seam another crate fills: every
//! [`RunEndCheck`] registered with [`RunEndChecks::register`] runs in its [`VerifyPhase`] while
//! `unattended_runs.enabled` is on. With the setting off or no check registered, the end of a run
//! is as it was.
//!
//! The engine settles a run held at its succeeded end in three steps, each bracketed by markers
//! in the run log so a crash at any point neither verifies nor advances twice:
//! - A: `Verifying { Pre }`, then the `Pre` checks (and, from a later step, the judge); on a pass
//!   `Verified { Pre, Passed }`, which no reload undoes, so `Pre` never runs twice for one end.
//! - B: what a success end always did (the run-end landing with its `Ending`, the final merge,
//!   the outcomes), then `Advancing { todo_id }` immediately before the write that advances the
//!   run's todo.
//! - C: the completion hooks, then `Verifying { Post }` and the `Post` checks; on a pass
//!   `Verified { Post, Passed }` and the run's `Ended`. A reload at C advances the todo
//!   `Advancing` named only when it is still open, never another todo.
//!
//! A check's `Fail` ends the run failed with its failure; its `Wait` makes the whole run wait on
//! the environment (`EnvWaitStarted` with no key), and once the wait clears the phase runs again
//! from its start. A check may run a process through the runtime ([`RunRef::run_process`]):
//! while it runs the run counts against `max_concurrent_runs`, and a drain, halt, cancel or quit
//! stops it like a node's process.

use std::path::PathBuf;
use std::rc::Rc;

use bongos_workflow_model::{
    Event, Failure, FailureReason, NodeKey, RunState, VerifyOutcome, VerifyPhase,
};
use gpui::{App, AppContext as _, AsyncApp, Global, Task};

use crate::WorkflowEngine;
use crate::env_waits::EnvironmentProbes;
use crate::lifecycle::RunId;
use crate::runtime::{ProcessOutput, ProcessRequest, Settlement};

/// What one check found.
#[derive(Debug, Clone, PartialEq)]
pub enum VerifyStep {
    /// Nothing wrong: the next check runs.
    Pass,
    /// The run ends failed with this failure.
    Fail(Failure),
    /// The check could not decide: the whole run waits on the environment for this failure, and
    /// its phase runs again once the wait clears.
    Wait(Failure),
}

/// A check of a run's success end.
pub trait RunEndCheck: 'static {
    /// When it runs: before the advance of the run's todo, or after it and the completion hooks.
    fn phase(&self) -> VerifyPhase;

    /// Checks `run`, whose state is `state`. A check is a re-read: it may run again from its
    /// start after a crash, a drain or a wait.
    fn check(&self, run: &RunRef, state: &RunState, cx: &mut App) -> Task<VerifyStep>;
}

/// The registered [`RunEndCheck`]s, in registration order.
#[derive(Default)]
pub struct RunEndChecks(Vec<Rc<dyn RunEndCheck>>);

impl Global for RunEndChecks {}

impl RunEndChecks {
    /// Adds `check` for the life of the app.
    pub fn register(check: Rc<dyn RunEndCheck>, cx: &mut App) {
        cx.default_global::<Self>().0.push(check);
    }

    /// Whether any check is registered.
    pub fn any(cx: &App) -> bool {
        cx.try_global::<Self>()
            .is_some_and(|checks| !checks.0.is_empty())
    }

    /// The checks of `phase`, in registration order.
    pub fn of_phase(phase: VerifyPhase, cx: &App) -> Vec<Rc<dyn RunEndCheck>> {
        cx.try_global::<Self>()
            .map(|checks| {
                checks
                    .0
                    .iter()
                    .filter(|check| check.phase() == phase)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// The run a check looks at, and the way it runs a process.
#[derive(Clone)]
pub struct RunRef {
    pub id: RunId,
    pub attempt: u32,
    /// `None` for a run with no task.
    pub task_id: Option<String>,
    pub workflow: String,
    /// The run's worktree, when it has one.
    pub worktree: Option<PathBuf>,
    pub phase: VerifyPhase,
    engine: WorkflowEngine,
}

impl RunRef {
    /// Runs `request` through the runtime's runner as the run's verification process, recorded
    /// under [`NodeKey::verify_pre`]; it starts once a run slot is free. Only the checks before
    /// the advance run processes. A process stopped for good (a halt, a cancel, a quit) answers
    /// a failure, which the engine does not take as the run's verdict.
    pub fn run_process(
        &self,
        request: ProcessRequest,
        cx: &mut App,
    ) -> Task<Result<ProcessOutput, Failure>> {
        let failure = |detail: String| {
            Failure::new(
                FailureReason::ProgramExitedNonzero,
                Some(NodeKey::verify_pre()),
                detail,
            )
        };
        if self.phase != VerifyPhase::Pre {
            return Task::ready(Err(failure(
                "only the checks before the advance run processes".to_string(),
            )));
        }
        let asked = self.engine.lifecycle().request_process(&self.id, request);
        let receiver = match asked {
            Ok(receiver) => receiver,
            Err(refusal) => return Task::ready(Err(failure(refusal.to_string()))),
        };
        self.engine.wake(cx);
        cx.background_spawn(async move {
            receiver.await.unwrap_or_else(|_| {
                Err(failure("the verification process was stopped".to_string()))
            })
        })
    }
}

impl WorkflowEngine {
    /// Whether success ends are verified: `unattended_runs.enabled` is on (the runtime's
    /// environment waits) and some check is registered.
    pub(crate) fn verifies_ends(&self, cx: &App) -> bool {
        self.lifecycle().runtime().env_waits_on() && RunEndChecks::any(cx)
    }

    /// The run a check of `phase` looks at, with its state now; `None` once attempt `attempt`
    /// of `run` is gone.
    fn run_ref(&self, run: &str, attempt: u32, phase: VerifyPhase) -> Option<(RunRef, RunState)> {
        let lifecycle = self.lifecycle();
        let record = lifecycle.record(run)?;
        let state = lifecycle.state(run)?;
        let run_ref = RunRef {
            id: run.to_string(),
            attempt,
            task_id: record.subject.task_id().map(str::to_string),
            workflow: record.workflow.clone(),
            worktree: lifecycle
                .worktree(run)
                .map(|worktree| worktree.path.clone()),
            phase,
            engine: self.clone(),
        };
        Some((run_ref, state))
    }

    /// Whether attempt `attempt` of `run` still waits at its success end for checks that began
    /// when `stops` processes of it had been stopped: not restarted, ended, halted, cancelled
    /// or waiting, no process of it stopped for good since, and the app not quitting.
    fn still_verifying(&self, run: &str, attempt: u32, stops: u32) -> bool {
        if self.attempt_of(run) != Some(attempt) {
            return false;
        }
        let lifecycle = self.lifecycle();
        let runtime = lifecycle.runtime();
        !runtime.is_quitting()
            && runtime.process_stops(run) == stops
            && lifecycle.state(run).is_some_and(|state| {
                !state.cancelled
                    && !state.halted
                    && state.ended.is_none()
                    && state.env_waits.is_empty()
            })
    }

    /// Runs the checks of `phase` for `run` in registration order, each with the state as it
    /// is then: the first that does not pass decides. `None` when the attempt stopped waiting
    /// at its end meanwhile (its answer is then nobody's verdict).
    pub(crate) async fn run_phase(
        &self,
        run: &str,
        attempt: u32,
        phase: VerifyPhase,
        cx: &mut AsyncApp,
    ) -> Option<VerifyStep> {
        let stops = cx.update(|_| self.lifecycle().runtime().process_stops(run));
        let checks = cx.update(|cx| RunEndChecks::of_phase(phase, cx));
        for check in checks {
            let (run_ref, state) = cx.update(|_| self.run_ref(run, attempt, phase))?;
            let step = cx.update(|cx| check.check(&run_ref, &state, cx)).await;
            if !cx.update(|_| self.still_verifying(run, attempt, stops)) {
                log::info!(
                    "workflows: run {run}, attempt {attempt} stopped waiting at its end while \
                     its {phase:?} checks ran; their answer settles nothing"
                );
                return None;
            }
            if step != VerifyStep::Pass {
                return Some(step);
            }
        }
        Some(VerifyStep::Pass)
    }

    /// Appends a marker of `run`'s success end; a marker that cannot be written stops the
    /// settlement here (it runs again from the markers on disk at the next load).
    pub(crate) fn mark_end(&self, run: &str, event: Event) -> bool {
        match self.lifecycle().record_end_marker(run, event) {
            Ok(()) => true,
            Err(refusal) => {
                log::warn!("workflows: run {run} could not record its end: {refusal}");
                false
            }
        }
    }

    /// What a check that did not pass makes of `run`'s end: a `Fail` ends it failed (after
    /// `Verified` records the failure), a `Wait` makes the whole run wait on the environment.
    pub(crate) fn not_passed(
        &self,
        run: &str,
        phase: VerifyPhase,
        step: VerifyStep,
        cx: &App,
    ) -> Settlement {
        match step {
            VerifyStep::Fail(failure) => {
                self.mark_end(
                    run,
                    Event::Verified {
                        phase,
                        outcome: VerifyOutcome::Failed(failure.clone()),
                    },
                );
                Settlement::Fail(failure)
            }
            VerifyStep::Wait(failure) => {
                let since = self.lifecycle().now_text();
                let action = EnvironmentProbes::action_for(&failure, cx);
                Settlement::EnvWait(bongos_workflow_model::EnvWait::for_failure(
                    &failure, action, since,
                ))
            }
            VerifyStep::Pass => Settlement::Succeed,
        }
    }

    /// Step A for attempt `attempt` of `run`: `Verifying { Pre }` (unless the log has it from a
    /// run of this step a reload or a wait cut short), then the `Pre` checks. Whether the end
    /// goes on to step B: on a pass `Verified { Pre, Passed }` was recorded; otherwise the run
    /// was ended failed or set waiting, or the attempt stopped waiting at its end.
    pub(crate) async fn verify_before_advance(
        &self,
        run: &str,
        attempt: u32,
        cx: &mut AsyncApp,
    ) -> bool {
        let begun = cx.update(|_| {
            let verifying = self
                .lifecycle()
                .state(run)
                .is_some_and(|state| state.verifying == Some(VerifyPhase::Pre));
            verifying
                || self.mark_end(
                    run,
                    Event::Verifying {
                        phase: VerifyPhase::Pre,
                    },
                )
        });
        if !begun {
            return false;
        }
        // The judge (a later step) runs here, after every check passed.
        let Some(step) = self.run_phase(run, attempt, VerifyPhase::Pre, cx).await else {
            return false;
        };
        if step == VerifyStep::Pass {
            return cx.update(|_| {
                self.mark_end(
                    run,
                    Event::Verified {
                        phase: VerifyPhase::Pre,
                        outcome: VerifyOutcome::Passed,
                    },
                )
            });
        }
        cx.update(|cx| {
            let settlement = self.not_passed(run, VerifyPhase::Pre, step, cx);
            let result = self.lifecycle().settle(run, settlement);
            self.publish(cx);
            if let Err(refusal) = result {
                log::warn!("workflows: could not settle run {run} on its checks: {refusal}");
            }
        });
        false
    }

    /// Step C's checks for attempt `attempt` of `run`, once its todo is advanced and the
    /// completion hooks ran: `Verifying { Post }`, the `Post` checks, then on a pass
    /// `Verified { Post, Passed }` and `Succeed`. `None` when the attempt stopped waiting at its
    /// end (nothing is settled then).
    pub(crate) async fn verify_after_advance(
        &self,
        run: &str,
        attempt: u32,
        cx: &mut AsyncApp,
    ) -> Option<Settlement> {
        let begun = cx.update(|_| {
            self.mark_end(
                run,
                Event::Verifying {
                    phase: VerifyPhase::Post,
                },
            )
        });
        if !begun {
            return None;
        }
        let step = self.run_phase(run, attempt, VerifyPhase::Post, cx).await?;
        if step == VerifyStep::Pass {
            let passed = cx.update(|_| {
                self.mark_end(
                    run,
                    Event::Verified {
                        phase: VerifyPhase::Post,
                        outcome: VerifyOutcome::Passed,
                    },
                )
            });
            return passed.then_some(Settlement::Succeed);
        }
        Some(cx.update(|cx| self.not_passed(run, VerifyPhase::Post, step, cx)))
    }
}
