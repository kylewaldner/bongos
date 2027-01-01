//! The engine's queues and scheduled firings under a remote authority and under a local one,
//! over a shared state kept in memory. The clocks are the tests'; nothing sleeps.

use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_lanes::{Holds, PickExtension as _, PickExtensions};
use bongos_lanes_model::{LanesState, TaskId, WaitReason};
use bongos_pools_model::{
    Claim, ClaimBy, Item, ItemState, Link, LinkKind, QUEUES_NAMESPACE, Stamp,
};
use bongos_project_repo_model::authority::RetryPolicy;
use bongos_workflow::RunStatus;
use gpui::TestAppContext;

use crate::FiringResult;
use crate::lanes_tests::{LaneBench, graph};
use crate::queue_ends_tests::{
    EARLIER, fail, job_run, lane_table, pick_now, queues_table, set, task_link, two_queues,
};
use crate::queues::{QueueBook, QueuePulls, RemoteQueues, read_all_items};
use crate::queues_tests::{FIXES, NOW, book, clock, items, pulls_table, queues};
use crate::remote_queues::{QueueRecord, RemoteItem, RemoteQueueStore, queue_key};
use crate::remote_test_support::{Clock, FakeRemote, InstantWaiter, engine};
use crate::remote_triggers::{RemoteTriggerMarks, TriggerMark, trigger_key};
use crate::trigger_actions_tests::with_fixes;
use crate::triggers_tests::{Bench, entry, file, hours, manual, nightly};
use bongos_workflow::Refusal;
use bongos_workflow::lifecycle::RefusalKind;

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

fn marks(remote: &Arc<FakeRemote>, name: &str) -> Arc<RemoteTriggerMarks> {
    let clock = Clock::new();
    Arc::new(RemoteTriggerMarks::new(
        engine(name),
        remote.clone(),
        Arc::new(move || clock.seconds()),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
    ))
}

fn text(title: &str) -> BTreeMap<String, String> {
    BTreeMap::from([("test".to_string(), title.to_string())])
}

fn remote_items(remote: &FakeRemote) -> Option<QueueRecord> {
    remote
        .body(&queue_key("fixes").unwrap())
        .map(|body| toml::from_str(&body).unwrap())
}

fn register(cx: &mut TestAppContext, book: &QueueBook, remotes: &RemoteQueues) {
    let pulls = Arc::new(QueuePulls::new(book.clone(), clock()).with_remotes(remotes.clone()));
    cx.update(|cx| PickExtensions::register(pulls, cx));
}

#[gpui::test]
async fn remote_authority_push_lands_in_the_remote_queue_only(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let remote = Arc::new(FakeRemote::default());
    let shared = queues("p", &bench.writer, &book).with_remote(Some(store(&remote, "desk")));

    let item = shared
        .push_shared(
            "fixes",
            text("a"),
            Some(true),
            crate::queue_links::Links::default(),
            "kim",
        )
        .await
        .unwrap();

    assert_eq!(item.seq, 1);
    let record = remote_items(&remote).unwrap();
    assert_eq!(record.items.len(), 1);
    assert_eq!(record.items[0].item, item);
    assert_eq!(item.unattended, Some(true));
    assert!(items(&bench.writer).is_empty(), "nothing in the local file");

    // A refused push writes nothing anywhere.
    shared
        .push_shared(
            "fixes",
            BTreeMap::new(),
            None,
            crate::queue_links::Links::default(),
            "kim",
        )
        .await
        .unwrap_err();
    assert_eq!(remote_items(&remote).unwrap().items.len(), 1);
}

#[gpui::test]
async fn local_authority_push_stays_in_the_local_file(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let remote = Arc::new(FakeRemote::default());
    let local = queues("p", &bench.writer, &book);

    local
        .push_shared(
            "fixes",
            text("a"),
            None,
            crate::queue_links::Links::default(),
            "kim",
        )
        .await
        .unwrap();

    assert_eq!(items(&bench.writer).len(), 1);
    assert!(remote_items(&remote).is_none());
    assert_eq!(remote.swaps(), 0);
}

#[gpui::test]
async fn remote_authority_pull_takes_from_the_remote_queue(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let remote = Arc::new(FakeRemote::default());
    let remotes = RemoteQueues::default();
    let desk = store(&remote, "desk");
    remotes.set("p", Some(desk.clone()));
    register(cx, &book, &remotes);
    desk.enqueue("fixes", "id-1", text("crates/a::b"), "kim")
        .await
        .unwrap();

    let _started = bench.start(cx).await;

    let record = remote_items(&remote).unwrap();
    assert_eq!(record.items[0].holder, Some(engine("desk")));
    assert_eq!(record.items[0].item.state, ItemState::Claimed);
    let local = items(&bench.writer);
    assert_eq!(local.len(), 1, "the claimed copy is kept to settle it");
    let ClaimBy::Lane(lane) = local[0].claim.clone().unwrap().by else {
        panic!("claimed by a trigger");
    };
    assert_eq!(lane, "build-1");
    assert_eq!(
        local[0].claim.as_ref().unwrap().run,
        record.items[0].item.claim.as_ref().unwrap().run
    );
}

#[gpui::test]
async fn local_authority_pull_never_touches_the_remote(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let remote = Arc::new(FakeRemote::default());
    register(cx, &book, &RemoteQueues::default());
    crate::queues_tests::put_item(&bench.writer, 1, &[("test", "t")]);

    let _started = bench.start(cx).await;

    assert_eq!(crate::queues_tests::claimed(&bench.writer).len(), 1);
    assert_eq!((remote.swaps(), remote.reads()), (0, 0));
}

/// A lane bench whose pulls take from a remote queue `fixes` holding one item, started, with the
/// remote, this engine's store and the item's first run. The lanes run while the last is kept.
async fn remote_pull_bench(
    cx: &mut TestAppContext,
) -> (
    LaneBench,
    Arc<FakeRemote>,
    Arc<RemoteQueueStore>,
    String,
    bongos_lanes::LanesStarted,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let remote = Arc::new(FakeRemote::default());
    let remotes = RemoteQueues::default();
    let desk = store(&remote, "desk");
    remotes.set("p", Some(desk.clone()));
    register(cx, &book, &remotes);
    desk.enqueue("fixes", "id-1", text("crates/a::b"), "kim")
        .await
        .unwrap();
    let started = bench.start(cx).await;
    let run = job_run(&bench, 1);
    (bench, remote, desk, run, started)
}

