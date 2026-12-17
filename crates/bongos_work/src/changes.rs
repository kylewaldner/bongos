//! Changed-file counts for the live modes of a leaf (D13): how many files differ in its worktree.
//!
//! When a window has the worktree open, the count comes from that project's git store, which
//! keeps its own status up to date. Otherwise `git status --porcelain` runs on the background
//! executor, at most once per [`CHANGES_INTERVAL`] per worktree; in between, the last count is
//! served. Views read `WorkStore::changed_files` and ask for a fresh one with
//! `WorkStore::refresh_changed_files`, which is in `changes_engine` and asks the lookup this
//! module installs ([`install_open_repository_count`]) first.

use std::path::Path;

use gpui::App;
use workspace::MultiWorkspace;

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

/// Makes [`WorkStore::refresh_changed_files`](crate::WorkStore::refresh_changed_files) ask the git store of an open window first.
pub(crate) fn install_open_repository_count(cx: &mut App) {
    crate::changes_engine::set_open_repository_count(open_repository_count, cx);
}
