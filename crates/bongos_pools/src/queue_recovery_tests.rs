//! Exhausted items (notify and stop), requeue and close by hand, the reconcile of claims at a
//! writer's start, the `queues` exporter and the dry-run lines, over feature 48's dispatcher with
//! the fake host and run engine of the lane tests and real state stores in temporary directories.
//! The clock is the test's; nothing sleeps.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use bongos_engine_host::WriterParticipant as _;
use bongos_lanes::{
    Dispatcher, ExtensionPick, Holds, JobEngine, PickContext, PickExtension as _, StopCause,
    with_pick_context,
};
use bongos_lanes_model::{LaneId, LaneState, PickGraph, PickTask, TaskId, WaitReason};
use bongos_pools_model::{
    Claim, ClaimBy, Ended, Failure, Item, ItemRefusal, ItemState, QUEUES_NAMESPACE, item_key,
    seq_key,
};
use bongos_project_repo::{
    Git, Identity, LoadedProject, MAIN_BRANCH, ProjectRepo, StateExporter as _, StateHandle,
    StateWriter,
};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_work_engine::project_repos::OpenProjectRepos;
use bongos_workflow::RunStatus;
use futures::StreamExt as _;
use futures::channel::mpsc::UnboundedReceiver;
use gpui::{App, TestAppContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::checks::PoolsForChecks;

use crate::lanes_tests::LaneBench;
use crate::participant::{PoolsParticipant, QueueWatch, watch_queues};
use crate::queue_ends_tests::{
    fail, item, job_run, lane_table, pick_now, put_linked, register, set, task_link,
};
use crate::queues::{
    ExhaustedNotice, QueueBook, QueueClaims, QueueEvent, QueueEvents, QueuePulls, RECONCILE_KEY,
    Reconciled, RunItemClaim, take_exhausted_notices,
};
use crate::queues_exporter::QueuesExporter;
use crate::queues_tests::{
    FIXES, NOW, book, claimed, clock, item_jobs, items, pulls_table, put_item, queues,
};
use crate::{PoolsSettings, QUEUES_FILE};

/// `fixes` with one attempt, stopping its pulling lanes once an item is exhausted.
fn stop_fixes() -> String {
    format!("{FIXES}max_attempts = 1\non_exhausted = \"stop\"\n")
}

const STOP_TEXT: &str = "queue fixes: item exhausted";

/// What a queue watch told: its events and its notices to a person.
struct Told {
    events: RefCell<UnboundedReceiver<QueueEvent>>,
    notices: Rc<RefCell<Vec<(String, String)>>>,
}

impl Told {
    fn events(&self) -> Vec<QueueEvent> {
        let mut events = Vec::new();
        while let Ok(event) = self.events.borrow_mut().try_recv() {
            events.push(event);
        }
        events
    }

    fn notices(&self) -> Vec<(String, String)> {
        self.notices.borrow().clone()
    }
}

/// The queue watch of `project` over `bench`, reconciling with `pulls` and the bench's engine,
/// waking `dispatcher`'s lanes after each queue write.
fn queue_watch(
    project: &str,
    bench: &LaneBench,
    book: &QueueBook,
    claims: &QueueClaims,
    pulls: &Arc<QueuePulls>,
    dispatcher: Option<Dispatcher>,
) -> (QueueWatch, Told) {
    let events = QueueEvents::default();
    let notices: Rc<RefCell<Vec<(String, String)>>> = Rc::default();
    let heard = notices.clone();
    let watch = QueueWatch {
        project: project.to_string(),
        writer: Arc::downgrade(&bench.writer),
        book: book.clone(),
        claims: claims.clone(),
        wake: Rc::new(move |_project: &str, cx: &mut App| {
            if let Some(dispatcher) = &dispatcher {
                dispatcher.pick_now(cx);
            }
        }),
        pulls: Some(pulls.clone()),
        engine: Some(bench.engine.clone() as Rc<dyn JobEngine>),
        events: events.clone(),
        notices: Rc::new(move |project: &str, text: &str, _cx: &mut App| {
            heard
                .borrow_mut()
                .push((project.to_string(), text.to_string()));
        }),
        booked: Rc::new(std::cell::Cell::new(true)),
    };
    let told = Told {
        events: RefCell::new(events.subscribe()),
        notices,
    };
    (watch, told)
}

fn put(writer: &StateWriter, item: &Item) {
    writer
        .transact(|tx| {
            tx.kv(QUEUES_NAMESPACE)
                .put(&item.key(), toml::Value::try_from(item)?)
        })
        .unwrap();
}

/// Item `seq` of `fixes` as stored.
fn stored(writer: &StateWriter, seq: u64) -> Item {
    items(writer)
        .into_iter()
        .find(|item| item.seq == seq)
        .unwrap_or_else(|| panic!("no item {seq}"))
}

/// Puts item `seq` claimed by lane `build-1` with the reserved run `run`.
fn put_claimed(writer: &StateWriter, seq: u64, run: &str, attempts: u32) -> Item {
    put_item(writer, seq, &[("test", "t")]);
    let mut item = stored(writer, seq);
    item.state = ItemState::Claimed;
    item.attempts = attempts;
    item.claim = Some(Claim {
        by: ClaimBy::Lane("build-1".to_string()),
        run: run.to_string(),
        since: NOW.to_string(),
    });
    put(writer, &item);
    item
}

fn failure(attempt: u32, run: &str, reason: &str) -> Failure {
    Failure {
        attempt,
        run: run.to_string(),
        reason: reason.to_string(),
        at: NOW.to_string(),
    }
}

fn reconcile(
    pulls: &QueuePulls,
    project: &str,
    bench: &LaneBench,
    cx: &mut TestAppContext,
) -> Reconciled {
    let reconciled = cx
        .update(|cx| pulls.reconcile_claims(project, &bench.writer, bench.engine.as_ref(), cx))
        .unwrap();
    cx.run_until_parked();
    reconciled
}

fn generation(bench: &LaneBench) -> u64 {
    bench.writer.generation().unwrap()
}

// PRD 11 and Scenario 3: the third failure exhausts the item, which is told exactly once, as a
// `QueueEvent::Exhausted` and a notice; later writes of the queues tell nothing again, and a
// `notify` queue leaves its lanes running.
#[gpui::test]
async fn the_third_failure_exhausts_the_item_and_notifies_once(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let claims = QueueClaims::default();
    let pulls = register(cx, &book, &claims);
    put_item(&bench.writer, 1, &[("test", "t")]);
    let started = bench.start(cx).await;
    let (watch, told) = queue_watch("p", &bench, &book, &claims, &pulls, started.dispatcher);
    cx.update(|cx| watch_queues(watch, cx));

    for attempt in 1..=3u32 {
        let run = job_run(&bench, 1);
        fail(&bench, &run, &format!("node failed: boom {attempt}"), cx);
        if attempt < 3 {
            assert!(told.notices().is_empty(), "attempt {attempt} tells nothing");
        }
    }

    assert_eq!(item(&bench).state, ItemState::Exhausted);
    assert_eq!(
        told.events(),
        [QueueEvent::Exhausted {
            project: "p".to_string(),
            queue: "fixes".to_string(),
            item: 1,
        }]
    );
    assert_eq!(
        told.notices(),
        [(
            "p".to_string(),
            "queue fixes: item 1 exhausted its attempts".to_string()
        )]
    );
    put_item(&bench.writer, 2, &[("test", "u")]);
    cx.run_until_parked();
    assert!(told.events().is_empty(), "told once");
    assert_eq!(told.notices().len(), 1, "told once");
    assert_eq!(
        bench
            .writer
            .read(|read| read.kv(QUEUES_NAMESPACE).scan("exhausted/"))
            .unwrap(),
        [],
        "no notice is owed any more"
    );
    assert_ne!(bench.lane(1).state, LaneState::Stopped);
}

// PRD 12: an exhausted item of a `stop` queue stops every lane pulling from it at its job
// boundary with `StopCause::Extension` (an idle lane at once, a running one once its job ended),
// and a lane started while the item is exhausted stops at once, before it takes work; once the
// item is closed a started lane takes work again.
#[gpui::test]
async fn a_stop_queue_stops_its_pulling_lanes_at_their_boundaries(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(2, "before_picker", ""), &[]);
    let book = book("p", &stop_fixes());
    let claims = QueueClaims::default();
    register(cx, &book, &claims);
    for seq in 1..=3 {
        put_item(&bench.writer, seq, &[("test", "t")]);
    }
    let started = bench.start(cx).await;
    let dispatcher = started.dispatcher.clone().unwrap();
    let first = job_run(&bench, 1);
    let second = job_run(&bench, 2);

    fail(&bench, &first, "node failed: boom", cx);

    assert_eq!(stored(&bench.writer, 1).state, ItemState::Exhausted);
    let stopped = bench.lane(1);
    assert_eq!(stopped.state, LaneState::Stopped);
    assert_eq!(
        stopped.reason,
        Some(WaitReason::Other(STOP_TEXT.to_string()))
    );
    assert!(stopped.job.is_none());
    let running = bench.lane(2);
    assert_eq!(running.state, LaneState::Running);
    assert_eq!(
        running.stop_requested,
        Some(StopCause::Extension {
            text: STOP_TEXT.to_string()
        })
    );
    assert_eq!(job_run(&bench, 2), second, "it finishes its job first");

    set(&bench, &second, RunStatus::Succeeded, cx);
    let stopped = bench.lane(2);
    assert_eq!(stopped.state, LaneState::Stopped);
    assert_eq!(
        stopped.reason,
        Some(WaitReason::Other(STOP_TEXT.to_string()))
    );
    assert_eq!(stored(&bench.writer, 2).state, ItemState::Done);
    assert_eq!(stored(&bench.writer, 3).state, ItemState::Open);

    // Started again while the item is exhausted: it stops before taking work.
    let jobs = item_jobs(&bench).len();
    bench.lanes.resume(&LaneId::new("build", 1)).unwrap();
    pick_now(&dispatcher, cx);
    let _again = bench.start(cx).await;
    let stopped = bench.lane(1);
    assert_eq!(stopped.state, LaneState::Stopped);
    assert_eq!(
        stopped.reason,
        Some(WaitReason::Other(STOP_TEXT.to_string()))
    );
    assert_eq!(item_jobs(&bench).len(), jobs, "no work was taken");
    assert_eq!(stored(&bench.writer, 3).state, ItemState::Open);

    queues("p", &bench.writer, &book)
        .close("fixes", 1, "kim", "known flake")
        .unwrap();
    bench.lanes.resume(&LaneId::new("build", 1)).unwrap();
    pick_now(&dispatcher, cx);
    let _again = bench.start(cx).await;
    assert_eq!(
        stored(&bench.writer, 3).state,
        ItemState::Claimed,
        "once the item is closed a started lane takes work"
    );
}

// PRD 12: a requeue opens an exhausted item with no attempt, keeping its failures and its push
// order and clearing its refused start, so the next pulling lane takes it first.
#[gpui::test]
async fn requeue_resets_attempts_and_the_item_is_taken_first(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    put_item(&bench.writer, 1, &[("test", "first")]);
    let mut exhausted = stored(&bench.writer, 1);
    exhausted.state = ItemState::Exhausted;
    exhausted.attempts = 3;
    exhausted.failures = (1..=3)
        .map(|attempt| failure(attempt, &format!("0190run{attempt}"), "node failed: boom"))
        .collect();
    exhausted.ended = Some(Ended {
        by: "lane build-1".to_string(),
        at: NOW.to_string(),
        why: "attempt 3 of 3 failed".to_string(),
    });
    exhausted.refused = Some(ItemRefusal {
        reason: "no room".to_string(),
        at: NOW.to_string(),
        workflow: Some("fix".to_string()),
    });
    put(&bench.writer, &exhausted);
    put_item(&bench.writer, 2, &[("test", "second")]);
    let queues = queues("p", &bench.writer, &book);

    let requeued = queues.requeue("fixes", 1, "kim").unwrap();

    assert_eq!(requeued.state, ItemState::Open);
    assert_eq!(requeued.attempts, 0);
    assert_eq!(
        requeued.failures, exhausted.failures,
        "the failures are kept"
    );
    assert_eq!(requeued.seq, 1, "its push order is kept");
    assert!(requeued.refused.is_none());
    assert!(requeued.claim.is_none());
    assert!(requeued.ended.is_none());
    assert_eq!(stored(&bench.writer, 1), requeued);
    let error = queues.requeue("fixes", 2, "kim").unwrap_err();
    assert!(format!("{error:#}").contains("is open"), "{error:#}");

    register(cx, &book, &QueueClaims::default());
    let _started = bench.start(cx).await;
    let claims = claimed(&bench.writer);
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].0, 1, "the requeued item is taken first");
    assert_eq!(claims[0].1, "build-1");
}

