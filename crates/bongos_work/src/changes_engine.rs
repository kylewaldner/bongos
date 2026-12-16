//! The engine half of the changed-file counts (D13): the cached count of each worktree and the
//! `git status` run that refreshes it. The lookup in the git store of an open window stays in
//! `changes`, which calls [`WorkStore::count_changed_files`] when no window has the worktree.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Context};
use util::ResultExt as _;

use crate::WorkStore;
use crate::worktrees::expand_home;

/// The shortest time between two `git status` runs in the same worktree.
pub const CHANGES_INTERVAL: Duration = Duration::from_secs(10);

/// The last count of one worktree.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ChangedCount {
    at: Instant,
    count: Option<usize>,
    /// A `git status` is running.
    checking: bool,
}

impl ChangedCount {
    #[cfg(test)]
    pub(crate) fn new(at: Instant, count: Option<usize>, checking: bool) -> Self {
        Self {
            at,
            count,
            checking,
        }
    }

    /// Whether another `git status` may start at `now`.
    pub(crate) fn due(&self, now: Instant) -> bool {
        !self.checking && now.saturating_duration_since(self.at) >= CHANGES_INTERVAL
    }
}

/// The number of entries in the output of `git status --porcelain`: one per changed file.
pub(crate) fn count_porcelain(output: &str) -> usize {
    output
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count()
}

/// Runs `git status --porcelain` in `directory`. Untracked files are listed one by one, as the
/// git panel counts them.
async fn git_status_count(directory: &Path) -> anyhow::Result<usize> {
    let git_binary = which::which("git")?;
    let output = util::command::new_command(git_binary)
        .current_dir(directory)
        .args(["status", "--porcelain", "--untracked-files=all"].map(OsString::from))
        .output()
        .await?;
    anyhow::ensure!(
        output.status.success(),
        "git status failed in {}: {}",
        directory.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(count_porcelain(&String::from_utf8_lossy(&output.stdout)))
}

impl WorkStore {
    /// The worktree of the leaf `id`, when it has one.
    pub(crate) fn worktree_path(&self, id: &str) -> Option<PathBuf> {
        let tree = self.snapshot()?;
        let worktree = tree.task_by_id(id)?.file.as_ref()?.worktree.clone()?;
        Some(expand_home(&worktree))
    }

    /// The last known number of changed files in the worktree of the task `id`. `None` for a
    /// task with no worktree and before the first count.
    pub fn changed_files(&self, id: &str) -> Option<usize> {
        self.changed.get(&self.worktree_path(id)?)?.count
    }

    /// Counts the changed files of the worktree at `path` by running git, at most once per
    /// [`CHANGES_INTERVAL`].
    pub(crate) fn count_changed_files(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let now = Instant::now();
        let previous = self.changed.get(&path).copied();
        if previous.is_some_and(|previous| !previous.due(now)) {
            return;
        }
        self.changed.insert(
            path.clone(),
            ChangedCount {
                at: now,
                count: previous.and_then(|previous| previous.count),
                checking: true,
            },
        );
        self.status_runs += 1;
        cx.spawn(async move |this, cx| {
            let directory = path.clone();
            let count = cx
                .background_spawn(async move { git_status_count(&directory).await.log_err() })
                .await;
            this.update(cx, |store, cx| store.set_changed(path, count, cx))
                .ok();
        })
        .detach();
    }

    /// How many times `git status` ran, for tests.
    pub fn status_runs(&self) -> usize {
        self.status_runs
    }

    pub(crate) fn set_changed(
        &mut self,
        path: PathBuf,
        count: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let previous = self.changed.get(&path).and_then(|entry| entry.count);
        let count = count.or(previous);
        self.changed.insert(
            path,
            ChangedCount {
                at: Instant::now(),
                count,
                checking: false,
            },
        );
        if count != previous {
            cx.emit(crate::WorkStoreEvent::ChangedFilesChanged);
            cx.notify();
        }
    }
}