#[gpui::test]
async fn remote_authority_failed_item_reopens_on_the_remote_and_is_pulled_again(
    cx: &mut TestAppContext,
) {
    let (bench, remote, _desk, run, _started) = remote_pull_bench(cx).await;

    fail(&bench, &run, "node failed: test failed", cx);

    // The attempt is counted on the remote too, and the idle lane took the item again.
    let record = remote_items(&remote).unwrap();
    let again = &record.items[0];
    assert_eq!(again.holder, Some(engine("desk")));
    assert_eq!(again.item.state, ItemState::Claimed);
    assert_eq!(again.item.attempts, 1);
    assert_eq!(again.item.failures[0].run, run);
    let next = job_run(&bench, 1);
    assert_ne!(next, run, "a new run for the retry");
    assert_eq!(again.item.claim.as_ref().unwrap().run, next);
    assert_eq!(items(&bench.writer)[0].claim.as_ref().unwrap().run, next);
}

#[gpui::test]
async fn remote_authority_finished_item_is_done_and_held_by_nobody(cx: &mut TestAppContext) {
    let (bench, remote, desk, run, _started) = remote_pull_bench(cx).await;

    set(&bench, &run, RunStatus::Succeeded, cx);

    let view = desk.view("fixes").await.unwrap();
    assert_eq!(view.items.len(), 1);
    assert_eq!(view.items[0].item.state, ItemState::Done);
    assert_eq!(view.items[0].holder, None);
    assert!(view.items[0].item.claim.is_none());
    assert!(!view.items[0].stale);
    assert_eq!(items(&bench.writer)[0].state, ItemState::Done);
    // Nothing is taken again, and a person has nothing to release.
    assert!(bench.lane(1).job.is_none());
    assert!(!desk.release_by_person("fixes", 1).await.unwrap());
    assert_eq!(
        remote_items(&remote).unwrap().items[0].item.state,
        ItemState::Done
    );
}

#[gpui::test]
async fn local_authority_finished_item_never_touches_the_remote(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let remote = Arc::new(FakeRemote::default());
    register(cx, &book, &RemoteQueues::default());
    crate::queues_tests::put_item(&bench.writer, 1, &[("test", "t")]);
    let _started = bench.start(cx).await;
    let run = job_run(&bench, 1);

    fail(&bench, &run, "node failed", cx);
    let run = job_run(&bench, 1);
    set(&bench, &run, RunStatus::Succeeded, cx);

    let local = items(&bench.writer);
    assert_eq!((local[0].state, local[0].attempts), (ItemState::Done, 1));
    assert_eq!((remote.swaps(), remote.reads()), (0, 0));
}

fn pusher() -> String {
    file(&[entry(
        "requeue",
        "{ task_done = \"t1\" }",
        "{ push = { queue = \"fixes\", fields = { test = \"literal:crates/a::b\" } } }",
        "",
    )])
}

#[gpui::test]
async fn remote_authority_trigger_push_lands_on_the_remote_queue_and_is_pulled(
    cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let desk = store(&remote, "desk");
    {
        let triggers = Bench::new("p", &pusher(), cx);
        with_fixes(&triggers);
        triggers.triggers.set_remote_queues(desk.clone());
        cx.update(|cx| triggers.triggers.fire("requeue", manual(), cx));
        cx.run_until_parked();

        assert_eq!(
            triggers.record("requeue").last_result,
            Some(FiringResult::Pushed {
                queue: "fixes".to_string(),
                item: 1
            })
        );
        let local = triggers
            .writer
            .read(|read| read_all_items(&read.kv(QUEUES_NAMESPACE)))
            .unwrap();
        assert!(local.is_empty(), "nothing in the local file");
    }
    let record = remote_items(&remote).unwrap();
    assert_eq!(record.items.len(), 1);
    assert_eq!(record.items[0].item.pushed.by, "trigger requeue");
    assert_eq!(record.items[0].holder, None);

    // A lane of this engine pulls it from the remote.
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let remotes = RemoteQueues::default();
    remotes.set("p", Some(desk));
    register(cx, &book("p", FIXES), &remotes);
    let _started = bench.start(cx).await;
    let record = remote_items(&remote).unwrap();
    assert_eq!(record.items[0].holder, Some(engine("desk")));
    assert_eq!(
        record.items[0].item.claim.as_ref().unwrap().run,
        job_run(&bench, 1)
    );
}

#[gpui::test]
fn local_authority_trigger_push_stays_in_the_local_file(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let triggers = Bench::new("p", &pusher(), cx);
    with_fixes(&triggers);
    cx.update(|cx| triggers.triggers.fire("requeue", manual(), cx));
    cx.run_until_parked();

    let local = triggers
        .writer
        .read(|read| read_all_items(&read.kv(QUEUES_NAMESPACE)))
        .unwrap();
    assert_eq!(local.len(), 1);
    assert_eq!((remote.swaps(), remote.reads()), (0, 0));
}

#[gpui::test]
fn remote_authority_copying_trigger_copies_the_items_pushed_on_the_remote(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let desk = store(&remote, "desk");
    let laptop = store(&remote, "laptop");
    let bench = Bench::new(
        "p",
        &file(&[entry(
            "watcher",
            "{ queue = \"fixes\", consume = false }",
            "{ workflow = \"note\", inputs = { failing = \"item.test\" } }",
            "",
        )]),
        cx,
    );
    with_fixes(&bench);
    bench.triggers.set_remote_queues(desk);
    futures::executor::block_on(laptop.enqueue("fixes", "id-1", text("older"), "kim")).unwrap();
    let _book = crate::trigger_settle_tests::start_writer(&bench.triggers, cx);
    assert!(
        bench.engine.requests().is_empty(),
        "an older item is not copied"
    );
    assert_eq!(bench.record("watcher").copied_through, Some(1));

    futures::executor::block_on(laptop.enqueue("fixes", "id-2", text("parser::nested"), "kim"))
        .unwrap();
    cx.update(|cx| bench.triggers.evaluate_queues(cx));
    cx.run_until_parked();

    assert_eq!(bench.engine.requests().len(), 1);
    assert_eq!(bench.record("watcher").copied_through, Some(2));
    let record = remote_items(&remote).unwrap();
    assert!(record.items.iter().all(|remote| remote.holder.is_none()));
}

fn nightly_bench(cx: &mut TestAppContext) -> Bench {
    Bench::new("p", &file(&[nightly("")]), cx)
}

#[gpui::test]
fn remote_authority_due_trigger_fires_once_through_its_mark(cx: &mut TestAppContext) {
    let bench = nightly_bench(cx);
    let remote = Arc::new(FakeRemote::default());
    bench.triggers.set_remote_marks(marks(&remote, "desk"));

    bench.at(hours(3));
    bench.sweep(cx);
    assert_eq!(bench.engine.requests().len(), 1);
    let mark: TriggerMark =
        toml::from_str(&remote.body(&trigger_key("nightly").unwrap()).unwrap()).unwrap();
    assert_eq!(mark.engine, engine("desk"));
    assert!(mark.last_slot().is_some());

    // The same due time on the next sweep: the mark is there, so nothing fires again.
    bench.sweep(cx);
    assert_eq!(bench.engine.requests().len(), 1);
}