// PRD 12: a person closes an open or exhausted item with a reason, and a claimed one is refused
// (its run is cancelled first), left as it was.
#[gpui::test]
async fn close_by_hand_refuses_a_claimed_item(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let claimed_item = put_claimed(&bench.writer, 1, "0190claimed", 1);
    put_item(&bench.writer, 2, &[("test", "u")]);
    put_item(&bench.writer, 3, &[("test", "v")]);
    let mut exhausted = stored(&bench.writer, 3);
    exhausted.state = ItemState::Exhausted;
    put(&bench.writer, &exhausted);
    let queues = queues("p", &bench.writer, &book);

    let error = queues.close("fixes", 1, "kim", "not needed").unwrap_err();
    assert_eq!(
        format!("{error:#}"),
        "item 1 of fixes is queue fixes item 1 claimed by lane build-1; cancel its run first"
    );
    assert_eq!(stored(&bench.writer, 1), claimed_item);

    for seq in [2, 3] {
        let closed = queues.close("fixes", seq, "kim", "not needed").unwrap();
        assert_eq!(closed.state, ItemState::Closed);
        assert_eq!(
            closed.ended,
            Some(Ended {
                by: "kim".to_string(),
                at: NOW.to_string(),
                why: "not needed".to_string(),
            })
        );
        assert_eq!(stored(&bench.writer, seq), closed);
    }
    assert!(queues.close("fixes", 2, "kim", "again").is_err());
    assert!(queues.close("fixes", 9, "kim", "none").is_err());
    assert_eq!(
        queues.requeue("fixes", 2, "kim").unwrap().state,
        ItemState::Open,
        "a closed item can be requeued"
    );
}

// Crash: a claim whose run has no record (the crash fell between the pick and the start)
// reopens with no attempt.
#[gpui::test]
async fn a_crash_between_the_pick_and_the_start_reopens_the_item_with_no_attempt(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let pulls = QueuePulls::new(book("p", FIXES), clock());
    put_claimed(&bench.writer, 1, "0190lost", 1);

    let reconciled = reconcile(&pulls, "p", &bench, cx);

    assert_eq!(reconciled.reopened, [1]);
    let item = stored(&bench.writer, 1);
    assert_eq!(item.state, ItemState::Open);
    assert!(item.claim.is_none());
    assert_eq!(item.attempts, 1, "no attempt is counted");
    assert!(item.failures.is_empty());
    assert!(item.refused.is_none());
    assert_eq!(bench.engine.cancels.get(), 0);
}

// Crash: a run that failed while nothing watched is closed with a cancel first, then its attempt
// counts once with its failure, also across a second reconcile and when the crash fell between
// the cancel and the write; the last attempt exhausts the item, and its notice is owed.
#[gpui::test]
async fn a_run_that_failed_while_nothing_watched_is_closed_and_counted_once(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let pulls = QueuePulls::new(book("p", FIXES), clock());
    put_claimed(&bench.writer, 1, "0190failed", 0);
    bench
        .engine
        .record("0190failed", RunStatus::Failed, Some("node failed: boom"));
    put_claimed(&bench.writer, 2, "0190closed", 0);
    bench.engine.record(
        "0190closed",
        RunStatus::Cancelled,
        Some("node failed: bang"),
    );
    put_claimed(&bench.writer, 3, "0190last", 2);
    bench
        .engine
        .record("0190last", RunStatus::Failed, Some("node failed: last"));

    let reconciled = reconcile(&pulls, "p", &bench, cx);

    assert_eq!(reconciled.counted, [1, 2, 3]);
    assert_eq!(
        bench.engine.run_status("0190failed"),
        Some(RunStatus::Cancelled),
        "the failed run is closed"
    );
    assert_eq!(
        bench.engine.cancels.get(),
        2,
        "only the failed runs are cancelled"
    );
    let first = stored(&bench.writer, 1);
    assert_eq!(first.state, ItemState::Open);
    assert_eq!(first.attempts, 1);
    assert_eq!(
        first.failures,
        [failure(1, "0190failed", "node failed: boom")]
    );
    let second = stored(&bench.writer, 2);
    assert_eq!(second.state, ItemState::Open);
    assert_eq!(second.attempts, 1);
    assert_eq!(
        second.failures,
        [failure(1, "0190closed", "node failed: bang")]
    );
    let last = stored(&bench.writer, 3);
    assert_eq!(last.state, ItemState::Exhausted);
    assert_eq!(last.attempts, 3);
    assert_eq!(
        take_exhausted_notices(&bench.writer).unwrap(),
        [ExhaustedNotice {
            queue: "fixes".to_string(),
            item: 3,
            holds: Vec::new(),
        }]
    );

    let before = generation(&bench);
    assert_eq!(reconcile(&pulls, "p", &bench, cx), Reconciled::default());
    assert_eq!(
        generation(&bench),
        before,
        "a second reconcile writes nothing"
    );
    assert_eq!(stored(&bench.writer, 1).attempts, 1, "counted once");
    assert_eq!(bench.engine.cancels.get(), 2);
}

// Retained claim: a live run that an interruption left waiting on a person keeps its claim at a
// reconcile; when the person cancels it, the item reopens with no attempt.
#[gpui::test]
async fn a_live_interrupted_run_keeps_its_claim_until_it_is_cancelled(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let pulls = register(cx, &book, &QueueClaims::default());
    put_item(&bench.writer, 1, &[("test", "t")]);
    let _started = bench.start(cx).await;
    let run = job_run(&bench, 1);
    set(&bench, &run, RunStatus::WaitingOnYou, cx);

    let before = generation(&bench);
    let reconciled = reconcile(&pulls, "p", &bench, cx);
    assert_eq!(reconciled.kept, [1]);
    assert_eq!(generation(&bench), before, "a kept claim writes nothing");
    assert_eq!(
        claimed(&bench.writer)[0].2,
        run,
        "the claim stays with its run"
    );
    set(&bench, &run, RunStatus::Halted, cx);
    assert_eq!(reconcile(&pulls, "p", &bench, cx).kept, [1]);

    set(&bench, &run, RunStatus::Cancelled, cx);
    let item = item(&bench);
    assert_eq!(item.attempts, 0);
    assert!(item.failures.is_empty());
    assert_ne!(item.claim.map(|claim| claim.run), Some(run), "reopened");
}

// First use: with no claimed item a reconcile writes nothing.
#[gpui::test]
async fn with_no_claimed_item_reconcile_claims_writes_nothing(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let pulls = QueuePulls::new(book("p", FIXES), clock());
    let before = generation(&bench);
    assert_eq!(reconcile(&pulls, "p", &bench, cx), Reconciled::default());
    assert_eq!(generation(&bench), before);

    put_item(&bench.writer, 1, &[("test", "t")]);
    let before = generation(&bench);
    assert_eq!(reconcile(&pulls, "p", &bench, cx), Reconciled::default());
    assert_eq!(generation(&bench), before);
}

// Transient failure: a close of a failed run whose cancel failed is tried again at the next run
// change the lanes hear, and the attempt counts once.
#[gpui::test]
async fn a_failed_cancel_is_tried_again_and_counts_the_attempt_once(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    register(cx, &book, &QueueClaims::default());
    put_item(&bench.writer, 1, &[("test", "t")]);
    let _started = bench.start(cx).await;
    let run = job_run(&bench, 1);
    bench.engine.refuse_cancel.set(true);

    fail(&bench, &run, "node failed: boom", cx);
    assert_eq!(bench.engine.run_status(&run), Some(RunStatus::Failed));
    assert_eq!(bench.engine.cancels.get(), 1);
    assert_eq!(
        claimed(&bench.writer)[0].2,
        run,
        "the claim stays with the open run"
    );
    assert_eq!(job_run(&bench, 1), run);
    assert_eq!(bench.lane(1).state, LaneState::Running);

    bench.engine.refuse_cancel.set(false);
    set(&bench, "0190unrelated", RunStatus::Running, cx);

    assert_eq!(bench.engine.run_status(&run), Some(RunStatus::Cancelled));
    let item = item(&bench);
    assert_eq!(item.attempts, 1);
    assert_eq!(item.failures, [failure(1, &run, "node failed: boom")]);
}

// Transient failure: a failed run whose cancel failed is closed by the next reconcile, and the
// attempt counts once though the cancel's own change reaches the lane first.
#[gpui::test]
async fn reconcile_closes_a_failed_run_whose_cancel_failed(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let pulls = register(cx, &book, &QueueClaims::default());
    put_item(&bench.writer, 1, &[("test", "t")]);
    let _started = bench.start(cx).await;
    let run = job_run(&bench, 1);
    bench.engine.refuse_cancel.set(true);
    fail(&bench, &run, "node failed: boom", cx);
    bench.engine.refuse_cancel.set(false);

    reconcile(&pulls, "p", &bench, cx);

    assert_eq!(bench.engine.run_status(&run), Some(RunStatus::Cancelled));
    let item = item(&bench);
    assert_eq!(item.attempts, 1, "counted once");
    assert_eq!(item.failures, [failure(1, &run, "node failed: boom")]);
    assert_eq!(
        reconcile(&pulls, "p", &bench, cx).counted,
        Vec::<u64>::new()
    );
    assert_eq!(crate::queue_ends_tests::item(&bench).attempts, 1);
}

