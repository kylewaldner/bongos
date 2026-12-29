//! The headless apply of `github: set up` and `github: regenerate workflows`: the read mode
//! `hosted-setup set-up apply` and `hosted-setup regenerate apply`.
//!
//! The child reads the person's signed proof line from its standard input (never an argument, so
//! it is in no process list), recomputes the plan with [`compute_plan`] (with the nonce and the
//! method the line's statement carries), and refuses when the statement it would make now is not
//! the signed one: [`STALE`]. Then it checks the line with [`verify_person_proof`] against the
//! project's pinned approvers root and the `[approval]` rule of the definitions at the commit the
//! statement names, and only then writes, through set up's (or regenerate's) own apply and
//! [`crate::git_writes`]. Every line it prints, refusals included, is scrubbed.
//!
//! The check holds when a job starts this child directly, with no person's command in front of
//! it: the pin, the definitions and the before state are read from the project and the
//! repositories, never from the child's environment or arguments, and agents always count as
//! unconfined here (chat agents are never confined), so with the shipped defaults only a line
//! signed by a key in `[approval] paired_key_ids` passes. The child reads public key ids only:
//! it never opens the key store and never loads a private key.
//!
//! It prints the proof's mode line, the core's report (with its `PENDING` steps), the pull
//! request's number and URL, and the requirements that are missing or not known, read after the
//! writes. Exit codes: 0 done and every requirement present; 1 refused (on standard error,
//! nothing written), a step failed, or a requirement is missing; 2 usage, or the project is not
//! found; 5 nothing failed but something waits: a pending step, the open pull request (and the
//! workflow files it carries), or a requirement that cannot be told yet (the verify).
//!
//! `set-up apply` then runs the verify like the window does, unless `--no-wait` says to dispatch
//! and return (see [`crate::set_up`]); a pending verify exits 5, a failed one 1.
//!
//! [`apply_plan`] is the whole computation, with no app in it and the line passed in; the read
//! mode only gathers its inputs.

use std::io::BufRead as _;

use bongos_approvals::approvals_dir;
use bongos_approvals::approvers::FileApprovers;
use bongos_approvals::person_command::{AcquiredMode, PersonCommandRefusal, proof_policy};
use bongos_approvals_model::{
    ProofMode, SignedProtectedChange, TrustedApprovers, verify_person_proof,
};
use bongos_engine_host::ReadExit;
use bongos_forge::{Forge, GhForge, PrState};
use bongos_hosted::dispatch::VERIFY_RECORD;
use bongos_hosted::requirements_api::ApiLimits;
use bongos_hosted::retry::{Clock, SystemClock};
use bongos_hosted::scrub::Scrub;
use bongos_hosted::set_up::{
    Choices, Outcome, Proposal, Report, SetUpInput, Writes, apply, apply_regenerate,
};
use bongos_hosted::setup_listing::existing_workflows;
use bongos_hosted::verify_wait::{RealClock, VerifyKind, new_nonce};
use bongos_hosted_model::requirements::{Kind, Presence, Requirement};
use bongos_hosted_model::setup::ExitClass;
use bongos_lanes::read_modes::{location, read_only_repo};
use bongos_project_repo::{ApprovalPolicy, ProjectRepo};
use bongos_project_repo_model::authority::RecordKey;
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROJECT_FILE};
use bongos_work_model::ProjectFile;
use chrono::{DateTime, Utc};
use gpui::{App, AppContext as _, Task};

use crate::git_writes::GitWrites;
use crate::plan::{
    ListWorkflows, PlanRequest, PlanVerb, compute_plan, failing_requirements, fallback_scrub,
    input_scrub, read_input,
};
use crate::set_up::{SetUpVerify, run_verify};
use crate::switch::read_verify_records;
use crate::verify::exit_class;

/// What apply says when the statement it makes now is not the signed one.
pub const STALE: &str = "the project or a repository changed since the plan; run the command again";

/// What apply says when standard input holds no line.
pub const NO_LINE: &str = "Refused: no proof of a person (no signed proof line on standard input).";

/// Whether this process's agents are confined. Chat agents are never confined, so neither is
/// this child; it is no input, so no caller can say otherwise.
pub(crate) const AGENTS_CONFINED: bool = false;

/// Makes the git writes for the proposal being applied.
pub type WritesFor<'a> = &'a dyn Fn(&Proposal) -> Box<dyn Writes>;