#[gpui::test]
fn remote_authority_another_engines_mark_stops_this_engines_firing(cx: &mut TestAppContext) {
    let bench = nightly_bench(cx);
    let remote = Arc::new(FakeRemote::default());
    bench.triggers.set_remote_marks(marks(&remote, "desk"));
    bench.at(hours(3));
    let other = marks(&remote, "laptop");
    let won = futures::executor::block_on(
        other.mark("nightly", crate::triggers_tests::base() + hours(3)),
    );
    assert!(matches!(
        won.unwrap(),
        crate::remote_triggers::MarkOutcome::Won
    ));

    bench.sweep(cx);

    assert!(bench.engine.requests().is_empty(), "laptop fired that time");
}

#[gpui::test]
fn local_authority_due_trigger_fires_with_no_remote_mark(cx: &mut TestAppContext) {
    let bench = nightly_bench(cx);
    let remote = Arc::new(FakeRemote::default());

    bench.at(hours(3));
    bench.sweep(cx);

    assert_eq!(bench.engine.requests().len(), 1);
    assert!(remote.body(&trigger_key("nightly").unwrap()).is_none());
    assert_eq!((remote.swaps(), remote.reads()), (0, 0));
}

fn set_scope(cx: &mut TestAppContext, runner: Option<&str>) {
    cx.update(|cx| {
        bongos_lanes::EngineScope {
            runner: runner.map(str::to_string),
            only_kind: None,
        }
        .set(cx)
    });
}

// Invariant: an engine that is not the hosted runner of the trigger's lane kind never marks or
// fires a due workflow timer trigger; the hosted dispatcher owns it.
#[gpui::test]
fn remote_authority_desktop_engine_leaves_a_hosted_kind_timer_trigger_unmarked_and_unfired(
    cx: &mut TestAppContext,
) {
    let bench = nightly_bench(cx);
    let remote = Arc::new(FakeRemote::default());
    bench.triggers.set_remote_marks(marks(&remote, "desk"));
    bench
        .triggers
        .set_hosted_trigger_runner(Some("gh".to_string()));
    set_scope(cx, None);

    bench.at(hours(3));
    bench.sweep(cx);

    assert!(bench.engine.requests().is_empty());
    assert_eq!(remote.body(&trigger_key("nightly").unwrap()), None);
    assert_eq!(remote.swaps(), 0);
    assert_eq!(bench.record("nightly"), crate::TriggerRecord::default());
}

#[gpui::test]
fn remote_authority_hosted_runner_fires_and_marks_a_hosted_kind_timer_trigger(
    cx: &mut TestAppContext,
) {
    let bench = nightly_bench(cx);
    let remote = Arc::new(FakeRemote::default());
    bench.triggers.set_remote_marks(marks(&remote, "gh"));
    bench
        .triggers
        .set_hosted_trigger_runner(Some("gh".to_string()));
    set_scope(cx, Some("gh"));

    bench.at(hours(3));
    bench.sweep(cx);

    assert_eq!(bench.engine.requests().len(), 1);
    assert!(remote.body(&trigger_key("nightly").unwrap()).is_some());
}

#[gpui::test]
fn remote_authority_desktop_engine_still_fires_and_marks_a_local_kind_timer_trigger(
    cx: &mut TestAppContext,
) {
    let bench = nightly_bench(cx);
    let remote = Arc::new(FakeRemote::default());
    bench.triggers.set_remote_marks(marks(&remote, "desk"));
    bench.triggers.set_hosted_trigger_runner(None);
    set_scope(cx, None);

    bench.at(hours(3));
    bench.sweep(cx);

    assert_eq!(bench.engine.requests().len(), 1);
    assert!(remote.body(&trigger_key("nightly").unwrap()).is_some());
}

fn consumer(action: &str) -> String {
    file(&[entry(
        "fixer",
        "{ queue = \"fixes\", consume = true }",
        action,
        "",
    )])
}

const FIX: &str = "{ workflow = \"fix\", inputs = { failing = \"item.test\" } }";

/// A consumer of `fixes` on engine `desk`, its writer started, over the remote `remote`.
fn consumer_bench(
    action: &str,
    remote: &Arc<FakeRemote>,
    cx: &mut TestAppContext,
) -> (Bench, crate::TriggerBook) {
    let bench = Bench::new("p", &consumer(action), cx);
    with_fixes(&bench);
    bench.triggers.set_remote_queues(store(remote, "desk"));
    let book = crate::trigger_settle_tests::start_writer(&bench.triggers, cx);
    (bench, book)
}

fn evaluate(bench: &Bench, cx: &mut TestAppContext) {
    cx.update(|cx| bench.triggers.evaluate_queues(cx));
    cx.run_until_parked();
}

fn local_items(bench: &Bench) -> Vec<bongos_pools_model::Item> {
    bench
        .writer
        .read(|read| read_all_items(&read.kv(QUEUES_NAMESPACE)))
        .unwrap()
}

fn started_run(bench: &Bench, index: usize) -> String {
    bench.engine.requests()[index].run_id.clone().unwrap()
}

#[gpui::test]
fn remote_authority_consumer_takes_each_remote_item_once_and_settles_it(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let laptop = store(&remote, "laptop");
    let (bench, _book) = consumer_bench(FIX, &remote, cx);
    futures::executor::block_on(laptop.enqueue("fixes", "id-1", text("older"), "kim")).unwrap();
    // Another engine's consumer took the first item: this engine never takes it too.
    futures::executor::block_on(laptop.take("fixes", ClaimBy::Trigger("fixer".into()), "far"))
        .unwrap()
        .unwrap();
    futures::executor::block_on(laptop.enqueue("fixes", "id-2", text("parser::nested"), "kim"))
        .unwrap();

    evaluate(&bench, cx);

    assert_eq!(bench.engine.requests().len(), 1);
    let run = started_run(&bench, 0);
    let record = remote_items(&remote).unwrap();
    assert_eq!(record.items[0].holder, Some(engine("laptop")));
    assert_eq!(record.items[1].holder, Some(engine("desk")));
    assert_eq!(record.items[1].item.state, ItemState::Claimed);
    assert_eq!(record.items[1].item.claim.as_ref().unwrap().run, run);
    let local = local_items(&bench);
    assert_eq!(local.len(), 1, "the claimed copy is kept to settle it");
    assert_eq!(local[0].claim.as_ref().unwrap().run, run);

    // A second evaluation takes nothing more: the run is live and the first item is held.
    evaluate(&bench, cx);
    assert_eq!(bench.engine.requests().len(), 1);

    cx.update(|cx| bench.engine.change(&run, RunStatus::Succeeded, cx));
    cx.run_until_parked();

    let record = remote_items(&remote).unwrap();
    assert_eq!(record.items[1].holder, None);
    assert_eq!(record.items[1].item.state, ItemState::Done);
    assert!(record.items[1].item.claim.is_none());
    assert_eq!(record.items[0].holder, Some(engine("laptop")));
    assert_eq!(local_items(&bench)[0].state, ItemState::Done);
    assert_eq!(bench.engine.requests().len(), 1, "consumed exactly once");
}

