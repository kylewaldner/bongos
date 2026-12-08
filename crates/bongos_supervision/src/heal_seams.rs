//! What the heal coordinator calls out to. Each is a seam: the application installs the real
//! one, a test a fake. All of them may be called from a background thread.

use std::sync::Mutex;

use bongos_supervision_model::bounds::EffectiveHeal;
use bongos_supervision_model::heal::ActiveHeal;

/// What the coordinator needs to know of a run.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RunFacts {
    pub workflow: String,
    /// The id of the job the run counts against: the lane run, or the hand-started run itself.
    pub job: String,
    /// The healer started the run: its failures go to the person.
    pub healer_started: bool,
    /// A test-mode run: its failures go to the person.
    pub test_mode: bool,
    /// The only attention the run has is a prerequisite wait (will-arrive or cannot-arrive).
    pub prerequisite_only: bool,
    /// The key of the run's failure, for `heal: now`.
    pub failure_key: Option<String>,
    /// The engine's class of the run's failure; `None` when the run has none.
    pub failure_class: Option<bongos_workflow_model::FailureClass>,
    /// The target the run is parked on when its only attention is a prerequisite wait.
    pub waits_on: Option<String>,
    /// The lane whose job the run is (`build-1`); `None` for a hand-started run.
    pub lane: Option<String>,
    /// The run's status now; `None` when it is not known.
    pub status: Option<bongos_workflow::RunStatus>,
    /// The task the run works on; `None` for a run with no task.
    pub task: Option<String>,
    /// The run's last progress (a passed check or build, a landed result); `None` when it has
    /// made none.
    pub progress_at: Option<bongos_supervision_model::snapshot::Timestamp>,
    /// The definition commit the run's attempt is pinned to; `None` when it is not known.
    pub definition_commit: Option<String>,
}

/// Looks up a run.
pub trait RunFactsSource: Send + Sync {
    fn facts(&self, project: &str, run_id: &str) -> Option<RunFacts>;
}

/// The effective `[heal]` bounds of a workflow (definition, project and app layers settled).
pub trait HealBoundsSource: Send + Sync {
    fn effective(&self, project: &str, workflow: &str) -> EffectiveHeal;
}

/// Starts a heal. An error is a refusal or failure to start: the coordinator logs it and does not
/// count the heal as started.
pub trait HealStart: Send + Sync {
    fn start(&self, project: &str, heal: &ActiveHeal) -> Result<(), String>;
}

/// The default [`HealStart`]: keeps a "would heal" entry per heal.
#[derive(Default)]
pub struct WouldHeal {
    entries: Mutex<Vec<(String, ActiveHeal)>>,
}

