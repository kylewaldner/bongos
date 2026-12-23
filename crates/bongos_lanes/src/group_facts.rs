//! How far each group branch is behind its repository's default branch, cached in memory for the
//! picks of [`crate::group_jobs::GroupJobs`].
//!
//! [`BehindCache`] keeps, per repository checkout, when it was last refreshed and the last count
//! of each group branch in it. [`crate::group_jobs::GroupJobs`]'s refresh asks it which
//! repositories are due (none before `refresh_interval_seconds` passed since the repository's
//! last refresh, measured on the executor's clock; a repository never refreshed is due at once),
//! fetches each due repository once, whatever number of groups it holds, and counts each group
//! branch with `git rev-list --count <group branch>..<default branch>`. A pick only reads the
//! cache: it never fetches and never runs git.
//!
//! A failed fetch or count keeps the last fact, and the repository still waits a whole interval
//! before it is tried again, so a repository that fails is not fetched at every pass. Nothing is
//! written anywhere: a restart counts again at its first refresh.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use bongos_lanes_model::BehindFact;
use bongos_workflow::worktrees::Git;
use gpui::{App, AppContext as _, Task};

/// The remote the group branches and the default branch are read from.
pub const REMOTE: &str = "origin";

/// The `task_groups.refresh_interval_seconds` of `default.json`, used when the setting cannot be
/// read.
pub const DEFAULT_REFRESH_INTERVAL_SECONDS: u64 = 120;

/// A repository checkout the behind counts are read in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchRepository {
    /// The primary checkout.
    pub path: PathBuf,
    /// The ref the group branches are counted against, after the fetch: the project's declared
    /// default branch as `refs/remotes/origin/<name>`, else `refs/remotes/origin/HEAD`.
    pub default_ref: String,
}

/// The ref of group branch `branch` on [`REMOTE`] after a fetch.
pub fn remote_ref(branch: &str) -> String {
    format!("refs/remotes/{REMOTE}/{branch}")
}

/// The default ref of a repository whose project declares `declared` as its default branch.
pub fn default_ref(declared: Option<&str>) -> String {
    match declared.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => remote_ref(name),
        None => remote_ref("HEAD"),
    }
}

#[derive(Debug, Default)]
struct RepositoryFacts {
    /// When the last refresh of the repository started, on the executor's clock.
    refreshed: Option<Instant>,
    /// The last count of each group branch, by branch name.
    counts: BTreeMap<String, BehindFact>,
}

/// The behind counts of every repository, in memory; see the module documentation.
#[derive(Debug, Default)]
pub struct BehindCache {
    repositories: BTreeMap<PathBuf, RepositoryFacts>,
}

impl BehindCache {
    /// Whether repository `path` is due for a refresh at `now`, every `interval`; a due
    /// repository is marked refreshed at `now`, so it is not due again for an interval whether
    /// its refresh succeeds or not.
    pub fn take_due(&mut self, path: &PathBuf, now: Instant, interval: Duration) -> bool {
        let facts = self.repositories.entry(path.clone()).or_default();
        let due = match facts.refreshed {
            None => true,
            Some(last) => now.saturating_duration_since(last) >= interval,
        };
        if due {
            facts.refreshed = Some(now);
        }
        due
    }

    /// Records that branch `branch` of repository `path` is `fact.count` commits behind; answers
    /// whether the count changed.
    pub fn record(&mut self, path: &PathBuf, branch: &str, fact: BehindFact) -> bool {
        let counts = &mut self.repositories.entry(path.clone()).or_default().counts;
        let changed = counts.get(branch).map(|last| last.count) != Some(fact.count);
        counts.insert(branch.to_string(), fact);
        changed
    }

    /// The last count of branch `branch` of repository `path`, when one was read.
    pub fn fact(&self, path: &PathBuf, branch: &str) -> Option<BehindFact> {
        self.repositories.get(path)?.counts.get(branch).cloned()
    }
}

/// The app's fetch of repository `repository`: `git fetch --quiet origin` in its primary checkout.
pub fn app_fetch(repository: &BranchRepository, cx: &App) -> Task<Result<()>> {
    let path = repository.path.clone();
    cx.background_spawn(async move {
        Git::new("git")
            .run(&path, &["fetch", "--quiet", REMOTE])
            .await
            .map(|_| ())
            .map_err(|error| anyhow!("{error}"))
    })
}

/// The app's count of the commits group branch `branch` of `repository` is behind its default
/// branch, read after a fetch.
pub fn app_behind(repository: &BranchRepository, branch: &str, cx: &App) -> Task<Result<u32>> {
    let path = repository.path.clone();
    let range = format!("{}..{}", remote_ref(branch), repository.default_ref);
    cx.background_spawn(async move {
        let text = Git::new("git")
            .run(&path, &["rev-list", "--count", &range, "--"])
            .await
            .map_err(|error| anyhow!("{error}"))?;
        text.trim()
            .parse::<u32>()
            .map_err(|error| anyhow!("git rev-list --count {range} answered {text:?}: {error}"))
    })
}

#[cfg(test)]
#[path = "group_facts_tests.rs"]
mod tests;