#[gpui::test]
fn remote_authority_consumer_cancelled_run_reopens_the_remote_item_and_takes_it_again(
    cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let (bench, _book) = consumer_bench(FIX, &remote, cx);
    futures::executor::block_on(store(&remote, "laptop").enqueue(
        "fixes",
        "id-1",
        text("parser::nested"),
        "kim",
    ))
    .unwrap();
    evaluate(&bench, cx);
    let run = started_run(&bench, 0);

    cx.update(|cx| bench.engine.change(&run, RunStatus::Cancelled, cx));
    cx.run_until_parked();

    // Reopened on the remote with no attempt, and taken again by this engine for a new run.
    assert_eq!(bench.engine.requests().len(), 2);
    let next = started_run(&bench, 1);
    assert_ne!(next, run);
    let record = remote_items(&remote).unwrap();
    assert_eq!(record.items[0].holder, Some(engine("desk")));
    assert_eq!(record.items[0].item.attempts, 0);
    assert_eq!(record.items[0].item.claim.as_ref().unwrap().run, next);
}

#[gpui::test]
fn remote_authority_refused_consumer_start_reopens_the_remote_item(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let (bench, _book) = consumer_bench(FIX, &remote, cx);
    *bench.engine.refuse.borrow_mut() = Some(Refusal::new(
        RefusalKind::MissingInput,
        "Input `target` is missing.",
        "",
    ));
    futures::executor::block_on(store(&remote, "laptop").enqueue(
        "fixes",
        "id-1",
        text("parser::nested"),
        "kim",
    ))
    .unwrap();

    evaluate(&bench, cx);

    // Open on the remote for any engine; the refusal stays on this engine's copy, which skips it.
    let record = remote_items(&remote).unwrap();
    assert_eq!(record.items[0].holder, None);
    assert_eq!(record.items[0].item.state, ItemState::Open);
    assert!(record.items[0].item.refused.is_none());
    assert!(local_items(&bench)[0].refused.is_some());
    evaluate(&bench, cx);
    assert_eq!(bench.engine.requests().len(), 1);
}

#[gpui::test]
fn remote_authority_dispatcher_consumer_ends_the_remote_item_done(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let (bench, _book) = consumer_bench("{ dispatcher = {} }", &remote, cx);
    futures::executor::block_on(store(&remote, "laptop").enqueue(
        "fixes",
        "id-1",
        text("parser::nested"),
        "kim",
    ))
    .unwrap();

    evaluate(&bench, cx);

    assert_eq!(bench.host.lanes_started.borrow().len(), 1);
    let record = remote_items(&remote).unwrap();
    assert_eq!(record.items[0].holder, None);
    assert_eq!(record.items[0].item.state, ItemState::Done);
    evaluate(&bench, cx);
    assert_eq!(bench.host.lanes_started.borrow().len(), 1, "consumed once");
}

#[gpui::test]
async fn remote_authority_reconcile_settles_the_remote_item(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let remote = Arc::new(FakeRemote::default());
    let remotes = RemoteQueues::default();
    let desk = store(&remote, "desk");
    remotes.set("p", Some(desk.clone()));
    desk.enqueue("fixes", "id-1", text("crates/a::b"), "kim")
        .await
        .unwrap();
    // A take whose run never started: the writer died between the pick and the start.
    let taken = desk
        .take("fixes", ClaimBy::Lane("build-1".into()), "never-started")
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
    let pulls = QueuePulls::new(book, clock()).with_remotes(remotes);

    let reconciled = cx
        .update(|cx| pulls.reconcile_claims("p", &bench.writer, bench.engine.as_ref(), cx))
        .unwrap();

    assert_eq!(reconciled.reopened, [taken.seq]);
    let record = remote_items(&remote).unwrap();
    assert_eq!(record.items[0].holder, None);
    assert_eq!(record.items[0].item.state, ItemState::Open);
    assert!(record.items[0].item.claim.is_none());
}

// Links (`queues.links` on) under a remote authority.

/// Registers the queue pulls of `book` over `remotes` with `queues.links` on.
fn register_linked(
    cx: &mut TestAppContext,
    book: &QueueBook,
    remotes: &RemoteQueues,
) -> Arc<QueuePulls> {
    let pulls = Arc::new(QueuePulls::new(book.clone(), clock()).with_remotes(remotes.clone()));
    pulls.set_links(true);
    cx.update(|cx| PickExtensions::register(pulls.clone(), cx));
    pulls
}

/// A desk engine of project `p` over a new remote, its pulls not registered: the remote, the
/// desk's store and the remote queues naming it.
fn desk_remote() -> (Arc<FakeRemote>, Arc<RemoteQueueStore>, RemoteQueues) {
    let remote = Arc::new(FakeRemote::default());
    let desk = store(&remote, "desk");
    let remotes = RemoteQueues::default();
    remotes.set("p", Some(desk.clone()));
    (remote, desk, remotes)
}

/// Item `seq` of `queue` with id `<queue>-<seq>`, open, pushed at `at`, changed by `change`.
fn fix(queue: &str, seq: u64, at: &str, change: impl FnOnce(&mut Item)) -> Item {
    let mut item = Item {
        scope: None,
        id: format!("{queue}-{seq}"),
        queue: queue.to_string(),
        seq,
        fields: text("t"),
        state: ItemState::Open,
        attempts: 0,
        claim: None,
        failures: Vec::new(),
        pushed: Stamp {
            by: "kim".to_string(),
            at: at.to_string(),
        },
        ended: None,
        unattended: None,
        refused: None,
        before: Vec::new(),
        after: Vec::new(),
        link_notes: Vec::new(),
        healing: None,
        areas: Vec::new(),
        paths: Vec::new(),
    };
    change(&mut item);
    item
}

