//! The proof a person's command acquires for a plan document, with a fake key store and terminal.

use std::collections::HashMap;
use std::sync::Arc;

use bongos_approvals::PairingTerminal;
use bongos_approvals::change_pairing::PlanEntries;
use bongos_approvals::keys::{ApprovalKeyStore, FakeKeyStore, KeyPair};
use bongos_approvals_model::{
    FixedApprovers, FixedKey, ProofMethod, ProofVerb, ProtectedChangeStatement,
    SignedProtectedChange, before_switch_digest,
};
use bongos_project_repo::ApprovalPolicy;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use smol::block_on;

use crate::person::{
    PersonInputs, ProjectRule, acquire_for_plan, checked_plan, entries_of, rule_for, statement_of,
};
use crate::plan::statement_json;

const APPROVER: &str = "alice";

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000, 0).expect("a valid timestamp")
}

/// A terminal with no person at it.
struct NoPerson;

impl PairingTerminal for NoPerson {
    fn is_interactive(&self) -> bool {
        false
    }

    fn print(&self, _line: &str) {}

    fn read_line(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>> {
        Box::pin(std::future::ready(None))
    }
}

fn switch_statement() -> ProtectedChangeStatement {
    ProtectedChangeStatement {
        project_id: "p1".into(),
        verb: ProofVerb::Switch,
        definitions_commit: "c0ffee".into(),
        plan_digest: PlanEntries::Switch {
            key: "dispatch".into(),
            on: true,
        }
        .digest(),
        before_digest: before_switch_digest(Some("[switches]\n")),
        handoff: None,
        nonce: "nonce-1".into(),
        method: ProofMethod::Keyring,
    }
}

/// A switch plan document.
fn switch_plan() -> Value {
    json!({
        "verb": "switch",
        "key": "dispatch",
        "value": "on",
        "statement": statement_json(&switch_statement()),
    })
}

/// The project's rule: whether it requires confined agents, and its pinned root.
fn rule(require_confined_agents: bool, pinned_root: Option<&str>) -> ProjectRule {
    ProjectRule {
        approval: ApprovalPolicy {
            require_confined_agents,
            ..ApprovalPolicy::default()
        },
        pinned_root: pinned_root.map(str::to_string),
    }
}

struct World {
    store: FakeKeyStore,
    trusted: Arc<FixedApprovers>,
    root: KeyPair,
}

impl World {
    fn new() -> Self {
        let store = FakeKeyStore::new();
        let key: KeyPair = block_on(store.create(APPROVER)).unwrap();
        let root = KeyPair::generate().unwrap();
        let trusted = Arc::new(FixedApprovers::new(vec![
            FixedKey::trusted("root", root.public_key().to_vec()),
            FixedKey::trusted(APPROVER, key.public_key().to_vec()),
        ]));
        World {
            store,
            trusted,
            root,
        }
    }

