//! The engine host's handoff `statement` and `run`, against a local bare remote, with the slots
//! on a fixed clock.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use bongos_approvals::PairingTerminal;
use bongos_approvals::change_pairing::{
    AnyPairingRequest, PlanEntries, TerminalPairing, confirm_change_request, read_any_request,
};
use bongos_approvals::keys::{ApprovalKeyStore as _, FakeKeyStore};
use bongos_approvals::person_command::{AcquireSettings, acquire, proof_policy};
use bongos_approvals_model::{
    ApproverState, FixedApprovers, FixedKey, LandingState, ProofPolicy, ProtectedChangeStatement,
    RowState, UnverifiedReason, WeakerReason, WeakerRule, generate_pkcs8, key_id,
    plan_handoff_digest, public_key, sign_protected_change_with, verify_person_proof,
};
use bongos_engine_cli::lanes_cli::{
    CheckoutInfo, CliCommand, Machine as EnvMachine, PersonProof, ProjectRef, ProofFailure,
    ReadOutput, RequestError, Session, StartFailure, Writer, WriterInfo, execute,
};
use bongos_project_repo::{
    ApprovalBasis, ChangeFilter, ChangeRow, ChangeState, Identity, PushFailure,
};
use bongos_project_repo_model::authority::{GITHUB, LOCAL, RecordKey};
use bongos_work_model::commands::Context as WorkContext;
use futures::StreamExt as _;
use gpui::TestAppContext;
use serde_json::Value;

use crate::commands::{Direction, Handoffs as _, RealHandoffs};
use crate::handoff::HandoffConfig;
use crate::handoff_tests::{Local, Remote, seed_main};
use crate::handoff_to_local_tests::open_github;
use crate::headless::{
    LoadTrust, NO_STATEMENT, Outstanding, StatementRequest, StatementSlots, Trust, run, statement,
};
use crate::landing_tests::{TestTimer, fixture_definitions, now};
use bongos_approvals_model::ProofMethod;

const PROJECT: &str = "project-1";
const LIFETIME: u64 = 900;

fn request(dry_run: bool) -> StatementRequest {
    StatementRequest {
        direction: Direction::ToGithub,
        dry_run,
        method: ProofMethod::Keyring,
    }
}

/// Slots on the fixture's lock clock.
fn slots_of(local: &Local) -> Arc<StatementSlots> {
    Arc::new(StatementSlots::new(local.clock.clone()))
}

async fn ask(
    local: &Local,
    remote: &Remote,
    slots: &Arc<StatementSlots>,
    connection: u64,
    dry_run: bool,
    cx: &TestAppContext,
) -> anyhow::Result<Value> {
    statement(
        local.config(remote, cx),
        "local".to_string(),
        request(dry_run),
        slots.clone(),
        connection,
        LIFETIME,
    )
    .await
}

fn nonce_of(answer: &Value) -> String {
    answer["statement"]["nonce"]
        .as_str()
        .expect("a nonce")
        .to_string()
}

fn kept_nonce(slots: &StatementSlots, connection: u64) -> Option<String> {
    slots
        .outstanding(PROJECT, connection)
        .map(|outstanding| outstanding.statement.nonce)
}

// A dry run answers the plan, writes nothing and keeps no nonce.
#[gpui::test]
async fn a_dry_run_plans_and_keeps_no_nonce(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    let slots = slots_of(&local);
    let refs = remote.refs();

    let answer = ask(&local, &remote, &slots, 1, true, cx).await.unwrap();

    assert_eq!(answer["dry_run"], Value::Bool(true));
    let plan = answer["plan"].as_str().unwrap();
    assert!(plan.starts_with("Dry run: nothing was written"), "{plan}");
    assert!(plan.contains("(handoff 0 to 1)"), "{plan}");
    assert!(answer.get("statement").is_none(), "{answer}");
    assert_eq!(slots.outstanding_count(), 0);
    assert_eq!(kept_nonce(&slots, 1), None);
    assert_eq!(remote.refs(), refs);
}

// First use: a remote with no state is planned as created at handoff N+1, and the statement
// names that handoff, the plan's digest and a fresh 128-bit nonce.
#[gpui::test]
async fn first_use_says_the_remote_state_is_created_at_the_next_handoff(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let local = Local::open(&remote, "engine-a").await;
    let slots = slots_of(&local);
    assert!(remote.refs().is_empty());

    let answer = ask(&local, &remote, &slots, 1, false, cx).await.unwrap();

    let plan = answer["plan"].as_str().unwrap();
    assert!(
        plan.contains("The remote holds no state yet: it is created at handoff 1"),
        "{plan}"
    );
    let statement = &answer["statement"];
    assert_eq!(statement["verb"], "hand-over");
    assert_eq!(statement["handoff"], 1);
    assert_eq!(statement["project_id"], PROJECT);
    assert_eq!(
        statement["plan_digest"].as_str().unwrap(),
        plan_handoff_digest("to-github", 1, &remote.url())
    );
    let nonce = nonce_of(&answer);
    assert_eq!(nonce.len(), 32);
    assert!(nonce.chars().all(|c| c.is_ascii_hexdigit()), "{nonce}");
    assert_eq!(answer["expires_in_seconds"], LIFETIME);
    let kept = slots.outstanding(PROJECT, 1).expect("kept");
    assert_eq!(kept.statement.nonce, nonce);
    assert_eq!(kept.statement.handoff, Some(1));
    assert!(remote.refs().is_empty(), "nothing is written to the remote");
}

// A lane in the middle of a job refuses the statement, naming the lane and where it runs.
#[gpui::test]
async fn a_lane_mid_job_refuses_naming_it(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    let slots = slots_of(&local);
    local
        .activity
        .0
        .lock()
        .push("lanes: lane-2 runs job build-14 on engine host-b".to_string());

    let error = ask(&local, &remote, &slots, 1, false, cx)
        .await
        .unwrap_err()
        .to_string();

    assert!(
        error.starts_with("Not handed over: lanes are in the middle"),
        "{error}"
    );
    assert!(
        error.contains("lane-2") && error.contains("host-b"),
        "{error}"
    );
    assert_eq!(slots.outstanding_count(), 0);
    assert!(remote.bongos_refs().is_empty());
}

