//! [`FakeForge`]: an in-memory [`Forge`] with scripted answers and a call log.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Mutex},
};

use crate::{
    ActionsPermissions, BranchRule, CacheEntry, CacheUsage, CallOptions, EnvironmentInfo,
    FileContent, Forge, ForgeError, IssueInfo, IssueRequest, IssueState, JobInfo, PrInfo,
    PrRequest, RepoInfo, RepoRef, RunInfo, SecretScope, SelectedActions, TokenScope, TreeBlob,
    WorkflowInfo, truncated_tree_error,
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
    fn next(&mut self, method: &str) -> Result<T, ForgeError> {
        self.queue
            .pop_front()
            .or_else(|| self.default.clone())
            .unwrap_or_else(|| Err(ForgeError::Other(format!("unscripted {method}"))))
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
    tree: Script<Vec<TreeBlob>>,
    list_dir: Script<Option<Vec<String>>>,
    /// Whether `tree` answers as the provider does for a tree too large to list.
    tree_truncated: bool,
    /// Entries per page of `caches_list`; `None` means 100, like the provider.
    cache_page_size: Option<usize>,
    /// Failures by method and absolute call number (see `call_counts`); each is used once.
    nth_failures: BTreeMap<(&'static str, u64), ForgeError>,
}

/// Answers each method from its own queue, then from its default, then with
/// `ForgeError::Other("unscripted <method>")`. Share it as `Arc<FakeForge>`.
#[derive(Default)]
pub struct FakeForge {
    inner: Mutex<Inner>,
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
        inner.nth_failures.remove(&(method, number))
    }
}

macro_rules! answer {
    ($self:ident, $opts:ident, $field:ident, $name:literal, $args:expr) => {{
        let mut inner = $self.lock();
        Self::record(&mut inner, $name, $opts, $args);
        if let Some(error) = Self::count_call(&mut inner, $name) {
            return Err(error);
        }
        inner.$field.next($name)
    }};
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
            ])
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
            v([repo.to_string(), head_branch.into()])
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
            v([repo.to_string(), number.to_string()])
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
            v([repo.to_string(), workflow.into()])
        )
    }

    fn workflow_disable(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
    ) -> Result<(), ForgeError> {
        answer!(
            self,
            opts,
            workflow_disable,
            "workflow_disable",
            v([repo.to_string(), workflow.into()])
        )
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
            v([repo.to_string(), workflow.into()])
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
        let scope = match scope {
            SecretScope::Repository => "repository".to_string(),
            SecretScope::Environment(name) => format!("environment:{name}"),
        };
        answer!(
            self,
            opts,
            secret_names,
            "secret_names",
            v([repo.to_string(), scope])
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
            ])
        )
    }

    fn repo_view(&self, opts: &CallOptions, repo: &RepoRef) -> Result<RepoInfo, ForgeError> {
        answer!(self, opts, repo_view, "repo_view", v([repo.to_string()]))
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
            v([repo.to_string(), path.into(), git_ref.into()])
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
            v([repo.to_string(), environment.into()])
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
            v([repo.to_string(), environment.into()])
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
            v([repo.to_string()])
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
        let mut inner = self.lock();
        Self::record(
            &mut inner,
            "list_dir",
            opts,
            v([repo.to_string(), path.into()]),
        );
        if let Some(error) = Self::count_call(&mut inner, "list_dir") {
            return Err(error);
        }
        inner.list_dir.next("list_dir")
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
        inner.tree.next("tree")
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
