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
    WorkflowState,
};
use bongos_hosted_model::generate::{
    DISPATCH_FILE, FileTarget, GenerateError, GenerateOptions, GeneratedFile, TIMER_FILE,
    WORKFLOWS_DIR, bodies_match, generate_checked, is_edited,
};
use bongos_hosted_model::plan::{HostedPlan, PlanError, SecretHome, WorkflowHost};
use bongos_hosted_model::requirements::TIMER_ENVIRONMENT;

use crate::github_words::AUTHORITY_REFUSAL;
use crate::offline::{self, Host, HostedRule, OfflineInput, Origin};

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
    /// The release pin cannot be downloaded from `release_source`; the text says why.
    UnaddressableReleasePin(String),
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
            Refusal::UnaddressableReleasePin(reason) => write!(f, "{reason}"),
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
    /// [`Writes::push_branch`] that also deletes `removals` (paths) in the same commit. The
    /// default refuses a non-empty `removals`.
    fn push_branch_removing(
        &self,
        repo: &RepoRef,
        base: &str,
        branch: &str,
        files: &[GeneratedFile],
        removals: &[String],
        message: &str,
    ) -> Result<(), String> {
        if removals.is_empty() {
            self.push_branch(repo, base, branch, files, message)
        } else {
            Err("this writer cannot delete files".to_string())
        }
    }
    /// [`Writes::land`] that also deletes `removals` (paths) in the same commit. The default
    /// refuses a non-empty `removals`.
    fn land_removing(
        &self,
        files: &[GeneratedFile],
        removals: &[String],
        message: &str,
    ) -> Result<(), String> {
        if removals.is_empty() {
            self.land(files, message)
        } else {
            Err("this writer cannot delete files".to_string())
        }
    }
}

impl SetUpInput {
    /// The values the offline rules read; set up always read `origin`.
    pub fn offline(&self) -> OfflineInput<'_> {
        OfflineInput {
            local_authority: self.local_authority,
            plan: &self.plan,
            options: &self.options,
            origin: Origin::Given(self.project_repository.as_ref()),
        }
    }
}

/// Checks the refusals and builds the list to confirm. Reads nothing and writes nothing.
pub fn propose(input: &SetUpInput) -> Result<Proposal, Refusal> {
    propose_with(offline::RULES, input)
}

