//! Queue-item triggers, run-ended triggers, and the job ends of the runs a consumer started; and
//! the writer's watch that evaluates them and the conditions' pending rows.
//!
//! - A queue trigger (`on = { queue, consume }`) is evaluated at a writer start and after every
//!   write of the `queues` or `triggers` namespace ([`Triggers::evaluate_queues`]): a push, an
//!   item's end, a firing's result. A consumer (`consume = true`) claims, in its claim's
//!   transaction, the oldest open item of the queue without a refused start, and starts its
//!   workflow on it with the item's fields as inputs (on the item's task when its queue sets
//!   `task_field`). It fires only while the run it last started is over, so it works one item at
//!   a time; with no such item it writes nothing. A copying trigger (`consume = false`) starts one
//!   run per item pushed after its first evaluation, on a copy of the fields, leaving the item for
//!   lanes; its key is the item id, and it too waits for its last run. Lanes claim items in their
//!   pick's transaction of the same writer, so a lane and a consumer never take one item.
//! - The runs a consumer started end as a lane job's do ([`Triggers::run_changed`]): a success
//!   makes the item `Done`; a failed run is closed (the consumer started it, so it may close it)
//!   and that close counts an attempt with the failure, reopening or exhausting the item; a cancel
//!   with no failure reopens it with no attempt; while the run is halted or waits on a person the
//!   claim stays. A start that was refused reopened the item with `refused` set in the transaction
//!   that recorded the refusal, so the consumer does not take it again until the refusal clears.
//!   A consumer whose action has no run (`push`, `dispatcher`) makes the item `Done` in the
//!   transaction that records the action, and a failure of it reopens the item that way. A failed
//!   run that still holds its item (its close failed) keeps the consumer from taking the next.
//! - A `run_ended` trigger fires once per run of its workflow that ends with its result, keyed
//!   `run <run id>` in its history, so an event told again does not fire it again. An end that
//!   comes while the writer is drained is kept as a pending row and fires after the drain (see
//!   `trigger_conditions`).

use std::rc::Rc;

use bongos_pools_model::On;
use bongos_pools_model::decl::RunResult;
use bongos_workflow::{RunStatus, WorkflowEvent};
use bongos_workflow_model::FailureReason;
use gpui::{App, Task};

use crate::queues::{
    Repair, TriggerRunEnd, settle_remote_copies, settle_trigger_claim, trigger_claim_runs,
};
use crate::triggers::{FireWith, Take, Triggers};
use crate::{FireOutcome, Firing};

/// The note a consumer's failed run is closed with.
pub const CLOSED_BY_TRIGGER: &str = "closed by its trigger: an attempt at its queue item failed";

impl Triggers {
    /// Evaluates every queue trigger once: a consumer claims and starts on the oldest open item
    /// without a refused start, a copying trigger on the oldest item pushed after its last copy,
    /// each only while its last run is over. With nothing to take nothing is written.
    pub fn evaluate_queues(&self, cx: &mut App) {
        if self.is_drained() {
            return;
        }
        let Some(queues) = self.queues() else {
            return;
        };
        for decl in self.decls().iter() {
            let On::Queue { queue, consume } = &decl.on else {
                continue;
            };
            let Some(declared) = queues.book.queue(self.project(), queue) else {
                log::debug!(
                    "triggers: {}: {}: queue {queue} is not declared",
                    self.project(),
                    decl.name
                );
                continue;
            };
            let take = if *consume {
                Take::Consume(declared)
            } else {
                Take::Copy(declared)
            };
            let with = FireWith {
                take: Some(take),
                ..FireWith::default()
            };
            let firing = Firing::Event { key: String::new() };
            match self.fire_with(&decl.name, firing, with, cx) {
                FireOutcome::Refused { why } | FireOutcome::Failed { why } => log::warn!(
                    "triggers: {}: {}: taking an item of {queue}: {why}",
                    self.project(),
                    decl.name
                ),
                _ => {}
            }
        }
    }

    /// Follows the run engine's changes of runs from now on ([`Triggers::run_changed`]), while
    /// these triggers live.
    pub fn observe_runs(&self, cx: &mut App) {
        let weak = Rc::downgrade(&self.0);
        self.0.parts.engine.clone().observe(
            Box::new(move |event, cx| {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                let WorkflowEvent::Changed { run, state, .. } = event;
                Triggers(inner).run_changed(run, *state, cx);
            }),
            cx,
        );
    }

