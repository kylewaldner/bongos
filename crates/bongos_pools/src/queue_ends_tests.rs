//! The ends of queue item jobs and their trees, over feature 48's dispatcher with the fake host
//! and run engine of the lane tests and a real state store. The clock is the test's; nothing
//! sleeps.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use bongos_lanes::{
    BeforeJob, Dispatcher, Holds, JobChange, JobEnd, JobEngine as _, JobHook, JobHookCx, JobHooks,
    LaneAfterJob, LaneTarget, PickExtension as _, PickExtensions, put_lane,
};
use bongos_lanes_model::{Author, JobRecord, LaneId, LaneState, RunSubject, TaskId, WaitReason};
use bongos_pools_model::{
    Item, ItemRefusal, ItemState, Link, LinkKind, QUEUES_NAMESPACE, Stamp, item_key,
};
use bongos_workflow::lifecycle::RefusalKind;
use bongos_workflow::{Refusal, RunStatus, RunTree, StartSubject};
use bongos_workflow_model::record::{EndState, Lifecycle};
use gpui::{App, Task, TestAppContext};

use crate::lanes_tests::LaneBench;
use crate::participant::{QueueWatch, watch_queues};
use crate::queues::{QUEUE_WORK, QueueBook, QueueClaims, QueuePulls, clear_refused, read_items};
use crate::queues_tests::{
    FIXES, NOW, book, claimed, clock, fields, item_jobs, items, pulls_table, put_item, queues,
};

/// Registers the queue pulls of `book`, noting claims in `claims`.
pub(crate) fn register(
    cx: &mut TestAppContext,
    book: &QueueBook,
    claims: &QueueClaims,
) -> Arc<QueuePulls> {
    let pulls = Arc::new(QueuePulls::new(book.clone(), clock()).with_claims(claims.clone()));
    let registered = pulls.clone();
    cx.update(|cx| PickExtensions::register(registered, cx));
    pulls
}

/// The lane table of `count` build lanes pulling `fixes` with `priority`.
pub(crate) fn lane_table(count: u32, priority: &str) -> bongos_lanes_model::LaneTable {
    bongos_lanes_model::parse_accepting(&pulls_table(count, priority, ""), &crate::LANE_TABLE_KEYS)
        .unwrap()
}

/// The run of lane `build-<index>`'s job.
pub(crate) fn job_run(bench: &LaneBench, index: u32) -> String {
    bench
        .lane(index)
        .job
        .unwrap_or_else(|| panic!("build-{index} has no job"))
        .run_id
}

pub(crate) fn set(bench: &LaneBench, run: &str, status: RunStatus, cx: &mut TestAppContext) {
    cx.update(|cx| bench.engine.set(run, status, cx));
    cx.run_until_parked();
}

pub(crate) fn fail(bench: &LaneBench, run: &str, failure: &str, cx: &mut TestAppContext) {
    cx.update(|cx| bench.engine.fail(run, failure, cx));
    cx.run_until_parked();
}

pub(crate) fn pick_now(dispatcher: &Dispatcher, cx: &mut TestAppContext) {
    cx.update(|cx| dispatcher.pick_now(cx));
    cx.run_until_parked();
}

pub(crate) fn item(bench: &LaneBench) -> bongos_pools_model::Item {
    items(&bench.writer).remove(0)
}

// PRD 11 and Scenario 3 up to exhaustion: a failed item run is closed with a cancel first, and on
// that cancel the item reopens with one attempt and the failure recorded, so it never runs again
// beside a run that can still be retried; the lane stays idle, never halted, and takes the item
// again; the third failure exhausts it and no lane takes it any more.
#[gpui::test]
async fn a_failed_item_run_is_closed_then_the_item_reopens_until_it_is_exhausted(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    register(cx, &book, &QueueClaims::default());
    put_item(&bench.writer, 1, &[("test", "crates/a::b")]);
    let _started = bench.start(cx).await;

    let mut runs = Vec::new();
    for attempt in 1..=3u32 {
        let run = job_run(&bench, 1);
        assert!(!runs.contains(&run), "a new run for each attempt");
        runs.push(run.clone());
        assert_eq!(item(&bench).state, ItemState::Claimed);
        fail(
            &bench,
            &run,
            &format!("node failed: test failed {attempt}"),
            cx,
        );

        assert_eq!(
            bench.engine.run_status(&run),
            Some(RunStatus::Cancelled),
            "the failed run is closed"
        );
        let item = item(&bench);
        assert_eq!(item.attempts, attempt);
        assert_eq!(item.failures.len(), attempt as usize);
        let failure = item.failures.last().unwrap();
        assert_eq!(failure.attempt, attempt);
        assert_eq!(failure.run, run);
        assert_eq!(
            failure.reason,
            format!("node failed: test failed {attempt}")
        );
        assert_eq!(failure.at, NOW);
        assert!(item.refused.is_none());
        assert_ne!(bench.lane(1).state, LaneState::Halted);
        if attempt < 3 {
            // Reopened, then taken again by the idle lane with a new run.
            assert_eq!(item.state, ItemState::Claimed);
            assert_ne!(item.claim.unwrap().run, run);
        } else {
            assert_eq!(item.state, ItemState::Exhausted);
            assert!(item.claim.is_none());
            assert_eq!(item.ended.unwrap().why, "attempt 3 of 3 failed");
        }
    }
    let lane = bench.lane(1);
    assert_eq!(lane.state, LaneState::Idle);
    assert!(lane.job.is_none());
    assert_eq!(
        item_jobs(&bench).len(),
        3,
        "an exhausted item is not taken again"
    );
}

// A person's cancel of a run that did not fail reopens the item with no attempt.
#[gpui::test]
async fn a_cancelled_run_reopens_its_item_with_no_attempt(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    register(cx, &book, &QueueClaims::default());
    put_item(&bench.writer, 1, &[("test", "t")]);
    let _started = bench.start(cx).await;
    let run = job_run(&bench, 1);

    set(&bench, &run, RunStatus::Cancelled, cx);

    let item = item(&bench);
    assert_eq!(item.attempts, 0);
    assert!(item.failures.is_empty());
    assert!(item.refused.is_none());
    // Open again, so the idle lane took it once more with a new run.
    assert_eq!(item.state, ItemState::Claimed);
    assert_ne!(item.claim.unwrap().run, run);
}

