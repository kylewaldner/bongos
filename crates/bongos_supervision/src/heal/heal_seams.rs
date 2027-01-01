//! What the heal coordinator calls out to besides the two ports ([`crate::core::ports`]). Each is
//! a seam: the application installs the real one, a test a fake. All of them may be called from
//! a background thread.

use std::sync::Mutex;

use crate::core::heal_error::HealError;

pub(crate) use crate::core::ports::SharedHealBudget;
pub(crate) use crate::core::run_facts::RunFacts;

/// Stall stops for a process whose engine lives on the main thread: the coordinator, which runs
/// on the router's thread, queues each stop, and [`Self::apply`] (called where the participant
/// has the engine handle) stops the tries.
#[derive(Default)]
pub(crate) struct QueuedStallStops {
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

impl QueuedStallStops {
    /// Queues the stop of the try of `node_key` (as `work#1` reads) of `run_id` as `Stalled`.
    pub fn stop_stalled(
        &self,
        _project: &str,
        run_id: &str,
        node_key: &str,
    ) -> Result<(), HealError> {
        self.queue
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push((run_id.to_string(), node_key.to_string()));
        Ok(())
    }
}