    /// What run `run` reaching `state` means here: the item a consumer claimed for it is settled,
    /// and the `run_ended` triggers of its workflow and result fire.
    pub fn run_changed(&self, run: &str, state: RunStatus, cx: &mut App) {
        if let Some(project) = self.0.parts.engine.run_project(run)
            && project != self.project()
        {
            return;
        }
        self.settle_consumed(run, state, cx);
        if state == RunStatus::Failed {
            self.file_failed_run(run, None, cx);
        } else if state == RunStatus::Cancelled
            && let Some(reason @ (FailureReason::JobTimeLimit | FailureReason::UsageLimit)) =
                self.0.parts.engine.cancel_reason(run)
        {
            // A cancel at the job's deadline is the time-limit stop the run ended with; one at a
            // usage limit left its commit without a verdict, so it is filed to be checked again.
            self.file_failed_run(run, Some(reason.to_string()), cx);
        }
        if matches!(state, RunStatus::Succeeded | RunStatus::Failed) {
            self.fire_run_ended(run, state, cx);
        }
        // A queue trigger waits for its last run to be over before it takes the next item.
        if !crate::triggers::blocks_firing(state) {
            let triggers = self.clone();
            cx.defer(move |cx| triggers.evaluate_queues(cx));
        }
    }

    /// The trigger that started `run`, when one of this project's did.
    fn trigger_of(&self, run: &str) -> Option<String> {
        self.decls().iter().find_map(|decl| {
            let record = self.record(&decl.name).ok().flatten()?;
            let started = record.last_run.as_deref() == Some(run)
                || record
                    .history
                    .iter()
                    .any(|entry| entry.run.as_deref() == Some(run));
            started.then(|| decl.name.clone())
        })
    }

    /// Files the failed trigger run `run` as a stop, once, through the stop gate. A run that
    /// holds a lane claim (this engine is a lane job) is left to the lane's give-back. The gate is
    /// read here, and the filing runs on the background executor: a sink over a remote authority
    /// blocks on its queue, which must not happen on this thread. A failure is logged there.
    /// `failure` is the failure to file when the engine holds none for the run (a cancel).
    fn file_failed_run(&self, run: &str, failure: Option<String>, cx: &mut App) {
        let Some(source) = self.0.stop_gate.borrow().clone() else {
            return;
        };
        let Some(trigger) = self.trigger_of(run) else {
            return;
        };
        let engine = self.0.parts.engine.clone();
        let failed = crate::trigger_stops::FailedRun {
            run: run.to_string(),
            workflow: engine.run_workflow(run),
            task: None,
            failure: engine.run_failure(run).or(failure),
            trigger,
            lane_claimed: self.hosted_role() == crate::HostedRole::Lane,
            hosted_run: (self.hosted_role() != crate::HostedRole::Unhosted)
                .then(|| self.0.hosted_run.borrow().clone())
                .flatten(),
            time_limits: false,
            usage_cut: engine.cancel_reason(run) == Some(FailureReason::UsageLimit),
            tests: Vec::new(),
        };
        let reporting = crate::trigger_stops::run_reporting(cx);
        let tests = if reporting {
            let filter = bongos_workflow::project_writes::write_filter(cx);
            engine
                .failing_tests(run)
                .into_iter()
                .map(|line| match &filter {
                    Some(filter) => filter.text(&line),
                    None => line,
                })
                .collect()
        } else {
            Vec::new()
        };
        let failed = crate::trigger_stops::FailedRun {
            time_limits: reporting,
            tests,
            ..failed
        };
        if crate::trigger_stops::stop_facts(&failed).is_none() {
            return;
        }
        let gate = source(cx);
        if !gate.project_writes || gate.sink.is_none() {
            return;
        }
        self.0
            .parts
            .background
            .spawn(async move {
                crate::trigger_stops::file_failed_run(gate, &failed);
            })
            .detach();
    }

    /// Whether an item of the queues is claimed by a trigger for `run`.
    fn holds_item(&self, run: &str) -> bool {
        let Some(writer) = self.writer() else {
            return false;
        };
        writer
            .read(|read| trigger_claim_runs(read))
            .is_ok_and(|runs| runs.iter().any(|claimed| claimed == run))
    }

    fn settle_consumed(&self, run: &str, state: RunStatus, cx: &mut App) {
        let end = match state {
            RunStatus::Succeeded => TriggerRunEnd::Succeeded,
            RunStatus::Cancelled => TriggerRunEnd::Cancelled {
                failure: self.0.parts.engine.run_failure(run),
                facts: self.0.parts.engine.run_attempt_facts(run),
            },
            // A failed run can still be retried, so the item never reopens beside it: the run is
            // closed first (after this change is told), and that close settles the attempt.
            RunStatus::Failed => {
                if self.holds_item(run) {
                    let triggers = self.clone();
                    let run = run.to_string();
                    cx.defer(move |cx| triggers.close_failed(&run, cx));
                }
                return;
            }
            // Halted, paused or waiting on a person: the claim stays with the run.
            _ => return,
        };
        self.settle_item(run, &end);
    }