// Another engine's handoff lock refuses the statement with its holder and its age as this
// engine sees it.
#[gpui::test]
async fn another_engines_lock_refuses_with_holder_and_age(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    let slots = slots_of(&local);
    remote.put_lock("engine-b", 1);

    let first = ask(&local, &remote, &slots, 1, false, cx)
        .await
        .unwrap_err()
        .to_string();
    assert!(first.contains("engine engine-b"), "{first}");
    assert!(first.contains("0 s old"), "{first}");

    local.clock.advance(Duration::from_secs(90));
    let later = ask(&local, &remote, &slots, 1, false, cx)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        later.starts_with("Not handed over: engine engine-b"),
        "{later}"
    );
    assert!(later.contains("90 s old"), "{later}");
    assert_eq!(slots.outstanding_count(), 0);
}

// A second statement on another connection leaves the first usable; a new one on the same
// connection replaces only that connection's own.
#[gpui::test]
async fn a_statement_on_another_connection_leaves_the_first_usable(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    let slots = slots_of(&local);

    let first = nonce_of(&ask(&local, &remote, &slots, 1, false, cx).await.unwrap());
    let second = nonce_of(&ask(&local, &remote, &slots, 2, false, cx).await.unwrap());
    assert_ne!(first, second);
    assert_eq!(kept_nonce(&slots, 1), Some(first.clone()));
    assert_eq!(kept_nonce(&slots, 2), Some(second.clone()));

    let again = nonce_of(&ask(&local, &remote, &slots, 1, false, cx).await.unwrap());
    assert_ne!(again, first);
    assert_eq!(kept_nonce(&slots, 1), Some(again));
    assert_eq!(kept_nonce(&slots, 2), Some(second));
    assert_eq!(slots.outstanding_count(), 2);

    // A dry run on a connection leaves its statement alone.
    ask(&local, &remote, &slots, 2, true, cx).await.unwrap();
    assert_eq!(slots.outstanding_count(), 2);
}

// However many statements other connections ask for, the person's connection keeps its own.
#[gpui::test]
async fn statements_on_other_connections_never_take_the_persons_slot(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    let slots = slots_of(&local);
    let person = 7;

    let own = nonce_of(
        &ask(&local, &remote, &slots, person, false, cx)
            .await
            .unwrap(),
    );
    let mut nonces = HashSet::from([own.clone()]);
    for job in 100..120 {
        let nonce = nonce_of(&ask(&local, &remote, &slots, job, false, cx).await.unwrap());
        assert!(nonces.insert(nonce), "every nonce is fresh");
    }

    assert_eq!(kept_nonce(&slots, person), Some(own));
    assert_eq!(slots.outstanding_count(), 21);
}

// A closed connection drops its statement; an expired one is dropped on the fixed clock; a
// connection that closes while its statement is planned keeps nothing.
#[gpui::test]
async fn a_closed_connection_or_an_expired_nonce_drops_it(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    let slots = slots_of(&local);

    ask(&local, &remote, &slots, 1, false, cx).await.unwrap();
    let second = nonce_of(&ask(&local, &remote, &slots, 2, false, cx).await.unwrap());
    slots.connection_closed(PROJECT, 1);
    assert_eq!(kept_nonce(&slots, 1), None);
    assert_eq!(kept_nonce(&slots, 2), Some(second.clone()));

    local.clock.advance(Duration::from_secs(LIFETIME - 1));
    assert_eq!(kept_nonce(&slots, 2), Some(second));
    local.clock.advance(Duration::from_secs(1));
    assert_eq!(kept_nonce(&slots, 2), None);
    assert_eq!(slots.outstanding_count(), 0);

    // Closed while planning: the slot was taken when the statement was asked, so the close
    // drops it and the finished plan is not kept.
    let planning = statement(
        local.config(&remote, cx),
        "local".to_string(),
        request(false),
        slots.clone(),
        3,
        LIFETIME,
    );
    slots.connection_closed(PROJECT, 3);
    let error = planning.await.unwrap_err().to_string();
    assert!(error.contains("dropped while it was planned"), "{error}");
    assert_eq!(slots.outstanding_count(), 0);
}

// A remote that cannot be reached while planning refuses with the reason and keeps no nonce.
#[gpui::test]
async fn an_unreachable_remote_refuses_and_keeps_no_nonce(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let local = Local::open(&remote, "engine-a").await;
    let slots = slots_of(&local);
    let mut config = local.config(&remote, cx);
    let missing = remote.root.path().join("missing.git");
    config.remote = missing.to_string_lossy().to_string();

    let error = statement(
        config,
        "local".to_string(),
        request(false),
        slots.clone(),
        1,
        LIFETIME,
    )
    .await
    .unwrap_err()
    .to_string();

    assert!(
        error.starts_with("Hand over authority: the remote"),
        "{error}"
    );
    assert!(error.contains("cannot be reached"), "{error}");
    assert_eq!(slots.outstanding_count(), 0);
    assert_eq!(kept_nonce(&slots, 1), None);
}

// A direction the authority does not hand over to is refused as the window refuses it.
#[gpui::test]
async fn the_other_direction_is_refused(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let local = Local::open(&remote, "engine-a").await;
    let slots = slots_of(&local);
    let to_local = StatementRequest {
        direction: Direction::ToLocal,
        ..request(false)
    };

    let error = statement(
        local.config(&remote, cx),
        "local".to_string(),
        to_local,
        slots.clone(),
        1,
        LIFETIME,
    )
    .await
    .unwrap_err()
    .to_string();

    assert!(
        error.starts_with("Not handed over: this project's authority is `local`"),
        "{error}"
    );
    assert_eq!(slots.outstanding_count(), 0);
}

/// The approvers chain of the machine: a root, the person's key (listed in the project's
/// `paired_key_ids`) and a key a job minted into the chain (not listed). Private keys stay in the
/// test; the run is given the public chain and the pinned root only.
#[derive(Clone)]
struct Keys {
    person: Vec<u8>,
    minted: Vec<u8>,
    trusted: FixedApprovers,
    root_id: String,
}

impl Keys {
    fn new() -> Self {
        Keys::with_person(generate_pkcs8().unwrap())
    }

