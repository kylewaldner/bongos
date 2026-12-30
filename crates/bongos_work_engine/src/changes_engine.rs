//! The engine half of the changed-file counts (D13): the cached count of each worktree and the
//! `git status` run that refreshes it. The lookup in the git store of an open window stays in
//! `changes`, which installs it as a hook that [`WorkStore::refresh_changed_files`] asks first.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{App, AppContext as _, Context, Global};
use util::ResultExt as _;

use crate::WorkStore;
use crate::worktrees_engine::expand_home;

/// The shortest time between two `git status` runs in the same worktree.
pub const CHANGES_INTERVAL: Duration = Duration::from_secs(10);

/// The last count of one worktree.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct ChangedCount {
    at: Instant,
    count: Option<usize>,
    /// A `git status` is running.
    checking: bool,
}

impl ChangedCount {
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn new(at: Instant, count: Option<usize>, checking: bool) -> Self {
        Self {
            at,
            count,
            checking,
        }
    }

    /// Whether another `git status` may start at `now`.
    #[doc(hidden)]
    pub fn due(&self, now: Instant) -> bool {
        !self.checking && now.saturating_duration_since(self.at) >= CHANGES_INTERVAL
    }
}

/// The changed-file count of the repository at a path when a window has it open, from that
/// window's git store. `changes` installs it; with none installed, git is always run.
#[derive(Clone, Copy)]
struct OpenRepositoryCount(fn(&Path, &App) -> Option<usize>);

impl Global for OpenRepositoryCount {}

/// Installs `count` as the lookup of an open window's count, replacing any earlier one.
#[doc(hidden)]
pub fn set_open_repository_count(count: fn(&Path, &App) -> Option<usize>, cx: &mut App) {
    cx.set_global(OpenRepositoryCount(count));
}

/// The number of entries in the output of `git status --porcelain`: one per changed file.
#[doc(hidden)]
pub fn count_porcelain(output: &str) -> usize {
    output
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count()
}

/// Runs `git status --porcelain` in `directory`. Untracked files are listed one by one, as the
/// git panel counts them.
async fn git_status_count(directory: &Path) -> anyhow::Result<usize> {
    let git_binary = which::which("git")?;
    let output = bongos_git::GitCommand::new(git_binary, &bongos_git::EnvPolicy::PLAIN)
        .current_dir(directory)
        .args(["status", "--porcelain", "--untracked-files=all"])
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
    #[doc(hidden)]
    pub fn worktree_path(&self, id: &str) -> Option<PathBuf> {
        let tree = self.snapshot()?;
        let worktree = tree.task_by_id(id)?.file.as_ref()?.worktree.clone()?;
        Some(expand_home(&worktree))
    }

    /// The last known number of changed files in the worktree of the task `id`. `None` for a
    /// task with no worktree and before the first count.
    pub fn changed_files(&self, id: &str) -> Option<usize> {
        self.changed.get(&self.worktree_path(id)?)?.count
    }

    /// Counts the changed files of the worktree of the task `id` again: from the git store of a
    /// project that has it open (through the hook `changes` installs), else by running git, at
    /// most once per [`CHANGES_INTERVAL`].
    pub fn refresh_changed_files(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(path) = self.worktree_path(id) else {
            return;
        };
        let open_count = cx
            .try_global::<OpenRepositoryCount>()
            .map(|OpenRepositoryCount(count)| *count);
        if let Some(count) = open_count.and_then(|count| count(&path, cx)) {
            self.set_changed(path, Some(count), cx);
            return;
        }
        self.count_changed_files(path, cx);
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

#[cfg(test)]
mod hostile_tests {
    use super::git_status_count;
    use crate::hostile_fixture::{assert_child_passes, pair, repository, work_directory};

    #[test]
    fn the_changes_counted_are_the_work_repositorys_whatever_git_variables_are_inherited() {
        if bongos_git::testing::in_hostile_child() {
            let count = smol::block_on(git_status_count(&work_directory())).unwrap();
            assert_eq!(count, 3);
            return;
        }
        let (_temp, decoy, work) = pair();
        repository(&decoy);
        repository(&work);
        std::fs::write(decoy.join("decoy-change.txt"), "x").unwrap();
        for name in ["a", "b", "c"] {
            std::fs::write(work.join(format!("{name}-change.txt")), "x").unwrap();
        }
        assert_child_passes(
            "changes_engine::hostile_tests::the_changes_counted_are_the_work_repositorys_whatever_git_variables_are_inherited",
            &decoy,
            &work,
        );
    }
}
