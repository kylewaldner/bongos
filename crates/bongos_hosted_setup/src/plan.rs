//! The headless plan of `github: set up` and `github: regenerate workflows`: the read mode
//! `hosted-setup set-up plan` and `hosted-setup regenerate plan`.
//!
//! A plan writes nothing: no file, no git write, no forge write. It reads the project through a
//! read-only handle and the repositories through the forge, and prints one JSON document: the
//! listing (the window's own, from `setup_listing`), the failing requirements, the steps still
//! pending, and the statement a person signs for the protected change.
//!
//! The read mode adds one key to the document, outside the statement: `verify`, the last verify
//! of the files the workflow host holds now, or `verify: none yet` ([`crate::verify`]).
//!
//! The headless regenerate asks no question: a file the generator no longer writes is kept (listed
//! as kept), and a file edited by hand is kept (listed as edited by hand).
//!
//! [`compute_plan`] is the whole computation, with no app in it; the read mode only gathers its
//! inputs. Applying a plan recomputes it with the same function and compares the statement (see
//! [`crate::apply`]).
//!
//! What the statement's digests cover:
//!
//! - Set up: `plan_digest` covers every file the generator writes, the unchanged and edited ones
//!   included, because set up's apply is handed the whole generated set and decides per file from
//!   what the repository holds; `before_digest` covers what the repositories hold now for each of
//!   those files. Together they fix exactly which files apply writes: the new and changed ones (an
//!   unchanged file is skipped, an edited one is left alone and reported). Each file is read once,
//!   and the listing and the before digest come from that one read, so the listing a person sees
//!   is the state the statement binds.
//! - Regenerate: `plan_digest` covers only the files it writes (created and stale ones), because
//!   no question is asked and nothing else is ever written; `before_digest` covers every file the
//!   plan looks at, the edited and no longer generated ones included, so editing any of them
//!   changes the statement.

use std::fmt::Write as _;

use bongos_approvals_model::{
    ProofMethod, ProofVerb, ProtectedChangeStatement, before_files_digest, content_digest,
    plan_files_digest,
};
use bongos_engine_host::{ReadExit, ReadModes};
use bongos_forge::{CallOptions, Forge, ForgeError, GhForge, RepoRef};
use bongos_git::gh::{Credentials, GhCommand, GhPolicy, REDACTED};
use bongos_hosted::dispatch::VERIFY_RECORD;
use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_hosted::requirements::PresenceOptions;
use bongos_hosted::requirements_api::{ApiLimits, checked_list};
use bongos_hosted::retry::{Clock, SystemClock};
use bongos_hosted::scrub::{Scrub, for_plan};
use bongos_hosted::set_up::{
    FileChange, Proposal, RegeneratePlan, SetUpInput, declared_branch, default_branch,
    plan_regenerate, propose,
};
use bongos_hosted::setup_listing::{existing_workflows, regenerate_listing};
use bongos_hosted::verify_wait::new_nonce;
use bongos_hosted_model::generate::{
    DISPATCH_FILE, FileTarget, GenerateOptions, TIMER_FILE, WORKFLOWS_DIR, bodies_match, is_edited,
};
use bongos_hosted_model::requirements::{Kind, Presence, Requirement, TIMER_ENVIRONMENT};
use bongos_hosted_model::setup::{FileChange as ListedChange, PlannedWrite, SetupListing, Target};
use bongos_hosted_model::tokens::{EnvVar, TokenSource};
use bongos_lanes::github_host::{PlanBuildError, actions_call, api_limits, in_transaction, load};
use bongos_lanes::read_modes::{location, read_only_repo};
use bongos_project_repo::ProjectRepo;
use bongos_project_repo_model::authority::RecordKey;
use bongos_redact::{Keys, Redactor, SecretValue, walk};
use gpui::{App, AppContext as _, Task};
use serde_json::{Value, json};

use crate::switch::read_verify_records;
use crate::verify::{host_files_now, last_verify_line};

/// The read mode's name.
pub const MODE: &str = "hosted-setup";

