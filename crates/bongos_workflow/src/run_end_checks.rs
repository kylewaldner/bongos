//! The checks of a run's success end (feature 53, D11), a seam another crate fills: every
//! [`RunEndCheck`] registered with [`RunEndChecks::register`] runs in its [`VerifyPhase`] while
//! `unattended_runs.enabled` is on. With the setting off or no check registered, the end of a run
//! is as it was.
//!
//! The engine settles a run held at its succeeded end in three steps, each bracketed by markers
//! in the run log so a crash at any point neither verifies nor advances twice:
//! - A: `Verifying { Pre }`, then the `Pre` checks, then (once every one passed) the judge when
//!   one reads the run, recorded as `Judged`; on a pass `Verified { Pre, Passed }`, which no
//!   reload undoes, so neither `Pre` nor its judge runs twice for one end. A judge's `halt`
//!   halts the run instead, and the run stays halted across reloads.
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
    Event, Failure, FailureReason, JudgeVerdict, NodeKey, RunState, VerifyOutcome, VerifyPhase,
};
use gpui::{App, AppContext as _, AsyncApp, Task};

use crate::WorkflowEngine;
use crate::env_waits::EnvironmentProbes;
use crate::extensions::EngineExtensions;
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

    /// What an attempt of `run` starts from, recorded as its `StartFingerprint` when it starts
    /// (the first check that answers gives it); `None` (the default) records nothing.
    fn start_fingerprint(&self, _run: &RunRef, _cx: &mut App) -> Task<Option<String>> {
        Task::ready(None)
    }
}

/// What the judge of a success end answered.
#[derive(Debug, Clone, PartialEq)]
pub enum JudgeStep {
    /// A finished judge call: recorded as `Judged`. `Halt` halts the run for a person.
    Verdict { verdict: JudgeVerdict, why: String },
    /// No verdict could be read from the call: nothing is recorded, and the whole run waits on
    /// the environment as a check's [`VerifyStep::Wait`] makes it; step A runs again from its
    /// start once the wait clears.
    Wait(Failure),
}

/// The judge of a run's success end: it reads the run after every check before the advance
/// passed, and can turn that pass into a halt and nothing else.
pub trait RunJudge: 'static {
    /// Judges `run`, whose state is `state`; `None` when no judge reads this run (`judge` is off
    /// for it), so its checks alone decide. Like a check it may run again from its start after
    /// a crash, a drain or a wait.
    fn judge(&self, run: &RunRef, state: &RunState, cx: &mut App) -> Option<Task<JudgeStep>>;
}

/// Told of each run whose success end passed every check, once `Verified { Post, Passed }` is
/// recorded.
pub type PassObserver = Rc<dyn Fn(&RunRef, &mut App)>;

/// The registered [`RunEndCheck`]s, in registration order, the judge and the observers of
/// passes, held by [`EngineExtensions::run_end_checks`], [`EngineExtensions::run_judge`] and
/// [`EngineExtensions::run_end_observers`].
pub struct RunEndChecks;

impl RunEndChecks {
    /// Adds `check` for the life of the app.
    pub fn register(check: Rc<dyn RunEndCheck>, cx: &mut App) {
        EngineExtensions::update(cx, |extensions| extensions.run_end_checks.push(check));
    }

    /// Adds `observer`, told of every run whose success end passed its checks.
    pub fn observe_passed(observer: PassObserver, cx: &mut App) {
        EngineExtensions::update(cx, |extensions| extensions.run_end_observers.push(observer));
    }

    /// Sets the judge, which runs after every check before the advance passed, for the life of
    /// the app.
    pub fn set_judge(judge: Rc<dyn RunJudge>, cx: &mut App) {
        EngineExtensions::update(cx, |extensions| extensions.run_judge.set(judge));
    }

    /// The judge, when one is set.
    pub fn judge(cx: &App) -> Option<Rc<dyn RunJudge>> {
        EngineExtensions::try_read(cx).and_then(|extensions| extensions.run_judge.get())
    }

    /// Whether any check or a judge is registered.
    pub fn any(cx: &App) -> bool {
        EngineExtensions::try_read(cx).is_some_and(|extensions| {
            !extensions.run_end_checks.is_empty() || extensions.run_judge.get().is_some()
        })
    }

