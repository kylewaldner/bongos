//! The shipped `merge` and `wait` program nodes as [`BuiltinNode`]s. Each reads its parameters from
//! the node's `with` and the run's [`RunBinding`], then hands the work to a thread, so `start`,
//! `poll`, `stop` and `recover` (called with the runtime locked) never wait. A thread reports its
//! end through `poll`; a try that was stopped is never reported.
//!
//! `merge` brings the run branch into the task branch in the task worktree
//! ([`builtin_merge::merge`]); `with.style` is `ff-or-merge` (the default), `ff-only` or
//! `merge-commit`. A conflict fails the try naming the files, with nothing left half done.
//! [`BuiltinNode::recover`] aborts a merge a crash left half done in the task worktree. A run in
//! several repositories merges each of `with.repos` in order ([`merge_repos`]).
//!
//! `wait` has no runner to sleep for it, so its thread does the polling (D9): a pass that is
//! [`WaitOutcome::Waiting`] sleeps `with.interval_minutes` (default 5) on the [`WaitClock`] and
//! passes again, until the condition is satisfied, fails, or `with.give_up_minutes` (default 7
//! days) pass, which ends the try with "wait timed out". Its other `with` keys are `condition`,
//! `pr`, `command` (an argv list), `merge_is_ship` and `env`: the names of the writer's variables
//! the wait's process gets besides its own (a name that is not set is skipped). Text values are
//! expanded first (`{{inputs.x}}`, `{{nodes.n.f}}`), a name with no value left as written.
//!
//! How the passes start is decided once, in `start` before the poll thread (a wait that runs no
//! process needs no decision): the wait's sandbox policy (see [`builtin_wait`]) and the sandbox
//! probe for it, then
//! [`unsandboxed::decide`] over the run's permit, as a program node decides. A start that needs
//! a person's answer returns `SandboxRequired` and one that is refused `SandboxRefused`, so the
//! runtime asks or refuses before anything runs, and one answer covers the run's program nodes
//! and waits alike.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use bongos_workflow_model::unsandboxed;
use bongos_workflow_model::{Event, Failure, FailureReason, NodeKey};
use sandbox::{GitSandboxPolicy, Sandbox, SandboxFsPolicy, SandboxNetPolicy, SandboxPolicy};
use serde_json::{Value, json};

use crate::builtin_merge::{self, MergeRefusal, MergeRequest, MergeStyle, Merged};
use crate::builtin_nodes::{BuiltinNode, BuiltinNodes, BuiltinStart};
use crate::builtin_wait::{self, SandboxWrap, WaitCondition, WaitLaunch, WaitOutcome, WaitRequest};
use crate::dispatch_program::{
    NO_ORIGIN, REMOTE_ENTRY, expand_remote, remote_hosts, scratch_dir, task_remote_url,
};
use crate::merge_repos;
use crate::runner_program::{SandboxProbe, os_sandbox_probe};
use crate::runtime::{Finish, RunBinding};
use crate::worktrees::{At, Git, common_dir_of, task_git_dir};

/// Every confined wait gets these of the writer's variables, when set.
const BASE_VARS: &[&str] = &["PATH", "HOME", "LANG"];

/// A `gh` condition also gets `gh`'s own variables for its account, host and configuration
/// directory. The installed `gh` was checked under the sandbox: it reads its keyring token with
/// none of the D-Bus variables, through the session bus the sandbox leaves reachable (see the
/// `sandbox` crate's docs). The tokens are dropped again in [`WaitNode::policy`] unless `gh`'s host
/// is the remote's or `GH_HOST` (or github.com, for `GH_TOKEN` and `GITHUB_TOKEN`)
/// ([`builtin_wait::gh_env`]).
const GH_VARS: &[&str] = &[
    "GH_CONFIG_DIR",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_HOST",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
];

/// Variables a node never receives through `with.env`, whatever the project declares: the usual
/// names of the project and Actions tokens, and the Actions runtime credentials a hosted job has.
const ENGINE_ONLY_FALLBACK: &[&str] = &[
    "PROJECT_TOKEN",
    "ACTIONS_TOKEN",
    "ACTIONS_RUNTIME_TOKEN",
    "ACTIONS_ID_TOKEN_REQUEST_TOKEN",
    "ACTIONS_ID_TOKEN_REQUEST_URL",
    "ACTIONS_CACHE_URL",
    "ACTIONS_RESULTS_URL",
];

/// Variables no process a profile check starts may inherit, such as the alert token of a verify
/// job (the engine reads it in-process; project scripts never need it).
static WITHHELD_FROM_CHECKS: RwLock<BTreeSet<String>> = RwLock::new(BTreeSet::new());

/// Adds `names` to the variables withheld from the processes of profile checks; an empty name is
/// ignored.
pub fn withhold_from_checks(names: impl IntoIterator<Item = String>) {
    WITHHELD_FROM_CHECKS
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .extend(names.into_iter().filter(|name| !name.is_empty()));
}

/// The variables withheld from the processes of profile checks ([`withhold_from_checks`]).
pub fn withheld_from_checks() -> Vec<String> {
    WITHHELD_FROM_CHECKS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .cloned()
        .collect()
}

/// Whether `name` is one of the fixed variables only the engine may hold; the declared ones are
/// the wiring's ([`crate::extensions::EngineWiring::is_engine_only_secret`]).
pub(crate) fn is_fixed_engine_only(name: &str) -> bool {
    ENGINE_ONLY_FALLBACK.contains(&name)
}

