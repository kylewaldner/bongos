//! `github: set up`, the logic of it: what it refuses, the list it shows for confirmation, and
//! what it writes after the person confirms. UI-free and testable with `FakeForge`.
//!
//! Nothing is written before the confirmation: [`propose`] reads nothing and writes nothing, and
//! [`run`] calls [`apply`] only when the confirmation says yes. [`apply`] reads each file's
//! current text from the forge and writes only the files that differ, so a second run with
//! unchanged files makes no commit and opens no pull request. Every external call that fails is
//! reported with the name of its step, and the rest of set up goes on; a rerun continues from
//! what exists (a pushed branch is found by reading the files on it, a pull request by
//! `pr_find`). Set up never changes a switch and ends with the dispatcher and timer workflows
//! disabled; when they are only on the pull request's branch, the disable is reported as pending
//! and the rerun after the pull request merges does it. Secrets are listed by name; no value is read or written except the marker of the
//! timer environment.

use std::collections::BTreeSet;

use bongos_forge::{
    CallOptions, FileContent, Forge, ForgeError, PrInfo, PrRequest, PrState, RepoRef, SecretScope,
};
use bongos_hosted_model::generate::{
    DISPATCH_FILE, FileTarget, GenerateError, GenerateOptions, GeneratedFile, TIMER_FILE,
    generate_checked, is_edited,
};
use bongos_hosted_model::plan::{HostedPlan, PlanError, SecretHome, WorkflowHost};
use bongos_hosted_model::requirements::TIMER_ENVIRONMENT;

use crate::github_words::AUTHORITY_REFUSAL;
use crate::requirements::repo_ref_of_url;

/// The branch the host's files are pushed to.
pub const BRANCH: &str = "bongos/workflows";

/// The secret that makes the timer environment exist: `environment_put` creates the environment
/// when it stores a secret in it. The value carries nothing.
pub const TIMER_MARKER_SECRET: &str = "BONGOS_TIMER_ENVIRONMENT";

/// The title of the pull request.
pub const PR_TITLE: &str = "Add the bongos workflows";

/// Why set up does not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The project's shared writes are made in its own transaction.
    LocalAuthority,
    /// The project has a hosted kind and `release_source` is not set.
    MissingReleaseSource,
    /// The plan cannot be built (a missing required key, a code repository that shares the
    /// project token, ...).
    Plan(Vec<PlanError>),
    /// The plan cannot be written safely into a workflow file.
    Generate(GenerateError),
    /// The repository that holds the workflows (or the project repository, when another one holds
    /// them) is not known.
    UnknownRepository(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::LocalAuthority => write!(f, "{AUTHORITY_REFUSAL}"),
            Refusal::MissingReleaseSource => write!(
                f,
                "release_source is not set in definitions/github/github.toml; hosted jobs need \
                 it to download the headless binary"
            ),
            Refusal::Plan(errors) => {
                let reasons: Vec<String> = errors.iter().map(ToString::to_string).collect();
                write!(f, "the hosted plan is not valid: {}", reasons.join("; "))
            }
            Refusal::Generate(error) => write!(f, "the workflows cannot be generated: {error}"),
            Refusal::UnknownRepository(what) => write!(f, "{what} is not known to bongos"),
        }
    }
}

/// What set up reads.
pub struct SetUpInput {
    /// Whether the project's shared writes are made in its own transaction.
    pub local_authority: bool,
    /// The plan, or the problems that keep it from being built.
    pub plan: Result<HostedPlan, Vec<PlanError>>,
    /// Carries the commit of the definitions written in every header.
    pub options: GenerateOptions,
    /// The options of every forge call.
    pub call: CallOptions,
    /// The project repository, which the plan does not name.
    pub project_repository: Option<RepoRef>,
}

/// How the files reach the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    /// A branch and a pull request, on a declared repository.
    PullRequest,
    /// A commit pushed straight to the default branch of the project repository.
    Landing,
}

/// What the person is asked to confirm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    pub plan: HostedPlan,
    pub files: Vec<GeneratedFile>,
    pub host: RepoRef,
    pub project: Option<RepoRef>,
    pub via: Via,
}

impl Proposal {
    /// One line per file: its target repository and path.
    pub fn lines(&self) -> Vec<String> {
        self.files
            .iter()
            .map(|file| {
                let (repo, how) = match file.target {
                    FileTarget::WorkflowHost => (&self.host, self.via),
                    FileTarget::ProjectRepository => {
                        (self.project.as_ref().unwrap_or(&self.host), Via::Landing)
                    }
                };
                let how = match how {
                    Via::PullRequest => format!("pull request, branch {BRANCH}"),
                    Via::Landing => format!("pushed to the default branch of {repo}"),
                };
                format!("{repo}: {} ({how})", file.path)
            })
            .collect()
    }
}