// Snapshot: the exporter writes every item of each queue, in push order with its failures and
// the queue's sequence, and the import gives them back exactly; a restored claim is marked, and
// the writer's queue watch reconciles it with the run records.
#[gpui::test]
async fn export_and_import_round_trip_items_and_a_restored_claim_is_reconciled(
    cx: &mut TestAppContext,
) {
    let source = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    put_item(&source.writer, 1, &[("test", "first")]);
    let mut failed = stored(&source.writer, 1);
    failed.attempts = 2;
    failed.failures = vec![
        failure(1, "0190one", "node failed: one"),
        failure(2, "0190two", "node failed: two"),
    ];
    put(&source.writer, &failed);
    put_claimed(&source.writer, 2, "0190lost", 0);
    put_item(&source.writer, 3, &[("test", "third")]);
    let mut exhausted = stored(&source.writer, 3);
    exhausted.state = ItemState::Exhausted;
    put(&source.writer, &exhausted);
    source
        .writer
        .transact(|tx| {
            tx.kv(QUEUES_NAMESPACE)
                .put(&seq_key("fixes"), toml::Value::Integer(5))
        })
        .unwrap();
    let exported = items(&source.writer);

    let files = source
        .writer
        .read(|read| QueuesExporter.export(read))
        .unwrap();
    assert_eq!(
        files
            .iter()
            .map(|(path, _)| path.as_unix_str().to_string())
            .collect::<Vec<_>>(),
        ["queues/fixes.toml"]
    );

    // Imported as it is, with the restored claim marked for a reconcile.
    let plain = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    put_item(&plain.writer, 9, &[("test", "replaced")]);
    plain
        .writer
        .transact(|tx| QueuesExporter.import(tx, &files))
        .unwrap();
    assert_eq!(items(&plain.writer), exported);
    let (seq, marker) = plain
        .writer
        .read(|read| {
            let kv = read.kv(QUEUES_NAMESPACE);
            Ok((kv.get(&seq_key("fixes"))?, kv.get(RECONCILE_KEY)?))
        })
        .unwrap();
    assert_eq!(seq, Some(toml::Value::Integer(5)));
    assert!(marker.is_some());
    assert_eq!(
        plain
            .writer
            .read(|read| QueuesExporter.export(read))
            .unwrap(),
        files,
        "a round trip changes nothing"
    );

    // Imported under a writer: the restored claim goes through the reconcile.
    let target = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let claims = QueueClaims::default();
    let pulls = Arc::new(QueuePulls::new(book.clone(), clock()));
    let (watch, _told) = queue_watch("p", &target, &book, &claims, &pulls, None);
    cx.update(|cx| watch_queues(watch, cx));
    target
        .writer
        .transact(|tx| QueuesExporter.import(tx, &files))
        .unwrap();
    cx.run_until_parked();

    let restored = items(&target.writer);
    assert_eq!(
        restored.iter().map(|item| item.seq).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(restored[0], exported[0], "the failures are kept");
    assert_eq!(restored[2], exported[2]);
    assert_eq!(
        restored[1].state,
        ItemState::Open,
        "the lost claim reopened"
    );
    assert!(restored[1].claim.is_none());
    assert_eq!(restored[1].attempts, 0);
    assert_eq!(
        target
            .writer
            .read(|read| read.kv(QUEUES_NAMESPACE).get(RECONCILE_KEY))
            .unwrap(),
        None
    );
    assert!(
        plain
            .writer
            .transact(
                |tx| QueuesExporter.import(tx, &[(files[0].0.clone(), "item = 3".to_string())])
            )
            .is_err()
    );
    assert_eq!(
        items(&plain.writer),
        exported,
        "a bad snapshot leaves the state alone"
    );
}

// A remote authority's cache imports the queue's record as the remote writes it (`sequence`, and
// `items` each holding its `item`): the items and the sequence land, and a claim held on the
// remote is not marked for a reconcile against this engine's runs.
#[gpui::test]
async fn import_reads_a_queue_record_as_the_remote_keeps_it(_cx: &mut TestAppContext) {
    let source = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    put_item(&source.writer, 1, &[("test", "first")]);
    put_claimed(&source.writer, 2, "0190held", 0);
    let exported = items(&source.writer);
    let record = crate::remote_queues::QueueRecord {
        sequence: 4,
        items: exported
            .iter()
            .map(|item| crate::remote_queues::RemoteItem {
                holder: None,
                run: None,
                item: item.clone(),
            })
            .collect(),
        needs_you: Vec::new(),
    };
    let path = util::rel_path::RelPath::unix("queues/fixes.toml")
        .unwrap()
        .to_rel_path_buf();
    let files = [(path.clone(), toml::to_string(&record).unwrap())];

    let cache = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    cache
        .writer
        .transact(|tx| QueuesExporter.import(tx, &files))
        .unwrap();
    assert_eq!(items(&cache.writer), exported);
    let (seq, marker) = cache
        .writer
        .read(|read| {
            let kv = read.kv(QUEUES_NAMESPACE);
            Ok((kv.get(&seq_key("fixes"))?, kv.get(RECONCILE_KEY)?))
        })
        .unwrap();
    assert_eq!(seq, Some(toml::Value::Integer(4)));
    assert_eq!(marker, None);

    // An item past the record's sequence is not a record the remote wrote.
    let behind = crate::remote_queues::QueueRecord {
        sequence: 1,
        ..record
    };
    assert!(
        cache
            .writer
            .transact(|tx| QueuesExporter
                .import(tx, &[(path.clone(), toml::to_string(&behind).unwrap())]))
            .is_err()
    );
    assert_eq!(
        items(&cache.writer),
        exported,
        "a bad record leaves the cache alone"
    );
}

// Dry run: each free lane names the item it would pull before the picker (with its fields), each
// queue pulled after the picker its open items, a lane of a `stop` queue holding an exhausted
// item its stop; and a project's lines never name another project's items.
#[gpui::test]
async fn the_dry_run_prints_the_item_a_lane_would_pull_before_the_picker(_cx: &mut TestAppContext) {
    let first = LaneBench::new("p", &pulls_table(2, "before_picker", ""), &[]);
    let second = LaneBench::new("q", &pulls_table(2, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    book.set_text("q", FIXES);
    let claims = QueueClaims::default();
    let pulls = QueuePulls::new(book.clone(), clock()).with_claims(claims.clone());
    for seq in 1..=2 {
        put_item(&first.writer, seq, &[("test", "done")]);
        let mut done = stored(&first.writer, seq);
        done.state = ItemState::Done;
        put(&first.writer, &done);
    }
    put_item(&first.writer, 3, &[("test", "parser::tests::nested")]);
    put_item(&first.writer, 4, &[("test", "lexer::tests::eof")]);
    put_item(&second.writer, 1, &[("test", "other::project")]);
    for (project, bench) in [("p", &first), ("q", &second)] {
        bench
            .writer
            .read(|read| claims.refresh(project, read, &book))
            .unwrap();
    }

    assert_eq!(
        pulls.explain("p", &first.state(), &lane_table(2, "before_picker")),
        [
            "build-1 would pull fixes item 3 (test parser::tests::nested) before the picker",
            "build-2 would pull fixes item 4 (test lexer::tests::eof) before the picker",
            "queue fixes: 2 open, 0 refused until a change, 0 exhausted",
        ]
    );
    assert_eq!(
        pulls.explain("p", &first.state(), &lane_table(1, "after_picker")),
        [
            "fixes: 2 open, after the picker",
            "queue fixes: 2 open, 0 refused until a change, 0 exhausted",
        ]
    );
    assert_eq!(
        pulls.explain("q", &second.state(), &lane_table(2, "before_picker")),
        [
            "build-1 would pull fixes item 1 (test other::project) before the picker",
            "queue fixes: 1 open, 0 refused until a change, 0 exhausted",
        ]
    );

    let stopping = book_with("q", &stop_fixes(), &book);
    let mut exhausted = stored(&second.writer, 1);
    exhausted.state = ItemState::Exhausted;
    put(&second.writer, &exhausted);
    second
        .writer
        .read(|read| claims.refresh("q", read, &stopping))
        .unwrap();
    assert_eq!(
        pulls.explain("q", &second.state(), &lane_table(1, "before_picker")),
        [
            format!("build-1 would stop: {STOP_TEXT}"),
            "queue fixes: 0 open, 0 refused until a change, 1 exhausted".to_string(),
        ]
    );
    assert_eq!(
        pulls.explain("p", &first.state(), &lane_table(1, "before_picker"))[0],
        "build-1 would pull fixes item 3 (test parser::tests::nested) before the picker",
        "another project's exhausted item stops nothing here"
    );
}

/// `book` with the queues of `project` set from `text`.
fn book_with(project: &str, text: &str, book: &QueueBook) -> QueueBook {
    book.set_text(project, text);
    book.clone()
}

// Several projects: an exhausted item of one project's `stop` queue stops only that project's
// pulling lanes and tells only that project; a reconcile of one project's claims leaves
// another's alone.
#[gpui::test]
async fn exhaustion_and_reconcile_stay_within_their_project(cx: &mut TestAppContext) {
    let first = LaneBench::new("p1", &pulls_table(1, "before_picker", ""), &[]);
    let second = LaneBench::new("p2", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p1", &stop_fixes());
    book.set_text("p2", &stop_fixes());
    let claims = QueueClaims::default();
    let pulls = register(cx, &book, &claims);
    put_item(&first.writer, 1, &[("test", "t")]);
    put_item(&second.writer, 1, &[("test", "t")]);
    put_item(&second.writer, 2, &[("test", "u")]);
    let first_started = first.start(cx).await;
    let second_started = second.start(cx).await;
    let (first_watch, first_told) = queue_watch(
        "p1",
        &first,
        &book,
        &claims,
        &pulls,
        first_started.dispatcher,
    );
    let (second_watch, second_told) = queue_watch(
        "p2",
        &second,
        &book,
        &claims,
        &pulls,
        second_started.dispatcher,
    );
    cx.update(|cx| watch_queues(first_watch, cx));
    cx.update(|cx| watch_queues(second_watch, cx));

    let run = job_run(&first, 1);
    fail(&first, &run, "node failed: boom", cx);

    assert_eq!(item(&first).state, ItemState::Exhausted);
    assert_eq!(first.lane(1).state, LaneState::Stopped);
    assert_eq!(second.lane(1).state, LaneState::Running);
    assert!(second.lane(1).stop_requested.is_none());
    assert_eq!(first_told.notices().len(), 1);
    assert!(second_told.notices().is_empty());
    assert!(second_told.events().is_empty());

    let other = job_run(&second, 1);
    let before = generation(&second);
    assert_eq!(reconcile(&pulls, "p1", &first, cx), Reconciled::default());
    assert_eq!(generation(&second), before);
    assert_eq!(claimed(&second.writer)[0].2, other);
    assert_eq!(
        second
            .writer
            .read(|read| read.kv(QUEUES_NAMESPACE).get(&item_key("fixes", 2)))
            .unwrap()
            .map(|value| value.try_into::<Item>().unwrap().state),
        Some(ItemState::Open)
    );
}

// Retained claim: a run a person cancelled while nothing watched (it had not failed) reopens its
// item with no attempt and no failure, and the run is not cancelled again.
#[gpui::test]
async fn a_cancelled_run_with_no_failure_reopens_its_item_with_no_attempt(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let pulls = QueuePulls::new(book("p", FIXES), clock());
    put_claimed(&bench.writer, 1, "0190cancelled", 1);
    bench
        .engine
        .record("0190cancelled", RunStatus::Cancelled, None);

    let reconciled = reconcile(&pulls, "p", &bench, cx);

    assert_eq!(reconciled.reopened, [1]);
    assert!(reconciled.counted.is_empty());
    let item = stored(&bench.writer, 1);
    assert_eq!(item.state, ItemState::Open);
    assert!(item.claim.is_none());
    assert_eq!(item.attempts, 1, "no attempt is counted");
    assert!(item.failures.is_empty());
    assert_eq!(bench.engine.cancels.get(), 0);
}

/// A project repository `p` in `root` whose committed definitions hold `queues` as
/// `queues/queues.toml`, that commit verified in its open state store.
async fn queue_project(root: &std::path::Path, queues: &str) -> ProjectRepo {
    let location = crate::broker_tests::location(root, "p");
    let definitions = location.repository.join(DEFINITIONS_DIR);
    for (path, text) in [
        ("project.toml", "schema = 1\nid = \"p\"\ntitle = \"P\"\n"),
        (QUEUES_FILE, queues),
    ] {
        let path = definitions.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    std::fs::create_dir_all(&location.files).unwrap();
    let git = Git::locate().expect("git is installed").isolated();
    git.init_repo(&location.repository, MAIN_BRANCH)
        .await
        .unwrap();
    git.commit_all(&location.repository, "create", &Identity::default())
        .await
        .unwrap();
    let commit = git
        .rev_parse(&location.repository, MAIN_BRANCH)
        .await
        .unwrap();
    let writer = crate::store_test_support::writer(&location);
    writer
        .transact(|tx| tx.set_verified_commit(&commit, Arc::new(crate::lanes_tests::definitions())))
        .unwrap();
    ProjectRepo::new(location, git).with_state(StateHandle::Writer(writer))
}

// Crash: at a real writer start the claims are reconciled with the queues of the verified
// commit, read in after the start, not with a book an earlier start left nor with the setting:
// a run of a `max_attempts = 1`, `stop` queue that failed while nothing watched exhausts its
// item, which is told once, and a pulling lane stops at its first pick.
#[gpui::test]
async fn a_writer_start_reconciles_with_the_verified_commits_queues(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let machine = TempDir::new().unwrap();
    let repo = queue_project(root.path(), &stop_fixes()).await;
    let writer = repo
        .state()
        .and_then(|state| state.writer())
        .unwrap()
        .clone();
    put_claimed(&writer, 1, "0190failed", 0);
    let engine = Rc::new(crate::lanes_tests::FakeEngine::default());
    engine.record("0190failed", RunStatus::Failed, Some("node failed: boom"));
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        PoolsSettings::register(cx);
        PoolsSettings::override_global(
            PoolsSettings {
                enabled: true,
                machine_store_dir: Some(machine.path().to_path_buf()),
                poll_interval: std::time::Duration::from_millis(250),
                lock_timeout: std::time::Duration::from_secs(5),
                mixed_head: std::time::Duration::from_secs(5),
                guard_interval: std::time::Duration::from_secs(5),
                guard_settle: std::time::Duration::from_secs(5),
                guard_script_timeout: std::time::Duration::from_secs(30),
                max_hold: None,
            },
            cx,
        );
        OpenProjectRepos::list_for_test(LoadedProject::new(repo.clone()), cx);
    });
    // An earlier start left the plain `fixes` (three attempts) in the book.
    let book = book("p", FIXES);
    let claims = QueueClaims::default();
    let pulls = Arc::new(QueuePulls::new(book.clone(), clock()).with_claims(claims.clone()));
    let events = QueueEvents::default();
    let mut told = events.subscribe();
    let notices: Rc<RefCell<Vec<String>>> = Rc::default();
    let heard = notices.clone();
    let participant = PoolsParticipant::new(PoolsForChecks::new())
        .with_queues(book.clone(), claims)
        .with_queue_pulls(pulls.clone(), events)
        .with_engine(
            engine.clone(),
            Rc::new(move |_: &str, text: &str, _: &mut App| {
                heard.borrow_mut().push(text.to_string())
            }),
        );
    let mut changes = writer.subscribe();

    cx.update(|cx| participant.started("p", cx));
    assert!(
        book.queues("p").is_empty(),
        "no queue is declared before the verified commit's are read"
    );
    while stored(&writer, 1).state == ItemState::Claimed {
        changes.next().await.expect("the store goes on");
    }
    cx.run_until_parked();

    let item = stored(&writer, 1);
    assert_eq!(item.state, ItemState::Exhausted);
    assert_eq!(item.attempts, 1);
    assert_eq!(
        item.failures,
        [failure(1, "0190failed", "node failed: boom")]
    );
    assert_eq!(engine.run_status("0190failed"), Some(RunStatus::Cancelled));
    assert_eq!(
        told.try_recv().ok(),
        Some(QueueEvent::Exhausted {
            project: "p".to_string(),
            queue: "fixes".to_string(),
            item: 1,
        })
    );
    assert_eq!(
        *notices.borrow(),
        ["queue fixes: item 1 exhausted its attempts"]
    );

    let context = PickContext {
        project: "p".to_string(),
        table: Arc::new(lane_table(1, "before_picker")),
        graph: Arc::new(PickGraph::new(Vec::new(), Vec::<PickTask>::new())),
        commit: None,
    };
    let pick = with_pick_context(context, || {
        writer.transact(|tx| Ok(pulls.before_pick(tx, &LaneId::new("build", 1))))
    })
    .unwrap();
    assert!(
        matches!(&pick, ExtensionPick::StopLane(text) if text == STOP_TEXT),
        "the `stop` queue stops its pulling lane"
    );
}

/// The watch of cancelled claims over `bench`, as a writer start installs it.
fn watch_cancels(
    bench: &LaneBench,
    book: &QueueBook,
    pulls: &Arc<QueuePulls>,
    cx: &mut TestAppContext,
) -> Told {
    let (watch, told) = queue_watch("p", bench, book, &QueueClaims::default(), pulls, None);
    cx.update(|cx| crate::participant::watch_cancelled_claims(watch, cx));
    told
}

// A claimed item whose run no lane holds reopens at once when a person cancels the run, with no
// attempt, and no reconcile of a later writer start is needed.
#[gpui::test]
async fn a_cancelled_run_no_lane_holds_reopens_its_claim_at_once(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let pulls = register(cx, &book, &QueueClaims::default());
    put_claimed(&bench.writer, 1, "0190unheld", 0);
    bench.engine.record("0190unheld", RunStatus::Running, None);
    let _told = watch_cancels(&bench, &book, &pulls, cx);

    set(&bench, "0190unheld", RunStatus::Halted, cx);
    assert_eq!(stored(&bench.writer, 1).state, ItemState::Claimed);

    set(&bench, "0190unheld", RunStatus::Cancelled, cx);
    let item = stored(&bench.writer, 1);
    assert_eq!(item.state, ItemState::Open);
    assert!(item.claim.is_none());
    assert_eq!(item.attempts, 0, "no attempt");
    assert!(item.failures.is_empty());

    // Told again, it settles nothing more.
    let before = generation(&bench);
    set(&bench, "0190unheld", RunStatus::Cancelled, cx);
    assert_eq!(generation(&bench), before);
}

// A run that had failed and is closed by a person's cancel counts its attempt once with the
// failure, and exhausts the item at its last attempt, telling it once.
#[gpui::test]
async fn a_cancelled_failed_run_no_lane_holds_counts_its_attempt_once(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", &stop_fixes());
    let pulls = register(cx, &book, &QueueClaims::default());
    put_claimed(&bench.writer, 1, "0190unheld", 0);
    bench.engine.record("0190unheld", RunStatus::Running, None);
    let told = watch_cancels(&bench, &book, &pulls, cx);

    fail(&bench, "0190unheld", "the tests failed", cx);
    assert_eq!(
        stored(&bench.writer, 1).state,
        ItemState::Claimed,
        "a failed run can still be retried"
    );
    set(&bench, "0190unheld", RunStatus::Cancelled, cx);
    let item = stored(&bench.writer, 1);
    assert_eq!(
        item.state,
        ItemState::Exhausted,
        "one attempt is all it has"
    );
    assert_eq!(item.attempts, 1);
    assert_eq!(item.failures.len(), 1);
    assert_eq!(item.failures[0].reason, "the tests failed");
    assert_eq!(
        told.events(),
        [QueueEvent::Exhausted {
            project: "p".to_string(),
            queue: "fixes".to_string(),
            item: 1
        }]
    );
    set(&bench, "0190unheld", RunStatus::Cancelled, cx);
    assert_eq!(stored(&bench.writer, 1).attempts, 1, "counted once");
}

// A lane that holds the run settles its item with its job's end: the watch does not count the
// attempt a second time, and a trigger's claim is left to its trigger.
#[gpui::test]
async fn a_run_a_lane_holds_or_a_trigger_claimed_is_not_settled_by_the_watch(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let pulls = register(cx, &book, &QueueClaims::default());
    put_item(&bench.writer, 1, &[("test", "t")]);
    let _told = watch_cancels(&bench, &book, &pulls, cx);
    let _started = bench.start(cx).await;
    let run = job_run(&bench, 1);

    fail(&bench, &run, "boom", cx);
    let item = stored(&bench.writer, 1);
    assert_eq!(item.attempts, 1, "the lane counted it once: {item:?}");
    assert_eq!(item.failures.len(), 1);

    let mut other = stored(&bench.writer, 1);
    other.seq = 2;
    other.id = "item-2".to_string();
    other.state = ItemState::Claimed;
    other.claim = Some(Claim {
        by: ClaimBy::Trigger("fixer".to_string()),
        run: "0190trigger".to_string(),
        since: NOW.to_string(),
    });
    put(&bench.writer, &other);
    bench.engine.record("0190trigger", RunStatus::Running, None);
    set(&bench, "0190trigger", RunStatus::Cancelled, cx);
    assert_eq!(
        stored(&bench.writer, 2).state,
        ItemState::Claimed,
        "the trigger settles its own claim"
    );
}

const LEGACY_NOTE: &str =
    "lanes.toml line 5: priority after_picker no longer applies; fixes are taken before the picker";

/// `fixes#1`, which comes before task `t1`, and `fixes#2`, which comes after it, over a graph with
/// tasks `t1` (Parser rework) and `t2` (Ship).
fn fixes_around_parser(
    bench: &LaneBench,
    claims: &QueueClaims,
    project_book: &QueueBook,
) -> PickGraph {
    put_item(&bench.writer, 1, &[("test", "first")]);
    put_item(&bench.writer, 2, &[("test", "second")]);
    let mut before = stored(&bench.writer, 1);
    before.before = vec![task_link("t1")];
    put(&bench.writer, &before);
    let mut after = stored(&bench.writer, 2);
    let mut link = task_link("t1");
    link.name = "Parser rework".to_string();
    after.after = vec![link];
    put(&bench.writer, &after);
    bench
        .writer
        .read(|read| claims.refresh("p", read, project_book))
        .unwrap();
    let mut parser = PickTask::leaf("t1");
    parser.name = "Parser rework".to_string();
    let mut ship = PickTask::leaf("t2");
    ship.name = "Ship".to_string();
    PickGraph::new(
        vec![TaskId::new("t1"), TaskId::new("t2")],
        vec![parser, ship],
    )
}

// With links on, the dry run lists the task a live fix comes before as held ("fix fixes#1 comes
// before it", the text the picker's waiting section shows) and a line for each fix its links keep
// waiting, in the words of the fix's wait.
#[gpui::test]
async fn the_dry_run_lists_a_held_task_and_the_fix_that_waits(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let claims = QueueClaims::default();
    let pulls = QueuePulls::new(book.clone(), clock()).with_claims(claims.clone());
    pulls.set_links(true);
    let graph = fixes_around_parser(&bench, &claims, &book);

    let holds = bench
        .writer
        .read(|read| Ok(pulls.holds(read, "p", &graph)))
        .unwrap();
    let bongos_lanes::Holds::Ready(holds) = holds else {
        panic!("the holds are ready over a local store");
    };
    assert_eq!(
        holds.get(&TaskId::new("t1")).map(ToString::to_string),
        Some("fix fixes#1 comes before it".to_string())
    );
    assert_eq!(holds.len(), 1);
    assert_eq!(
        pulls.explain("p", &bench.state(), &lane_table(1, "before_picker")),
        [
            "build-1 would pull fixes item 1 (test first) before the picker",
            "queue fixes: 2 open, 0 refused until a change, 0 exhausted",
            "fixes#2 waits: after Parser rework",
        ]
    );
    assert_eq!(
        bongos_lanes::PickExtension::fix_waits(&pulls, "p"),
        ["fixes#2 waits: after Parser rework"]
    );
    assert!(bongos_lanes::PickExtension::fix_waits(&pulls, "other").is_empty());
    pulls.set_links(false);
    assert!(bongos_lanes::PickExtension::fix_waits(&pulls, "p").is_empty());
}

// With links on an entry that names `after_picker` is pulled before the picker all the same and
// the dry run says its priority no longer applies; that is a note, never an error.
#[gpui::test]
async fn an_after_picker_entry_with_links_on_shows_the_note_and_is_pulled_before_the_picker(
    _cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "after_picker", ""), &[]);
    let book = book("p", FIXES);
    let claims = QueueClaims::default();
    let pulls = QueuePulls::new(book.clone(), clock()).with_claims(claims.clone());
    put_item(&bench.writer, 1, &[("test", "first")]);
    bench
        .writer
        .read(|read| claims.refresh("p", read, &book))
        .unwrap();
    let table = pulls_table(1, "after_picker", "");

    pulls.set_links(true);
    assert_eq!(
        pulls.explain("p", &bench.state(), &lane_table(1, "after_picker")),
        [
            "build-1 would pull fixes item 1 (test first) before the picker".to_string(),
            "queue fixes: 1 open, 0 refused until a change, 0 exhausted".to_string(),
            LEGACY_NOTE.to_string(),
        ]
    );
    assert_eq!(
        crate::queues::before_picker_queues(&table, "build", true),
        ["fixes"]
    );
    assert!(crate::queues::before_picker_queues(&table, "build", false).is_empty());
}

// With links off the dry run is as it was: an `after_picker` queue is counted after the picker,
// with no note and no waiting line, even where a plan of the links was kept.
#[gpui::test]
async fn the_dry_run_with_links_off_is_unchanged(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "after_picker", ""), &[]);
    let book = book("p", FIXES);
    let claims = QueueClaims::default();
    let pulls = QueuePulls::new(book.clone(), clock()).with_claims(claims.clone());
    let graph = fixes_around_parser(&bench, &claims, &book);
    pulls.plan_holds("p", &graph, &items(&bench.writer));

    assert_eq!(
        pulls.explain("p", &bench.state(), &lane_table(1, "after_picker")),
        [
            "fixes: 2 open, after the picker",
            "queue fixes: 2 open, 0 refused until a change, 0 exhausted",
        ]
    );
}