/// The refusal when a `gh` condition has no host to reach.
pub const NO_GH_HOST: &str =
    "cannot tell which host gh needs; declare permissions.network on the wait node";

/// The refusal when a `gh` condition cannot name its repository.
pub const NO_GH_REPO: &str = "cannot tell which repository gh needs";

const DEFAULT_INTERVAL: Duration = Duration::from_secs(5 * 60);
const DEFAULT_GIVE_UP: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// The longest a sleeping wait goes without looking at whether it was stopped.
const SLEEP_SLICE: Duration = Duration::from_secs(1);

/// Registers the `merge`, `wait`, `publish`, `group-update`, `group-give-back`, `land-group`,
/// `group-finish-guard` and `document-write` built-ins in the global registry.
pub fn register(cx: &mut gpui::App) {
    let merge = MergeNode::new(Git::new("git"));
    let wiring =
        crate::extensions::EngineExtensions::update(cx, |extensions| extensions.wiring.clone());
    follow_checkouts(merge.checkouts.clone(), &wiring, cx);
    BuiltinNodes::register(merge_repos::MERGE_USE, Arc::new(merge), cx);
    BuiltinNodes::register(
        "wait",
        Arc::new(WaitNode::new(Arc::new(SystemClock::new()), "gh").with_wiring(wiring.clone())),
        cx,
    );
    let publish = crate::builtin_publish::PublishNode::new(Arc::new(bongos_forge::GhForge::new()))
        .with_wiring(wiring);
    publish.follow_landing(cx);
    BuiltinNodes::register(crate::builtin_publish::PUBLISH_USE, Arc::new(publish), cx);
    crate::builtin_group_update::register(cx);
    crate::builtin_land_group::register(cx);
    crate::builtin_group_give_back::register(cx);
    crate::builtin_group_guard::register(cx);
    crate::builtin_document_write::register(cx);
    crate::builtin_queue_push::register(cx);
    crate::builtin_records::register(cx);
}

/// The primary checkout of each repository of `work.repositories` by name, kept current with the
/// settings: where the merge reads a further repository's trusted git directory.
fn follow_checkouts(
    checkouts: Checkouts,
    wiring: &Arc<crate::extensions::EngineWiring>,
    cx: &mut gpui::App,
) {
    let read = work_checkouts;
    if cx.has_global::<::settings::SettingsStore>() {
        *checkouts.lock().unwrap_or_else(PoisonError::into_inner) = read(cx);
        let open = bongos_work::OpenProjectRepos::global(cx);
        let open_ships = open.clone();
        let open_named = open.clone();
        // The wiring's copy serves the engine's nodes; the process's copy serves the readers of
        // scoped tokens that hold no wiring.
        let open_both = open.clone();
        let open_ships_both = open_ships.clone();
        wiring.set_open_declared(move || open_declared_access(&open));
        wiring.set_open_ships(move || open_declared_ships(&open_ships));
        crate::repo_access::set_open_declared(move || open_declared_access(&open_both));
        crate::repo_access::set_open_ships(move || open_declared_ships(&open_ships_both));
        crate::repo_access::set_open_named(move || with_named_tokens(&open_named.list()));
        wiring.set_declared(declared_access(cx));
        wiring.set_ships(repository_ships(cx));
        crate::repo_access::set_declared(declared_access(cx));
        crate::repo_access::set_ships(repository_ships(cx));
        crate::repo_access::set_named(listed_with_named_tokens(cx));
        let wiring = wiring.clone();
        cx.observe_global::<::settings::SettingsStore>(move |cx| {
            *checkouts.lock().unwrap_or_else(PoisonError::into_inner) = read(cx);
            wiring.set_declared(declared_access(cx));
            wiring.set_ships(repository_ships(cx));
            crate::repo_access::set_declared(declared_access(cx));
            crate::repo_access::set_ships(repository_ships(cx));
            crate::repo_access::set_named(listed_with_named_tokens(cx));
        })
        .detach();
    }
}

/// The primary checkout of each repository of `work.repositories` that has one, by name, its
/// path expanded; empty with no work settings.
pub(crate) fn work_checkouts(cx: &gpui::App) -> BTreeMap<String, PathBuf> {
    use ::settings::Settings as _;
    if bongos_work::WorkSettings::try_get(cx).is_none() {
        return BTreeMap::new();
    }
    bongos_work::repositories_engine::RepositorySource::checked_out(cx)
        .iter()
        .map(|repository| {
            (
                repository.name.clone(),
                bongos_work::worktrees_engine::expand_home(&repository.path),
            )
        })
        .collect()
}

/// The declared repositories that have a URL and a token, for [`crate::repo_access`].
fn declared_access(cx: &gpui::App) -> Vec<crate::repo_access::RepoAccess> {
    use ::settings::Settings as _;
    if bongos_work::WorkSettings::try_get(cx).is_none() {
        return Vec::new();
    }
    let open = declared_access_of(&bongos_work::OpenProjectRepos::listed(cx));
    settings_access(
        bongos_work::repositories_engine::RepositorySource::all(cx),
        &open,
    )
}