    /// Every check, in registration order.
    pub fn all(cx: &App) -> Vec<Rc<dyn RunEndCheck>> {
        EngineExtensions::try_read(cx)
            .map(|extensions| extensions.run_end_checks.snapshot().to_vec())
            .unwrap_or_default()
    }

    /// The checks of `phase`, in registration order.
    pub fn of_phase(phase: VerifyPhase, cx: &App) -> Vec<Rc<dyn RunEndCheck>> {
        Self::all(cx)
            .into_iter()
            .filter(|check| check.phase() == phase)
            .collect()
    }

    fn observers(cx: &App) -> Vec<PassObserver> {
        EngineExtensions::try_read(cx)
            .map(|extensions| extensions.run_end_observers.snapshot().to_vec())
            .unwrap_or_default()
    }
}

/// A document the run's results promise, and where it must be in the run's final tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentClaim {
    /// As the result gave it.
    pub path: String,
    /// The tree the path is relative to; resolved with `outcomes::source_file`, which refuses a
    /// path that is absolute or leaves it.
    pub root: PathBuf,
}

/// What the run's results claim, from their fields marked `outcome`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunClaims {
    /// Each value of a `merged_pr` outcome: a pull request said to be merged.
    pub merged_prs: Vec<String>,
    /// Each value of a `pr` outcome: a pull request the run gives its task as the result when it
    /// settles.
    pub prs: Vec<String>,
    /// Each `document` outcome.
    pub documents: Vec<DocumentClaim>,
    /// What the run wrote to its project: the commit of each document a `document-write` step
    /// landed and the item of each push a `queue-push` step made (a fold included). The writes
    /// land outside the run's trees, so they are progress the trees do not show.
    pub project_writes: Vec<String>,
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
    /// The lane the run belongs to, by id.
    pub lane: Option<String>,
    /// The commit the attempt's definition was read from.
    pub definition_commit: Option<String>,
    /// The directory of the current attempt.
    pub attempt_dir: Option<PathBuf>,
    /// The run's tree in each repository, the primary first (only the worktree for a run in one
    /// repository); trees not made yet are left out.
    pub trees: Vec<PathBuf>,
    pub claims: RunClaims,
    /// The stream of the last try of each agent step that finished, in log order.
    pub sessions: Vec<PathBuf>,
    /// The workflow's `[verify] program`, in the attempt's copy of its definition.
    pub verify_program: Option<PathBuf>,
    /// The workflow's `judge`; `None` when it does not say.
    pub judge: Option<bool>,
    engine: WorkflowEngine,
}

