//! The seam `propose_tasks` will call: a [`ProposalSink`] that takes a proposed task tree.
//!
//! Whoever owns the task tree registers a [`ProposalSinkGlobal`] as a gpui global.

use std::sync::Arc;

use bongos_mcp_model::{ProposeTasksInput, ProposeTasksOutput, SessionIdentity};
use gpui::{App, Task};

/// Saves a proposal for a task's subtree and applies it when it may.
pub trait ProposalSink: Send + Sync {
    /// Submits `input` for the session `identity` and says whether it was applied or waits.
    fn submit(
        &self,
        identity: SessionIdentity,
        input: ProposeTasksInput,
        cx: &mut App,
    ) -> Task<Result<ProposeTasksOutput, String>>;
}

/// The registered [`ProposalSink`], set with `cx.set_global`.
pub struct ProposalSinkGlobal(pub Arc<dyn ProposalSink>);

impl gpui::Global for ProposalSinkGlobal {}
