//! Counting only verdicts on the self-healing items of a hosted project's fix queue: an end its
//! environment caused and a diagnosis count no attempt while retries are on and the queues are
//! remote; every other end, and every end on a local queue or with retries off, counts as before.
//! Over the fake remote, the fake run engine and real state stores; nothing sleeps.

use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_hosted::finish::{class_word, parse_class};
use bongos_hosted_model::SelfHealing;
use bongos_hosted_model::note::{EndClass, HostedRun};
use bongos_lanes::PickExtensions;
use bongos_pools_model::{
    AttemptFacts, Claim, ClaimBy, DIAGNOSIS_ENGINE, ExhaustReason, Healing, Item, ItemState,
    LostClass, QUEUES_NAMESPACE, Target,
};
use bongos_project_repo::StateWriter;
use bongos_project_repo_model::authority::RetryPolicy;
use bongos_workflow::RunStatus;
use bongos_workflow_model::FailureReason;
use chrono::Utc;
use gpui::TestAppContext;

use crate::lanes_tests::LaneBench;
use crate::queue_ends_tests::{fail, job_run};
use crate::queues::{
    QueueLimits, QueuePulls, RemoteQueues, Repair, RepairRule, TriggerRunEnd, settle_trigger_claim,
};
use crate::queues_tests::{FIXES, NOW, book, clock, items, pulls_table, put_item};
use crate::remote_queues::{QueueRecord, RemoteQueueStore, lost_class, queue_key};
use crate::remote_test_support::{Clock, FakeRemote, InstantWaiter, engine};

const QUEUE: &str = "fixes";
const HOLDER: &str = "hosted-build-1";
const RUN: &str = "6502";

/// The repair rule over `fixes` with retries on (`retries`) or off.
pub(crate) fn rule(retries: bool) -> RepairRule {
    let settings = SelfHealing::on_for_tests(QUEUE);
    let settings = if retries {
        settings.with_retries()
    } else {
        settings
    };
    RepairRule::from_settings(&settings).unwrap()
}

fn store(remote: &Arc<FakeRemote>, name: &str) -> Arc<RemoteQueueStore> {
    let clock = Clock::new();
    Arc::new(RemoteQueueStore::new(
        engine(name),
        remote.clone(),
        Arc::new(move || clock.seconds()),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
        600,
    ))
}

fn record(remote: &FakeRemote) -> QueueRecord {
    toml::from_str(&remote.body(&queue_key(QUEUE).unwrap()).unwrap()).unwrap()
}

fn facts(reason: FailureReason, changed: Option<bool>) -> AttemptFacts {
    AttemptFacts {
        reason,
        detail: "it ended".to_string(),
        declared: None,
        changed,
    }
}

/// Item 1 of `fixes` on `remote`, a self-healing fix with `healing`, taken by the hosted engine
/// [`HOLDER`] in run [`RUN`] with `attempts` tries used.
async fn taken_by_hosted(remote: &Arc<FakeRemote>, attempts: u32, healing: Healing) {
    let hosted = store(remote, HOLDER);
    let fields = BTreeMap::from([("test".to_string(), "t".to_string())]);
    hosted.enqueue(QUEUE, "id-1", fields, "kim").await.unwrap();
    hosted
        .take(QUEUE, ClaimBy::Lane("build-1".to_string()), RUN)
        .await
        .unwrap()
        .unwrap();
    let mut changed = record(remote);
    changed.items[0].run = Some(HostedRun {
        run_id: RUN.to_string(),
        attempt: 1,
        url: format!("https://example.invalid/runs/{RUN}"),
    });
    changed.items[0].item.attempts = attempts;
    changed.items[0].item.healing = Some(healing);
    remote.put(
        queue_key(QUEUE).unwrap(),
        &toml::to_string(&changed).unwrap(),
    );
}

/// The health pass's words for a job of [`RUN`] lost with `class`.
fn lost_why(class: EndClass) -> String {
    format!(
        "{}: hosted run {RUN} ended with the item still claimed",
        class_word(class)
    )
}

/// Gives item 1 back as lost with `why` by a dispatcher following `rule`; whether it was.
async fn give_back(remote: &Arc<FakeRemote>, rule: Option<RepairRule>, why: &str) -> bool {
    let dispatcher = store(remote, "dispatcher");
    dispatcher.set_repair(rule, "p");
    dispatcher
        .give_back_lost(QUEUE, 1, HOLDER, RUN, why, QueueLimits::default(), 3, NOW)
        .await
        .unwrap()
}

