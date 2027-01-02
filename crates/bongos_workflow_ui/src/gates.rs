//! The toasts of gates (D15): one toast with an "Open run" action per gate newly open, per failed
//! run and per pending sandbox ask, shown in the active window. The engine's half, the
//! `workflows` needs-you source, lives in [`bongos_workflow::gates`].

use std::collections::{BTreeMap, BTreeSet};

use bongos_workflow_model::record::EndState;
use bongos_workflow_model::{NodeKey, RunState};
use gpui::{App, Global};
use workspace::notifications::NotificationId;
use workspace::{MultiWorkspace, Toast};

use crate::actions::workflow;
use bongos_workflow::engine::WorkflowEngine;
use bongos_workflow::gates::{pending_node, reasons};
use bongos_workflow::lifecycle::{Lifecycle, RunId, WorkflowEvent};
use bongos_workflow::runtime::Runner;

/// One toast to show: a gate opened or a run failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub run: RunId,
    pub message: String,
}

/// The gates and failures that already had their toast, so an update that changes nothing about
/// them shows none.
#[derive(Default)]
pub struct Announced {
    gates: BTreeMap<RunId, BTreeSet<NodeKey>>,
    failed: BTreeSet<RunId>,
    asked: BTreeSet<RunId>,
}

impl Announced {
    /// The toasts `state` of `run` earns that were not shown yet: one per gate newly open, one for
    /// a failure, one for a sandbox ask while it is pending. A gate that closed and opens again (a revision) earns a new one.
    pub fn notices(&mut self, run: &str, state: &RunState) -> Vec<Notice> {
        let mut found = Vec::new();
        let open: BTreeSet<NodeKey> = state.open_gates.keys().cloned().collect();
        let before = self.gates.entry(run.to_string()).or_default();
        for key in open.difference(before) {
            let question = &state.open_gates[key];
            found.push(Notice {
                run: run.to_string(),
                message: format!("Workflow needs you at {}: {question}", key.node),
            });
        }
        *before = open;
        match &state.consent_pending {
            Some(pending) => {
                if self.asked.insert(run.to_string()) {
                    found.push(Notice {
                        run: run.to_string(),
                        message: format!(
                            "Workflow sandbox: {} needs your answer",
                            pending_node(pending)
                        ),
                    });
                }
            }
            None => {
                self.asked.remove(run);
            }
        }
        let failed = matches!(state.ended, Some((EndState::Failed, _)));
        if failed {
            if self.failed.insert(run.to_string()) {
                let reason = reasons(state).into_iter().next().unwrap_or_default();
                found.push(Notice {
                    run: run.to_string(),
                    message: format!("Workflow {reason}"),
                });
            }
        } else {
            self.failed.remove(run);
        }
        found
    }
}

/// The toasts shown, for tests.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Delivered(pub Vec<Notice>);

#[cfg(test)]
impl Global for Delivered {}

#[derive(Default)]
struct AnnouncedGlobal(Announced);

impl Global for AnnouncedGlobal {}

/// Shows `notice` as a toast with an "Open run" action in the active window, if there is one.
fn deliver(notice: Notice, cx: &mut App) {
    #[cfg(test)]
    cx.default_global::<Delivered>().0.push(notice.clone());
    let Some(window) = cx
        .active_window()
        .and_then(|window| window.downcast::<MultiWorkspace>())
    else {
        return;
    };
    window
        .update(cx, |multi, _, cx| {
            let toast = Toast::new(
                NotificationId::unique::<GateToast>(),
                notice.message.clone(),
            )
            .on_click("Open run", |_, cx| {
                cx.dispatch_action(&workflow::ShowRun);
            });
            multi
                .workspace()
                .update(cx, |workspace, cx| workspace.show_toast(toast, cx));
        })
        .ok();
}

/// The toast of a gate or a failure.
pub struct GateToast;

/// Hands one engine event on: the toasts it earns. The engine bumps the status item's revision
/// after it.
pub(crate) fn on_event(engine: &WorkflowEngine, event: &WorkflowEvent, cx: &mut App) {
    let WorkflowEvent::Changed { run, .. } = event;
    let notices = {
        let (test_run, state) = engine.read(|view| (view.is_test_run(run), view.state(run)));
        notices_of(
            &mut cx.default_global::<AnnouncedGlobal>().0,
            run,
            test_run,
            state,
        )
    };
    for notice in notices {
        deliver(notice, cx);
    }
}

/// The toasts run `run` of `lifecycle` earns now ([`Announced::notices`]); none for a test-mode
/// run, which sends no notification of any kind.
pub fn run_notices<R: Runner>(
    lifecycle: &Lifecycle<R>,
    announced: &mut Announced,
    run: &str,
) -> Vec<Notice> {
    notices_of(
        announced,
        run,
        lifecycle.is_test_run(run),
        lifecycle.state(run),
    )
}

/// The toasts of a run whose test-mode flag and state are read: none for a test-mode run.
fn notices_of(
    announced: &mut Announced,
    run: &str,
    test_run: bool,
    state: Option<RunState>,
) -> Vec<Notice> {
    if test_run {
        return Vec::new();
    }
    match state {
        Some(state) => announced.notices(run, &state),
        None => Vec::new(),
    }
}