/// The entries of `repositories` (the settings merged with the open projects' declarations) that
/// have a URL and a token, each with the other tokens `open` (those declarations, read now) gives
/// its name with the same default, so the snapshot still tells them apart after the project closes.
pub(crate) fn settings_access(
    repositories: Vec<bongos_work::settings::Repository>,
    open: &[crate::repo_access::RepoAccess],
) -> Vec<crate::repo_access::RepoAccess> {
    repositories
        .into_iter()
        .filter_map(|repository| {
            let url = repository.url?;
            let token = repository.token?;
            let other_tokens = open
                .iter()
                .find(|declared| declared.name == repository.name && declared.token == token)
                .map(|declared| declared.other_tokens.clone())
                .unwrap_or_default();
            Some(crate::repo_access::RepoAccess {
                name: repository.name,
                url,
                token,
                other_tokens,
            })
        })
        .collect()
}

/// Each repository's `merge_is_ship`, as the settings and the open projects had them.
fn repository_ships(cx: &gpui::App) -> Vec<(String, bool)> {
    use ::settings::Settings as _;
    if bongos_work::WorkSettings::try_get(cx).is_none() {
        return Vec::new();
    }
    bongos_work::repositories_engine::RepositorySource::all(cx)
        .into_iter()
        .map(|repository| (repository.name, repository.merge_is_ship))
        .collect()
}

/// Each repository's `merge_is_ship` as the projects open in `open` declare it now, the first
/// declaration of a name winning.
fn open_declared_ships(open: &bongos_work::OpenProjectRepos) -> Vec<(String, bool)> {
    let mut found: Vec<(String, bool)> = Vec::new();
    for loaded in open.list() {
        let Some(project) = loaded.definitions().project.clone() else {
            continue;
        };
        for declared in bongos_project_repo_model::declared_repositories(&project) {
            if !found.iter().any(|(name, _)| *name == declared.name) {
                found.push((declared.name, declared.merge_is_ship));
            }
        }
    }
    found
}

/// The repositories with named tokens that the listed projects declare, as the settings are read.
fn listed_with_named_tokens(cx: &gpui::App) -> Vec<String> {
    use ::settings::Settings as _;
    if bongos_work::WorkSettings::try_get(cx).is_none() {
        return Vec::new();
    }
    with_named_tokens(&bongos_work::OpenProjectRepos::listed(cx))
}

/// The names of the repositories the projects `loaded` declare with a `tokens` table: their
/// other tokens are known only when [`declared_access_of`] keeps them.
fn with_named_tokens(loaded: &[Arc<bongos_project_repo::LoadedProject>]) -> Vec<String> {
    let mut named: Vec<String> = Vec::new();
    for loaded in loaded {
        let Some(project) = loaded.definitions().project.clone() else {
            continue;
        };
        for declared in bongos_project_repo_model::declared_repositories(&project) {
            if !declared.named_tokens.is_empty() && !named.contains(&declared.name) {
                named.push(declared.name);
            }
        }
    }
    named
}

/// The repositories with a URL and a token that the projects open in `open` declare now, the first
/// declaration of a name winning.
pub(crate) fn open_declared_access(
    open: &bongos_work::OpenProjectRepos,
) -> Vec<crate::repo_access::RepoAccess> {
    declared_access_of(&open.list())
}

/// The repositories with a URL and a token that the projects `loaded` declare, the first
/// declaration of a name winning, each with the secrets of its other tokens.
fn declared_access_of(
    loaded: &[Arc<bongos_project_repo::LoadedProject>],
) -> Vec<crate::repo_access::RepoAccess> {
    let mut found: Vec<crate::repo_access::RepoAccess> = Vec::new();
    for loaded in loaded {
        let Some(project) = loaded.definitions().project.clone() else {
            continue;
        };
        for declared in bongos_project_repo_model::declared_repositories(&project) {
            let Some(token) = declared.token.filter(|token| !token.is_empty()) else {
                continue;
            };
            if declared.url.is_empty() || found.iter().any(|known| known.name == declared.name) {
                continue;
            }
            let other_tokens = declared
                .named_tokens
                .iter()
                .filter(|named| !named.default && named.secret != token)
                .map(|named| named.secret.clone())
                .collect();
            found.push(crate::repo_access::RepoAccess {
                name: declared.name,
                url: declared.url,
                token,
                other_tokens,
            });
        }
    }
    found
}

/// The primary checkout of each repository by name.
type Checkouts = Arc<Mutex<BTreeMap<String, PathBuf>>>;

pub(crate) type TryId = (String, NodeKey, u32);

#[derive(Default)]
struct TryState {
    running: HashSet<TryId>,
    stopped: HashSet<TryId>,
    finished: Vec<Finish>,
    /// How many tries ended, polled or not.
    #[cfg(test)]
    ended: usize,
}

/// The tries a built-in runs on threads, and the ones that ended.
#[derive(Clone, Default)]
pub(crate) struct Tries(Arc<(Mutex<TryState>, Condvar)>);

impl Tries {
    fn lock(&self) -> std::sync::MutexGuard<'_, TryState> {
        self.0.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn begin(&self, id: &TryId) {
        self.lock().running.insert(id.clone());
    }

    fn cancelled(&self, id: &TryId) -> bool {
        self.lock().stopped.contains(id)
    }

    /// A thread ended: its result is reported unless the try was stopped.
    fn end(&self, id: &TryId, finish: Finish) {
        let mut state = self.lock();
        state.running.remove(id);
        #[cfg(test)]
        {
            state.ended += 1;
        }
        if !state.stopped.remove(id) {
            state.finished.push(finish);
        }
        self.0.1.notify_all();
    }