fn given_back(remote: &FakeRemote) -> Item {
    record(remote).items[0].item.clone()
}

// A lost runner keeps the attempts: the item is open again with its tries as they were, and the
// environment end is recorded, so the item says "attempt 2 lost its runner".
#[gpui::test]
async fn a_lost_runner_keeps_the_attempts_and_records_attempt_2_lost_its_runner(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    taken_by_hosted(&remote, 1, Healing::default()).await;
    let swaps = remote.swaps();

    assert!(give_back(&remote, Some(rule(true)), &lost_why(EndClass::RunnerLost)).await);

    assert_eq!(
        remote.swaps(),
        swaps + 1,
        "the count and the state are one swap"
    );
    let remote_item = &record(&remote).items[0];
    assert_eq!(
        (remote_item.holder.as_ref(), remote_item.run.as_ref()),
        (None, None)
    );
    let item = &remote_item.item;
    assert_eq!((item.state, item.attempts), (ItemState::Open, 1));
    assert!(item.claim.is_none());
    assert!(item.failures.is_empty(), "no failure counted: {item:?}");
    let healing = item.healing.as_ref().unwrap();
    assert_eq!(healing.environment_count, 1, "an item starts at zero");
    assert_eq!(healing.environment.len(), 1);
    assert_eq!(
        (
            healing.environment[0].attempt,
            healing.environment[0].run.as_str()
        ),
        (2, RUN)
    );
    assert_eq!(
        item.retry_text(&Utc, 4).as_deref(),
        Some("attempt 2 lost its runner")
    );
    assert!(!give_back(&remote, Some(rule(true)), &lost_why(EndClass::RunnerLost)).await);
}

// The environment bound (`environment_failures`, 5 by default) exhausts the item with reason
// environment, still with no attempt counted.
#[gpui::test]
async fn the_environment_bound_exhausts_with_reason_environment(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let bound = SelfHealing::default().environment_failures;
    taken_by_hosted(
        &remote,
        1,
        Healing {
            environment_count: bound - 1,
            ..Healing::default()
        },
    )
    .await;

    assert!(give_back(&remote, Some(rule(true)), &lost_why(EndClass::Cancelled)).await);

    let item = given_back(&remote);
    assert_eq!((item.state, item.attempts), (ItemState::Exhausted, 1));
    let healing = item.healing.as_ref().unwrap();
    assert_eq!(healing.environment_count, bound);
    assert_eq!(
        healing.retry.as_ref().map(|retry| &retry.reason),
        Some(&ExhaustReason::Environment)
    );
    assert_eq!(
        item.ended.as_ref().map(|ended| ended.why.as_str()),
        Some(format!("environment: {bound} environment failures").as_str())
    );
}

// The class word the health pass writes parses back to its class, and each class maps to the lost
// class of its name (any other to `Other`); given back with each word, a lost runner and a
// cancelled job count no try and a job time limit counts one.
#[gpui::test]
async fn the_class_word_of_a_give_back_parses_and_maps(_cx: &mut TestAppContext) {
    let classes = [
        (EndClass::JobTimeLimit, LostClass::JobTimeLimit),
        (EndClass::Cancelled, LostClass::Cancelled),
        (EndClass::RunnerLost, LostClass::RunnerLost),
        (EndClass::UsageLimit, LostClass::Other),
        (EndClass::FanWaited, LostClass::Other),
        (EndClass::GivenBack, LostClass::Other),
    ];
    for (class, lost) in classes {
        assert_eq!(parse_class(class_word(class)), Some(class));
        assert_eq!(lost_class(class), lost, "{class:?}");
    }
    for (class, attempts, environment) in [
        (EndClass::RunnerLost, 0, 1),
        (EndClass::Cancelled, 0, 1),
        (EndClass::JobTimeLimit, 1, 0),
        (EndClass::UsageLimit, 1, 0),
    ] {
        let remote = Arc::new(FakeRemote::default());
        taken_by_hosted(&remote, 0, Healing::default()).await;

        assert!(give_back(&remote, Some(rule(true)), &lost_why(class)).await);

        let item = given_back(&remote);
        let count = item
            .healing
            .as_ref()
            .map_or(0, |healing| healing.environment_count);
        assert_eq!((item.attempts, count), (attempts, environment), "{class:?}");
    }
}

