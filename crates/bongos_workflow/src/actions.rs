//! What the engine keeps of the `workflow` actions: the message every handler gives while
//! `workflows.enabled` is false. The actions themselves, their palette filter and their toasts
//! live in [`crate::views::actions`], re-exported here under their old path.

#[cfg(test)]
pub(crate) use crate::views::actions::LastToast;
pub(crate) use crate::views::actions::show_toast;
pub use crate::views::actions::{
    WorkflowToast, action_types, init_palette, register, unattended_action_types, workflow,
};

/// The toast a command shows while `workflows.enabled` is false.
pub(crate) const OFF_MESSAGE: &str = "Workflows are off (workflows.enabled)";