    pub(crate) fn poll(&self) -> Vec<Finish> {
        std::mem::take(&mut self.lock().finished)
    }

    pub(crate) fn stop(&self, tries: &[(String, NodeKey)]) {
        let mut state = self.lock();
        let matches = |run: &str, key: &NodeKey| {
            tries
                .iter()
                .any(|(stopped_run, stopped_key)| stopped_run == run && stopped_key == key)
        };
        state
            .finished
            .retain(|finish| !matches(&finish.run, &finish.key));
        let ids: Vec<TryId> = state
            .running
            .iter()
            .filter(|(run, key, _)| matches(run, key))
            .cloned()
            .collect();
        state.stopped.extend(ids);
    }

    /// Runs `work` on a thread and reports its result as the end of `id`.
    pub(crate) fn spawn(
        &self,
        id: TryId,
        work: impl FnOnce(&Tries, &TryId) -> Result<Value, Failure> + Send + 'static,
    ) -> Result<(), Failure> {
        self.begin(&id);
        let tries = self.clone();
        let thread_id = id.clone();
        let spawned = std::thread::Builder::new()
            .name("workflow-builtin".to_string())
            .spawn(move || {
                let began = Instant::now();
                let outcome = work(&tries, &thread_id);
                let (run, key, try_number) = thread_id.clone();
                let finish = Finish {
                    outcome,
                    elapsed_ms: began.elapsed().as_millis() as u64,
                    ..Finish::ok(run, key, try_number, Value::Null)
                };
                tries.end(&thread_id, finish);
            });
        if let Err(error) = spawned {
            self.lock().running.remove(&id);
            return Err(Failure::new(
                FailureReason::WorktreeUnavailable,
                Some(id.1),
                format!("could not start a thread: {error}"),
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn wait_for(&self, count: usize) -> Vec<Finish> {
        let mut state = self.lock();
        while state.finished.len() < count {
            state = self.0.1.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        std::mem::take(&mut state.finished)
    }

    /// Blocks until `count` tries ended in all, polled or not; panics after a minute, so a try
    /// that never started fails its test instead of hanging it.
    #[cfg(test)]
    pub(crate) fn wait_ended(&self, count: usize) {
        let (state, timeout) = self
            .0
            .1
            .wait_timeout_while(self.lock(), Duration::from_secs(60), |state| {
                state.ended < count
            })
            .unwrap_or_else(PoisonError::into_inner);
        assert!(
            !timeout.timed_out(),
            "{} of {count} tries ended",
            state.ended
        );
    }
}

pub(crate) fn failure(reason: FailureReason, key: &NodeKey, detail: impl Into<String>) -> Failure {
    Failure::new(reason, Some(key.clone()), detail)
}

pub(crate) fn invalid(key: &NodeKey, detail: impl Into<String>) -> Failure {
    failure(FailureReason::ProgramResultInvalid, key, detail)
}

pub(crate) fn binding<'a>(start: &BuiltinStart<'a>) -> Result<&'a RunBinding, Failure> {
    start.binding.ok_or_else(|| {
        failure(
            FailureReason::WorktreeUnavailable,
            start.key,
            "the run has no task worktree: it was not bound to a task",
        )
    })
}

pub(crate) fn node_with<'a>(start: &BuiltinStart<'a>) -> Result<&'a toml::Table, Failure> {
    start
        .definition
        .node(&start.key.node)
        .map(|node| &node.with)
        .ok_or_else(|| {
            invalid(
                start.key,
                format!("no node '{}' in the definition", start.key.node),
            )
        })
}

/// The `merge` built-in.
pub struct MergeNode {
    git: Git,
    tries: Tries,
    /// Each task worktree a run's merge wrote, with the git directory that trusts it, for
    /// [`BuiltinNode::recover`].
    worktrees: Arc<Mutex<HashMap<String, Vec<(PathBuf, PathBuf)>>>>,
    recoveries: Mutex<Vec<std::thread::JoinHandle<()>>>,
    /// The primary checkout of each repository by name (`work.repositories`).
    checkouts: Checkouts,
    /// The `RepoMerged` events not yet handed to the runtime, by run.
    events: Arc<Mutex<Vec<(String, Event)>>>,
}

impl MergeNode {
    pub fn new(git: Git) -> Self {
        Self {
            git,
            tries: Tries::default(),
            worktrees: Arc::default(),
            recoveries: Mutex::default(),
            checkouts: Arc::default(),
            events: Arc::default(),
        }
    }

    /// The primary checkout of each repository by name, instead of `work.repositories`.
    pub fn with_checkouts(self, checkouts: BTreeMap<String, PathBuf>) -> Self {
        *self
            .checkouts
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = checkouts;
        self
    }

    /// Waits for `count` tries to end and returns them.
    #[cfg(test)]
    pub(crate) fn wait_finished(&self, count: usize) -> Vec<Finish> {
        self.tries.wait_for(count)
    }

    /// Waits until `count` tries ended in all, leaving them for [`BuiltinNode::poll`].
    #[cfg(test)]
    pub(crate) fn wait_ended(&self, count: usize) {
        self.tries.wait_ended(count);
    }

    /// Waits for the recoveries `recover` started.
    #[cfg(test)]
    pub(crate) fn join_recoveries(&self) {
        let handles = std::mem::take(&mut *self.recoveries.lock().unwrap());
        for handle in handles {
            handle.join().unwrap();
        }
    }

