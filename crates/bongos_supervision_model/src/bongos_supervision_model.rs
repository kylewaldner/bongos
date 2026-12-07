//! Supervision model for bongos: plain data and pure functions, no windows and no files.
//!
//! [`bounds`] settles the healing bounds of a run from four layers: the workflow definition's
//! `[heal]` table, the project's per-workflow table, the project's general table and the app
//! settings, which supply the built-in defaults.
//!
//! The watcher model is pure as well: [`watchers`] reads declarations, [`pass`] runs the
//! built-in watchers over a [`snapshot`] with an injected clock, [`debounce`] and
//! [`alert`] settle when a condition wakes someone, and [`host_exit`] decides when the
//! watcher host leaves.

pub mod alert;
pub mod bounds;
pub mod debounce;
pub mod host_exit;
pub mod key;
pub mod pass;
pub mod snapshot;
pub mod watchers;

#[cfg(test)]
mod tests;