    /// The chain with `person` (a PKCS#8 key made elsewhere) as the person's key.
    fn with_person(person: Vec<u8>) -> Self {
        let root = generate_pkcs8().unwrap();
        let minted = generate_pkcs8().unwrap();
        let trusted = FixedApprovers::new(vec![
            FixedKey::trusted("root", public_key(&root).unwrap()),
            FixedKey::trusted("alice", public_key(&person).unwrap()),
            FixedKey::trusted("mallory", public_key(&minted).unwrap()),
        ]);
        Keys {
            root_id: key_id(&public_key(&root).unwrap()),
            person,
            minted,
            trusted,
        }
    }

    fn id(key: &[u8]) -> String {
        key_id(&public_key(key).unwrap())
    }

    fn trust(&self) -> LoadTrust {
        let approvers = Arc::new(self.trusted.clone());
        let pinned_root = Some(self.root_id.clone());
        Box::new(move |_repo| {
            Ok(Trust {
                approvers,
                pinned_root,
            })
        })
    }
}

fn sign(key: &[u8], statement: &ProtectedChangeStatement) -> String {
    sign_protected_change_with(key, statement.clone())
        .unwrap()
        .to_line()
}

/// Pushes the project's first main with `paired` in `[approval] paired_key_ids`; the remote holds
/// no state yet.
async fn seed_main_paired(remote: &Remote, paired: &str) {
    let seed = remote.root.path().join("seed");
    for (path, text) in fixture_definitions() {
        let text = if path == "project.toml" {
            format!("{text}\n[approval]\npaired_key_ids = [\"{paired}\"]\n")
        } else {
            text
        };
        let path = seed.join("definitions").join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    remote.git.init_repo(&seed, "main").await.unwrap();
    remote
        .git
        .commit_all(&seed, "create", &Identity::default())
        .await
        .unwrap();
    remote
        .git
        .run(
            &seed,
            &["push", "-q", &remote.url(), "main:refs/heads/main"],
        )
        .await
        .unwrap();
}

/// One engine's project under the local authority, the person's key paired, and its slots.
struct World {
    remote: Remote,
    local: Local,
    keys: Keys,
    slots: Arc<StatementSlots>,
}

impl World {
    async fn new() -> World {
        World::with_keys(Keys::new()).await
    }

    async fn with_keys(keys: Keys) -> World {
        let remote = Remote::new();
        seed_main_paired(&remote, &Keys::id(&keys.person)).await;
        let local = Local::open(&remote, "engine-a").await;
        // As in the engine host: the approvals of the machine's chain, the project's pinned
        // root, and no approval signer (the host never holds a person's key).
        local
            .repo
            .set_approval_verifiers(Arc::new(keys.trusted.clone()));
        local
            .repo
            .pin_approval_root_for_test(&keys.root_id)
            .unwrap();
        local.repo.set_approval_signer(None);
        let slots = slots_of(&local);
        World {
            remote,
            local,
            keys,
            slots,
        }
    }

    fn config(&self, cx: &TestAppContext) -> HandoffConfig {
        self.local.config(&self.remote, cx)
    }

    /// Asks for the statement of a handoff from `system` on `connection` and answers what the
    /// connection now holds.
    async fn statement(
        &self,
        system: &str,
        connection: u64,
        cx: &TestAppContext,
    ) -> (Value, Outstanding) {
        let direction = Direction::from_system(system).unwrap();
        let answer = statement(
            self.config(cx),
            system.to_string(),
            StatementRequest {
                direction,
                dry_run: false,
                method: ProofMethod::Paired,
            },
            self.slots.clone(),
            connection,
            LIFETIME,
        )
        .await
        .unwrap();
        let kept = self.slots.outstanding(PROJECT, connection).expect("kept");
        (answer, kept)
    }

    async fn run_with(
        &self,
        config: HandoffConfig,
        system: &str,
        connection: u64,
        line: &str,
    ) -> anyhow::Result<Value> {
        run(
            config,
            system.to_string(),
            line.to_string(),
            self.slots.clone(),
            connection,
            self.keys.trust(),
        )
        .await
    }

    async fn run(
        &self,
        system: &str,
        connection: u64,
        line: &str,
        cx: &TestAppContext,
    ) -> anyhow::Result<Value> {
        self.run_with(self.config(cx), system, connection, line)
            .await
    }

    /// Local is in force at handoff 0 and nothing of the handoff reached the remote.
    fn assert_local_unchanged(&self, main: Option<String>) {
        let authority = self.local.authority();
        assert_eq!((authority.system.as_str(), authority.handoff), (LOCAL, 0));
        assert!(
            self.remote.bongos_refs().is_empty(),
            "{:?}",
            self.remote.bongos_refs()
        );
        assert_eq!(self.remote.main(), main);
    }
}

// (1) First use: a verified line hands the project over to github; the remote state is created
// at handoff N+1 and the authority record now names github. The answer reports the direction,
// the handoff, the remote and the proof's mode line.
#[gpui::test]
async fn a_verified_line_hands_over_to_github(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new().await;
    let (answer, kept) = world.statement(LOCAL, 1, cx).await;
    let plan = answer["plan"].as_str().unwrap();
    assert!(
        plan.contains("The remote holds no state yet: it is created at handoff 1"),
        "{plan}"
    );
    assert!(world.remote.bongos_refs().is_empty());

    let answer = world
        .run(LOCAL, 1, &sign(&world.keys.person, &kept.statement), cx)
        .await
        .unwrap();

    assert_eq!(answer["handed_over"], Value::Bool(true));
    assert_eq!(answer["direction"], "to-github");
    assert_eq!(answer["handoff"], 1);
    assert_eq!(answer["remote"], world.remote.url());
    assert_eq!(
        answer["proof"],
        "proof: weaker (paired from another machine)"
    );
    let landed = answer["landed"].as_str().unwrap();
    assert_eq!(world.remote.main().as_deref(), Some(landed));
    let meta = world.remote.record(&RecordKey::Meta).unwrap();
    assert_eq!(meta.handoff, 1);
    let authority = world.local.authority();
    assert_eq!((authority.system.as_str(), authority.handoff), (GITHUB, 1));
    assert_eq!(authority.remote, Some(world.remote.url()));
    assert_eq!(world.remote.lock_holder(), None);
    assert_eq!(world.slots.outstanding_count(), 0);
}

// The engine host registers no approval signer: with none, a verified line still lands the
// definitions change, whose land approval is the proof's approver's and carries the line itself
// as its signature; the landing check counted it as a weaker (paired) approval.
#[gpui::test]
async fn a_verified_line_lands_with_no_approval_signer(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new().await;
    world.local.repo.set_approval_signer(None);
    let (_, kept) = world.statement(LOCAL, 1, cx).await;
    let line = sign(&world.keys.person, &kept.statement);

    let answer = world.run(LOCAL, 1, &line, cx).await.unwrap();

    assert_eq!(answer["handed_over"], Value::Bool(true));
    let landed = answer["landed"].as_str().unwrap();
    assert_eq!(world.remote.main().as_deref(), Some(landed));
    let authority = world.local.authority();
    assert_eq!((authority.system.as_str(), authority.handoff), (GITHUB, 1));
    let landed_changes = world
        .local
        .repo
        .changes(&ChangeFilter {
            state: Some(ChangeState::Landed),
            ..ChangeFilter::default()
        })
        .unwrap();
    let [change] = landed_changes.as_slice() else {
        panic!("one landed change: {landed_changes:?}");
    };
    let rows = world.local.repo.approvals(&change.change_id).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].basis, ApprovalBasis::PersonLand);
    assert_eq!(rows[0].name, "alice");
    assert_eq!(rows[0].signed.as_deref(), Some(line.as_str()));
    assert_eq!(change.author.name, "alice");
}

