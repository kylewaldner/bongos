//! [`FakeForge`]: an in-memory [`Forge`] with scripted answers and a call log.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use crate::{
    ActionsPermissions, BranchRule, CacheEntry, CacheUsage, CallOptions, EnvironmentInfo,
    FileContent, Forge, ForgeError, IssueInfo, IssueRequest, IssueState, JobInfo, PrInfo,
    PrRequest, PrState, RepoInfo, RepoRef, RunInfo, SecretScope, SelectedActions, TokenScope,
    TreeBlob, WorkflowInfo, WorkflowState, WriteAccess, truncated_tree_error,
};

/// One recorded call. Secret values are never recorded: the text `<redacted>` stands in their
/// place in `args`, and only `had_token` says whether a token was given (the token itself is in
/// [`RecordedCall::options`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForgeCall {
    pub method: &'static str,
    pub args: Vec<String>,
    pub had_token: bool,
}

/// A recorded call together with the options it was made with. The token is kept for tests to
/// compare; its `Debug` output stays `<redacted>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedCall {
    pub call: ForgeCall,
    pub options: CallOptions,
}

struct Script<T> {
    queue: VecDeque<Result<T, ForgeError>>,
    default: Option<Result<T, ForgeError>>,
}

impl<T> Default for Script<T> {
    fn default() -> Self {
        Self {
            queue: VecDeque::new(),
            default: None,
        }
    }
}

impl<T: Clone> Script<T> {
    /// The front of the queue, if any.
    fn take_queued(&mut self) -> Option<Result<T, ForgeError>> {
        self.queue.pop_front()
    }

    /// The default answer, or the `unscripted <method>` error.
    fn fallback(&self, method: &str) -> Result<T, ForgeError> {
        self.default
            .clone()
            .unwrap_or_else(|| Err(ForgeError::Other(format!("unscripted {method}"))))
    }

    fn next(&mut self, method: &str) -> Result<T, ForgeError> {
        self.take_queued().unwrap_or_else(|| self.fallback(method))
    }
}

/// A deterministic 40-digit fake sha derived from `text` (not a real git hash).
pub(crate) fn fake_sha(text: &str) -> String {
    let hash = |seed: u64| {
        text.bytes().fold(seed, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        })
    };
    let first = hash(0xcbf2_9ce4_8422_2325);
    let second = hash(0x8422_2325_cbf2_9ce4);
    format!("{first:016x}{second:016x}{:08x}", (first ^ second) as u32)
}

/// What one seeded repository holds in the store of [`FakeForge`].
struct RepoStore {
    /// The default branch and settings `repo_view` answers.
    info: RepoInfo,
    /// File text by ref, then path.
    files: BTreeMap<String, BTreeMap<String, String>>,
    prs: Vec<PrInfo>,
    /// Environments by name, with their wait timer.
    environments: BTreeMap<String, Option<u32>>,
    repo_secrets: BTreeSet<String>,
    environment_secrets: BTreeMap<String, BTreeSet<String>>,
    organization_secrets: BTreeSet<String>,
    workflows: BTreeMap<String, WorkflowState>,
    /// `workflow_disable` needs the workflow file on the default branch.
    disable_needs_file: bool,
    /// Made only to hold pull requests (by [`FakeForge::over_git`]); it answers nothing else
    /// until the repository is seeded.
    prs_only: bool,
}

impl RepoStore {
    fn new() -> Self {
        Self {
            info: RepoInfo {
                default_branch: "main".into(),
                visibility: "public".into(),
                private: false,
                allow_merge_commit: true,
                allow_squash_merge: true,
                allow_rebase_merge: true,
            },
            files: BTreeMap::new(),
            prs: Vec::new(),
            environments: BTreeMap::new(),
            repo_secrets: BTreeSet::new(),
            environment_secrets: BTreeMap::new(),
            organization_secrets: BTreeSet::new(),
            workflows: BTreeMap::new(),
            disable_needs_file: false,
            prs_only: false,
        }
    }

    fn files_at(&self, git_ref: &str) -> impl Iterator<Item = (&String, &String)> {
        self.files.get(git_ref).into_iter().flatten()
    }

    /// The entries `GhForge::list_dir` returns for a folder: the full paths of the files and
    /// subfolders directly in it, sorted. `None` when no file lies under the folder.
    fn list_dir(&self, path: &str) -> Option<Vec<String>> {
        let folder = path.trim_matches('/');
        let prefix = if folder.is_empty() {
            String::new()
        } else {
            format!("{folder}/")
        };
        let mut entries = BTreeSet::new();
        for (file, _) in self.files_at(&self.info.default_branch) {
            let Some(rest) = file.strip_prefix(&prefix) else {
                continue;
            };
            let entry = match rest.split_once('/') {
                Some((subfolder, _)) => format!("{prefix}{subfolder}"),
                None => file.clone(),
            };
            entries.insert(entry);
        }
        (!entries.is_empty()).then(|| entries.into_iter().collect())
    }
}

/// The issues, labels and comments of one repository on the in-memory issue host.
#[derive(Default)]
struct IssueHost {
    issues: Vec<IssueInfo>,
    comments: BTreeMap<u64, Vec<String>>,
    labels: BTreeSet<String>,
    refused_assignees: BTreeSet<String>,
}