/// [`propose`] refusing on the first refusal of `rules` (a test passes its own list).
pub fn propose_with(rules: &[HostedRule], input: &SetUpInput) -> Result<Proposal, Refusal> {
    if let Some(refusal) = offline::first_refusal(rules, &input.offline()) {
        return Err(refusal);
    }
    let plan = input.plan.clone().map_err(Refusal::Plan)?;
    let files = generate_checked(&plan, &input.options).map_err(Refusal::Generate)?;
    let via = match &plan.host {
        WorkflowHost::ProjectRepository => Via::Landing,
        WorkflowHost::Repository(_) => Via::PullRequest,
    };
    let Host::Known(host) = offline::host_of(&plan, input.offline().origin) else {
        return Err(Refusal::UnknownRepository(
            "the repository that holds the workflows".to_string(),
        ));
    };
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
pub(crate) enum Current {
    Same,
    Missing,
    Differs,
    /// The file is not as generated and its text was changed by hand.
    EditedByHand,
}

pub(crate) fn current(
    forge: &dyn Forge,
    call: &CallOptions,
    repo: &RepoRef,
    file: &GeneratedFile,
    git_ref: &str,
) -> Result<Current, ForgeError> {
    match forge.file_view(call, repo, &file.path, git_ref) {
        Ok(FileContent { text, .. }) if bodies_match(&text, &file.content) => Ok(Current::Same),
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

pub fn default_branch(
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

/// The default branch the plan declares for the workflow host, if it does.
pub fn declared_branch(plan: &HostedPlan) -> Option<&str> {
    match &plan.host {
        WorkflowHost::Repository(name) => plan
            .repositories
            .iter()
            .find(|repository| &repository.name == name)
            .and_then(|repository| repository.default_branch.as_deref()),
        WorkflowHost::ProjectRepository => None,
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
    let declared_branch = declared_branch(&proposal.plan);

    match default_branch(forge, call, &proposal.host, declared_branch) {
        Err(error) => report.failed("read the default branch of the host", error),
        Ok(base) => {
            let todo = pending(forge, call, &proposal.host, &base, &host_files, &mut report);
            match proposal.via {
                Via::Landing => land(&todo, &[], writes, "workflow files", &mut report),
                Via::PullRequest => {
                    let change = Change {
                        files: &todo,
                        removals: &[],
                        title: PR_TITLE,
                    };
                    pull_request(proposal, call, forge, writes, &base, &change, &mut report);
                }
            }
        }
    }

    if let Some(project) = proposal.project.as_ref().filter(|_| !wake_files.is_empty()) {
        match default_branch(forge, call, project, None) {
            Err(error) => report.failed("read the default branch of the project", error),
            Ok(base) => {
                let todo = pending(forge, call, project, &base, &wake_files, &mut report);
                land(&todo, &[], writes, "wake workflow", &mut report);
            }
        }
    }

    let existing_timer = match forge.environment_view(call, &proposal.host, TIMER_ENVIRONMENT) {
        Ok(info) if info.exists => info.wait_timer.filter(|minutes| *minutes > 0),
        _ => None,
    };
    if let Some(minutes) = existing_timer {
        report.push(
            "timer environment",
            Outcome::Done(format!(
                "{TIMER_ENVIRONMENT} exists with a wait timer of {minutes} minutes; left as is"
            )),
        );
    } else {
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
            Err(ForgeError::Forbidden) => report.failed(
                "timer environment",
                format!(
                    "forbidden; an admin of {} must create the environment {TIMER_ENVIRONMENT} \
                     with a wait timer of {} minutes (any value above 0 passes the \
                     requirements), then run set up again",
                    proposal.host, proposal.plan.timing.timer_minutes
                ),
            ),
            Err(error) => report.failed("timer environment", error),
        }
    }

    for file in [DISPATCH_FILE, TIMER_FILE] {
        let name = file.rsplit('/').next().unwrap_or(file);
        let disable = forge.workflow_disable(call, &proposal.host, name);
        // A disable that is refused or fails is no failed step when the workflow is disabled.
        let already_disabled = match &disable {
            Err(ForgeError::NotFound) if proposal.via == Via::PullRequest => false,
            Err(_) => matches!(
                forge.workflow_view(call, &proposal.host, name),
                Ok(info) if info.state != WorkflowState::Enabled
            ),
            Ok(()) => false,
        };
        if already_disabled {
            report.push(
                format!("disable {name}"),
                Outcome::Done("already disabled".into()),
            );
            continue;
        }
        match disable {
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

fn land(
    todo: &[GeneratedFile],
    removals: &[String],
    writes: &dyn Writes,
    what: &str,
    report: &mut Report,
) {
    let name = format!("land {what}");
    if todo.is_empty() && removals.is_empty() {
        report.push(
            name,
            Outcome::Unchanged("the files are as generated".into()),
        );
        return;
    }
    let message = if removals.is_empty() {
        format!("add the bongos {what}")
    } else {
        format!("update the bongos {what}")
    };
    match writes.land_removing(todo, removals, &message) {
        Ok(()) => report.push(name, Outcome::Done(change_text(todo, removals))),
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

fn change_text(files: &[GeneratedFile], removals: &[String]) -> String {
    let mut parts = vec![paths(files)];
    if !removals.is_empty() {
        parts.push(format!("deleted {}", removals.join(", ")));
    }
    parts.retain(|part| !part.is_empty());
    parts.join("; ")
}

/// What one pull request carries: files to write, paths to delete, and the title.
struct Change<'a> {
    files: &'a [GeneratedFile],
    removals: &'a [String],
    title: &'a str,
}

fn pull_request(
    proposal: &Proposal,
    call: &CallOptions,
    forge: &dyn Forge,
    writes: &dyn Writes,
    base: &str,
    change: &Change<'_>,
    report: &mut Report,
) {
    let host = &proposal.host;
    let todo = change.files;
    if todo.is_empty() && change.removals.is_empty() {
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
    for path in change.removals {
        match forge.file_view(call, host, path, BRANCH) {
            Err(ForgeError::NotFound) => {}
            Ok(_) => pushed = false,
            Err(error) => {
                report.failed(format!("read {path} on {BRANCH}"), error);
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
        match writes.push_branch_removing(host, base, BRANCH, todo, change.removals, change.title) {
            Ok(()) => report.push(
                format!("push {BRANCH}"),
                Outcome::Done(change_text(todo, change.removals)),
            ),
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
                title: change.title.to_string(),
                body: format!(
                    "The workflow files of the project's GitHub-hosted lanes:\n\n{}",
                    {
                        let mut lines: Vec<String> =
                            todo.iter().map(|f| format!("- {}", f.path)).collect();
                        lines.extend(change.removals.iter().map(|p| format!("- delete {p}")));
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

/// The title of the pull request that regenerates the workflows.
pub const REGENERATE_TITLE: &str = "Regenerate the bongos workflows";

/// What regenerating does with one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileChange {
    /// The repository holds exactly what the generator writes.
    Unchanged,
    /// The generator writes a file the repository does not have.
    Create,
    /// The file is an unedited stale generation: it is replaced.
    Replace,
    /// The file was edited by hand: it is shown as a diff and kept unless the person replaces it.
    KeepEdited,
    /// The generator no longer writes the file: it is offered for deletion, never deleted
    /// without the person's choice.
    OfferDelete,
}

/// One file of a regeneration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFile {
    pub path: String,
    pub target: FileTarget,
    pub change: FileChange,
    /// The text in the repository now (`None` when the file is missing).
    pub current: Option<String>,
    /// What the generator writes now (`None` when it no longer writes the file).
    pub generated: Option<GeneratedFile>,
}

impl PlannedFile {
    /// Whether the person has something to look at: a diff to show.
    pub fn shows_diff(&self) -> bool {
        self.change != FileChange::Unchanged
    }
}

/// What the person chose; anything not chosen is kept.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Choices {
    /// Edited files (paths) to replace with the generated text.
    pub replace_edited: BTreeSet<String>,
    /// Files the generator no longer writes (paths) to delete.
    pub delete: BTreeSet<String>,
}

/// Every file of a regeneration.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RegeneratePlan {
    pub files: Vec<PlannedFile>,
}

impl RegeneratePlan {
    /// Whether any file differs from what the generator writes.
    pub fn has_changes(&self) -> bool {
        self.files.iter().any(PlannedFile::shows_diff)
    }

    /// The files the person is asked about: edited ones and offered deletions.
    pub fn questions(&self) -> Vec<&PlannedFile> {
        self.files
            .iter()
            .filter(|file| {
                matches!(
                    file.change,
                    FileChange::KeepEdited | FileChange::OfferDelete
                )
            })
            .collect()
    }

    /// The files and deletions `choices` leave to write, for the repository of `target`.
    fn writes(&self, target: FileTarget, choices: &Choices) -> (Vec<GeneratedFile>, Vec<String>) {
        let mut files = Vec::new();
        let mut removals = Vec::new();
        for file in self.files.iter().filter(|file| file.target == target) {
            match (file.change, &file.generated) {
                (FileChange::Create | FileChange::Replace, Some(generated)) => {
                    files.push(generated.clone());
                }
                (FileChange::KeepEdited, Some(generated))
                    if choices.replace_edited.contains(&file.path) =>
                {
                    files.push(generated.clone());
                }
                (FileChange::OfferDelete, _) if choices.delete.contains(&file.path) => {
                    removals.push(file.path.clone());
                }
                _ => {}
            }
        }
        (files, removals)
    }
}

/// Whether `path` is a workflow file bongos wrote (and so may offer to delete).
fn is_bongos_workflow(path: &str) -> bool {
    path.strip_prefix(WORKFLOWS_DIR)
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(|name| name.starts_with("bongos-") && !name.contains('/'))
}

/// Reads each file of the proposal (and each of `existing` the generator no longer writes) from
/// the default branch of its repository and decides what regenerating does with it. `existing`
/// lists the bongos workflow files the repositories hold now. Writes nothing.
pub fn plan_regenerate(
    proposal: &Proposal,
    call: &CallOptions,
    forge: &dyn Forge,
    existing: &[(FileTarget, String)],
) -> Result<RegeneratePlan, String> {
    let project = proposal.project.as_ref().unwrap_or(&proposal.host);
    let repo_of = |target: FileTarget| match target {
        FileTarget::WorkflowHost => &proposal.host,
        FileTarget::ProjectRepository => project,
    };
    let declared_branch = declared_branch(&proposal.plan);
    let branch_of = |target: FileTarget| {
        let declared = (target == FileTarget::WorkflowHost)
            .then_some(declared_branch)
            .flatten();
        default_branch(forge, call, repo_of(target), declared)
            .map_err(|error| format!("reading the default branch of {}: {error}", repo_of(target)))
    };
    let read = |target: FileTarget, path: &str, branch: &str| match forge.file_view(
        call,
        repo_of(target),
        path,
        branch,
    ) {
        Ok(content) => Ok(Some(content.text)),
        Err(ForgeError::NotFound) => Ok(None),
        Err(error) => Err(format!("reading {path}: {error}")),
    };
    let mut plan = RegeneratePlan::default();
    for generated in &proposal.files {
        let branch = branch_of(generated.target)?;
        let current = read(generated.target, &generated.path, &branch)?;
        let change = match &current {
            None => FileChange::Create,
            Some(text) if bodies_match(text, &generated.content) => FileChange::Unchanged,
            Some(text) if is_edited(text) => FileChange::KeepEdited,
            Some(_) => FileChange::Replace,
        };
        plan.files.push(PlannedFile {
            path: generated.path.clone(),
            target: generated.target,
            change,
            current,
            generated: Some(generated.clone()),
        });
    }
    for (target, path) in existing {
        let written = proposal
            .files
            .iter()
            .any(|file| file.target == *target && &file.path == path);
        if written || !is_bongos_workflow(path) {
            continue;
        }
        let branch = branch_of(*target)?;
        if let Some(text) = read(*target, path, &branch)? {
            plan.files.push(PlannedFile {
                path: path.clone(),
                target: *target,
                change: FileChange::OfferDelete,
                current: Some(text),
                generated: None,
            });
        }
    }
    Ok(plan)
}

/// Writes what `plan` and `choices` say, as one pull request (a separate host) or one landing
/// (the project repository). Nothing to write opens nothing.
pub fn apply_regenerate(
    proposal: &Proposal,
    plan: &RegeneratePlan,
    choices: &Choices,
    call: &CallOptions,
    forge: &dyn Forge,
    writes: &dyn Writes,
) -> Report {
    let mut report = Report::default();
    let (host_files, host_removals) = plan.writes(FileTarget::WorkflowHost, choices);
    let (wake_files, wake_removals) = plan.writes(FileTarget::ProjectRepository, choices);
    if host_files.is_empty()
        && host_removals.is_empty()
        && wake_files.is_empty()
        && wake_removals.is_empty()
    {
        report.push(
            "regenerate",
            Outcome::Unchanged("nothing to write; no branch, no pull request, no landing".into()),
        );
        return report;
    }
    if !(host_files.is_empty() && host_removals.is_empty()) {
        match proposal.via {
            Via::Landing => land(
                &host_files,
                &host_removals,
                writes,
                "workflow files",
                &mut report,
            ),
            Via::PullRequest => {
                let declared = declared_branch(&proposal.plan);
                match default_branch(forge, call, &proposal.host, declared) {
                    Err(error) => report.failed("read the default branch of the host", error),
                    Ok(base) => {
                        let change = Change {
                            files: &host_files,
                            removals: &host_removals,
                            title: REGENERATE_TITLE,
                        };
                        pull_request(proposal, call, forge, writes, &base, &change, &mut report);
                    }
                }
            }
        }
    }
    if !(wake_files.is_empty() && wake_removals.is_empty()) {
        land(
            &wake_files,
            &wake_removals,
            writes,
            "wake workflow",
            &mut report,
        );
    }
    report
}