// A land approval whose proof line is of another hand-over (another remote) counts for nothing:
// the landing check binds the line to the change it approves.
#[gpui::test]
async fn a_proof_of_another_hand_over_does_not_land(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new().await;
    let main = world.remote.main();
    let (_, kept) = world.statement(LOCAL, 1, cx).await;
    let other = sign(
        &world.keys.person,
        &ProtectedChangeStatement {
            plan_digest: plan_handoff_digest("to-github", 1, "https://example.invalid/other.git"),
            ..kept.statement.clone()
        },
    );
    // The person is proven by the statement's own line; the definitions change is then landed
    // with `other`.
    let verified = verify_person_proof(
        &sign(&world.keys.person, &kept.statement),
        &kept.statement,
        &world.keys.trusted,
        Some(&world.keys.root_id),
        &ProofPolicy {
            weaker: WeakerRule::Count,
            require_confined_agents: true,
            paired_key_ids: vec![Keys::id(&world.keys.person)],
            agents_confined: false,
        },
        now(),
    )
    .unwrap();
    let handoffs = RealHandoffs::new(world.config(cx), LOCAL.to_string(), now(), None)
        .with_proof(WorkContext::proven(verified), other);

    let error = handoffs.hand_over(false).await.unwrap_err();

    assert!(
        format!("{error:#}").contains("the hand-over proof does not approve change"),
        "{error:#}"
    );
    assert_eq!(world.remote.main(), main);
    let authority = world.local.authority();
    assert_eq!((authority.system.as_str(), authority.handoff), (LOCAL, 0));
}

// A proof line names its key, not its approver: a land approval whose name is not the proof
// key's approver is refused before it is written, and nothing lands.
#[gpui::test]
async fn a_proof_of_another_approver_does_not_land(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new().await;
    let main = world.remote.main();
    let (_, kept) = world.statement(LOCAL, 1, cx).await;
    let line = sign(&world.keys.person, &kept.statement);
    // Mallory is proven by her own line of the statement (her key accepted as if agents were
    // confined); the change is then landed with alice's line.
    let mallory = verify_person_proof(
        &sign(&world.keys.minted, &kept.statement),
        &kept.statement,
        &world.keys.trusted,
        Some(&world.keys.root_id),
        &ProofPolicy {
            weaker: WeakerRule::Count,
            require_confined_agents: false,
            paired_key_ids: Vec::new(),
            agents_confined: true,
        },
        now(),
    )
    .unwrap();
    let ctx = WorkContext::proven(mallory);
    let handoffs =
        RealHandoffs::new(world.config(cx), LOCAL.to_string(), now(), None).with_proof(ctx, line);

    let error = handoffs.hand_over(false).await.unwrap_err();

    assert!(
        format!("{error:#}").contains("the hand-over proof does not approve change"),
        "{error:#}"
    );
    assert_eq!(world.remote.main(), main);
    let authority = world.local.authority();
    assert_eq!((authority.system.as_str(), authority.handoff), (LOCAL, 0));
}

/// Hands `world` over to github with a verified line and answers the line and the landed
/// definitions change.
async fn land_headless(world: &World, cx: &TestAppContext) -> (Outstanding, String, ChangeRow) {
    let (_, kept) = world.statement(LOCAL, 1, cx).await;
    let line = sign(&world.keys.person, &kept.statement);
    let answer = world.run(LOCAL, 1, &line, cx).await.unwrap();
    assert_eq!(answer["handed_over"], Value::Bool(true));
    let mut landed = world
        .local
        .repo
        .changes(&ChangeFilter {
            state: Some(ChangeState::Landed),
            ..ChangeFilter::default()
        })
        .unwrap();
    assert_eq!(landed.len(), 1, "{landed:?}");
    (kept, line, landed.remove(0))
}

fn is_paired_alice(state: &ApproverState) -> bool {
    matches!(
        state,
        ApproverState::Row(RowState::Weaker {
            approver,
            reason: WeakerReason::Paired,
            ..
        }) if approver == "alice"
    )
}

/// The approval audit and the approver views read `change`'s landing as alice's paired approval.
async fn assert_audits_as_paired_alice(world: &World, change: &ChangeRow) {
    let audit = world
        .local
        .repo
        .verify_approvals(|_, _| {}, &AtomicBool::new(false))
        .await
        .unwrap();
    let states = world
        .local
        .repo
        .approver_states(change, now())
        .await
        .unwrap()
        .unwrap();

    let entry = audit
        .landings
        .iter()
        .find(|landing| landing.change_id == change.change_id)
        .expect("the hand-over's landing");
    assert!(
        matches!(entry.state, LandingState::Weaker { .. }),
        "{entry:?}"
    );
    assert!(
        matches!(entry.approvers.as_slice(), [state] if is_paired_alice(state)),
        "{entry:?}"
    );
    assert!(
        matches!(states.as_slice(), [state] if is_paired_alice(state)),
        "{states:?}"
    );
}

