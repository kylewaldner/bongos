//! Acquiring a person's proof in a person's command, with fake key stores and pairing.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bongos_approvals_model::{
    FixedApprovers, FixedKey, Method, ProofMethod, ProofPolicy, ProofVerb,
    ProtectedChangeStatement, SignedProtectedChange, sign_protected_change_with,
};
use bongos_project_repo::ApprovalPolicy;
use chrono::{DateTime, Utc};
use futures::FutureExt as _;
use futures::executor::block_on;
use futures::future::BoxFuture;

use crate::keys::{ApprovalKeyStore, FakeKeyStore, KeyPair, KeyStoreError};
use crate::person_command::{
    AcquireSettings, AcquiredMode, NoPairing, PairingError, PairingFallback, PersonCommandRefusal,
    RUN_MARKERS, SignedProof, acquire, proof_policy,
};
use crate::window::{ProcessKind, SharedKeyStore, process_signer};

const APPROVER: &str = "alice";

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000, 0).expect("a valid timestamp")
}

/// A [`FakeKeyStore`] that counts every call made to it.
#[derive(Default)]
struct CountingStore {
    inner: FakeKeyStore,
    calls: AtomicUsize,
}

impl CountingStore {
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl ApprovalKeyStore for CountingStore {
    fn load(&self, approver: &str) -> BoxFuture<'static, Result<Option<KeyPair>, KeyStoreError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.load(approver)
    }

    fn create(&self, approver: &str) -> BoxFuture<'static, Result<KeyPair, KeyStoreError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.create(approver)
    }

    fn method(&self) -> Method {
        self.inner.method()
    }
}

/// Another machine's key signing whatever it is asked to, counting the requests.
struct FakePairing {
    key: KeyPair,
    asked: AtomicUsize,
}

impl FakePairing {
    fn new() -> Self {
        FakePairing {
            key: KeyPair::generate().unwrap(),
            asked: AtomicUsize::new(0),
        }
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

impl PairingFallback for FakePairing {
    fn pair(
        &self,
        statement: &ProtectedChangeStatement,
    ) -> BoxFuture<'static, Result<SignedProtectedChange, PairingError>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let signed = sign_protected_change_with(self.key.pkcs8(), statement.clone())
            .map_err(|error| PairingError::Failed(error.to_string()));
        futures::future::ready(signed).boxed()
    }
}

/// A pairing whose response is cut off.
struct BrokenPairing;

impl PairingFallback for BrokenPairing {
    fn pair(
        &self,
        _statement: &ProtectedChangeStatement,
    ) -> BoxFuture<'static, Result<SignedProtectedChange, PairingError>> {
        futures::future::ready(Err(PairingError::Failed("the response is cut off".into()))).boxed()
    }
}

/// This machine with a key of [`APPROVER`] (unless `with_key` is false), another machine that
/// pairs, and the chain that trusts both under a pinned root.
struct World {
    store: CountingStore,
    pairing: FakePairing,
    root: KeyPair,
    trusted: FixedApprovers,
}

impl World {
    fn new(with_key: bool) -> Self {
        let store = CountingStore::default();
        let pairing = FakePairing::new();
        let root = KeyPair::generate().unwrap();
        let mut keys = vec![
            FixedKey::trusted("root", root.public_key().to_vec()),
            FixedKey::trusted("bob", pairing.key.public_key().to_vec()),
        ];
        if with_key {
            let key = block_on(store.inner.create(APPROVER)).unwrap();
            keys.push(FixedKey::trusted(APPROVER, key.public_key().to_vec()));
        }
        World {
            store,
            pairing,
            root,
            trusted: FixedApprovers::new(keys),
        }
    }

    fn local_key_id(&self) -> String {
        block_on(self.store.inner.load(APPROVER))
            .unwrap()
            .unwrap()
            .key_id()
            .to_string()
    }

    fn acquire_with(
        &self,
        statement: ProtectedChangeStatement,
        pairing: &dyn PairingFallback,
        policy: &ProofPolicy,
        env: &HashMap<String, String>,
    ) -> (Result<SignedProof, PersonCommandRefusal>, Vec<String>) {
        let mut lines = Vec::new();
        let settings = AcquireSettings {
            approver: APPROVER,
            policy,
            env,
            trusted: &self.trusted,
            pinned_root: Some(self.root.key_id()),
            now: now(),
        };
        let result = block_on(acquire(
            statement,
            &self.store,
            pairing,
            &settings,
            &mut |line| lines.push(line.to_string()),
        ));
        (result, lines)
    }

