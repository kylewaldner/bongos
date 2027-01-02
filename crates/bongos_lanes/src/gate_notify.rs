//! One desktop notification per gate a lane's run waits at. The process that holds the project's
//! writer (a window, or the engine host) observes the workflow engine; when a run of a lane waits
//! on a person it records each open gate once and hands it to `bongos_notify`, which decides it
//! against the `notifications` settings and where this process sits: a host with window clients
//! forwards it to them, a focused window drops it, and a command-line client attached to the
//! host changes nothing. Nothing is recorded while `notifications.enabled` or
//! `notifications.lane_gates` is off, so turning them on later still notifies the open gates.
//! [`record_gate`] records each notified gate in the store, so repeated events and a restart stay
//! quiet.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Result;
use bongos_lanes_model::LanesState;
use bongos_notify::{Event, Source};
use bongos_project_repo::StateWriter;
use bongos_workflow::{RunStatus, WorkflowEngine, WorkflowEvent};
use bongos_workflow_model::record::NodeKey;
use gpui::App;
use settings::Settings as _;

use crate::LanesSettings;
use crate::notify::record_gate;
use crate::store::read_state_in;

/// Records the gates in `gates` of the run `run_id` that were not recorded yet, at time `now`,
/// when the run belongs to a lane in the state read inside the transaction. Returns their events,
/// to send only after the transaction committed; a failed transaction returns an error and
/// records nothing.
pub fn record_open_gates(
    writer: &StateWriter,
    run_id: &str,
    gates: &BTreeMap<NodeKey, String>,
    now: &str,
) -> Result<Vec<Event>> {
    if gates.is_empty() {
        return Ok(Vec::new());
    }
    writer.transact(|tx| {
        let state = read_state_in(tx)?;
        let Some(lane) = lane_of_run(&state, run_id) else {
            return Ok(Vec::new());
        };
        let title = format!("{lane} needs you");
        let mut pending = Vec::new();
        for (key, question) in gates {
            pending.extend(record_gate(
                tx,
                run_id,
                &key.to_string(),
                &title,
                question,
                now,
            )?);
        }
        Ok(pending)
    })
}

/// Notifies the gates in `gates` of the lane run `run_id` that were not notified yet: records
/// them ([`record_open_gates`]) and, once that committed, hands each to [`bongos_notify::notify`].
/// Returns how many were handed on. Nothing is recorded or sent while lane gate notifications are
/// off.
pub fn notify_open_gates(
    writer: &StateWriter,
    run_id: &str,
    gates: &BTreeMap<NodeKey, String>,
    now: &str,
    cx: &mut App,
) -> Result<usize> {
    if !bongos_notify::enabled(Source::LaneGates, cx) {
        return Ok(0);
    }
    let events = record_open_gates(writer, run_id, gates, now)?;
    let count = events.len();
    for event in events {
        bongos_notify::notify(event, cx);
    }
    Ok(count)
}

fn lane_of_run(state: &LanesState, run_id: &str) -> Option<String> {
    state
        .lanes
        .values()
        .find(|lane| lane.job.as_ref().is_some_and(|job| job.run_id == run_id))
        .map(|lane| lane.id().to_string())
}

/// Starts notifying the gates of lane runs in this process, when it holds the writer of the only
/// project open here (a window or the engine host); a process without the writer leaves them to
/// the one that has it.
pub fn observe_gates(cx: &mut App) {
    WorkflowEngine::observe(cx, |event, cx| {
        let WorkflowEvent::Changed { run, state, .. } = event;
        if *state != RunStatus::WaitingOnYou || !LanesSettings::get_global(cx).enabled {
            return;
        }
        let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() else {
            return;
        };
        let gates = match engine.read(|view| view.state(run)) {
            Some(state) => state.open_gates,
            None => return,
        };
        let Some(writer) = sole_writer(cx) else {
            return;
        };
        let now = chrono::Utc::now().to_rfc3339();
        if let Err(error) = notify_open_gates(&writer, run, &gates, &now, cx) {
            log::warn!("lanes: the gate notification of run {run} failed: {error:#}");
        }
    });
}

/// The writer of the only project repository open here.
pub(crate) fn sole_writer(cx: &App) -> Option<Arc<StateWriter>> {
    let repos = bongos_work_engine::project_repos::OpenProjectRepos::listed(cx);
    let [project] = repos.as_slice() else {
        return None;
    };
    project
        .repo()
        .state()
        .and_then(|state| state.writer())
        .cloned()
}
