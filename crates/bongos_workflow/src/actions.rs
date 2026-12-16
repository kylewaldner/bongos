//! What the engine keeps of the `workflow` actions: the message every handler gives while
//! `workflows.enabled` is false. The actions themselves, their palette filter and their toasts
//! live in [`crate::views::actions`].

/// The toast a command shows while `workflows.enabled` is false.
pub(crate) const OFF_MESSAGE: &str = "Workflows are off (workflows.enabled)";
