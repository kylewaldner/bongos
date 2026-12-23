//! [`GhForge`]: the [`Forge`] implementation that runs the `gh` command line tool.

use std::{
    ffi::OsString,
    io::{Read, Write},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use base64::Engine as _;
use serde::Deserialize;

use crate::{
    ActionsPermissions, BranchRule, CacheEntry, CacheUsage, CallOptions, EnvironmentInfo,
    FileContent, Forge, ForgeError, JobInfo, PrInfo, PrRequest, PrState, RepoInfo, RepoRef,
    RunInfo, SecretScope, SelectedActions, TreeBlob, WorkflowInfo, WorkflowState, classify,
    truncated_tree_error,
};

const PR_FIELDS: &str = "number,url,state,headRefName,baseRefName,mergeCommit";
const RUN_FIELDS: &str = "databaseId,status,conclusion,attempt,url,createdAt,displayTitle";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

fn s(value: &str) -> String {
    value.to_string()
}

fn strings<const N: usize>(items: [&str; N]) -> Vec<String> {
    items.iter().map(|item| s(item)).collect()
}

/// Percent-encodes the characters that would change the meaning of a URL path or query.
fn encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

pub fn pr_open_args(repo: &RepoRef, request: &PrRequest) -> Vec<String> {
    let mut args = strings(["pr", "create", "--repo"]);
    args.push(s(repo.as_str()));
    for (flag, value) in [
        ("--head", &request.head),
        ("--base", &request.base),
        ("--title", &request.title),
        ("--body", &request.body),
    ] {
        args.push(s(flag));
        args.push(value.clone());
    }
    if request.draft {
        args.push(s("--draft"));
    }
    args
}

pub fn pr_find_args(repo: &RepoRef, head_branch: &str) -> Vec<String> {
    let mut args = strings(["pr", "list", "--repo"]);
    args.push(s(repo.as_str()));
    args.extend(strings(["--head"]));
    args.push(s(head_branch));
    args.extend(strings([
        "--state", "all", "--limit", "1", "--json", PR_FIELDS,
    ]));
    args
}

pub fn pr_view_args(repo: &RepoRef, number: u64) -> Vec<String> {
    let mut args = strings(["pr", "view"]);
    args.push(number.to_string());
    args.push(s("--repo"));
    args.push(s(repo.as_str()));
    args.extend(strings(["--json", PR_FIELDS]));
    args
}

pub fn workflow_dispatch_args(
    repo: &RepoRef,
    workflow: &str,
    git_ref: &str,
    inputs: &[(String, String)],
) -> Vec<String> {
    let mut args = strings(["workflow", "run"]);
    args.push(s(workflow));
    args.extend(strings(["--repo"]));
    args.push(s(repo.as_str()));
    args.push(s("--ref"));
    args.push(s(git_ref));
    for (key, value) in inputs {
        args.push(s("-f"));
        args.push(format!("{key}={value}"));
    }
    args
}

fn workflow_toggle_args(verb: &str, repo: &RepoRef, workflow: &str) -> Vec<String> {
    vec![
        s("workflow"),
        s(verb),
        s(workflow),
        s("--repo"),
        s(repo.as_str()),
    ]
}

pub fn workflow_enable_args(repo: &RepoRef, workflow: &str) -> Vec<String> {
    workflow_toggle_args("enable", repo, workflow)
}

pub fn workflow_disable_args(repo: &RepoRef, workflow: &str) -> Vec<String> {
    workflow_toggle_args("disable", repo, workflow)
}

pub fn workflow_view_args(repo: &RepoRef, workflow: &str) -> Vec<String> {
    vec![
        s("api"),
        format!("repos/{repo}/actions/workflows/{}", encode(workflow)),
    ]
}

pub fn runs_list_args(repo: &RepoRef, workflow: &str, limit: u32) -> Vec<String> {
    let mut args = strings(["run", "list", "--repo"]);
    args.push(s(repo.as_str()));
    args.push(s("--workflow"));
    args.push(s(workflow));
    args.push(s("--limit"));
    args.push(limit.to_string());
    args.extend(strings(["--json", RUN_FIELDS]));
    args
}

pub fn run_view_args(repo: &RepoRef, run_id: u64) -> Vec<String> {
    vec![s("api"), format!("repos/{repo}/actions/runs/{run_id}")]
}

pub fn run_jobs_args(repo: &RepoRef, run_id: u64) -> Vec<String> {
    vec![
        s("run"),
        s("view"),
        run_id.to_string(),
        s("--repo"),
        s(repo.as_str()),
        s("--json"),
        s("jobs"),
    ]
}

pub fn run_cancel_args(repo: &RepoRef, run_id: u64) -> Vec<String> {
    vec![
        s("run"),
        s("cancel"),
        run_id.to_string(),
        s("--repo"),
        s(repo.as_str()),
    ]
}

pub fn secret_names_args(repo: &RepoRef, scope: &SecretScope) -> Vec<String> {
    let mut args = strings(["secret", "list", "--repo"]);
    args.push(s(repo.as_str()));
    if let SecretScope::Environment(environment) = scope {
        args.push(s("--env"));
        args.push(environment.clone());
    }
    args.extend(strings(["--json", "name"]));
    args
}

/// Creates the environment (a no-op when it exists).
pub fn environment_create_args(repo: &RepoRef, environment: &str) -> Vec<String> {
    vec![
        s("api"),
        s("-X"),
        s("PUT"),
        format!("repos/{repo}/environments/{}", encode(environment)),
    ]
}

/// Sets a secret in an environment. The value is not in the list: it goes through stdin.
pub fn secret_set_args(repo: &RepoRef, environment: &str, name: &str) -> Vec<String> {
    vec![
        s("secret"),
        s("set"),
        s(name),
        s("--repo"),
        s(repo.as_str()),
        s("--env"),
        s(environment),
    ]
}

pub fn repo_view_args(repo: &RepoRef) -> Vec<String> {
    vec![s("api"), format!("repos/{repo}")]
}

/// Reads an account: its `type` is `User` for a person and `Organization` otherwise.
pub fn owner_view_args(owner: &str) -> Vec<String> {
    vec![s("api"), format!("users/{}", encode(owner))]
}

pub fn file_view_args(repo: &RepoRef, path: &str, git_ref: &str) -> Vec<String> {
    vec![
        s("api"),
        format!(
            "repos/{repo}/contents/{}?ref={}",
            encode(path),
            encode(git_ref)
        ),
    ]
}

/// The whole tree at `git_ref` in one call (`recursive=1`).
pub fn tree_args(repo: &RepoRef, git_ref: &str) -> Vec<String> {
    vec![
        s("api"),
        format!("repos/{repo}/git/trees/{}?recursive=1", encode(git_ref)),
    ]
}

pub fn environment_view_args(repo: &RepoRef, environment: &str) -> Vec<String> {
    vec![
        s("api"),
        format!("repos/{repo}/environments/{}", encode(environment)),
    ]
}

pub fn environment_secret_names_args(repo: &RepoRef, environment: &str) -> Vec<String> {
    secret_names_args(repo, &SecretScope::Environment(s(environment)))
}

pub fn repo_organization_secret_names_args(repo: &RepoRef) -> Vec<String> {
    vec![
        s("api"),
        format!("repos/{repo}/actions/organization-secrets"),
    ]
}

pub fn branch_required_checks_args(repo: &RepoRef, branch: &str) -> Vec<String> {
    vec![
        s("api"),
        format!("repos/{repo}/branches/{}/protection", encode(branch)),
    ]
}

pub fn branch_rules_args(repo: &RepoRef, branch: &str) -> Vec<String> {
    vec![
        s("api"),
        format!("repos/{repo}/rules/branches/{}", encode(branch)),
    ]
}

pub fn actions_permissions_args(repo: &RepoRef) -> Vec<String> {
    vec![s("api"), format!("repos/{repo}/actions/permissions")]
}

pub fn selected_actions_args(repo: &RepoRef) -> Vec<String> {
    vec![
        s("api"),
        format!("repos/{repo}/actions/permissions/selected-actions"),
    ]
}

/// Entries per page of the cache list; a shorter page is the last one.
pub(crate) const CACHE_PAGE_SIZE: usize = 100;

/// One page of the cache list. `key` is the API's prefix filter.
pub fn caches_list_args(repo: &RepoRef, key_prefix: &str, page: u32) -> Vec<String> {
    let mut url = format!("repos/{repo}/actions/caches?per_page={CACHE_PAGE_SIZE}&page={page}");
    if !key_prefix.is_empty() {
        url.push_str("&key=");
        url.push_str(&encode(key_prefix));
    }
    vec![s("api"), url]
}

pub fn cache_delete_args(repo: &RepoRef, id: u64) -> Vec<String> {
    vec![
        s("api"),
        s("-X"),
        s("DELETE"),
        format!("repos/{repo}/actions/caches/{id}"),
    ]
}

pub fn cache_usage_args(repo: &RepoRef) -> Vec<String> {
    vec![s("api"), format!("repos/{repo}/actions/cache/usage")]
}

/// Runs `gh`. Each call gets a fresh child environment: the call's token (if any) is the only
/// token the child sees, and the process environment of this program is never modified.
#[derive(Clone, Debug)]
pub struct GhForge {
    program: OsString,
    prefix_args: Vec<OsString>,
    timeout: Duration,
}

impl Default for GhForge {
    fn default() -> Self {
        Self::new()
    }
}

impl GhForge {
    pub fn new() -> Self {
        Self::with_program("gh")
    }

    /// Uses another program in place of `gh`; for tests.
    pub fn with_program(program: impl Into<OsString>) -> Self {
        Self {
            program: program.into(),
            prefix_args: Vec::new(),
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// Arguments placed before every call's own arguments; for tests that run `/bin/sh script`.
    pub fn with_program_args(mut self, args: Vec<OsString>) -> Self {
        self.prefix_args = args;
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Runs one call and returns stdout. Failures are classified; the call's token is scrubbed
    /// from every error text.
    #[allow(
        clippy::disallowed_methods,
        reason = "GhForge runs on background threads and needs a killable child with a hard timeout"
    )]
    pub(crate) fn run(
        &self,
        opts: &CallOptions,
        args: &[String],
        stdin: Option<&str>,
    ) -> Result<String, ForgeError> {
        let mut command = Command::new(&self.program);
        command
            .args(&self.prefix_args)
            .args(args)
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env_remove("GH_ENTERPRISE_TOKEN")
            .env_remove("GITHUB_ENTERPRISE_TOKEN")
            .env("GH_PROMPT_DISABLED", "1")
            .env("NO_COLOR", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(token) = &opts.token {
            command.env("GH_TOKEN", token.expose());
        }
        let scrub = |text: &str| match &opts.token {
            Some(token) if !token.expose().is_empty() => text.replace(token.expose(), "<redacted>"),
            _ => text.to_string(),
        };

        let mut child = command
            .spawn()
            .map_err(|error| ForgeError::Other(scrub(&format!("cannot run gh: {error}"))))?;
        if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
            let text = text.to_string();
            thread::spawn(move || {
                let _ = pipe.write_all(text.as_bytes());
            });
        }
        let (out_tx, out_rx) = mpsc::channel();
        let (err_tx, err_rx) = mpsc::channel();
        if let Some(mut pipe) = child.stdout.take() {
            thread::spawn(move || {
                let mut bytes = Vec::new();
                let _ = pipe.read_to_end(&mut bytes);
                let _ = out_tx.send(bytes);
            });
        }
        if let Some(mut pipe) = child.stderr.take() {
            thread::spawn(move || {
                let mut bytes = Vec::new();
                let _ = pipe.read_to_end(&mut bytes);
                let _ = err_tx.send(bytes);
            });
        }

        let deadline = std::time::Instant::now() + self.timeout;
        let remaining = || deadline.saturating_duration_since(std::time::Instant::now());
        let stdout = out_rx.recv_timeout(remaining());
        let stderr = err_rx.recv_timeout(remaining());
        let (Ok(stdout), Ok(stderr)) = (stdout, stderr) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ForgeError::Offline);
        };
        let status = child
            .wait()
            .map_err(|error| ForgeError::Other(scrub(&error.to_string())))?;
        if status.success() {
            return Ok(String::from_utf8_lossy(&stdout).into_owned());
        }
        let stderr = scrub(&String::from_utf8_lossy(&stderr));
        Err(match classify(status.code(), &stderr) {
            ForgeError::Other(text) if text.is_empty() => {
                ForgeError::Other(format!("gh exited with {status}"))
            }
            error => error,
        })
    }

    fn json<T: for<'de> Deserialize<'de>>(
        &self,
        opts: &CallOptions,
        args: &[String],
    ) -> Result<T, ForgeError> {
        let out = self.run(opts, args, None)?;
        serde_json::from_str(&out)
            .map_err(|error| ForgeError::Other(format!("unexpected gh output: {error}")))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPr {
    number: u64,
    url: String,
    state: String,
    head_ref_name: String,
    #[serde(default)]
    base_ref_name: String,
    #[serde(default)]
    merge_commit: Option<RawCommit>,
}

#[derive(Deserialize)]
struct RawCommit {
    oid: String,
}

impl RawPr {
    fn into_info(self) -> PrInfo {
        let state = match self.state.to_uppercase().as_str() {
            "MERGED" => PrState::Merged,
            "CLOSED" => PrState::Closed,
            _ => PrState::Open,
        };
        PrInfo {
            number: self.number,
            url: self.url,
            state,
            head_branch: self.head_ref_name,
            base_branch: self.base_ref_name,
            merge_commit: self.merge_commit.map(|commit| commit.oid),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListedRun {
    database_id: u64,
    status: String,
    conclusion: Option<String>,
    attempt: Option<u32>,
    url: String,
    created_at: String,
    #[serde(default)]
    display_title: String,
}

#[derive(Deserialize)]
struct RawApiRun {
    id: u64,
    status: String,
    conclusion: Option<String>,
    run_attempt: Option<u32>,
    path: Option<String>,
    html_url: String,
    created_at: String,
    #[serde(default)]
    display_title: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawJob {
    name: String,
    status: String,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    url: String,
    #[serde(default)]
    started_at: Option<String>,
}

#[derive(Deserialize)]
struct RawJobs {
    #[serde(default)]
    jobs: Vec<RawJob>,
}

/// The start time a job that has not started shows: none, an empty text or the zero time.
fn started(text: Option<String>) -> Option<String> {
    text.filter(|text| !text.is_empty() && !text.starts_with("0001-01-01"))
}

/// The jobs of `gh run view <id> --json jobs`.
pub(crate) fn jobs_from_json(out: &str) -> Result<Vec<JobInfo>, ForgeError> {
    let raw: RawJobs = serde_json::from_str(out)
        .map_err(|error| ForgeError::Other(format!("unexpected gh output: {error}")))?;
    Ok(raw
        .jobs
        .into_iter()
        .map(|job| JobInfo {
            name: job.name,
            status: job.status,
            conclusion: job.conclusion.filter(|text| !text.is_empty()),
            url: job.url,
            started_at: started(job.started_at),
        })
        .collect())
}

#[derive(Deserialize)]
struct RawWorkflow {
    id: u64,
    path: String,
    state: String,
}

#[derive(Deserialize)]
struct RawRepo {
    default_branch: String,
    #[serde(default)]
    visibility: Option<String>,
    private: bool,
    #[serde(default)]
    allow_merge_commit: bool,
    #[serde(default)]
    allow_squash_merge: bool,
    #[serde(default)]
    allow_rebase_merge: bool,
}

#[derive(Deserialize)]
struct RawFile {
    /// Empty (with encoding `none`) for a file over 1 MB; the `sha` is still there.
    #[serde(default)]
    content: String,
    sha: String,
}

#[derive(Deserialize)]
struct RawTree {
    #[serde(default)]
    tree: Vec<RawTreeEntry>,
    #[serde(default)]
    truncated: bool,
}

#[derive(Deserialize)]
struct RawTreeEntry {
    path: String,
    #[serde(rename = "type")]
    kind: String,
    sha: String,
}

/// The blobs of `gh api repos/{repo}/git/trees/{ref}?recursive=1`; folders and submodules are
/// left out, and a truncated answer is an error.
pub(crate) fn tree_from_json(
    out: &str,
    repo: &RepoRef,
    git_ref: &str,
) -> Result<Vec<TreeBlob>, ForgeError> {
    let raw: RawTree = serde_json::from_str(out)
        .map_err(|error| ForgeError::Other(format!("unexpected gh output: {error}")))?;
    if raw.truncated {
        return Err(truncated_tree_error(repo, git_ref));
    }
    Ok(raw
        .tree
        .into_iter()
        .filter(|entry| entry.kind == "blob")
        .map(|entry| TreeBlob {
            path: entry.path,
            sha: entry.sha,
        })
        .collect())
}

#[derive(Deserialize)]
struct RawOwner {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct RawName {
    name: String,
}

#[derive(Deserialize)]
struct RawEnvironment {
    #[serde(default)]
    protection_rules: Vec<RawProtectionRule>,
}

#[derive(Deserialize)]
struct RawProtectionRule {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    wait_timer: Option<u32>,
}

#[derive(Deserialize)]
struct RawOrgSecrets {
    #[serde(default)]
    secrets: Vec<RawName>,
}

#[derive(Deserialize, Default)]
struct RawProtection {
    #[serde(default)]
    required_status_checks: Option<RawStatusChecks>,
}

#[derive(Deserialize, Default)]
struct RawStatusChecks {
    #[serde(default)]
    contexts: Vec<String>,
    #[serde(default)]
    checks: Vec<RawCheck>,
}

#[derive(Deserialize)]
struct RawCheck {
    context: String,
}

#[derive(Deserialize)]
struct RawRule {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    ruleset_id: Option<u64>,
}

#[derive(Deserialize)]
struct RawActionsPermissions {
    enabled: bool,
    #[serde(default)]
    allowed_actions: Option<String>,
}

#[derive(Deserialize)]
struct RawSelectedActions {
    #[serde(default)]
    github_owned_allowed: bool,
    #[serde(default)]
    verified_allowed: bool,
    #[serde(default)]
    patterns_allowed: Vec<String>,
}

#[derive(Deserialize)]
struct RawCaches {
    #[serde(default)]
    actions_caches: Vec<RawCache>,
}

#[derive(Deserialize)]
struct RawCache {
    id: u64,
    #[serde(rename = "ref", default)]
    git_ref: String,
    key: String,
    #[serde(default)]
    last_accessed_at: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    size_in_bytes: u64,
}

/// The pages of the cache list are bounded so a misbehaving answer cannot loop forever.
const MAX_CACHE_PAGES: u32 = 1000;

/// The number at the end of a pull request URL, as `gh pr create` prints it.
fn pr_number_from_output(output: &str) -> Option<u64> {
    output
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| line.contains("/pull/"))?
        .rsplit('/')
        .next()?
        .parse()
        .ok()
}

impl Forge for GhForge {
    fn pr_open(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        request: &PrRequest,
    ) -> Result<PrInfo, ForgeError> {
        let out = self.run(opts, &pr_open_args(repo, request), None)?;
        let number = pr_number_from_output(&out).ok_or_else(|| {
            ForgeError::Other("gh pr create did not print a pull request URL".into())
        })?;
        self.pr_view(opts, repo, number)
    }

    fn pr_find(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        head_branch: &str,
    ) -> Result<Option<PrInfo>, ForgeError> {
        let found: Vec<RawPr> = self.json(opts, &pr_find_args(repo, head_branch))?;
        Ok(found.into_iter().next().map(RawPr::into_info))
    }

    fn pr_view(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        number: u64,
    ) -> Result<PrInfo, ForgeError> {
        let raw: RawPr = self.json(opts, &pr_view_args(repo, number))?;
        Ok(raw.into_info())
    }

    fn workflow_dispatch(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
        git_ref: &str,
        inputs: &[(String, String)],
    ) -> Result<(), ForgeError> {
        self.run(
            opts,
            &workflow_dispatch_args(repo, workflow, git_ref, inputs),
            None,
        )
        .map(drop)
    }

    fn workflow_enable(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
    ) -> Result<(), ForgeError> {
        self.run(opts, &workflow_enable_args(repo, workflow), None)
            .map(drop)
    }

    fn workflow_disable(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
    ) -> Result<(), ForgeError> {
        self.run(opts, &workflow_disable_args(repo, workflow), None)
            .map(drop)
    }

    fn workflow_view(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
    ) -> Result<WorkflowInfo, ForgeError> {
        let raw: RawWorkflow = self.json(opts, &workflow_view_args(repo, workflow))?;
        Ok(WorkflowInfo {
            id: raw.id,
            path: raw.path,
            state: if raw.state == "active" {
                WorkflowState::Enabled
            } else {
                WorkflowState::Disabled
            },
        })
    }

    fn runs_list(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
        limit: u32,
    ) -> Result<Vec<RunInfo>, ForgeError> {
        let raw: Vec<RawListedRun> = self.json(opts, &runs_list_args(repo, workflow, limit))?;
        Ok(raw
            .into_iter()
            .map(|run| RunInfo {
                id: run.database_id,
                status: run.status,
                conclusion: run.conclusion.filter(|text| !text.is_empty()),
                attempt: run.attempt.unwrap_or(1),
                workflow: s(workflow),
                url: run.url,
                created_at: run.created_at,
                name: run.display_title,
            })
            .collect())
    }

    fn run_view(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        run_id: u64,
    ) -> Result<RunInfo, ForgeError> {
        let raw: RawApiRun = self.json(opts, &run_view_args(repo, run_id))?;
        Ok(RunInfo {
            id: raw.id,
            status: raw.status,
            conclusion: raw.conclusion,
            attempt: raw.run_attempt.unwrap_or(1),
            workflow: raw.path.unwrap_or_default(),
            url: raw.html_url,
            created_at: raw.created_at,
            name: raw.display_title.or(raw.name).unwrap_or_default(),
        })
    }

    fn run_cancel(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        run_id: u64,
    ) -> Result<(), ForgeError> {
        self.run(opts, &run_cancel_args(repo, run_id), None)
            .map(drop)
    }

    fn run_jobs(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        run_id: u64,
    ) -> Result<Vec<JobInfo>, ForgeError> {
        let out = self.run(opts, &run_jobs_args(repo, run_id), None)?;
        jobs_from_json(&out)
    }

    fn secret_names(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        scope: &SecretScope,
    ) -> Result<Vec<String>, ForgeError> {
        let raw: Vec<RawName> = self.json(opts, &secret_names_args(repo, scope))?;
        Ok(raw.into_iter().map(|item| item.name).collect())
    }

    fn environment_put(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        environment: &str,
        name: &str,
        value: &str,
    ) -> Result<(), ForgeError> {
        self.run(opts, &environment_create_args(repo, environment), None)?;
        self.run(opts, &secret_set_args(repo, environment, name), Some(value))
            .map(drop)
    }

    fn repo_view(&self, opts: &CallOptions, repo: &RepoRef) -> Result<RepoInfo, ForgeError> {
        let raw: RawRepo = self.json(opts, &repo_view_args(repo))?;
        let visibility = raw
            .visibility
            .unwrap_or_else(|| s(if raw.private { "private" } else { "public" }));
        Ok(RepoInfo {
            default_branch: raw.default_branch,
            visibility,
            private: raw.private,
            allow_merge_commit: raw.allow_merge_commit,
            allow_squash_merge: raw.allow_squash_merge,
            allow_rebase_merge: raw.allow_rebase_merge,
        })
    }

    fn owner_is_user(&self, opts: &CallOptions, owner: &str) -> Result<bool, ForgeError> {
        let raw: RawOwner = self.json(opts, &owner_view_args(owner))?;
        Ok(raw.kind == "User")
    }

    fn file_view(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        path: &str,
        git_ref: &str,
    ) -> Result<FileContent, ForgeError> {
        let raw: RawFile = self.json(opts, &file_view_args(repo, path, git_ref))?;
        let compact: String = raw.content.chars().filter(|c| !c.is_whitespace()).collect();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(compact)
            .map_err(|error| ForgeError::Other(format!("bad file content: {error}")))?;
        let text = String::from_utf8(bytes)
            .map_err(|_| ForgeError::Other("file is not valid UTF-8 text".into()))?;
        Ok(FileContent { text, sha: raw.sha })
    }

    fn environment_view(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        environment: &str,
    ) -> Result<EnvironmentInfo, ForgeError> {
        match self.json::<RawEnvironment>(opts, &environment_view_args(repo, environment)) {
            Ok(raw) => Ok(EnvironmentInfo {
                exists: true,
                wait_timer: raw
                    .protection_rules
                    .into_iter()
                    .find(|rule| rule.kind == "wait_timer")
                    .and_then(|rule| rule.wait_timer),
            }),
            Err(ForgeError::NotFound) => Ok(EnvironmentInfo {
                exists: false,
                wait_timer: None,
            }),
            Err(error) => Err(error),
        }
    }

    fn environment_secret_names(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        environment: &str,
    ) -> Result<Vec<String>, ForgeError> {
        let raw: Vec<RawName> =
            self.json(opts, &environment_secret_names_args(repo, environment))?;
        Ok(raw.into_iter().map(|item| item.name).collect())
    }

    fn repo_organization_secret_names(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
    ) -> Result<Vec<String>, ForgeError> {
        let raw: RawOrgSecrets = self.json(opts, &repo_organization_secret_names_args(repo))?;
        Ok(raw.secrets.into_iter().map(|item| item.name).collect())
    }

    fn branch_required_checks(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        branch: &str,
    ) -> Result<Vec<String>, ForgeError> {
        let raw: RawProtection = match self.json(opts, &branch_required_checks_args(repo, branch)) {
            Ok(raw) => raw,
            Err(ForgeError::NotFound) => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let checks = raw.required_status_checks.unwrap_or_default();
        let mut out: Vec<String> = Vec::new();
        for context in checks
            .contexts
            .into_iter()
            .chain(checks.checks.into_iter().map(|check| check.context))
        {
            if !out.contains(&context) {
                out.push(context);
            }
        }
        Ok(out)
    }

    fn branch_rules(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        branch: &str,
    ) -> Result<Vec<BranchRule>, ForgeError> {
        let raw: Vec<RawRule> = self.json(opts, &branch_rules_args(repo, branch))?;
        Ok(raw
            .into_iter()
            .map(|rule| BranchRule {
                kind: rule.kind,
                ruleset_id: rule.ruleset_id,
            })
            .collect())
    }

    fn actions_permissions(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
    ) -> Result<ActionsPermissions, ForgeError> {
        let raw: RawActionsPermissions = self.json(opts, &actions_permissions_args(repo))?;
        Ok(ActionsPermissions {
            enabled: raw.enabled,
            allowed_actions: raw.allowed_actions,
        })
    }

    fn selected_actions(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
    ) -> Result<SelectedActions, ForgeError> {
        let raw: RawSelectedActions = self.json(opts, &selected_actions_args(repo))?;
        Ok(SelectedActions {
            github_owned_allowed: raw.github_owned_allowed,
            verified_allowed: raw.verified_allowed,
            patterns_allowed: raw.patterns_allowed,
        })
    }

    fn caches_list(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        key_prefix: &str,
    ) -> Result<Vec<CacheEntry>, ForgeError> {
        let mut out = Vec::new();
        for page in 1..=MAX_CACHE_PAGES {
            let raw: RawCaches = self.json(opts, &caches_list_args(repo, key_prefix, page))?;
            let short = raw.actions_caches.len() < CACHE_PAGE_SIZE;
            out.extend(
                raw.actions_caches
                    .into_iter()
                    .filter(|cache| cache.key.starts_with(key_prefix))
                    .map(|cache| CacheEntry {
                        id: cache.id,
                        key: cache.key,
                        git_ref: cache.git_ref,
                        size_in_bytes: cache.size_in_bytes,
                        created_at: cache.created_at,
                        last_accessed_at: cache.last_accessed_at,
                    }),
            );
            if short {
                break;
            }
        }
        Ok(out)
    }

    fn cache_delete(&self, opts: &CallOptions, repo: &RepoRef, id: u64) -> Result<(), ForgeError> {
        self.run(opts, &cache_delete_args(repo, id), None).map(drop)
    }

    fn cache_usage(&self, opts: &CallOptions, repo: &RepoRef) -> Result<CacheUsage, ForgeError> {
        self.json(opts, &cache_usage_args(repo))
    }

    fn tree(
        &self,
        opts: &CallOptions,
        repo: &RepoRef,
        git_ref: &str,
    ) -> Result<Vec<TreeBlob>, ForgeError> {
        let out = self.run(opts, &tree_args(repo, git_ref), None)?;
        tree_from_json(&out, repo, git_ref)
    }
}