/// What the read mode says about its arguments.
pub const USAGE: &str = "hosted-setup <set-up|regenerate> <plan|apply> | hosted-setup set-up apply --no-wait | hosted-setup switch <plan|apply> <key> <on|off>";

/// Which change is planned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanVerb {
    SetUp,
    Regenerate,
}

impl PlanVerb {
    pub fn proof_verb(self) -> ProofVerb {
        match self {
            PlanVerb::SetUp => ProofVerb::SetUp,
            PlanVerb::Regenerate => ProofVerb::Regenerate,
        }
    }
}

/// Why a plan is not made. The text is already scrubbed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanRefusal {
    /// Set up refuses (local authority, an invalid plan, a missing repository, ...).
    SetUp(String),
    /// A repository could not be read.
    Read(String),
}

impl PlanRefusal {
    /// Whether the refusal is the hand-over one.
    pub fn is_local_authority(&self) -> bool {
        matches!(self, PlanRefusal::SetUp(text) if text == AUTHORITY_REFUSAL)
    }
}

impl std::fmt::Display for PlanRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlanRefusal::SetUp(text) | PlanRefusal::Read(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for PlanRefusal {}

/// The token variables scrubbed when no plan names the secrets (the plan cannot be built, or the
/// project could not be read).
pub(crate) fn fallback_secret_vars() -> Vec<EnvVar> {
    TokenSource::ambient().all_secret_vars()
}

/// The scrub of text printed before there is a plan to build one from: the values of the usual
/// token variables.
pub fn fallback_scrub(env: &dyn Fn(&str) -> Option<String>) -> Scrub {
    let secrets: Vec<String> = fallback_secret_vars()
        .iter()
        .filter_map(|var| env(var.as_str()))
        .filter(|value| !value.is_empty())
        .collect();
    Scrub::new(secrets, Vec::<String>::new(), None)
}

/// The scrub of what is printed about `input`: the plan's own when it can be built, otherwise
/// [`fallback_scrub`].
pub fn input_scrub(input: &SetUpInput, env: &dyn Fn(&str) -> Option<String>) -> Scrub {
    match &input.plan {
        Ok(plan) => for_plan(plan, input.project_repository.as_ref(), env),
        Err(_) => fallback_scrub(env),
    }
}

/// Lists the bongos workflow files (paths) a repository holds now.
pub type ListWorkflows<'a> = &'a dyn Fn(&RepoRef) -> Result<Vec<String>, String>;

/// What a plan reads.
pub struct PlanRequest<'a> {
    pub verb: PlanVerb,
    /// The project the statement is for.
    pub project_id: &'a str,
    /// The nonce of the statement; the signer's apply recomputes the plan with the signed one.
    pub nonce: &'a str,
    pub method: ProofMethod,
    pub input: &'a SetUpInput,
    pub forge: &'a dyn Forge,
    pub clock: &'a dyn Clock,
    pub limits: ApiLimits,
    /// Used by a regeneration only.
    pub list_workflows: ListWorkflows<'a>,
    /// The environment, for the scrub (the values of the secrets the plan names).
    pub env: &'a dyn Fn(&str) -> Option<String>,
}

/// A plan: what the person is shown and the statement they sign.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanOutput {
    /// The document the read mode prints, scrubbed.
    pub document: Value,
    pub statement: ProtectedChangeStatement,
    pub listing: SetupListing,
    /// The requirements that are missing or could not be told.
    pub failing: Vec<Requirement>,
    /// The writes and calls still to do.
    pub pending: Vec<String>,
    /// The proposal the statement is about; apply writes exactly it.
    pub proposal: Proposal,
    /// For a regeneration, the plan the statement is about.
    pub regenerate: Option<RegeneratePlan>,
    /// The scrub of everything printed about this plan.
    pub scrub: Scrub,
}

impl PlanOutput {
    /// The document as text.
    pub fn render(&self) -> String {
        serde_json::to_string_pretty(&self.document).unwrap_or_else(|_| "{}".to_string())
    }
}

