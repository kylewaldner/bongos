//! The proof of a person for a headless plan, acquired by the person's own command at a terminal
//! (`github set-up`, `github regenerate`, `github switch`) before the plan's apply runs.
//!
//! The plan document of the read mode carries what the command needs beside the statement: the
//! entries the statement's `plan_digest` is of (`plan_files` for a set up or a regeneration, the
//! key and value of a switch, the direction, handoff number and remote of a hand over). [`acquire_for_plan`] rebuilds the statement from the document
//! (refusing one whose fields do not give its signing bytes), then acquires the proof with
//! [`acquire`]. The `[approval]` rule and the pinned approvers root the proof is acquired under
//! never come from the document: the command reads them from the project itself
//! ([`project_rule`]), so a forged document cannot turn the keyring on. The apply checks the signed
//! line again against what it reads from the project, so a document that lies gets a proof the
//! apply refuses.

use std::collections::HashMap;
use std::sync::Arc;

use bongos_approvals::TerminalPairing;
use bongos_approvals::change_pairing::{FileChange, PairingTerminal, PlanEntries, PlanFile};
use bongos_approvals::keys::ApprovalKeyStore;
use bongos_approvals::person_command::{AcquireSettings, acquire, job_context, proof_policy};
use bongos_approvals_model::{ProofMethod, ProofVerb, ProtectedChangeStatement, TrustedApprovers};
use bongos_project_repo::{ApprovalPolicy, ProjectRepo};
use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::apply::{AGENTS_CONFINED, approval_policy_at};

/// What a person's command got: the signed line to hand to the apply, and its mode line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcquiredProof {
    pub line: String,
    pub mode: String,
}

/// The project's `[approval]` rule and pinned approvers root, as read from the project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRule {
    pub approval: ApprovalPolicy,
    pub pinned_root: Option<String>,
}

/// The rule a proof for `statement` is acquired under, from what the project shows: its id, its
/// definitions commit now (`shown_commit`), the `[approval]` rule at that commit and its pinned
/// root. Refuses a statement of another project or of other definitions than the project's now,
/// so the rule is always the one the apply reads.
pub fn rule_for(
    statement: &ProtectedChangeStatement,
    project_id: &str,
    shown_commit: &str,
    approval: ApprovalPolicy,
    pinned_root: Option<String>,
) -> Result<ProjectRule, String> {
    if statement.project_id != project_id {
        return Err(format!(
            "Refused: the plan's statement is of project {}, not {project_id}.",
            statement.project_id
        ));
    }
    if statement.definitions_commit != shown_commit {
        return Err(
            "Refused: the plan is not of the project's definitions now; plan again.".to_string(),
        );
    }
    Ok(ProjectRule {
        approval,
        pinned_root,
    })
}

/// [`rule_for`] with what `repo` shows. A statement with no definitions commit (a project in a
/// transaction) gets the strict rule, as the apply does.
pub async fn project_rule(
    repo: &ProjectRepo,
    statement: &ProtectedChangeStatement,
) -> Result<ProjectRule, String> {
    let shown = if statement.definitions_commit.is_empty() {
        String::new()
    } else {
        repo.shown_commit()
            .await
            .map_err(|error| format!("Refused: reading the definitions commit: {error:#}."))?
            .0
    };
    let approval = approval_policy_at(repo, &shown).await;
    let pinned_root = repo.pinned_approval_root().map_err(|error| {
        format!("Refused: this project's pinned approvers root cannot be read: {error:#}.")
    })?;
    rule_for(
        statement,
        &repo.location().id,
        &shown,
        approval,
        pinned_root,
    )
}