// Cancel while waiting: a run waiting on a person (a gate, or a merge into a branch checked out
// elsewhere) keeps the claim and the lane's job; its cancel reopens the item with no attempt.
#[gpui::test]
async fn a_run_waiting_on_a_person_keeps_its_claim_until_it_is_cancelled(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    register(cx, &book, &QueueClaims::default());
    put_item(&bench.writer, 1, &[("test", "t")]);
    let _started = bench.start(cx).await;
    let run = job_run(&bench, 1);

    set(&bench, &run, RunStatus::WaitingOnYou, cx);
    assert_eq!(claimed(&bench.writer)[0].2, run, "the claim stays");
    assert_eq!(job_run(&bench, 1), run);

    set(&bench, &run, RunStatus::Cancelled, cx);
    let item = item(&bench);
    assert_eq!(item.attempts, 0);
    assert!(item.failures.is_empty());
    assert_ne!(item.claim.unwrap().run, run);
}

/// A job hook that counts its `after_job` calls by run and can refuse every job.
#[derive(Default)]
struct Recorder {
    after: Mutex<Vec<String>>,
    refuse: AtomicBool,
    /// While set, `before_job` never answers.
    hang: AtomicBool,
}

impl Recorder {
    fn after(&self) -> Vec<String> {
        self.after.lock().unwrap().clone()
    }
}

struct RecordingHook(Arc<Recorder>);

impl JobHook for RecordingHook {
    fn before_job(
        &self,
        _lane: &LaneId,
        _job: &JobRecord,
        _hcx: JobHookCx,
        cx: &mut App,
    ) -> Task<BeforeJob> {
        if self.0.hang.load(Ordering::SeqCst) {
            return cx
                .foreground_executor()
                .spawn(futures::future::pending::<BeforeJob>());
        }
        if self.0.refuse.load(Ordering::SeqCst) {
            return Task::ready(BeforeJob::Refuse {
                reason: WaitReason::Hook {
                    point: "before_job".to_string(),
                    message: "hook script failed".to_string(),
                },
            });
        }
        Task::ready(BeforeJob::Go)
    }

    fn after_job(&self, _lane: &LaneId, job: &JobRecord, _end: &JobEnd, _cx: &mut App) -> Task<()> {
        self.0.after.lock().unwrap().push(job.run_id.clone());
        Task::ready(())
    }
}

fn hook(cx: &mut TestAppContext) -> Arc<Recorder> {
    let recorder = Arc::new(Recorder::default());
    let registered = Arc::new(RecordingHook(recorder.clone()));
    cx.update(|cx| JobHooks::register(registered, cx));
    recorder
}

// A halted run keeps its claim and its lane keeps the job, so the job's after-job hook runs only
// when the lane releases it (here, the cancel that reopens the item).
#[gpui::test]
async fn a_halted_runs_lane_keeps_its_job_and_runs_the_after_job_hook_on_release(
    cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let recorder = hook(cx);
    register(cx, &book, &QueueClaims::default());
    put_item(&bench.writer, 1, &[("test", "t")]);
    let _started = bench.start(cx).await;
    let run = job_run(&bench, 1);

    set(&bench, &run, RunStatus::Halted, cx);
    assert_eq!(claimed(&bench.writer)[0].2, run);
    assert_eq!(job_run(&bench, 1), run, "the lane keeps the job");
    assert_ne!(bench.lane(1).state, LaneState::Halted);
    assert!(recorder.after().is_empty(), "no after-job yet");

    set(&bench, &run, RunStatus::Cancelled, cx);
    assert_eq!(recorder.after(), vec![run]);
    assert_eq!(item(&bench).attempts, 0);
}

// The claim and the item settle exactly once: a success makes the item `Done`, and a repeated
// end of the same run changes nothing.
#[gpui::test]
async fn an_item_settles_once_whatever_ends_repeat(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let recorder = hook(cx);
    register(cx, &book, &QueueClaims::default());
    put_item(&bench.writer, 1, &[("test", "t")]);
    let _started = bench.start(cx).await;
    let run = job_run(&bench, 1);

    set(&bench, &run, RunStatus::Succeeded, cx);
    let done = item(&bench);
    assert_eq!(done.state, ItemState::Done);
    assert!(done.claim.is_none());
    let ended = done.ended.clone().unwrap();
    assert_eq!(ended.by, "lane build-1");
    assert_eq!(ended.at, NOW);
    let generation = bench.writer.generation().unwrap();

    set(&bench, &run, RunStatus::Succeeded, cx);
    set(&bench, &run, RunStatus::Cancelled, cx);
    assert_eq!(item(&bench), done);
    assert_eq!(
        bench.writer.generation().unwrap(),
        generation,
        "nothing written"
    );
    assert_eq!(recorder.after(), vec![run], "one after-job");
    assert_eq!(bench.lane(1).state, LaneState::Idle);
}

// A job dropped before its run started (a stop while its before-job hook waits) reopens its
// item once, with no attempt and no refusal.
#[gpui::test]
async fn a_job_dropped_before_its_start_reopens_its_item_once(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let recorder = hook(cx);
    recorder.hang.store(true, Ordering::SeqCst);
    register(cx, &book, &QueueClaims::default());
    put_item(&bench.writer, 1, &[("test", "t")]);
    let _started = bench.start(cx).await;
    assert_eq!(claimed(&bench.writer).len(), 1);
    assert!(item_jobs(&bench).is_empty(), "the run has not started");

    cx.update(|cx| {
        bench
            .lanes
            .stop(LaneTarget::All, Author::Person("kim".to_string()), cx)
            .unwrap()
    });
    cx.run_until_parked();

    let items = items(&bench.writer);
    assert_eq!(items.len(), 1);
    let item = &items[0];
    assert_eq!(item.state, ItemState::Open);
    assert!(item.claim.is_none());
    assert_eq!(item.attempts, 0);
    assert!(item.refused.is_none());
    assert_eq!(bench.lane(1).state, LaneState::Stopped);
}

// `NotStarted` from a failing before-job hook (step 9) reopens the item with no attempt and no
// refusal; the lane waits with the hook's output, as 48 leaves it.
#[gpui::test]
async fn a_failing_before_job_hook_reopens_the_item_with_no_refusal(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let recorder = hook(cx);
    recorder.refuse.store(true, Ordering::SeqCst);
    register(cx, &book, &QueueClaims::default());
    put_item(&bench.writer, 1, &[("test", "t")]);
    let _started = bench.start(cx).await;

    let item = item(&bench);
    assert_eq!(item.state, ItemState::Open);
    assert!(item.claim.is_none());
    assert_eq!(item.attempts, 0);
    assert!(item.refused.is_none());
    assert!(item_jobs(&bench).is_empty());
    assert_eq!(bench.lane(1).state, LaneState::Waiting);
}

