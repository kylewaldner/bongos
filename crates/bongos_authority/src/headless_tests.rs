//! The engine host's handoff `statement`, against a local bare remote, with the slots on a fixed
//! clock.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use bongos_approvals_model::plan_handoff_digest;
use gpui::TestAppContext;
use serde_json::Value;

use crate::commands::Direction;
use crate::handoff_tests::{Local, Remote, seed_main};
use crate::headless::{StatementRequest, StatementSlots, statement};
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

    local.clock.0.fetch_add(90, Ordering::SeqCst);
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

    local.clock.0.fetch_add(LIFETIME - 1, Ordering::SeqCst);
    assert_eq!(kept_nonce(&slots, 2), Some(second));
    local.clock.0.fetch_add(1, Ordering::SeqCst);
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