/// The git writes, which the forge does not do. Both are idempotent for the same files.
pub trait Writes {
    /// Makes `branch` of `repo` (from `base`) hold `files`, in one commit; the branch may exist.
    fn push_branch(
        &self,
        repo: &RepoRef,
        base: &str,
        branch: &str,
        files: &[GeneratedFile],
        message: &str,
    ) -> Result<(), String>;
    /// Pushes `files` in one commit straight to the default branch of the project repository
    /// (not a definitions landing: those refuse hosted workflow files).
    fn land(&self, files: &[GeneratedFile], message: &str) -> Result<(), String>;
}

/// Checks the refusals and builds the list to confirm. Reads nothing and writes nothing.
pub fn propose(input: &SetUpInput) -> Result<Proposal, Refusal> {
    if input.local_authority {
        return Err(Refusal::LocalAuthority);
    }
    let plan = input.plan.clone().map_err(Refusal::Plan)?;
    if !plan.is_empty() && plan.release_source.is_none() {
        return Err(Refusal::MissingReleaseSource);
    }
    let files = generate_checked(&plan, &input.options).map_err(Refusal::Generate)?;
    let (host, via) = match &plan.host {
        WorkflowHost::ProjectRepository => (input.project_repository.clone(), Via::Landing),
        WorkflowHost::Repository(name) => (
            plan.repositories
                .iter()
                .find(|repository| &repository.name == name)
                .and_then(|repository| repo_ref_of_url(&repository.url)),
            Via::PullRequest,
        ),
    };
    let host = host.ok_or_else(|| {
        Refusal::UnknownRepository("the repository that holds the workflows".to_string())
    })?;
    if plan.host.is_separate() && input.project_repository.is_none() {
        return Err(Refusal::UnknownRepository(
            "the project repository".to_string(),
        ));
    }
    Ok(Proposal {
        plan,
        files,
        host,
        project: input.project_repository.clone(),
        via,
    })
}

/// The outcome of one step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Something was written or changed.
    Done(String),
    /// Nothing to do.
    Unchanged(String),
    /// The step cannot be done yet; a later run of set up does it.
    Pending(String),
    /// The step failed; the rest went on.
    Failed(String),
}

/// One step of set up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub name: String,
    pub outcome: Outcome,
}

/// What set up did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Report {
    pub steps: Vec<Step>,
    /// The pull request that holds the host's files, opened now or found.
    pub pull_request: Option<PrInfo>,
    /// The names of the secrets the plan needs that the forge does not list.
    pub missing_secrets: Vec<String>,
}

impl Report {
    fn push(&mut self, name: impl Into<String>, outcome: Outcome) {
        self.steps.push(Step {
            name: name.into(),
            outcome,
        });
    }

    fn failed(&mut self, name: impl Into<String>, error: impl ToString) {
        self.push(name, Outcome::Failed(error.to_string()));
    }

    /// Whether any step failed.
    pub fn has_failures(&self) -> bool {
        self.steps
            .iter()
            .any(|step| matches!(step.outcome, Outcome::Failed(_)))
    }

    /// The report as lines of text.
    pub fn lines(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .steps
            .iter()
            .map(|step| match &step.outcome {
                Outcome::Done(text) => format!("{}: {text}", step.name),
                Outcome::Unchanged(text) => format!("{}: unchanged, {text}", step.name),
                Outcome::Pending(text) => format!("{}: PENDING, {text}", step.name),
                Outcome::Failed(text) => format!("{}: FAILED, {text}", step.name),
            })
            .collect();
        if !self.missing_secrets.is_empty() {
            out.push(format!(
                "secrets to add (names only): {}",
                self.missing_secrets.join(", ")
            ));
        }
        out
    }
}

/// What a file looks like on the repository now.
enum Current {
    Same,
    Missing,
    Differs,
    /// The file is not as generated and its text was changed by hand.
    EditedByHand,
}

fn current(
    forge: &dyn Forge,
    call: &CallOptions,
    repo: &RepoRef,
    file: &GeneratedFile,
    git_ref: &str,
) -> Result<Current, ForgeError> {
    match forge.file_view(call, repo, &file.path, git_ref) {
        Ok(FileContent { text, .. }) if text == file.content => Ok(Current::Same),
        Ok(FileContent { text, .. }) if is_edited(&text) => Ok(Current::EditedByHand),
        Ok(_) => Ok(Current::Differs),
        Err(ForgeError::NotFound) => Ok(Current::Missing),
        Err(error) => Err(error),
    }
}