/// The display names of the two tasks the fix of [`exhaust_fix`] comes before.
const PARSER: &str = "Parser rework";
const LEXER: &str = "Lexer";

/// A fix exhausted through a lane's failed run, as [`exhaust_fix`] leaves it.
struct ExhaustedFix {
    bench: LaneBench,
    book: QueueBook,
    claims: QueueClaims,
    pulls: Arc<QueuePulls>,
    dispatcher: Dispatcher,
    /// What the queue watch told, when one was watching.
    told: Option<Told>,
}

impl ExhaustedFix {
    /// The text a lane waiting on `task` shows for the fix's hold; `None` when nothing holds it.
    fn held(&self, task: &str) -> Option<String> {
        let graph = self.bench.host.graph.borrow().clone();
        match self
            .bench
            .writer
            .read(|read| Ok(self.pulls.holds(read, "p", &graph)))
            .unwrap()
        {
            Holds::Ready(holds) => holds.get(&TaskId::new(task)).map(ToString::to_string),
            Holds::NotReady(why) => panic!("the holds are not ready: {why}"),
        }
    }
}

/// Fix 1 of a one-attempt `fixes` queue with links on, coming before tasks `a` (shown as
/// [`PARSER`]) and `b` (shown as [`LEXER`]) when `before`, taken by the one lane and exhausted by
/// its failed run, with a queue watch telling its notices when `watched`.
async fn exhaust_fix(cx: &mut TestAppContext, before: bool, watched: bool) -> ExhaustedFix {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &["a", "b"]);
    let book = book("p", &format!("{FIXES}max_attempts = 1\n"));
    let claims = QueueClaims::default();
    let pulls = register(cx, &book, &claims);
    pulls.set_links(true);
    put_linked(&bench, "fixes", 1, NOW, |item| {
        if before {
            item.before = vec![named_link("a", PARSER), named_link("b", LEXER)];
        }
    });
    let started = bench.start(cx).await;
    let dispatcher = started.dispatcher.unwrap();
    let told = watched.then(|| {
        let (watch, told) = queue_watch(
            "p",
            &bench,
            &book,
            &claims,
            &pulls,
            Some(dispatcher.clone()),
        );
        cx.update(|cx| watch_queues(watch, cx));
        told
    });
    assert_eq!(stored(&bench.writer, 1).state, ItemState::Claimed);
    let run = job_run(&bench, 1);
    fail(&bench, &run, "node failed: boom", cx);
    assert_eq!(stored(&bench.writer, 1).state, ItemState::Exhausted);
    ExhaustedFix {
        bench,
        book,
        claims,
        pulls,
        dispatcher,
        told,
    }
}

fn named_link(task: &str, name: &str) -> bongos_pools_model::Link {
    let mut link = task_link(task);
    link.name = name.to_string();
    link
}

