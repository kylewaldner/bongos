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

use std::collections::BTreeMap;

pub mod bounds;
pub mod compat;
mod glob;
pub mod protected;

#[cfg(test)]
#[path = "compat_tests.rs"]
mod compat_tests;
#[cfg(test)]
#[path = "protected_tests.rs"]
mod protected_tests;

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
