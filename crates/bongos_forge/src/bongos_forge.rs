//! The one place that talks to the code-hosting provider.
//!
//! This crate is UI-free. [`Forge`] is the object-safe trait callers hold as `Arc<dyn Forge>`;
//! [`GhForge`] implements it by running the `gh` command line tool, and [`FakeForge`] implements
//! it in memory for tests. Every call carries its own [`CallOptions`], so a token given to one call
//! never reaches another. No method returns the value of a secret.

mod classify;
#[cfg(any(test, feature = "test-support"))]
mod fake;
#[cfg(any(test, feature = "test-support"))]
mod fake_git;
mod gh;
mod types;

pub use classify::{ForgeError, classify};
#[cfg(any(test, feature = "test-support"))]
pub use fake::{FakeForge, ForgeCall, RecordedCall};
pub use gh::{
    GhForge, actions_permissions_args, branch_required_checks_args, branch_rules_args,
    cache_delete_args, cache_usage_args, caches_list_args, environment_create_args,
    environment_secret_names_args, environment_view_args, file_view_args, issue_close_args,
    issue_comment_args, issue_edit_body_args, issue_list_args, issue_open_args, issue_view_args,
    label_ensure_args, list_dir_args, owner_view_args, pr_find_args, pr_open_args,
    pr_set_base_args, pr_view_args, probe_hooks_args, probe_issues_args, probe_ref_create_args,
    probe_ref_create_body, probe_scopes_args, probe_secrets_key_args,
    repo_organization_secret_names_args, repo_view_args, run_cancel_args, run_jobs_args,
    run_view_args, runs_list_args, secret_names_args, secret_set_args, selected_actions_args,
    tree_args, workflow_disable_args, workflow_dispatch_args, workflow_enable_args,
    workflow_view_args,
};
pub use types::*;