// The approval audit and the views read a landed headless hand-over's proof row as the proof's
// approver's paired approval, as the landing check counted it.
#[gpui::test]
async fn a_landed_headless_hand_over_audits_as_the_approver(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new().await;
    let (_, _, change) = land_headless(&world, cx).await;

    assert_audits_as_paired_alice(&world, &change).await;
}

// A proof row that is not this landed hand-over's proof, or not the approver's, is unverified:
// another project's, another definitions commit's, a tampered signature, another approver.
#[gpui::test]
async fn a_landed_proof_of_anything_else_is_unverified(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new().await;
    let (kept, line, change) = land_headless(&world, cx).await;
    let repo = &world.local.repo;
    let state = |line: String, claimed_by: &'static str| {
        let change_id = change.change_id.clone();
        async move {
            repo.landed_proof_state_for_test(&change_id, &line, claimed_by)
                .await
                .unwrap()
        }
    };
    let reason = |state: RowState| match state {
        RowState::Unverified { reason, .. } => Some(reason),
        _ => None,
    };
    let other_project = sign(
        &world.keys.person,
        &ProtectedChangeStatement {
            project_id: "project-2".to_string(),
            ..kept.statement.clone()
        },
    );
    let other_base = sign(
        &world.keys.person,
        &ProtectedChangeStatement {
            definitions_commit: "0".repeat(40),
            ..kept.statement.clone()
        },
    );
    let mut tampered = line.clone().into_bytes();
    let last = tampered.len() - 2;
    tampered[last] = if tampered[last] == b'A' { b'B' } else { b'A' };
    let tampered = String::from_utf8(tampered).unwrap();

    let own = state(line.clone(), "alice").await;
    assert!(matches!(own, RowState::Weaker { .. }), "{own:?}");
    assert_eq!(
        reason(state(other_project, "alice").await),
        Some(UnverifiedReason::OtherChange)
    );
    assert_eq!(
        reason(state(other_base, "alice").await),
        Some(UnverifiedReason::OtherChange)
    );
    assert_eq!(
        reason(state(tampered, "alice").await),
        Some(UnverifiedReason::SignatureMismatch)
    );
    assert_eq!(
        reason(state(line, "mallory").await),
        Some(UnverifiedReason::ApproverMismatch)
    );
}

// (2) A line is used once: run again, it finds no statement and asks for a new one; a new
// statement on the same connection refuses the old line too (it names the used nonce).
#[gpui::test]
async fn a_reused_line_refuses(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new().await;
    let main = world.remote.main();
    let (_, kept) = world.statement(LOCAL, 1, cx).await;
    let line = sign(&world.keys.person, &kept.statement);
    // The first use is refused for another reason (a mismatched pin), and still uses the nonce.
    let wrong_pin = run(
        world.config(cx),
        LOCAL.to_string(),
        line.clone(),
        world.slots.clone(),
        1,
        Box::new(|_| {
            Ok(Trust {
                approvers: Arc::new(FixedApprovers::default()),
                pinned_root: None,
            })
        }),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        wrong_pin.contains("no pinned approvers root"),
        "{wrong_pin}"
    );

    let again = world
        .run(LOCAL, 1, &line, cx)
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(again, NO_STATEMENT);

    world.statement(LOCAL, 1, cx).await;
    let stale = world
        .run(LOCAL, 1, &line, cx)
        .await
        .unwrap_err()
        .to_string();
    assert!(stale.contains("another nonce"), "{stale}");
    assert_eq!(world.slots.outstanding_count(), 0);
    world.assert_local_unchanged(main);
}

// (3) A line that names the statement's nonce but signs another plan (another digest) refuses.
#[gpui::test]
async fn a_line_for_another_plan_refuses(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new().await;
    let main = world.remote.main();
    let (_, kept) = world.statement(LOCAL, 1, cx).await;
    let other = ProtectedChangeStatement {
        plan_digest: plan_handoff_digest("to-github", 1, "https://example.invalid/other.git"),
        ..kept.statement.clone()
    };

    let error = world
        .run(LOCAL, 1, &sign(&world.keys.person, &other), cx)
        .await
        .unwrap_err()
        .to_string();

    assert!(
        error.contains("the signed statement differs from this change"),
        "{error}"
    );
    assert_eq!(
        world.slots.outstanding(PROJECT, 1),
        None,
        "the nonce is used"
    );
    world.assert_local_unchanged(main);
}

// (4) A line run on another connection finds no statement there; the asking connection keeps its
// own.
#[gpui::test]
async fn a_line_on_another_connection_refuses(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new().await;
    let main = world.remote.main();
    let (_, kept) = world.statement(LOCAL, 1, cx).await;

    let error = world
        .run(LOCAL, 2, &sign(&world.keys.person, &kept.statement), cx)
        .await
        .unwrap_err()
        .to_string();

    assert_eq!(error, NO_STATEMENT);
    assert_eq!(world.slots.outstanding(PROJECT, 1), Some(kept));
    world.assert_local_unchanged(main);
}

// (5) Agents are unconfined: a chained key that is not in `paired_key_ids` refuses, and the
// authority is unchanged.
#[gpui::test]
async fn an_unpaired_chained_key_refuses_while_agents_are_unconfined(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new().await;
    let main = world.remote.main();
    let (_, kept) = world.statement(LOCAL, 1, cx).await;

    let error = world
        .run(LOCAL, 1, &sign(&world.keys.minted, &kept.statement), cx)
        .await
        .unwrap_err()
        .to_string();

    assert_eq!(
        error,
        format!(
            "Refused: agents are unconfined and key {} is not in this project's paired keys \
             ([approval] paired_key_ids).",
            Keys::id(&world.keys.minted)
        )
    );
    world.assert_local_unchanged(main);
}