/// The exhaustion notice owed for item `id`, as stored.
fn owed_notice(writer: &StateWriter, id: &str) -> Option<toml::Value> {
    writer
        .read(|read| read.kv(QUEUES_NAMESPACE).get(&format!("exhausted/{id}")))
        .unwrap()
}

// An exhausted fix keeps holding the tasks it comes before, shown as held by the exhausted fix,
// so the picker gives the idle lane neither.
#[gpui::test]
async fn an_exhausted_fix_keeps_its_task_held_by_exhausted_fix(cx: &mut TestAppContext) {
    let fix = exhaust_fix(cx, true, true).await;
    pick_now(&fix.dispatcher, cx);

    assert_eq!(
        fix.held("a").as_deref(),
        Some("held by exhausted fix fixes#1")
    );
    assert_eq!(
        fix.held("b").as_deref(),
        Some("held by exhausted fix fixes#1")
    );
    assert_eq!(
        fix.bench.engine.job_tasks(),
        [""],
        "only the fix's own job ran"
    );
    assert!(fix.bench.lane(1).job.is_none());
}

// The one exhaustion notice of a fix names every task it holds.
#[gpui::test]
async fn the_exhaustion_notice_names_both_held_tasks(cx: &mut TestAppContext) {
    let fix = exhaust_fix(cx, true, true).await;
    let told = fix.told.as_ref().unwrap();

    assert_eq!(
        told.notices(),
        [(
            "p".to_string(),
            "queue fixes: item 1 exhausted its attempts; it holds Parser rework, Lexer".to_string()
        )]
    );
    assert_eq!(
        told.events(),
        [QueueEvent::Exhausted {
            project: "p".to_string(),
            queue: "fixes".to_string(),
            item: 1,
        }]
    );
}

// Once the notice of a fix holding tasks was sent, a second pass of the writer's watch sends
// nothing more, and nothing is owed.
#[gpui::test]
async fn a_second_writer_pass_sends_no_more_held_task_notice(cx: &mut TestAppContext) {
    let fix = exhaust_fix(cx, true, true).await;
    let told = fix.told.as_ref().unwrap();
    assert_eq!(told.notices().len(), 1);
    assert_eq!(told.events().len(), 1);

    let (again, told_again) =
        queue_watch("p", &fix.bench, &fix.book, &fix.claims, &fix.pulls, None);
    cx.update(|cx| again.send_notices(&fix.bench.writer, cx));
    put_item(&fix.bench.writer, 2, &[("test", "u")]);
    cx.run_until_parked();

    assert!(
        told_again.notices().is_empty(),
        "the second pass sends nothing"
    );
    assert!(told_again.events().is_empty());
    assert_eq!(told.notices().len(), 1, "told once");
    assert!(told.events().is_empty(), "told once");
    assert_eq!(owed_notice(&fix.bench.writer, "fixes-1"), None);
}

// `queue: close` of the exhausted fix releases the tasks it held at the next pick.
#[gpui::test]
async fn closing_the_exhausted_fix_releases_its_task_at_the_next_pick(cx: &mut TestAppContext) {
    let fix = exhaust_fix(cx, true, true).await;
    pick_now(&fix.dispatcher, cx);
    assert_eq!(fix.bench.engine.job_tasks(), [""]);

    queues("p", &fix.bench.writer, &fix.book)
        .close("fixes", 1, "kim", "not needed")
        .unwrap();
    pick_now(&fix.dispatcher, cx);

    assert_eq!(fix.held("a"), None);
    assert_eq!(fix.held("b"), None);
    assert_eq!(fix.bench.engine.job_tasks(), ["", "a"], "a is released");
}

// `queue: requeue` of the exhausted fix turns its hold back into a plain "comes before it".
#[gpui::test]
async fn requeuing_the_exhausted_fix_returns_its_hold_to_comes_before_it(cx: &mut TestAppContext) {
    let fix = exhaust_fix(cx, true, true).await;
    assert_eq!(
        fix.held("a").as_deref(),
        Some("held by exhausted fix fixes#1")
    );

    queues("p", &fix.bench.writer, &fix.book)
        .requeue("fixes", 1, "kim")
        .unwrap();
    pick_now(&fix.dispatcher, cx);

    assert_eq!(
        fix.held("a").as_deref(),
        Some("fix fixes#1 comes before it")
    );
    assert_eq!(
        fix.held("b").as_deref(),
        Some("fix fixes#1 comes before it")
    );
    assert_eq!(
        fix.bench.engine.job_tasks(),
        ["", ""],
        "the fix is taken again"
    );
}

// A fix with no `before` list is told with exactly the notice of an unlinked item, and its owed
// record carries no held tasks.
#[gpui::test]
async fn a_fix_with_no_before_list_gets_the_old_notice_text(cx: &mut TestAppContext) {
    let fix = exhaust_fix(cx, false, false).await;
    let owed = owed_notice(&fix.bench.writer, "fixes-1").unwrap();
    assert!(owed.get("holds").is_none(), "{owed}");

    let (watch, told) = queue_watch("p", &fix.bench, &fix.book, &fix.claims, &fix.pulls, None);
    cx.update(|cx| watch.send_notices(&fix.bench.writer, cx));

    assert_eq!(
        told.notices(),
        [(
            "p".to_string(),
            "queue fixes: item 1 exhausted its attempts".to_string()
        )]
    );
}

// The held task names are written with the exhausted state, in the transaction of the failed
// run's settling: the stored state and the owed notice agree once the item is exhausted.
#[gpui::test]
async fn the_held_names_are_stored_with_the_exhausted_state(cx: &mut TestAppContext) {
    let fix = exhaust_fix(cx, true, false).await;

    let (item, owed) = fix
        .bench
        .writer
        .read(|read| {
            let kv = read.kv(QUEUES_NAMESPACE);
            let item: Item = kv.get(&item_key("fixes", 1))?.unwrap().try_into()?;
            Ok((item, kv.get("exhausted/fixes-1")?))
        })
        .unwrap();
    assert_eq!(item.state, ItemState::Exhausted);
    let owed = owed.expect("the notice is owed with the exhausted state");
    assert_eq!(
        owed.get("queue").and_then(toml::Value::as_str),
        Some("fixes")
    );
    assert_eq!(owed.get("item").and_then(toml::Value::as_integer), Some(1));
    assert_eq!(
        owed.get("holds"),
        Some(&toml::Value::Array(vec![
            toml::Value::String(PARSER.to_string()),
            toml::Value::String(LEXER.to_string()),
        ]))
    );
    assert_eq!(
        take_exhausted_notices(&fix.bench.writer).unwrap(),
        [ExhaustedNotice {
            queue: "fixes".to_string(),
            item: 1,
            holds: vec![PARSER.to_string(), LEXER.to_string()],
        }]
    );
}

// An owed notice record written before held tasks were stored (only its queue and item) still
// parses, as a notice that holds nothing.
#[gpui::test]
async fn an_old_notice_record_without_held_tasks_still_parses(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    put_item(&bench.writer, 1, &[("test", "t")]);
    let mut exhausted = stored(&bench.writer, 1);
    exhausted.state = ItemState::Exhausted;
    put(&bench.writer, &exhausted);
    let mut old = toml::Table::new();
    old.insert(
        "queue".to_string(),
        toml::Value::String("fixes".to_string()),
    );
    old.insert("item".to_string(), toml::Value::Integer(1));
    bench
        .writer
        .transact(|tx| {
            tx.kv(QUEUES_NAMESPACE).put(
                &format!("exhausted/{}", exhausted.id),
                toml::Value::Table(old.clone()),
            )
        })
        .unwrap();

    let notices = take_exhausted_notices(&bench.writer).unwrap();

    assert_eq!(
        notices,
        [ExhaustedNotice {
            queue: "fixes".to_string(),
            item: 1,
            holds: Vec::new(),
        }]
    );
    assert_eq!(
        notices[0].text(),
        "queue fixes: item 1 exhausted its attempts"
    );
}

/// This engine's queues on `remote`, by the test's clock, never sleeping between lost swaps.
fn remote_store(
    remote: &Arc<crate::remote_test_support::FakeRemote>,
) -> Arc<crate::remote_queues::RemoteQueueStore> {
    let clock = crate::remote_test_support::Clock::new();
    Arc::new(crate::remote_queues::RemoteQueueStore::new(
        crate::remote_test_support::engine("desk"),
        remote.clone(),
        Arc::new(move || clock.seconds()),
        bongos_project_repo_model::authority::RetryPolicy::default(),
        Arc::new(crate::remote_test_support::InstantWaiter),
        600,
    ))
}

/// Gives `item` a self-healing record (or none) and a `before` link to the stopped task `t1`.
fn healing_fix(item: &mut Item, healing: bool) {
    item.healing = healing.then(bongos_pools_model::Healing::default);
    item.before = vec![crate::remote_queues_tests::task_before(
        "t1",
        true,
        &item.pushed,
    )];
}

#[gpui::test]
async fn a_lane_settling_its_fix_done_releases_the_task_the_fix_held(cx: &mut TestAppContext) {
    use crate::remote_queues_tests::{held_for, put_halted_for, released_by_fix};

    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let remote = Arc::new(crate::remote_test_support::FakeRemote::default());
    let remotes = crate::queues::RemoteQueues::default();
    let desk = remote_store(&remote);
    remotes.set("p", Some(desk.clone()));
    let pulls = Arc::new(QueuePulls::new(book.clone(), clock()).with_remotes(remotes.clone()));
    cx.update(|cx| bongos_lanes::PickExtensions::register(pulls, cx));
    let fields =
        std::collections::BTreeMap::from([("test".to_string(), "crates/a::b".to_string())]);
    desk.enqueue("fixes", "id-1", fields, "kim").await.unwrap();
    desk.change_items("fixes", "linking", |items| {
        healing_fix(&mut items[0], true);
        Ok(Some(()))
    })
    .await
    .unwrap();
    put_halted_for(&remote, "t1", "fixes#1");
    let _started = bench.start(cx).await;
    let run = job_run(&bench, 1);
    assert_eq!(held_for(&remote, "t1"), Some("fixes#1".to_string()));

    set(&bench, &run, RunStatus::Succeeded, cx);

    assert_eq!(stored(&bench.writer, 1).state, ItemState::Done);
    let view = desk.view("fixes").await.unwrap();
    assert_eq!(view.items[0].item.state, ItemState::Done);
    assert!(
        released_by_fix(&remote, "t1"),
        "the task is free for a lane"
    );
}

/// The remote of a test whose queue swaps can be made to fail, and that notes the state of item 1
/// of `fixes` on the record each time a task ref is swapped (a release).
#[derive(Default)]
struct ReleaseWatch {
    remote: Arc<crate::remote_test_support::FakeRemote>,
    queue_swaps_fail: std::sync::Mutex<bool>,
    fix_at_release: std::sync::Mutex<Vec<Option<ItemState>>>,
}

impl ReleaseWatch {
    fn fix_state(&self) -> Option<ItemState> {
        let key = crate::remote_queues::queue_key("fixes").unwrap();
        let body = self.remote.body(&key)?;
        let record: crate::remote_queues::QueueRecord = toml::from_str(&body).unwrap();
        record
            .items
            .iter()
            .find(|remote| remote.item.seq == 1)
            .map(|remote| remote.item.state)
    }
}

impl bongos_project_repo::SharedState for ReleaseWatch {
    fn read_fresh(
        &self,
        keys: &[bongos_project_repo_model::authority::RecordKey],
    ) -> gpui::Task<anyhow::Result<bongos_project_repo::Fresh>> {
        self.remote.read_fresh(keys)
    }

    fn swap(
        &self,
        writes: Vec<bongos_project_repo::RecordWrite>,
    ) -> gpui::Task<Result<bongos_project_repo::Swapped, bongos_project_repo::StateError>> {
        use bongos_project_repo_model::authority::RecordKey;
        if writes
            .iter()
            .any(|write| matches!(write.key, RecordKey::Task(_)))
        {
            let state = self.fix_state();
            self.fix_at_release.lock().unwrap().push(state);
        }
        if *self.queue_swaps_fail.lock().unwrap()
            && writes
                .iter()
                .any(|write| matches!(write.key, RecordKey::Queue(_)))
        {
            return gpui::Task::ready(Err(bongos_project_repo::StateError::RemoteUnreachable(
                "the remote did not answer".to_string(),
            )));
        }
        self.remote.swap(writes)
    }

    fn append(
        &self,
        append: bongos_project_repo::LedgerAppend,
    ) -> gpui::Task<Result<(), bongos_project_repo::StateError>> {
        self.remote.append(append)
    }
}