impl RunRef {
    /// A run of `task_id` (none for `None`) with `trees` at its success end before the advance,
    /// over `engine`, for the tests of checks outside this crate.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(
        id: &str,
        task_id: Option<&str>,
        trees: Vec<PathBuf>,
        engine: WorkflowEngine,
    ) -> Self {
        Self {
            id: id.to_string(),
            attempt: 1,
            task_id: task_id.map(str::to_string),
            workflow: "single".to_string(),
            worktree: trees.first().cloned(),
            phase: VerifyPhase::Pre,
            lane: None,
            definition_commit: None,
            attempt_dir: None,
            trees,
            claims: RunClaims::default(),
            sessions: Vec::new(),
            verify_program: None,
            judge: None,
            engine,
        }
    }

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
    pub(crate) fn run_ref(
        &self,
        run: &str,
        attempt: u32,
        phase: VerifyPhase,
    ) -> Option<(RunRef, RunState)> {
        let lifecycle = self.lifecycle();
        let record = lifecycle.record(run)?;
        let state = lifecycle.state(run)?;
        let worktree = lifecycle.worktree(run);
        let current = record.current_attempt();
        let attempt_dir = lifecycle.current_attempt_dir(run);
        let made = |path: &PathBuf| !path.as_os_str().is_empty();
        let trees: Vec<PathBuf> = match current.map(|attempt| attempt.trees.as_slice()) {
            Some(trees) if !trees.is_empty() => {
                trees.iter().map(|tree| tree.path.clone()).collect()
            }
            _ => worktree.map(|tree| tree.path.clone()).into_iter().collect(),
        };
        let definition = lifecycle.runtime().definition(run);
        let claims = match (definition, worktree) {
            (Some(definition), Some(worktree)) => claims(definition, &state, worktree),
            _ => RunClaims::default(),
        };
        let sessions = attempt_dir
            .as_deref()
            .map(|attempt_dir| sessions(&state, attempt_dir))
            .unwrap_or_default();
        let verify_program = definition
            .and_then(|definition| definition.verify.as_ref()?.program.clone())
            .zip(attempt_dir.as_deref())
            .map(|(program, attempt_dir)| {
                crate::lifecycle::definition_copy_dir(
                    attempt_dir,
                    state.definition_rev.unwrap_or(0),
                )
                .join(program)
            });
        let run_ref = RunRef {
            id: run.to_string(),
            attempt,
            task_id: record.subject.task_id().map(str::to_string),
            workflow: record.workflow.clone(),
            worktree: worktree.map(|worktree| worktree.path.clone()).filter(made),
            phase,
            lane: record.lane.as_ref().map(|lane| lane.id.clone()),
            definition_commit: current.and_then(|attempt| attempt.definition_commit.clone()),
            attempt_dir,
            trees: trees.into_iter().filter(made).collect(),
            claims,
            sessions,
            verify_program,
            judge: definition.and_then(|definition| definition.judge),
            engine: self.clone(),
        };
        Some((run_ref, state))
    }

    /// Records what the current attempt of `run` starts from, from the first check that gives
    /// it, while success ends are verified; nothing when the attempt has it already or was
    /// replaced meanwhile, and nothing yet while its start waits for its preflight (its trees
    /// are not made, so their heads cannot be read): the release of the gate records it then.
    pub(crate) fn record_start_fingerprint(&self, run: &str, cx: &mut App) {
        if !self.verifies_ends(cx) || self.lifecycle().is_gated(run) {
            return;
        }
        let Some(attempt) = self.attempt_of(run) else {
            return;
        };
        let Some((run_ref, state)) = self.run_ref(run, attempt, VerifyPhase::Pre) else {
            return;
        };
        if state.start_fingerprint.is_some() {
            return;
        }
        let checks = RunEndChecks::all(cx);
        let engine = self.clone();
        let run = run.to_string();
        cx.spawn(async move |cx| {
            for check in checks {
                let digest = cx.update(|cx| check.start_fingerprint(&run_ref, cx)).await;
                let Some(digest) = digest else {
                    continue;
                };
                if engine.attempt_of(&run) != Some(attempt) || engine.lifecycle().is_gated(&run) {
                    return;
                }
                if let Err(refusal) = engine.lifecycle().record_start_fingerprint(&run, digest) {
                    log::warn!(
                        "workflows: run {run} could not record what it started from: {refusal}"
                    );
                }
                return;
            }
        })
        .detach();
    }

    /// `then` on the lifecycle, then, when `run` had not begun before it (a start that waited on
    /// the environment goes on, its trees made now), records what it starts from.
    pub(crate) fn act_on_start(
        &self,
        run: &str,
        cx: &mut App,
        then: impl FnOnce(&Self, &mut App) -> Result<(), crate::Refusal>,
    ) -> Result<(), crate::Refusal> {
        let begun = self.lifecycle().runtime().has_begun(run);
        then(self, cx)?;
        if !begun {
            self.record_start_fingerprint(run, cx);
        }
        Ok(())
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
        let Some(mut step) = self.run_phase(run, attempt, VerifyPhase::Pre, cx).await else {
            return false;
        };
        // The judge runs only after every check passed, so it never clears a failure.
        if step == VerifyStep::Pass {
            match self.judge_end(run, attempt, cx).await {
                Some(judged) => step = judged,
                None => return false,
            }
        }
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

    /// The judge of step A, once every `Pre` check passed: `Pass` when no judge reads the run
    /// or it said `pass` (`Judged { pass }` recorded), `Wait` when it gave no verdict. `None`
    /// when the end goes no further: the judge said `halt` (`Judged { halt }` recorded, the run
    /// halted), the attempt stopped waiting at its end while the judge ran (a drain, a crash,
    /// a halt: nothing is recorded, and step A runs again from its start), or the verdict could
    /// not be written.
    async fn judge_end(&self, run: &str, attempt: u32, cx: &mut AsyncApp) -> Option<VerifyStep> {
        let stops = cx.update(|_| self.lifecycle().runtime().process_stops(run));
        let Some(judge) = cx.update(|cx| RunEndChecks::judge(cx)) else {
            return Some(VerifyStep::Pass);
        };
        let judging = cx.update(|cx| {
            let (run_ref, state) = self.run_ref(run, attempt, VerifyPhase::Pre)?;
            Some(judge.judge(&run_ref, &state, cx))
        })?;
        let Some(task) = judging else {
            return Some(VerifyStep::Pass);
        };
        let answer = task.await;
        if !cx.update(|_| self.still_verifying(run, attempt, stops)) {
            log::info!(
                "workflows: run {run}, attempt {attempt} stopped waiting at its end while its \
                 judge ran; its answer is not recorded"
            );
            return None;
        }
        let (verdict, why) = match answer {
            JudgeStep::Verdict { verdict, why } => (verdict, why),
            JudgeStep::Wait(failure) => return Some(VerifyStep::Wait(failure)),
        };
        cx.update(|cx| {
            let recorded = self.lifecycle().record_judged(run, verdict, why);
            if verdict == JudgeVerdict::Halt {
                self.publish(cx);
            }
            match recorded {
                Ok(()) => (verdict == JudgeVerdict::Pass).then_some(VerifyStep::Pass),
                Err(refusal) => {
                    log::warn!("workflows: run {run} could not record its judge: {refusal}");
                    None
                }
            }
        })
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
            if passed {
                cx.update(|cx| {
                    if let Some((run_ref, _)) = self.run_ref(run, attempt, VerifyPhase::Post) {
                        for observer in RunEndChecks::observers(cx) {
                            observer(&run_ref, cx);
                        }
                    }
                });
            }
            return passed.then_some(Settlement::Succeed);
        }
        Some(cx.update(|cx| self.not_passed(run, VerifyPhase::Post, step, cx)))
    }
}