// A start refused by feature 20 (a `task.*` input in a project-subject run) reopens the item
// with no attempt and `refused` set; no lane takes it until a new verified commit clears it.
#[gpui::test]
async fn a_refused_start_is_not_taken_again_until_a_new_verified_commit(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let claims = QueueClaims::default();
    register(cx, &book, &claims);
    *bench.engine.refuse.borrow_mut() = Some(Refusal::new(
        RefusalKind::BadRequest,
        "input goal reads task.goal; a run with no task cannot use it",
        "",
    ));
    put_item(&bench.writer, 1, &[("test", "t")]);
    let started = bench.start(cx).await;
    let dispatcher = started.dispatcher.unwrap();

    let refused = item(&bench);
    assert_eq!(refused.state, ItemState::Open);
    assert!(refused.claim.is_none());
    assert_eq!(refused.attempts, 0);
    let refusal = refused.refused.unwrap();
    assert!(refusal.reason.contains("task.goal"), "{}", refusal.reason);
    assert_eq!(refusal.at, NOW);
    assert_eq!(refusal.workflow.as_deref(), Some("fix"));
    assert_eq!(bench.lane(1).state, LaneState::Idle, "not halted");

    pick_now(&dispatcher, cx);
    assert_eq!(item_jobs(&bench).len(), 1, "a refused item is not taken");

    // The same verified commit again (a writer start) clears nothing.
    let watch = QueueWatch {
        project: "p".to_string(),
        writer: Arc::downgrade(&bench.writer),
        book: book.clone(),
        claims,
        wake: Rc::new(move |_project: &str, cx: &mut App| dispatcher.pick_now(cx)),
        pulls: None,
        engine: None,
        events: crate::queues::QueueEvents::default(),
        notices: Rc::new(|_: &str, _: &str, _: &mut App| {}),
        booked: Rc::new(std::cell::Cell::new(true)),
    };
    cx.update(|cx| watch.commit(FIXES, None, false, cx));
    cx.run_until_parked();
    assert!(item(&bench).refused.is_some());

    cx.update(|cx| watch.commit(FIXES, None, true, cx));
    cx.run_until_parked();
    assert_eq!(
        item_jobs(&bench).len(),
        2,
        "taken again after the new commit"
    );
    assert_eq!(claimed(&bench.writer).len(), 1);
}

// A run of the refused start's workflow that ends clears the refusal (an instance it held is
// free again), and the item is taken.
#[gpui::test]
async fn a_run_of_the_workflow_that_ends_clears_a_refused_start(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    register(cx, &book, &QueueClaims::default());
    put_item(&bench.writer, 1, &[("test", "refused")]);
    let mut refused = item(&bench);
    refused.refused = Some(ItemRefusal {
        reason: "the instances of fix are full".to_string(),
        at: NOW.to_string(),
        workflow: Some("fix".to_string()),
    });
    bench
        .writer
        .transact(|tx| {
            tx.kv(QUEUES_NAMESPACE)
                .put(&item_key("fixes", 1), toml::Value::try_from(&refused)?)
        })
        .unwrap();
    put_item(&bench.writer, 2, &[("test", "open")]);
    let _started = bench.start(cx).await;
    assert_eq!(
        claimed(&bench.writer)[0].0,
        2,
        "the refused item is skipped"
    );

    let run = job_run(&bench, 1);
    set(&bench, &run, RunStatus::Succeeded, cx);
    let now = items(&bench.writer);
    assert!(now[0].refused.is_none());
    assert_eq!(now[0].state, ItemState::Claimed, "taken once cleared");
    assert_eq!(now[1].state, ItemState::Done);
}

// The instance-limit race: the pick saw room for `fix`, but another run took the last instance
// before the start, so feature 20 refuses it. The item reopens with no attempt and `refused`
// set, and no lane takes it again until something clears it.
#[gpui::test]
async fn a_start_refused_by_the_instance_limit_reopens_the_item_refused(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    register(cx, &book, &QueueClaims::default());
    *bench.engine.refuse.borrow_mut() = Some(Refusal::new(
        RefusalKind::InstanceLimit,
        "workflow fix already runs its 1 instance in this project",
        "",
    ));
    put_item(&bench.writer, 1, &[("test", "t")]);
    let started = bench.start(cx).await;
    let dispatcher = started.dispatcher.unwrap();

    let refused = item(&bench);
    assert_eq!(refused.state, ItemState::Open);
    assert!(refused.claim.is_none());
    assert_eq!(refused.attempts, 0);
    assert!(refused.failures.is_empty());
    let refusal = refused.refused.unwrap();
    assert!(refusal.reason.contains("instance"), "{}", refusal.reason);
    assert_eq!(refusal.workflow.as_deref(), Some("fix"));
    assert_eq!(bench.lane(1).state, LaneState::Idle, "not halted");

    pick_now(&dispatcher, cx);
    assert_eq!(item_jobs(&bench).len(), 1, "a refused item is not taken");
    assert!(claimed(&bench.writer).is_empty());
}

/// A queue job of workflow `fix` on run `run`.
fn queue_job(run: &str) -> JobRecord {
    JobRecord {
        run_id: run.to_string(),
        subject: RunSubject::Other(QUEUE_WORK.to_string()),
        workflow: "fix".to_string(),
        started: NOW.to_string(),
        definition_commit: None,
        extension: Some(QUEUE_WORK.to_string()),
    }
}

// A failed run whose item is no longer claimed by it is still closed, and a failure frees no
// instance (the failed run holds it until it is closed), so a refused start stays; a success
// clears it.
#[gpui::test]
async fn a_failed_run_is_closed_even_with_no_item_and_clears_no_refused_start(
    _cx: &mut TestAppContext,
) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let pulls = QueuePulls::new(book("p", FIXES), clock());
    put_item(&bench.writer, 1, &[("test", "t")]);
    let mut refused = item(&bench);
    refused.refused = Some(ItemRefusal {
        reason: "the instances of fix are full".to_string(),
        at: NOW.to_string(),
        workflow: Some("fix".to_string()),
    });
    bench
        .writer
        .transact(|tx| {
            tx.kv(QUEUES_NAMESPACE)
                .put(&item_key("fixes", 1), toml::Value::try_from(&refused)?)
        })
        .unwrap();
    let lane = LaneId::new("build", 1);
    let change = |change: Lifecycle| {
        bench
            .writer
            .transact(|tx| {
                Ok(pulls.job_changed(
                    tx,
                    &lane,
                    &queue_job("run-gone"),
                    JobChange::Lifecycle(change),
                ))
            })
            .unwrap()
    };

    assert_eq!(
        change(Lifecycle::Ended(EndState::Failed)),
        Some(LaneAfterJob::CloseRun(
            "closed by its queue: an attempt failed".to_string()
        ))
    );
    assert!(item(&bench).refused.is_some(), "a failure frees nothing");

    assert_eq!(
        change(Lifecycle::Ended(EndState::Succeeded)),
        Some(LaneAfterJob::Idle)
    );
    assert!(item(&bench).refused.is_none());
}

