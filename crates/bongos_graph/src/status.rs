//! What a held key shows while its graph edits land: the line under it in the run view ("landing
//! graph edits", or "landing: waits for approval in <project>" and the other waits), and the
//! `graph` needs-you source, which reports a landing waiting for a person's approval on the run's
//! task.

use bongos_work_engine::registry_engine::NeedsYou;
use bongos_work_engine::registry_engine::NeedsYouSource;
use bongos_workflow::{NodeStatus, NodeStatusSource};
use bongos_workflow_model::NodeKey;
use gpui::App;

use crate::edits::{PendingLandings, approval_wait_line};

/// The name of the needs-you source.
pub const NEEDS_YOU_SOURCE: &str = "graph";

/// The status of the keys whose graph edits are landing.
pub struct LandingStatus(pub PendingLandings);

impl NodeStatusSource for LandingStatus {
    fn status(&self, run_id: &str, key: &NodeKey, _cx: &App) -> Option<NodeStatus> {
        let pending = self.0.borrow();
        // The first field of the key that is landing (fields sort after the run and key).
        let landing = pending
            .iter()
            .find(|((run, landing_key, _), _)| run == run_id && landing_key == key)
            .map(|(_, landing)| landing)?;
        Some(NodeStatus {
            line: landing.status_line(),
            detail: Some(format!("change {}", landing.change_id)),
        })
    }
}

/// The `graph` needs-you source: each run task whose graph edits wait for approval.
pub struct GraphNeedsYou(pub PendingLandings);

impl NeedsYouSource for GraphNeedsYou {
    fn needs_you(&self, _cx: &App) -> Vec<NeedsYou> {
        self.0
            .borrow()
            .values()
            .filter(|landing| {
                !landing.task_id.is_empty() && !landing.run_end && landing.waits_for_approval()
            })
            .map(|landing| NeedsYou {
                task_id: landing.task_id.clone(),
                reason: approval_wait_line(&landing.project_title),
            })
            .collect()
    }
}
