//! "Rebase needed" and "retarget needed" (D16), for stacked tasks only: the checks and the state
//! the store keeps. `task: clear rebase` and the recheck on window focus stay in `rebase`.
//!
//! A task stacked on a sibling needs a rebase when the sibling's branch moved since this task
//! was cut from it, the task's own branch does not contain the sibling's new head, and the owner
//! has not acknowledged that head with `task: clear rebase`. After a real rebase the ancestor
//! test clears the state by itself. A task whose parent is cancelled needs a retarget instead.
//!
//! [`WorkStore`] keeps the result. Every stacked task is rechecked after every load or write and
//! when a window gains focus ([`WorkStore::refresh_rebase`]); the tasks of one repository are
//! rechecked when its refs change, or every [`SLOW_POLL_INTERVAL`] where that cannot be watched
//! ([`WorkStore::refresh_rebase_for`], fed by `ref_watch`). Nothing else is periodic. Views read
//! the result with [`WorkStore::rebase_state`].
//!
//! At most one full check and one check per repository run at a time. A request for a check
//! that is already running is held and runs once more after it ends. A repository's check never
//! cancels the full one, and one requested while the full one runs waits for it: the full
//! check replaces every state, and its probes may have run before the ref change that asked for
//! the repository's check.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_work_model::Status;
use bongos_work_model::rules::Place;
use bongos_work_model::store::WorkTree;
use fs::Fs;
use gpui::{AppContext as _, Context, Task};
use util::ResultExt as _;

use crate::WorkStore;
use crate::ref_watch::{GitDirInfo, git_dir_info};
use crate::repositories_engine::{RepositorySource, resolve_repository};
use crate::settings::Repository;
use crate::worktrees_engine::{expand_home, resolve_sha};

#[cfg(doc)]
use crate::ref_watch::SLOW_POLL_INTERVAL;

/// What a stacked task needs, when it needs something.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RebaseState {
    /// The parent's branch moved to `parent_head`, which this task's branch does not contain.
    RebaseNeeded { parent_head: String },
    /// The parent is cancelled.
    RetargetNeeded,
}

/// A stacked task whose parent's branch has to be looked at in git.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct Probe {
    id: String,
    repository: PathBuf,
    parent_branch: String,
    branch: String,
    base_sha: String,
    ack_sha: Option<String>,
    /// The repository's common git dir, once known: the dir its ref watch is keyed by.
    common_dir: Option<PathBuf>,
}

/// The rebase checks in flight (D9).
#[derive(Default)]
#[doc(hidden)]
pub struct RebaseChecks {
    full: Option<Task<()>>,
    /// Another full check was asked for while one ran.
    full_pending: bool,
    /// The check of each repository, by common git dir.
    repos: HashMap<PathBuf, Task<()>>,
    /// Repositories whose check was asked for while it, or the full check, ran.
    repos_pending: BTreeSet<PathBuf>,
}

