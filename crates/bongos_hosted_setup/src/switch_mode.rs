//! The headless `github: switch`: the read mode `hosted-setup switch plan <key> <on|off>` and
//! `hosted-setup switch apply <key> <on|off>`.
//!
//! A plan writes nothing. It reads `definitions/github/github.toml` from the project repository
//! and prints one JSON document: the key, the value asked for, the value now, whether anything
//! would change, the workflow calls that follow, and the statement a person signs. The statement
//! binds the key and the value (`plan_digest`) and the file's current text (`before_digest`), so
//! a line signed for one value cannot set the other, and a line signed before another change of
//! the file is stale.
//!
//! An apply reads the person's signed proof line from its standard input (never an argument),
//! recomputes the plan with the line's nonce and method, refuses [`STALE`] when the statement it
//! would make now is not the signed one, and checks the line with [`verify_person_proof`] exactly
//! as the set up apply does (see [`crate::apply`]): the pinned approvers root, the `[approval]`
//! rule of the definitions at the statement's commit, and agents always unconfined, so with the
//! shipped defaults only a key in `[approval] paired_key_ids` passes. Only then is the person
//! author made, from the verified proof, and the change goes through [`change_switch`], which
//! still refuses a job's author and `dispatch` on before the verify passed.
//!
//! A switch already at the value writes nothing and says so, and the workflows are still made to
//! follow the switches, so a rerun after a crash between the write and the workflow calls
//! finishes the job.
//!
//! Exit codes: 0 done; 1 refused (on standard error, nothing written) or a step failed; 2 usage,
//! or the project is not found.
//!
//! [`plan_switch`] and [`apply_switch`] are the whole computation, with no app in them; the read
//! mode only gathers their inputs.

use bongos_approvals::approvals_dir;
use bongos_approvals::approvers::FileApprovers;
use bongos_approvals::person_command::{PersonCommandRefusal, proof_policy};
use bongos_approvals_model::{
    ProofMethod, ProofVerb, ProtectedChangeStatement, SignedProtectedChange, TrustedApprovers,
    before_switch_digest, plan_switch_digest, verify_person_proof,
};
use bongos_engine_host::ReadExit;
use bongos_forge::{Forge, ForgeError, GhForge};
use bongos_hosted::dispatch::{PassOptions, Records};
use bongos_hosted::scrub::{Scrub, for_plan};
use bongos_hosted::set_up::{
    Proposal, SetUpInput, Writes, declared_branch, default_branch, propose,
};
use bongos_hosted::verify_wait::new_nonce;
use bongos_hosted_model::setup::ExitClass;
use bongos_hosted_model::{HostedSettings, Switches};
use bongos_lanes::read_modes::{location, read_only_repo};
use bongos_project_repo::ApprovalPolicy;
use bongos_work_model::commands::Context;
use bongos_work_model::{Author, PersonAtKeyboard};
use chrono::{DateTime, Utc};
use gpui::{App, AppContext as _, Task};
use serde_json::{Value, json};

use crate::apply::{
    AGENTS_CONFINED, ApplyOutput, NO_LINE, STALE, WritesFor, approval_policy_at, mode_line,
    read_proof_line,
};
use crate::git_writes::GitWrites;
use crate::plan::{
    PlanRefusal, fallback_scrub, input_scrub, read_input, scrub_value, statement_json,
};
use crate::switch::{
    SETTINGS_PATH, SWITCH_KEYS, SwitchInput, WorkflowSteps, apply_steps, change_switch,
    read_verify_records, switch_value, switched_workflows, with_switch, workflow_steps,
};

/// What the switch read mode says about its arguments.
pub const SWITCH_USAGE: &str = "hosted-setup switch <plan|apply> <key> <on|off>";

/// What the switch read mode is asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchArgs {
    /// `true` for `apply`, `false` for `plan`.
    pub apply: bool,
    pub key: String,
    pub on: bool,
}

/// Parses `<plan|apply> <key> <on|off>` (the words after `switch`).
pub fn parse_switch_args(args: &[String]) -> Result<SwitchArgs, ReadExit> {
    let usage = || {
        ReadExit::message(
            ExitClass::Usage.code(),
            format!("usage: {SWITCH_USAGE} (keys: {})", SWITCH_KEYS.join(", ")),
        )
    };
    let [call, key, value] = args else {
        return Err(usage());
    };
    let apply = match call.as_str() {
        "plan" => false,
        "apply" => true,
        _ => return Err(usage()),
    };
    if !SWITCH_KEYS.contains(&key.as_str()) {
        return Err(usage());
    }
    let on = match value.as_str() {
        "on" => true,
        "off" => false,
        _ => return Err(usage()),
    };
    Ok(SwitchArgs {
        apply,
        key: key.clone(),
        on,
    })
}