// (6) A project handed over to github is handed back to local by a run, at handoff N+1 = 2.
#[gpui::test]
async fn a_run_hands_over_back_to_local(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new().await;
    let (_, kept) = world.statement(LOCAL, 1, cx).await;
    world
        .run(LOCAL, 1, &sign(&world.keys.person, &kept.statement), cx)
        .await
        .unwrap();
    open_github(
        &world.local,
        &world.remote,
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;

    let (answer, kept) = world.statement(GITHUB, 1, cx).await;
    assert_eq!(answer["direction"], "to-local");
    assert_eq!(kept.statement.handoff, Some(2));
    let answer = world
        .run(GITHUB, 1, &sign(&world.keys.person, &kept.statement), cx)
        .await
        .unwrap();

    assert_eq!(answer["direction"], "to-local");
    assert_eq!(answer["handoff"], 2);
    let authority = world.local.authority();
    assert_eq!((authority.system.as_str(), authority.handoff), (LOCAL, 2));
    assert_eq!(authority.remote, None);
    let landed = answer["landed"].as_str().unwrap();
    assert_eq!(world.remote.main().as_deref(), Some(landed));
    assert_eq!(world.remote.lock_holder(), None);
}

// The remote cannot be reached during the export: local stays in force, the nonce is used, and
// a run with a new statement hands over.
#[gpui::test]
async fn an_unreachable_export_keeps_local_and_a_new_statement_runs(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new().await;
    let main = world.remote.main();
    let (_, kept) = world.statement(LOCAL, 1, cx).await;
    let mut config = world.config(cx);
    config.faults.export = Some(PushFailure::Unreachable);

    let error = world
        .run_with(config, LOCAL, 1, &sign(&world.keys.person, &kept.statement))
        .await
        .unwrap_err()
        .to_string();

    assert!(error.contains("cannot be reached"), "{error}");
    assert!(
        error.starts_with("proof: weaker (paired from another machine)"),
        "{error}"
    );
    assert!(error.contains("ask for a new one"), "{error}");
    assert_eq!(world.slots.outstanding(PROJECT, 1), None);
    world.assert_local_unchanged(main);

    let (_, kept) = world.statement(LOCAL, 1, cx).await;
    world
        .run(LOCAL, 1, &sign(&world.keys.person, &kept.statement), cx)
        .await
        .unwrap();
    assert_eq!(world.local.authority().system, GITHUB);
}

// The process dies between two writes of the handoff (after the export, before the landing): the
// statement is used and local is still in force, and a new statement with a run resumes the
// handoff at the same number and leaves the remote state consistent.
#[gpui::test]
async fn a_crash_between_two_writes_is_resumed_by_a_new_statement_and_run(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new().await;
    let (_, kept) = world.statement(LOCAL, 1, cx).await;
    let mut config = world.config(cx);
    config.faults.crash_after_export = true;

    let crashed = world
        .run_with(config, LOCAL, 1, &sign(&world.keys.person, &kept.statement))
        .await;

    assert!(crashed.is_err(), "{crashed:?}");
    assert_eq!(world.slots.outstanding(PROJECT, 1), None);
    let authority = world.local.authority();
    assert_eq!((authority.system.as_str(), authority.handoff), (LOCAL, 0));

    let (_, kept) = world.statement(LOCAL, 1, cx).await;
    assert_eq!(kept.statement.handoff, Some(1));
    let answer = world
        .run(LOCAL, 1, &sign(&world.keys.person, &kept.statement), cx)
        .await
        .unwrap();

    assert_eq!(answer["handoff"], 1);
    let landed = answer["landed"].as_str().unwrap();
    assert_eq!(world.remote.main().as_deref(), Some(landed));
    assert_eq!(world.remote.record(&RecordKey::Meta).unwrap().handoff, 1);
    let authority = world.local.authority();
    assert_eq!((authority.system.as_str(), authority.handoff), (GITHUB, 1));
    assert_eq!(world.remote.lock_holder(), None);
    assert_eq!(world.slots.outstanding_count(), 0);
}

// Two connections run their own lines at once: the handoff lands once, the other is refused,
// and neither nonce can be used again.
#[gpui::test]
async fn concurrent_runs_land_once_and_use_each_nonce_once(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new().await;
    let (_, first) = world.statement(LOCAL, 1, cx).await;
    let (_, second) = world.statement(LOCAL, 2, cx).await;
    let first = sign(&world.keys.person, &first.statement);
    let second = sign(&world.keys.person, &second.statement);

    let (a, b) = futures::join!(
        world.run(LOCAL, 1, &first, cx),
        world.run(LOCAL, 2, &second, cx),
    );

    let landed = match (a, b) {
        (Ok(answer), Err(_)) | (Err(_), Ok(answer)) => {
            answer["landed"].as_str().unwrap().to_string()
        }
        (a, b) => panic!("expected exactly one handoff, got {a:?} and {b:?}"),
    };
    assert_eq!(world.remote.main().as_deref(), Some(landed.as_str()));
    let authority = world.local.authority();
    assert_eq!((authority.system.as_str(), authority.handoff), (GITHUB, 1));
    assert_eq!(world.remote.lock_holder(), None);
    for (connection, line) in [(1, &first), (2, &second)] {
        let error = world
            .run(GITHUB, connection, line, cx)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(error, NO_STATEMENT);
    }
}

// This engine's leftover handoff lock is taken again by a run.
#[gpui::test]
async fn a_run_retakes_this_engines_leftover_lock(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new().await;
    world.remote.put_lock("engine-a", 1);
    let (_, kept) = world.statement(LOCAL, 1, cx).await;

    world
        .run(LOCAL, 1, &sign(&world.keys.person, &kept.statement), cx)
        .await
        .unwrap();

    assert_eq!(world.remote.lock_holder(), None);
    assert_eq!(world.local.authority().system, GITHUB);
}

// An expired statement is not run.
#[gpui::test]
async fn an_expired_statement_refuses(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new().await;
    let main = world.remote.main();
    let (_, kept) = world.statement(LOCAL, 1, cx).await;
    world.local.clock.advance(Duration::from_secs(LIFETIME));

    let error = world
        .run(LOCAL, 1, &sign(&world.keys.person, &kept.statement), cx)
        .await
        .unwrap_err()
        .to_string();

    assert_eq!(error, NO_STATEMENT);
    world.assert_local_unchanged(main);
}

// The real `project hand-over` word, against the engine host's handoff commands. The host side
// is `statement` and `run` over the project and a local bare remote (it registers no approval
// signer); the word runs on a thread of its own and sends its requests over a channel to this
// test, which serves them. The proof is the real person command: agents are unconfined under the
// shipped defaults, so the machine's own keyring may not sign and the person's key, listed in
// `paired_key_ids`, signs through a fake pairing terminal.
type Reply = std::sync::mpsc::Sender<Result<Value, RequestError>>;

/// The terminal of a person who pastes the pairing request into another machine, which holds the
/// listed key, and the response back.
struct OtherMachine {
    store: Arc<FakeKeyStore>,
    key_id: String,
    request: parking_lot::Mutex<Option<String>>,
}

impl PairingTerminal for OtherMachine {
    fn is_interactive(&self) -> bool {
        true
    }

    fn print(&self, line: &str) {
        if let Some(request) = line.strip_prefix("Pairing request: ") {
            *self.request.lock() = Some(request.to_string());
        }
    }

    fn read_line(&self) -> futures::future::BoxFuture<'static, Option<String>> {
        let request = self.request.lock().clone();
        let store = self.store.clone();
        let key_id = self.key_id.clone();
        Box::pin(async move {
            let AnyPairingRequest::Change(request) = read_any_request(&request?).ok()? else {
                return None;
            };
            confirm_change_request(&*store, "alice", &request, &key_id)
                .await
                .ok()
        })
    }
}