// A pulling lane that leaves `Waiting` clears the refused starts of the queues its kind pulls;
// another queue's stay.
#[gpui::test]
async fn a_lane_leaving_waiting_clears_refused_starts(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let started = bench.start(cx).await;
    let dispatcher = started.dispatcher.unwrap();
    put_item(&bench.writer, 1, &[("test", "t")]);
    let mut refused = item(&bench);
    refused.refused = Some(ItemRefusal {
        reason: "no".to_string(),
        at: NOW.to_string(),
        workflow: Some("fix".to_string()),
    });
    let mut other = refused.clone();
    other.id = "docs-1".to_string();
    other.queue = "docs".to_string();
    bench
        .writer
        .transact(|tx| {
            tx.kv(QUEUES_NAMESPACE)
                .put(&item_key("fixes", 1), toml::Value::try_from(&refused)?)?;
            tx.kv(QUEUES_NAMESPACE)
                .put(&item_key("docs", 1), toml::Value::try_from(&other)?)
        })
        .unwrap();
    let docs_refused = || {
        bench
            .writer
            .read(|read| crate::queues::read_all_items(&read.kv(QUEUES_NAMESPACE)))
            .unwrap()
            .iter()
            .any(|item| item.queue == "docs" && item.refused.is_some())
    };
    let watch = QueueWatch {
        project: "p".to_string(),
        writer: Arc::downgrade(&bench.writer),
        book,
        claims: QueueClaims::default(),
        wake: Rc::new(move |_project: &str, cx: &mut App| dispatcher.pick_now(cx)),
        pulls: None,
        engine: None,
        events: crate::queues::QueueEvents::default(),
        notices: Rc::new(|_: &str, _: &str, _: &mut App| {}),
        booked: Rc::new(std::cell::Cell::new(true)),
    };
    cx.update(|cx| watch_queues(watch, cx));
    let set_lane = |state: LaneState| {
        let mut lane = bench.lane(1);
        lane.state = state;
        bench.writer.transact(|tx| put_lane(tx, &lane)).unwrap();
    };

    let fixes_refused = || {
        items(&bench.writer)
            .iter()
            .any(|item| item.queue == "fixes" && item.refused.is_some())
    };

    assert!(docs_refused());
    set_lane(LaneState::Waiting);
    cx.run_until_parked();
    assert!(fixes_refused(), "entering Waiting clears nothing");
    set_lane(LaneState::Idle);
    cx.run_until_parked();
    assert!(!fixes_refused());
    assert!(docs_refused(), "a queue no lane of the kind pulls keeps it");
}

// A push wakes the idle lanes of its project: the item is taken with no pass asked for by hand.
#[gpui::test]
async fn a_push_wakes_the_idle_lanes(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let claims = QueueClaims::default();
    register(cx, &book, &claims);
    let started = bench.start(cx).await;
    let dispatcher = started.dispatcher.unwrap();
    let watch = QueueWatch {
        project: "p".to_string(),
        writer: Arc::downgrade(&bench.writer),
        book: book.clone(),
        claims,
        wake: Rc::new(move |_project: &str, cx: &mut App| dispatcher.pick_now(cx)),
        pulls: None,
        engine: None,
        events: crate::queues::QueueEvents::default(),
        notices: Rc::new(|_: &str, _: &str, _: &mut App| {}),
        booked: Rc::new(std::cell::Cell::new(true)),
    };
    cx.update(|cx| watch_queues(watch, cx));
    assert_eq!(bench.lane(1).state, LaneState::Idle);

    queues("p", &bench.writer, &book)
        .push(
            "fixes",
            fields(&[("test", "t")]),
            None,
            crate::queue_links::Links::default(),
            "kim",
        )
        .unwrap();
    cx.run_until_parked();

    assert_eq!(claimed(&bench.writer).len(), 1);
    assert_eq!(item_jobs(&bench).len(), 1);
}

/// One build lane pulling `fixes` with `extra` in its entry; `binding` is added to the kind.
fn tree_table(extra: &str, binding: &str) -> String {
    format!(
        "schema = 1\n[[kind]]\nname = \"build\"\ncount = 1\npulls = [{{ queue = \"fixes\", priority = \"before_picker\", workflow = \"fix\"{extra} }}]\n{binding}"
    )
}

/// The tree of the only item job started.
async fn item_tree(
    table: &str,
    task: Option<&str>,
    repositories: &[(&str, &str)],
    cx: &mut TestAppContext,
) -> (RunTree, StartSubject) {
    let bench = LaneBench::new("p", table, &["a"]);
    for (name, path) in repositories {
        bench
            .host
            .repositories
            .borrow_mut()
            .insert(name.to_string(), PathBuf::from(path));
    }
    let book = book("p", FIXES);
    register(cx, &book, &QueueClaims::default());
    let mut pairs = vec![("test", "t")];
    if let Some(task) = task {
        pairs.push(("task", task));
    }
    put_item(&bench.writer, 1, &pairs);
    let _started = bench.start(cx).await;
    let jobs = item_jobs(&bench);
    assert_eq!(jobs.len(), 1, "{table}");
    (jobs[0].tree.clone(), jobs[0].subject.clone())
}

// An item with no task runs on a run branch from the entry's `base` of its `repo`, merged into
// its `merge_into` at success; with neither, from the repository's base branch, merging nothing;
// a kind with no `trees` runs the same `Fresh` tree of the entry's repo. An item with a task runs
// where the lane's jobs on its task run.
#[gpui::test]
async fn an_item_jobs_tree_follows_its_entry(cx: &mut TestAppContext) {
    let (tree, subject) = item_tree(
        &tree_table(
            ", repo = \"app\", base = \"release\", merge_into = \"queue/fixes\"",
            "",
        ),
        None,
        &[("app", "/repos/app"), ("lib", "/repos/lib")],
        cx,
    )
    .await;
    assert!(matches!(subject, StartSubject::Project { .. }));
    assert_eq!(
        tree,
        RunTree::Fresh {
            repo: Some(PathBuf::from("/repos/app")),
            base: Some("release".to_string()),
            merge_into: Some("queue/fixes".to_string()),
        }
    );

    // No base and no merge_into: the base branch, nothing merged; the project's only
    // repository when the entry names none.
    let (tree, _) = item_tree(&tree_table("", ""), None, &[("app", "/repos/app")], cx).await;
    assert_eq!(
        tree,
        RunTree::Fresh {
            repo: Some(PathBuf::from("/repos/app")),
            base: None,
            merge_into: None,
        }
    );

    // A kind whose binding names trees: still a fresh tree of the entry's repo.
    let (tree, _) = item_tree(
        &tree_table(
            ", repo = \"app\", merge_into = \"queue/fixes\"",
            "[kind.binding]\ntrees = [{ repo = \"app\" }]\n",
        ),
        None,
        &[("app", "/repos/app")],
        cx,
    )
    .await;
    assert_eq!(
        tree,
        RunTree::Fresh {
            repo: Some(PathBuf::from("/repos/app")),
            base: None,
            merge_into: Some("queue/fixes".to_string()),
        }
    );

    // An item with a task: the task's own tree.
    let (tree, subject) = item_tree(
        &tree_table(", repo = \"app\", merge_into = \"queue/fixes\"", ""),
        Some("a"),
        &[("app", "/repos/app")],
        cx,
    )
    .await;
    assert!(matches!(subject, StartSubject::Task { .. }));
    assert_eq!(tree, RunTree::default());
}