/// Everything the app asks of the provider. Methods block; call them from a background thread.
pub trait Forge: Send + Sync {
    /// Opens a pull request and returns it.
    fn pr_open(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        request: &PrRequest,
    ) -> Result<PrInfo, ForgeError>;
    /// Finds the newest pull request whose head is `head_branch`, in any state.
    fn pr_find(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        head_branch: &str,
    ) -> Result<Option<PrInfo>, ForgeError>;
    /// Reads one pull request by number.
    fn pr_view(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        number: u64,
    ) -> Result<PrInfo, ForgeError>;
    /// Changes the base branch of an open pull request.
    fn pr_set_base(
        &self,
        _opts: &CallOptions,
        _repo: &RepoRef,
        _number: u64,
        _new_base: &str,
    ) -> Result<(), ForgeError> {
        Err(ForgeError::Unsupported)
    }
    /// Starts a workflow run on `git_ref` with string inputs.
    fn workflow_dispatch(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
        git_ref: &str,
        inputs: &[(String, String)],
    ) -> Result<(), ForgeError>;
    fn workflow_enable(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
    ) -> Result<(), ForgeError>;
    fn workflow_disable(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
    ) -> Result<(), ForgeError>;
    fn workflow_view(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
    ) -> Result<WorkflowInfo, ForgeError>;
    /// Lists the newest runs of a workflow file, newest first.
    fn runs_list(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
        limit: u32,
    ) -> Result<Vec<RunInfo>, ForgeError>;
    fn run_view(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        run_id: u64,
    ) -> Result<RunInfo, ForgeError>;
    fn run_cancel(&self, opts: &CallOptions, repo: &RepoRef, run_id: u64)
    -> Result<(), ForgeError>;
    /// The jobs of one run, in the order the provider lists them.
    fn run_jobs(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        run_id: u64,
    ) -> Result<Vec<JobInfo>, ForgeError>;
    /// Names of the secrets in a scope. Values are never readable through this crate.
    fn secret_names(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        scope: &SecretScope,
    ) -> Result<Vec<String>, ForgeError>;
    /// Creates the environment if needed and stores the secret `name` in it. Write only.
    fn environment_put(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        environment: &str,
        name: &str,
        value: &str,
    ) -> Result<(), ForgeError>;
    fn repo_view(&self, opts: &CallOptions, repo: &RepoRef) -> Result<RepoInfo, ForgeError>;
    /// Whether `owner` is a personal account (`false` for an organization).
    fn owner_is_user(&self, opts: &CallOptions, owner: &str) -> Result<bool, ForgeError>;
    /// Reads a text file at `git_ref`.
    fn file_view(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        path: &str,
        git_ref: &str,
    ) -> Result<FileContent, ForgeError>;
    /// Reads an environment. A missing environment is `Ok` with `exists: false`.
    fn environment_view(
        &self,
        _opts: &CallOptions,
        _repo: &RepoRef,
        _environment: &str,
    ) -> Result<EnvironmentInfo, ForgeError> {
        Err(ForgeError::Unsupported)
    }
    /// Names of the secrets of one environment (names only).
    fn environment_secret_names(
        &self,
        _opts: &CallOptions,
        _repo: &RepoRef,
        _environment: &str,
    ) -> Result<Vec<String>, ForgeError> {
        Err(ForgeError::Unsupported)
    }
    /// Names of the organization secrets the repository can use.
    fn repo_organization_secret_names(
        &self,
        _opts: &CallOptions,
        _repo: &RepoRef,
    ) -> Result<Vec<String>, ForgeError> {
        Err(ForgeError::Unsupported)
    }
    /// The required status check contexts of a branch's protection, without duplicates. A branch
    /// with no protection (HTTP 404) has none.
    fn branch_required_checks(
        &self,
        _opts: &CallOptions,
        _repo: &RepoRef,
        _branch: &str,
    ) -> Result<Vec<String>, ForgeError> {
        Err(ForgeError::Unsupported)
    }
    /// The rules (from rulesets) that apply to a branch.
    fn branch_rules(
        &self,
        _opts: &CallOptions,
        _repo: &RepoRef,
        _branch: &str,
    ) -> Result<Vec<BranchRule>, ForgeError> {
        Err(ForgeError::Unsupported)
    }
    fn actions_permissions(
        &self,
        _opts: &CallOptions,
        _repo: &RepoRef,
    ) -> Result<ActionsPermissions, ForgeError> {
        Err(ForgeError::Unsupported)
    }
    fn selected_actions(
        &self,
        _opts: &CallOptions,
        _repo: &RepoRef,
    ) -> Result<SelectedActions, ForgeError> {
        Err(ForgeError::Unsupported)
    }
    /// Every Actions cache entry whose key starts with `key_prefix` (all of them when it is
    /// empty), across all pages.
    fn caches_list(
        &self,
        _opts: &CallOptions,
        _repo: &RepoRef,
        _key_prefix: &str,
    ) -> Result<Vec<CacheEntry>, ForgeError> {
        Err(ForgeError::Unsupported)
    }
    /// Deletes one Actions cache entry. An unknown id is `NotFound`.
    fn cache_delete(
        &self,
        _opts: &CallOptions,
        _repo: &RepoRef,
        _id: u64,
    ) -> Result<(), ForgeError> {
        Err(ForgeError::Unsupported)
    }
    /// The repository's Actions cache usage.
    fn cache_usage(&self, _opts: &CallOptions, _repo: &RepoRef) -> Result<CacheUsage, ForgeError> {
        Err(ForgeError::Unsupported)
    }
    /// Every file (blob) of the tree at `git_ref`, recursively, with its blob sha. A tree the
    /// provider truncates is a failure ([`truncated_tree_error`]), never a partial list.
    fn tree(
        &self,
        _opts: &CallOptions,
        _repo: &RepoRef,
        _git_ref: &str,
    ) -> Result<Vec<TreeBlob>, ForgeError> {
        Err(ForgeError::Unsupported)
    }
    /// The paths of the entries of the folder `path` of the repository (its root is `""`), in
    /// the order the provider lists them. An empty folder is `Some` of an empty list; a folder
    /// that does not exist in a repository that can be read is `None`. Being offline, rate
    /// limited, denied, or unable to read the repository is an error, never `None`.
    fn list_dir(
        &self,
        _opts: &CallOptions,
        _repo: &RepoRef,
        _path: &str,
    ) -> Result<Option<Vec<String>>, ForgeError> {
        Err(ForgeError::Unsupported)
    }
    /// The open issues of a repository, newest first, optionally only those with `label`.
    fn issue_list(
        &self,
        _opts: &CallOptions,
        _repo: &RepoRef,
        _label: Option<&str>,
        _limit: u32,
    ) -> Result<Vec<IssueInfo>, ForgeError> {
        Err(ForgeError::Unsupported)
    }
    fn issue_open(
        &self,
        _opts: &CallOptions,
        _repo: &RepoRef,
        _request: &IssueRequest,
    ) -> Result<IssueInfo, ForgeError> {
        Err(ForgeError::Unsupported)
    }
    fn issue_edit_body(
        &self,
        _opts: &CallOptions,
        _repo: &RepoRef,
        _number: u64,
        _body: &str,
    ) -> Result<(), ForgeError> {
        Err(ForgeError::Unsupported)
    }
    fn issue_comment(
        &self,
        _opts: &CallOptions,
        _repo: &RepoRef,
        _number: u64,
        _body: &str,
    ) -> Result<(), ForgeError> {
        Err(ForgeError::Unsupported)
    }
    /// Closes an issue, first adding `comment` when given.
    fn issue_close(
        &self,
        _opts: &CallOptions,
        _repo: &RepoRef,
        _number: u64,
        _comment: Option<&str>,
    ) -> Result<(), ForgeError> {
        Err(ForgeError::Unsupported)
    }
    /// Creates the label if it does not exist.
    fn label_ensure(
        &self,
        _opts: &CallOptions,
        _repo: &RepoRef,
        _label: &str,
    ) -> Result<(), ForgeError> {
        Err(ForgeError::Unsupported)
    }
    /// Finds what the call's token can do on one repository, with requests that change nothing.
    fn token_probe(&self, _opts: &CallOptions, _repo: &RepoRef) -> Result<TokenScope, ForgeError> {
        Err(ForgeError::Unsupported)
    }
    /// Finds whether the call's token can write the repository's contents, with a request that
    /// changes nothing (a ref created at a sha no repository has).
    fn write_probe(&self, _opts: &CallOptions, _repo: &RepoRef) -> Result<WriteAccess, ForgeError> {
        Err(ForgeError::Unsupported)
    }
}

#[cfg(test)]
mod tests;
