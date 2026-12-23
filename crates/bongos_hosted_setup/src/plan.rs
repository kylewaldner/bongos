//! The headless plan of `github: set up` and `github: regenerate workflows`: the read mode
//! `hosted-setup set-up plan` and `hosted-setup regenerate plan`.
//!
//! A plan writes nothing: no file, no git write, no forge write. It reads the project through a
//! read-only handle and the repositories through the forge, and prints one JSON document: the
//! listing (the window's own, from `setup_listing`), the failing requirements, the steps still
//! pending, and the statement a person signs for the protected change.
//!
//! The headless regenerate asks no question: a file the generator no longer writes is kept (listed
//! as kept), and a file edited by hand is kept (listed as edited by hand).
//!
//! [`compute_plan`] is the whole computation, with no app in it; the read mode only gathers its
//! inputs. Applying a plan recomputes it with the same function and compares the statement.

use std::fmt::Write as _;

use bongos_approvals_model::{
    ProofMethod, ProofVerb, ProtectedChangeStatement, before_files_digest, content_digest,
    plan_files_digest,
};
use bongos_engine_host::{ReadExit, ReadModes};
use bongos_forge::{CallOptions, Forge, ForgeError, GhForge, RepoRef};
use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_hosted::requirements::PresenceOptions;
use bongos_hosted::requirements_api::{ApiLimits, checked_list};
use bongos_hosted::retry::{Clock, SystemClock};
use bongos_hosted::scrub::{Scrub, for_plan};
use bongos_hosted::set_up::{
    FileChange, Proposal, Refusal, RegeneratePlan, SetUpInput, declared_branch, default_branch,
    plan_regenerate, propose,
};
use bongos_hosted::setup_listing::{listing, regenerate_listing};
use bongos_hosted::verify_wait::new_nonce;
use bongos_hosted_model::generate::{
    DISPATCH_FILE, FileTarget, GenerateOptions, TIMER_FILE, WORKFLOWS_DIR,
};
use bongos_hosted_model::requirements::{Kind, Presence, Requirement, TIMER_ENVIRONMENT};
use bongos_hosted_model::setup::{FileChange as ListedChange, SetupListing};
use bongos_lanes::github_host::{PlanBuildError, actions_call, in_transaction, load};
use bongos_lanes::read_modes::{location, read_only_repo};
use bongos_project_repo::ProjectRepo;
use gpui::{App, AppContext as _, Task};
use serde_json::{Value, json};

/// The read mode's name.
pub const MODE: &str = "hosted-setup";

/// What the read mode says about its arguments.
pub const USAGE: &str = "hosted-setup <set-up|regenerate> plan";

/// Which change is planned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanVerb {
    SetUp,
    Regenerate,
}