#[derive(Default)]
struct Inner {
    /// The store, by repository; a repository in it is seeded.
    stores: BTreeMap<String, RepoStore>,
    /// The in-memory issue host, by repository.
    hosts: BTreeMap<String, IssueHost>,
    /// Failures for the next issue calls (any issue method, label or probe call), oldest first.
    issue_failures: VecDeque<ForgeError>,
    /// Failures for the next calls of one issue-host method, by method, oldest first.
    method_failures: BTreeMap<&'static str, VecDeque<ForgeError>>,
    token_scopes: BTreeMap<String, TokenScope>,
    calls: Vec<RecordedCall>,
    /// How many calls each method has had, counted once per call (not per page).
    call_counts: BTreeMap<&'static str, u64>,
    pr_open: Script<PrInfo>,
    pr_find: Script<Option<PrInfo>>,
    pr_view: Script<PrInfo>,
    /// The base each pull request was last retargeted to, by number.
    pr_bases: BTreeMap<u64, String>,
    workflow_dispatch: Script<()>,
    workflow_enable: Script<()>,
    workflow_disable: Script<()>,
    workflow_view: Script<WorkflowInfo>,
    runs_list: Script<Vec<RunInfo>>,
    run_view: Script<RunInfo>,
    run_cancel: Script<()>,
    run_jobs: Script<Vec<JobInfo>>,
    /// The jobs of each run, answered before the `run_jobs` script.
    jobs_by_run: BTreeMap<u64, Result<Vec<JobInfo>, ForgeError>>,
    secret_names: Script<Vec<String>>,
    environment_put: Script<()>,
    repo_view: Script<RepoInfo>,
    owner_is_user: Script<bool>,
    file_view: Script<FileContent>,
    environment_view: Script<EnvironmentInfo>,
    environment_secret_names: Script<Vec<String>>,
    organization_secret_names: Script<Vec<String>>,
    branch_required_checks: Script<Vec<String>>,
    branch_rules: Script<Vec<BranchRule>>,
    actions_permissions: Script<ActionsPermissions>,
    selected_actions: Script<SelectedActions>,
    caches: Vec<CacheEntry>,
    /// The `(repository, workflow)` of each successful `workflow_disable`, in call order.
    disabled: Vec<(String, String)>,
    /// The state `workflow_view` answers for a `(repository, workflow)` over git.
    git_workflow_states: BTreeMap<(String, String), WorkflowState>,
    tree: Script<Vec<TreeBlob>>,
    list_dir: Script<Option<Vec<String>>>,
    /// Whether `tree` answers as the provider does for a tree too large to list.
    tree_truncated: bool,
    /// Entries per page of `caches_list`; `None` means 100, like the provider.
    cache_page_size: Option<usize>,
    /// Failures by method and absolute call number (see `call_counts`); each is used once.
    nth_failures: BTreeMap<(&'static str, u64), ForgeError>,
    /// Failures by method that apply to every call, until the fake is dropped.
    always_failures: BTreeMap<&'static str, ForgeError>,
    /// The folder of bare repositories `<owner>/<name>.git` that `over_git` reads.
    git_base: Option<PathBuf>,
    /// What pull request URLs start with; `None` means `https://github.com`.
    pr_url_base: Option<String>,
}

/// Answers each method from its own queue, then from its default, then with
/// `ForgeError::Other("unscripted <method>")`. Share it as `Arc<FakeForge>`.
#[derive(Default)]
pub struct FakeForge {
    inner: Mutex<Inner>,
}

impl FakeForge {
    /// The base pull request `number` was last retargeted to with `pr_set_base`.
    pub fn pr_base(&self, number: u64) -> Option<String> {
        self.lock().pr_bases.get(&number).cloned()
    }
}

macro_rules! scripting {
    ($(($field:ident, $push:ident, $default:ident, $ty:ty)),* $(,)?) => {
        impl FakeForge {
            $(
                /// Queues one answer for this method.
                pub fn $push(&self, answer: Result<$ty, ForgeError>) {
                    self.lock().$field.queue.push_back(answer);
                }
                /// Sets the answer used when this method's queue is empty.
                pub fn $default(&self, answer: Result<$ty, ForgeError>) {
                    self.lock().$field.default = Some(answer);
                }
            )*
        }
    };
}

scripting!(
    (pr_open, push_pr_open, default_pr_open, PrInfo),
    (pr_find, push_pr_find, default_pr_find, Option<PrInfo>),
    (pr_view, push_pr_view, default_pr_view, PrInfo),
    (
        workflow_dispatch,
        push_workflow_dispatch,
        default_workflow_dispatch,
        ()
    ),
    (
        workflow_enable,
        push_workflow_enable,
        default_workflow_enable,
        ()
    ),
    (
        workflow_disable,
        push_workflow_disable,
        default_workflow_disable,
        ()
    ),
    (
        workflow_view,
        push_workflow_view,
        default_workflow_view,
        WorkflowInfo
    ),
    (runs_list, push_runs_list, default_runs_list, Vec<RunInfo>),
    (run_view, push_run_view, default_run_view, RunInfo),
    (run_cancel, push_run_cancel, default_run_cancel, ()),
    (run_jobs, push_run_jobs, default_run_jobs, Vec<JobInfo>),
    (
        secret_names,
        push_secret_names,
        default_secret_names,
        Vec<String>
    ),
    (
        environment_put,
        push_environment_put,
        default_environment_put,
        ()
    ),
    (repo_view, push_repo_view, default_repo_view, RepoInfo),
    (
        owner_is_user,
        push_owner_is_user,
        default_owner_is_user,
        bool
    ),
    (file_view, push_file_view, default_file_view, FileContent),
    (
        environment_view,
        push_environment_view,
        default_environment_view,
        EnvironmentInfo
    ),
    (
        environment_secret_names,
        push_environment_secret_names,
        default_environment_secret_names,
        Vec<String>
    ),
    (
        organization_secret_names,
        push_organization_secret_names,
        default_organization_secret_names,
        Vec<String>
    ),
    (
        branch_required_checks,
        push_branch_required_checks,
        default_branch_required_checks,
        Vec<String>
    ),
    (
        branch_rules,
        push_branch_rules,
        default_branch_rules,
        Vec<BranchRule>
    ),
    (
        actions_permissions,
        push_actions_permissions,
        default_actions_permissions,
        ActionsPermissions
    ),
    (
        selected_actions,
        push_selected_actions,
        default_selected_actions,
        SelectedActions
    ),
    (tree, push_tree, default_tree, Vec<TreeBlob>),
    (
        list_dir,
        push_list_dir,
        default_list_dir,
        Option<Vec<String>>
    ),
);

/// `set_*` answers every later call of the method with the given value (the method's default
/// answer); each setter is the `default_*` of the same method under the name callers expect.
macro_rules! setters {
    ($(($set:ident, $default:ident, $ty:ty)),* $(,)?) => {
        impl FakeForge {
            $(
                pub fn $set(&self, value: $ty) {
                    self.$default(Ok(value));
                }
            )*
        }
    };
}

setters!(
    (
        set_environment_view,
        default_environment_view,
        EnvironmentInfo
    ),
    (
        set_environment_secret_names,
        default_environment_secret_names,
        Vec<String>
    ),
    (
        set_organization_secret_names,
        default_organization_secret_names,
        Vec<String>
    ),
    (
        set_branch_required_checks,
        default_branch_required_checks,
        Vec<String>
    ),
    (set_branch_rules, default_branch_rules, Vec<BranchRule>),
    (
        set_actions_permissions,
        default_actions_permissions,
        ActionsPermissions
    ),
    (
        set_selected_actions,
        default_selected_actions,
        SelectedActions
    ),
    (set_tree, default_tree, Vec<TreeBlob>),
);

impl FakeForge {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// A fake whose `file_view`, `list_dir`, `repo_view` and `workflow_disable` read the bare
    /// repositories `<base>/<owner>/<name>.git` with git (the default branch is the one `HEAD`
    /// names). A missing repository is `NotFound`; a missing file is `NotFound` for `file_view`
    /// and a missing folder is `None` for `list_dir`. Pull requests of any repository are kept in
    /// memory without seeding it (see [`Self::prs`]). Every other method answers as from
    /// [`Self::new`]. Failures, queues and call records apply as usual, and a queued answer wins
    /// over git.
    pub fn over_git(base: &Path) -> Arc<Self> {
        let fake = Self::default();
        fake.lock().git_base = Some(base.to_path_buf());
        Arc::new(fake)
    }

