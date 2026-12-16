//! Changed-file counts for the live modes of a leaf (D13): how many files differ in its worktree.
//!
//! When a window has the worktree open, the count comes from that project's git store, which
//! keeps its own status up to date. Otherwise `git status --porcelain` runs on the background
//! executor, at most once per [`CHANGES_INTERVAL`] per worktree; in between, the last count is
//! served. Views read [`WorkStore::changed_files`] and ask for a fresh one with
//! [`WorkStore::refresh_changed_files`].

use std::path::Path;

use gpui::{App, Context};
use workspace::MultiWorkspace;

use crate::WorkStore;
pub use crate::changes_engine::CHANGES_INTERVAL;
#[cfg(test)]
pub(crate) use crate::changes_engine::{ChangedCount, count_porcelain};

/// The changed-file count of the repository at `path` when a window has it open.
fn open_repository_count(path: &Path, cx: &App) -> Option<usize> {
    for window in cx.windows() {
        let Some(window) = window.downcast::<MultiWorkspace>() else {
            continue;
        };
        let Ok(multi) = window.read(cx) else {
            continue;
        };
        for workspace in multi.workspaces() {
            let project = workspace.read(cx).project().read(cx);
            for repository in project.repositories(cx).values() {
                let repository = repository.read(cx);
                if repository.work_directory_abs_path.as_ref() == path {
                    return Some(repository.cached_status().count());
                }
            }
        }
    }
    None
}

impl WorkStore {
    /// Counts the changed files of the worktree of the task `id` again: from the git store of a
    /// project that has it open, else by running git, at most once per [`CHANGES_INTERVAL`].
    pub fn refresh_changed_files(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(path) = self.worktree_path(id) else {
            return;
        };
        if let Some(count) = open_repository_count(&path, cx) {
            self.set_changed(path, Some(count), cx);
            return;
        }
        self.count_changed_files(path, cx);
    }
}
