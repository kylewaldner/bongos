//! A forge that retries its reads after a transient error.
//!
//! [`RetryingForge`] wraps any [`Forge`]. A read that fails with a transient error (offline, rate
//! limited) is asked again, up to `attempts` times in all, with a pause between attempts and within
//! a budget of `timeout_seconds` for the pauses; the last error is returned when the attempts or
//! the budget run out. An answer of any other kind (forbidden, denied, not found, unsupported) is
//! final at once. A write is never repeated: it is passed through as it is.
//!
//! The pause and the clock are a [`Clock`], so a test uses a fake one that advances on `sleep`.

use std::time::{Duration, Instant};

use bongos_forge::{
    ActionsPermissions, BranchRule, CallOptions, EnvironmentInfo, FileContent, Forge, ForgeError,
    JobInfo, PrInfo, PrRequest, RepoInfo, RepoRef, RunInfo, SecretScope, SelectedActions, TreeBlob,
    WorkflowInfo,
};

/// The pause after the first failed attempt; the nth pause is n times this.
pub const BACKOFF: Duration = Duration::from_secs(1);

/// The time source of the retries.
pub trait Clock: Send + Sync {
    /// The time since some fixed start; it only grows.
    fn now(&self) -> Duration;
    /// Waits for `duration`.
    fn sleep(&self, duration: Duration);
}

/// The real clock: monotonic time and a blocking sleep.
pub struct SystemClock {
    start: Instant,
}

impl SystemClock {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// Whether asking again can give another answer.
pub fn is_transient(error: &ForgeError) -> bool {
    matches!(error, ForgeError::Offline | ForgeError::RateLimited { .. })
}

/// A [`Forge`] that retries the reads of the forge it wraps.
pub struct RetryingForge<'a> {
    inner: &'a dyn Forge,
    clock: &'a dyn Clock,
    attempts: u32,
    timeout: Duration,
}

impl<'a> RetryingForge<'a> {
    /// `attempts` is the number of tries of one call (at least one); `timeout_seconds` bounds the
    /// time spent in pauses (0 for no bound). `clock` is the source of time and pauses.
    pub fn new(
        inner: &'a dyn Forge,
        clock: &'a dyn Clock,
        attempts: u32,
        timeout_seconds: u32,
    ) -> Self {
        Self {
            inner,
            clock,
            attempts: attempts.max(1),
            timeout: Duration::from_secs(u64::from(timeout_seconds)),
        }
    }

    fn retry<T>(&self, call: impl Fn() -> Result<T, ForgeError>) -> Result<T, ForgeError> {
        let started = self.clock.now();
        let mut attempt = 1;
        loop {
            let error = match call() {
                Err(error) if is_transient(&error) && attempt < self.attempts => error,
                other => return other,
            };
            let pause = BACKOFF * attempt;
            let spent = self.clock.now().saturating_sub(started);
            if !self.timeout.is_zero() && spent + pause > self.timeout {
                return Err(error);
            }
            self.clock.sleep(pause);
            attempt += 1;
        }
    }
}