    /// Closes the failed run `run` that holds a consumer's item and settles the item as closed
    /// with its failure. The engine's own change for the close finds the item settled.
    fn close_failed(&self, run: &str, cx: &mut App) {
        if !self.holds_item(run) {
            return;
        }
        let engine = self.0.parts.engine.clone();
        log::info!(
            "triggers: {}: cancelling run {run}: {CLOSED_BY_TRIGGER}",
            self.project()
        );
        if let Err(error) = engine.cancel_run(run, cx) {
            log::error!(
                "triggers: {}: closing the failed run {run}: {error}; its item stays claimed \
                 until the run is retried or cancelled",
                self.project()
            );
            return;
        }
        let failure = engine
            .run_failure(run)
            .unwrap_or_else(|| "failed".to_string());
        self.settle_item(
            run,
            &TriggerRunEnd::Cancelled {
                failure: Some(failure),
                facts: engine.run_attempt_facts(run),
            },
        );
    }

    fn settle_item(&self, run: &str, end: &TriggerRunEnd) {
        if !self.holds_item(run) {
            return;
        }
        let (Some(writer), Some(queues)) = (self.writer(), self.queues()) else {
            return;
        };
        let limits = (queues.limits)();
        let now = (queues.now)();
        let project = self.project().to_string();
        let max_attempts = |queue: &str| {
            queues
                .book
                .queue(&project, queue)
                .and_then(|queue| queue.max_attempts)
                .unwrap_or(limits.max_attempts)
        };
        // Self-healing decides as on a lane's claim: under a remote authority the remote's settle
        // swap files the repair and requeues the subject, so only the notice is written here.
        let remote = self.remote_queues();
        let rule = (queues.repair)().map(|rule| {
            let decl = queues.book.queue(&project, &rule.queue);
            rule.declared_by(decl.as_ref())
        });
        let repair = Repair {
            rule: rule.as_ref(),
            remote: remote.is_some(),
        };
        match writer
            .transact(|tx| settle_trigger_claim(tx, run, end, limits, max_attempts, &now, repair))
        {
            // Under a remote authority the item is settled there too: done once, or open again
            // for the next evaluation (which follows this change) to take.
            Ok(Some(item)) => settle_remote_copies(remote.as_deref(), &[item]),
            Ok(None) => {}
            Err(error) => log::error!(
                "triggers: {project}: settling the queue item of run {run} ({end:?}): {error:#}"
            ),
        }
    }

    /// Fires every `run_ended` trigger whose workflow and result `run` ended with, keyed by the
    /// run.
    fn fire_run_ended(&self, run: &str, state: RunStatus, cx: &mut App) {
        let engine = self.0.parts.engine.clone();
        let workflow = engine.run_workflow(run);
        let ended = match state {
            RunStatus::Succeeded => RunResult::Succeeded,
            _ => RunResult::Failed,
        };
        for decl in self.decls().iter() {
            let On::RunEnded {
                workflow: named,
                result,
            } = &decl.on
            else {
                continue;
            };
            if *result != ended {
                continue;
            }
            if named
                .as_ref()
                .is_some_and(|named| workflow.as_ref() != Some(named))
            {
                continue;
            }
            if self.is_drained() {
                // Refused for good while the writer moves, the end would never fire: it is kept
                // for the writer that takes over, or for this one's take-back.
                self.defer_run_ended(&decl.name, run);
                continue;
            }
            let firing = Firing::Event {
                key: format!("run {run}"),
            };
            match self.fire(&decl.name, firing, cx) {
                FireOutcome::Refused { why } | FireOutcome::Failed { why } => log::warn!(
                    "triggers: {}: {} on the end of run {run}: {why}",
                    self.project(),
                    decl.name
                ),
                _ => {}
            }
        }
    }

    /// Evaluates the queue triggers now and after every write of the `queues` or `triggers`
    /// namespace of the project's store, while the writer lives; dropping the task stops it.
    pub fn run_watch(&self, cx: &mut App) -> Task<()> {
        if !self.hosted_role().sweeps_triggers() {
            return Task::ready(());
        }
        let Some(writer) = self.writer() else {
            return Task::ready(());
        };
        let mut events = writer.subscribe();
        drop(writer);
        let weak = Rc::downgrade(&self.0);
        let async_cx = cx.to_async();
        // What changed while no writer ran (or before the declarations were read) is seen now.
        self.evaluate_conditions();
        self.fire_pending(cx);
        self.evaluate_queues(cx);
        self.0.parts.foreground.spawn(async move {
            use futures::StreamExt as _;
            while let Some(event) = events.next().await {
                let bongos_project_repo::StateEvent::Changed { namespaces, .. } = event;
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                let triggers = Triggers(inner);
                let named = |name: &str| namespaces.iter().any(|namespace| namespace == name);
                // A done record written alone runs no state hook: the conditions are evaluated
                // again against their stored values.
                if named(bongos_checks::OWED_NAMESPACE) || named(bongos_checks::DONE_NAMESPACE) {
                    triggers.evaluate_conditions();
                }
                if named(crate::TRIGGERS_NAMESPACE) {
                    async_cx.update(|cx| triggers.fire_pending(cx));
                }
                if named(bongos_pools_model::QUEUES_NAMESPACE) || named(crate::TRIGGERS_NAMESPACE) {
                    async_cx.update(|cx| triggers.evaluate_queues(cx));
                }
            }
        })
    }
}