/// What an apply reads.
pub struct ApplyRequest<'a> {
    pub verb: PlanVerb,
    /// The project the statement must be for.
    pub project_id: &'a str,
    /// The first line of standard input, `None` when there was none.
    pub line: Option<&'a str>,
    pub input: &'a SetUpInput,
    pub forge: &'a dyn Forge,
    pub writes_for: WritesFor<'a>,
    pub clock: &'a dyn Clock,
    pub limits: ApiLimits,
    /// Used by a regeneration only.
    pub list_workflows: ListWorkflows<'a>,
    /// The environment, for the scrub.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The approvers chain (the user's approvals directory).
    pub trusted: &'a dyn TrustedApprovers,
    /// The project's pinned approvers root (`ProjectRepo::pinned_approval_root`).
    pub pinned_root: Option<&'a str>,
    /// The `[approval]` rule of the definitions at the input's definitions commit.
    pub approval: &'a ApprovalPolicy,
    pub now: DateTime<Utc>,
}

/// What an apply prints, scrubbed, and how it exits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyOutput {
    /// The proof's mode line, the report, the pull request and the failing requirements.
    pub stdout: Vec<String>,
    /// A refusal; nothing was written.
    pub stderr: Vec<String>,
    pub code: i32,
}

impl ApplyOutput {
    pub(crate) fn refused(scrub: &Scrub, text: &str) -> Self {
        Self {
            stdout: Vec::new(),
            stderr: vec![scrub.text(text)],
            code: ExitClass::Refused.code(),
        }
    }

    /// Whether the apply was refused before anything was written.
    pub fn is_refused(&self) -> bool {
        !self.stderr.is_empty()
    }

    /// The read mode's answer: the output on success, else a [`ReadExit`] with it.
    pub fn into_result(self) -> anyhow::Result<String> {
        let join = |lines: &[String]| {
            let mut text = lines.join("\n");
            if !text.is_empty() {
                text.push('\n');
            }
            text
        };
        let stdout = join(&self.stdout);
        if self.code == ExitClass::Done.code() {
            return Ok(stdout);
        }
        Err(anyhow::Error::new(ReadExit {
            code: self.code,
            stdout,
            stderr: join(&self.stderr),
        }))
    }
}

pub(crate) fn mode_line(mode: ProofMode, approver: &str) -> String {
    let acquired = match mode {
        ProofMode::Verified => AcquiredMode::Verified,
        ProofMode::Paired => AcquiredMode::Paired,
        ProofMode::Weaker => AcquiredMode::KeyringWeaker,
    };
    acquired.line(approver)
}

fn requirement_line(requirement: &Requirement) -> String {
    match &requirement.presence {
        Presence::Unknown { reason } => format!(
            "requirement not known: {} ({}): {reason}",
            requirement.name, requirement.location
        ),
        _ => format!(
            "requirement missing: {} ({})",
            requirement.name, requirement.location
        ),
    }
}

fn is_pending(report: &Report) -> bool {
    report
        .steps
        .iter()
        .any(|step| matches!(step.outcome, Outcome::Pending(_)))
        || report
            .pull_request
            .as_ref()
            .is_some_and(|pr| pr.state == PrState::Open)
}

/// Applies the change the signed `request.line` approves, or refuses. Writes nothing before the
/// line verified for the plan recomputed now.
pub fn apply_plan(request: &ApplyRequest<'_>) -> ApplyOutput {
    apply_plan_with(request, None)
}