impl Forge for RetryingForge<'_> {
    fn pr_open(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        request: &PrRequest,
    ) -> Result<PrInfo, ForgeError> {
        self.inner.pr_open(opts, repo, request)
    }

    fn pr_find(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        head_branch: &str,
    ) -> Result<Option<PrInfo>, ForgeError> {
        self.retry(|| self.inner.pr_find(opts, repo, head_branch))
    }

    fn pr_view(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        number: u64,
    ) -> Result<PrInfo, ForgeError> {
        self.retry(|| self.inner.pr_view(opts, repo, number))
    }

    fn workflow_dispatch(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
        git_ref: &str,
        inputs: &[(String, String)],
    ) -> Result<(), ForgeError> {
        self.inner
            .workflow_dispatch(opts, repo, workflow, git_ref, inputs)
    }

    fn workflow_enable(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
    ) -> Result<(), ForgeError> {
        self.inner.workflow_enable(opts, repo, workflow)
    }

    fn workflow_disable(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
    ) -> Result<(), ForgeError> {
        self.inner.workflow_disable(opts, repo, workflow)
    }

    fn workflow_view(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
    ) -> Result<WorkflowInfo, ForgeError> {
        self.retry(|| self.inner.workflow_view(opts, repo, workflow))
    }

    fn runs_list(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
        limit: u32,
    ) -> Result<Vec<RunInfo>, ForgeError> {
        self.retry(|| self.inner.runs_list(opts, repo, workflow, limit))
    }

    fn run_view(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        run_id: u64,
    ) -> Result<RunInfo, ForgeError> {
        self.retry(|| self.inner.run_view(opts, repo, run_id))
    }

    fn run_cancel(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        run_id: u64,
    ) -> Result<(), ForgeError> {
        self.inner.run_cancel(opts, repo, run_id)
    }

    fn run_jobs(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        run_id: u64,
    ) -> Result<Vec<JobInfo>, ForgeError> {
        self.retry(|| self.inner.run_jobs(opts, repo, run_id))
    }

    fn secret_names(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        scope: &SecretScope,
    ) -> Result<Vec<String>, ForgeError> {
        self.retry(|| self.inner.secret_names(opts, repo, scope))
    }

    fn environment_put(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        environment: &str,
        name: &str,
        value: &str,
    ) -> Result<(), ForgeError> {
        self.inner
            .environment_put(opts, repo, environment, name, value)
    }

    fn repo_view(&self, opts: &CallOptions, repo: &RepoRef) -> Result<RepoInfo, ForgeError> {
        self.retry(|| self.inner.repo_view(opts, repo))
    }

    fn owner_is_user(&self, opts: &CallOptions, owner: &str) -> Result<bool, ForgeError> {
        self.retry(|| self.inner.owner_is_user(opts, owner))
    }

    fn file_view(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        path: &str,
        git_ref: &str,
    ) -> Result<FileContent, ForgeError> {
        self.retry(|| self.inner.file_view(opts, repo, path, git_ref))
    }

    fn list_dir(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        path: &str,
    ) -> Result<Option<Vec<String>>, ForgeError> {
        // Only a transient error is asked again; an answer, `None` included, is final.
        self.retry(|| self.inner.list_dir(opts, repo, path))
    }

    fn environment_view(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        environment: &str,
    ) -> Result<EnvironmentInfo, ForgeError> {
        self.retry(|| self.inner.environment_view(opts, repo, environment))
    }

    fn environment_secret_names(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        environment: &str,
    ) -> Result<Vec<String>, ForgeError> {
        self.retry(|| self.inner.environment_secret_names(opts, repo, environment))
    }

    fn repo_organization_secret_names(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
    ) -> Result<Vec<String>, ForgeError> {
        self.retry(|| self.inner.repo_organization_secret_names(opts, repo))
    }

    fn branch_required_checks(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        branch: &str,
    ) -> Result<Vec<String>, ForgeError> {
        self.retry(|| self.inner.branch_required_checks(opts, repo, branch))
    }

    fn branch_rules(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        branch: &str,
    ) -> Result<Vec<BranchRule>, ForgeError> {
        self.retry(|| self.inner.branch_rules(opts, repo, branch))
    }

    fn actions_permissions(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
    ) -> Result<ActionsPermissions, ForgeError> {
        self.retry(|| self.inner.actions_permissions(opts, repo))
    }

    fn selected_actions(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
    ) -> Result<SelectedActions, ForgeError> {
        self.retry(|| self.inner.selected_actions(opts, repo))
    }

    fn tree(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        git_ref: &str,
    ) -> Result<Vec<TreeBlob>, ForgeError> {
        self.retry(|| self.inner.tree(opts, repo, git_ref))
    }
}
