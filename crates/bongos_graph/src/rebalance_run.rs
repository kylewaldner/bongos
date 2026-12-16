//! `graph: rebalance`, the start (D10 step 1): the project's rebalancer workflow (`[rebalance]
//! workflow`, by default `rebalance`) runs on the project as a run of no task, in a snapshot of
//! master's verified commit. The command returns at once with the run's id; the Runs panel shows
//! the run, and the run lands its own change from `before_end` ([`crate::rebalance_land`]).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use anyhow::{Result, anyhow};
use bongos_graph_model::rebalance::{RebalanceSettings, TABLE};
use bongos_project_repo::PinGuard;
use bongos_workflow::{RunStatus, RunTree, StartRequest, WorkflowEngine, WorkflowEvent};
use bongos_workflow_model::record::StartedBy;
use gpui::{App, Global, Task};

use crate::rebalance_check::NO_ENGINE;

/// Who asked for the rebalance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RebalanceBy {
    /// A person in a window.
    Person,
    /// The command line.
    Host,
}

impl RebalanceBy {
    /// A window that may carry a person's claim asks as a person, any other client as the host.
    pub fn of(peer: &bongos_project_repo::PeerIdentity) -> Self {
        if peer.may_attest_person() {
            Self::Person
        } else {
            Self::Host
        }
    }

    fn started_by(self) -> StartedBy {
        match self {
            Self::Person => StartedBy::Person,
            Self::Host => StartedBy::Host,
        }
    }
}

/// The run `graph: rebalance` started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RebalanceOutcome {
    pub run_id: String,
    /// The workflow the run is of.
    pub workflow: String,
}

/// The snapshots of the runs started here, kept until the run ends.
#[derive(Default)]
struct Snapshots {
    held: Rc<RefCell<BTreeMap<String, PinGuard>>>,
    observing: bool,
}

impl Global for Snapshots {}

/// Starts rebalancer runs.
pub struct GraphRebalance;

impl GraphRebalance {
    /// Starts the rebalancer workflow of the open project `project_id` and returns at once with
    /// the run. The run reads a snapshot of master's verified commit, which lives until the run
    /// ends.
    pub fn run(project_id: &str, by: RebalanceBy, cx: &mut App) -> Task<Result<RebalanceOutcome>> {
        let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() else {
            return Task::ready(Err(anyhow!(NO_ENGINE)));
        };
        let Some(loaded) = bongos_work_engine::project_repos::OpenProjectRepos::listed(cx)
            .into_iter()
            .find(|loaded| loaded.repo().location().id == project_id)
        else {
            return Task::ready(Err(anyhow!("project {project_id} is not open")));
        };
        let repo = loaded.repo().clone();
        let workflow = match loaded.definitions().project.as_ref() {
            Some(project) => match RebalanceSettings::from_project(project) {
                Ok(settings) => settings.workflow,
                Err(refusal) => {
                    return Task::ready(Err(anyhow!("[{TABLE}] in project.toml: {refusal}")));
                }
            },
            None => RebalanceSettings::default().workflow,
        };
        let project = engine.landing_project(project_id, cx);
        cx.spawn(async move |cx| {
            let commit = repo.shown_commit().await?;
            let snapshot = repo.materialize(&commit.0).await?;
            let request = StartRequest {
                workflow: Some(workflow.clone()),
                started_by: by.started_by(),
                tree: RunTree::Snapshot {
                    path: snapshot.path().to_path_buf(),
                },
                ..StartRequest::project(project)
            };
            cx.update(|cx| {
                let run_id = engine
                    .start(request, cx)
                    .map_err(|refusal| anyhow!("{refusal}"))?;
                keep(run_id.clone(), snapshot, cx);
                Ok(RebalanceOutcome { run_id, workflow })
            })
        })
    }
}

/// Whether a run in `state` has ended, so nothing reads its snapshot again.
pub(crate) fn releases_snapshot(state: RunStatus) -> bool {
    matches!(
        state,
        RunStatus::Succeeded | RunStatus::Cancelled | RunStatus::Failed
    )
}

/// Holds `snapshot` until the run `run_id` ends: succeeds, fails or is cancelled (nothing reads it
/// afterwards).
fn keep(run_id: String, snapshot: PinGuard, cx: &mut App) {
    let snapshots = cx.default_global::<Snapshots>();
    snapshots.held.borrow_mut().insert(run_id, snapshot);
    if snapshots.observing {
        return;
    }
    snapshots.observing = true;
    let held = snapshots.held.clone();
    WorkflowEngine::observe(cx, move |event, _| {
        let WorkflowEvent::Changed { run, state, .. } = event;
        if releases_snapshot(*state) {
            held.borrow_mut().remove(run);
        }
    });
}