/// [`apply_plan`], and for a set up given a `verify`, the verify after the writes (see
/// [`crate::set_up`]). A step that failed or a requirement that is missing skips the verify and
/// exits 1 after the whole report: failure wins over pending.
pub fn apply_plan_with(
    request: &ApplyRequest<'_>,
    verify: Option<&mut SetUpVerify<'_>>,
) -> ApplyOutput {
    let input = request.input;
    let early_scrub = input_scrub(input, request.env);
    let Some(line) = request.line.map(str::trim).filter(|line| !line.is_empty()) else {
        return ApplyOutput::refused(&early_scrub, NO_LINE);
    };
    let signed = match SignedProtectedChange::from_line(line) {
        Ok(signed) => signed,
        Err(refusal) => {
            return ApplyOutput::refused(
                &early_scrub,
                &PersonCommandRefusal::from(refusal).to_string(),
            );
        }
    };
    let verb = request.verb.proof_verb();
    if signed.statement.verb != verb || signed.statement.project_id != request.project_id {
        return ApplyOutput::refused(
            &early_scrub,
            &format!(
                "Refused: the proof line is for {} of the project {}, not for {} of this project.",
                signed.statement.verb.as_word(),
                signed.statement.project_id,
                verb.as_word()
            ),
        );
    }

    let plan = match compute_plan(&PlanRequest {
        verb: request.verb,
        project_id: request.project_id,
        nonce: &signed.statement.nonce,
        method: signed.statement.method,
        input,
        forge: request.forge,
        clock: request.clock,
        limits: request.limits,
        list_workflows: request.list_workflows,
        env: request.env,
    }) {
        Ok(plan) => plan,
        // Already scrubbed.
        Err(refusal) => return ApplyOutput::refused(&Scrub::default(), &refusal.to_string()),
    };
    let scrub = &plan.scrub;
    if plan.statement.signing_bytes() != signed.statement.signing_bytes() {
        return ApplyOutput::refused(scrub, STALE);
    }

    let policy = proof_policy(request.approval, AGENTS_CONFINED);
    let proof = match verify_person_proof(
        line,
        &plan.statement,
        request.trusted,
        request.pinned_root,
        &policy,
        request.now,
    ) {
        Ok(proof) => proof,
        Err(refusal) => {
            return ApplyOutput::refused(scrub, &PersonCommandRefusal::from(refusal).to_string());
        }
    };

    let mut lines = vec![mode_line(proof.mode(), proof.approver())];
    let writes = (request.writes_for)(&plan.proposal);
    let report = match &plan.regenerate {
        // No question is asked: no edited file is replaced and none is deleted, so exactly the
        // created and stale files the statement names are written.
        Some(regenerate) => apply_regenerate(
            &plan.proposal,
            regenerate,
            &Choices::default(),
            &input.call,
            request.forge,
            &*writes,
        ),
        None => apply(&plan.proposal, &input.call, request.forge, &*writes),
    };
    lines.extend(report.lines());
    if let Some(pr) = &report.pull_request {
        lines.push(format!("pull request #{}: {}", pr.number, pr.url));
    }
    let open_pr = report
        .pull_request
        .as_ref()
        .is_some_and(|pr| pr.state == PrState::Open);
    let failing = failing_requirements(
        &plan.proposal,
        input,
        request.forge,
        request.limits,
        request.clock,
    );
    // A workflow file the open pull request carries is there once it merges.
    let waits_for_pr =
        |requirement: &Requirement| open_pr && requirement.kind == Kind::WorkflowFile;
    let mut requirements_fail = failing
        .iter()
        .any(|r| matches!(r.presence, Presence::Missing) && !waits_for_pr(r));
    let mut requirements_wait = false;
    let verified = match verify {
        Some(verify)
            if request.verb == PlanVerb::SetUp && !report.has_failures() && !requirements_fail =>
        {
            let outcome = run_verify(
                request.forge,
                &input.call,
                &plan.proposal.host,
                &plan.proposal.files,
                open_pr,
                &input.offline(),
                verify,
            );
            lines.extend(outcome.lines);
            Some(outcome.kind)
        }
        // A failure wins over pending: no time is spent waiting for a verify of a set up that
        // did not finish.
        Some(_) if request.verb == PlanVerb::SetUp => {
            lines.push(crate::set_up::skipped_line());
            None
        }
        _ => None,
    };
    for requirement in failing {
        match (&requirement.presence, verified) {
            // The verify of this very child (or a record of the files now) answered it.
            (_, Some(VerifyKind::Verified { passed: true }))
                if requirement.kind == Kind::Verify =>
            {
                continue;
            }
            // The line "verify: FAILED" already says it.
            (_, Some(VerifyKind::Verified { passed: false }))
                if requirement.kind == Kind::Verify =>
            {
                requirements_fail = true;
                continue;
            }
            (Presence::Missing, _) if waits_for_pr(&requirement) => requirements_wait = true,
            (Presence::Missing, _) => requirements_fail = true,
            // Not checkable now (the verify has not answered, or the forge cannot tell): it
            // waits, it does not fail.
            _ => requirements_wait = true,
        }
        let line = requirement_line(&requirement);
        if !lines.contains(&line) {
            lines.push(line);
        }
    }
    let verify_class = verified.map(exit_class);

    let code = if report.has_failures()
        || requirements_fail
        || verify_class == Some(ExitClass::Refused)
    {
        ExitClass::Refused
    } else if requirements_wait || is_pending(&report) || verify_class == Some(ExitClass::Pending) {
        ExitClass::Pending
    } else {
        ExitClass::Done
    };
    ApplyOutput {
        stdout: lines.iter().map(|line| scrub.text(line)).collect(),
        stderr: Vec::new(),
        code: code.code(),
    }
}