/// The files of `files` that differ from the repository at `git_ref`; a failed read is reported
/// and the file is left out.
fn pending(
    forge: &dyn Forge,
    call: &CallOptions,
    repo: &RepoRef,
    git_ref: &str,
    files: &[&GeneratedFile],
    report: &mut Report,
) -> Vec<GeneratedFile> {
    let mut out = Vec::new();
    for file in files {
        match current(forge, call, repo, file, git_ref) {
            Ok(Current::Same) => {}
            Ok(Current::Missing | Current::Differs) => out.push((*file).clone()),
            Ok(Current::EditedByHand) => report.failed(
                format!("read {}", file.path),
                "edited by hand; set up leaves it alone",
            ),
            Err(error) => report.failed(format!("read {}", file.path), error),
        }
    }
    out
}

fn default_branch(
    forge: &dyn Forge,
    call: &CallOptions,
    repo: &RepoRef,
    declared: Option<&str>,
) -> Result<String, ForgeError> {
    match declared {
        Some(branch) => Ok(branch.to_string()),
        None => forge.repo_view(call, repo).map(|info| info.default_branch),
    }
}

/// Writes what `proposal` says. Call it only after the person confirmed.
pub fn apply(
    proposal: &Proposal,
    call: &CallOptions,
    forge: &dyn Forge,
    writes: &dyn Writes,
) -> Report {
    let mut report = Report::default();
    let host_files: Vec<&GeneratedFile> = proposal
        .files
        .iter()
        .filter(|file| file.target == FileTarget::WorkflowHost)
        .collect();
    let wake_files: Vec<&GeneratedFile> = proposal
        .files
        .iter()
        .filter(|file| file.target == FileTarget::ProjectRepository)
        .collect();
    let declared_branch = match &proposal.plan.host {
        WorkflowHost::Repository(name) => proposal
            .plan
            .repositories
            .iter()
            .find(|repository| &repository.name == name)
            .and_then(|repository| repository.default_branch.as_deref()),
        WorkflowHost::ProjectRepository => None,
    };

    match default_branch(forge, call, &proposal.host, declared_branch) {
        Err(error) => report.failed("read the default branch of the host", error),
        Ok(base) => {
            let todo = pending(forge, call, &proposal.host, &base, &host_files, &mut report);
            match proposal.via {
                Via::Landing => land(&todo, writes, "workflow files", &mut report),
                Via::PullRequest => {
                    pull_request(proposal, call, forge, writes, &base, &todo, &mut report);
                }
            }
        }
    }

    if let Some(project) = proposal.project.as_ref().filter(|_| !wake_files.is_empty()) {
        match default_branch(forge, call, project, None) {
            Err(error) => report.failed("read the default branch of the project", error),
            Ok(base) => {
                let todo = pending(forge, call, project, &base, &wake_files, &mut report);
                land(&todo, writes, "wake workflow", &mut report);
            }
        }
    }

    match forge.environment_put(
        call,
        &proposal.host,
        TIMER_ENVIRONMENT,
        TIMER_MARKER_SECRET,
        "1",
    ) {
        Ok(()) => report.push(
            "timer environment",
            Outcome::Done(format!("{TIMER_ENVIRONMENT} exists")),
        ),
        Err(error) => report.failed("timer environment", error),
    }

    for file in [DISPATCH_FILE, TIMER_FILE] {
        let name = file.rsplit('/').next().unwrap_or(file);
        match forge.workflow_disable(call, &proposal.host, name) {
            Ok(()) => report.push(format!("disable {name}"), Outcome::Done("disabled".into())),
            Err(ForgeError::NotFound) if proposal.via == Via::PullRequest => report.push(
                format!("disable {name}"),
                Outcome::Pending(format!(
                    "{name} is not on the default branch of {} yet; run set up again after the \
                     pull request merges, which disables it",
                    proposal.host
                )),
            ),
            Err(error) => report.failed(format!("disable {name}"), error),
        }
    }

    secrets(proposal, call, forge, &mut report);
    report
}

fn land(todo: &[GeneratedFile], writes: &dyn Writes, what: &str, report: &mut Report) {
    let name = format!("land {what}");
    if todo.is_empty() {
        report.push(
            name,
            Outcome::Unchanged("the files are as generated".into()),
        );
        return;
    }
    match writes.land(todo, &format!("add the bongos {what}")) {
        Ok(()) => report.push(name, Outcome::Done(paths(todo))),
        Err(error) => report.failed(name, error),
    }
}