    fn acquire(
        &self,
        policy: &ProofPolicy,
    ) -> (Result<SignedProof, PersonCommandRefusal>, Vec<String>) {
        self.acquire_with(statement("nonce-1"), &self.pairing, policy, &HashMap::new())
    }
}

fn statement(nonce: &str) -> ProtectedChangeStatement {
    ProtectedChangeStatement {
        project_id: "project-1".into(),
        verb: ProofVerb::Enable,
        definitions_commit: "c0ffee".into(),
        plan_digest: "plan".into(),
        before_digest: "before".into(),
        handoff: None,
        nonce: nonce.into(),
        method: ProofMethod::Keyring,
    }
}

/// The shipped `[approval]` defaults (nothing set), with agents confined or not.
fn defaults(agents_confined: bool) -> ProofPolicy {
    proof_policy(&ApprovalPolicy::default(), agents_confined)
}

fn not_requiring_confined(paired_key_ids: Vec<String>) -> ProofPolicy {
    proof_policy(
        &ApprovalPolicy {
            require_confined_agents: false,
            paired_key_ids,
            ..ApprovalPolicy::default()
        },
        false,
    )
}

fn refusing(policy: ProofPolicy) -> ProofPolicy {
    ProofPolicy {
        weaker: bongos_approvals_model::WeakerRule::Refuse,
        ..policy
    }
}

const WEAKER_REFUSED: &str =
    "Refused: this project refuses weaker proofs ([approval] weaker = \"refuse\").";

#[test]
fn person_command_confined_keyring_gives_verified() {
    let world = World::new(true);
    let (result, lines) = world.acquire(&defaults(true));
    let proof = result.unwrap();
    assert_eq!(proof.mode(), AcquiredMode::Verified);
    assert_eq!(proof.statement().method, ProofMethod::Keyring);
    assert_eq!(proof.key_id(), world.local_key_id());
    assert_eq!(lines, ["proof: keyring key of alice (verified)"]);
    assert_eq!(world.pairing.asked(), 0);
}

#[test]
fn person_command_unconfined_defaults_do_not_touch_the_keyring_and_ask_the_fallback() {
    let world = World::new(true);
    // Nothing set: `require_confined_agents` is missing, so it is required.
    assert!(defaults(false).require_confined_agents);
    let paired = proof_policy(
        &ApprovalPolicy {
            paired_key_ids: vec![world.pairing.key.key_id().to_string()],
            ..ApprovalPolicy::default()
        },
        false,
    );
    let (result, lines) = world.acquire(&paired);
    let proof = result.unwrap();
    assert_eq!(world.store.calls(), 0);
    assert_eq!(world.pairing.asked(), 1);
    assert_eq!(proof.mode(), AcquiredMode::Paired);
    assert_eq!(proof.statement().method, ProofMethod::Paired);
    assert_eq!(lines, ["proof: weaker (paired from another machine)"]);

    // The shipped defaults list no paired key, so the paired line is refused, naming the key.
    let (result, lines) = world.acquire(&defaults(false));
    assert_eq!(
        result.unwrap_err().to_string(),
        format!(
            "Refused: agents are unconfined and key {} is not in this project's paired keys \
             ([approval] paired_key_ids).",
            world.pairing.key.key_id()
        )
    );
    assert!(lines.is_empty());
    assert_eq!(world.store.calls(), 0);
}

#[test]
fn person_command_not_requiring_confined_agents_signs_as_weaker() {
    let world = World::new(true);
    let (result, lines) = world.acquire(&not_requiring_confined(Vec::new()));
    let proof = result.unwrap();
    assert_eq!(proof.mode(), AcquiredMode::KeyringWeaker);
    assert_eq!(proof.key_id(), world.local_key_id());
    assert_eq!(
        lines,
        ["proof: weaker (unconfined agents can reach the key; require_confined_agents = false)"]
    );
    assert_eq!(world.pairing.asked(), 0);
}

#[test]
fn person_command_unavailable_store_asks_the_fallback() {
    let world = World::new(true);
    world.store.inner.set_unavailable(true);
    let (result, lines) = world.acquire(&defaults(true));
    let proof = result.unwrap();
    assert_eq!(world.pairing.asked(), 1);
    assert_eq!(proof.mode(), AcquiredMode::Paired);
    assert_eq!(proof.key_id(), world.pairing.key.key_id());
    assert_eq!(lines, ["proof: weaker (paired from another machine)"]);
}