/// This engine's queues over `watch`, as [`remote_store`].
fn watched_store(watch: &Arc<ReleaseWatch>) -> Arc<crate::remote_queues::RemoteQueueStore> {
    let clock = crate::remote_test_support::Clock::new();
    Arc::new(crate::remote_queues::RemoteQueueStore::new(
        crate::remote_test_support::engine("desk"),
        watch.clone(),
        Arc::new(move || clock.seconds()),
        bongos_project_repo_model::authority::RetryPolicy::default(),
        Arc::new(crate::remote_test_support::InstantWaiter),
        600,
    ))
}

/// Pushes fixes 1 and 2 onto the remote `desk` (1 with a self-healing record, 2 without), each
/// coming before the stopped task `t1`, with a local copy of fix 1 open in `writer`.
async fn remote_fixes(desk: &crate::remote_queues::RemoteQueueStore, writer: &StateWriter) {
    for seq in [1, 2] {
        let fields = std::collections::BTreeMap::from([("test".to_string(), "t".to_string())]);
        let pushed = desk
            .enqueue("fixes", &format!("id-{seq}"), fields, "kim")
            .await
            .unwrap();
        assert_eq!(pushed.seq, seq);
    }
    desk.change_items("fixes", "linking", |items| {
        for item in items.iter_mut() {
            let healing = item.seq == 1;
            healing_fix(item, healing);
        }
        Ok(Some(()))
    })
    .await
    .unwrap();
    put_item(writer, 1, &[("test", "t")]);
}

#[gpui::test]
async fn closing_a_fix_by_hand_releases_the_task_it_held_only_under_a_remote_authority(
    _cx: &mut TestAppContext,
) {
    use crate::remote_queues_tests::{held_for, put_halted_for, released_by_fix};

    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    put_item(&bench.writer, 3, &[("test", "t")]);
    let mut item = stored(&bench.writer, 3);
    healing_fix(&mut item, true);
    put(&bench.writer, &item);

    // A purely local project has no remote to release on: the close goes through quietly.
    let local = queues("p", &bench.writer, &book);
    assert_eq!(
        local.close("fixes", 3, "kim", "fixed").unwrap().state,
        ItemState::Closed
    );

    let watch = Arc::new(ReleaseWatch::default());
    let desk = watched_store(&watch);
    remote_fixes(&desk, &bench.writer).await;
    let shared = queues("p", &bench.writer, &book).with_remote(Some(desk.clone()));
    // An item without a self-healing record releases nothing.
    put_halted_for(&watch.remote, "t1", "fixes#2");
    shared
        .close_shared("fixes", 2, "kim", "fixed")
        .await
        .unwrap();
    assert_eq!(held_for(&watch.remote, "t1"), Some("fixes#2".to_string()));
    assert!(watch.fix_at_release.lock().unwrap().is_empty());

    put_halted_for(&watch.remote, "t1", "fixes#1");
    let closed = shared.close("fixes", 1, "kim", "fixed").unwrap();

    assert_eq!(closed.state, ItemState::Closed);
    let view = desk.view("fixes").await.unwrap();
    assert_eq!(view.items[0].item, closed, "the record is closed");
    assert_eq!(
        *watch.fix_at_release.lock().unwrap(),
        vec![Some(ItemState::Closed)],
        "the record is closed before the task is released"
    );
    let copy = stored(&bench.writer, 1);
    assert_eq!(
        (copy.state, copy.ended),
        (ItemState::Closed, closed.ended),
        "this store's copy agrees"
    );
    assert!(released_by_fix(&watch.remote, "t1"));
}

#[gpui::test]
async fn a_fix_whose_remote_close_fails_releases_nothing(_cx: &mut TestAppContext) {
    use crate::remote_queues_tests::{held_for, put_halted_for};

    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let watch = Arc::new(ReleaseWatch::default());
    let desk = watched_store(&watch);
    remote_fixes(&desk, &bench.writer).await;
    let shared = queues("p", &bench.writer, &book).with_remote(Some(desk.clone()));
    put_halted_for(&watch.remote, "t1", "fixes#1");
    *watch.queue_swaps_fail.lock().unwrap() = true;

    let error = shared
        .close_shared("fixes", 1, "kim", "fixed")
        .await
        .unwrap_err();

    assert!(format!("{error:#}").contains("did not answer"), "{error:#}");
    assert!(
        watch.fix_at_release.lock().unwrap().is_empty(),
        "no task ref is written"
    );
    assert_eq!(held_for(&watch.remote, "t1"), Some("fixes#1".to_string()));
    assert_eq!(watch.fix_state(), Some(ItemState::Open));
    assert_eq!(stored(&bench.writer, 1).state, ItemState::Open);
}

/// Exhausts fix 1 on the remote record and in this store's copy, with three attempts.
async fn exhaust_fix_one_everywhere(
    desk: &crate::remote_queues::RemoteQueueStore,
    writer: &StateWriter,
) {
    let exhaust = |item: &mut Item| {
        item.state = ItemState::Exhausted;
        item.attempts = 3;
        item.ended = Some(Ended {
            by: "lane build-1".to_string(),
            at: NOW.to_string(),
            why: "attempt 3 of 3 failed".to_string(),
        });
    };
    desk.change_items("fixes", "exhausting", |items| {
        exhaust(items.iter_mut().find(|item| item.seq == 1).unwrap());
        Ok(Some(()))
    })
    .await
    .unwrap();
    let mut copy = stored(writer, 1);
    exhaust(&mut copy);
    put(writer, &copy);
}

#[gpui::test]
async fn requeueing_an_exhausted_fix_reopens_it_on_the_remote_record(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let watch = Arc::new(ReleaseWatch::default());
    let desk = watched_store(&watch);
    remote_fixes(&desk, &bench.writer).await;
    exhaust_fix_one_everywhere(&desk, &bench.writer).await;
    let shared = queues("p", &bench.writer, &book).with_remote(Some(desk.clone()));

    let requeued = shared.requeue("fixes", 1, "kim").unwrap();

    assert_eq!((requeued.state, requeued.attempts), (ItemState::Open, 0));
    let view = desk.view("fixes").await.unwrap();
    assert_eq!(view.items[0].item, requeued, "the record is open again");
    let copy = stored(&bench.writer, 1);
    assert_eq!(
        (copy.state, copy.attempts, copy.ended),
        (ItemState::Open, 0, None),
        "the copy agrees"
    );
}

#[gpui::test]
async fn a_requeue_whose_remote_swap_fails_changes_nothing(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let watch = Arc::new(ReleaseWatch::default());
    let desk = watched_store(&watch);
    remote_fixes(&desk, &bench.writer).await;
    exhaust_fix_one_everywhere(&desk, &bench.writer).await;
    let shared = queues("p", &bench.writer, &book).with_remote(Some(desk.clone()));
    *watch.queue_swaps_fail.lock().unwrap() = true;

    let error = shared.requeue("fixes", 1, "kim").unwrap_err();

    assert!(format!("{error:#}").contains("did not answer"), "{error:#}");
    assert_eq!(watch.fix_state(), Some(ItemState::Exhausted));
    assert_eq!(stored(&bench.writer, 1).state, ItemState::Exhausted);
}

/// Self-healing's repair rule over `fixes`, two repairs deep (the setting's default).
fn repair_rule() -> crate::queues::RepairRule {
    crate::queues::RepairRule {
        queue: "fixes".to_string(),
        depth: 2,
        dedupe: Some("signature".to_string()),
        retry_rounds: None,
        retries: None,
    }
}

/// The pulls of a repair test, following `rule`.
fn repair_pulls(rule: Option<crate::queues::RepairRule>) -> QueuePulls {
    let pulls = QueuePulls::new(book("p", FIXES), clock());
    pulls.set_repair(rule);
    pulls
}

/// Gives item `seq` of `fixes` as stored a self-healing record at `depth` repairing `subject`.
fn heal(writer: &StateWriter, seq: u64, depth: u32, subject: Option<&str>) {
    let mut item = stored(writer, seq);
    item.healing = Some(bongos_pools_model::Healing {
        depth,
        subject: subject.map(str::to_string),
        ..Default::default()
    });
    put(writer, &item);
}

/// Sets the last sequence number of `fixes` to `last`, as the pushes of items 1 to `last` would.
fn set_last_seq(writer: &StateWriter, last: u64) {
    let last = i64::try_from(last).unwrap();
    writer
        .transact(|tx| {
            tx.kv(QUEUES_NAMESPACE)
                .put(&seq_key("fixes"), toml::Value::Integer(last))
        })
        .unwrap();
}

/// Puts item `seq` of `fixes` exhausted after three attempts, a self-healing fix at `depth`.
fn put_exhausted_fix(writer: &StateWriter, seq: u64, depth: u32) {
    put_item(writer, seq, &[("test", "t")]);
    let mut item = stored(writer, seq);
    item.state = ItemState::Exhausted;
    item.attempts = 3;
    item.ended = Some(Ended {
        by: "queues".to_string(),
        at: NOW.to_string(),
        why: "attempt 3 of 3 failed".to_string(),
    });
    put(writer, &item);
    heal(writer, seq, depth, None);
}

/// Puts item `seq` claimed for run `run` on its last attempt, at `depth` repairing `subject`, and
/// records the run as failed.
fn put_failing_fix(bench: &LaneBench, seq: u64, run: &str, depth: u32, subject: Option<&str>) {
    put_claimed(&bench.writer, seq, run, 2);
    heal(&bench.writer, seq, depth, subject);
    set_last_seq(&bench.writer, seq);
    bench
        .engine
        .record(run, RunStatus::Failed, Some("node failed: last"));
}

// Under the repair rule a self-healing fix exhausted at depth 1 files its repair at depth 2,
// linked before it, in the transaction that exhausts it, and owes no notice.
#[gpui::test]
async fn a_depth_1_fix_exhausted_files_a_depth_2_repair_and_owes_no_notice(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let pulls = repair_pulls(Some(repair_rule()));
    put_failing_fix(&bench, 1, "0190last", 1, None);
    let before = generation(&bench);

    let reconciled = reconcile(&pulls, "p", &bench, cx);

    assert_eq!(reconciled.counted, [1]);
    assert_eq!(
        generation(&bench),
        before + 1,
        "the exhaustion and the repair are one write"
    );
    assert_eq!(stored(&bench.writer, 1).state, ItemState::Exhausted);
    let repair = stored(&bench.writer, 2);
    assert_eq!(repair.state, ItemState::Open);
    assert_eq!(repair.pushed.by, "self-healing");
    let healing = repair.healing.as_ref().unwrap();
    assert_eq!(
        (healing.depth, healing.subject.as_deref()),
        (2, Some("item-1"))
    );
    assert_eq!(
        repair
            .before
            .iter()
            .map(|link| (link.kind, link.id.as_str(), link.name.as_str()))
            .collect::<Vec<_>>(),
        [(bongos_pools_model::LinkKind::Item, "item-1", "fixes#1")]
    );
    assert_eq!(
        repair.fields["test"], "t",
        "the repair names the stopped work"
    );
    assert!(
        repair.fields["reason"].contains("fixes#1"),
        "and the item it repairs: {:?}",
        repair.fields
    );
    assert_eq!(take_exhausted_notices(&bench.writer).unwrap(), []);
    assert_eq!(crate::queues::owed_needs_you(&bench.writer).unwrap(), []);
}

// Local queues under retries write no retry record: the exhaustion and its repair are as before.
#[gpui::test]
async fn local_queues_under_retries_write_no_retry_record(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let retrying = bongos_hosted_model::SelfHealing {
        enabled: true,
        queue: Some("fixes".to_string()),
        retries: true,
        ..Default::default()
    };
    let rule = crate::queues::RepairRule {
        retry_rounds: Some(retrying.retry_rounds),
        retries: crate::queues::RetryRule::from_settings(&retrying),
        ..repair_rule()
    };
    assert!(rule.retries.is_some());
    let pulls = repair_pulls(Some(rule));
    put_failing_fix(&bench, 1, "0190last", 1, None);

    let reconciled = reconcile(&pulls, "p", &bench, cx);

    assert_eq!(reconciled.counted, [1]);
    let item = stored(&bench.writer, 1);
    assert_eq!(item.state, ItemState::Exhausted);
    assert_eq!(item.healing.as_ref().unwrap().retry, None);
    assert_eq!(
        stored(&bench.writer, 2).healing.as_ref().unwrap().retry,
        None
    );
}