fn word(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

/// What a switch plan reads.
pub struct SwitchPlanRequest<'a> {
    /// The project the statement is for.
    pub project_id: &'a str,
    pub key: &'a str,
    pub on: bool,
    /// The nonce of the statement; the signer's apply recomputes the plan with the signed one.
    pub nonce: &'a str,
    pub method: ProofMethod,
    pub input: &'a SetUpInput,
    /// Reads the switch file from the project repository.
    pub forge: &'a dyn Forge,
    /// The environment, for the scrub.
    pub env: &'a dyn Fn(&str) -> Option<String>,
}

/// A switch plan: what the person is shown and the statement they sign.
#[derive(Debug, Clone)]
pub struct SwitchPlan {
    /// The document the read mode prints, scrubbed.
    pub document: Value,
    pub statement: ProtectedChangeStatement,
    pub key: String,
    pub on: bool,
    /// The value of the switch now.
    pub current: bool,
    /// The text of the switch file now; the statement's before digest is of it.
    pub text: String,
    pub settings: HostedSettings,
    /// The set up proposal of the project: where the workflows are.
    pub proposal: Proposal,
    /// The scrub of everything printed about this plan.
    pub scrub: Scrub,
}

impl SwitchPlan {
    /// The document as text.
    pub fn render(&self) -> String {
        serde_json::to_string_pretty(&self.document).unwrap_or_else(|_| "{}".to_string())
    }
}

/// The workflow calls that make the workflows follow `switches` as they are, for a switch `key`
/// already at its value: the calls a change of `key` to that value asks for.
pub fn settled_steps(key: &str, switches: &Switches) -> WorkflowSteps {
    if !matches!(key, "dispatch" | "health_actions") {
        return WorkflowSteps::default();
    }
    let on = switches.dispatch || switches.health_actions;
    WorkflowSteps {
        enable: on,
        disable: !on,
        dispatch: on,
    }
}

fn step_lines(steps: WorkflowSteps) -> Vec<String> {
    let mut lines = Vec::new();
    for workflow in switched_workflows() {
        if steps.enable {
            lines.push(format!("enable {workflow}"));
        }
        if steps.disable {
            lines.push(format!("disable {workflow}"));
        }
    }
    if steps.dispatch {
        lines.push(format!("dispatch {} once", switched_workflows()[1]));
    }
    lines
}

/// Makes the plan of turning `request.key` to `request.on`. Writes nothing.
pub fn plan_switch(request: &SwitchPlanRequest<'_>) -> Result<SwitchPlan, PlanRefusal> {
    let input = request.input;
    let proposal = propose(input).map_err(|refusal| {
        PlanRefusal::SetUp(input_scrub(input, request.env).text(&refusal.to_string()))
    })?;
    let scrub = for_plan(&proposal.plan, proposal.project.as_ref(), |name| {
        (request.env)(name)
    });
    let refuse = |text: String| PlanRefusal::Read(scrub.text(&text));
    let key = request.key;
    if !SWITCH_KEYS.contains(&key) {
        return Err(refuse(format!("Refused: {key} is not a switch.")));
    }
    let project = proposal
        .project
        .clone()
        .ok_or_else(|| refuse("Refused: the project repository is not known.".into()))?;
    let branch = default_branch(request.forge, &input.call, &project, None)
        .map_err(|error| refuse(format!("reading the default branch of {project}: {error}")))?;
    let text = match request
        .forge
        .file_view(&input.call, &project, SETTINGS_PATH, &branch)
    {
        Ok(content) => content.text,
        Err(ForgeError::NotFound) => {
            return Err(refuse(format!(
                "Refused: {project} has no {SETTINGS_PATH}; run github: set up first."
            )));
        }
        Err(error) => {
            return Err(refuse(format!(
                "reading {SETTINGS_PATH} of {project}: {error}"
            )));
        }
    };
    let settings = HostedSettings::parse(&text).map_err(|_| {
        refuse(format!(
            "Refused: {SETTINGS_PATH} does not parse; fix it first."
        ))
    })?;
    let before = settings.switches;
    let current = switch_value(&before, key).unwrap_or_default();
    let changes = current != request.on;

    let mut pending = Vec::new();
    let steps = if changes {
        let changed = with_switch(&text, key, request.on).map_err(|error| refuse(error))?;
        let after = HostedSettings::parse(&changed)
            .map(|settings| settings.switches)
            .map_err(|_| refuse(format!("the changed {SETTINGS_PATH} does not parse")))?;
        pending.push(format!("write {SETTINGS_PATH}"));
        workflow_steps(key, &before, &after)
    } else {
        settled_steps(key, &before)
    };
    pending.extend(step_lines(steps));

    let statement = ProtectedChangeStatement {
        project_id: request.project_id.to_string(),
        verb: ProofVerb::Switch,
        definitions_commit: input.options.definitions_commit.clone(),
        plan_digest: plan_switch_digest(key, request.on),
        before_digest: before_switch_digest(Some(&text)),
        handoff: None,
        nonce: request.nonce.to_string(),
        method: request.method,
    };
    let mut document = json!({
        "verb": statement.verb.as_word(),
        "project": request.project_id,
        "definitions_commit": statement.definitions_commit,
        "path": SETTINGS_PATH,
        "key": key,
        "value": word(request.on),
        "current": word(current),
        "would_change": changes,
        "pending_steps": pending,
        "statement": statement_json(&statement),
    });
    scrub_value(&scrub, &mut document);
    Ok(SwitchPlan {
        document,
        statement,
        key: key.to_string(),
        on: request.on,
        current,
        text,
        settings,
        proposal,
        scrub,
    })
}