fn paths(files: &[GeneratedFile]) -> String {
    files
        .iter()
        .map(|file| file.path.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn pull_request(
    proposal: &Proposal,
    call: &CallOptions,
    forge: &dyn Forge,
    writes: &dyn Writes,
    base: &str,
    todo: &[GeneratedFile],
    report: &mut Report,
) {
    let host = &proposal.host;
    if todo.is_empty() {
        report.push(
            "host files",
            Outcome::Unchanged("the files are as generated; no branch, no pull request".into()),
        );
        return;
    }
    // A branch that already holds the files was pushed by an earlier run (or another window).
    let mut pushed = true;
    for file in todo {
        match current(forge, call, host, file, BRANCH) {
            Ok(Current::Same) => {}
            Ok(_) => pushed = false,
            Err(error) => {
                report.failed(format!("read {} on {BRANCH}", file.path), error);
                return;
            }
        }
    }
    if pushed {
        report.push(
            format!("push {BRANCH}"),
            Outcome::Unchanged("the branch already holds the files".into()),
        );
    } else {
        match writes.push_branch(host, base, BRANCH, todo, PR_TITLE) {
            Ok(()) => report.push(format!("push {BRANCH}"), Outcome::Done(paths(todo))),
            Err(error) => {
                report.failed(format!("push {BRANCH}"), error);
                return;
            }
        }
    }
    match forge.pr_find(call, host, BRANCH) {
        Err(error) => report.failed("find the pull request", error),
        Ok(Some(found)) if found.state == PrState::Open => {
            report.push(
                "pull request",
                Outcome::Unchanged(format!("pull request {} is open", found.url)),
            );
            report.pull_request = Some(found);
        }
        Ok(_) => {
            let request = PrRequest {
                title: PR_TITLE.to_string(),
                body: format!(
                    "The workflow files of the project's GitHub-hosted lanes:\n\n{}",
                    {
                        let lines: Vec<String> =
                            todo.iter().map(|f| format!("- {}", f.path)).collect();
                        lines.join("\n")
                    }
                ),
                head: BRANCH.to_string(),
                base: base.to_string(),
                draft: false,
            };
            match forge.pr_open(call, host, &request) {
                Ok(opened) => {
                    report.push(
                        "pull request",
                        Outcome::Done(format!("opened {}", opened.url)),
                    );
                    report.pull_request = Some(opened);
                }
                // Another window may have opened it between the find and the open: adopt it.
                Err(error) => match forge.pr_find(call, host, BRANCH) {
                    Ok(Some(found)) if found.state == PrState::Open => {
                        report.push(
                            "pull request",
                            Outcome::Unchanged(format!("pull request {} is open", found.url)),
                        );
                        report.pull_request = Some(found);
                    }
                    _ => report.failed("open the pull request", error),
                },
            }
        }
    }
}

fn secrets(proposal: &Proposal, call: &CallOptions, forge: &dyn Forge, report: &mut Report) {
    let mut missing = BTreeSet::new();
    let homes = [
        (SecretHome::Host, Some(&proposal.host)),
        (SecretHome::ProjectRepository, proposal.project.as_ref()),
    ];
    for (home, repo) in homes {
        let names: Vec<&str> = proposal
            .plan
            .secrets
            .iter()
            .filter(|secret| secret.home == home)
            .map(|secret| secret.name.as_str())
            .collect();
        if names.is_empty() {
            continue;
        }
        let Some(repo) = repo else { continue };
        match forge.secret_names(call, repo, &SecretScope::Repository) {
            Ok(listed) => {
                missing.extend(
                    names
                        .into_iter()
                        .filter(|name| !listed.iter().any(|l| l == name))
                        .map(str::to_string),
                );
            }
            Err(error) => report.failed(format!("list the secrets of {repo}"), error),
        }
    }
    report.missing_secrets = missing.into_iter().collect();
}

/// Refuses, or asks `confirm` with the list, or (after a yes) applies. `Ok(None)` is a no.
pub fn run(
    input: &SetUpInput,
    confirm: &dyn Fn(&Proposal) -> bool,
    forge: &dyn Forge,
    writes: &dyn Writes,
) -> Result<Option<Report>, Refusal> {
    let proposal = propose(input)?;
    if !confirm(&proposal) {
        return Ok(None);
    }
    Ok(Some(apply(&proposal, &input.call, forge, writes)))
}