impl RebaseChecks {
    /// No check is running or held.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn idle(&self) -> bool {
        self.full.is_none()
            && !self.full_pending
            && self.repos.is_empty()
            && self.repos_pending.is_empty()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn full_running(&self) -> bool {
        self.full.is_some()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn is_pending(&self, common_dir: &Path) -> bool {
        self.repos_pending.contains(common_dir)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn repo_running(&self, common_dir: &Path) -> bool {
        self.repos.contains_key(common_dir)
    }
}

/// What the tree alone decides (a cancelled parent), and the tasks that need git to decide.
/// Only open tasks are checked: a closed or cancelled one has nothing left to rebase.
#[doc(hidden)]
pub fn candidates(
    tree: &WorkTree,
    repositories: &[Repository],
) -> (HashMap<String, RebaseState>, Vec<Probe>) {
    let mut states = HashMap::new();
    let mut probes = Vec::new();
    for task in tree.tasks() {
        let (Some(file), Some(id)) = (task.file.as_ref(), task.id()) else {
            continue;
        };
        if file.stacked_on.is_none() && file.work_ahead_parent.is_none() {
            continue;
        }
        // A closed task a done hold keeps from Done still has work ahead, so it is still checked.
        let finished = match file.status {
            Status::Open => false,
            Status::Done => task.done_hold.is_none(),
            Status::Cancelled => true,
        };
        if finished {
            continue;
        }
        let Ok(place) = Place::locate(tree, id) else {
            continue;
        };
        // A leaf worked ahead of its parent is based on the parent's branch as a stacked one is.
        let parent = match (&file.stacked_on, &file.work_ahead_parent) {
            (Some(edge), _) => place.sibling(&edge.task),
            (None, Some(parent)) => tree.task_by_id(parent),
            (None, None) => None,
        };
        let Some(parent) = parent.and_then(|p| p.file.as_ref()) else {
            continue;
        };
        if parent.status == Status::Cancelled {
            states.insert(id.to_string(), RebaseState::RetargetNeeded);
            continue;
        }
        let (Some(_), Some(branch), Some(base_sha), Some(parent_branch)) = (
            file.worktree.as_ref(),
            file.branch.clone(),
            file.base_sha.clone(),
            parent.branch.clone(),
        ) else {
            continue;
        };
        let Some(repository) = resolve_repository(tree, id, repositories) else {
            continue;
        };
        probes.push(Probe {
            id: id.to_string(),
            repository: expand_home(&repository.path),
            parent_branch,
            branch,
            base_sha,
            ack_sha: file.rebase_ack_sha.clone(),
            common_dir: None,
        });
    }
    (states, probes)
}

/// Runs git for every probe.
pub(crate) async fn probe_all(fs: Arc<dyn Fs>, probes: Vec<Probe>) -> HashMap<String, RebaseState> {
    let mut states = HashMap::new();
    for probe in probes {
        if let Some(state) = probe_one(fs.as_ref(), &probe).await {
            states.insert(probe.id, state);
        }
    }
    states
}

async fn probe_one(fs: &dyn Fs, probe: &Probe) -> Option<RebaseState> {
    let git_binary = which::which("git").ok()?;
    let repository = fs
        .open_repo(&probe.repository.join(".git"), Some(&git_binary))
        .log_err()?;
    let head = resolve_sha(repository.as_ref(), &probe.parent_branch).await?;
    if head == probe.base_sha || probe.ack_sha.as_deref() == Some(head.as_str()) {
        return None;
    }
    let contains = is_ancestor(
        &git_binary,
        &probe.repository,
        &head,
        &format!("refs/heads/{}", probe.branch),
    )
    .await
    .log_err()?;
    (!contains).then_some(RebaseState::RebaseNeeded { parent_head: head })
}

/// Whether `ancestor` is reachable from `descendant`, by `git merge-base --is-ancestor`: exit
/// code 0 is yes, 1 is no, anything else is an error (an unknown branch, say).
async fn is_ancestor(
    git_binary: &Path,
    directory: &Path,
    ancestor: &str,
    descendant: &str,
) -> anyhow::Result<bool> {
    let output = bongos_git::GitCommand::new(git_binary, &bongos_git::EnvPolicy::PLAIN)
        .current_dir(directory)
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .output()
        .await?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(anyhow::anyhow!(
            "git merge-base --is-ancestor {ancestor} {descendant} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

impl WorkStore {
    /// What each stacked task, by id, needs. Tasks that need nothing are absent.
    pub fn rebase_states(&self) -> &HashMap<String, RebaseState> {
        &self.rebase
    }

    /// What the task `id` needs, if anything.
    pub fn rebase_state(&self, id: &str) -> Option<&RebaseState> {
        self.rebase.get(id)
    }

    /// Recomputes [`Self::rebase_states`] from the snapshot, with git on the background executor
    /// for the tasks that need it, then watches the repositories those tasks are in and no
    /// others.
    pub fn refresh_rebase(&mut self, cx: &mut Context<Self>) {
        if self.rebase_checks.full.is_some() {
            self.rebase_checks.full_pending = true;
            return;
        }
        let Some(tree) = self.snapshot() else {
            self.set_rebase(HashMap::new(), cx);
            self.reconcile_ref_watches(BTreeMap::new(), cx);
            return;
        };
        let repositories = RepositorySource::checked_out(cx);
        let (mut states, mut probes) = candidates(&tree, &repositories);
        if probes.is_empty() {
            self.set_rebase(states, cx);
            self.reconcile_ref_watches(BTreeMap::new(), cx);
            return;
        }
        let known = self.git_dirs.clone();
        let poll_decider = self.poll_decider;
        let fs = self.fs();
        self.stats.rebase_probes += probes.len();
        #[cfg(any(test, feature = "test-support"))]
        let after_probe = self.after_full_probe.take();
        self.rebase_checks.full = Some(cx.spawn(async move |this, cx| {
            let (found, learned, wanted) = cx
                .background_spawn(async move {
                    let mut learned: HashMap<PathBuf, GitDirInfo> = HashMap::new();
                    let mut wanted = BTreeMap::new();
                    for probe in &mut probes {
                        let info = match known
                            .get(&probe.repository)
                            .or_else(|| learned.get(&probe.repository))
                        {
                            Some(info) => Some(info.clone()),
                            None => {
                                let info =
                                    git_dir_info(fs.as_ref(), &probe.repository, poll_decider)
                                        .await;
                                if let Some(info) = &info {
                                    learned.insert(probe.repository.clone(), info.clone());
                                }
                                info
                            }
                        };
                        if let Some(info) = info {
                            wanted.insert(info.common_dir.clone(), info.slow_poll);
                            probe.common_dir = Some(info.common_dir);
                        }
                    }
                    let found = probe_all(fs, probes).await;
                    #[cfg(any(test, feature = "test-support"))]
                    if let Some(after_probe) = after_probe {
                        after_probe();
                    }
                    (found, learned, wanted)
                })
                .await;
            states.extend(found);
            this.update(cx, |store, cx| {
                store.rebase_checks.full = None;
                store.git_dirs.extend(learned);
                store.set_rebase(states, cx);
                store.reconcile_ref_watches(wanted, cx);
                if std::mem::take(&mut store.rebase_checks.full_pending) {
                    store.refresh_rebase(cx);
                } else {
                    for common_dir in std::mem::take(&mut store.rebase_checks.repos_pending) {
                        store.refresh_rebase_for(&common_dir, cx);
                    }
                }
            })
            .ok();
        }));
    }

    /// Rechecks only the stacked tasks in the repository whose common git dir is `common_dir`,
    /// keeping every other task's state. Held until the running full check, or this
    /// repository's running check, ends.
    #[doc(hidden)]
    pub fn refresh_rebase_for(&mut self, common_dir: &Path, cx: &mut Context<Self>) {
        if self.rebase_checks.full.is_some() || self.rebase_checks.repos.contains_key(common_dir) {
            self.rebase_checks
                .repos_pending
                .insert(common_dir.to_path_buf());
            return;
        }
        let Some(tree) = self.snapshot() else {
            return;
        };
        let repositories = RepositorySource::checked_out(cx);
        let (_, probes) = candidates(&tree, &repositories);
        let probes: Vec<Probe> = probes
            .into_iter()
            .map(|mut probe| {
                probe.common_dir = self
                    .git_dirs
                    .get(&probe.repository)
                    .map(|info| info.common_dir.clone());
                probe
            })
            .filter(|probe| probe.common_dir.as_deref() == Some(common_dir))
            .collect();
        if probes.is_empty() {
            return;
        }
        let ids: Vec<String> = probes.iter().map(|probe| probe.id.clone()).collect();
        let fs = self.fs();
        let key = common_dir.to_path_buf();
        self.stats.rebase_probes += probes.len();
        let task = cx.spawn({
            let key = key.clone();
            async move |this, cx| {
                let found = cx
                    .background_spawn(async move { probe_all(fs, probes).await })
                    .await;
                this.update(cx, |store, cx| {
                    store.rebase_checks.repos.remove(&key);
                    let mut states = store.rebase.clone();
                    for id in &ids {
                        states.remove(id);
                    }
                    states.extend(found);
                    store.set_rebase(states, cx);
                    if store.rebase_checks.repos_pending.remove(&key) {
                        store.refresh_rebase_for(&key, cx);
                    }
                })
                .ok();
            }
        });
        self.rebase_checks.repos.insert(key, task);
    }

    pub(crate) fn set_rebase(
        &mut self,
        states: HashMap<String, RebaseState>,
        cx: &mut Context<Self>,
    ) {
        if states != self.rebase {
            self.rebase = states;
            cx.emit(crate::WorkStoreEvent::RebaseChanged);
            cx.notify();
        }
    }
}

#[cfg(test)]
mod hostile_tests {
    use super::is_ancestor;
    use crate::hostile_fixture::{assert_child_passes, commit, pair, repository, work_directory};

    #[test]
    fn ancestry_is_asked_of_the_work_repository_whatever_git_variables_are_inherited() {
        if bongos_git::testing::in_hostile_child() {
            let work = work_directory();
            let git = which::which("git").unwrap();
            let first = std::fs::read_to_string(work.join("first-sha")).unwrap();
            let ancestor = smol::block_on(is_ancestor(&git, &work, &first, "refs/heads/main"));
            assert!(ancestor.unwrap());
            let reverse = smol::block_on(is_ancestor(&git, &work, "refs/heads/main", &first));
            assert!(!reverse.unwrap());
            return;
        }
        let (_temp, decoy, work) = pair();
        repository(&decoy);
        let first = repository(&work);
        commit(&work, "second");
        // Outside the repository's tracked files, so the work tree stays as committed.
        std::fs::write(
            work.join(".git").join("info").join("exclude"),
            "first-sha\n",
        )
        .unwrap();
        std::fs::write(work.join("first-sha"), first).unwrap();
        assert_child_passes(
            "rebase_engine::hostile_tests::ancestry_is_asked_of_the_work_repository_whatever_git_variables_are_inherited",
            &decoy,
            &work,
        );
    }
}
