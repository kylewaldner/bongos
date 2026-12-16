//! What `task: show blockers` says about a blocker's lane: who owns it, its run and the node in
//! flight, and, when nothing runs it, why. The reason is read from the lanes state, not from a
//! fresh pick: the picker's per-leaf reason from the dispatcher's last pick ([`LaneRuns`]) when it
//! has one, else the wait the owner's lane recorded or the owner's own state.

use bongos_lanes_model::{LaneState, LanesState, OwnerState, RunSubject, TaskId};
use bongos_work_engine::BlockerSource;
use bongos_work_engine::Standing;
use bongos_workflow::WorkflowEngine;
use gpui::App;

use crate::runs::LaneRuns;
use crate::wait_text::WaitTextFormatters;

/// The [`BlockerSource`] over the lanes' state.
pub struct LaneBlockers {
    runs: LaneRuns,
}

impl LaneBlockers {
    pub fn new(runs: LaneRuns) -> Self {
        Self { runs }
    }
}

impl BlockerSource for LaneBlockers {
    fn standing(&self, project: &str, task: &str, top: &str, cx: &App) -> Option<Standing> {
        let picked = self.runs.pick_reason(project, &TaskId::new(task));
        let Some(state) = self.runs.state_owning(&TaskId::new(top)) else {
            let reason = picked?;
            return Some(Standing {
                picker_reason: Some(WaitTextFormatters::global(cx).text(&reason)),
                ..Standing::default()
            });
        };
        let wait_text = WaitTextFormatters::global(cx);
        let mut standing = standing_in(&state, &wait_text, task, top);
        // A leaf nothing runs shows the picker's own reason over the lane's recorded wait or idle
        // text, but never over a halted owner's recorded reason.
        let halted = state
            .owners
            .get(&TaskId::new(top))
            .is_some_and(|owner| owner.state == OwnerState::Halted);
        if standing.run.is_none()
            && !halted
            && let Some(reason) = picked
        {
            standing.picker_reason = Some(wait_text.text(&reason));
        }
        if let Some(run) = &standing.run
            && let Some(engine) = cx.try_global::<WorkflowEngine>()
        {
            let nodes: Vec<String> = engine
                .lifecycle()
                .state(run)
                .map(|state| state.running.keys().map(|key| key.node.clone()).collect())
                .unwrap_or_default();
            standing.node = (!nodes.is_empty()).then(|| nodes.join(", "));
        }
        Some(standing)
    }
}

/// The standing of `task`, under the top-level task `top`, in `state`: the owner lane and state,
/// the run of the job on `task`, and, with no such job, why the owner's lane is not on it.
pub fn standing_in(
    state: &LanesState,
    wait_text: &WaitTextFormatters,
    task: &str,
    top: &str,
) -> Standing {
    let owner = state.owners.get(&TaskId::new(top));
    let lane = owner.and_then(|owner| owner.lane.clone());
    let job = state.lanes.values().find_map(|lane| {
        let job = lane.job.as_ref()?;
        matches!(&job.subject, RunSubject::Task(subject) if subject.0 == task).then_some(job)
    });
    let mut standing = Standing {
        owner_lane: lane.as_ref().map(ToString::to_string),
        owner_state: owner.map(|owner| owner.state.to_string()),
        run: job.map(|job| job.run_id.clone()),
        ..Standing::default()
    };
    if job.is_none() {
        standing.picker_reason = not_running_reason(state, wait_text, owner, lane.as_ref());
    }
    standing
}

fn not_running_reason(
    state: &LanesState,
    wait_text: &WaitTextFormatters,
    owner: Option<&bongos_lanes_model::OwnerRecord>,
    lane: Option<&bongos_lanes_model::LaneId>,
) -> Option<String> {
    let owner = owner?;
    if let Some(record) = lane.and_then(|lane| state.lanes.get(lane))
        && record.state == LaneState::Waiting
        && let Some(reason) = &record.reason
    {
        return Some(wait_text.text(reason));
    }
    match (owner.state, &owner.reason) {
        (OwnerState::Active, _) => Some("its lane is between jobs".to_string()),
        (state, Some(reason)) => Some(format!("owner {state}: {reason}")),
        (state, None) => Some(format!("owner {state}")),
    }
}
