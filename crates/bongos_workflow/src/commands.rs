//! What the engine keeps of the workflow commands: the refusal messages the remote verbs share
//! with them. The handlers live in [`crate::views::commands`], re-exported here under their old
//! path.

pub(crate) use crate::views::commands::*;

/// The toast when a run command finds no run to act on.
pub const NO_RUN: &str = "No workflow run here; select a task with an active run";
/// The toast when `workflow: run` finds no task.
pub const NO_TASK: &str = "Select a leaf task to run its workflow";
/// The toast when `workflow: cancel gate` finds no step waiting to start.
pub const NO_START_GATE: &str = "The run has no step waiting for approval to start";
/// The toast when a start gate was cancelled.
pub const GATE_CANCELLED: &str = "Cancelled the step; it fails and is not retried";