/// The `[approval]` rule of the project file at `commit`. A file that cannot be read or parsed
/// gives the strict rule, which lists no paired key, so every line is refused while agents are
/// unconfined.
pub fn approval_policy_of(project_text: Option<&str>) -> ApprovalPolicy {
    project_text
        .and_then(|text| toml::from_str::<ProjectFile>(text).ok())
        .and_then(|project| ApprovalPolicy::parse(Some(&project)).ok())
        .unwrap_or_else(ApprovalPolicy::strict)
}

pub(crate) async fn approval_policy_at(repo: &ProjectRepo, commit: &str) -> ApprovalPolicy {
    if commit.is_empty() {
        return ApprovalPolicy::strict();
    }
    let shown = format!("{commit}:{DEFINITIONS_DIR}/{PROJECT_FILE}");
    let text = repo
        .git()
        .run(&repo.location().repository, &["show", &shown])
        .await
        .ok();
    approval_policy_of(text.as_deref())
}

/// The first line of standard input; `None` when there is none.
pub(crate) fn read_proof_line() -> Option<String> {
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line),
    }
}

/// The read mode's `apply` call.
pub(crate) fn apply_mode(
    verb: PlanVerb,
    no_wait: bool,
    cx: &mut App,
) -> Task<anyhow::Result<String>> {
    let started = (|| {
        let location = location(cx)?;
        let id = location.id.clone();
        anyhow::Ok((id, read_only_repo(&location)?))
    })();
    let (id, repo) = match started {
        Ok(started) => started,
        Err(error) => {
            return Task::ready(Err(anyhow::Error::new(ReadExit::message(
                ExitClass::Usage.code(),
                format!("{error:#}"),
            ))));
        }
    };
    let approvals = approvals_dir(paths::data_dir());
    let times = crate::set_up::verify_times(cx);
    let limits = bongos_lanes::github_host::api_limits(cx);
    let settings = bongos_lanes::github_host::plan_settings(cx);
    cx.background_spawn(async move {
        let line = read_proof_line();
        let env = |name: &str| std::env::var(name).ok();
        let refused =
            |text: String| anyhow::Error::new(ReadExit::message(ExitClass::Refused.code(), text));
        let input = read_input(&repo, settings)
            .await
            .map_err(|error| refused(fallback_scrub(&env).text(&error)))?;
        let approval = approval_policy_at(&repo, &input.options.definitions_commit).await;
        let pinned_root = repo.pinned_approval_root().map_err(|error| {
            refused(input_scrub(&input, &env).text(&format!(
                "Refused: this project's pinned approvers root cannot be read: {error:#}"
            )))
        })?;
        // An approvals directory that cannot be read trusts no one.
        let trusted = FileApprovers::load(&approvals).unwrap_or_default();
        let forge = GhForge::new();
        // The record is read through the project's authority, fresh, every time the wait asks.
        let mut read_record = || {
            smol::block_on(read_verify_records(&repo)).map(|records| {
                records
                    .get(&RecordKey::Hosted(VERIFY_RECORD.to_string()))
                    .map(|stored| stored.body.clone())
            })
        };
        let clock = RealClock::new();
        let mut verify = SetUpVerify {
            times,
            nonce: new_nonce(),
            no_wait,
            clock: &clock,
            read_record: &mut read_record,
            rules: bongos_hosted::offline::RULES,
        };
        apply_plan_with(
            &ApplyRequest {
                verb,
                project_id: &id,
                line: line.as_deref(),
                input: &input,
                forge: &forge,
                writes_for: &|proposal| Box::new(GitWrites::for_proposal(proposal)),
                clock: &SystemClock::new(),
                limits,
                list_workflows: &|repo| existing_workflows(&forge, &input.call, repo),
                env: &env,
                trusted: &trusted,
                pinned_root: pinned_root.as_deref(),
                approval: &approval,
                now: Utc::now(),
            },
            Some(&mut verify),
        )
        .into_result()
    })
}
