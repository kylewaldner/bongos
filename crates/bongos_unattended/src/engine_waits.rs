//! The open waits of a project as the writer's engine and state store hold them, and their
//! rechecks: a run's waits are rechecked through `WorkflowEngine::recheck_waits` with the
//! environment probe the app set; a lane's wait, from its `unattended` row, by the environment
//! handler's lane probe, which makes the lanes evaluate the lane again when it passes. A trigger's
//! wait has no probe yet and is refused.

use bongos_lanes_model::LaneId;
use bongos_project_repo::ProjectRepo;
use bongos_work::OpenProjectRepos;
use bongos_workflow::WorkflowEngine;
use bongos_workflow_model::ClearedBy;
use gpui::{App, Task};

use crate::participant::{Asked, ProbeTarget, WaitProbes};

/// The `kv` namespace of this feature's rows in a project's state store.
pub const UNATTENDED_NAMESPACE: &str = "unattended";

/// The prefix of a lane's environment wait row (`lane-wait/<lane id>`).
pub const LANE_WAIT_PREFIX: &str = "lane-wait/";

/// The prefix of a trigger's environment wait row (`trigger-wait/<trigger>`).
pub const TRIGGER_WAIT_PREFIX: &str = "trigger-wait/";

/// [`WaitProbes`] over the workflow engine and the project's state store.
#[derive(Default)]
pub struct EngineWaits;

fn repo_of(project: &str, cx: &App) -> Option<ProjectRepo> {
    OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .find(|repo| repo.location().id == project)
}

/// The runs of `project` live in this process's engine that wait on the environment.
fn waiting_runs(project: &str, cx: &App) -> Vec<String> {
    let (Some(engine), Some(repo)) = (cx.try_global::<WorkflowEngine>(), repo_of(project, cx))
    else {
        return Vec::new();
    };
    let runs = engine.live_runs_under(&repo.location().files);
    let lifecycle = engine.lifecycle();
    runs.into_iter()
        .filter(|run| {
            lifecycle
                .state(run)
                .is_some_and(|state| !state.env_waits.is_empty())
        })
        .collect()
}

/// The lanes and triggers of `project` with a wait row.
fn waiting_rows(project: &str, cx: &App) -> Vec<ProbeTarget> {
    let Some(repo) = repo_of(project, cx) else {
        return Vec::new();
    };
    let Some(state) = repo.state() else {
        return Vec::new();
    };
    let read = state.read(|read| {
        let kv = read.kv(UNATTENDED_NAMESPACE);
        Ok((kv.scan(LANE_WAIT_PREFIX)?, kv.scan(TRIGGER_WAIT_PREFIX)?))
    });
    match read {
        Ok((lanes, triggers)) => lanes
            .into_iter()
            .filter_map(|(key, _)| {
                key.strip_prefix(LANE_WAIT_PREFIX)
                    .map(|lane| ProbeTarget::Lane(lane.to_string()))
            })
            .chain(triggers.into_iter().filter_map(|(key, _)| {
                key.strip_prefix(TRIGGER_WAIT_PREFIX)
                    .map(|trigger| ProbeTarget::Trigger(trigger.to_string()))
            }))
            .collect(),
        Err(error) => {
            log::warn!("unattended: reading the wait rows of {project}: {error:#}");
            Vec::new()
        }
    }
}

impl WaitProbes for EngineWaits {
    fn open_waits(&self, project: &str, cx: &mut App) -> Vec<ProbeTarget> {
        waiting_runs(project, cx)
            .into_iter()
            .map(ProbeTarget::Run)
            .chain(waiting_rows(project, cx))
            .collect()
    }

    fn recheck(
        &self,
        project: &str,
        target: &ProbeTarget,
        asked: Asked,
        cx: &mut App,
    ) -> Result<Task<()>, String> {
        match target {
            ProbeTarget::Run(run) => {
                let engine = cx
                    .try_global::<WorkflowEngine>()
                    .cloned()
                    .ok_or_else(|| "No workflow engine runs here.".to_string())?;
                let by = match asked {
                    Asked::Timer => ClearedBy::Probe,
                    Asked::Command => ClearedBy::Recheck,
                };
                engine
                    .recheck_waits(run, by, cx)
                    .map_err(|refusal| refusal.to_string())
            }
            ProbeTarget::Lane(lane) => {
                let lane = LaneId::parse(lane).ok_or_else(|| format!("{lane} is not a lane"))?;
                let handler = crate::env::handler(cx).ok_or_else(|| {
                    format!("Nothing can check the environment of {target} here.")
                })?;
                Ok(handler.probe_lane(project, &lane, cx))
            }
            ProbeTarget::Trigger(_) => Err(format!(
                "Nothing can check the environment of {target} here."
            )),
        }
    }

    fn status(&self, project: &str, target: &ProbeTarget, cx: &mut App) -> String {
        if let ProbeTarget::Lane(lane) = target
            && let Some(handler) = crate::env::handler(cx)
        {
            return handler.lane_status(project, lane);
        }
        let ProbeTarget::Run(run) = target else {
            return format!("Rechecked {target}.");
        };
        let Some(engine) = cx.try_global::<WorkflowEngine>() else {
            return format!("Rechecked {target}.");
        };
        let state = engine.lifecycle().state(run);
        match state
            .as_ref()
            .and_then(|state| state.env_waits.values().next())
        {
            None => format!("Run {run} no longer waits on the environment."),
            Some(wait) => format!(
                "Run {run} still waits on the environment: {}",
                wait.reading.as_deref().unwrap_or(&wait.waits_for)
            ),
        }
    }
}
