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
    PERSON_KEY, PersonInputs, acquire_for_plan, approval_json, entries_of, statement_of,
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

/// A switch plan document whose project does not require confined agents, so the keyring signs.
fn switch_plan(require_confined_agents: bool, pinned_root: Option<&str>) -> Value {
    let approval = ApprovalPolicy {
        require_confined_agents,
        ..ApprovalPolicy::default()
    };
    let mut plan = json!({
        "verb": "switch",
        "key": "dispatch",
        "value": "on",
        "statement": statement_json(&switch_statement()),
    });
    plan[PERSON_KEY] = approval_json(&approval, pinned_root);
    plan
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
        env: HashMap<String, String>,
    ) -> Result<crate::person::AcquiredProof, String> {
        block_on(acquire_for_plan(
            plan,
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
    let plan = switch_plan(true, None);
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
    let mut plan = switch_plan(true, None);
    plan["statement"]["nonce"] = json!("nonce-2");
    assert!(statement_of(&plan).is_err());
    let mut plan = switch_plan(true, None);
    plan["value"] = json!("off");
    assert!(entries_of(&plan, &switch_statement()).is_err());
}

#[test]
fn the_keyring_signs_when_the_project_does_not_require_confined_agents() {
    let world = World::new();
    let proof = world
        .acquire(
            &switch_plan(false, Some(world.root.key_id())),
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
        world.acquire(&switch_plan(false, Some(world.root.key_id())), HashMap::new()),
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
        world.acquire(&json!({}), env),
        Err(
            "Refused: this command runs inside a bongos job (run run-7); a job is never the person."
                .to_string()
        )
    );
}
