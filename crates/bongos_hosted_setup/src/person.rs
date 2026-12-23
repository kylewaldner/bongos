//! The proof of a person for a headless plan, acquired by the person's own command at a terminal
//! (`github set-up`, `github regenerate`, `github switch`) before the plan's apply runs.
//!
//! The plan document of the read mode carries what the command needs beside the statement: the
//! entries the statement's `plan_digest` is of (`plan_files` for a set up or a regeneration, the
//! key and value of a switch), and under [`PERSON_KEY`] the `[approval]` rule of the definitions
//! at the statement's commit and the project's pinned approvers root. [`acquire_for_plan`] rebuilds
//! the statement from the document (refusing one whose fields do not give its signing bytes),
//! then acquires the proof with [`acquire`]. That check is the command's own; the apply checks the
//! signed line again against what it reads from the project, so a document that lies gets a proof
//! the apply refuses.

use std::collections::HashMap;
use std::sync::Arc;

use bongos_approvals::TerminalPairing;
use bongos_approvals::change_pairing::{FileChange, PairingTerminal, PlanEntries, PlanFile};
use bongos_approvals::keys::ApprovalKeyStore;
use bongos_approvals::person_command::{AcquireSettings, acquire, job_context, proof_policy};
use bongos_approvals_model::{ProofMethod, ProofVerb, ProtectedChangeStatement, TrustedApprovers};
use bongos_project_repo::{ApprovalPolicy, ProjectRepo};
use bongos_project_repo_model::checks::WeakerRule;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::apply::{AGENTS_CONFINED, approval_policy_at};

/// The key of the plan document that holds the project's `[approval]` rule and pinned root.
pub const PERSON_KEY: &str = "person";

/// What a person's command got: the signed line to hand to the apply, and its mode line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcquiredProof {
    pub line: String,
    pub mode: String,
}

/// The `[approval]` rule of the definitions at `commit` and the pinned approvers root of `repo`,
/// as the plan document carries them under [`PERSON_KEY`]. A root that cannot be read is `null`;
/// the apply refuses then anyway.
pub(crate) async fn person_context(repo: &ProjectRepo, commit: &str) -> Value {
    let approval = approval_policy_at(repo, commit).await;
    let pinned_root = repo.pinned_approval_root().ok().flatten();
    approval_json(&approval, pinned_root.as_deref())
}

/// The value of [`PERSON_KEY`] for `approval` and `pinned_root`.
pub fn approval_json(approval: &ApprovalPolicy, pinned_root: Option<&str>) -> Value {
    json!({
        "weaker": match approval.weaker {
            WeakerRule::Count => "count",
            WeakerRule::Refuse => "refuse",
        },
        "require_confined_agents": approval.require_confined_agents,
        "paired_key_ids": approval.paired_key_ids,
        "pinned_root": pinned_root,
    })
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
        handoff: None,
        nonce: text(shown, "nonce")?.to_string(),
        method,
    };
    if hex(&statement.signing_bytes()) != text(shown, "signing_bytes_hex")? {
        return Err("the plan's statement does not give the bytes it shows".to_string());
    }
    Ok(statement)
}

/// The entries the statement's `plan_digest` is of, as the document carries them.
pub fn entries_of(
    plan: &Value,
    statement: &ProtectedChangeStatement,
) -> Result<PlanEntries, String> {
    let entries = if statement.verb == ProofVerb::Switch {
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

/// The `[approval]` rule and pinned root under [`PERSON_KEY`]; the strict rule when missing.
pub fn approval_of(plan: &Value) -> (ApprovalPolicy, Option<String>) {
    let person = &plan[PERSON_KEY];
    let mut approval = ApprovalPolicy::strict();
    if person["weaker"] == "refuse" {
        approval.weaker = WeakerRule::Refuse;
    }
    if person["require_confined_agents"] == false {
        approval.require_confined_agents = false;
    }
    approval.paired_key_ids = person["paired_key_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let pinned_root = person["pinned_root"].as_str().map(str::to_string);
    (approval, pinned_root)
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

/// Acquires the proof of a person for the statement of `plan`: refuses a process inside a job
/// first, then signs with the keyring or pairs through the terminal, as [`acquire`] decides. Agents
/// count as unconfined, as they do in the apply. Writes nothing.
pub async fn acquire_for_plan<S, T>(
    plan: &Value,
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
    let (approval, pinned_root) = approval_of(plan);
    let policy = proof_policy(&approval, AGENTS_CONFINED);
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
            pinned_root: pinned_root.as_deref(),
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