struct Bridge(futures::channel::mpsc::UnboundedSender<(Value, Reply)>);

impl Session for Bridge {
    fn request(&self, command: &CliCommand, _timeout: Duration) -> Result<Value, RequestError> {
        let command = serde_json::to_value(command).unwrap();
        let (reply, answer) = std::sync::mpsc::channel();
        self.0
            .unbounded_send((command, reply))
            .map_err(|_| RequestError::Unreachable("the host is gone".into()))?;
        answer
            .recv()
            .unwrap_or_else(|_| Err(RequestError::Unreachable("the host is gone".into())))
    }
}

/// The machine the word runs on: one project, one engine host behind the bridge, the person's
/// keys on another machine, and this machine's own key store holding nothing.
struct Machine {
    requests: futures::channel::mpsc::UnboundedSender<(Value, Reply)>,
    slots: Arc<StatementSlots>,
    other: Arc<OtherMachine>,
    trusted: Arc<FixedApprovers>,
    root_id: String,
    approval: bongos_project_repo_model::checks::ApprovalPolicy,
    vars: std::collections::HashMap<String, String>,
}

impl EnvMachine for Machine {
    fn lanes_enabled(&self) -> bool {
        true
    }

    fn pools_enabled(&self) -> bool {
        true
    }

    fn projects(&self) -> Result<Vec<ProjectRef>, String> {
        Ok(vec![ProjectRef {
            id: PROJECT.into(),
            name: "example".into(),
            folder: "/example".into(),
            state: "/example/state".into(),
            checkout: None,
        }])
    }

    fn state_dir(&self) -> std::path::PathBuf {
        "/example/state".into()
    }

    fn current_dir(&self) -> std::path::PathBuf {
        "/elsewhere".into()
    }

    fn work_enabled(&self) -> bool {
        true
    }

    fn project_repository_enabled(&self) -> bool {
        true
    }

    fn now(&self) -> String {
        "2027-01-15T09:00:00+00:00".to_string()
    }

    fn record_miss(&self, _line: &str) -> Result<(), String> {
        Ok(())
    }

    fn ask(&self, _question: &str) -> Option<String> {
        None
    }

    fn var(&self, name: &str) -> Option<String> {
        self.vars.get(name).cloned()
    }

    fn checkout(&self, _dir: &Path) -> Option<CheckoutInfo> {
        None
    }

    fn runner_settings(&self, _project: &ProjectRef) -> Option<Value> {
        None
    }

    fn checkout_under_github(&self, _project: &ProjectRef) -> Option<bool> {
        None
    }

    fn show(&self, _text: &str) -> bool {
        false
    }

    fn github_lanes_enabled(&self) -> bool {
        true
    }

    fn github_setup_headless(&self) -> bool {
        true
    }

    fn github_job_budget(&self) -> bool {
        true
    }
}

impl Writer for Machine {
    fn writer(&self, _project: &ProjectRef) -> Option<WriterInfo> {
        Some(WriterInfo {
            pid: 7,
            window: false,
            socket: Some("/example/state/host.sock".into()),
        })
    }

    fn connect(&self, _socket: &std::path::Path) -> Result<Box<dyn Session>, RequestError> {
        Ok(Box::new(Bridge(self.requests.clone())))
    }

    fn start_host(
        &self,
        _project: &ProjectRef,
        _reason: &str,
        _hand_over: bool,
    ) -> Result<WriterInfo, StartFailure> {
        panic!("a host serves the project already");
    }

    fn read_mode(&self, _project: &ProjectRef, _args: &[String]) -> Result<ReadOutput, String> {
        panic!("the hand over uses no read mode");
    }

    fn person_proof(
        &self,
        _project: &ProjectRef,
        plan: &Value,
    ) -> Result<PersonProof, ProofFailure> {
        let statement = self
            .slots
            .outstanding(PROJECT, 1)
            .expect("the host kept the statement")
            .statement;
        let entries = PlanEntries::Handoff {
            direction: plan["direction"].as_str().unwrap().to_string(),
            next_handoff: statement.handoff.unwrap(),
            remote: plan["remote"].as_str().unwrap().to_string(),
        };
        let pairing =
            TerminalPairing::new(self.other.clone(), entries, self.trusted.clone(), now());
        let policy = proof_policy(&self.approval, false);
        let mut mode = String::new();
        // This machine's own key store holds no key and is never asked: agents are unconfined.
        let proof = futures::executor::block_on(acquire(
            statement,
            &FakeKeyStore::new(),
            &pairing,
            &AcquireSettings {
                approver: "alice",
                policy: &policy,
                env: &self.vars,
                trusted: &*self.trusted,
                pinned_root: Some(&self.root_id),
                now: now(),
            },
            &mut |line| mode = line.to_string(),
        ))
        .map_err(|refusal| ProofFailure::Refused(refusal.to_string()))?;
        Ok(PersonProof {
            line: proof.line(),
            mode,
        })
    }