    /// Makes every call of `method` fail with `error` from now on (the call is still recorded
    /// and counted). Covers the methods [`Self::fail_nth`] covers, except `run_jobs`.
    pub fn fail_always(&self, method: &'static str, error: ForgeError) {
        self.lock().always_failures.insert(method, error);
    }

    /// Sets what the URLs of opened pull requests start with (default `https://github.com`).
    pub fn set_pr_url_base(&self, base: &str) {
        self.lock().pr_url_base = Some(base.trim_end_matches('/').to_string());
    }

    /// The pull requests of the repository in the store, oldest first.
    pub fn prs(&self, repo: &RepoRef) -> Vec<PrInfo> {
        self.lock()
            .stores
            .get(repo.as_str())
            .map(|store| store.prs.clone())
            .unwrap_or_default()
    }

    pub fn calls(&self) -> Vec<ForgeCall> {
        self.lock()
            .calls
            .iter()
            .map(|recorded| recorded.call.clone())
            .collect()
    }

    /// Every call with the options it was made with, in call order.
    pub fn recorded(&self) -> Vec<RecordedCall> {
        self.lock().calls.clone()
    }

    /// Sets the answer of `run_jobs` for the run `run_id`, until it is set again; runs with no
    /// answer set are answered from the `run_jobs` script.
    pub fn set_run_jobs(&self, run_id: u64, answer: Result<Vec<JobInfo>, ForgeError>) {
        self.lock().jobs_by_run.insert(run_id, answer);
    }

    /// Adds one cache entry; entries list in the order they were seeded.
    pub fn seed_cache(&self, entry: CacheEntry) {
        self.lock().caches.push(entry);
    }

    /// Entries per `caches_list` page, so tests exercise paging (at least 1).
    pub fn set_cache_page_size(&self, size: usize) {
        self.lock().cache_page_size = Some(size.max(1));
    }

    /// Makes every later `tree` call fail as a truncated tree does ([`truncated_tree_error`]).
    pub fn set_tree_truncated(&self, truncated: bool) {
        self.lock().tree_truncated = truncated;
    }

    /// Fails the `n`th call of `method` made after this one (1 is the next call) with `error`,
    /// counted per method; every other call is answered as usual. A failed call does not consume
    /// a scripted answer. Works for every [`Forge`] method; a paged call such as `caches_list`
    /// counts once.
    pub fn fail_nth(&self, method: &'static str, n: u64, error: ForgeError) {
        let mut inner = self.lock();
        let target = inner.call_counts.get(method).copied().unwrap_or(0) + n;
        inner.nth_failures.insert((method, target), error);
    }

    /// The next call of `method` fails with `error`; later calls succeed again.
    pub fn fail_once(&self, method: &'static str, error: ForgeError) {
        self.fail_nth(method, 1, error);
    }

    /// Makes the next issue-host call (any issue method, `label_ensure` or `token_probe`) fail
    /// with `error`. Failures queue and are used one per call, oldest first.
    pub fn inject_issue_failure(&self, error: ForgeError) {
        self.lock().issue_failures.push_back(error);
    }

    /// Makes the next call of the issue-host method `method` (for example `issue_open`) fail
    /// with `error`, after any failure queued by [`Self::inject_issue_failure`]. Failures queue
    /// per method and are used one per call, oldest first. For a failure at a chosen call number
    /// of any method, use [`Self::fail_nth`].
    pub fn inject_method_failure(&self, method: &'static str, error: ForgeError) {
        self.lock()
            .method_failures
            .entry(method)
            .or_default()
            .push_back(error);
    }

    /// Makes opening an issue that assigns `user` fail, as a host does for a user who cannot be
    /// assigned.
    pub fn refuse_assignee(&self, repo: &RepoRef, user: &str) {
        self.lock()
            .hosts
            .entry(repo.to_string())
            .or_default()
            .refused_assignees
            .insert(user.to_string());
    }

    /// Sets what `token_probe` finds for `repo`.
    pub fn set_token_scope(&self, repo: &RepoRef, scope: TokenScope) {
        self.lock().token_scopes.insert(repo.to_string(), scope);
    }

    /// Every issue of the repository, open and closed, oldest first.
    pub fn issues(&self, repo: &RepoRef) -> Vec<IssueInfo> {
        self.lock()
            .hosts
            .get(repo.as_str())
            .map(|host| host.issues.clone())
            .unwrap_or_default()
    }

    /// The comments of one issue, oldest first.
    pub fn issue_comments(&self, repo: &RepoRef, number: u64) -> Vec<String> {
        self.lock()
            .hosts
            .get(repo.as_str())
            .and_then(|host| host.comments.get(&number).cloned())
            .unwrap_or_default()
    }