const VERBS: [ProofVerb; 6] = [
    ProofVerb::SetUp,
    ProofVerb::Enable,
    ProofVerb::Disable,
    ProofVerb::Regenerate,
    ProofVerb::HandOver,
    ProofVerb::Switch,
];

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    value[key]
        .as_str()
        .ok_or_else(|| format!("the plan's statement has no {key}"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The statement of a plan document, checked against the signing bytes the document shows.
pub fn statement_of(plan: &Value) -> Result<ProtectedChangeStatement, String> {
    let shown = &plan["statement"];
    let verb_word = text(shown, "verb")?;
    let verb = VERBS
        .into_iter()
        .find(|verb| verb.as_word() == verb_word)
        .ok_or_else(|| format!("the plan's statement names no known verb ({verb_word})"))?;
    let method = match text(shown, "method")? {
        "keyring" => ProofMethod::Keyring,
        "paired" => ProofMethod::Paired,
        other => {
            return Err(format!(
                "the plan's statement names no known method ({other})"
            ));
        }
    };
    let statement = ProtectedChangeStatement {
        project_id: text(shown, "project_id")?.to_string(),
        verb,
        definitions_commit: text(shown, "definitions_commit")?.to_string(),
        plan_digest: text(shown, "plan_digest")?.to_string(),
        before_digest: text(shown, "before_digest")?.to_string(),
        handoff: shown["handoff"].as_u64(),
        nonce: text(shown, "nonce")?.to_string(),
        method,
    };
    if hex(&statement.signing_bytes()) != text(shown, "signing_bytes_hex")? {
        return Err("the plan's statement does not give the bytes it shows".to_string());
    }
    Ok(statement)
}

/// The plan document `plan` (JSON text) and its statement, once `env` carries no run marker: a
/// process inside a job is refused before the plan is read.
pub fn checked_plan(
    plan: &str,
    env: &HashMap<String, String>,
) -> Result<(Value, ProtectedChangeStatement), String> {
    job_context(env).map_err(|refusal| refusal.to_string())?;
    let plan: Value = serde_json::from_str(plan)
        .map_err(|error| format!("Refused: the plan document does not parse: {error}."))?;
    let statement = statement_of(&plan).map_err(|error| format!("Refused: {error}."))?;
    Ok((plan, statement))
}

/// The entries the statement's `plan_digest` is of, as the document carries them.
pub fn entries_of(
    plan: &Value,
    statement: &ProtectedChangeStatement,
) -> Result<PlanEntries, String> {
    let entries = if statement.verb == ProofVerb::HandOver {
        PlanEntries::Handoff {
            direction: text(plan, "direction")?.to_string(),
            next_handoff: statement
                .handoff
                .ok_or("the plan's statement names no handoff number")?,
            remote: text(plan, "remote")?.to_string(),
        }
    } else if statement.verb == ProofVerb::Switch {
        PlanEntries::Switch {
            key: text(plan, "key")?.to_string(),
            on: text(plan, "value")? == "on",
        }
    } else {
        let files = plan["plan_files"]
            .as_array()
            .ok_or("the plan names no plan_files")?
            .iter()
            .map(|file| {
                Ok(PlanFile {
                    target: text(file, "target")?.to_string(),
                    path: text(file, "path")?.to_string(),
                    content_digest: text(file, "content_digest")?.to_string(),
                    change: if text(file, "change")? == "new" {
                        FileChange::New
                    } else {
                        FileChange::Changed
                    },
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        PlanEntries::Files(files)
    };
    if entries.digest() != statement.plan_digest {
        return Err("the plan's entries do not give its plan digest".to_string());
    }
    Ok(entries)
}

/// This machine's approver name, as a window names the person at its keyboard: the OS user name
/// (`USER`, else `LOGNAME`), else "person".
pub fn approver_of(env: &HashMap<String, String>) -> String {
    ["USER", "LOGNAME"]
        .into_iter()
        .filter_map(|key| env.get(key))
        .find(|name| !name.trim().is_empty())
        .cloned()
        .unwrap_or_else(|| "person".to_string())
}

/// What [`acquire_for_plan`] reads beside the plan and the key store.
pub struct PersonInputs<T: PairingTerminal> {
    /// The terminal pairing goes through.
    pub terminal: Arc<T>,
    /// The approvers chain (the user's approvals directory).
    pub trusted: Arc<dyn TrustedApprovers>,
    /// This machine's approver name.
    pub approver: String,
    /// The process environment, for the run markers.
    pub env: HashMap<String, String>,
    pub now: DateTime<Utc>,
}

/// Acquires the proof of a person for the statement of `plan` under `rule` (read from the
/// project with [`project_rule`], never from the document): refuses a process inside a job first,
/// then signs with the keyring or pairs through the terminal, as [`acquire`] decides. Agents count
/// as unconfined, as they do in the apply. Writes nothing.
pub async fn acquire_for_plan<S, T>(
    plan: &Value,
    rule: &ProjectRule,
    store: &S,
    inputs: PersonInputs<T>,
) -> Result<AcquiredProof, String>
where
    S: ApprovalKeyStore + ?Sized,
    T: PairingTerminal,
{
    job_context(&inputs.env).map_err(|refusal| refusal.to_string())?;
    let statement = statement_of(plan).map_err(|error| format!("Refused: {error}."))?;
    let entries = entries_of(plan, &statement).map_err(|error| format!("Refused: {error}."))?;
    let policy = proof_policy(&rule.approval, AGENTS_CONFINED);
    let pairing =
        TerminalPairing::new(inputs.terminal, entries, inputs.trusted.clone(), inputs.now);
    let mut mode = String::new();
    let proof = acquire(
        statement,
        store,
        &pairing,
        &AcquireSettings {
            approver: &inputs.approver,
            policy: &policy,
            env: &inputs.env,
            trusted: &*inputs.trusted,
            pinned_root: rule.pinned_root.as_deref(),
            now: inputs.now,
        },
        &mut |line| mode = line.to_string(),
    )
    .await
    .map_err(|refusal| refusal.to_string())?;
    Ok(AcquiredProof {
        line: proof.line(),
        mode,
    })
}