/// Item 1 of `fixes` in `writer`, a self-healing fix claimed by trigger `fixer` for [`RUN`] with
/// `attempts` tries used.
fn put_trigger_claimed(writer: &StateWriter, attempts: u32) {
    put_item(writer, 1, &[("test", "t")]);
    let mut item = items(writer).remove(0);
    item.state = ItemState::Claimed;
    item.attempts = attempts;
    item.healing = Some(Healing::default());
    item.claim = Some(Claim {
        by: ClaimBy::Trigger("fixer".to_string()),
        run: RUN.to_string(),
        since: NOW.to_string(),
    });
    writer
        .transact(|tx| {
            tx.kv(QUEUES_NAMESPACE)
                .put(&item.key(), toml::Value::try_from(&item)?)
        })
        .unwrap();
}

/// Settles, as a trigger run's end does, the item claimed for [`RUN`] with `facts`, following
/// `rule` on a `remote` project or a local one; the item settled.
pub(crate) fn settle(facts: Option<AttemptFacts>, rule: Option<&RepairRule>, remote: bool) -> Item {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    put_trigger_claimed(&bench.writer, 1);
    let end = TriggerRunEnd::Cancelled {
        failure: Some("node failed: it ended".to_string()),
        facts,
    };
    let repair = Repair { rule, remote };
    bench
        .writer
        .transact(|tx| {
            settle_trigger_claim(tx, RUN, &end, QueueLimits::default(), |_| 3, NOW, repair)
        })
        .unwrap()
        .unwrap()
}

// A missing interpreter or agent counts as a verdict when the run branch has a commit of its own
// (the fix may have removed it), and as an environment end only when it has none.
#[gpui::test]
async fn a_missing_binary_with_a_commit_of_its_own_counts(_cx: &mut TestAppContext) {
    let retries = rule(true);
    for reason in [
        FailureReason::ProgramInterpreterMissing,
        FailureReason::AgentNotInstalledOrLoggedOut,
    ] {
        let counted = settle(Some(facts(reason, Some(true))), Some(&retries), true);
        assert_eq!(
            (counted.state, counted.attempts),
            (ItemState::Open, 2),
            "{reason:?}"
        );
        assert_eq!(counted.failures.len(), 1);

        let kept = settle(Some(facts(reason, Some(false))), Some(&retries), true);
        assert_eq!(
            (kept.state, kept.attempts),
            (ItemState::Open, 1),
            "{reason:?}"
        );
        let healing = kept.healing.as_ref().unwrap();
        assert_eq!(healing.environment_count, 1);
        assert!(
            healing.environment[0].why.contains("no commit of its own"),
            "{:?}",
            healing.environment[0]
        );
    }
}

// With retries off, on a local queue, or for an item that is no self-healing one, an end its
// environment caused counts one attempt as before; so does a lost runner given back with retries
// off.
#[gpui::test]
async fn retries_off_and_a_local_queue_count_as_today(_cx: &mut TestAppContext) {
    let environment = || Some(facts(FailureReason::NetworkUnavailable, None));
    let off = rule(false);
    let on = rule(true);
    for (rule, remote) in [(Some(&off), true), (Some(&on), false), (None, true)] {
        let item = settle(environment(), rule, remote);
        assert_eq!(
            (item.state, item.attempts),
            (ItemState::Open, 2),
            "{rule:?} {remote}"
        );
        assert_eq!(item.failures.len(), 1);
        assert_eq!(item.healing.as_ref().unwrap().environment_count, 0);
    }
    let on_remote = settle(environment(), Some(&on), true);
    assert_eq!(
        on_remote.attempts, 1,
        "the rule holds only remote with retries on"
    );

    let remote = Arc::new(FakeRemote::default());
    taken_by_hosted(&remote, 1, Healing::default()).await;
    assert!(give_back(&remote, Some(rule(false)), &lost_why(EndClass::RunnerLost)).await);
    let item = given_back(&remote);
    assert_eq!((item.attempts, item.failures.len()), (2, 1));
    assert_eq!(item.healing.as_ref().unwrap().environment_count, 0);
}

