//! The open waits of a project as the writer's engine and state store hold them, and their
//! rechecks: a run's waits are rechecked through `WorkflowEngine::recheck_waits` with the
//! environment probe the app set; a lane's wait, from its `unattended` row, by the environment
//! handler's lane probe, which makes the lanes evaluate the lane again when it passes; a
//! trigger's and the dispatcher's, from their rows, by the trigger waits. Every tick also keeps
//! the pools, notices and long marks of the runs' waits.

use bongos_lanes_model::LaneId;
use bongos_project_repo::ProjectRepo;
use bongos_work_engine::project_repos::OpenProjectRepos;
use bongos_workflow::WorkflowEngine;
use bongos_workflow_model::{ClearedBy, RunState};
use gpui::{App, AppContext as _, Task};

use crate::participant::{Asked, ProbeTarget, WaitProbes};

/// The `kv` namespace of this feature's rows in a project's state store.
pub const UNATTENDED_NAMESPACE: &str = "unattended";

/// The prefix of a lane's environment wait row (`lane-wait/<lane id>`).
pub const LANE_WAIT_PREFIX: &str = "lane-wait/";

pub use crate::trigger_waits::{DISPATCHER_WAIT_KEY, TRIGGER_WAIT_PREFIX};

/// [`WaitProbes`] over the workflow engine and the project's state store.
#[derive(Default)]
pub struct EngineWaits;

pub(crate) fn repo_of(project: &str, cx: &App) -> Option<ProjectRepo> {
    OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .find(|repo| repo.location().id == project)
}

/// The runs of `project` live in this process's engine that wait on the environment or on a
/// prerequisite.
fn waiting_runs(project: &str, cx: &App) -> Vec<String> {
    runs_where(project, cx, |state| {
        !state.env_waits.is_empty() || !state.prereq_waits.is_empty()
    })
}