// At the repair depth the exhausted repair owes one notice and one needs-you item naming it and
// its subject, in the transaction that exhausts it; a second pass writes nothing more, and the
// owed notice stays until it is taken.
#[gpui::test]
async fn a_depth_2_repair_exhausted_owes_one_notice_and_one_needs_you_item_naming_both(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let pulls = repair_pulls(Some(repair_rule()));
    put_exhausted_fix(&bench.writer, 1, 1);
    put_failing_fix(&bench, 2, "0190last", 2, Some("item-1"));
    let before = generation(&bench);

    reconcile(&pulls, "p", &bench, cx);

    assert_eq!(generation(&bench), before + 1, "one write");
    assert_eq!(stored(&bench.writer, 2).state, ItemState::Exhausted);
    assert_eq!(items(&bench.writer).len(), 2, "no deeper repair is filed");
    let needs_you = crate::queues::owed_needs_you(&bench.writer).unwrap();
    assert_eq!(needs_you.len(), 1);
    assert_eq!(needs_you[0].0, "item-2");
    assert!(
        needs_you[0].1.contains("fixes#2") && needs_you[0].1.contains("fixes#1"),
        "{}",
        needs_you[0].1
    );

    // A second pass writes nothing; the notice stays owed until it is taken.
    let again = generation(&bench);
    assert_eq!(reconcile(&pulls, "p", &bench, cx), Reconciled::default());
    put_item(&bench.writer, 5, &[("test", "u")]);
    assert_eq!(generation(&bench), again + 1, "only the unrelated write");
    assert!(owed_notice(&bench.writer, "item-2").is_some());
    assert_eq!(
        take_exhausted_notices(&bench.writer).unwrap(),
        [ExhaustedNotice {
            queue: "fixes".to_string(),
            item: 2,
            holds: Vec::new(),
        }]
    );
    assert_eq!(owed_notice(&bench.writer, "item-2"), None, "taken once");
    assert_eq!(take_exhausted_notices(&bench.writer).unwrap(), []);
    assert_eq!(
        crate::queues::owed_needs_you(&bench.writer).unwrap(),
        needs_you
    );
}

// The needs-you item a depth-2 repair owes is delivered as a notice once, and its key is gone.
#[gpui::test]
async fn an_owed_needs_you_item_is_delivered_once_and_cleared(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let pulls = repair_pulls(Some(repair_rule()));
    put_exhausted_fix(&bench.writer, 1, 1);
    put_failing_fix(&bench, 2, "0190last", 2, Some("item-1"));
    reconcile(&pulls, "p", &bench, cx);
    let owed = crate::queues::owed_needs_you(&bench.writer).unwrap();
    assert_eq!(owed.len(), 1);

    let book = QueueBook::default();
    let claims = QueueClaims::default();
    let (watch, told) = queue_watch("p", &bench, &book, &claims, &Arc::new(pulls), None);
    cx.update(|cx| watch.send_notices(&bench.writer, cx));
    let texts: Vec<String> = told.notices().into_iter().map(|(_, text)| text).collect();
    assert!(texts.contains(&owed[0].1), "{texts:?}");
    assert_eq!(crate::queues::owed_needs_you(&bench.writer).unwrap(), []);

    let before = told.notices().len();
    cx.update(|cx| watch.send_notices(&bench.writer, cx));
    assert_eq!(told.notices().len(), before, "delivered once");
}

// A run's claim reads as healing, plain or none by the item it claims, only over a project that
// follows self-healing, and as unreadable for a run no item claims while a read failed.
#[gpui::test]
async fn a_run_claim_reads_by_the_item_the_run_claims(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    put_claimed(&bench.writer, 1, "0190plain", 2);
    put_claimed(&bench.writer, 2, "0190repair", 2);
    heal(&bench.writer, 2, 1, None);
    let claims = QueueClaims::default();
    let book = book("p", FIXES);
    bench
        .writer
        .read(|read| claims.refresh("p", read, &book))
        .unwrap();
    assert_eq!(
        claims.run_claim("0190repair"),
        RunItemClaim::None,
        "not following"
    );

    claims.set_following_repair("p", true);
    assert_eq!(claims.run_claim("0190repair"), RunItemClaim::Healing);
    assert_eq!(claims.run_claim("0190plain"), RunItemClaim::Plain);
    assert_eq!(claims.run_claim("0190other"), RunItemClaim::None);

    claims.mark_unreadable("p");
    assert_eq!(claims.run_claim("0190other"), RunItemClaim::Unreadable);
    assert_eq!(claims.run_claim("0190repair"), RunItemClaim::Healing);
    bench
        .writer
        .read(|read| claims.refresh("p", read, &book))
        .unwrap();
    assert_eq!(
        claims.run_claim("0190other"),
        RunItemClaim::None,
        "read again"
    );
}

// A repair whose run succeeds requeues its exhausted subject: open, with no attempt.
#[gpui::test]
async fn a_depth_2_repair_done_requeues_its_depth_1_subject(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let pulls = repair_pulls(Some(repair_rule()));
    put_exhausted_fix(&bench.writer, 1, 1);
    put_claimed(&bench.writer, 2, "0190done", 0);
    heal(&bench.writer, 2, 2, Some("item-1"));
    bench.engine.record("0190done", RunStatus::Succeeded, None);

    let reconciled = reconcile(&pulls, "p", &bench, cx);

    assert_eq!(reconciled.done, [2]);
    assert_eq!(stored(&bench.writer, 2).state, ItemState::Done);
    let subject = stored(&bench.writer, 1);
    assert_eq!(
        (
            subject.state,
            subject.attempts,
            subject.ended,
            subject.claim
        ),
        (ItemState::Open, 0, None, None)
    );
}

// An item without a self-healing record, a self-healing item of another queue than the fix
// queue, and any item while self-healing is off keep the queue's own notice and file no repair.
#[gpui::test]
async fn items_the_repair_rule_does_not_cover_keep_the_queue_notice(cx: &mut TestAppContext) {
    let other_queue = crate::queues::RepairRule {
        queue: "heals".to_string(),
        depth: 2,
        dedupe: None,
        retry_rounds: None,
        retries: None,
    };
    for (rule, healing) in [
        (Some(repair_rule()), false),
        (Some(other_queue), true),
        (None, true),
    ] {
        let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
        let pulls = repair_pulls(rule.clone());
        put_failing_fix(&bench, 1, "0190last", 1, None);
        if !healing {
            let mut item = stored(&bench.writer, 1);
            item.healing = None;
            put(&bench.writer, &item);
        }

        reconcile(&pulls, "p", &bench, cx);

        assert_eq!(stored(&bench.writer, 1).state, ItemState::Exhausted);
        assert_eq!(items(&bench.writer).len(), 1, "{rule:?}: no repair");
        assert_eq!(
            take_exhausted_notices(&bench.writer).unwrap(),
            [ExhaustedNotice {
                queue: "fixes".to_string(),
                item: 1,
                holds: Vec::new(),
            }],
            "{rule:?}"
        );
        assert_eq!(crate::queues::owed_needs_you(&bench.writer).unwrap(), []);
    }
}

#[gpui::test]
async fn the_fix_queue_acts_as_repair_only_while_self_healing_is_on(_cx: &mut TestAppContext) {
    use bongos_pools_model::ExhaustedAction;

    let fixes = bongos_pools_model::parse_queues(FIXES).unwrap().decls[0].clone();
    let decl = |name: &str, action: ExhaustedAction| bongos_pools_model::QueueDecl {
        name: name.to_string(),
        on_exhausted: action,
        ..fixes.clone()
    };
    let rule = repair_rule();
    let on = Some(&rule);
    let action = crate::queues::exhausted_action;
    assert_eq!(
        action(&decl("fixes", ExhaustedAction::Notify), on),
        ExhaustedAction::Repair
    );
    assert_eq!(
        action(&decl("fixes", ExhaustedAction::Stop), on),
        ExhaustedAction::Repair
    );
    assert_eq!(
        action(&decl("fixes", ExhaustedAction::Repair), None),
        ExhaustedAction::Notify,
        "self-healing off"
    );
    assert_eq!(
        action(&decl("other", ExhaustedAction::Repair), on),
        ExhaustedAction::Notify,
        "not the fix queue"
    );
    assert_eq!(
        action(&decl("other", ExhaustedAction::Stop), on),
        ExhaustedAction::Stop
    );

    let off = bongos_hosted_model::SelfHealing::default();
    assert_eq!(crate::queues::RepairRule::from_settings(&off), None);
    let mut settings = bongos_hosted_model::SelfHealing {
        retries: false,
        ..bongos_hosted_model::SelfHealing::on_for_tests("fixes")
    };
    assert_eq!(
        crate::queues::RepairRule::from_settings(&settings),
        Some(repair_rule())
    );
    let retrying = settings.clone().with_retries();
    assert_eq!(
        crate::queues::RepairRule::from_settings(&retrying).map(|rule| rule.retry_rounds),
        Some(Some(retrying.retry_rounds)),
        "retries on carry the rounds"
    );
    settings.repair_depth = 0;
    assert_eq!(
        crate::queues::RepairRule::from_settings(&settings).map(|rule| rule.depth),
        Some(1),
        "at least one repair deep"
    );
}

/// The remote of a repair test, this engine's store on it following the repair rule, and the
/// pulls of a project `p` whose queues are on it.
fn remote_repair_bench() -> (
    Arc<crate::remote_test_support::FakeRemote>,
    Arc<crate::remote_queues::RemoteQueueStore>,
    QueuePulls,
) {
    let remote = Arc::new(crate::remote_test_support::FakeRemote::default());
    let desk = remote_store(&remote);
    desk.set_repair(Some(repair_rule()), "p");
    let remotes = crate::queues::RemoteQueues::default();
    remotes.set("p", Some(desk.clone()));
    let pulls = QueuePulls::new(book("p", FIXES), clock()).with_remotes(remotes);
    pulls.set_repair(Some(repair_rule()));
    (remote, desk, pulls)
}

/// Pushes onto the remote `desk` an exhausted fix `id-1` at depth 1 and a fix `id-2` at `depth`
/// repairing it, takes `id-2` for lane `build-1`'s run `run` on its last attempt and keeps its
/// copy in `bench`'s store, with the run recorded as failed.
async fn remote_failing_fix(
    desk: &crate::remote_queues::RemoteQueueStore,
    bench: &LaneBench,
    run: &str,
    depth: u32,
) {
    remote_failing_fix_by(
        desk,
        bench,
        run,
        depth,
        ClaimBy::Lane("build-1".to_string()),
    )
    .await;
}

/// [`remote_failing_fix`], `id-2` taken by `by`.
async fn remote_failing_fix_by(
    desk: &crate::remote_queues::RemoteQueueStore,
    bench: &LaneBench,
    run: &str,
    depth: u32,
    by: ClaimBy,
) {
    for id in ["id-1", "id-2"] {
        let fields = std::collections::BTreeMap::from([("test".to_string(), "t".to_string())]);
        desk.enqueue("fixes", id, fields, "kim").await.unwrap();
    }
    desk.change_items("fixes", "healing", |items| {
        items[0].state = ItemState::Exhausted;
        items[0].attempts = 3;
        items[0].healing = Some(bongos_pools_model::Healing {
            depth: 1,
            ..Default::default()
        });
        items[1].attempts = 2;
        items[1].healing = Some(bongos_pools_model::Healing {
            depth,
            subject: Some("id-1".to_string()),
            ..Default::default()
        });
        Ok(Some(()))
    })
    .await
    .unwrap();
    let taken = desk.take("fixes", by, run).await.unwrap().unwrap();
    assert_eq!(taken.id, "id-2");
    put(&bench.writer, &taken);
    bench
        .engine
        .record(run, RunStatus::Failed, Some("node failed: last"));
}

/// The record of `fixes` on `remote`.
fn fixes_record(
    remote: &crate::remote_test_support::FakeRemote,
) -> crate::remote_queues::QueueRecord {
    let key = crate::remote_queues::queue_key("fixes").unwrap();
    toml::from_str(&remote.body(&key).unwrap()).unwrap()
}

// Under a remote authority the copy's settling owes no notice below the repair depth and files no
// local repair: the remote settle swap files it on the queue's record.
#[gpui::test]
async fn under_a_remote_authority_a_depth_1_fix_files_its_repair_on_the_record(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let (remote, desk, pulls) = remote_repair_bench();
    remote_failing_fix(&desk, &bench, "0190last", 1).await;

    reconcile(&pulls, "p", &bench, cx);

    assert_eq!(stored(&bench.writer, 2).state, ItemState::Exhausted);
    assert_eq!(items(&bench.writer).len(), 1, "no local repair");
    assert_eq!(take_exhausted_notices(&bench.writer).unwrap(), []);
    let record = fixes_record(&remote);
    assert_eq!(record.items.len(), 3);
    assert_eq!(record.items[1].item.state, ItemState::Exhausted);
    let repair = &record.items[2].item;
    let healing = repair.healing.as_ref().unwrap();
    assert_eq!(
        (healing.depth, healing.subject.as_deref()),
        (2, Some("id-2"))
    );
    assert!(record.needs_you.is_empty());
}