// A declared diagnosis counts no attempt and exhausts the item at once with reason diagnosis,
// naming what it blamed, the run's words kept with its failures.
#[gpui::test]
async fn a_diagnosis_exhausts_at_once_with_no_attempt(_cx: &mut TestAppContext) {
    let diagnosis = AttemptFacts {
        declared: Some(DIAGNOSIS_ENGINE.to_string()),
        ..facts(FailureReason::ProgramDeclared, None)
    };
    let item = settle(Some(diagnosis), Some(&rule(true)), true);
    assert_eq!((item.state, item.attempts), (ItemState::Exhausted, 1));
    assert!(item.claim.is_none());
    assert_eq!(item.failures.len(), 1);
    assert_eq!(
        item.healing
            .as_ref()
            .unwrap()
            .retry
            .as_ref()
            .map(|retry| &retry.reason),
        Some(&ExhaustReason::Diagnosis {
            target: Target::Engine,
            filed: None
        })
    );
}

/// A desk engine of project `p` over a new remote, following the repair rule with retries on.
fn retrying_remote() -> (Arc<FakeRemote>, Arc<RemoteQueueStore>, QueuePulls) {
    let remote = Arc::new(FakeRemote::default());
    let desk = store(&remote, "desk");
    desk.set_repair(Some(rule(true)), "p");
    let remotes = RemoteQueues::default();
    remotes.set("p", Some(desk.clone()));
    let pulls = QueuePulls::new(book("p", FIXES), clock()).with_remotes(remotes);
    pulls.set_repair(Some(rule(true)));
    (remote, desk, pulls)
}

/// Pushes the self-healing fix `id-1` onto `desk`.
async fn push_fix(desk: &RemoteQueueStore) {
    let fields = BTreeMap::from([("test".to_string(), "crates/a::b".to_string())]);
    desk.enqueue(QUEUE, "id-1", fields, "kim").await.unwrap();
    desk.change_items(QUEUE, "healing", |items| {
        items[0].healing = Some(Healing::default());
        Ok(Some(()))
    })
    .await
    .unwrap();
}

// A lane's run that failed because the network was unavailable, settled by the job's change on a
// remote project, counts no attempt: the item reopens (and is taken again) with the end recorded.
#[gpui::test]
async fn an_environment_end_settled_by_a_lane_counts_no_attempt(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let (remote, desk, pulls) = retrying_remote();
    cx.update(|cx| PickExtensions::register(Arc::new(pulls), cx));
    push_fix(&desk).await;
    let _started = bench.start(cx).await;
    let run = job_run(&bench, 1);
    bench
        .engine
        .set_facts(&run, facts(FailureReason::NetworkUnavailable, None));

    fail(&bench, &run, "network unavailable: no route", cx);

    let item = record(&remote).items[0].item.clone();
    assert_eq!(item.attempts, 0, "{item:?}");
    assert!(item.failures.is_empty());
    let healing = item.healing.as_ref().unwrap();
    assert_eq!(healing.environment_count, 1);
    assert_eq!(
        (
            healing.environment[0].attempt,
            healing.environment[0].run.as_str()
        ),
        (1, run.as_str())
    );
    assert_eq!(items(&bench.writer)[0].attempts, 0, "the copy agrees");
}

// A run that failed the same way while nothing watched, settled by the reconcile of a writer's
// start on a remote project, counts no attempt either: the item is reopened on the remote.
#[gpui::test]
async fn an_environment_end_settled_by_reconcile_claims_counts_no_attempt(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let (remote, desk, pulls) = retrying_remote();
    push_fix(&desk).await;
    let run = "0190network";
    let taken = desk
        .take(QUEUE, ClaimBy::Lane("build-1".to_string()), run)
        .await
        .unwrap()
        .unwrap();
    bench
        .writer
        .transact(|tx| {
            tx.kv(QUEUES_NAMESPACE)
                .put(&taken.key(), toml::Value::try_from(&taken)?)
        })
        .unwrap();
    bench.engine.record(
        run,
        RunStatus::Failed,
        Some("network unavailable: no route"),
    );
    bench
        .engine
        .set_facts(run, facts(FailureReason::NetworkUnavailable, None));

    let reconciled = cx
        .update(|cx| pulls.reconcile_claims("p", &bench.writer, bench.engine.as_ref(), cx))
        .unwrap();

    assert_eq!(reconciled.reopened, [taken.seq]);
    assert!(reconciled.counted.is_empty());
    let remote_item = &record(&remote).items[0];
    assert_eq!(remote_item.holder, None);
    let item = &remote_item.item;
    assert_eq!((item.state, item.attempts), (ItemState::Open, 0));
    assert!(item.claim.is_none());
    assert_eq!(item.healing.as_ref().unwrap().environment_count, 1);
}