    fn read_mode_input(
        &self,
        _project: &ProjectRef,
        _args: &[String],
        _input: &str,
    ) -> Result<ReadOutput, String> {
        Err("this program cannot hand a proof line to the read mode".to_string())
    }
}

/// The person's side: the key made on the other machine and the chain around it.
struct Person {
    other: Arc<OtherMachine>,
    keys: Keys,
    approval: bongos_project_repo_model::checks::ApprovalPolicy,
}

impl Person {
    async fn new() -> Self {
        let store = Arc::new(FakeKeyStore::new());
        let key = store.create("alice").await.unwrap();
        let keys = Keys::with_person(key.pkcs8().to_vec());
        let approval = bongos_project_repo_model::checks::ApprovalPolicy {
            paired_key_ids: vec![key.key_id().to_string()],
            ..Default::default()
        };
        Person {
            other: Arc::new(OtherMachine {
                store,
                key_id: key.key_id().to_string(),
                request: parking_lot::Mutex::new(None),
            }),
            keys,
            approval,
        }
    }
}

/// Runs the word `words` and serves its requests to the engine host of `world`.
async fn word(
    world: &World,
    person: &Person,
    words: &str,
    cx: &TestAppContext,
) -> bongos_engine_cli::lanes_cli::Outcome {
    word_with(world, person, words, Default::default(), cx).await
}

/// [`word`] in a process whose environment is `vars`.
async fn word_with(
    world: &World,
    person: &Person,
    words: &str,
    vars: std::collections::HashMap<String, String>,
    cx: &TestAppContext,
) -> bongos_engine_cli::lanes_cli::Outcome {
    let (requests, mut incoming) = futures::channel::mpsc::unbounded();
    let machine = Machine {
        requests,
        slots: world.slots.clone(),
        other: person.other.clone(),
        trusted: Arc::new(person.keys.trusted.clone()),
        root_id: person.keys.root_id.clone(),
        approval: person.approval.clone(),
        vars,
    };
    let args: Vec<String> = words.split_whitespace().map(str::to_string).collect();
    let thread = std::thread::spawn(move || execute(&args, &machine));
    while let Some((command, reply)) = incoming.next().await {
        let payload = command["extension"]["payload"].clone();
        let system = world.local.authority().system;
        let answered = match payload["verb"].as_str() {
            Some("statement") => match StatementRequest::parse(&payload) {
                Ok(request) => {
                    statement(
                        world.config(cx),
                        system,
                        request,
                        world.slots.clone(),
                        1,
                        LIFETIME,
                    )
                    .await
                }
                Err(error) => Err(error),
            },
            Some("run") => {
                let line = payload["line"].as_str().unwrap().to_string();
                world.run(&system, 1, &line, cx).await
            }
            other => panic!("an unexpected verb {other:?}"),
        };
        reply
            .send(answered.map_err(|error| RequestError::Refused(error.to_string())))
            .ok();
    }
    thread.join().unwrap()
}

#[gpui::test]
async fn the_hand_over_word_hands_a_project_over_both_ways_with_a_paired_proof(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let person = Person::new().await;
    let world = World::with_keys(person.keys.clone()).await;
    let main = world.remote.main();

    // A dry run plans and asks nothing, signs nothing and writes nothing.
    let outcome = word(&world, &person, "project hand-over --dry-run", cx).await;
    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert!(outcome.stdout.contains("(handoff 0 to 1)"), "{outcome:?}");
    world.assert_local_unchanged(main);

    // A job's attempt (a run marker in the environment) is refused before the host is asked
    // anything, with and without `--yes`, and nothing changes.
    for words in ["project hand-over", "project hand-over --yes"] {
        let vars = [("BONGOS_RUN_ID".to_string(), "run-7".to_string())].into();
        let outcome = word_with(&world, &person, words, vars, cx).await;
        assert_eq!(outcome.code, 1, "{words}: {outcome:?}");
        assert!(
            outcome
                .stderr
                .contains("this command runs inside a bongos job (run run-7)"),
            "{outcome:?}"
        );
        world.assert_local_unchanged(world.remote.main());
    }

    // Without `--to` the word asks for to-github first, which the local project allows.
    let outcome = word(&world, &person, "project hand-over --yes", cx).await;
    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert_eq!(outcome.stderr, "");
    assert!(
        outcome
            .stdout
            .contains("proof: weaker (paired from another machine)"),
        "{outcome:?}"
    );
    let landed = world.remote.main().expect("the landed definitions");
    assert!(
        outcome.stdout.contains(&format!(
            "handed over to github: handoff 1, remote {}, landed as {landed}",
            world.remote.url()
        )),
        "{outcome:?}"
    );
    let authority = world.local.authority();
    assert_eq!((authority.system.as_str(), authority.handoff), (GITHUB, 1));
    // The landed change audits with alice's paired approval.
    let landed_changes = world
        .local
        .repo
        .changes(&ChangeFilter {
            state: Some(ChangeState::Landed),
            ..ChangeFilter::default()
        })
        .unwrap();
    let [change] = landed_changes.as_slice() else {
        panic!("one landed change: {landed_changes:?}");
    };
    assert_audits_as_paired_alice(&world, change).await;

    // `--to github` of a project that is under github names the other system.
    open_github(
        &world.local,
        &world.remote,
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    let outcome = word(&world, &person, "project hand-over --to github --yes", cx).await;
    assert_eq!(outcome.code, 2, "{outcome:?}");
    assert!(
        outcome
            .stderr
            .contains("under the github authority already"),
        "{outcome:?}"
    );

    // Without `--to` the word finds the current authority from the host's refusal of to-github
    // and hands the project back to local.
    let outcome = word(&world, &person, "project hand-over --yes", cx).await;
    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert!(
        outcome
            .stdout
            .contains("proof: weaker (paired from another machine)"),
        "{outcome:?}"
    );
    assert!(
        outcome.stdout.contains("handed over to local: handoff 2"),
        "{outcome:?}"
    );
    let authority = world.local.authority();
    assert_eq!((authority.system.as_str(), authority.handoff), (LOCAL, 2));
}
