//! [`FakeForge`]: an in-memory [`Forge`] with scripted answers and a call log.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
};

use crate::{
    CallOptions, FileContent, Forge, ForgeError, JobInfo, PrInfo, PrRequest, RepoInfo, RepoRef,
    RunInfo, SecretScope, WorkflowInfo,
};

/// One recorded call. Tokens and secret values are never recorded: only `had_token` and the
/// text `<redacted>` in the value's place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForgeCall {
    pub method: &'static str,
    pub args: Vec<String>,
    pub had_token: bool,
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

#[derive(Default)]
struct Inner {
    calls: Vec<ForgeCall>,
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
);

impl FakeForge {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn calls(&self) -> Vec<ForgeCall> {
        self.lock().calls.clone()
    }

    /// Sets the answer of `run_jobs` for the run `run_id`, until it is set again; runs with no
    /// answer set are answered from the `run_jobs` script.
    pub fn set_run_jobs(&self, run_id: u64, answer: Result<Vec<JobInfo>, ForgeError>) {
        self.lock().jobs_by_run.insert(run_id, answer);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn record(inner: &mut Inner, method: &'static str, opts: &CallOptions, args: Vec<String>) {
        inner.calls.push(ForgeCall {
            method,
            args,
            had_token: opts.token.is_some(),
        });
    }
}

macro_rules! answer {
    ($self:ident, $opts:ident, $field:ident, $name:literal, $args:expr) => {{
        let mut inner = $self.lock();
        Self::record(&mut inner, $name, $opts, $args);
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
}