// An entry naming a repository the project does not have refuses the start: the item reopens
// with `refused` set and the lane stays idle.
#[gpui::test]
async fn an_item_job_on_a_missing_repository_is_refused(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &tree_table(", repo = \"gone\"", ""), &[]);
    let book = book("p", FIXES);
    register(cx, &book, &QueueClaims::default());
    put_item(&bench.writer, 1, &[("test", "t")]);
    let _started = bench.start(cx).await;

    let item = item(&bench);
    assert_eq!(item.state, ItemState::Open);
    assert!(item.refused.unwrap().reason.contains("gone"));
    assert_eq!(bench.lane(1).state, LaneState::Idle);
}

// An entry naming no repository in a project with several is refused with the reason, rather
// than falling back to a lane setup feature 20 would refuse.
#[gpui::test]
async fn an_item_job_naming_no_repository_of_several_is_refused(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &tree_table("", ""), &[]);
    for name in ["app", "lib"] {
        bench
            .host
            .repositories
            .borrow_mut()
            .insert(name.to_string(), PathBuf::from(format!("/repos/{name}")));
    }
    let book = book("p", FIXES);
    register(cx, &book, &QueueClaims::default());
    put_item(&bench.writer, 1, &[("test", "t")]);
    let _started = bench.start(cx).await;

    let item = item(&bench);
    assert_eq!(item.state, ItemState::Open);
    let reason = item.refused.unwrap().reason;
    assert!(reason.contains("names no repository"), "{reason}");
    assert!(item_jobs(&bench).is_empty());
    assert_eq!(bench.lane(1).state, LaneState::Idle);
}