    /// The labels that exist on the repository.
    pub fn labels(&self, repo: &RepoRef) -> Vec<String> {
        self.lock()
            .hosts
            .get(repo.as_str())
            .map(|host| host.labels.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Marks `repo` as seeded: an empty store with default branch `main` and public settings
    /// that allow every merge method. Methods with a store answer use it for a seeded
    /// repository (after an injected failure and the method's queue). Seeding twice changes
    /// nothing.
    pub fn seed(&self, repo: &RepoRef) {
        self.lock().store(repo);
    }

    /// Puts a file at `git_ref` and `path`, replacing any earlier one; its sha is a fake one
    /// derived from `text`. Seeds the repository.
    pub fn put_file(&self, repo: &RepoRef, git_ref: &str, path: &str, text: &str) {
        self.lock()
            .store(repo)
            .files
            .entry(git_ref.to_string())
            .or_default()
            .insert(path.to_string(), text.to_string());
    }

    /// Removes the file at `git_ref` and `path`, if present. Seeds the repository.
    pub fn remove_file(&self, repo: &RepoRef, git_ref: &str, path: &str) {
        if let Some(files) = self.lock().store(repo).files.get_mut(git_ref) {
            files.remove(path);
        }
    }

    /// The stored file at `git_ref` and `path`, read straight from the store (no call is
    /// recorded, no failure or queue applies).
    pub fn file(&self, repo: &RepoRef, git_ref: &str, path: &str) -> Option<FileContent> {
        let inner = self.lock();
        let text = inner
            .stores
            .get(repo.as_str())?
            .files
            .get(git_ref)?
            .get(path)?;
        Some(FileContent {
            text: text.clone(),
            sha: fake_sha(text),
        })
    }

    /// Sets the default branch `repo_view` answers and `list_dir` reads. Seeds the repository.
    pub fn set_default_branch(&self, repo: &RepoRef, branch: &str) {
        self.lock().store(repo).info.default_branch = branch.to_string();
    }

    /// Merges the stored pull request `number`: it becomes `Merged`, gets a fake merge commit,
    /// and the files of its head ref are copied onto its base ref (head files overwrite base
    /// paths; files only on the base stay). Records no call and applies no failure. Fails with
    /// `NotFound` for an unseeded repository or an unknown number, and with `Other` when the
    /// pull request is not open.
    pub fn merge_pr(&self, repo: &RepoRef, number: u64) -> Result<PrInfo, ForgeError> {
        let mut inner = self.lock();
        let store = inner
            .stores
            .get_mut(repo.as_str())
            .ok_or(ForgeError::NotFound)?;
        let index = store
            .prs
            .iter()
            .position(|pr| pr.number == number)
            .ok_or(ForgeError::NotFound)?;
        let pr = store.prs[index].clone();
        if pr.state != PrState::Open {
            return Err(ForgeError::Other(format!(
                "pull request {number} is not open"
            )));
        }
        let head_files = store
            .files
            .get(&pr.head_branch)
            .cloned()
            .unwrap_or_default();
        store
            .files
            .entry(pr.base_branch.clone())
            .or_default()
            .extend(head_files);
        let merged = PrInfo {
            state: PrState::Merged,
            merge_commit: Some(fake_sha(&format!("merge {repo} {number}"))),
            ..pr
        };
        store.prs[index] = merged.clone();
        Ok(merged)
    }

    /// Adds an environment with its wait timer in minutes. Seeds the repository.
    pub fn put_environment(&self, repo: &RepoRef, name: &str, wait_timer: Option<u32>) {
        self.lock()
            .store(repo)
            .environments
            .insert(name.to_string(), wait_timer);
    }

    /// Adds a repository secret name. Seeds the repository.
    pub fn put_repo_secret(&self, repo: &RepoRef, name: &str) {
        self.lock()
            .store(repo)
            .repo_secrets
            .insert(name.to_string());
    }

    /// Adds a secret name to an environment. Seeds the repository.
    pub fn put_environment_secret(&self, repo: &RepoRef, environment: &str, name: &str) {
        self.lock()
            .store(repo)
            .environment_secrets
            .entry(environment.to_string())
            .or_default()
            .insert(name.to_string());
    }

    /// Adds an organization secret name the repository can use. Seeds the repository.
    pub fn put_organization_secret(&self, repo: &RepoRef, name: &str) {
        self.lock()
            .store(repo)
            .organization_secrets
            .insert(name.to_string());
    }

    /// Adds a pull request as it is, with its number. Seeds the repository.
    pub fn put_pr(&self, repo: &RepoRef, pr: PrInfo) {
        self.lock().store(repo).prs.push(pr);
    }

    /// Whether any seeded repository holds a file at any ref.
    pub fn has_files(&self) -> bool {
        self.lock()
            .stores
            .values()
            .any(|store| store.files.values().any(|files| !files.is_empty()))
    }

    /// From now on `workflow_disable` on the repository answers `NotFound` unless the workflow
    /// file `.github/workflows/<workflow>` is on its default branch in the store, as the
    /// provider does. Seeds the repository.
    pub fn require_workflow_file_to_disable(&self, repo: &RepoRef) {
        self.lock().store(repo).disable_needs_file = true;
    }

    /// The `(repository, workflow)` of every `workflow_disable` call that succeeded, in call
    /// order.
    pub fn disabled_workflows(&self) -> Vec<(String, String)> {
        self.lock().disabled.clone()
    }

    /// Forgets the recorded calls (see [`Self::calls`]); call counts, and so the numbering of
    /// [`Self::fail_nth`], go on.
    pub fn clear_calls(&self) {
        self.lock().calls.clear();
    }

    /// Records a call of an interface that shares this log (for example git writes next to the
    /// forge): the call is recorded and counted under `method`, and an injected failure for it
    /// (see [`Self::fail_nth`], [`Self::fail_always`]) is returned.
    pub fn note_call(&self, method: &'static str, args: Vec<String>) -> Result<(), ForgeError> {
        let mut inner = self.lock();
        Self::record(&mut inner, method, &CallOptions::default(), args);
        match Self::count_call(&mut inner, method) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Sets the state `workflow_view` answers for a workflow of a repository over git, where no
    /// store is seeded (so the repository stays served from git).
    pub fn set_git_workflow_state(&self, repo: &RepoRef, workflow: &str, state: WorkflowState) {
        self.lock()
            .git_workflow_states
            .insert((repo.to_string(), workflow.to_string()), state);
    }

    /// Sets the enabled state of a workflow (named as the calls name it). Seeds the repository.
    pub fn set_workflow_state(&self, repo: &RepoRef, workflow: &str, state: WorkflowState) {
        self.lock()
            .store(repo)
            .workflows
            .insert(workflow.to_string(), state);
    }

    /// Records an issue-host call and takes the next injected failure, if any.
    fn issue_call(
        &self,
        method: &'static str,
        opts: &CallOptions,
        args: Vec<String>,
    ) -> Result<std::sync::MutexGuard<'_, Inner>, ForgeError> {
        let mut inner = self.lock();
        Self::record(&mut inner, method, opts, args);
        if let Some(error) = Self::count_call(&mut inner, method) {
            return Err(error);
        }
        if let Some(error) = inner.issue_failures.pop_front() {
            return Err(error);
        }
        match inner
            .method_failures
            .get_mut(method)
            .and_then(VecDeque::pop_front)
        {
            Some(error) => Err(error),
            None => Ok(inner),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn record(inner: &mut Inner, method: &'static str, opts: &CallOptions, args: Vec<String>) {
        inner.calls.push(RecordedCall {
            call: ForgeCall {
                method,
                args,
                had_token: opts.token.is_some(),
            },
            options: opts.clone(),
        });
    }

    /// Counts one call of `method` and takes the failure scheduled for that call number, if any.
    fn count_call(inner: &mut Inner, method: &'static str) -> Option<ForgeError> {
        let count = inner.call_counts.entry(method).or_default();
        *count += 1;
        let number = *count;
        inner
            .nth_failures
            .remove(&(method, number))
            .or_else(|| inner.always_failures.get(method).cloned())
    }
}

/// Answers in order: an injected failure, the method's queue, the store (when `$store` gives
/// `Some`), the method's default, then `unscripted <method>`.
macro_rules! answer {
    ($self:ident, $opts:ident, $field:ident, $name:literal, $args:expr, $inner:ident => $store:expr) => {{
        let mut guard = $self.lock();
        Self::record(&mut guard, $name, $opts, $args);
        if let Some(error) = Self::count_call(&mut guard, $name) {
            return Err(error);
        }
        if let Some(queued) = guard.$field.take_queued() {
            return queued;
        }
        let $inner: &mut Inner = &mut guard;
        if let Some(stored) = $store {
            return stored;
        }
        guard.$field.fallback($name)
    }};
    ($self:ident, $opts:ident, $field:ident, $name:literal, $args:expr) => {{
        let mut inner = $self.lock();
        Self::record(&mut inner, $name, $opts, $args);
        if let Some(error) = Self::count_call(&mut inner, $name) {
            return Err(error);
        }
        inner.$field.next($name)
    }};
}

impl Inner {
    /// The store of `repo`, seeding it when it is not.
    fn store(&mut self, repo: &RepoRef) -> &mut RepoStore {
        let store = self
            .stores
            .entry(repo.to_string())
            .or_insert_with(RepoStore::new);
        store.prs_only = false;
        store
    }

    /// Like [`Self::stored`], for the pull request calls: over git, an unseeded repository gets a
    /// store that holds pull requests only.
    fn stored_prs<T>(
        &mut self,
        repo: &RepoRef,
        answer: impl FnOnce(&mut RepoStore) -> Result<T, ForgeError>,
    ) -> Option<Result<T, ForgeError>> {
        if self.git_base.is_none() {
            return self.stored(repo, answer);
        }
        let store = self.stores.entry(repo.to_string()).or_insert_with(|| {
            let mut store = RepoStore::new();
            store.prs_only = true;
            store
        });
        Some(answer(store))
    }

    fn pr_url_base(&self) -> String {
        self.pr_url_base
            .clone()
            .unwrap_or_else(|| "https://github.com".to_string())
    }

    /// `answer` over the git base, when there is one.
    fn over_git<T>(
        &self,
        answer: impl FnOnce(&Path) -> Result<T, ForgeError>,
    ) -> Option<Result<T, ForgeError>> {
        self.git_base.as_deref().map(answer)
    }

    /// Runs `answer` on the store of `repo` when it is seeded.
    fn stored<T>(
        &mut self,
        repo: &RepoRef,
        answer: impl FnOnce(&mut RepoStore) -> Result<T, ForgeError>,
    ) -> Option<Result<T, ForgeError>> {
        self.stores
            .get_mut(repo.as_str())
            .filter(|store| !store.prs_only)
            .map(answer)
    }
}

fn v<const N: usize>(items: [String; N]) -> Vec<String> {
    items.into()
}

impl Forge for FakeForge {
    fn pr_open(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        request: &PrRequest,
    ) -> Result<PrInfo, ForgeError> {
        answer!(
            self,
            opts,
            pr_open,
            "pr_open",
            v([
                repo.to_string(),
                request.head.clone(),
                request.base.clone(),
                request.title.clone()
            ]),
            inner => {
                let url_base = inner.pr_url_base();
                inner.stored_prs(repo, |store| {
                let number = store.prs.len() as u64 + 1;
                let info = PrInfo {
                    number,
                    url: format!("{url_base}/{repo}/pull/{number}"),
                    state: PrState::Open,
                    head_branch: request.head.clone(),
                    base_branch: request.base.clone(),
                    merge_commit: None,
                };
                store.prs.push(info.clone());
                Ok(info)
            })
            }
        )
    }

    fn pr_find(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        head_branch: &str,
    ) -> Result<Option<PrInfo>, ForgeError> {
        answer!(
            self,
            opts,
            pr_find,
            "pr_find",
            v([repo.to_string(), head_branch.into()]),
            inner => inner.stored_prs(repo, |store| {
                Ok(store
                    .prs
                    .iter()
                    .rev()
                    .find(|pr| pr.head_branch == head_branch)
                    .cloned())
            })
        )
    }

    fn pr_view(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        number: u64,
    ) -> Result<PrInfo, ForgeError> {
        answer!(
            self,
            opts,
            pr_view,
            "pr_view",
            v([repo.to_string(), number.to_string()]),
            inner => inner.stored(repo, |store| {
                store
                    .prs
                    .iter()
                    .find(|pr| pr.number == number)
                    .cloned()
                    .ok_or(ForgeError::NotFound)
            })
        )
    }

    fn workflow_dispatch(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
        git_ref: &str,
        inputs: &[(String, String)],
    ) -> Result<(), ForgeError> {
        let mut args = v([repo.to_string(), workflow.into(), git_ref.into()]);
        args.extend(inputs.iter().map(|(key, value)| format!("{key}={value}")));
        answer!(self, opts, workflow_dispatch, "workflow_dispatch", args)
    }

    fn pr_set_base(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        number: u64,
        new_base: &str,
    ) -> Result<(), ForgeError> {
        let mut inner = self.lock();
        Self::record(
            &mut inner,
            "pr_set_base",
            opts,
            v([repo.to_string(), number.to_string(), new_base.into()]),
        );
        inner.pr_bases.insert(number, new_base.to_string());
        Ok(())
    }

    fn workflow_enable(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
    ) -> Result<(), ForgeError> {
        answer!(
            self,
            opts,
            workflow_enable,
            "workflow_enable",
            v([repo.to_string(), workflow.into()]),
            inner => inner.stored(repo, |store| {
                store
                    .workflows
                    .insert(workflow.to_string(), WorkflowState::Enabled);
                Ok(())
            })
        )
    }

    fn workflow_disable(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
    ) -> Result<(), ForgeError> {
        let result = (|| {
            answer!(
                self,
                opts,
                workflow_disable,
                "workflow_disable",
                v([repo.to_string(), workflow.into()]),
                inner => inner
                    .over_git(|base| {
                        let path = format!(".github/workflows/{workflow}");
                        match crate::fake_git::has_file_on_default_branch(base, repo, &path)? {
                            true => Ok(()),
                            false => Err(ForgeError::NotFound),
                        }
                    })
                    .or_else(|| inner.stored(repo, |store| {
                        let on_default_branch = store
                            .files_at(&store.info.default_branch)
                            .any(|(path, _)| *path == format!(".github/workflows/{workflow}"));
                        if store.disable_needs_file && !on_default_branch {
                            return Err(ForgeError::NotFound);
                        }
                        store
                            .workflows
                            .insert(workflow.to_string(), WorkflowState::Disabled);
                        Ok(())
                    }))
            )
        })();
        if result.is_ok() {
            self.lock()
                .disabled
                .push((repo.to_string(), workflow.to_string()));
        }
        result
    }

    fn workflow_view(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
    ) -> Result<WorkflowInfo, ForgeError> {
        answer!(
            self,
            opts,
            workflow_view,
            "workflow_view",
            v([repo.to_string(), workflow.into()]),
            inner => inner.git_workflow_states
                .get(&(repo.to_string(), workflow.to_string()))
                .map(|state| Ok(WorkflowInfo {
                    id: u64::from_str_radix(&fake_sha(workflow)[..12], 16).unwrap_or_default(),
                    path: workflow.to_string(),
                    state: *state,
                }))
                .or_else(|| inner.stored(repo, |store| {
                Ok(WorkflowInfo {
                    id: u64::from_str_radix(&fake_sha(workflow)[..12], 16).unwrap_or_default(),
                    path: workflow.to_string(),
                    state: store
                        .workflows
                        .get(workflow)
                        .copied()
                        .unwrap_or(WorkflowState::Enabled),
                })
            }))
        )
    }

    fn runs_list(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
        limit: u32,
    ) -> Result<Vec<RunInfo>, ForgeError> {
        answer!(
            self,
            opts,
            runs_list,
            "runs_list",
            v([repo.to_string(), workflow.into(), limit.to_string()])
        )
    }

    fn run_view(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        run_id: u64,
    ) -> Result<RunInfo, ForgeError> {
        answer!(
            self,
            opts,
            run_view,
            "run_view",
            v([repo.to_string(), run_id.to_string()])
        )
    }

    fn run_cancel(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        run_id: u64,
    ) -> Result<(), ForgeError> {
        answer!(
            self,
            opts,
            run_cancel,
            "run_cancel",
            v([repo.to_string(), run_id.to_string()])
        )
    }

    fn run_jobs(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        run_id: u64,
    ) -> Result<Vec<JobInfo>, ForgeError> {
        let mut inner = self.lock();
        Self::record(
            &mut inner,
            "run_jobs",
            opts,
            v([repo.to_string(), run_id.to_string()]),
        );
        match inner.jobs_by_run.get(&run_id) {
            Some(answer) => answer.clone(),
            None => inner.run_jobs.next("run_jobs"),
        }
    }

    fn secret_names(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        scope: &SecretScope,
    ) -> Result<Vec<String>, ForgeError> {
        let scope_text = match scope {
            SecretScope::Repository => "repository".to_string(),
            SecretScope::Environment(name) => format!("environment:{name}"),
        };
        answer!(
            self,
            opts,
            secret_names,
            "secret_names",
            v([repo.to_string(), scope_text]),
            inner => inner.stored(repo, |store| {
                Ok(match scope {
                    SecretScope::Repository => store.repo_secrets.iter().cloned().collect(),
                    SecretScope::Environment(name) => store
                        .environment_secrets
                        .get(name)
                        .map(|names| names.iter().cloned().collect())
                        .unwrap_or_default(),
                })
            })
        )
    }

    fn environment_put(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        environment: &str,
        name: &str,
        _value: &str,
    ) -> Result<(), ForgeError> {
        answer!(
            self,
            opts,
            environment_put,
            "environment_put",
            v([
                repo.to_string(),
                environment.into(),
                name.into(),
                "<redacted>".into()
            ]),
            inner => inner.stored(repo, |store| {
                store
                    .environment_secrets
                    .entry(environment.to_string())
                    .or_default()
                    .insert(name.to_string());
                Ok(())
            })
        )
    }

    fn repo_view(&self, opts: &CallOptions, repo: &RepoRef) -> Result<RepoInfo, ForgeError> {
        answer!(
            self,
            opts,
            repo_view,
            "repo_view",
            v([repo.to_string()]),
            inner => inner
                .over_git(|base| crate::fake_git::repo_view(base, repo))
                .or_else(|| inner.stored(repo, |store| Ok(store.info.clone())))
        )
    }

    fn owner_is_user(&self, opts: &CallOptions, owner: &str) -> Result<bool, ForgeError> {
        answer!(
            self,
            opts,
            owner_is_user,
            "owner_is_user",
            v([owner.to_string()])
        )
    }

    fn file_view(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        path: &str,
        git_ref: &str,
    ) -> Result<FileContent, ForgeError> {
        answer!(
            self,
            opts,
            file_view,
            "file_view",
            v([repo.to_string(), path.into(), git_ref.into()]),
            inner => inner
                .over_git(|base| crate::fake_git::file_view(base, repo, path, git_ref))
                .or_else(|| inner.stored(repo, |store| {
                store
                    .files
                    .get(git_ref)
                    .and_then(|files| files.get(path))
                    .map(|text| FileContent {
                        text: text.clone(),
                        sha: fake_sha(text),
                    })
                    .ok_or(ForgeError::NotFound)
            }))
        )
    }

    fn environment_view(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        environment: &str,
    ) -> Result<EnvironmentInfo, ForgeError> {
        answer!(
            self,
            opts,
            environment_view,
            "environment_view",
            v([repo.to_string(), environment.into()]),
            inner => inner.stored(repo, |store| {
                Ok(match store.environments.get(environment) {
                    Some(wait_timer) => EnvironmentInfo {
                        exists: true,
                        wait_timer: *wait_timer,
                    },
                    None => EnvironmentInfo {
                        exists: false,
                        wait_timer: None,
                    },
                })
            })
        )
    }

    fn environment_secret_names(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        environment: &str,
    ) -> Result<Vec<String>, ForgeError> {
        answer!(
            self,
            opts,
            environment_secret_names,
            "environment_secret_names",
            v([repo.to_string(), environment.into()]),
            inner => inner.stored(repo, |store| {
                Ok(store
                    .environment_secrets
                    .get(environment)
                    .map(|names| names.iter().cloned().collect())
                    .unwrap_or_default())
            })
        )
    }

    fn repo_organization_secret_names(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
    ) -> Result<Vec<String>, ForgeError> {
        answer!(
            self,
            opts,
            organization_secret_names,
            "repo_organization_secret_names",
            v([repo.to_string()]),
            inner => inner.stored(repo, |store| {
                Ok(store.organization_secrets.iter().cloned().collect())
            })
        )
    }

    fn branch_required_checks(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        branch: &str,
    ) -> Result<Vec<String>, ForgeError> {
        answer!(
            self,
            opts,
            branch_required_checks,
            "branch_required_checks",
            v([repo.to_string(), branch.into()])
        )
    }

    fn branch_rules(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        branch: &str,
    ) -> Result<Vec<BranchRule>, ForgeError> {
        answer!(
            self,
            opts,
            branch_rules,
            "branch_rules",
            v([repo.to_string(), branch.into()])
        )
    }

    fn actions_permissions(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
    ) -> Result<ActionsPermissions, ForgeError> {
        answer!(
            self,
            opts,
            actions_permissions,
            "actions_permissions",
            v([repo.to_string()])
        )
    }

    fn selected_actions(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
    ) -> Result<SelectedActions, ForgeError> {
        answer!(
            self,
            opts,
            selected_actions,
            "selected_actions",
            v([repo.to_string()])
        )
    }

    fn caches_list(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        key_prefix: &str,
    ) -> Result<Vec<CacheEntry>, ForgeError> {
        let mut inner = self.lock();
        if let Some(error) = Self::count_call(&mut inner, "caches_list") {
            Self::record(
                &mut inner,
                "caches_list",
                opts,
                v([repo.to_string(), key_prefix.into(), "1".into()]),
            );
            return Err(error);
        }
        let page_size = inner.cache_page_size.unwrap_or(100);
        let matching: Vec<CacheEntry> = inner
            .caches
            .iter()
            .filter(|entry| entry.key.starts_with(key_prefix))
            .cloned()
            .collect();
        // Walk page by page, as a caller of the provider would; each page is one logged call. A
        // full last page is followed by an empty one, like the real loop.
        let mut out = Vec::new();
        let mut page = 1;
        loop {
            Self::record(
                &mut inner,
                "caches_list",
                opts,
                v([repo.to_string(), key_prefix.into(), page.to_string()]),
            );
            let start = (page - 1) * page_size;
            let slice = matching.get(start..).unwrap_or_default();
            let slice = &slice[..slice.len().min(page_size)];
            out.extend_from_slice(slice);
            if slice.len() < page_size {
                break;
            }
            page += 1;
        }
        Ok(out)
    }

    fn cache_delete(&self, opts: &CallOptions, repo: &RepoRef, id: u64) -> Result<(), ForgeError> {
        let mut inner = self.lock();
        Self::record(
            &mut inner,
            "cache_delete",
            opts,
            v([repo.to_string(), id.to_string()]),
        );
        if let Some(error) = Self::count_call(&mut inner, "cache_delete") {
            return Err(error);
        }
        let before = inner.caches.len();
        inner.caches.retain(|entry| entry.id != id);
        if inner.caches.len() == before {
            return Err(ForgeError::NotFound);
        }
        Ok(())
    }

    fn issue_list(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        label: Option<&str>,
        limit: u32,
    ) -> Result<Vec<IssueInfo>, ForgeError> {
        let args = v([
            repo.to_string(),
            label.unwrap_or_default().into(),
            limit.to_string(),
        ]);
        let inner = self.issue_call("issue_list", opts, args)?;
        let mut open: Vec<IssueInfo> = inner
            .hosts
            .get(repo.as_str())
            .map(|host| host.issues.clone())
            .unwrap_or_default()
            .into_iter()
            .filter(|issue| issue.state == IssueState::Open)
            .filter(|issue| label.is_none_or(|label| issue.labels.iter().any(|l| l == label)))
            .collect();
        open.reverse();
        open.truncate(limit as usize);
        Ok(open)
    }

    fn issue_open(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        request: &IssueRequest,
    ) -> Result<IssueInfo, ForgeError> {
        let mut inner = self.issue_call(
            "issue_open",
            opts,
            v([repo.to_string(), request.title.clone()]),
        )?;
        let host = inner.hosts.entry(repo.to_string()).or_default();
        // The failures carry `gh issue create`'s own text through the real classification.
        if let Some(label) = request
            .labels
            .iter()
            .find(|label| !host.labels.contains(*label))
        {
            return Err(crate::classify(
                Some(1),
                &format!("could not add label: '{label}' not found"),
            ));
        }
        if let Some(user) = request
            .assignees
            .iter()
            .find(|user| host.refused_assignees.contains(*user))
        {
            return Err(crate::classify(
                Some(1),
                &format!("could not assign user: '{user}' not found"),
            ));
        }
        let number = host.issues.len() as u64 + 1;
        let info = IssueInfo {
            number,
            url: format!("https://github.com/{repo}/issues/{number}"),
            title: request.title.clone(),
            body: request.body.clone(),
            state: IssueState::Open,
            labels: request.labels.clone(),
            assignees: request.assignees.clone(),
            created_at: format!("2026-01-01T00:00:{:02}Z", number % 60),
        };
        host.issues.push(info.clone());
        Ok(info)
    }

    fn issue_edit_body(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        number: u64,
        body: &str,
    ) -> Result<(), ForgeError> {
        let mut inner = self.issue_call(
            "issue_edit_body",
            opts,
            v([repo.to_string(), number.to_string(), "<body>".into()]),
        )?;
        let issue = find_issue(&mut inner, repo, number)?;
        issue.body = body.to_string();
        Ok(())
    }

    fn issue_comment(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        number: u64,
        body: &str,
    ) -> Result<(), ForgeError> {
        let mut inner = self.issue_call(
            "issue_comment",
            opts,
            v([repo.to_string(), number.to_string(), "<body>".into()]),
        )?;
        find_issue(&mut inner, repo, number)?;
        inner
            .hosts
            .entry(repo.to_string())
            .or_default()
            .comments
            .entry(number)
            .or_default()
            .push(body.to_string());
        Ok(())
    }

    fn issue_close(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        number: u64,
        comment: Option<&str>,
    ) -> Result<(), ForgeError> {
        let mut inner = self.issue_call(
            "issue_close",
            opts,
            v([repo.to_string(), number.to_string()]),
        )?;
        find_issue(&mut inner, repo, number)?.state = IssueState::Closed;
        if let Some(comment) = comment {
            inner
                .hosts
                .entry(repo.to_string())
                .or_default()
                .comments
                .entry(number)
                .or_default()
                .push(comment.to_string());
        }
        Ok(())
    }

    fn cache_usage(&self, opts: &CallOptions, repo: &RepoRef) -> Result<CacheUsage, ForgeError> {
        let mut inner = self.lock();
        Self::record(&mut inner, "cache_usage", opts, v([repo.to_string()]));
        if let Some(error) = Self::count_call(&mut inner, "cache_usage") {
            return Err(error);
        }
        Ok(CacheUsage {
            active_caches_count: inner.caches.len() as u64,
            active_caches_size_in_bytes: inner.caches.iter().map(|e| e.size_in_bytes).sum(),
        })
    }

    fn list_dir(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        path: &str,
    ) -> Result<Option<Vec<String>>, ForgeError> {
        answer!(
            self,
            opts,
            list_dir,
            "list_dir",
            v([repo.to_string(), path.into()]),
            inner => inner
                .over_git(|base| crate::fake_git::list_dir(base, repo, path))
                .or_else(|| inner.stored(repo, |store| Ok(store.list_dir(path))))
        )
    }

    fn tree(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        git_ref: &str,
    ) -> Result<Vec<TreeBlob>, ForgeError> {
        let mut inner = self.lock();
        Self::record(
            &mut inner,
            "tree",
            opts,
            v([repo.to_string(), git_ref.into()]),
        );
        if let Some(error) = Self::count_call(&mut inner, "tree") {
            return Err(error);
        }
        if inner.tree_truncated {
            return Err(truncated_tree_error(repo, git_ref));
        }
        if let Some(queued) = inner.tree.take_queued() {
            return queued;
        }
        let stored = inner.stored(repo, |store| {
            Ok(store
                .files_at(git_ref)
                .map(|(path, text)| TreeBlob {
                    path: path.clone(),
                    sha: fake_sha(text),
                })
                .collect())
        });
        match stored {
            Some(answer) => answer,
            None => inner.tree.fallback("tree"),
        }
    }

    fn label_ensure(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        label: &str,
    ) -> Result<(), ForgeError> {
        let mut inner = self.issue_call(
            "label_ensure",
            opts,
            v([repo.to_string(), label.to_string()]),
        )?;
        inner
            .hosts
            .entry(repo.to_string())
            .or_default()
            .labels
            .insert(label.to_string());
        Ok(())
    }

    /// Allowed unless a failure was injected for `write_probe`; a failure is sorted as the real
    /// probe sorts the host's answer.
    fn write_probe(&self, opts: &CallOptions, repo: &RepoRef) -> Result<WriteAccess, ForgeError> {
        match self.issue_call("write_probe", opts, v([repo.to_string()])) {
            Ok(_) => Ok(WriteAccess::Allowed),
            Err(error) => crate::gh::probe_answer(Err(error)).map(crate::gh::write_access),
        }
    }

    fn token_probe(&self, opts: &CallOptions, repo: &RepoRef) -> Result<TokenScope, ForgeError> {
        let inner = self.issue_call("token_probe", opts, v([repo.to_string()]))?;
        inner
            .token_scopes
            .get(repo.as_str())
            .cloned()
            .ok_or_else(|| ForgeError::Other("unscripted token_probe".into()))
    }
}

fn find_issue<'a>(
    inner: &'a mut Inner,
    repo: &RepoRef,
    number: u64,
) -> Result<&'a mut IssueInfo, ForgeError> {
    inner
        .hosts
        .get_mut(repo.as_str())
        .and_then(|host| host.issues.iter_mut().find(|issue| issue.number == number))
        .ok_or(ForgeError::NotFound)
}