    fn style(start: &BuiltinStart<'_>) -> Result<MergeStyle, Failure> {
        let with = node_with(start)?;
        match with.get("style").and_then(toml::Value::as_str) {
            None => Ok(MergeStyle::default()),
            Some(text) => MergeStyle::parse(text).ok_or_else(|| {
                invalid(
                    start.key,
                    format!(
                        "`with.style` must be \"ff-or-merge\", \"ff-only\" or \"merge-commit\", not \"{text}\""
                    ),
                )
            }),
        }
    }

    fn request(start: &BuiltinStart<'_>, style: MergeStyle) -> Result<MergeRequest, Failure> {
        let binding = binding(start)?;
        let (Some(task_worktree), Some(task_branch)) =
            (&binding.checkout.worktree, &binding.checkout.branch)
        else {
            return Err(failure(
                FailureReason::WorktreeUnavailable,
                start.key,
                "the task has no worktree or branch to merge into",
            ));
        };
        Ok(MergeRequest {
            task_worktree: task_worktree.clone(),
            run_git_dir: binding.worktree.git_dir.clone(),
            task_branch: task_branch.clone(),
            run_branch: binding.worktree.branch.clone(),
            run_id: start.run.to_string(),
            workflow: binding.workflow.clone(),
            todo: binding.task_id.clone(),
            style,
            job: false,
        })
    }
}

/// The merge's outcome as a try's result or failure.
async fn run_merge(git: &Git, request: &MergeRequest, key: &NodeKey) -> Result<Value, Failure> {
    match builtin_merge::merge(git, request).await {
        // Only the declared field: a definition's output schema rejects any other.
        Ok(Merged::FastForward { .. } | Merged::MergeCommit { .. }) => {
            Ok(json!({ "result": "merged" }))
        }
        Err(MergeRefusal::Conflict(files)) => Err(failure(
            FailureReason::MergeConflict,
            key,
            MergeRefusal::Conflict(files).to_string(),
        )),
        Err(refusal) => Err(failure(
            FailureReason::WorktreeUnavailable,
            key,
            refusal.to_string(),
        )),
    }
}

/// Aborts a merge in progress in `worktree`; does nothing when there is none.
async fn abort_half_done(git: &Git, worktree: &Path, run_git_dir: &Path) {
    let Ok(git_dir) = task_git_dir(worktree, run_git_dir) else {
        log::error!(
            "workflows: the task worktree's git directory is not trusted; no merge aborted"
        );
        return;
    };
    let git_dir = git_dir.as_path();
    let at = At {
        git_dir,
        directory: worktree,
        job: false,
    };
    let in_progress = git
        .run_at(at, &["rev-parse", "-q", "--verify", "MERGE_HEAD"])
        .await
        .is_ok();
    if in_progress && let Err(error) = git.run_at(at, &["merge", "--abort"]).await {
        log::error!("workflows: could not abort a half-done merge: {error}");
    }
}

impl BuiltinNode for MergeNode {
    fn start(&self, start: BuiltinStart<'_>) -> Result<(), Failure> {
        let style = Self::style(&start)?;
        let checkouts = self
            .checkouts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let git = self.git.clone();
        let key = start.key.clone();
        let run = start.run.to_string();
        let id = (run.clone(), key.clone(), start.try_number);
        if let Some(multi) = merge_repos::plan(&start, style, &checkouts)? {
            self.worktrees
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(run.clone(), Vec::new());
            let events = self.events.clone();
            let worktrees = self.worktrees.clone();
            return self.tries.spawn(id, move |tries, id| {
                let merged_one = |event: Event| {
                    events
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push((run.clone(), event));
                };
                let merging = |worktree: &Path, git_dir: &Path| {
                    worktrees
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .entry(run.clone())
                        .or_default()
                        .push((worktree.to_path_buf(), git_dir.to_path_buf()));
                };
                futures::executor::block_on(merge_repos::run(
                    &git,
                    &multi,
                    &key,
                    &merged_one,
                    &merging,
                    &|| tries.cancelled(id),
                ))
            });
        }
        let request = Self::request(&start, style)?;
        self.worktrees
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                run,
                vec![(request.task_worktree.clone(), request.run_git_dir.clone())],
            );
        self.tries.spawn(id, move |_, _| {
            futures::executor::block_on(run_merge(&git, &request, &key))
        })
    }

    fn take_events(&self) -> Vec<(String, Event)> {
        std::mem::take(&mut *self.events.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn poll(&self) -> Vec<Finish> {
        self.tries.poll()
    }

    fn stop(&self, tries: &[(String, NodeKey)]) {
        self.tries.stop(tries);
    }

    fn recover(&self, run: &str, _keys: &[NodeKey]) {
        let Some(worktrees) = self
            .worktrees
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run)
            .cloned()
        else {
            return;
        };
        let git = self.git.clone();
        let handle = std::thread::Builder::new()
            .name("workflow-merge-recover".to_string())
            .spawn(move || {
                for (worktree, git_dir) in worktrees {
                    futures::executor::block_on(abort_half_done(&git, &worktree, &git_dir));
                }
            });
        if let Ok(handle) = handle {
            self.recoveries
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(handle);
        }
    }
}

/// Time for a `wait`: tests use a fake one so nothing really sleeps.
pub trait WaitClock: Send + Sync + 'static {
    /// The time since some fixed start.
    fn now(&self) -> Duration;
    /// Lets `duration` pass.
    fn sleep(&self, duration: Duration);
}

/// The real clock.
pub struct SystemClock {
    origin: Instant,
}