impl PlanVerb {
    fn proof_verb(self) -> ProofVerb {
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

impl From<Refusal> for PlanRefusal {
    fn from(refusal: Refusal) -> Self {
        PlanRefusal::SetUp(refusal.to_string())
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

/// Reads the text `path` has on the default branch of the repository `target` names.
fn read_current(
    proposal: &Proposal,
    forge: &dyn Forge,
    call: &CallOptions,
    target: FileTarget,
    path: &str,
) -> Result<Option<String>, String> {
    let project = proposal.project.as_ref().unwrap_or(&proposal.host);
    let (repo, declared) = match target {
        FileTarget::WorkflowHost => (&proposal.host, declared_branch(&proposal.plan)),
        FileTarget::ProjectRepository => (project, None),
    };
    let branch = default_branch(forge, call, repo, declared)
        .map_err(|error| format!("reading the default branch of {repo}: {error}"))?;
    match forge.file_view(call, repo, path, &branch) {
        Ok(content) => Ok(Some(content.text)),
        Err(ForgeError::NotFound) => Ok(None),
        Err(error) => Err(format!("reading {path} of {repo}: {error}")),
    }
}

fn is_failing(requirement: &Requirement) -> bool {
    requirement.kind != Kind::Hosted
        && matches!(
            requirement.presence,
            Presence::Missing | Presence::Unknown { .. }
        )
}

fn scrub_value(scrub: &Scrub, value: &mut Value) {
    match value {
        Value::String(text) => *text = scrub.text(text),
        Value::Array(items) => items.iter_mut().for_each(|item| scrub_value(scrub, item)),
        Value::Object(map) => map.values_mut().for_each(|item| scrub_value(scrub, item)),
        _ => {}
    }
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
struct Digests {
    written: Vec<(String, String, String)>,
    before: Vec<(String, Option<String>)>,
}

fn key_of(target: FileTarget, path: &str) -> String {
    format!("{}:{path}", target_word(target))
}

fn set_up_digests(
    proposal: &Proposal,
    input: &SetUpInput,
    forge: &dyn Forge,
) -> Result<Digests, PlanRefusal> {
    let mut digests = Digests {
        written: Vec::new(),
        before: Vec::new(),
    };
    for file in &proposal.files {
        let current = read_current(proposal, forge, &input.call, file.target, &file.path)
            .map_err(PlanRefusal::Read)?;
        digests.written.push((
            target_word(file.target).to_string(),
            file.path.clone(),
            content_digest(file.content.as_bytes()),
        ));
        digests
            .before
            .push((key_of(file.target, &file.path), current));
    }
    Ok(digests)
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

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Makes the plan. Writes nothing.
pub fn compute_plan(request: &PlanRequest<'_>) -> Result<PlanOutput, PlanRefusal> {
    let input = request.input;
    let proposal = propose(input)?;
    let scrub = for_plan(&proposal.plan, proposal.project.as_ref(), |name| {
        (request.env)(name)
    });
    let refuse_read = |text: String| PlanRefusal::Read(scrub.text(&text));

    let (listing, digests, pending) = match request.verb {
        PlanVerb::SetUp => {
            let listing = listing(&proposal, request.forge, &input.call);
            let digests = set_up_digests(&proposal, input, request.forge)
                .map_err(|refusal| refuse_read(refusal.to_string()))?;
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
            (listing, digests, pending)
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

    let requirements = checked_list(
        &proposal.plan,
        request.forge,
        &PresenceOptions {
            call: input.call.clone(),
            project_repository: input.project_repository.clone(),
            user_owners: Default::default(),
        },
        request.limits,
        request.clock,
    );
    let failing: Vec<Requirement> = requirements.into_iter().filter(is_failing).collect();

    let signing_bytes = statement.signing_bytes();
    let mut document = json!({
        "verb": statement.verb.as_word(),
        "project": request.project_id,
        "definitions_commit": statement.definitions_commit,
        "listing": listing_json(&listing),
        "failing_requirements": serde_json::to_value(&failing).unwrap_or(Value::Null),
        "pending_steps": pending,
        "statement": {
            "project_id": statement.project_id,
            "verb": statement.verb.as_word(),
            "definitions_commit": statement.definitions_commit,
            "plan_digest": statement.plan_digest,
            "before_digest": statement.before_digest,
            "nonce": statement.nonce,
            "method": statement.method.as_word(),
            "signing_bytes_hex": hex(&signing_bytes),
            "digest": content_digest(&signing_bytes),
        },
    });
    scrub_value(&scrub, &mut document);
    Ok(PlanOutput {
        document,
        statement,
        listing,
        failing,
        pending,
    })
}

/// What set up reads from the project repository, for a process with no window. Blocks on the
/// store reads; run it off the main thread.
pub async fn read_input(repo: &ProjectRepo) -> Result<SetUpInput, String> {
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
    let (plan, project_repository) = match load(repo, true).await {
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

/// The bongos workflow files `repo` holds now (paths), by `gh api`. A repository with no
/// workflows folder holds none.
pub fn gh_list_workflows(repo: &RepoRef) -> Result<Vec<String>, String> {
    let route = format!("repos/{repo}/contents/{WORKFLOWS_DIR}");
    let output = smol::block_on(
        smol::process::Command::new("gh")
            .args(["api", &route, "--jq", ".[].path"])
            .output(),
    )
    .map_err(|error| format!("listing {WORKFLOWS_DIR} of {repo}: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("404") {
            return Ok(Vec::new());
        }
        return Err(format!(
            "listing {WORKFLOWS_DIR} of {repo}: {}",
            stderr.trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect())
}

/// Serves the read mode `hosted-setup`.
pub fn init(cx: &mut App) {
    ReadModes::register_async(MODE, hosted_setup_mode, cx);
}

fn parse_args(args: &[String]) -> Result<PlanVerb, ReadExit> {
    match args {
        [verb, plan] if plan == "plan" => match verb.as_str() {
            "set-up" => Ok(PlanVerb::SetUp),
            "regenerate" => Ok(PlanVerb::Regenerate),
            _ => Err(ReadExit::message(2, format!("usage: {USAGE}"))),
        },
        _ => Err(ReadExit::message(2, format!("usage: {USAGE}"))),
    }
}

fn hosted_setup_mode(
    args: &[String],
    _reader: &bongos_project_repo::StateReader,
    cx: &mut App,
) -> Task<anyhow::Result<String>> {
    let started = (|| {
        let verb = parse_args(args).map_err(anyhow::Error::new)?;
        let location = location(cx)?;
        let id = location.id.clone();
        Ok((verb, id, read_only_repo(&location)?))
    })();
    let (verb, id, repo) = match started {
        Ok(started) => started,
        Err(error) => return Task::ready(Err(error)),
    };
    cx.background_spawn(async move {
        let input = read_input(&repo)
            .await
            .map_err(|error| anyhow::Error::new(ReadExit::message(1, error)))?;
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
            limits: ApiLimits::default(),
            list_workflows: &gh_list_workflows,
            env: &|name| std::env::var(name).ok(),
        })
        .map_err(|refusal| anyhow::Error::new(ReadExit::message(1, refusal.to_string())))?;
        Ok(output.render())
    })
}