/// The runs of `project` live in this process's engine whose state `keep` holds for.
fn runs_where(project: &str, cx: &App, keep: impl Fn(&RunState) -> bool) -> Vec<String> {
    let (Some(engine), Some(repo)) = (cx.try_global::<WorkflowEngine>(), repo_of(project, cx))
    else {
        return Vec::new();
    };
    let runs = engine.live_runs_under(&repo.location().files);
    engine.read(|view| {
        runs.into_iter()
            .filter(|run| view.state(run).is_some_and(|state| keep(&state)))
            .collect()
    })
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
        Ok((
            kv.scan(LANE_WAIT_PREFIX)?,
            kv.scan(TRIGGER_WAIT_PREFIX)?,
            kv.get(DISPATCHER_WAIT_KEY)?.is_some(),
        ))
    });
    match read {
        Ok((lanes, triggers, dispatcher)) => lanes
            .into_iter()
            .filter_map(|(key, _)| {
                key.strip_prefix(LANE_WAIT_PREFIX)
                    .map(|lane| ProbeTarget::Lane(lane.to_string()))
            })
            .chain(triggers.into_iter().filter_map(|(key, _)| {
                key.strip_prefix(TRIGGER_WAIT_PREFIX)
                    .map(|trigger| ProbeTarget::Trigger(trigger.to_string()))
            }))
            .chain(dispatcher.then_some(ProbeTarget::Dispatcher))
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

    fn keep(&self, project: &str, cx: &mut App) {
        keep_run_waits(project, cx);
        crate::deferred_approvals::restore_project(project, cx);
        crate::sync_unattended_approvals(project, cx);
    }

    fn watch(&self, project: &str, cx: &mut App) -> Option<Task<()>> {
        let prerequisites = crate::prereq_waits::prereq_waits(cx).and_then(|waits| {
            // Every open prerequisite wait is resolved again before the first timer.
            waits.reevaluate_project(project, cx).detach();
            crate::prereq_waits::watch_state(project, cx)
        });
        let samples = crate::samples::watch(project, cx);
        Some(match prerequisites {
            Some(prerequisites) => cx.spawn(async move |_| {
                let _keep = (prerequisites, samples);
                std::future::pending::<()>().await;
            }),
            None => samples,
        })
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
                // A step parked on a prerequisite is resolved again with every recheck.
                let parked = !engine.prereq_waits(run).is_empty();
                let reevaluated = crate::prereq_waits::prereq_waits(cx)
                    .filter(|_| parked)
                    .map(|waits| waits.reevaluate_run(project, run, cx));
                let rechecked = engine.recheck_waits(run, by, cx);
                match (rechecked, reevaluated) {
                    (Ok(rechecked), Some(reevaluated)) => Ok(cx.background_spawn(async move {
                        rechecked.await;
                        reevaluated.await;
                    })),
                    (Ok(rechecked), None) => Ok(rechecked),
                    (Err(_), Some(reevaluated)) => Ok(reevaluated),
                    (Err(refusal), None) => Err(refusal.to_string()),
                }
            }
            ProbeTarget::Lane(lane) => {
                let lane = LaneId::parse(lane).ok_or_else(|| format!("{lane} is not a lane"))?;
                let handler = crate::env::handler(cx).ok_or_else(|| {
                    format!("Nothing can check the environment of {target} here.")
                })?;
                Ok(handler.probe_lane(project, &lane, cx))
            }
            ProbeTarget::Trigger(trigger) => {
                let waits = crate::trigger_waits::trigger_waits(cx).ok_or_else(|| {
                    format!("Nothing can check the environment of {target} here.")
                })?;
                Ok(waits.recheck_trigger(project, trigger, cx))
            }
            ProbeTarget::Dispatcher => {
                let waits = crate::trigger_waits::trigger_waits(cx).ok_or_else(|| {
                    format!("Nothing can check the environment of {target} here.")
                })?;
                Ok(waits.recheck_dispatcher(project, cx))
            }
        }
    }

    fn status(&self, project: &str, target: &ProbeTarget, cx: &mut App) -> String {
        if let ProbeTarget::Lane(lane) = target
            && let Some(handler) = crate::env::handler(cx)
        {
            return handler.lane_status(project, lane);
        }
        if matches!(target, ProbeTarget::Trigger(_) | ProbeTarget::Dispatcher)
            && let Some(status) = crate::trigger_waits::trigger_waits(cx)
                .and_then(|waits| waits.status(project, &target.to_string()))
        {
            return format!("{}: {status}", capitalized(&target.to_string()));
        }
        let ProbeTarget::Run(run) = target else {
            return format!("Rechecked {target}.");
        };
        let Some(engine) = cx.try_global::<WorkflowEngine>() else {
            return format!("Rechecked {target}.");
        };
        let state = engine.read(|view| view.state(run));
        if let Some(state) = &state
            && state.env_waits.is_empty()
            && let Some(wait) = state.prereq_waits.values().next()
        {
            return format!("Run {run} still waits: {}", wait.text());
        }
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

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Keeps the pools, notices and long marks of every environment wait of `project`'s runs in
/// this process's engine, and removes the rows of waits that are gone.
pub fn keep_run_waits(project: &str, cx: &mut App) {
    let Some(keeper) = crate::wait_keeping::keeper(cx) else {
        return;
    };
    let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() else {
        return;
    };
    let mut live = std::collections::BTreeSet::new();
    // A run its judge halted keeps its one notice while it stays halted.
    let kept = runs_where(project, cx, |state| {
        !state.env_waits.is_empty()
            || !state.prereq_waits.is_empty()
            || state.judge_halt().is_some()
    });
    for run in kept {
        let Some(state) = engine.read(|view| view.state(&run)) else {
            continue;
        };
        live.extend(keeper.keep_run_state(project, &run, &state, cx));
    }
    // Until the runs on disk are loaded (after a restart), a run still waiting looks gone.
    if engine.runs_loaded(cx) {
        keeper.sweep(project, &live, cx);
    }
}

/// Keeps the waits of `run` as they start: its pools are released at once, not at the next
/// tick. Only where the timers of its project run, the writer.
pub fn keep_run(run: &str, cx: &mut App) {
    let Some(keeper) = crate::wait_keeping::keeper(cx) else {
        return;
    };
    let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() else {
        return;
    };
    let Some(project) = engine.run_project_id(run) else {
        return;
    };
    if !crate::participant(cx).is_some_and(|participant| participant.is_running(&project)) {
        return;
    }
    let Some(state) = engine.read(|view| view.state(run)) else {
        return;
    };
    keeper.keep_run_state(&project, run, &state, cx);
}