/// The options the workflow calls are made with: the host repository and its default branch.
fn pass_options(
    plan: &SwitchPlan,
    input: &SetUpInput,
    forge: &dyn Forge,
) -> Result<PassOptions, String> {
    let proposal = &plan.proposal;
    let git_ref = default_branch(
        forge,
        &input.call,
        &proposal.host,
        declared_branch(&proposal.plan),
    )
    .map_err(|error| format!("reading the default branch of {}: {error}", proposal.host))?;
    Ok(PassOptions {
        engine: String::new(),
        report_only: false,
        now: 0,
        settings: plan.settings.clone(),
        kinds: proposal.plan.kinds.iter().map(|k| k.name.clone()).collect(),
        task_ids: Vec::new(),
        repo: proposal.host.clone(),
        git_ref,
        call: input.call.clone(),
        queues: Vec::new(),
    })
}

/// Changes the switch of `plan` as `author`, through [`change_switch`] (which refuses a job's
/// author and `dispatch` on before the verify passed). A switch already at its value writes
/// nothing, and the workflows are still made to follow. The lines of the report.
pub(crate) fn land_switch(
    plan: &SwitchPlan,
    author: Author,
    options: &PassOptions,
    records: &Records,
    forge: &dyn Forge,
    writes: &dyn Writes,
) -> Vec<String> {
    let input = SwitchInput {
        text: &plan.text,
        author,
        records,
        options,
    };
    let mut lines = change_switch(&input, &plan.key, plan.on, forge, writes);
    let refused = lines.iter().any(|line| line.starts_with("refused:"));
    if plan.current == plan.on && !refused {
        lines.extend(apply_steps(
            settled_steps(&plan.key, &plan.settings.switches),
            options,
            forge,
        ));
    }
    lines
}

/// What a switch apply reads.
pub struct SwitchApplyRequest<'a> {
    /// The project the statement must be for.
    pub project_id: &'a str,
    pub key: &'a str,
    pub on: bool,
    /// The first line of standard input, `None` when there was none.
    pub line: Option<&'a str>,
    pub input: &'a SetUpInput,
    pub forge: &'a dyn Forge,
    pub writes_for: WritesFor<'a>,
    /// The records of the shared state, with `hosted/verify`.
    pub records: &'a Records,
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