/// `item` claimed by engine `holder`.
fn held_by(holder: &str, mut item: Item) -> RemoteItem {
    item.state = ItemState::Claimed;
    item.claim = Some(Claim {
        by: ClaimBy::Lane("build-1".to_string()),
        run: "far".to_string(),
        since: NOW.to_string(),
    });
    RemoteItem {
        holder: Some(engine(holder)),
        run: None,
        item,
    }
}

fn open(item: Item) -> RemoteItem {
    RemoteItem {
        holder: None,
        run: None,
        item,
    }
}

/// Writes the record of `queue` with `items`, one sequence on from the record there, as another
/// engine's swap would.
fn put_record(remote: &FakeRemote, queue: &str, items: Vec<RemoteItem>) {
    let key = queue_key(queue).unwrap();
    let sequence = remote.body(&key).map_or(0, |body| {
        toml::from_str::<QueueRecord>(&body).unwrap().sequence
    }) + 1;
    let record = QueueRecord {
        sequence,
        items,
        ..QueueRecord::default()
    };
    remote.put(key, &toml::to_string(&record).unwrap());
}

fn record_of(remote: &FakeRemote, queue: &str) -> QueueRecord {
    toml::from_str(&remote.body(&queue_key(queue).unwrap()).unwrap()).unwrap()
}

fn item_link(id: &str) -> Link {
    Link {
        kind: LinkKind::Item,
        ..task_link(id)
    }
}

fn held(task: &str, fix: &str, exhausted: bool) -> Holds {
    Holds::Ready(
        [(
            TaskId::new(task),
            WaitReason::Fix {
                fix: fix.to_string(),
                exhausted,
                note: None,
            },
        )]
        .into(),
    )
}

fn holds_of(pulls: &QueuePulls, bench: &LaneBench) -> Holds {
    let graph = bench.host.graph.borrow().clone();
    bench
        .writer
        .read(|read| Ok(pulls.holds(read, "p", &graph)))
        .unwrap()
}

async fn refresh(pulls: &QueuePulls, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| pulls.refresh("p", cx)).await
}

fn dry_run_lines(pulls: &QueuePulls) -> Vec<String> {
    pulls.explain("p", &LanesState::default(), &lane_table(1, "before_picker"))
}

// Two engines taking at once: the desk's swap is lost to the laptop's take of the fix the desk
// chose, and the desk decides again from the new read. Neither takes one item twice, and the fix
// that comes after the laptop's (still open on the desk's first read) is not taken.
#[gpui::test]
async fn remote_links_two_engines_taking_at_once_never_take_one_item_or_a_fix_after_a_live_one(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let (remote, _desk, remotes) = desk_remote();
    register_linked(cx, &book, &remotes);
    put_record(
        &remote,
        "fixes",
        vec![
            open(fix("fixes", 1, EARLIER, |_| {})),
            open(fix("fixes", 2, EARLIER, |item| {
                item.after = vec![item_link("fixes-1")]
            })),
            open(fix("fixes", 3, NOW, |_| {})),
        ],
    );
    let laptop = store(&remote, "laptop");
    remote.before_next_swap(move || {
        // Inside the desk's swap, so polled here: the remote's answers are ready at once.
        let taken = futures::FutureExt::now_or_never(laptop.take(
            "fixes",
            ClaimBy::Lane("build-1".to_string()),
            "far",
        ))
        .expect("the remote answers at once")
        .unwrap()
        .unwrap();
        assert_eq!(taken.id, "fixes-1");
    });

    let _started = bench.start(cx).await;

    assert_eq!(remote.lost_swaps(), 1, "the desk's first swap was lost");
    let record = record_of(&remote, "fixes");
    let holders: Vec<Option<String>> = record
        .items
        .iter()
        .map(|item| item.holder.as_ref().map(ToString::to_string))
        .collect();
    assert_eq!(
        holders,
        [Some("laptop".to_string()), None, Some("desk".to_string())]
    );
    assert_eq!(record.items[1].item.state, ItemState::Open);
    let local = items(&bench.writer);
    assert_eq!(local.len(), 1);
    assert_eq!(local[0].id, "fixes-3");
}

/// A remote `fixes` record of item 1 (unplaced, pushed half an hour before `NOW`) and item 2
/// (placed, pushed at `NOW`), a lane pulling it with `queues.fix_scope` set to `scope`; the remote once the lane picked.
async fn scoped_remote(cx: &mut TestAppContext, scope: bool, reachable: bool) -> Arc<FakeRemote> {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let (remote, _desk, remotes) = desk_remote();
    let pulls = register_linked(cx, &book, &remotes);
    pulls.set_fix_scope(scope);
    put_record(
        &remote,
        "fixes",
        vec![
            open(fix("fixes", 1, "2026-03-01T09:30:00Z", |_| {})),
            open(fix("fixes", 2, NOW, |item| {
                item.areas = vec!["editor".to_string()]
            })),
        ],
    );
    remote.set_unreachable(!reachable);
    let _started = bench.start(cx).await;
    remote
}

fn taken_ids(remote: &FakeRemote) -> Vec<String> {
    record_of(remote, "fixes")
        .items
        .iter()
        .filter(|item| item.holder.is_some())
        .map(|item| item.item.id.clone())
        .collect()
}

// Under a remote authority a placed item goes before an older unplaced one inside the grace.
#[gpui::test]
async fn remote_fix_scope_on_takes_the_placed_fix_first(cx: &mut TestAppContext) {
    let remote = scoped_remote(cx, true, true).await;
    assert_eq!(taken_ids(&remote), ["fixes-2"]);
}

// With the setting off the older unplaced item goes first.
#[gpui::test]
async fn remote_fix_scope_off_takes_the_older_fix_first(cx: &mut TestAppContext) {
    let remote = scoped_remote(cx, false, true).await;
    assert_eq!(taken_ids(&remote), ["fixes-1"]);
}

// A queue that cannot be read takes nothing, under the setting as without it.
#[gpui::test]
async fn remote_fix_scope_on_with_the_queue_unreadable_takes_nothing(cx: &mut TestAppContext) {
    let remote = scoped_remote(cx, true, false).await;
    remote.set_unreachable(false);
    assert!(taken_ids(&remote).is_empty());
}

// Of two queues, the one holding the placed item is pulled first.
#[gpui::test]
async fn remote_fix_scope_on_pulls_the_queue_with_the_placed_fix_first(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &queues_table(1, &["docs", "fixes"]), &[]);
    let book = book("p", &two_queues());
    let (remote, _desk, remotes) = desk_remote();
    let pulls = register_linked(cx, &book, &remotes);
    pulls.set_fix_scope(true);
    put_record(
        &remote,
        "docs",
        vec![open(fix("docs", 1, "2026-03-01T09:30:00Z", |_| {}))],
    );
    put_record(
        &remote,
        "fixes",
        vec![open(fix("fixes", 1, NOW, |item| {
            item.paths = vec!["a/**".to_string()]
        }))],
    );
    let _started = bench.start(cx).await;
    assert_eq!(taken_ids(&remote), ["fixes-1"]);
}

