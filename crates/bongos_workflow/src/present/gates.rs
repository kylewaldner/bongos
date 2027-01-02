//! Gates and what they tell the app (D14, D15): the `workflows` [`NeedsYouSource`] (a leaf with a
//! branch at a gate, a failed run, an interrupted run or a run held on a check without a verdict
//! needs Kyle, and feature 03 rolls that up through every ancestor). The toasts, one with an
//! "Open run" action per gate or failure, are the views' [`crate::ViewHooks::on_event`].
//!
//! A gate itself is two events in the run log: the runtime appends `GateOpened` the moment the
//! scheduler offers it, which sets that branch waiting on Kyle (the other branches of a fan-out
//! keep running); the lifecycle queues a [`crate::lifecycle::WorkflowEvent::Changed`] in the same update, and
//! [`WorkflowEngine::publish`] tells the sources then. The gate is in the log, so a reload shows
//! it open again.

use std::rc::Rc;

use bongos_work::registry_engine::{NeedsYou, NeedsYouRegistry, NeedsYouSource};
use bongos_workflow_model::RunState;
use bongos_workflow_model::record::{CapReached, ConsentPending, EndState};
use gpui::App;

use crate::engine::WorkflowEngine;
use crate::lifecycle::Lifecycle;
use crate::runtime::Runner;

/// What a run says it needs from Kyle, one line per reason, in the words of the work view.
pub fn reasons(state: &RunState) -> Vec<String> {
    if state.cancelled {
        return Vec::new();
    }
    match &state.ended {
        Some((EndState::Failed, failure)) => {
            let detail = failure
                .as_ref()
                .map(|failure| failure.detail.trim())
                .filter(|detail| !detail.is_empty())
                .or_else(|| failure.as_ref().map(|failure| failure.reason.label()))
                .unwrap_or("unknown reason");
            return vec![format!("run failed: {detail}")];
        }
        Some(_) => return Vec::new(),
        None => {}
    }
    let mut found: Vec<String> = state.cap_reached.iter().map(CapReached::reason).collect();
    found.extend(
        state
            .open_gates
            .values()
            .map(|question| format!("gate: {question}")),
    );
    if !state.interrupted.is_empty() {
        found.push("run interrupted".to_string());
    }
    found.extend(
        state
            .held
            .values()
            .map(|failure| format!("check had no verdict: {}", failure.detail.trim())),
    );
    // Waiting at its end while its graph edits land. A gate opens only once they landed (the
    // final merge), so with one open the run waits on that, not on the landing.
    if state.ending.is_some() && state.open_gates.is_empty() {
        found.push(crate::graph_edits::RUN_END_LANDING.to_string());
    }
    if let Some(pending) = &state.consent_pending {
        found.push(format!(
            "sandbox: {} needs your answer",
            pending_node(pending)
        ));
    }
    found
}

/// The node a pending sandbox ask names: the first key it holds.
pub fn pending_node(pending: &ConsentPending) -> &str {
    pending.keys.first().map_or("", |key| key.node.as_str())
}

/// The tasks of the active runs that need Kyle, with why: the runs this process drives and those
/// it shows for another process.
#[cfg(test)]
pub(crate) fn needs_you<R: Runner>(lifecycle: &Lifecycle<R>) -> Vec<NeedsYou> {
    needs_you_with(lifecycle, |_, reason| reason)
}

/// [`needs_you`] with each reason passed through `word` with its run first.
fn needs_you_with<R: Runner>(
    lifecycle: &Lifecycle<R>,
    word: impl Fn(&str, String) -> String,
) -> Vec<NeedsYou> {
    let mut found = Vec::new();
    for run in lifecycle.shown_active_runs() {
        // A test-mode run asks nothing of anyone.
        if lifecycle.is_test_run(&run) {
            continue;
        }
        let Some(shown) = lifecycle.shown(&run) else {
            continue;
        };
        let (state, task) = (shown.state(), shown.task_of());
        for reason in reasons(state) {
            found.push(NeedsYou {
                task_id: task.to_string(),
                reason: word(&run, reason),
            });
        }
    }
    found
}

/// Reports the runs that need Kyle from the engine's lifecycle.
struct WorkflowNeedsYou {
    engine: WorkflowEngine,
}

impl NeedsYouSource for WorkflowNeedsYou {
    fn needs_you(&self, cx: &App) -> Vec<NeedsYou> {
        // A run waiting while its run-end graph edits land says how the landing waits.
        let lifecycle = self.engine.lifecycle();
        needs_you_with(&lifecycle, |run, reason| {
            if reason != crate::graph_edits::RUN_END_LANDING {
                return reason;
            }
            crate::graph_edits::run_end_line(&lifecycle, run, cx).unwrap_or(reason)
        })
    }
}

/// Registers the `workflows` needs-you source over `engine`, and hands each event to the views
/// (the toasts) and then to the status item.
pub fn register(engine: &WorkflowEngine, cx: &mut App) {
    NeedsYouRegistry::add_source(
        crate::sources::SOURCE_NAME,
        Rc::new(WorkflowNeedsYou {
            engine: engine.clone(),
        }),
        cx,
    );
    let engine = engine.clone();
    WorkflowEngine::observe(cx, move |event, cx| {
        crate::view_hooks::ViewHooks::call_on_event(&engine, event, cx);
        crate::view_hooks::ViewHooks::call_changed(cx);
    });
}