/// Changes the switch the signed `request.line` approves, or refuses. Writes nothing before the
/// line verified for the plan recomputed now.
pub fn apply_switch(request: &SwitchApplyRequest<'_>) -> ApplyOutput {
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
    if signed.statement.verb != ProofVerb::Switch
        || signed.statement.project_id != request.project_id
    {
        return ApplyOutput::refused(
            &early_scrub,
            &format!(
                "Refused: the proof line is for {} of the project {}, not for {} of this project.",
                signed.statement.verb.as_word(),
                signed.statement.project_id,
                ProofVerb::Switch.as_word()
            ),
        );
    }

    let plan = match plan_switch(&SwitchPlanRequest {
        project_id: request.project_id,
        key: request.key,
        on: request.on,
        nonce: &signed.statement.nonce,
        method: signed.statement.method,
        input,
        forge: request.forge,
        env: request.env,
    }) {
        Ok(plan) => plan,
        // Already scrubbed.
        Err(refusal) => return ApplyOutput::refused(&Scrub::default(), &refusal.to_string()),
    };
    let scrub = &plan.scrub;
    // Binds the key, the value and the file's text: a line for another value, or signed before
    // another change of the file, is stale.
    if plan.statement.signing_bytes() != signed.statement.signing_bytes() {
        return ApplyOutput::refused(scrub, STALE);
    }
    let options = match pass_options(&plan, input, request.forge) {
        Ok(options) => options,
        Err(error) => return ApplyOutput::refused(scrub, &error),
    };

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
    let mode = mode_line(proof.mode(), proof.approver());
    // The person author exists only from here on, made from the verified proof.
    let author = Context::at_keyboard(PersonAtKeyboard::from_proof(proof)).author;

    let writes = (request.writes_for)(&plan.proposal);
    let lines = land_switch(
        &plan,
        author,
        &options,
        request.records,
        request.forge,
        &*writes,
    );
    let (refusals, report): (Vec<String>, Vec<String>) = lines
        .into_iter()
        .map(|line| scrub.text(&line))
        .partition(|line| line.starts_with("refused:"));
    let failed = !refusals.is_empty() || report.iter().any(|line| line.starts_with("FAILED"));
    let mut stdout = vec![scrub.text(&mode)];
    stdout.extend(report);
    ApplyOutput {
        stdout,
        stderr: refusals,
        code: if failed {
            ExitClass::Refused.code()
        } else {
            ExitClass::Done.code()
        },
    }
}

/// The read mode's `switch` call.
pub(crate) fn switch_mode(args: &[String], cx: &mut App) -> Task<anyhow::Result<String>> {
    let args = match parse_switch_args(args) {
        Ok(args) => args,
        Err(exit) => return Task::ready(Err(anyhow::Error::new(exit))),
    };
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
    cx.background_spawn(async move {
        let line = if args.apply { read_proof_line() } else { None };
        let env = |name: &str| std::env::var(name).ok();
        let refused =
            |text: String| anyhow::Error::new(ReadExit::message(ExitClass::Refused.code(), text));
        let input = read_input(&repo)
            .await
            .map_err(|error| refused(fallback_scrub(&env).text(&error)))?;
        let forge = GhForge::new();
        if !args.apply {
            let nonce = new_nonce();
            let plan = plan_switch(&SwitchPlanRequest {
                project_id: &id,
                key: &args.key,
                on: args.on,
                nonce: &nonce,
                method: ProofMethod::Keyring,
                input: &input,
                forge: &forge,
                env: &env,
            })
            .map_err(|refusal| refused(refusal.to_string()))?;
            let mut plan = plan;
            // What a person's command acquires the proof under; outside the statement.
            plan.document[crate::person::PERSON_KEY] =
                crate::person::person_context(&repo, &input.options.definitions_commit).await;
            return Ok(plan.render());
        }
        let approval = approval_policy_at(&repo, &input.options.definitions_commit).await;
        let pinned_root = repo.pinned_approval_root().map_err(|error| {
            refused(input_scrub(&input, &env).text(&format!(
                "Refused: this project's pinned approvers root cannot be read: {error:#}"
            )))
        })?;
        let records = read_verify_records(&repo)
            .await
            .map_err(|error| refused(input_scrub(&input, &env).text(&error)))?;
        // An approvals directory that cannot be read trusts no one.
        let trusted = FileApprovers::load(&approvals).unwrap_or_default();
        apply_switch(&SwitchApplyRequest {
            project_id: &id,
            key: &args.key,
            on: args.on,
            line: line.as_deref(),
            input: &input,
            forge: &forge,
            writes_for: &|proposal| Box::new(GitWrites::for_proposal(proposal)),
            records: &records,
            env: &env,
            trusted: &trusted,
            pinned_root: pinned_root.as_deref(),
            approval: &approval,
            now: Utc::now(),
        })
        .into_result()
    })
}
