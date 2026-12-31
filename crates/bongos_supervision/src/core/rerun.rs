//! The rerun seams the heal and roll coordinators share.

use std::sync::Arc;

use bongos_workflow::WorkflowEngine;
use bongos_workflow_model::record::EndState;
use gpui::AppContext as _;

use crate::heal::heal_wiring::HealContext;

/// The commit a lane may take now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RerunCommit {
    /// The lane may take this commit.
    Use(String),
    /// The lane may not take a newer commit yet; why.
    Wait(String),
}

/// The roll coordinator's answer for a rerun (see `roll_coordinator`).
pub trait HealRoll: Send + Sync {
    /// The commit the job of `lane` may be rerun on now; `None` for a hand-started run, which
    /// takes master.
    fn commit_for_rerun(&self, project: &str, lane: Option<&str>) -> RerunCommit;
    /// Whether `commit` includes the commit `landed` (it is `landed` or comes after it).
    fn includes(&self, project: &str, commit: &str, landed: &str) -> bool;
}

/// Why the engine refused a rerun.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryRefusal {
    pub reason: String,
    /// The refusal is the new graph dropping a completed node: a restart is offered.
    pub restart: bool,
}

/// The engine's rerun of a failed node.
pub trait HealRerunEngine: Send + Sync {
    /// Reruns the failed node of `run` whose failure has the same-failure key `failure_key`,
    /// with the definition read fresh at `commit` (which the attempt records). The engine
    /// refuses a run that is not Failed.
    fn retry_fresh_at(
        &self,
        project: &str,
        run: &str,
        failure_key: &str,
        commit: &str,
    ) -> Result<(), RetryRefusal>;
}

/// Reruns a healed run's failed node on the main thread; a refusal the engine gives there ends
/// the heal.
pub(crate) struct QueuedRerun(pub(crate) Arc<HealContext>);

impl HealRerunEngine for QueuedRerun {
    fn retry_fresh_at(
        &self,
        project: &str,
        run: &str,
        failure_key: &str,
        commit: &str,
    ) -> Result<(), RetryRefusal> {
        let refused = |reason: String| RetryRefusal {
            reason,
            restart: false,
        };
        let engine = self
            .0
            .engine()
            .ok_or_else(|| refused("no workflow engine runs in this process".into()))?;
        let state = engine
            .lifecycle()
            .state(run)
            .ok_or_else(|| refused(format!("there is no run {run}")))?;
        let Some((EndState::Failed, Some(failure))) = &state.ended else {
            return Err(refused(format!("run {run} is not failed")));
        };
        if !failure_key.is_empty() && failure.key != failure_key {
            log::info!(
                "supervision: run {run} failed with {} now, not {failure_key}; its failed node reruns",
                failure.key
            );
        }
        let key = failure
            .node
            .clone()
            .ok_or_else(|| refused(format!("the failure of run {run} names no node")))?;
        let hub = self.0.hub.clone();
        let (project, run, commit) = (project.to_string(), run.to_string(), commit.to_string());
        self.0.queue.run(move |cx| {
            let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() else {
                return;
            };
            if let Err(refusal) = engine.retry_fresh_at(&run, &key, &commit, cx) {
                let restart = !refusal.offers.is_empty();
                let reason = refusal.to_string();
                cx.background_spawn(async move {
                    let Some(coordinator) = hub.coordinator(&project) else {
                        return;
                    };
                    if let Err(error) = coordinator.rerun_refused(&run, &reason, restart) {
                        log::error!("supervision: the refused rerun of {run}: {error}");
                    }
                })
                .detach();
            }
        });
        Ok(())
    }
}
