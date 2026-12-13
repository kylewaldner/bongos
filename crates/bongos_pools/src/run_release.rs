//! A run's holds let go while it waits on something outside it, and asked for again after.
//!
//! [`release_run`] releases a run's own holds (`Level::Run`, the `hold_while_waiting` pools its
//! finished nodes passed to it) and, when asked, the holds of its lane job (`Level::Job`, the
//! binding's `pools`): only those of pools declared `releasable`, or all of them. It returns what
//! it released, so that the caller can keep it and [`reacquire_run`] the same holds later: each
//! is asked of the broker again, in line behind the requests that waited meanwhile, and the task
//! resolves once all are held again. Nothing is kept here: a caller that loses the list has
//! nothing to ask again, and the run's next node asks for its own needs as usual.

use std::rc::Rc;

use bongos_pools_model::Need;
use futures::future::join;
use gpui::{App, Task};
use serde::{Deserialize, Serialize};

use crate::broker::{PoolBroker, Refused};

/// Which holds [`release_run`] releases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseFilter {
    /// Only the holds of pools declared `releasable`.
    Releasable,
    /// Every hold.
    All,
}

/// The level a released hold was held at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldLevel {
    /// The run's own hold.
    Run,
    /// The hold of the run's lane job.
    Job,
}

/// One hold [`release_run`] released: what to ask for again, at which level and under which
/// holder label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleasedHold {
    pub need: Need,
    pub level: HoldLevel,
    pub label: String,
}

fn broker(project: &str, cx: &App) -> Option<Rc<PoolBroker>> {
    crate::pools_for_checks(cx)?.broker(project)
}

/// Releases the holds of run `run` of `project` that `filter` names: its own, and its lane
/// job's too when `with_job`. Returns what was released; nothing while the project's pools are
/// not open in this process.
pub fn release_run(
    project: &str,
    run: &str,
    filter: ReleaseFilter,
    with_job: bool,
    cx: &App,
) -> Vec<ReleasedHold> {
    let Some(broker) = broker(project, cx) else {
        return Vec::new();
    };
    let chosen = |pool: &str| filter == ReleaseFilter::All || broker.is_releasable(pool);
    let mut released = Vec::new();
    if let Some(nodes) = crate::pools_nodes(cx) {
        released.extend(
            nodes
                .release_run(run, &chosen)
                .into_iter()
                .map(|need| ReleasedHold {
                    need,
                    level: HoldLevel::Run,
                    label: format!("run {run}"),
                }),
        );
    }
    if with_job && let Some(jobs) = crate::job_pools(cx) {
        let (needs, label) = jobs.release_job(run, &chosen);
        released.extend(needs.into_iter().map(|need| ReleasedHold {
            need,
            level: HoldLevel::Job,
            label: label.clone(),
        }));
    }
    for hold in &released {
        log::info!(
            "pools: run {run} released {} while it waits",
            hold.need.pool
        );
    }
    released
}

/// Asks again for `released` (what [`release_run`] returned) for run `run` of `project`, each
/// hold at its level, in line behind the requests already waiting. The task resolves once all
/// are held, or to the first refusal.
pub fn reacquire_run(
    project: &str,
    run: &str,
    released: Vec<ReleasedHold>,
    cx: &App,
) -> Task<Result<(), Refused>> {
    if released.is_empty() {
        return Task::ready(Ok(()));
    }
    let Some(broker) = broker(project, cx) else {
        return Task::ready(Err(Refused::Closed));
    };
    let (run_needs, job): (Vec<ReleasedHold>, Vec<ReleasedHold>) = released
        .into_iter()
        .partition(|hold| hold.level == HoldLevel::Run);
    let own = match crate::pools_nodes(cx) {
        Some(nodes) => nodes.reacquire_run(
            &broker,
            run,
            run_needs.into_iter().map(|hold| hold.need).collect(),
        ),
        None if run_needs.is_empty() => Task::ready(Ok(())),
        None => Task::ready(Err(Refused::Closed)),
    };
    let label = job
        .first()
        .map(|hold| hold.label.clone())
        .unwrap_or_default();
    let job_needs: Vec<Need> = job.into_iter().map(|hold| hold.need).collect();
    let jobs = match crate::job_pools(cx) {
        Some(jobs) => jobs.reacquire_job(&broker, run, job_needs, label),
        None if job_needs.is_empty() => Task::ready(Ok(())),
        None => Task::ready(Err(Refused::Closed)),
    };
    broker.foreground().spawn(async move {
        let (own, job) = join(own, jobs).await;
        own.and(job)
    })
}