// The holds read no queue of their own: a pass over three free lanes reads the queue the links
// are in once (its refresh), while each lane's take reads the queue it pulls.
#[gpui::test]
async fn remote_links_a_pass_over_three_free_lanes_reads_each_queue_once(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &queues_table(3, &["docs"]), &["a"]);
    let book = book("p", &two_queues());
    let (remote, _desk, remotes) = desk_remote();
    register_linked(cx, &book, &remotes);
    put_record(
        &remote,
        "fixes",
        vec![held_by(
            "laptop",
            fix("fixes", 1, NOW, |item| item.before = vec![task_link("a")]),
        )],
    );
    let started = bench.start(cx).await;
    let dispatcher = started.dispatcher.unwrap();
    assert!(bench.engine.job_tasks().is_empty(), "a is held");
    let fixes = queue_key("fixes").unwrap();
    let docs = queue_key("docs").unwrap();
    let (fixes_before, docs_before) = (remote.reads_of(&fixes), remote.reads_of(&docs));

    pick_now(&dispatcher, cx);

    assert_eq!(remote.reads_of(&fixes) - fixes_before, 1, "one refresh");
    assert_eq!(
        remote.reads_of(&docs) - docs_before,
        1 + 3,
        "a refresh and three takes"
    );
    assert!(bench.engine.job_tasks().is_empty());
}

// On engine start no lane picks before the first refresh of the queues lands, so a task a remote
// fix comes before never starts in that window; once it lands, the lanes pick around the hold.
#[gpui::test]
async fn remote_links_no_lane_picks_before_the_first_refresh_lands(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &queues_table(1, &["docs"]), &["a", "b"]);
    let book = book("p", &two_queues());
    let (remote, _desk, remotes) = desk_remote();
    register_linked(cx, &book, &remotes);
    put_record(
        &remote,
        "fixes",
        vec![held_by(
            "laptop",
            fix("fixes", 1, NOW, |item| item.before = vec![task_link("a")]),
        )],
    );
    let gate = remote.gate_next_read_of(queue_key("fixes").unwrap(), &cx.background_executor);

    let _started = bench.start(cx).await;
    assert!(
        bench.engine.job_tasks().is_empty(),
        "no pick before the refresh"
    );

    gate.send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(bench.engine.job_tasks(), ["b"], "a stays held");
}

// Lane A takes a fix pushed after the last refresh; its read updates the cache, so lane B's holds
// in the same pass keep the task the fix comes before.
#[gpui::test]
async fn remote_links_a_fix_one_lane_takes_holds_its_task_for_the_next_lane_in_the_same_pass(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(2, "before_picker", ""), &["b"]);
    let book = book("p", FIXES);
    let (remote, _desk, remotes) = desk_remote();
    register_linked(cx, &book, &remotes);
    // The laptop's fix holds b, so the lanes wait.
    let laptops = held_by(
        "laptop",
        fix("fixes", 1, NOW, |item| item.before = vec![task_link("b")]),
    );
    put_record(&remote, "fixes", vec![laptops.clone()]);
    let started = bench.start(cx).await;
    let dispatcher = started.dispatcher.unwrap();
    assert!(bench.engine.job_tasks().is_empty());

    // Task a appears and a fix that comes before it is pushed, both after the last refresh.
    *bench.host.graph.borrow_mut() = graph(&["a", "b"]);
    put_record(
        &remote,
        "fixes",
        vec![
            laptops,
            open(fix("fixes", 2, NOW, |item| {
                item.before = vec![task_link("a")]
            })),
        ],
    );
    pick_now(&dispatcher, cx);

    assert_eq!(bench.engine.job_tasks(), [""], "the fix, and a is held");
    assert_eq!(
        record_of(&remote, "fixes").items[1].holder,
        Some(engine("desk"))
    );
}

// A failed refresh adds no hold and keeps the cached view, whose holds continue; the dry run says
// the queue could not be read. A first refresh that fails leaves the queue ready with no hold.
#[gpui::test]
async fn remote_links_a_failed_refresh_keeps_the_cached_holds_and_the_dry_run_says_so(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &["a"]);
    let book = book("p", FIXES);
    let (remote, _desk, remotes) = desk_remote();
    let pulls = QueuePulls::new(book.clone(), clock()).with_remotes(remotes.clone());
    pulls.set_links(true);
    put_record(
        &remote,
        "fixes",
        vec![open(fix("fixes", 1, NOW, |item| {
            item.before = vec![task_link("a")]
        }))],
    );
    assert!(refresh(&pulls, cx).await);
    assert_eq!(holds_of(&pulls, &bench), held("a", "fixes#1", false));
    assert!(dry_run_lines(&pulls).is_empty());

    remote.set_unreachable(true);
    assert!(!refresh(&pulls, cx).await, "the cache did not change");
    assert_eq!(holds_of(&pulls, &bench), held("a", "fixes#1", false));
    let lines = dry_run_lines(&pulls);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].starts_with("queue fixes: queue fixes could not be read: "),
        "{lines:?}"
    );
    assert!(lines[0].contains("the remote did not answer"), "{lines:?}");
    assert!(lines[0].contains("still applies"), "{lines:?}");

    // The next refresh that reads clears it.
    remote.set_unreachable(false);
    assert!(!refresh(&pulls, cx).await);
    assert!(dry_run_lines(&pulls).is_empty());

    // A first refresh that fails: ready, holding nothing, and said.
    let first = QueuePulls::new(book, clock()).with_remotes(remotes);
    first.set_links(true);
    remote.set_unreachable(true);
    assert!(refresh(&first, cx).await, "a failed first landing counts");
    assert_eq!(holds_of(&first, &bench), Holds::default());
    let lines = dry_run_lines(&first);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("queue fixes could not be read") && !lines[0].contains("still applies"),
        "{lines:?}"
    );
}

