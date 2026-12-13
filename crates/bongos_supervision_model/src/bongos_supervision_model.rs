//! Supervision model for bongos: plain data and pure functions, no windows and no files.
//!
//! [`bounds`] settles the healing bounds of a run from four layers: the workflow definition's
//! `[heal]` table, the project's per-workflow table, the project's general table and the app
//! settings, which supply the built-in defaults.
//!
//! [`protected`] finds the changes to protected files and keys (the bounds, the sandbox, the
//! gates and the healer itself) between two trees of a project's definitions.
//!
//! [`compat`] classifies a change by how it can reach running lanes: outside the roll, live,
//! marked safe, or only once every lane has stopped.
//!
//! Paths in a [`FileSet`] are relative to the project's definitions folder (`project.toml`,
//! `workflows/<dir>/workflow.toml`, `tasks/<slug>/task.toml`, ...), with forward slashes.
//!
//! The watcher model is pure as well: [`watchers`] reads declarations, [`pass`] runs the
//! built-in watchers over a [`snapshot`] with an injected clock, [`debounce`] and
//! [`alert`] settle when a condition wakes someone, and [`host_exit`] decides when the
//! watcher host leaves.

use std::collections::BTreeMap;

pub mod alert;
pub mod bookkeeping;
pub mod bounds;
pub mod brief;
pub mod compat;
pub mod context;
pub mod debounce;
pub mod estimate;
mod glob;
pub mod heal;
pub mod heal_export;
pub mod heal_run;
pub mod host_exit;
pub mod key;
pub mod notes;
pub mod overrun;
pub mod pass;
pub mod pickup;
pub mod protected;
pub mod roll;
pub mod router;
pub mod router_delivery;
pub mod settings_rows;
pub mod snapshot;
pub mod stuck;
pub mod triage;
pub mod watchers;

#[cfg(test)]
#[path = "bookkeeping_tests.rs"]
mod bookkeeping_tests;
#[cfg(test)]
#[path = "brief_tests.rs"]
mod brief_tests;
#[cfg(test)]
#[path = "compat_tests.rs"]
mod compat_tests;
#[cfg(test)]
#[path = "context_tests.rs"]
mod context_tests;
#[cfg(test)]
#[path = "heal_export_tests.rs"]
mod heal_export_tests;
#[cfg(test)]
#[path = "heal_run_tests.rs"]
mod heal_run_tests;
#[cfg(test)]
#[path = "notes_tests.rs"]
mod notes_tests;
#[cfg(test)]
#[path = "overrun_tests.rs"]
mod overrun_tests;
#[cfg(test)]
#[path = "pickup_tests.rs"]
mod pickup_tests;
#[cfg(test)]
#[path = "protected_tests.rs"]
mod protected_tests;
#[cfg(test)]
#[path = "router_tests.rs"]
mod router_tests;
#[cfg(test)]
#[path = "settings_rows_tests.rs"]
mod settings_rows_tests;
#[cfg(test)]
#[path = "starved_tests.rs"]
mod starved_tests;
#[cfg(test)]
#[path = "stuck_tests.rs"]
mod stuck_tests;
#[cfg(test)]
mod tests;

/// The files of one tree: content by relative path. A path absent from a tree is a file that
/// tree does not have.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileSet(BTreeMap<String, String>);

impl FileSet {
    pub fn new<P: Into<String>, C: Into<String>>(files: impl IntoIterator<Item = (P, C)>) -> Self {
        Self(
            files
                .into_iter()
                .map(|(path, content)| (path.into(), content.into()))
                .collect(),
        )
    }

    pub fn get(&self, path: &str) -> Option<&str> {
        self.0.get(path).map(String::as_str)
    }

    /// Every path, in order.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }

    pub fn insert(&mut self, path: impl Into<String>, content: impl Into<String>) {
        self.0.insert(path.into(), content.into());
    }
}