// Several projects: each job end settles its own project's item, with its own queue's
// `max_attempts`.
#[gpui::test]
async fn each_project_settles_its_own_items(cx: &mut TestAppContext) {
    let first = LaneBench::new("p1", &pulls_table(1, "before_picker", ""), &[]);
    let second = LaneBench::new("p2", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p1", &format!("{FIXES}max_attempts = 1\n"));
    book.set_text("p2", FIXES);
    register(cx, &book, &QueueClaims::default());
    put_item(&first.writer, 1, &[("test", "t")]);
    put_item(&second.writer, 1, &[("test", "t")]);
    let _first = first.start(cx).await;
    let _second = second.start(cx).await;

    let run = job_run(&first, 1);
    fail(&first, &run, "boom", cx);
    assert_eq!(
        item(&first).state,
        ItemState::Exhausted,
        "p1 allows one attempt"
    );
    assert_eq!(item(&second).state, ItemState::Claimed);
    assert_eq!(item(&second).attempts, 0);

    let run = job_run(&second, 1);
    fail(&second, &run, "boom", cx);
    let reopened = item(&second);
    assert_eq!(reopened.attempts, 1);
    assert_eq!(reopened.state, ItemState::Claimed, "p2 allows three");
    assert_eq!(item(&first).attempts, 1);
}

// The dry run names each lane's queue job and the items that wait in each queue.
#[gpui::test]
async fn the_dry_run_names_queue_jobs_and_waiting_items(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let claims = QueueClaims::default();
    let pulls = register(cx, &book, &claims);
    put_item(&bench.writer, 1, &[("test", "t")]);
    put_item(&bench.writer, 2, &[("test", "u")]);
    let _started = bench.start(cx).await;
    bench
        .writer
        .read(|read| claims.refresh("p", read, &book))
        .unwrap();

    assert_eq!(
        pulls.explain("p", &bench.state(), &lane_table(1, "before_picker")),
        [
            "build-1 runs queue fixes item 1 claimed by lane build-1",
            "queue fixes: 1 open, 0 refused until a change, 0 exhausted",
        ]
    );
    assert_eq!(clear_refused(&bench.writer, None).unwrap(), 0);
}

// The dry run of one project names only its own queues' items, never another project's.
#[gpui::test]
async fn the_dry_run_of_a_project_names_only_its_own_queues(cx: &mut TestAppContext) {
    let first = LaneBench::new("p1", &pulls_table(1, "before_picker", ""), &[]);
    let second = LaneBench::new("p2", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p1", FIXES);
    book.set_text("p2", FIXES);
    let claims = QueueClaims::default();
    let pulls = register(cx, &book, &claims);
    put_item(&first.writer, 1, &[("test", "t")]);
    put_item(&second.writer, 1, &[("test", "t")]);
    put_item(&second.writer, 2, &[("test", "u")]);
    put_item(&second.writer, 3, &[("test", "v")]);
    let _first = first.start(cx).await;
    let _second = second.start(cx).await;
    for (project, bench) in [("p1", &first), ("p2", &second)] {
        bench
            .writer
            .read(|read| claims.refresh(project, read, &book))
            .unwrap();
    }

    assert_eq!(
        pulls.explain("p1", &first.state(), &lane_table(1, "before_picker")),
        ["build-1 runs queue fixes item 1 claimed by lane build-1"]
    );
    assert_eq!(
        pulls.explain("p2", &second.state(), &lane_table(1, "before_picker")),
        [
            "build-1 runs queue fixes item 1 claimed by lane build-1",
            "queue fixes: 2 open, 0 refused until a change, 0 exhausted",
        ]
    );
}

// Links (`queues.links` on): pulls follow the items' `before` and `after` links.

/// An earlier push stamp than [`NOW`].
pub(crate) const EARLIER: &str = "2026-03-01T09:00:00Z";

/// `fixes` and `docs`, which has only a text field `test`.
pub(crate) fn two_queues() -> String {
    format!("{FIXES}[[queue]]\nname = \"docs\"\nitem = {{ test = {{ type = \"text\" }} }}\n")
}

/// `count` build lanes pulling the queues `pulled` in that order, before the picker.
pub(crate) fn queues_table(count: u32, pulled: &[&str]) -> String {
    let entries = pulled
        .iter()
        .map(|queue| {
            format!("{{ queue = \"{queue}\", priority = \"before_picker\", workflow = \"fix\" }}")
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("schema = 1\n[[kind]]\nname = \"build\"\ncount = {count}\npulls = [{entries}]\n")
}

/// Registers the queue pulls of `book` with `queues.links` set to `links`.
pub(crate) fn register_links(
    cx: &mut TestAppContext,
    book: &QueueBook,
    links: bool,
) -> Arc<QueuePulls> {
    let pulls = register(cx, book, &QueueClaims::default());
    pulls.set_links(links);
    pulls
}

pub(crate) fn task_link(task: &str) -> Link {
    Link {
        kind: LinkKind::Task,
        id: task.to_string(),
        name: task.to_string(),
        started: false,
        stopped: false,
        added: Stamp {
            by: "kim".to_string(),
            at: NOW.to_string(),
        },
    }
}

/// Writes item `seq` of `queue`, pushed at `at`, changed by `change`, straight into the store.
pub(crate) fn put_linked(
    bench: &LaneBench,
    queue: &str,
    seq: u64,
    at: &str,
    change: impl FnOnce(&mut Item),
) {
    let mut item = Item {
        scope: None,
        id: format!("{queue}-{seq}"),
        queue: queue.to_string(),
        seq,
        fields: fields(&[("test", "t")]),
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
    bench
        .writer
        .transact(|tx| {
            tx.kv(QUEUES_NAMESPACE)
                .put(&item_key(queue, seq), toml::Value::try_from(&item)?)
        })
        .unwrap();
}

fn item_of(bench: &LaneBench, queue: &str, seq: u64) -> Item {
    bench
        .writer
        .read(|read| read_items(&read.kv(QUEUES_NAMESPACE), queue))
        .unwrap()
        .into_iter()
        .find(|item| item.seq == seq)
        .unwrap_or_else(|| panic!("no item {seq} of {queue}"))
}

fn claimed_seqs(bench: &LaneBench) -> Vec<u64> {
    claimed(&bench.writer).iter().map(|claim| claim.0).collect()
}

fn sorted_job_tasks(bench: &LaneBench) -> Vec<String> {
    let mut tasks = bench.engine.job_tasks();
    tasks.sort();
    tasks
}

// A free lane takes a fix that may run before it asks the picker, ahead of a ready task.
#[gpui::test]
async fn a_free_fix_goes_to_the_first_free_lane_before_a_ready_task(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &["a"]);
    let book = book("p", FIXES);
    register_links(cx, &book, true);
    put_linked(&bench, "fixes", 1, NOW, |_| {});
    let _started = bench.start(cx).await;

    assert_eq!(bench.engine.job_tasks(), [""], "the fix, not task a");
    assert_eq!(claimed(&bench.writer)[0].1, "build-1");
}

/// A lane pulling `fixes` with links `links` and fixes 1 (older) and 2 in it, planned for `pick`;
/// the bench once its lane picked.
async fn planned_fixes(
    cx: &mut TestAppContext,
    links: bool,
    pick: Option<&str>,
    others: impl FnOnce(&LaneBench),
) -> LaneBench {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let pulls = register_links(cx, &book, links);
    put_linked(&bench, "fixes", 1, EARLIER, |_| {});
    put_linked(&bench, "fixes", 2, NOW, |_| {});
    others(&bench);
    pulls.set_pick(pick);
    let _started = bench.start(cx).await;
    bench
}

/// Half an hour before `NOW`: inside the grace an unplaced item waits behind placed ones.
const HALF_HOUR_BEFORE: &str = "2026-03-01T09:30:00Z";

/// A lane pulling `fixes` with links on and `queues.fix_scope` set to `scope`; `fill` writes the
/// items, `pick` is the planned fix. The bench once its lane picked.
async fn scoped_fixes(
    cx: &mut TestAppContext,
    scope: bool,
    pick: Option<&str>,
    fill: impl FnOnce(&LaneBench),
) -> LaneBench {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let pulls = register_links(cx, &book, true);
    pulls.set_fix_scope(scope);
    fill(&bench);
    pulls.set_pick(pick);
    let _started = bench.start(cx).await;
    bench
}

fn placed_in(item: &mut Item) {
    item.areas = vec!["editor".to_string()];
}

// With the setting on, a placed item pushed after an unplaced one still inside the grace goes first.
#[gpui::test]
async fn with_fix_scope_on_a_placed_fix_goes_before_a_younger_unplaced_one(
    cx: &mut TestAppContext,
) {
    let bench = scoped_fixes(cx, true, None, |bench| {
        put_linked(bench, "fixes", 1, HALF_HOUR_BEFORE, |_| {});
        put_linked(bench, "fixes", 2, NOW, placed_in);
    })
    .await;
    assert_eq!(claimed_seqs(&bench), [2]);
    assert_eq!(item_of(&bench, "fixes", 1).state, ItemState::Open);
}

// A placed item goes first by its paths too.
#[gpui::test]
async fn with_fix_scope_on_an_item_with_paths_is_placed(cx: &mut TestAppContext) {
    let bench = scoped_fixes(cx, true, None, |bench| {
        put_linked(bench, "fixes", 1, HALF_HOUR_BEFORE, |_| {});
        put_linked(bench, "fixes", 2, NOW, |item| {
            item.paths = vec!["src/**".to_string()]
        });
    })
    .await;
    assert_eq!(claimed_seqs(&bench), [2]);
}

// With the setting off the oldest goes first, placed or not, as it always did.
#[gpui::test]
async fn with_fix_scope_off_the_older_unplaced_fix_goes_first(cx: &mut TestAppContext) {
    let bench = scoped_fixes(cx, false, None, |bench| {
        put_linked(bench, "fixes", 1, HALF_HOUR_BEFORE, |_| {});
        put_linked(bench, "fixes", 2, NOW, placed_in);
    })
    .await;
    assert_eq!(claimed_seqs(&bench), [1]);
}

// An unplaced item pushed a grace ago ranks by its age alone.
#[gpui::test]
async fn an_unplaced_fix_past_the_grace_goes_by_age(cx: &mut TestAppContext) {
    let bench = scoped_fixes(cx, true, None, |bench| {
        put_linked(bench, "fixes", 1, EARLIER, |_| {});
        put_linked(bench, "fixes", 2, HALF_HOUR_BEFORE, placed_in);
    })
    .await;
    assert_eq!(claimed_seqs(&bench), [1]);
}

// With no placed item the order is the oldest first.
#[gpui::test]
async fn with_no_placed_fix_the_oldest_goes_first_under_fix_scope(cx: &mut TestAppContext) {
    let bench = scoped_fixes(cx, true, None, |bench| {
        put_linked(bench, "fixes", 1, HALF_HOUR_BEFORE, |_| {});
        put_linked(bench, "fixes", 2, NOW, |_| {});
    })
    .await;
    assert_eq!(claimed_seqs(&bench), [1]);
}

// The planned fix still goes first, placed or not.
#[gpui::test]
async fn the_planned_fix_goes_before_a_placed_one_under_fix_scope(cx: &mut TestAppContext) {
    let bench = scoped_fixes(cx, true, Some("fixes-1"), |bench| {
        put_linked(bench, "fixes", 1, HALF_HOUR_BEFORE, |_| {});
        put_linked(bench, "fixes", 2, NOW, placed_in);
    })
    .await;
    assert_eq!(claimed_seqs(&bench), [1]);
}

// No items: nothing is taken.
#[gpui::test]
async fn with_no_fixes_nothing_is_taken_under_fix_scope(cx: &mut TestAppContext) {
    let bench = scoped_fixes(cx, true, None, |_| {}).await;
    assert!(claimed_seqs(&bench).is_empty());
}

// The fix a hosted job was planned for is taken ahead of an older fix of its queue.
#[gpui::test]
async fn the_planned_fix_is_taken_ahead_of_an_older_fix_of_its_queue(cx: &mut TestAppContext) {
    let bench = planned_fixes(cx, true, Some("fixes-2"), |_| {}).await;
    assert_eq!(claimed_seqs(&bench), [2]);
}

// The plan may name the fix as the fix list shows it, `queue#number`.
#[gpui::test]
async fn the_planned_fix_may_be_named_by_queue_and_number(cx: &mut TestAppContext) {
    let bench = planned_fixes(cx, true, Some("fixes#2"), |_| {}).await;
    assert_eq!(claimed_seqs(&bench), [2]);
}

// With no plan, the oldest fix goes first as it always did.
#[gpui::test]
async fn with_no_planned_fix_the_oldest_fix_goes_first(cx: &mut TestAppContext) {
    let bench = planned_fixes(cx, true, None, |_| {}).await;
    assert_eq!(claimed_seqs(&bench), [1]);
}

// A plan for a fix another lane took leaves the job to the pick it would have made.
#[gpui::test]
async fn a_planned_fix_another_lane_took_leaves_the_oldest_fix_first(cx: &mut TestAppContext) {
    let bench = planned_fixes(cx, true, Some("fixes-3"), |bench| {
        put_linked(bench, "fixes", 3, NOW, |item| {
            item.state = ItemState::Claimed;
            item.claim = Some(bongos_pools_model::Claim {
                by: bongos_pools_model::ClaimBy::Lane("build-2".to_string()),
                run: "far".to_string(),
                since: NOW.to_string(),
            });
        });
    })
    .await;
    assert_eq!(item_of(&bench, "fixes", 1).state, ItemState::Claimed);
    assert_eq!(item_of(&bench, "fixes", 2).state, ItemState::Open);
}

// A plan for a fix that is in no queue is the same.
#[gpui::test]
async fn a_planned_fix_in_no_queue_leaves_the_oldest_fix_first(cx: &mut TestAppContext) {
    let bench = planned_fixes(cx, true, Some("fixes-9"), |_| {}).await;
    assert_eq!(claimed_seqs(&bench), [1]);
}

// With links off the pulls are as they were: the plan does not change what a lane takes.
#[gpui::test]
async fn with_links_off_the_planned_fix_changes_nothing(cx: &mut TestAppContext) {
    let bench = planned_fixes(cx, false, Some("fixes-2"), |_| {}).await;
    assert_eq!(claimed_seqs(&bench), [1]);
}

// Each free lane is its own transaction that sees the previous lane's claim: three pickable fixes
// and three free lanes give each lane one fix.
#[gpui::test]
async fn three_pickable_fixes_and_three_free_lanes_give_one_each(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(3, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    register_links(cx, &book, true);
    for seq in 1..=3 {
        put_linked(&bench, "fixes", seq, NOW, |_| {});
    }
    let _started = bench.start(cx).await;

    let claims = claimed(&bench.writer);
    assert_eq!(
        claims.iter().map(|claim| claim.0).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    let lanes: std::collections::BTreeSet<&String> = claims.iter().map(|claim| &claim.1).collect();
    assert_eq!(lanes.len(), 3, "one fix per lane: {claims:?}");
    assert_eq!(item_jobs(&bench).len(), 3);
}

// A fix after an unfinished task is skipped and a later free fix is taken first; once the task
// is done the skipped fix is taken.
#[gpui::test]
async fn a_fix_after_an_unfinished_task_is_skipped_for_a_later_free_fix(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(2, "before_picker", ""), &["a"]);
    let book = book("p", FIXES);
    register_links(cx, &book, true);
    put_linked(&bench, "fixes", 1, EARLIER, |item| {
        item.after = vec![task_link("a")]
    });
    put_linked(&bench, "fixes", 2, NOW, |_| {});
    let _started = bench.start(cx).await;

    assert_eq!(claimed_seqs(&bench), [2], "the waiting fix is skipped");
    assert_eq!(sorted_job_tasks(&bench), ["", "a"]);
    assert_eq!(item_of(&bench, "fixes", 1).state, ItemState::Open);

    bench.finish("a", cx);
    assert_eq!(claimed_seqs(&bench), [1, 2], "taken once a is done");
}

// With two pulled queues the oldest fix by push stamp is taken, whatever the `pulls` order.
#[gpui::test]
async fn with_two_pulled_queues_the_older_fix_is_taken_whatever_the_pulls_order(
    cx: &mut TestAppContext,
) {
    let book = book("p", &two_queues());
    register_links(cx, &book, true);
    for (pulled, older) in [(["docs", "fixes"], "fixes"), (["fixes", "docs"], "docs")] {
        let bench = LaneBench::new("p", &queues_table(1, &pulled), &[]);
        let newer = if older == "fixes" { "docs" } else { "fixes" };
        put_linked(&bench, newer, 1, NOW, |_| {});
        put_linked(&bench, older, 1, EARLIER, |_| {});
        let _started = bench.start(cx).await;

        assert_eq!(
            item_of(&bench, older, 1).state,
            ItemState::Claimed,
            "pulls {pulled:?}"
        );
        assert_eq!(item_of(&bench, newer, 1).state, ItemState::Open);
    }
}

// A task a fix comes before is not started while the fix is open or claimed (also while its run
// is halted), and starts once the fix is `Done`.
#[gpui::test]
async fn a_task_a_fix_comes_before_waits_until_the_fix_is_done(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(2, "before_picker", ""), &["a"]);
    let book = book("p", FIXES);
    register_links(cx, &book, true);
    put_linked(&bench, "fixes", 1, NOW, |item| {
        item.before = vec![task_link("a")]
    });
    let started = bench.start(cx).await;
    let dispatcher = started.dispatcher.unwrap();
    assert_eq!(bench.engine.job_tasks(), [""], "a is held by the fix");
    assert!(bench.lane(2).job.is_none());

    let run = job_run(&bench, 1);
    set(&bench, &run, RunStatus::Halted, cx);
    pick_now(&dispatcher, cx);
    assert_eq!(
        bench.engine.job_tasks(),
        [""],
        "a claimed fix keeps holding"
    );

    set(&bench, &run, RunStatus::Succeeded, cx);
    pick_now(&dispatcher, cx);
    assert_eq!(item_of(&bench, "fixes", 1).state, ItemState::Done);
    assert_eq!(bench.engine.job_tasks(), ["", "a"]);
}

// A claimed or exhausted fix keeps holding the tasks it comes before until it is done or closed.
#[gpui::test]
async fn a_live_fix_holds_its_before_tasks_until_done_or_closed(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &["a"]);
    let book = book("p", FIXES);
    let pulls = register_links(cx, &book, true);
    let graph = bench.host.graph.borrow().clone();
    let holds = |state: ItemState| {
        put_linked(&bench, "fixes", 1, NOW, |item| {
            item.state = state;
            item.before = vec![task_link("a")];
        });
        bench
            .writer
            .read(|read| Ok(pulls.holds(read, "p", &graph)))
            .unwrap()
    };
    let held = |exhausted: bool| {
        Holds::Ready(
            [(
                TaskId::new("a"),
                WaitReason::Fix {
                    fix: "fixes#1".to_string(),
                    exhausted,
                    note: None,
                },
            )]
            .into(),
        )
    };

    assert_eq!(holds(ItemState::Open), held(false));
    assert_eq!(holds(ItemState::Claimed), held(false));
    assert_eq!(holds(ItemState::Exhausted), held(true));
    assert_eq!(holds(ItemState::Done), Holds::default());
    assert_eq!(holds(ItemState::Closed), Holds::default());

    pulls.set_links(false);
    assert_eq!(holds(ItemState::Claimed), Holds::default(), "links off");
}

// An `after_picker` entry is pulled before the picker, ahead of a ready task.
#[gpui::test]
async fn an_after_picker_entry_is_pulled_before_the_picker(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "after_picker", ""), &["a"]);
    let book = book("p", FIXES);
    register_links(cx, &book, true);
    put_linked(&bench, "fixes", 1, NOW, |_| {});
    let _started = bench.start(cx).await;

    assert_eq!(bench.engine.job_tasks(), [""]);
    assert_eq!(claimed_seqs(&bench), [1]);
}

// With the setting off a linked item is pulled as before links: its `after` task is not waited
// for, its `before` task is not held, and an `after_picker` entry waits for the picker.
#[gpui::test]
async fn with_links_off_a_linked_item_is_pulled_as_before(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(3, "before_picker", ""), &["a", "b"]);
    let book = book("p", FIXES);
    register_links(cx, &book, false);
    put_linked(&bench, "fixes", 1, NOW, |item| {
        item.after = vec![task_link("a")];
        item.before = vec![task_link("b")];
    });
    let _started = bench.start(cx).await;
    assert_eq!(claimed_seqs(&bench), [1]);
    assert_eq!(sorted_job_tasks(&bench), ["", "a", "b"]);

    let after = LaneBench::new("p", &pulls_table(1, "after_picker", ""), &["a"]);
    put_linked(&after, "fixes", 1, NOW, |_| {});
    let _started = after.start(cx).await;
    assert_eq!(after.engine.job_tasks(), ["a"], "the picker first");
    assert!(claimed(&after.writer).is_empty());
}