// Links pushed by one engine hold a task on the other once its refresh read them; before its
// first refresh the other engine's holds are not ready, and a queue with no record holds nothing.
#[gpui::test]
async fn remote_links_pushed_by_one_engine_hold_a_task_on_the_other_after_its_refresh(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &["a"]);
    let book = book("p", FIXES);
    let (remote, _desk, remotes) = desk_remote();
    let pulls = QueuePulls::new(book.clone(), clock()).with_remotes(remotes.clone());
    pulls.set_links(true);

    assert_eq!(
        holds_of(&pulls, &bench),
        Holds::NotReady("queue fixes not read yet".to_string())
    );
    // Two refreshes at once: the first landing changed the cache once.
    let (one, two) = cx.update(|cx| (pulls.refresh("p", cx), pulls.refresh("p", cx)));
    let mut landed = [one.await, two.await];
    landed.sort();
    assert_eq!(landed, [false, true]);
    assert_eq!(holds_of(&pulls, &bench), Holds::default(), "no record");

    // The laptop pushes a fix that comes before a.
    let laptop = store(&remote, "laptop");
    let pushed = laptop
        .enqueue("fixes", "fixes-1", text("t"), "kim")
        .await
        .unwrap();
    let mut linked = pushed;
    linked.before = vec![task_link("a")];
    put_record(&remote, "fixes", vec![open(linked)]);
    assert_eq!(holds_of(&pulls, &bench), Holds::default(), "not read yet");
    assert!(refresh(&pulls, cx).await);
    assert_eq!(holds_of(&pulls, &bench), held("a", "fixes#1", false));
    assert!(!refresh(&pulls, cx).await, "never true when unchanged");

    // With the setting off nothing is read or held.
    let off = QueuePulls::new(book, clock()).with_remotes(remotes);
    let reads = remote.reads();
    assert!(!refresh(&off, cx).await);
    assert_eq!(remote.reads(), reads);
    assert_eq!(holds_of(&off, &bench), Holds::default());
}

// With links on, no lane picks before the verified commit's queues are in the book: a fix pushed
// before the lanes started is not passed over by a pick that does not know its queue yet.
#[gpui::test]
async fn links_hold_every_pick_until_the_book_has_the_projects_queues(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &["a"]);
    let book = QueueBook::default();
    let pulls = QueuePulls::new(book.clone(), clock());
    pulls.set_links(true);
    assert_eq!(
        holds_of(&pulls, &bench),
        Holds::NotReady("the queues of the verified commit not read yet".to_string())
    );
    book.set_text("p", FIXES);
    assert_eq!(holds_of(&pulls, &bench), Holds::default());

    let off = QueuePulls::new(QueueBook::default(), clock());
    assert_eq!(holds_of(&off, &bench), Holds::default());
}

// A swap that took an item whose local transaction never committed (the engine stopped between
// them) leaves the item taken by this engine on the remote: its holds continue until it is
// settled.
#[gpui::test]
async fn remote_links_an_item_taken_without_its_local_copy_keeps_holding_until_settled(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &["a"]);
    let book = book("p", FIXES);
    let (remote, desk, remotes) = desk_remote();
    let pulls = QueuePulls::new(book, clock()).with_remotes(remotes);
    pulls.set_links(true);
    put_record(
        &remote,
        "fixes",
        vec![open(fix("fixes", 1, NOW, |item| {
            item.before = vec![task_link("a")]
        }))],
    );
    let taken = desk
        .take("fixes", ClaimBy::Lane("build-1".to_string()), "lost")
        .await
        .unwrap()
        .unwrap();

    assert!(refresh(&pulls, cx).await);
    assert_eq!(holds_of(&pulls, &bench), held("a", "fixes#1", false));
    assert_eq!(
        record_of(&remote, "fixes").items[0].holder,
        Some(engine("desk"))
    );

    let mut done = taken;
    done.state = ItemState::Done;
    done.claim = None;
    assert!(desk.settle(&done).await.unwrap());
    assert!(refresh(&pulls, cx).await);
    assert_eq!(holds_of(&pulls, &bench), Holds::default());
}

/// The record of `docs` with its one item linked after `fixes-1`, which the lanes pull, while the
/// links span `fixes` and `docs`.
fn docs_after_a_fix(remote: &FakeRemote) {
    put_record(
        remote,
        "docs",
        vec![open(fix("docs", 1, EARLIER, |item| {
            item.after = vec![item_link("fixes-1")]
        }))],
    );
}

fn docs_taken(remote: &FakeRemote) -> bool {
    record_of(remote, "docs").items[0].holder.is_some()
}

// On engine start, before the first refresh of the other queue lands, a fix linked after an open
// item of that queue is not taken: an `after` item the take cannot see is not known to be done.
#[gpui::test]
async fn remote_links_a_fix_after_an_item_of_an_unread_queue_is_not_taken_on_start(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &queues_table(1, &["docs"]), &[]);
    let book = book("p", &two_queues());
    let (remote, _desk, remotes) = desk_remote();
    register_linked(cx, &book, &remotes);
    put_record(&remote, "fixes", vec![open(fix("fixes", 1, NOW, |_| {}))]);
    docs_after_a_fix(&remote);
    let gate = remote.gate_next_read_of(queue_key("fixes").unwrap(), &cx.background_executor);

    let _started = bench.start(cx).await;
    assert!(!docs_taken(&remote), "fixes not read yet");

    gate.send(()).unwrap();
    cx.run_until_parked();
    assert!(!docs_taken(&remote), "fixes-1 is open");
    assert!(items(&bench.writer).is_empty());
}

// On engine start a live fix of an unread queue linked before an item of a pulled queue (which
// has no `after` link back) keeps that item from being taken: nothing is taken before the first
// refresh lands, then the item is held until the fix is done.
#[gpui::test]
async fn remote_links_an_item_a_fix_of_an_unread_queue_comes_before_is_not_taken_on_start(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &queues_table(1, &["docs"]), &[]);
    let book = book("p", &two_queues());
    let (remote, _desk, remotes) = desk_remote();
    register_linked(cx, &book, &remotes);
    let before_docs = |item: &mut Item| item.before = vec![item_link("docs-1")];
    put_record(
        &remote,
        "fixes",
        vec![open(fix("fixes", 1, NOW, before_docs))],
    );
    put_record(&remote, "docs", vec![open(fix("docs", 1, EARLIER, |_| {}))]);
    let gate = remote.gate_next_read_of(queue_key("fixes").unwrap(), &cx.background_executor);

    let started = bench.start(cx).await;
    let dispatcher = started.dispatcher.unwrap();
    assert!(!docs_taken(&remote), "fixes not read yet");

    gate.send(()).unwrap();
    cx.run_until_parked();
    assert!(!docs_taken(&remote), "fixes-1 is open");
    pick_now(&dispatcher, cx);
    assert!(!docs_taken(&remote), "fixes-1 is still open");

    put_record(
        &remote,
        "fixes",
        vec![open(fix("fixes", 1, NOW, |item| {
            before_docs(item);
            item.state = ItemState::Done;
        }))],
    );
    pick_now(&dispatcher, cx);
    assert!(docs_taken(&remote), "fixes-1 is done");
}