// Under a remote authority a repair exhausted at the repair depth owes the copy's one notice and
// writes one needs-you inbox item on the remote naming it and its subject; a second pass writes
// nothing more.
#[gpui::test]
async fn under_a_remote_authority_a_depth_2_repair_owes_one_notice_and_one_inbox_item(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let (remote, desk, pulls) = remote_repair_bench();
    remote_failing_fix(&desk, &bench, "0190last", 2).await;

    reconcile(&pulls, "p", &bench, cx);

    assert_eq!(fixes_record(&remote).items.len(), 2, "no deeper repair");
    assert!(fixes_record(&remote).needs_you.is_empty(), "delivered");
    let inbox = crate::remote_queues::needs_you_key("id-2").unwrap();
    let body = remote.body(&inbox).expect("the needs-you item");
    assert!(
        body.contains("fixes#2") && body.contains("fixes#1"),
        "{body}"
    );
    assert_eq!(crate::queues::owed_needs_you(&bench.writer).unwrap(), []);
    assert_eq!(
        take_exhausted_notices(&bench.writer).unwrap(),
        [ExhaustedNotice {
            queue: "fixes".to_string(),
            item: 2,
            holds: Vec::new(),
        }]
    );

    let swaps = remote.swaps();
    assert_eq!(reconcile(&pulls, "p", &bench, cx), Reconciled::default());
    assert_eq!(desk.deliver_needs_you("fixes").await.unwrap(), 0);
    assert_eq!(remote.swaps(), swaps, "the second pass writes nothing");
    assert_eq!(take_exhausted_notices(&bench.writer).unwrap(), []);
}

/// `fixes` de-duplicating on its `key` field, which a repair sets apart from its subject's.
const KEYED_FIXES: &str = "schema = 1\n[[queue]]\nname = \"fixes\"\nitem = { test = { type = \"text\" }, key = { type = \"text\", optional = true } }\ndedupe = \"key\"\n";

/// Settles, as a consumer's job end does, the item trigger `fixer` claimed for `run`, following
/// `rule` (local or `remote`), and settles it on `desk` too; the item settled.
fn settle_by_trigger(
    writer: &StateWriter,
    run: &str,
    end: crate::queues::TriggerRunEnd,
    rule: Option<&crate::queues::RepairRule>,
    desk: Option<&crate::remote_queues::RemoteQueueStore>,
) -> Option<Item> {
    let repair = crate::queues::Repair {
        rule,
        remote: desk.is_some(),
    };
    let settled = writer
        .transact(|tx| {
            crate::queues::settle_trigger_claim(
                tx,
                run,
                &end,
                crate::queues::QueueLimits::default(),
                |_| 3,
                NOW,
                repair,
            )
        })
        .unwrap();
    crate::queues::settle_remote_copies(desk, settled.as_slice());
    settled
}

/// The end of a consumer's run closed after it failed.
fn failed_end() -> crate::queues::TriggerRunEnd {
    crate::queues::TriggerRunEnd::Cancelled {
        failure: Some("node failed: last".to_string()),
        facts: None,
    }
}

/// Puts item `seq` with `pairs`, claimed by trigger `fixer` for `run` after `attempts` attempts,
/// at `depth` repairing `subject`.
fn put_trigger_claimed(
    writer: &StateWriter,
    seq: u64,
    pairs: &[(&str, &str)],
    run: &str,
    attempts: u32,
    depth: u32,
    subject: Option<&str>,
) {
    put_item(writer, seq, pairs);
    let mut item = stored(writer, seq);
    item.state = ItemState::Claimed;
    item.attempts = attempts;
    item.claim = Some(Claim {
        by: ClaimBy::Trigger("fixer".to_string()),
        run: run.to_string(),
        since: NOW.to_string(),
    });
    put(writer, &item);
    heal(writer, seq, depth, subject);
    set_last_seq(writer, seq);
}

// A self-healing fix a trigger claimed, exhausted at depth 1, files its depth 2 repair as a
// lane's does and owes no notice.
#[gpui::test]
async fn a_trigger_claimed_depth_1_fix_exhausted_files_a_depth_2_repair_and_owes_no_notice(
    _cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    put_trigger_claimed(&bench.writer, 1, &[("test", "t")], "0190last", 2, 1, None);
    let rule = repair_rule();

    let settled = settle_by_trigger(&bench.writer, "0190last", failed_end(), Some(&rule), None);

    assert_eq!(settled.map(|item| item.state), Some(ItemState::Exhausted));
    let repair = stored(&bench.writer, 2);
    assert_eq!(repair.state, ItemState::Open);
    let healing = repair.healing.as_ref().unwrap();
    assert_eq!(
        (healing.depth, healing.subject.as_deref()),
        (2, Some("item-1"))
    );
    assert_eq!(take_exhausted_notices(&bench.writer).unwrap(), []);
    assert_eq!(crate::queues::owed_needs_you(&bench.writer).unwrap(), []);
}

// A repair a trigger claimed, exhausted at the repair depth, owes one notice and one needs-you
// item and files no deeper repair.
#[gpui::test]
async fn a_trigger_claimed_depth_2_repair_exhausted_owes_one_notice(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    put_exhausted_fix(&bench.writer, 1, 1);
    put_trigger_claimed(
        &bench.writer,
        2,
        &[("test", "t")],
        "0190last",
        2,
        2,
        Some("item-1"),
    );
    let rule = repair_rule();

    settle_by_trigger(&bench.writer, "0190last", failed_end(), Some(&rule), None);

    assert_eq!(stored(&bench.writer, 2).state, ItemState::Exhausted);
    assert_eq!(items(&bench.writer).len(), 2, "no deeper repair is filed");
    assert_eq!(
        take_exhausted_notices(&bench.writer).unwrap(),
        [ExhaustedNotice {
            queue: "fixes".to_string(),
            item: 2,
            holds: Vec::new(),
        }]
    );
    let needs_you = crate::queues::owed_needs_you(&bench.writer).unwrap();
    assert_eq!(
        needs_you
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        ["item-2"]
    );
}

// A repair a trigger claimed whose run succeeds requeues its exhausted subject.
#[gpui::test]
async fn a_trigger_claimed_repair_done_requeues_its_subject(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    put_exhausted_fix(&bench.writer, 1, 1);
    put_trigger_claimed(
        &bench.writer,
        2,
        &[("test", "t")],
        "0190done",
        0,
        2,
        Some("item-1"),
    );
    let rule = repair_rule();

    settle_by_trigger(
        &bench.writer,
        "0190done",
        crate::queues::TriggerRunEnd::Succeeded,
        Some(&rule),
        None,
    );

    assert_eq!(stored(&bench.writer, 2).state, ItemState::Done);
    let subject = stored(&bench.writer, 1);
    assert_eq!(
        (subject.state, subject.attempts, subject.ended),
        (ItemState::Open, 0, None)
    );
}

// Under a remote authority a trigger-claimed depth 1 fix owes no notice and files no local
// repair: the remote settle swap files the one repair.
#[gpui::test]
async fn under_a_remote_authority_a_trigger_claimed_depth_1_fix_files_one_repair(
    _cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let (remote, desk, _pulls) = remote_repair_bench();
    let fixer = ClaimBy::Trigger("fixer".to_string());
    remote_failing_fix_by(&desk, &bench, "0190last", 1, fixer).await;
    let rule = repair_rule();

    settle_by_trigger(
        &bench.writer,
        "0190last",
        failed_end(),
        Some(&rule),
        Some(&desk),
    );

    assert_eq!(stored(&bench.writer, 2).state, ItemState::Exhausted);
    assert_eq!(items(&bench.writer).len(), 1, "no local repair");
    assert_eq!(take_exhausted_notices(&bench.writer).unwrap(), []);
    let record = fixes_record(&remote);
    assert_eq!(record.items.len(), 3, "one repair, on the record");
    let healing = record.items[2].item.healing.as_ref().unwrap();
    assert_eq!(
        (healing.depth, healing.subject.as_deref()),
        (2, Some("id-2"))
    );
    assert!(record.needs_you.is_empty());
}

// Under a remote authority a trigger-claimed repair at the repair depth owes the copy's one
// notice and the remote's one needs-you inbox item, and no local needs-you item.
#[gpui::test]
async fn under_a_remote_authority_a_trigger_claimed_depth_2_repair_owes_one_notice(
    _cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let (remote, desk, _pulls) = remote_repair_bench();
    let fixer = ClaimBy::Trigger("fixer".to_string());
    remote_failing_fix_by(&desk, &bench, "0190last", 2, fixer).await;
    let rule = repair_rule();

    settle_by_trigger(
        &bench.writer,
        "0190last",
        failed_end(),
        Some(&rule),
        Some(&desk),
    );

    assert_eq!(fixes_record(&remote).items.len(), 2, "no deeper repair");
    let inbox = crate::remote_queues::needs_you_key("id-2").unwrap();
    assert!(remote.body(&inbox).is_some(), "the needs-you item");
    assert_eq!(crate::queues::owed_needs_you(&bench.writer).unwrap(), []);
    assert_eq!(
        take_exhausted_notices(&bench.writer).unwrap(),
        [ExhaustedNotice {
            queue: "fixes".to_string(),
            item: 2,
            holds: Vec::new(),
        }]
    );
}

// Under a remote authority a trigger-claimed repair whose run succeeds requeues its subject on
// the remote's record.
#[gpui::test]
async fn under_a_remote_authority_a_trigger_claimed_repair_done_requeues_its_subject(
    _cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let (remote, desk, _pulls) = remote_repair_bench();
    let fixer = ClaimBy::Trigger("fixer".to_string());
    remote_failing_fix_by(&desk, &bench, "0190done", 2, fixer).await;
    let rule = repair_rule();

    settle_by_trigger(
        &bench.writer,
        "0190done",
        crate::queues::TriggerRunEnd::Succeeded,
        Some(&rule),
        Some(&desk),
    );

    let record = fixes_record(&remote);
    assert_eq!(record.items[1].item.state, ItemState::Done);
    let subject = &record.items[0].item;
    assert_eq!(
        (subject.state, subject.attempts, subject.ended.clone()),
        (ItemState::Open, 0, None)
    );
    assert_eq!(items(&bench.writer).len(), 1, "nothing requeued locally");
}

// A repair sets apart the field its fix queue declares as `dedupe`, whatever it is named, so a
// later stop with its subject's value does not fold into the repair.
#[gpui::test]
async fn a_repair_sets_apart_the_queues_declared_dedupe_field(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let keyed = book("p", KEYED_FIXES);
    let rule = repair_rule().declared_by(keyed.queue("p", "fixes").as_ref());
    assert_eq!(rule.dedupe.as_deref(), Some("key"));
    put_trigger_claimed(
        &bench.writer,
        1,
        &[("test", "t"), ("key", "k1")],
        "0190last",
        2,
        1,
        None,
    );

    settle_by_trigger(&bench.writer, "0190last", failed_end(), Some(&rule), None);

    let repair = stored(&bench.writer, 2);
    assert_eq!(repair.fields["key"], "repair-of-item-1");
    let later = queues("p", &bench.writer, &keyed)
        .push_folding(
            "fixes",
            std::collections::BTreeMap::from([
                ("test".to_string(), "t".to_string()),
                ("key".to_string(), "k1".to_string()),
            ]),
            None,
            crate::queue_links::Links::default(),
            "self-healing",
        )
        .unwrap();
    assert_ne!(
        later.item.id, repair.id,
        "the stop does not fold into the repair"
    );
    assert_eq!(stored(&bench.writer, 2).fields, repair.fields);
}

// The repair rule follows the commit's `[self_healing]` settings: on with a queue it is the
// rule of that queue at the repair depth, de-duplicating on what the queue declares; off, absent
// or unreadable settings leave no rule, so every queue settles as before.
#[gpui::test]
async fn following_repair_sets_the_rule_from_the_hosted_settings_and_clears_it(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let claims = QueueClaims::default();
    let pulls = register(cx, &book, &claims);
    let (watch, _told) = queue_watch("p", &bench, &book, &claims, &pulls, None);
    assert!(pulls.repair_rule().is_none(), "no rule before a commit");

    let on = "schema = 1\n[self_healing]\nenabled = true\nqueue = \"fixes\"\nrepair_depth = 3\n";
    cx.update(|cx| watch.follow_repair(Some(on), cx));
    let rule = pulls.repair_rule().expect("self-healing on sets the rule");
    assert_eq!((rule.queue.as_str(), rule.depth), ("fixes", 3));
    assert_eq!(rule.dedupe, None, "the queue's own declaration decides");

    for (what, hosted) in [
        (
            "off",
            Some("schema = 1\n[self_healing]\nenabled = false\nqueue = \"fixes\"\n"),
        ),
        ("not read", Some("this is not toml [")),
        ("absent", None),
    ] {
        cx.update(|cx| watch.follow_repair(Some(on), cx));
        assert!(pulls.repair_rule().is_some(), "{what}: set again first");
        cx.update(|cx| watch.follow_repair(hosted, cx));
        assert!(pulls.repair_rule().is_none(), "{what}: the rule is cleared");
    }
}