// A read of the items for the links that fails takes nothing and holds nothing: the picker
// decides.
#[gpui::test]
async fn a_failed_read_of_the_items_takes_and_holds_nothing(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(2, "before_picker", ""), &["a"]);
    let book = book("p", FIXES);
    let pulls = register_links(cx, &book, true);
    pulls
        .fail_link_reads
        .store(true, std::sync::atomic::Ordering::SeqCst);
    put_linked(&bench, "fixes", 1, NOW, |item| {
        item.before = vec![task_link("a")]
    });
    let _started = bench.start(cx).await;

    assert!(claimed(&bench.writer).is_empty());
    assert_eq!(bench.engine.job_tasks(), ["a"], "a is not held");
    let graph = bench.host.graph.borrow().clone();
    assert_eq!(
        bench
            .writer
            .read(|read| Ok(pulls.holds(read, "p", &graph)))
            .unwrap(),
        Holds::default()
    );
}

// With links on and no linked item the pulls are as before: unlinked items in push order, no
// item or no queue leaves the lane to the picker.
#[gpui::test]
async fn with_links_on_and_no_links_the_picks_are_as_before(cx: &mut TestAppContext) {
    let book = book("p", FIXES);
    register_links(cx, &book, true);

    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &["a"]);
    put_linked(&bench, "fixes", 1, NOW, |_| {});
    put_linked(&bench, "fixes", 2, NOW, |_| {});
    let _started = bench.start(cx).await;
    assert_eq!(claimed_seqs(&bench), [1], "push order");

    let empty = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &["a"]);
    let _started = empty.start(cx).await;
    assert_eq!(empty.engine.job_tasks(), ["a"], "no item");

    // A project whose verified commit declares no queue: its book is set, and empty.
    book.set_text("q", "");
    let undeclared = LaneBench::new("q", &pulls_table(1, "before_picker", ""), &["a"]);
    put_linked(&undeclared, "fixes", 1, NOW, |_| {});
    let _started = undeclared.start(cx).await;
    assert_eq!(undeclared.engine.job_tasks(), ["a"], "no queue declared");
    assert!(claimed(&undeclared.writer).is_empty());
}

// A fix whose own task another live fix comes before is not free: it is not taken while that fix
// holds the task, and the picker gives the lane other work.
#[gpui::test]
async fn a_fix_whose_task_another_live_fix_comes_before_is_not_taken(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(2, "before_picker", ""), &["a", "z"]);
    let book = book("p", FIXES);
    register_links(cx, &book, true);
    // Fix 1 waits for z and comes before a; fix 2 works on a.
    put_linked(&bench, "fixes", 1, EARLIER, |item| {
        item.after = vec![task_link("z")];
        item.before = vec![task_link("a")];
    });
    put_linked(&bench, "fixes", 2, NOW, |item| {
        item.fields.insert("task".to_string(), "a".to_string());
    });
    let _started = bench.start(cx).await;

    assert!(claimed(&bench.writer).is_empty(), "fix 2's task is held");
    assert_eq!(item_of(&bench, "fixes", 2).state, ItemState::Open);
    assert_eq!(bench.engine.job_tasks(), ["z"]);
}
