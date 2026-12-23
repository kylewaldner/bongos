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
//! before it is tried again, so a repository that fails is not fetched at every pass. A fetch or
//! count that does not answer within [`GIT_TIMEOUT`] fails the same way. At most one refresh of a
//! repository is in flight: a repository whose last refresh has not ended is not due. Nothing is
//! written anywhere: a restart counts again at its first refresh.
//!
//! Once an update job of a group ends, its branch's fact is cleared ([`BehindCache::clear`]) and
//! its repository is due at once, so no threshold update is offered on the count from before the
//! update; a refresh that started before the clear records nothing for that branch.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use bongos_lanes_model::BehindFact;
use bongos_workflow::worktrees::Git;
use futures::future::Either;
use gpui::{App, AppContext as _, BackgroundExecutor, Task};

/// The remote the group branches and the default branch are read from.
pub const REMOTE: &str = "origin";

/// The `task_groups.refresh_interval_seconds` of `default.json`, used when the setting cannot be
/// read.
pub const DEFAULT_REFRESH_INTERVAL_SECONDS: u64 = 120;

/// How long a fetch or a count may take on the executor's clock before it counts as failed: a
/// guard against a git that hangs (a remote that never answers), not a deadline for a slow one.
pub const GIT_TIMEOUT: Duration = Duration::from_secs(60);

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
    /// A refresh of the repository started and has not ended.
    in_flight: bool,
    /// The last count of each group branch, by branch name.
    counts: BTreeMap<String, BehindFact>,
    /// The last ticket handed out when each branch's fact was cleared: a refresh holding that
    /// ticket or an earlier one records nothing for the branch.
    cleared: BTreeMap<String, u64>,
}

/// The behind counts of every repository, in memory; see the module documentation.
#[derive(Debug, Default)]
pub struct BehindCache {
    repositories: BTreeMap<PathBuf, RepositoryFacts>,
    /// The last ticket handed out by [`BehindCache::take_due`].
    tickets: u64,
}

impl BehindCache {
    /// Whether repository `path` is due for a refresh at `now`, every `interval`, and has none in
    /// flight; a due repository is marked refreshed at `now` and in flight, so it is not due
    /// again for an interval whether its refresh succeeds or not, nor before
    /// [`BehindCache::finish`]. Answers the refresh's ticket, which its
    /// [`BehindCache::record`]s carry.
    pub fn take_due(&mut self, path: &PathBuf, now: Instant, interval: Duration) -> Option<u64> {
        let facts = self.repositories.entry(path.clone()).or_default();
        if facts.in_flight {
            return None;
        }
        let due = match facts.refreshed {
            None => true,
            Some(last) => now.saturating_duration_since(last) >= interval,
        };
        if !due {
            return None;
        }
        facts.refreshed = Some(now);
        facts.in_flight = true;
        self.tickets += 1;
        Some(self.tickets)
    }

    /// The refresh of repository `path` ended, however it went.
    pub fn finish(&mut self, path: &PathBuf) {
        if let Some(facts) = self.repositories.get_mut(path) {
            facts.in_flight = false;
        }
    }

    /// Records that branch `branch` of repository `path` is `fact.count` commits behind, as the
    /// refresh holding `ticket` read it; answers whether the count changed. A refresh that started
    /// before the branch's fact was cleared records nothing.
    pub fn record(&mut self, path: &PathBuf, branch: &str, ticket: u64, fact: BehindFact) -> bool {
        let facts = self.repositories.entry(path.clone()).or_default();
        if facts
            .cleared
            .get(branch)
            .is_some_and(|cleared| ticket <= *cleared)
        {
            return false;
        }
        let changed = facts.counts.get(branch).map(|last| last.count) != Some(fact.count);
        facts.counts.insert(branch.to_string(), fact);
        changed
    }

    /// Forgets the fact of branch `branch` of repository `path` and makes the repository due at
    /// once (after a refresh in flight ends), so its next fact comes from a fetch started after
    /// this.
    pub fn clear(&mut self, path: &PathBuf, branch: &str) {
        let tickets = self.tickets;
        let facts = self.repositories.entry(path.clone()).or_default();
        facts.counts.remove(branch);
        facts.cleared.insert(branch.to_string(), tickets);
        facts.refreshed = None;
    }

    /// Keeps the facts of the branches in `branches` only (by checkout), dropping those of every
    /// group branch no group declares any more.
    pub fn retain(&mut self, branches: &BTreeMap<PathBuf, BTreeSet<String>>) {
        for (path, facts) in &mut self.repositories {
            let keep = |branch: &String| {
                branches
                    .get(path)
                    .is_some_and(|branches| branches.contains(branch))
            };
            facts.counts.retain(|branch, _| keep(branch));
            facts.cleared.retain(|branch, _| keep(branch));
        }
    }

    /// The last count of branch `branch` of repository `path`, when one was read.
    pub fn fact(&self, path: &PathBuf, branch: &str) -> Option<BehindFact> {
        self.repositories.get(path)?.counts.get(branch).cloned()
    }
}

/// What `task` (the git that does `what`) answers, or an error once [`GIT_TIMEOUT`] passed on
/// `executor`'s clock with no answer.
pub async fn bounded<T: 'static>(
    task: Task<Result<T>>,
    executor: &BackgroundExecutor,
    what: &str,
) -> Result<T> {
    let timer = executor.timer(GIT_TIMEOUT);
    match futures::future::select(std::pin::pin!(task), timer).await {
        Either::Left((answer, _)) => answer,
        Either::Right(_) => Err(anyhow!(
            "{what} did not answer within {} seconds",
            GIT_TIMEOUT.as_secs()
        )),
    }
}

/// The app's fetch of repository `repository`: `git fetch --quiet origin` in its primary checkout,
/// never asking for credentials on a terminal.
pub fn app_fetch(repository: &BranchRepository, cx: &App) -> Task<Result<()>> {
    let path = repository.path.clone();
    cx.background_spawn(async move {
        Git::new("git")
            .env("GIT_TERMINAL_PROMPT", "0")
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