    fn acquire(
        &self,
        plan: &Value,
        rule: &ProjectRule,
        env: HashMap<String, String>,
    ) -> Result<crate::person::AcquiredProof, String> {
        block_on(acquire_for_plan(
            plan,
            rule,
            &self.store,
            PersonInputs {
                terminal: Arc::new(NoPerson),
                trusted: self.trusted.clone(),
                approver: APPROVER.to_string(),
                env,
                now: now(),
            },
        ))
    }
}

#[test]
fn a_plan_document_gives_back_its_statement() {
    let plan = switch_plan();
    assert_eq!(statement_of(&plan), Ok(switch_statement()));
    let entries = entries_of(&plan, &switch_statement()).unwrap();
    assert_eq!(
        entries,
        PlanEntries::Switch {
            key: "dispatch".into(),
            on: true
        }
    );
}

#[test]
fn a_document_whose_fields_do_not_give_its_bytes_is_refused() {
    let mut plan = switch_plan();
    plan["statement"]["nonce"] = json!("nonce-2");
    assert!(statement_of(&plan).is_err());
    let mut plan = switch_plan();
    plan["value"] = json!("off");
    assert!(entries_of(&plan, &switch_statement()).is_err());
}

#[test]
fn the_keyring_signs_when_the_project_does_not_require_confined_agents() {
    let world = World::new();
    let proof = world
        .acquire(
            &switch_plan(),
            &rule(false, Some(world.root.key_id())),
            HashMap::new(),
        )
        .unwrap();
    assert_eq!(
        proof.mode,
        "proof: weaker (unconfined agents can reach the key; require_confined_agents = false)"
    );
    let signed = SignedProtectedChange::from_line(&proof.line).unwrap();
    assert_eq!(signed.statement, switch_statement());
}

#[test]
fn with_no_key_store_and_no_terminal_nothing_is_signed() {
    let world = World::new();
    world.store.set_unavailable(true);
    assert_eq!(
        world.acquire(
            &switch_plan(),
            &rule(false, Some(world.root.key_id())),
            HashMap::new()
        ),
        Err(
            "Refused: no proof of a person (no key store on this machine and no terminal to pair from)."
                .to_string()
        )
    );
}

#[test]
fn a_run_marker_is_refused_before_the_plan_is_read() {
    let world = World::new();
    let env = HashMap::from([("BONGOS_RUN_ID".to_string(), "run-7".to_string())]);
    assert_eq!(
        world.acquire(&json!({}), &rule(false, None), env.clone()),
        Err(INSIDE_JOB.to_string())
    );
    // The process's own check comes before the plan text is even parsed.
    assert_eq!(
        checked_plan("not a plan", &env).map(|_| ()),
        Err(INSIDE_JOB.to_string())
    );
}

const INSIDE_JOB: &str =
    "Refused: this command runs inside a bongos job (run run-7); a job is never the person.";

#[test]
fn a_forged_person_block_does_not_unlock_the_keyring() {
    let world = World::new();
    // A document that claims the project lets the keyring sign under its own root.
    let mut plan = switch_plan();
    plan["person"] = json!({
        "weaker": "count",
        "require_confined_agents": false,
        "paired_key_ids": [],
        "pinned_root": world.root.key_id(),
    });
    // The project itself requires confined agents: the keyring is never asked.
    assert_eq!(
        world.acquire(
            &plan,
            &rule(true, Some(world.root.key_id())),
            HashMap::new()
        ),
        Err(
            "Refused: no proof of a person (keyring key not unlocked; terminal and socket access are not proof)."
                .to_string()
        )
    );
}

#[test]
fn the_rule_is_the_projects_for_its_definitions_now() {
    let statement = switch_statement();
    let strict = ApprovalPolicy::strict();
    assert_eq!(
        rule_for(
            &statement,
            "p1",
            "c0ffee",
            strict.clone(),
            Some("root".into())
        ),
        Ok(ProjectRule {
            approval: strict.clone(),
            pinned_root: Some("root".into()),
        })
    );
    assert_eq!(
        rule_for(&statement, "p2", "c0ffee", strict.clone(), None),
        Err("Refused: the plan's statement is of project p1, not p2.".to_string())
    );
    assert_eq!(
        rule_for(&statement, "p1", "beef", strict, None),
        Err("Refused: the plan is not of the project's definitions now; plan again.".to_string())
    );
}

#[test]
fn a_plan_with_no_marker_gives_its_statement() {
    let (plan, statement) = checked_plan(&switch_plan().to_string(), &HashMap::new()).unwrap();
    assert_eq!(plan, switch_plan());
    assert_eq!(statement, switch_statement());
}

/// A hand over plan document as the engine host's `statement` answers it.
fn hand_over_plan() -> (ProtectedChangeStatement, Value) {
    let entries = PlanEntries::Handoff {
        direction: "to-github".into(),
        next_handoff: 2,
        remote: "origin".into(),
    };
    let statement = ProtectedChangeStatement {
        verb: ProofVerb::HandOver,
        plan_digest: entries.digest(),
        handoff: Some(2),
        ..switch_statement()
    };
    let mut shown = statement_json(&statement);
    shown["handoff"] = json!(2);
    let plan = json!({
        "direction": "to-github",
        "remote": "origin",
        "statement": shown,
    });
    (statement, plan)
}

#[test]
fn a_hand_over_document_gives_back_its_statement_and_entries() {
    let (statement, plan) = hand_over_plan();
    assert_eq!(statement_of(&plan), Ok(statement.clone()));
    assert_eq!(
        entries_of(&plan, &statement),
        Ok(PlanEntries::Handoff {
            direction: "to-github".into(),
            next_handoff: 2,
            remote: "origin".into(),
        })
    );
    let mut other = plan.clone();
    other["remote"] = json!("elsewhere");
    assert!(entries_of(&other, &statement).is_err());
    let mut other = plan;
    other["statement"]["handoff"] = json!(3);
    assert!(statement_of(&other).is_err());
}