// After a refresh, an item pushed to another queue since, with a fix linked after it, keeps that
// fix from being taken although the cache does not hold the item yet; once it is done the fix is
// taken.
#[gpui::test]
async fn remote_links_a_fix_after_an_item_pushed_since_the_refresh_is_not_taken(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &queues_table(1, &["docs"]), &[]);
    let book = book("p", &two_queues());
    let (remote, _desk, remotes) = desk_remote();
    register_linked(cx, &book, &remotes);
    let started = bench.start(cx).await;
    let dispatcher = started.dispatcher.unwrap();

    put_record(&remote, "fixes", vec![open(fix("fixes", 1, NOW, |_| {}))]);
    docs_after_a_fix(&remote);
    let gate = remote.gate_next_read_of(queue_key("fixes").unwrap(), &cx.background_executor);
    pick_now(&dispatcher, cx);
    assert!(!docs_taken(&remote), "fixes-1 is not in the cache yet");

    gate.send(()).unwrap();
    cx.run_until_parked();
    assert!(!docs_taken(&remote), "fixes-1 is open");

    put_record(
        &remote,
        "fixes",
        vec![open(fix("fixes", 1, NOW, |item| {
            item.state = ItemState::Done
        }))],
    );
    pick_now(&dispatcher, cx);
    assert!(docs_taken(&remote), "fixes-1 is done");
}

// Across queues the oldest pickable item goes first: a queue whose oldest item waits is not tried
// before a queue with an older pickable item.
#[gpui::test]
async fn remote_links_the_oldest_pickable_item_across_queues_is_taken_first(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &queues_table(1, &["fixes", "docs"]), &[]);
    let book = book("p", &two_queues());
    let (remote, _desk, remotes) = desk_remote();
    let pulls = register_linked(cx, &book, &remotes);
    let started = bench.start(cx).await;
    let dispatcher = started.dispatcher.unwrap();

    put_record(
        &remote,
        "fixes",
        vec![
            held_by("laptop", fix("fixes", 1, EARLIER, |_| {})),
            open(fix("fixes", 2, EARLIER, |item| {
                item.after = vec![item_link("fixes-1")]
            })),
            open(fix("fixes", 3, NOW, |_| {})),
        ],
    );
    put_record(
        &remote,
        "docs",
        vec![open(fix("docs", 1, "2026-03-01T09:30:00Z", |_| {}))],
    );
    assert!(refresh(&pulls, cx).await);
    pick_now(&dispatcher, cx);

    assert!(docs_taken(&remote));
    let fixes = record_of(&remote, "fixes");
    assert!(fixes.items[1].holder.is_none() && fixes.items[2].holder.is_none());
}

/// The holder of each item of `queue`'s record, by engine name.
fn holders_of(remote: &FakeRemote, queue: &str) -> Vec<Option<String>> {
    record_of(remote, queue)
        .items
        .iter()
        .map(|item| item.holder.as_ref().map(ToString::to_string))
        .collect()
}

// The fix a hosted job was planned for is taken from the remote queue ahead of an older fix.
#[gpui::test]
async fn remote_links_the_planned_fix_is_taken_ahead_of_an_older_fix(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let (remote, _desk, remotes) = desk_remote();
    let pulls = register_linked(cx, &book, &remotes);
    put_record(
        &remote,
        "fixes",
        vec![
            open(fix("fixes", 1, EARLIER, |_| {})),
            open(fix("fixes", 2, NOW, |_| {})),
        ],
    );
    pulls.set_pick(Some("fixes-2"));

    let _started = bench.start(cx).await;

    assert_eq!(
        holders_of(&remote, "fixes"),
        [None, Some("desk".to_string())]
    );
}

// The queue holding the planned fix is tried before a queue with an older pickable fix.
#[gpui::test]
async fn remote_links_the_planned_fix_of_a_newer_queue_is_taken_before_an_older_queues_fix(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &queues_table(1, &["fixes", "docs"]), &[]);
    let book = book("p", &two_queues());
    let (remote, _desk, remotes) = desk_remote();
    let pulls = register_linked(cx, &book, &remotes);
    let started = bench.start(cx).await;
    let dispatcher = started.dispatcher.unwrap();

    put_record(&remote, "fixes", vec![open(fix("fixes", 1, NOW, |_| {}))]);
    put_record(
        &remote,
        "docs",
        vec![open(fix("docs", 1, "2026-03-01T09:30:00Z", |_| {}))],
    );
    pulls.set_pick(Some("fixes-1"));
    assert!(refresh(&pulls, cx).await);
    pick_now(&dispatcher, cx);

    assert_eq!(holders_of(&remote, "fixes"), [Some("desk".to_string())]);
    assert_eq!(holders_of(&remote, "docs"), [None]);
}

// A planned fix another engine took leaves the job to the pick it would have made.
#[gpui::test]
async fn remote_links_a_planned_fix_another_engine_took_leaves_the_next_fix(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let (remote, _desk, remotes) = desk_remote();
    let pulls = register_linked(cx, &book, &remotes);
    put_record(
        &remote,
        "fixes",
        vec![
            held_by("laptop", fix("fixes", 1, EARLIER, |_| {})),
            open(fix("fixes", 2, NOW, |_| {})),
        ],
    );
    pulls.set_pick(Some("fixes-1"));

    let _started = bench.start(cx).await;

    assert_eq!(
        holders_of(&remote, "fixes"),
        [Some("laptop".to_string()), Some("desk".to_string())]
    );
}

// Turning the links off forgets the cached views, so turning them on again waits for a refresh.
#[gpui::test]
async fn remote_links_turned_off_and_on_again_wait_for_a_new_refresh(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &["a"]);
    let book = book("p", FIXES);
    let (remote, _desk, remotes) = desk_remote();
    let pulls = QueuePulls::new(book, clock()).with_remotes(remotes);
    pulls.set_links(true);
    assert!(refresh(&pulls, cx).await);
    assert_eq!(holds_of(&pulls, &bench), Holds::default());

    assert!(pulls.set_links(false));
    assert!(pulls.set_links(true));
    assert_eq!(
        holds_of(&pulls, &bench),
        Holds::NotReady("queue fixes not read yet".to_string())
    );

    // A refresh that lands after the links were turned off keeps nothing.
    let gate = remote.gate_next_read_of(queue_key("fixes").unwrap(), &cx.background_executor);
    let landing = cx.update(|cx| pulls.refresh("p", cx));
    assert!(pulls.set_links(false));
    gate.send(()).unwrap();
    assert!(!landing.await);
    assert!(pulls.set_links(true));
    assert_eq!(
        holds_of(&pulls, &bench),
        Holds::NotReady("queue fixes not read yet".to_string())
    );
}
