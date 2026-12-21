//! The engine's queues and scheduled firings under a remote authority and under a local one,
//! over a shared state kept in memory. The clocks are the tests'; nothing sleeps.

use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_lanes::PickExtensions;
use bongos_pools_model::{ClaimBy, ItemState, QUEUES_NAMESPACE};
use bongos_project_repo_model::authority::RetryPolicy;
use bongos_workflow::RunStatus;
use gpui::TestAppContext;

use crate::FiringResult;
use crate::lanes_tests::LaneBench;
use crate::queue_ends_tests::{fail, job_run, set};
use crate::queues::{QueueBook, QueuePulls, RemoteQueues, read_all_items};
use crate::queues_tests::{FIXES, book, clock, items, pulls_table, queues};
use crate::remote_queues::{QueueRecord, RemoteQueueStore, queue_key};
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