impl WouldHeal {
    /// Every heal that would have started, as `(project, heal)`.
    pub fn entries(&self) -> Vec<(String, ActiveHeal)> {
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

impl HealStart for WouldHeal {
    fn start(&self, project: &str, heal: &ActiveHeal) -> Result<(), String> {
        log::info!(
            "supervision: would heal {} of {project} for {} ({})",
            heal.workflow,
            heal.key,
            heal.heal_id
        );
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push((project.to_string(), heal.clone()));
        Ok(())
    }
}

/// Stops the try of a stalled node: the node's own retries follow.
pub trait StallStops: Send + Sync {
    /// Stops the try of `node_key` (as `work#1` reads) of `run_id` as `Stalled`.
    fn stop_stalled(&self, project: &str, run_id: &str, node_key: &str) -> Result<(), String>;
}

/// Stops nothing.
pub struct NoStallStops;

impl StallStops for NoStallStops {
    fn stop_stalled(&self, _project: &str, _run_id: &str, _node_key: &str) -> Result<(), String> {
        Ok(())
    }
}

/// Stops the try of a node whose overrun line fired.
pub trait OverrunStops: Send + Sync {
    /// Stops the try of `node_key` (as `work#1` reads) of `run_id` as `Overrun`, with `stop`.
    /// An error is a refusal: the run or the try has ended, and nothing was stopped.
    fn stop_overrun(
        &self,
        project: &str,
        run_id: &str,
        node_key: &str,
        stop: bongos_workflow_model::StopOptions,
    ) -> Result<(), String>;
}

/// Stops nothing: every stop is refused, so it is recorded as refused.
pub struct NoOverrunStops;

impl OverrunStops for NoOverrunStops {
    fn stop_overrun(
        &self,
        _project: &str,
        _run_id: &str,
        _node_key: &str,
        _stop: bongos_workflow_model::StopOptions,
    ) -> Result<(), String> {
        Err("no engine stops tries in this process".into())
    }
}

/// Whether an overrun line's test still fires on the watch snapshot.
pub trait OverrunFiring: Send + Sync {
    fn fires(&self, project: &str, run_id: &str, key: &str) -> bool;
}

/// Knows of no snapshot: no test is said to fire, so nothing is restarted.
pub struct NoOverrunFiring;

impl OverrunFiring for NoOverrunFiring {
    fn fires(&self, _project: &str, _run_id: &str, _key: &str) -> bool {
        false
    }
}

/// What the coordinator needs for the overrun stop and restart rules.
#[derive(Clone)]
pub struct OverrunSeams {
    pub stops: std::sync::Arc<dyn OverrunStops>,
    pub firing: std::sync::Arc<dyn OverrunFiring>,
    /// `watch.interval_seconds`, in milliseconds: at most one stop per interval.
    pub interval_ms: std::sync::Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl Default for OverrunSeams {
    fn default() -> Self {
        Self {
            stops: std::sync::Arc::new(NoOverrunStops),
            firing: std::sync::Arc::new(NoOverrunFiring),
            interval_ms: std::sync::Arc::new(|| 60_000),
        }
    }
}

/// Overrun stops for a process whose engine lives on the main thread: the coordinator queues
/// each stop, and [`Self::apply`] (called where the engine handle is) stops the tries, in order.
#[derive(Default)]
pub struct QueuedOverrunStops {
    queue: Mutex<Vec<(String, String, bongos_workflow_model::StopOptions)>>,
}

impl QueuedOverrunStops {
    /// Stops every queued try through `engine`, as `Overrun` with its options; the refusals
    /// (the run or the try had ended), as `(run, node, why)`.
    pub fn apply(
        &self,
        engine: &bongos_workflow::WorkflowEngine,
        cx: &mut gpui::App,
    ) -> Vec<(String, String, String)> {
        let queued =
            std::mem::take(&mut *self.queue.lock().unwrap_or_else(|error| error.into_inner()));
        let mut refused = Vec::new();
        for (run, node_key, stop) in queued {
            let Ok(key) = node_key.parse::<bongos_workflow_model::NodeKey>() else {
                refused.push((
                    run,
                    node_key.clone(),
                    format!("{node_key} is not a node key"),
                ));
                continue;
            };
            if let Err(refusal) = engine.stop_try(
                &run,
                &key,
                bongos_workflow_model::FailureReason::Overrun,
                stop,
                cx,
            ) {
                refused.push((run, node_key, format!("{refusal:?}")));
            }
        }
        refused
    }
}

impl OverrunStops for QueuedOverrunStops {
    fn stop_overrun(
        &self,
        _project: &str,
        run_id: &str,
        node_key: &str,
        stop: bongos_workflow_model::StopOptions,
    ) -> Result<(), String> {
        self.queue
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push((run_id.to_string(), node_key.to_string(), stop));
        Ok(())
    }
}

/// Sets the heal count of a job in the ledger.
pub trait JobHeals: Send + Sync {
    fn set_heals(&self, project: &str, job: &str, heals: u32) -> Result<(), String>;
}

impl JobHeals for bongos_unattended::Ledger {
    fn set_heals(&self, _project: &str, job: &str, heals: u32) -> Result<(), String> {
        bongos_unattended::Ledger::set_heals(self, job, heals)
            .map(|_| ())
            .map_err(|error| format!("{error:#}"))
    }
}

/// Does not count anywhere.
pub struct NoJobHeals;

impl JobHeals for NoJobHeals {
    fn set_heals(&self, _project: &str, _job: &str, _heals: u32) -> Result<(), String> {
        Ok(())
    }
}

/// Changes `[heal] enabled` of a workflow definition as a person's quick edit, or, for a shipped
/// or user-level definition, writes `[heal.workflow.<name>] enabled` in the project's
/// `project.toml`.
pub trait DefinitionHeal: Send + Sync {
    /// Flips the workflow's `enabled`; the new value.
    fn toggle(&self, project: &str, workflow: &str) -> Result<bool, String>;
}

/// The definition edit is not available yet.
pub struct NoDefinitionEdit;

impl DefinitionHeal for NoDefinitionEdit {
    fn toggle(&self, _project: &str, _workflow: &str) -> Result<bool, String> {
        Err("editing a workflow definition's [heal] enabled is not available yet".into())
    }
}

/// Stall stops for a process whose engine lives on the main thread: the coordinator, which runs
/// on the router's thread, queues each stop, and [`Self::apply`] (called where the participant
/// has the engine handle) stops the tries.
#[derive(Default)]
pub struct QueuedStallStops {
    queue: Mutex<Vec<(String, String)>>,
}

impl QueuedStallStops {
    /// Stops every queued try through `engine`, as `Stalled`; the node's own retries follow.
    pub fn apply(&self, engine: &bongos_workflow::WorkflowEngine, cx: &mut gpui::App) {
        let queued =
            std::mem::take(&mut *self.queue.lock().unwrap_or_else(|error| error.into_inner()));
        for (run, node_key) in queued {
            let Ok(key) = node_key.parse::<bongos_workflow_model::NodeKey>() else {
                log::warn!("supervision: {node_key} is not a node key; no try stopped");
                continue;
            };
            if let Err(refusal) = engine.stop_try(
                &run,
                &key,
                bongos_workflow_model::FailureReason::Stalled,
                bongos_workflow_model::StopOptions::default(),
                cx,
            ) {
                log::info!("supervision: no stalled try of {run} stopped: {refusal:?}");
            }
        }
    }
}

impl StallStops for QueuedStallStops {
    fn stop_stalled(&self, _project: &str, run_id: &str, node_key: &str) -> Result<(), String> {
        self.queue
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push((run_id.to_string(), node_key.to_string()));
        Ok(())
    }
}