/// What the results of `state` claim ([`crate::outcomes::collect`]), each document where it must
/// be in the run's final tree.
fn claims(
    definition: &bongos_workflow_model::Definition,
    state: &RunState,
    worktree: &crate::worktrees::RunWorktree,
) -> RunClaims {
    use crate::outcomes::{self, RunOutcome};
    let mut claims = RunClaims::default();
    for reported in outcomes::collect(definition, state) {
        match reported.outcome {
            RunOutcome::MergedPr { url } => claims.merged_prs.push(url),
            RunOutcome::Document { path } => {
                let root = outcomes::source_root(worktree, &reported.key, &path);
                claims.documents.push(DocumentClaim { path, root });
            }
            RunOutcome::Pr { url, .. } if !url.is_empty() => claims.prs.push(url),
            RunOutcome::Pr { .. } | RunOutcome::Tasks { .. } => {}
        }
    }
    claims.project_writes = project_writes(definition, state);
    claims
}

/// The commit of each document a `document-write` step of `state` landed and the item of each
/// push a `queue-push` step added, in the order they finished. A push that folded into an item
/// already queued (`duplicate`) changed nothing, so it is not a write.
pub(crate) fn project_writes(
    definition: &bongos_workflow_model::Definition,
    state: &RunState,
) -> Vec<String> {
    use bongos_workflow_model::validate::{DOCUMENT_WRITE, QUEUE_PUSH};
    state
        .finished
        .iter()
        .filter(|finished| finished.succeeded())
        .filter_map(|finished| {
            let program = definition.node(&finished.key.node)?.program()?;
            let result = finished.result.as_ref()?;
            let written = match program {
                DOCUMENT_WRITE => result.pointer("/document/commit"),
                QUEUE_PUSH if !folded(result) => result.get("item"),
                _ => None,
            }?;
            written.as_str().map(str::to_string)
        })
        .collect()
}

/// Whether the result of a `queue-push` step says its push folded into a queued item.
fn folded(result: &serde_json::Value) -> bool {
    result.get("duplicate").and_then(serde_json::Value::as_bool) == Some(true)
}

/// The stream of the last try of each step that finished in `state`, where it exists.
fn sessions(state: &RunState, attempt_dir: &std::path::Path) -> Vec<PathBuf> {
    let mut keys: Vec<&NodeKey> = Vec::new();
    for finished in &state.finished {
        if !keys.contains(&&finished.key) {
            keys.push(&finished.key);
        }
    }
    keys.into_iter()
        .filter_map(|key| {
            let last = state.last_finish(key)?;
            let stream = crate::run_view::try_dir(attempt_dir, key, last.try_number)
                .join(crate::runner_claude::STREAM_FILE);
            stream.is_file().then_some(stream)
        })
        .collect()
}