#[test]
fn person_command_no_pairing_refuses_with_the_d6_text() {
    let world = World::new(true);
    let env = HashMap::new();
    let (result, lines) =
        world.acquire_with(statement("nonce-1"), &NoPairing, &defaults(false), &env);
    assert_eq!(
        result.unwrap_err().to_string(),
        "Refused: no proof of a person (keyring key not unlocked; terminal and socket access are \
         not proof)."
    );
    assert!(lines.is_empty());

    world.store.inner.set_unavailable(true);
    let (result, lines) =
        world.acquire_with(statement("nonce-1"), &NoPairing, &defaults(true), &env);
    assert_eq!(
        result.unwrap_err().to_string(),
        "Refused: no proof of a person (no key store on this machine and no terminal to pair \
         from)."
    );
    assert!(lines.is_empty());
}

#[test]
fn person_command_run_marker_refuses_before_the_store_is_touched() {
    let world = World::new(true);
    for marker in RUN_MARKERS {
        let env = HashMap::from([(marker.to_string(), "run-7".to_string())]);
        for policy in [defaults(true), defaults(false)] {
            let (result, lines) =
                world.acquire_with(statement("nonce-1"), &world.pairing, &policy, &env);
            assert_eq!(
                result.unwrap_err().to_string(),
                "Refused: this command runs inside a bongos job (run run-7); a job is never the \
                 person.",
                "{marker}"
            );
            assert!(lines.is_empty());
        }
    }
    assert_eq!(world.store.calls(), 0);
    assert_eq!(world.pairing.asked(), 0);
}

#[test]
fn person_command_engine_host_kind_has_no_signer() {
    let root = tempfile::TempDir::new().unwrap();
    let store: SharedKeyStore = Arc::new(FakeKeyStore::new());
    assert!(process_signer(ProcessKind::Headless, store.clone(), root.path()).is_none());
    assert!(process_signer(ProcessKind::PersonCommand, store.clone(), root.path()).is_none());
    assert!(process_signer(ProcessKind::Window, store, root.path()).is_some());
}

#[test]
fn person_command_missing_key_refuses_naming_it_and_makes_none() {
    let world = World::new(false);
    let (result, lines) = world.acquire(&defaults(true));
    let text = result.unwrap_err().to_string();
    assert!(text.starts_with("Refused: no proof of a person"), "{text}");
    assert!(text.contains("approval key of alice"), "{text}");
    assert!(lines.is_empty());
    assert_eq!(world.store.inner.created(), 0);
    assert!(world.store.inner.is_empty());
    assert_eq!(world.pairing.asked(), 0);
}

#[test]
fn person_command_keyring_error_never_gives_an_unsigned_proof() {
    let world = World::new(true);
    world.store.inner.set_unavailable(true);
    let env = HashMap::new();
    for pairing in [&NoPairing as &dyn PairingFallback, &BrokenPairing] {
        let (result, lines) =
            world.acquire_with(statement("nonce-1"), pairing, &defaults(true), &env);
        assert!(result.unwrap_err().to_string().starts_with("Refused: "));
        assert!(lines.is_empty());
    }
}

#[test]
fn person_command_weaker_refuse_refuses_both_weaker_modes() {
    let world = World::new(true);
    let paired = world.pairing.key.key_id().to_string();
    // The keyring while agents are unconfined: refused before the store is touched.
    let (result, lines) = world.acquire(&refusing(not_requiring_confined(Vec::new())));
    assert_eq!(result.unwrap_err().to_string(), WEAKER_REFUSED);
    assert!(lines.is_empty());
    assert_eq!(world.store.calls(), 0);
    // Pairing, whether the keyring is refused or unavailable.
    let listed = proof_policy(
        &ApprovalPolicy {
            paired_key_ids: vec![paired],
            ..ApprovalPolicy::default()
        },
        false,
    );
    let (result, _) = world.acquire(&refusing(listed));
    assert_eq!(result.unwrap_err().to_string(), WEAKER_REFUSED);
    world.store.inner.set_unavailable(true);
    let (result, _) = world.acquire(&refusing(defaults(true)));
    assert_eq!(result.unwrap_err().to_string(), WEAKER_REFUSED);
    assert_eq!(world.pairing.asked(), 0);
}

#[test]
fn person_command_two_acquires_sign_their_own_statements() {
    let world = World::new(true);
    let env = HashMap::new();
    let (first, _) =
        world.acquire_with(statement("nonce-1"), &world.pairing, &defaults(true), &env);
    let (second, _) =
        world.acquire_with(statement("nonce-2"), &world.pairing, &defaults(true), &env);
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_eq!(first.statement().nonce, "nonce-1");
    assert_eq!(second.statement().nonce, "nonce-2");
    assert_ne!(first.line(), second.line());
}
