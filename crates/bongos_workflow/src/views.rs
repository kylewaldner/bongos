//! The views of workflows: the `workflow` actions and their palette filter, the command handlers,
//! the gate toasts and the run picker. The engine reaches them only through the paths its own
//! modules re-export ([`crate::actions`], [`crate::commands`], [`crate::gates`],
//! [`crate::picker`]) and through [`crate::ViewHooks`].

pub mod actions;
pub(crate) mod commands;
pub mod gates;
pub mod picker;

#[cfg(test)]
pub(crate) mod actions_tests;
#[cfg(test)]
mod commands_tests;