impl SystemClock {
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl WaitClock for SystemClock {
    fn now(&self) -> Duration {
        self.origin.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// Reads one of the writer's environment variables.
pub type EnvLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The `wait` built-in.
pub struct WaitNode {
    clock: Arc<dyn WaitClock>,
    gh: PathBuf,
    tries: Tries,
    /// The sandbox probe, [`os_sandbox_probe`] unless a test says otherwise.
    probe: SandboxProbe,
    /// Git, for the task remote and the worktree's git directories.
    git: Git,
    /// The writer's environment, the process's own unless a test says otherwise.
    vars: EnvLookup,
    /// How a sandboxed pass sets up its sandbox, [`builtin_wait::wrap_in_sandbox`] unless a test
    /// says otherwise.
    sandbox_wrap: SandboxWrap,
    /// The declared engine-only secrets `with.env` refuses besides the fixed ones; `None` reads
    /// the wiring's set ([`crate::extensions::EngineWiring::set_engine_only_secrets`]).
    engine_only: Option<BTreeSet<String>>,
    /// Where the declared repositories and each repository's `merge_is_ship` are read from.
    wiring: Arc<crate::extensions::EngineWiring>,
}

impl WaitNode {
    pub fn new(clock: Arc<dyn WaitClock>, gh: impl Into<PathBuf>) -> Self {
        Self {
            clock,
            gh: gh.into(),
            tries: Tries::default(),
            probe: os_sandbox_probe(),
            git: Git::new("git"),
            vars: Arc::new(|name| std::env::var(name).ok()),
            sandbox_wrap: builtin_wait::wrap_in_sandbox,
            engine_only: None,
            wiring: Arc::default(),
        }
    }

    /// Reads the declared repositories from the engine's `wiring`.
    pub fn with_wiring(mut self, wiring: Arc<crate::extensions::EngineWiring>) -> Self {
        self.wiring = wiring;
        self
    }

    /// Refuses `names` in `with.env` (besides the fixed names) instead of the wiring's set.
    pub fn with_engine_only_secrets(mut self, names: impl IntoIterator<Item = String>) -> Self {
        self.engine_only = Some(names.into_iter().filter(|name| !name.is_empty()).collect());
        self
    }

    fn refuses_in_env(&self, name: &str) -> bool {
        match &self.engine_only {
            Some(declared) => ENGINE_ONLY_FALLBACK.contains(&name) || declared.contains(name),
            None => self.wiring.is_engine_only_secret(name),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_sandbox_wrap(mut self, sandbox_wrap: SandboxWrap) -> Self {
        self.sandbox_wrap = sandbox_wrap;
        self
    }

    pub fn with_probe(mut self, probe: SandboxProbe) -> Self {
        self.probe = probe;
        self
    }

    pub fn with_git(mut self, git: Git) -> Self {
        self.git = git;
        self
    }

    pub fn with_vars(mut self, vars: EnvLookup) -> Self {
        self.vars = vars;
        self
    }

    /// Waits for `count` tries to end and returns them.
    #[cfg(test)]
    pub(crate) fn wait_finished(&self, count: usize) -> Vec<Finish> {
        self.tries.wait_for(count)
    }

    /// Waits until `count` tries ended in all, leaving them for [`BuiltinNode::poll`].
    #[cfg(test)]
    pub(crate) fn wait_ended(&self, count: usize) {
        self.tries.wait_ended(count);
    }

    /// The first pass's request, and the poll interval.
    fn request(&self, start: &BuiltinStart<'_>) -> Result<(WaitRequest, Duration), Failure> {
        let binding = binding(start)?;
        // `{{inputs.x}}` and `{{nodes.n.f}}` in `with` read the run's inputs and the results of
        // the nodes that finished, so `pr = "{{nodes.publish.pr}}"` is the published pull request.
        let with = &crate::dispatch_program::program_settings_in(
            node_with(start)?,
            &binding.inputs,
            start.state,
            None,
            Some(&binding.attempt_dir),
        );
        let key = start.key;
        let condition = with
            .get("condition")
            .and_then(toml::Value::as_str)
            .and_then(WaitCondition::parse)
            .ok_or_else(|| {
                invalid(
                    key,
                    "`with.condition` must be \"ci_green\", \"pr_merged\", \"deploy\" or \"command\"",
                )
            })?;
        let command = match with.get("command") {
            None => Vec::new(),
            Some(value) => value
                .as_array()
                .and_then(|items| {
                    items
                        .iter()
                        .map(|item| item.as_str().map(str::to_string))
                        .collect()
                })
                .ok_or_else(|| invalid(key, "`with.command` must be a list of text"))?,
        };
        let minutes = |name: &str, default: Duration| -> Result<Duration, Failure> {
            match with.get(name) {
                None => Ok(default),
                Some(value) => value
                    .as_integer()
                    .and_then(|minutes| u64::try_from(minutes).ok())
                    .map(|minutes| Duration::from_secs(minutes * 60))
                    .ok_or_else(|| invalid(key, format!("`with.{name}` must be whole minutes"))),
            }
        };
        let names = match with.get("env") {
            None => Vec::new(),
            Some(value) => value
                .as_array()
                .and_then(|items| {
                    items
                        .iter()
                        .map(|item| {
                            item.as_str()
                                .filter(|name| is_variable_name(name))
                                .map(str::to_string)
                        })
                        .collect::<Option<Vec<_>>>()
                })
                .ok_or_else(|| invalid(key, "`with.env` must be a list of variable names"))?,
        };
        if let Some(name) = names.iter().find(|name| self.refuses_in_env(name)) {
            return Err(invalid(
                key,
                format!("`with.env` cannot pass the engine-only secret {name}"),
            ));
        }
        // The node's chosen token of the task repository; a token the run does not hold fails
        // the node before any pass starts.
        let tokens = crate::token_policy::node_edits_for(binding, start.definition, &key.node)
            .map_err(|refusal| refusal.failure(key))?;
        // While `workflows.scoped_tokens` is on, `with.env` passes no token but that one.
        let grants = &binding.setup.token_grants;
        let declared_access = match grants {
            crate::token_policy::TokenGrants::Off => Vec::new(),
            _ => self.wiring.declared(),
        };
        let profile_edits = binding.setup.env_edits();
        if let Some(token) = names.iter().find_map(|name| {
            crate::token_policy::token_in_with_env(
                name,
                &profile_edits,
                &declared_access,
                grants,
                &tokens.chosen,
            )
        }) {
            return Err(invalid(key, format!("`with.env` cannot pass {token}")));
        }
        let mut env = BTreeMap::new();
        let gh_vars = if condition.uses_gh() { GH_VARS } else { &[] };
        for name in BASE_VARS
            .iter()
            .chain(gh_vars)
            .copied()
            .chain(names.iter().map(String::as_str))
        {
            // A name that is not set is skipped, never passed empty.
            if let Some(value) = (self.vars)(name) {
                env.insert(name.to_string(), value);
            }
        }
        if condition.uses_gh() {
            // The node's chosen token of the task repository, read in place of its default.
            let declared = self.wiring.declared();
            let access =
                crate::repo_access::task_access(&declared, &binding.setup.repositories, &|| {
                    task_remote_url(&self.git, binding)
                });
            crate::repo_access::use_repository_token(
                &mut env,
                &declared,
                access.as_ref(),
                &tokens.chosen,
                &*self.vars,
            );
        }
        let interval = minutes("interval_minutes", DEFAULT_INTERVAL)?.max(Duration::from_secs(60));
        let give_up = minutes("give_up_minutes", DEFAULT_GIVE_UP)?;
        let worktree = binding.checkout.worktree.clone().ok_or_else(|| {
            failure(
                FailureReason::WorktreeUnavailable,
                key,
                "the task has no worktree to wait in",
            )
        })?;
        Ok((
            WaitRequest {
                condition,
                pr: with
                    .get("pr")
                    .and_then(toml::Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                command,
                // `with.merge_is_ship` when given, else the task's own (as a `deploy` wait of
                // `ship PR`, which names none, needs it).
                merge_is_ship: match with.get("merge_is_ship") {
                    Some(value) => value.as_bool().unwrap_or(false),
                    None => self.wiring.merge_is_ship(
                        &binding.setup.repositories,
                        crate::builtin_publish::task_file(binding)
                            .and_then(|task| task.merge_is_ship),
                    ),
                },
                scratch: scratch_dir(binding, key, start.try_number),
                worktree,
                gh: self.gh.clone(),
                elapsed: Duration::ZERO,
                give_up: Some(give_up),
                launch: WaitLaunch::AsUser,
                env,
                repo: None,
                sandbox_wrap: self.sandbox_wrap,
            },
            interval,
        ))
    }

    /// Decides how the passes start, once, before the poll thread. A wait that runs
    /// nothing needs no decision. Otherwise this builds the wait's
    /// sandbox policy, probes it, and [`unsandboxed::decide`]s over the probe's answer, the run's
    /// permit and the mode: sandboxed, unsandboxed by a person's or the setting's word,
    /// `SandboxRequired` (the runtime asks) or `SandboxRefused`.
    fn confine(&self, start: &BuiltinStart<'_>, request: &mut WaitRequest) -> Result<(), Failure> {
        if !request.runs_a_process() {
            return Ok(());
        }
        let policy = self.policy(start, request)?;
        let availability = (self.probe)(&policy, &request.worktree).and_then(|()| {
            Sandbox::new(policy.clone())
                .map(drop)
                .map_err(|error| error.to_string())
        });
        let refusal = |reason, detail| Err(failure(reason, start.key, detail));
        request.launch = match unsandboxed::decide(&availability, &start.permit, start.mode) {
            unsandboxed::Launch::Sandboxed => WaitLaunch::Sandboxed(policy),
            unsandboxed::Launch::Unsandboxed { note } => {
                log::warn!(
                    "workflows: wait {} of run {} runs without the OS sandbox: {note}",
                    start.key,
                    start.run
                );
                WaitLaunch::Unsandboxed
            }
            unsandboxed::Launch::Ask { message } => {
                return refusal(FailureReason::SandboxRequired, message);
            }
            unsandboxed::Launch::Refuse { message } => {
                return refusal(FailureReason::SandboxRefused, message);
            }
        };
        Ok(())
    }

    /// The wait's sandbox policy: the scratch directory writable, the rest read-only, the
    /// worktree's git directories protected, and the network per condition. A `gh` condition
    /// reaches the task remote's hosts, a URL `pr`'s host and any declared ones, and is told its
    /// repository (`--repo`, set here); `command` and `deploy` reach the declared hosts only, and
    /// in a test-mode run none ([`crate::dispatch_program::confine_for_test_mode`]).
    fn policy(
        &self,
        start: &BuiltinStart<'_>,
        request: &mut WaitRequest,
    ) -> Result<SandboxPolicy, Failure> {
        let key = start.key;
        let binding = binding(start)?;
        let denied = |detail: &str| failure(FailureReason::PermissionDenied, key, detail);
        let mut permissions = start
            .definition
            .node(&key.node)
            .and_then(|node| node.permissions.clone())
            .unwrap_or_default();
        // A test-mode run's wait reaches no network, whatever it declares.
        if binding.setup.facts.test_mode {
            crate::dispatch_program::confine_for_test_mode(&mut permissions);
        }
        let declared = permissions.network;
        let wants_remote = declared.iter().any(|entry| entry == REMOTE_ENTRY);
        let gh = request.condition.uses_gh();
        let remote = (wants_remote || gh)
            .then(|| task_remote_url(&self.git, binding))
            .flatten();
        let mut hosts = if wants_remote {
            let remote = remote
                .as_deref()
                .and_then(remote_hosts)
                .ok_or_else(|| denied(NO_ORIGIN))?;
            expand_remote(&declared, &remote)
        } else {
            declared
        };
        if gh {
            let from_pr = builtin_wait::pr_url(&request.pr);
            let github = remote.as_deref().and_then(builtin_wait::github_repo);
            if github.is_some() {
                hosts.extend(["github.com".to_string(), "*.github.com".to_string()]);
            } else if let Some(remote) = remote.as_deref().and_then(remote_hosts) {
                hosts.extend(remote);
            }
            if let Some((host, _)) = &from_pr {
                hosts.extend([host.clone(), format!("*.{host}")]);
            }
            if hosts.is_empty() {
                return Err(denied(NO_GH_HOST));
            }
            let repo = from_pr.map(|(_, repo)| repo).or(github);
            request.repo = Some(repo.ok_or_else(|| denied(NO_GH_REPO))?);
            request.env = builtin_wait::gh_env(
                std::mem::take(&mut request.env),
                &request.pr,
                remote.as_deref(),
            );
        }
        let mut seen = HashSet::new();
        hosts.retain(|host| seen.insert(host.clone()));
        // The task worktree's git directories come from the run's record, never from git
        // discovering them in the tree ([`task_git_dir`]). Only the scratch directory is writable,
        // so they are read-only either way; naming them also hides their contents on macOS.
        let mut git_dirs: Vec<PathBuf> = Vec::new();
        if let Ok(git_dir) = task_git_dir(&request.worktree, &binding.worktree.git_dir) {
            if let Ok(common) = common_dir_of(&git_dir) {
                git_dirs.push(common);
            }
            git_dirs.insert(0, git_dir);
        }
        git_dirs.dedup();
        Ok(SandboxPolicy {
            fs: SandboxFsPolicy::Restricted {
                writable_paths: vec![request.scratch.clone()],
            },
            network: if hosts.is_empty() {
                SandboxNetPolicy::Blocked
            } else {
                SandboxNetPolicy::Restricted {
                    allowed_domains: hosts,
                }
            },
            git: GitSandboxPolicy::Denied { git_dirs },
            read_only_masks: Vec::new(),
        })
    }
}

/// A shell-style variable name: letters, digits and `_`, not starting with a digit.
fn is_variable_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Passes until the condition is satisfied, fails or gives up; `None` when stopped meanwhile.
fn poll_wait(
    clock: &dyn WaitClock,
    tries: &Tries,
    id: &TryId,
    mut request: WaitRequest,
    interval: Duration,
) -> Result<Value, Failure> {
    let key = &id.1;
    let began = clock.now();
    loop {
        if tries.cancelled(id) {
            return Ok(Value::Null);
        }
        request.elapsed = clock.now().saturating_sub(began);
        match futures::executor::block_on(builtin_wait::wait(&request)) {
            WaitOutcome::Satisfied => return Ok(json!({ "result": builtin_wait::SATISFIED })),
            WaitOutcome::TimedOut(message) => {
                return Err(failure(FailureReason::WaitTimedOut, key, message));
            }
            WaitOutcome::Failed(message) => return Err(invalid(key, message)),
            WaitOutcome::OpenGate(question) => {
                return Err(invalid(
                    key,
                    format!("a built-in wait cannot open a gate: {question}"),
                ));
            }
            WaitOutcome::Waiting => {}
        }
        // Sleep to the next pass, but not past the give-up time, and in slices so a stop is seen.
        let give_up = request.give_up.unwrap_or(DEFAULT_GIVE_UP);
        let due = (clock.now() + interval).min(began + give_up);
        loop {
            let now = clock.now();
            if now >= due || tries.cancelled(id) {
                break;
            }
            clock.sleep((due - now).min(SLEEP_SLICE));
        }
    }
}

impl BuiltinNode for WaitNode {
    fn start(&self, start: BuiltinStart<'_>) -> Result<(), Failure> {
        let (mut request, interval) = self.request(&start)?;
        self.confine(&start, &mut request)?;
        let clock = self.clock.clone();
        let id = (start.run.to_string(), start.key.clone(), start.try_number);
        self.tries.spawn(id, move |tries, id| {
            poll_wait(clock.as_ref(), tries, id, request, interval)
        })
    }

    fn poll(&self) -> Vec<Finish> {
        self.tries.poll()
    }

    fn stop(&self, tries: &[(String, NodeKey)]) {
        self.tries.stop(tries);
    }
}