fn target_word(target: FileTarget) -> &'static str {
    match target {
        FileTarget::WorkflowHost => "workflow-host",
        FileTarget::ProjectRepository => "project-repository",
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

fn is_failing(requirement: &Requirement) -> bool {
    requirement.kind != Kind::Hosted
        && matches!(
            requirement.presence,
            Presence::Missing | Presence::Unknown { .. }
        )
}

pub(crate) fn scrub_value(scrub: &Scrub, value: &mut Value) {
    walk::json_strings(value, Keys::Keep, &|text| scrub.text(text));
}

/// The statement as the plan document shows it, with the bytes the person signs.
pub(crate) fn statement_json(statement: &ProtectedChangeStatement) -> Value {
    let signing_bytes = statement.signing_bytes();
    json!({
        "project_id": statement.project_id,
        "verb": statement.verb.as_word(),
        "definitions_commit": statement.definitions_commit,
        "plan_digest": statement.plan_digest,
        "before_digest": statement.before_digest,
        "nonce": statement.nonce,
        "method": statement.method.as_word(),
        "signing_bytes_hex": hex(&signing_bytes),
        "digest": content_digest(&signing_bytes),
    })
}

fn change_json(change: &ListedChange) -> Value {
    match change {
        ListedChange::ReadFailed(error) => json!({ "change": change.as_word(), "error": error }),
        other => json!({ "change": other.as_word() }),
    }
}

fn listing_json(listing: &SetupListing) -> Value {
    let writes: Vec<Value> = listing
        .writes
        .iter()
        .map(|write| {
            let mut item = change_json(&write.change);
            item["target"] = json!(write.target.as_word());
            item["path"] = json!(write.path);
            item
        })
        .collect();
    json!({
        "lines": listing.lines(),
        "nothing_to_change": listing.nothing_to_change(),
        "writes": writes,
    })
}

/// The files the plan writes, as `(target, path, content digest)`, and what the repositories hold
/// now for each file the plan looks at, as `(key, current text)`.
pub(crate) struct Digests {
    written: Vec<(String, String, String)>,
    before: Vec<(String, Option<String>)>,
}

fn key_of(target: FileTarget, path: &str) -> String {
    format!("{}:{path}", target_word(target))
}

fn listed_target(target: FileTarget) -> Target {
    match target {
        FileTarget::WorkflowHost => Target::WorkflowHost,
        FileTarget::ProjectRepository => Target::ProjectRepository,
    }
}

/// Reads each file of a set up once, on the default branch of its repository, and makes both the
/// listing (with the comparison set up's apply makes: as generated, missing, edited by hand or
/// changed) and the digests from that one read. A failed read refuses the plan: a statement
/// cannot bind a state that is not known.
pub(crate) fn set_up_reads(
    proposal: &Proposal,
    input: &SetUpInput,
    forge: &dyn Forge,
) -> Result<(SetupListing, Digests), String> {
    let call = &input.call;
    let project = proposal.project.as_ref().unwrap_or(&proposal.host);
    let repo_of = |target: FileTarget| match target {
        FileTarget::WorkflowHost => (&proposal.host, declared_branch(&proposal.plan)),
        FileTarget::ProjectRepository => (project, None),
    };
    let mut branches: Vec<(FileTarget, String)> = Vec::new();
    let mut listing = SetupListing::default();
    let mut digests = Digests {
        written: Vec::new(),
        before: Vec::new(),
    };
    for file in &proposal.files {
        let (repo, declared) = repo_of(file.target);
        let branch = match branches.iter().find(|(target, _)| *target == file.target) {
            Some((_, branch)) => branch.clone(),
            None => {
                let branch = default_branch(forge, call, repo, declared)
                    .map_err(|error| format!("reading the default branch of {repo}: {error}"))?;
                branches.push((file.target, branch.clone()));
                branch
            }
        };
        let current = match forge.file_view(call, repo, &file.path, &branch) {
            Ok(content) => Some(content.text),
            Err(ForgeError::NotFound) => None,
            Err(error) => return Err(format!("reading {} of {repo}: {error}", file.path)),
        };
        let change = match &current {
            None => ListedChange::New,
            Some(text) if bodies_match(text, &file.content) => ListedChange::Unchanged,
            Some(text) if is_edited(text) => ListedChange::EditedByHand,
            Some(_) => ListedChange::Changed,
        };
        listing.writes.push(PlannedWrite {
            target: listed_target(file.target),
            path: file.path.clone(),
            change,
        });
        digests.written.push((
            target_word(file.target).to_string(),
            file.path.clone(),
            content_digest(file.content.as_bytes()),
        ));
        digests
            .before
            .push((key_of(file.target, &file.path), current));
    }
    Ok((listing, digests))
}

/// The requirements of `proposal` that are missing or could not be told, read now.
pub fn failing_requirements(
    proposal: &Proposal,
    input: &SetUpInput,
    forge: &dyn Forge,
    limits: ApiLimits,
    clock: &dyn Clock,
) -> Vec<Requirement> {
    checked_list(
        &proposal.plan,
        forge,
        &PresenceOptions {
            call: input.call.clone(),
            project_repository: input.project_repository.clone(),
            user_owners: Default::default(),
        },
        limits,
        clock,
    )
    .into_iter()
    .filter(is_failing)
    .collect()
}

fn regenerate_digests(plan: &RegeneratePlan) -> Digests {
    let mut digests = Digests {
        written: Vec::new(),
        before: Vec::new(),
    };
    for file in &plan.files {
        digests
            .before
            .push((key_of(file.target, &file.path), file.current.clone()));
        if let (FileChange::Create | FileChange::Replace, Some(generated)) =
            (file.change, &file.generated)
        {
            digests.written.push((
                target_word(file.target).to_string(),
                file.path.clone(),
                content_digest(generated.content.as_bytes()),
            ));
        }
    }
    digests
}

/// The files the statement's `plan_digest` is of, as a pairing request carries them: target,
/// path, content digest, and whether the file is new (shown only; an unchanged or edited file a
/// set up still hands to its apply reads as changed).
fn plan_files_json(
    digests: &Digests,
    listing: &SetupListing,
    regenerate: Option<&RegeneratePlan>,
) -> Value {
    let changes: Vec<bool> = match regenerate {
        None => listing
            .writes
            .iter()
            .map(|write| matches!(write.change, ListedChange::New))
            .collect(),
        Some(plan) => plan
            .files
            .iter()
            .filter_map(|file| match (file.change, &file.generated) {
                (FileChange::Create, Some(_)) => Some(true),
                (FileChange::Replace, Some(_)) => Some(false),
                _ => None,
            })
            .collect(),
    };
    Value::Array(
        digests
            .written
            .iter()
            .zip(changes)
            .map(|((target, path, digest), new)| {
                json!({
                    "target": target,
                    "path": path,
                    "content_digest": digest,
                    "change": if new { "new" } else { "changed" },
                })
            })
            .collect(),
    )
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Makes the plan. Writes nothing.
pub fn compute_plan(request: &PlanRequest<'_>) -> Result<PlanOutput, PlanRefusal> {
    let input = request.input;
    let proposal = propose(input).map_err(|refusal| {
        PlanRefusal::SetUp(input_scrub(input, request.env).text(&refusal.to_string()))
    })?;
    let scrub = for_plan(&proposal.plan, proposal.project.as_ref(), |name| {
        (request.env)(name)
    });
    let refuse_read = |text: String| PlanRefusal::Read(scrub.text(&text));

    let (listing, digests, pending, regenerate) = match request.verb {
        PlanVerb::SetUp => {
            let (listing, digests) =
                set_up_reads(&proposal, input, request.forge).map_err(&refuse_read)?;
            let mut pending: Vec<String> = proposal
                .files
                .iter()
                .zip(&listing.writes)
                .filter(|(_, listed)| {
                    matches!(listed.change, ListedChange::New | ListedChange::Changed)
                })
                .map(|(file, _)| format!("write {} ({})", file.path, target_word(file.target)))
                .collect();
            pending.push(format!("create the environment {TIMER_ENVIRONMENT}"));
            for file in [DISPATCH_FILE, TIMER_FILE] {
                pending.push(format!("disable {}", file_name(file)));
            }
            (listing, digests, pending, None)
        }
        PlanVerb::Regenerate => {
            let mut existing: Vec<(FileTarget, String)> = Vec::new();
            for path in (request.list_workflows)(&proposal.host).map_err(&refuse_read)? {
                existing.push((FileTarget::WorkflowHost, path));
            }
            if let Some(project) = proposal.project.as_ref().filter(|p| **p != proposal.host) {
                for path in (request.list_workflows)(project).map_err(&refuse_read)? {
                    existing.push((FileTarget::ProjectRepository, path));
                }
            }
            let plan = plan_regenerate(&proposal, &input.call, request.forge, &existing)
                .map_err(&refuse_read)?;
            // No question is asked: `Choices::default()` replaces no edited file and deletes
            // none, so only a created or stale file is written.
            let pending = plan
                .files
                .iter()
                .filter_map(|file| match (file.change, &file.generated) {
                    (FileChange::Create | FileChange::Replace, Some(_)) => Some(format!(
                        "write {} ({})",
                        file.path,
                        target_word(file.target)
                    )),
                    _ => None,
                })
                .collect();
            (
                regenerate_listing(&plan),
                regenerate_digests(&plan),
                pending,
                Some(plan),
            )
        }
    };

    let before: Vec<(&str, Option<&str>)> = digests
        .before
        .iter()
        .map(|(key, text)| (key.as_str(), text.as_deref()))
        .collect();
    let written: Vec<(&str, &str, &str)> = digests
        .written
        .iter()
        .map(|(target, path, digest)| (target.as_str(), path.as_str(), digest.as_str()))
        .collect();
    let statement = ProtectedChangeStatement {
        project_id: request.project_id.to_string(),
        verb: request.verb.proof_verb(),
        definitions_commit: input.options.definitions_commit.clone(),
        plan_digest: plan_files_digest(&written),
        before_digest: before_files_digest(&before),
        handoff: None,
        nonce: request.nonce.to_string(),
        method: request.method,
    };

    let failing = failing_requirements(
        &proposal,
        input,
        request.forge,
        request.limits,
        request.clock,
    );

    let mut document = json!({
        "verb": statement.verb.as_word(),
        "project": request.project_id,
        "definitions_commit": statement.definitions_commit,
        "listing": listing_json(&listing),
        "failing_requirements": serde_json::to_value(&failing).unwrap_or(Value::Null),
        "pending_steps": pending,
        "plan_files": plan_files_json(&digests, &listing, regenerate.as_ref()),
        "statement": statement_json(&statement),
    });
    scrub_value(&scrub, &mut document);
    Ok(PlanOutput {
        document,
        statement,
        listing,
        failing,
        pending,
        proposal,
        regenerate,
        scrub,
    })
}

/// What set up reads from the project repository, for a process with no window, with the plan
/// under `settings` (`github_lanes.job_budget`, `github_lanes.warm_setup` and
/// `github_lanes.cache_limits`). Blocks on the store reads; run it off the main thread.
pub async fn read_input(
    repo: &ProjectRepo,
    settings: bongos_lanes::github_host::PlanSettings,
) -> Result<SetUpInput, String> {
    if in_transaction(repo).await {
        return Ok(SetUpInput {
            local_authority: true,
            plan: Err(Vec::new()),
            options: GenerateOptions::default(),
            call: actions_call(),
            project_repository: None,
        });
    }
    // `Loaded` is not `Send`: keep only the parts used past the next await.
    let (plan, project_repository) = match load(repo, true, settings).await {
        Ok(loaded) => (loaded.plan, loaded.options.project_repository),
        Err(error) => match error.downcast_ref::<PlanBuildError>() {
            Some(PlanBuildError(errors)) => {
                return Ok(SetUpInput {
                    local_authority: false,
                    plan: Err(errors.clone()),
                    options: GenerateOptions::default(),
                    call: actions_call(),
                    project_repository: None,
                });
            }
            None => return Err(format!("{error:#}")),
        },
    };
    let commit = repo
        .shown_commit()
        .await
        .map_err(|error| format!("reading the definitions commit: {error:#}"))?
        .0;
    Ok(SetUpInput {
        local_authority: false,
        project_repository,
        plan: Ok(plan),
        options: GenerateOptions {
            definitions_commit: commit,
        },
        call: actions_call(),
    })
}

/// What `gh api repos/<repo>/contents/<workflows folder>` answered.
pub struct GhListing<'a> {
    pub success: bool,
    pub stdout: &'a str,
    pub stderr: &'a str,
}

/// The paths a `gh api` listing of the workflows folder gives. Only a 404 for the folder of a
/// repository that can be read means the repository holds no workflow files; `repo_readable`
/// tells (a 404 also answers a repository that is missing or that the token cannot see, and
/// reading that as "no files" would drop the files the generator no longer writes from a
/// regeneration's listing).
pub fn workflows_of_listing(
    repo: &RepoRef,
    answer: &GhListing<'_>,
    repo_readable: &dyn Fn() -> Result<(), String>,
) -> Result<Vec<String>, String> {
    let failed = |reason: &str| format!("listing {WORKFLOWS_DIR} of {repo}: {reason}");
    if answer.success {
        return Ok(answer
            .stdout
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect());
    }
    let stderr = answer.stderr.trim();
    if !stderr.contains("(HTTP 404)") {
        return Err(failed(stderr));
    }
    match repo_readable() {
        Ok(()) => Ok(Vec::new()),
        Err(error) => Err(failed(&format!("{stderr}; and the repository: {error}"))),
    }
}

/// The bongos workflow files `repo` holds now (paths), by `gh api` with the token of `call` (and
/// no token of this process's environment, as `GhForge` calls `gh`). A repository with no
/// workflows folder holds none; a 404 is taken for that only when `forge` can read the
/// repository itself.
pub fn gh_list_workflows(
    call: &CallOptions,
    forge: &dyn Forge,
    repo: &RepoRef,
) -> Result<Vec<String>, String> {
    gh_list_workflows_with("gh".as_ref(), call, forge, repo)
}

/// [`gh_list_workflows`] running `program` in place of `gh` from `PATH`.
pub fn gh_list_workflows_with(
    program: &std::ffi::OsStr,
    call: &CallOptions,
    forge: &dyn Forge,
    repo: &RepoRef,
) -> Result<Vec<String>, String> {
    let route = format!("repos/{repo}/contents/{WORKFLOWS_DIR}");
    let credentials = match &call.token {
        Some(token) => Credentials::Token(SecretValue::new(token.expose())),
        None => Credentials::NoToken,
    };
    let mut command = GhCommand::new(program, &GhPolicy::FORGE, credentials);
    command.args(["api", &route, "--jq", ".[].path"]);
    let redactor = match &call.token {
        Some(token) => Redactor::new([SecretValue::new(token.expose())]),
        None => Redactor::new([]),
    }
    .with_marker(REDACTED);
    // The runner hides the token in the output and in a start error.
    let output = smol::block_on(command.output())
        .map_err(|error| format!("listing {WORKFLOWS_DIR} of {repo}: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    workflows_of_listing(
        repo,
        &GhListing {
            success: output.status.success(),
            stdout: &stdout,
            stderr: &stderr,
        },
        &|| {
            forge
                .repo_view(call, repo)
                .map(|_| ())
                .map_err(|error| redactor.redact_str(&error.to_string()).into_owned())
        },
    )
}

/// Serves the read mode `hosted-setup`.
pub fn init(cx: &mut App) {
    ReadModes::register_async(MODE, hosted_setup_mode, cx);
}

/// What the read mode is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Call {
    Plan,
    Apply,
}

/// The flag of `set-up apply`: dispatch the verify and return, without waiting for the files to
/// land or for the record.
pub const NO_WAIT: &str = "--no-wait";

/// Parses `<set-up|regenerate> <plan|apply>`; `switch` is parsed by [`crate::switch_mode`].
pub fn parse_args(args: &[String]) -> Result<(PlanVerb, Call), ReadExit> {
    parse_call(args).map(|(verb, call, _)| (verb, call))
}

/// [`parse_args`] with whether `--no-wait` was given, which only `set-up apply` takes (a
/// regeneration starts no verify, and a plan waits for nothing).
pub fn parse_call(args: &[String]) -> Result<(PlanVerb, Call, bool), ReadExit> {
    let usage = || ReadExit::message(2, format!("usage: {USAGE}"));
    let (no_wait, args) = match args {
        [rest @ .., flag] if flag == NO_WAIT => (true, rest),
        _ => (false, args),
    };
    let [verb, call] = args else {
        return Err(usage());
    };
    let verb = match verb.as_str() {
        "set-up" => PlanVerb::SetUp,
        "regenerate" => PlanVerb::Regenerate,
        _ => return Err(usage()),
    };
    let call = match call.as_str() {
        "plan" => Call::Plan,
        "apply" => Call::Apply,
        _ => return Err(usage()),
    };
    if no_wait && (verb != PlanVerb::SetUp || call != Call::Apply) {
        return Err(usage());
    }
    Ok((verb, call, no_wait))
}

/// Adds the `verify` key to the document of a read-mode plan, scrubbed. It sits outside the
/// statement, so the statement and its signing bytes are what they were.
pub(crate) fn attach_verify_line(output: &mut PlanOutput, line: &str) {
    output.document["verify"] = json!(output.scrub.text(line));
}

fn hosted_setup_mode(
    args: &[String],
    _reader: &bongos_project_repo::StateReader,
    cx: &mut App,
) -> Task<anyhow::Result<String>> {
    if args.first().is_some_and(|word| word == "switch") {
        return crate::switch_mode::switch_mode(&args[1..], cx);
    }
    let (verb, call, no_wait) = match parse_call(args) {
        Ok(parsed) => parsed,
        Err(exit) => return Task::ready(Err(anyhow::Error::new(exit))),
    };
    if call == Call::Apply {
        return crate::apply::apply_mode(verb, no_wait, cx);
    }
    let started = (|| {
        let location = location(cx)?;
        let id = location.id.clone();
        anyhow::Ok((id, read_only_repo(&location)?))
    })();
    let (id, repo) = match started {
        Ok(started) => started,
        Err(error) => return Task::ready(Err(error)),
    };
    let limits = api_limits(cx);
    let settings = bongos_lanes::github_host::plan_settings(cx);
    cx.background_spawn(async move {
        let env = |name: &str| std::env::var(name).ok();
        let input = read_input(&repo, settings).await.map_err(|error| {
            anyhow::Error::new(ReadExit::message(1, fallback_scrub(&env).text(&error)))
        })?;
        let nonce = new_nonce();
        let forge = GhForge::new();
        let output = compute_plan(&PlanRequest {
            verb,
            project_id: &id,
            nonce: &nonce,
            method: ProofMethod::Keyring,
            input: &input,
            forge: &forge,
            clock: &SystemClock::new(),
            limits,
            list_workflows: &|repo| existing_workflows(&forge, &input.call, repo),
            env: &env,
        })
        .map_err(|refusal| anyhow::Error::new(ReadExit::message(1, refusal.to_string())))?;
        // The last verify of the host's current files; printed beside the statement, never in it.
        let current = host_files_now(
            &forge,
            &input.call,
            &output.proposal.host,
            &output.proposal.files,
        );
        let record = smol::block_on(read_verify_records(&repo))
            .ok()
            .and_then(|records| {
                records
                    .get(&RecordKey::Hosted(VERIFY_RECORD.to_string()))
                    .map(|stored| stored.body.clone())
            });
        let line = last_verify_line(record.as_deref(), &current);
        let mut output = output;
        attach_verify_line(&mut output, &line);
        Ok(output.render())
    })
}
