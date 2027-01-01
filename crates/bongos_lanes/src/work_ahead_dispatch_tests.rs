//! The local work-ahead record: written in the lane transaction that reserves a leaf's job ahead of
//! its parent, cleared of its lane and run when that job ends, its start is refused or recovery
//! finds it dead, and read by every lane's pick. Over the fake host and engine of the dispatcher
//! tests, on the test clock.

use std::collections::BTreeMap;

use bongos_lanes_model::{
    Author, JobRecord, LaneId, LaneRecord, LaneState, OwnerRecord, OwnerState, PickGraph, PickTask,
    RunSubject, TaskId, TaskState, WaitReason, WorkAheadRecord, WorkAheadState,
};
use bongos_workflow::lifecycle::RefusalKind;
use bongos_workflow::{Refusal, RunStatus};
use gpui::{BorrowAppContext as _, TestAppContext};

use super::{Harness, after, builds, finish, harness, leaf, start, start_request};
use crate::dispatcher::{DispatcherRecord, put_dispatcher};
use crate::recovery::recover;
use crate::settings::LanesOnInterruption;
use crate::store::{put_lane, put_owner, put_work_ahead, read_work_ahead};
use crate::test_support::SINCE;

/// `count` build lanes with pipelining on in the table.
fn pipelined(count: u32) -> String {
    format!("{}\n[pipeline]\nenabled = true\n", builds(count))
}

/// Registers the lanes settings with `lanes.pipelining` on.
fn use_pipelining(cx: &mut TestAppContext) {
    cx.update(|cx| {
        use settings::Settings as _;
        let store = settings::SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        crate::LanesSettings::register(cx);
        cx.update_global::<settings::SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.lanes.get_or_insert_default().pipelining = Some(true);
            });
        });
    });
}

fn id(text: &str) -> TaskId {
    TaskId::new(text)
}

fn build(index: u32) -> LaneId {
    LaneId::new("build", index)
}

/// A leaf in review with a branch and no open todo.
fn in_review(name: &str) -> PickTask {
    let mut task = PickTask::leaf(name);
    task.state = TaskState::Review;
    task.branch = true;
    task
}

/// `T` holding `children`, with the other top-level tasks `others`.
fn under_t(children: &[&str], tasks: Vec<PickTask>, others: &[&str]) -> PickGraph {
    let mut top = vec![id("T")];
    top.extend(others.iter().map(|other| id(other)));
    let mut all = vec![PickTask::group("T", children)];
    all.extend(tasks);
    PickGraph::new(top, all)
}

fn records(harness: &Harness) -> BTreeMap<TaskId, WorkAheadRecord> {
    harness.writer.read(read_work_ahead).unwrap()
}

fn record(child: &str, parent: &str, held: Option<(u32, &str)>) -> WorkAheadRecord {
    WorkAheadRecord {
        child: id(child),
        parent: id(parent),
        edge: "after".to_string(),
        state: WorkAheadState::Active,
        lane: held.map(|(index, _)| build(index)),
        run_id: held.map(|(_, run)| run.to_string()),
        pending_merge: None,
        merged_tip: None,
        changed: Vec::new(),
        engine: None,
        accepted: None,
    }
}

fn job(run: &str, task: &str) -> JobRecord {
    JobRecord {
        run_id: run.to_string(),
        subject: RunSubject::Task(id(task)),
        workflow: "w".to_string(),
        started: SINCE.to_string(),
        definition_commit: Some("c1".to_string()),
        extension: None,
    }
}

fn running(index: u32, run: &str, task: &str) -> LaneRecord {
    let mut lane = LaneRecord::new(&build(index), LaneState::Running);
    lane.job = Some(job(run, task));
    lane
}

fn dead_dispatcher() -> DispatcherRecord {
    DispatcherRecord {
        run_id: "0190olddispatcher".to_string(),
        host: "host-killed".to_string(),
        started: SINCE.to_string(),
        by: Author::System,
        bound: None,
        unattended: None,
        definition_commit: Some("c1".to_string()),
        table_commit: Some("c1".to_string()),
        table_wait: None,
        stopped_by: None,
        ended: None,
    }
}

// a is in review and both b1 and b2 wait on it: the two lanes of one pass take one child each,
// each with its record written with its job, and no owner record changes. A job's end clears the
// record's lane and run; the record stays.
#[gpui::test]
async fn two_lanes_freeing_in_one_pass_take_different_children(cx: &mut TestAppContext) {
    use_pipelining(cx);
    let graph = under_t(
        &["a", "b1", "b2"],
        vec![
            in_review("a"),
            after(leaf("b1"), "a"),
            after(leaf("b2"), "a"),
        ],
        &[],
    );
    let harness = harness(&pipelined(2), graph, &[]);

    let _started = start(&harness, start_request(), cx).await;

    assert_eq!(harness.engine.job_tasks(), ["b1", "b2"]);
    let (b1, b2) = (harness.run_of("b1"), harness.run_of("b2"));
    assert_eq!(harness.lane("build", 1).job.unwrap().run_id, b1);
    assert_eq!(
        records(&harness),
        BTreeMap::from([
            (id("b1"), record("b1", "a", Some((1, &b1)))),
            (id("b2"), record("b2", "a", Some((2, &b2)))),
        ])
    );
    assert!(harness.state().owners.is_empty(), "no owner record changes");

    harness.update_graph(|tasks| {
        for task in tasks.iter_mut().filter(|task| task.id == id("b1")) {
            task.state = TaskState::Review;
            task.branch = true;
            task.open_todo = None;
        }
    });
    harness.set_run("b1", RunStatus::Succeeded, cx);

    let after_end = records(&harness);
    assert_eq!(after_end[&id("b1")], record("b1", "a", None));
    assert_eq!(after_end[&id("b2")], record("b2", "a", Some((2, &b2))));
    assert!(harness.state().owners.is_empty());
    assert_eq!(harness.engine.job_tasks(), ["b1", "b2"]);
}

// T is owned by build-1, and build-2 works c (whose parent a is done) from its record: the owner
// lane does not start c while build-2 holds the record. Once build-2's job ends the record is
// free, and the owner lane takes c.
#[gpui::test]
async fn the_owner_lane_does_not_start_a_child_another_lane_holds(cx: &mut TestAppContext) {
    use_pipelining(cx);
    let mut tasks = vec![leaf("a"), after(leaf("c"), "a")];
    finish(&mut tasks, "a");
    let harness = harness(&pipelined(2), under_t(&["a", "c"], tasks, &[]), &[]);
    let run = "0190workahead";
    harness
        .writer
        .transact(|tx| {
            put_owner(
                tx,
                &id("T"),
                &OwnerRecord {
                    lane: Some(build(1)),
                    state: OwnerState::Active,
                    since: SINCE.to_string(),
                    by: Author::Lane(build(1)),
                    reason: None,
                    prepared_commit: None,
                    refreshed: false,
                },
            )?;
            put_lane(tx, &LaneRecord::new(&build(1), LaneState::Idle))?;
            put_lane(tx, &running(2, run, "c"))?;
            put_work_ahead(tx, &record("c", "a", Some((2, run))))
        })
        .unwrap();
    harness.engine.know(run, "w", RunStatus::Running);

    let _started = start(&harness, start_request(), cx).await;

    assert!(harness.engine.job_tasks().is_empty());
    let owner_lane = harness.lane("build", 1);
    assert_eq!(owner_lane.state, LaneState::Idle);
    assert_eq!(
        owner_lane.reason,
        Some(WaitReason::WorkedAheadBy { child: id("c") })
    );

    harness.set_run("c", RunStatus::Succeeded, cx);

    assert_eq!(records(&harness)[&id("c")], record("c", "a", None));
    assert_eq!(harness.engine.job_tasks(), ["c"]);
    assert_eq!(
        harness.lane("build", 1).job.map(|job| job.subject),
        Some(RunSubject::Task(id("c")))
    );
}

// a -> b -> c with b worked ahead while a is in review: the host died after b's run succeeded
// and before its end was written. Recovery clears b's record of its dead job and keeps it, and
// the restarted lanes start no third task: c is not worked ahead of a leaf worked ahead.
#[gpui::test]
async fn a_restart_mid_chain_starts_no_third_task(cx: &mut TestAppContext) {
    use_pipelining(cx);
    let graph = under_t(
        &["a", "b", "c"],
        vec![
            in_review("a"),
            after(in_review("b"), "a"),
            after(leaf("c"), "b"),
        ],
        &[],
    );
    let harness = harness(&pipelined(2), graph, &[]);
    let run = "0190bdone";
    harness
        .writer
        .transact(|tx| {
            put_dispatcher(tx, &dead_dispatcher())?;
            put_lane(tx, &running(1, run, "b"))?;
            put_lane(tx, &LaneRecord::new(&build(2), LaneState::Idle))?;
            put_work_ahead(tx, &record("b", "a", Some((1, run))))
        })
        .unwrap();
    harness.engine.know(run, "w", RunStatus::Succeeded);

    let recovered =
        cx.update(|cx| recover(&harness.lanes.parts, LanesOnInterruption::Ask, cx).unwrap());
    cx.run_until_parked();
    assert_eq!(recovered.work_ahead_released, [id("b")]);
    assert_eq!(
        records(&harness),
        BTreeMap::from([(id("b"), record("b", "a", None))])
    );

    let _started = start(&harness, start_request(), cx).await;

    assert!(harness.engine.job_tasks().is_empty(), "no third task");
    assert_eq!(
        records(&harness),
        BTreeMap::from([(id("b"), record("b", "a", None))])
    );
}

// build-1 runs u while a is in progress by hand, and nothing is worked ahead of a yet. When a
// reaches review mid-run, the next pass has the free lane work b ahead of it.
#[gpui::test]
async fn a_mid_run_opportunity_is_taken_at_the_next_pass(cx: &mut TestAppContext) {
    use_pipelining(cx);
    let mut a = PickTask::leaf("a");
    a.state = TaskState::InProgress;
    let graph = under_t(
        &["a", "b"],
        vec![a, after(leaf("b"), "a"), leaf("u")],
        &["u"],
    );
    let harness = harness(&pipelined(2), graph, &[]);

    let started = start(&harness, start_request(), cx).await;
    let dispatcher = started.dispatcher.unwrap();

    assert_eq!(harness.engine.job_tasks(), ["u"]);
    assert!(records(&harness).is_empty());

    harness.update_graph(|tasks| {
        for task in tasks.iter_mut().filter(|task| task.id == id("a")) {
            task.state = TaskState::Review;
            task.branch = true;
        }
    });
    cx.update(|cx| dispatcher.pick_now(cx));
    cx.run_until_parked();

    assert_eq!(harness.engine.job_tasks(), ["u", "b"]);
    let b = harness.run_of("b");
    assert_eq!(
        records(&harness),
        BTreeMap::from([(id("b"), record("b", "a", Some((2, &b))))])
    );
}

// The run engine refuses the start of b worked ahead of a: the lane halts, the record's lane and
// run are cleared in the refusal's transaction and the record stays; no owner record is halted.
#[gpui::test]
async fn a_refused_start_clears_the_lane_in_the_record(cx: &mut TestAppContext) {
    use_pipelining(cx);
    let graph = under_t(
        &["a", "b"],
        vec![in_review("a"), after(leaf("b"), "a")],
        &[],
    );
    let harness = harness(&pipelined(1), graph, &[]);
    *harness.engine.refuse.borrow_mut() = Some(Refusal::new(
        RefusalKind::Invalid,
        "Workflow w is not valid.",
        "",
    ));

    let _started = start(&harness, start_request(), cx).await;

    assert_eq!(harness.engine.job_tasks(), ["b"]);
    let lane = harness.lane("build", 1);
    assert_eq!((lane.state, lane.job), (LaneState::Halted, None));
    assert_eq!(
        records(&harness),
        BTreeMap::from([(id("b"), record("b", "a", None))])
    );
    assert!(harness.state().owners.is_empty());
}

// Recovery clears the lane and run of a record whose lane no longer holds its run, keeps the
// record, leaves a record whose job lives alone and starts nothing.
#[gpui::test]
async fn recovery_clears_a_dead_jobs_lane_and_keeps_the_record(cx: &mut TestAppContext) {
    let graph = under_t(
        &["a", "b", "c"],
        vec![in_review("a"), after(leaf("b"), "a"), after(leaf("c"), "a")],
        &[],
    );
    let harness = harness(&pipelined(2), graph, &[]);
    let live = "0190clive";
    harness
        .writer
        .transact(|tx| {
            put_lane(tx, &LaneRecord::new(&build(1), LaneState::Idle))?;
            put_lane(tx, &running(2, live, "c"))?;
            put_work_ahead(tx, &record("b", "a", Some((1, "0190bgone"))))?;
            put_work_ahead(tx, &record("c", "a", Some((2, live))))
        })
        .unwrap();
    harness.engine.know(live, "w", RunStatus::Running);

    let recovered =
        cx.update(|cx| recover(&harness.lanes.parts, LanesOnInterruption::Ask, cx).unwrap());
    cx.run_until_parked();

    assert_eq!(recovered.work_ahead_released, [id("b")]);
    assert_eq!(
        records(&harness),
        BTreeMap::from([
            (id("b"), record("b", "a", None)),
            (id("c"), record("c", "a", Some((2, live)))),
        ])
    );
    assert!(harness.engine.jobs.borrow().is_empty(), "nothing started");

    // Running it again changes nothing more.
    let again =
        cx.update(|cx| recover(&harness.lanes.parts, LanesOnInterruption::Ask, cx).unwrap());
    assert!(again.work_ahead_released.is_empty());
}

// With no record and pipelining off, nothing is worked ahead and no record is written.
#[gpui::test]
async fn without_the_setting_no_record_is_written(cx: &mut TestAppContext) {
    let graph = under_t(
        &["a", "b"],
        vec![in_review("a"), after(leaf("b"), "a")],
        &[],
    );
    let harness = harness(&pipelined(1), graph, &[]);

    let _started = start(&harness, start_request(), cx).await;

    assert!(harness.engine.job_tasks().is_empty());
    assert!(records(&harness).is_empty());
}

// Under a remote authority a lane works a leaf ahead only once it holds the leaf's work-ahead
// record on the remote, swapped with its lane ref naming the leaf; no task ref is taken, so T's
// ref stays absent. The job's end frees the record and deletes the lane ref in one swap.
#[gpui::test]
async fn a_remote_lane_holds_the_work_ahead_record_and_no_task_ref(cx: &mut TestAppContext) {
    use crate::remote_claims::{LaneClaim, WorkAheadClaim, lane_key, task_key, work_ahead_key};
    use crate::remote_claims_tests::remote_harness_for;
    use crate::test_support::fake_remote::FakeRemote;
    use bongos_project_repo_model::authority::{EngineId, RecordKey};
    use std::sync::Arc;

    use_pipelining(cx);
    let graph = under_t(
        &["a", "b1"],
        vec![in_review("a"), after(leaf("b1"), "a")],
        &[],
    );
    let remote = Arc::new(FakeRemote::default());
    let engine = EngineId::new("laptop").unwrap();
    let harness = remote_harness_for(&remote, harness(&pipelined(1), graph, &[]), engine.clone());

    let _started = start(&harness, start_request(), cx).await;

    assert_eq!(harness.engine.job_tasks(), ["b1"]);
    let ahead: WorkAheadClaim =
        toml::from_str(&remote.body(&work_ahead_key(&id("b1")).unwrap()).unwrap()).unwrap();
    assert!(ahead.owned_by(&engine, &build(1)), "{ahead:?}");
    assert_eq!(ahead.parent, id("a"));
    let lane: LaneClaim =
        toml::from_str(&remote.body(&lane_key(&engine, &build(1))).unwrap()).unwrap();
    assert!(lane.holds_work_ahead(&id("b1")), "{lane:?}");
    for task in ["T", "a", "b1"] {
        assert_eq!(remote.body(&task_key(&id(task)).unwrap()), None, "{task}");
    }
    let swaps = remote.swaps.lock().clone();
    assert!(
        swaps
            .iter()
            .flatten()
            .all(|write| !matches!(write.key, RecordKey::Task(_))),
        "{swaps:?}"
    );
    assert!(harness.state().owners.is_empty(), "T's owner is untouched");

    harness.update_graph(|tasks| {
        for task in tasks.iter_mut().filter(|task| task.id == id("b1")) {
            task.state = TaskState::Review;
            task.branch = true;
            task.open_todo = None;
        }
    });
    harness.set_run("b1", RunStatus::Succeeded, cx);

    let freed: WorkAheadClaim =
        toml::from_str(&remote.body(&work_ahead_key(&id("b1")).unwrap()).unwrap()).unwrap();
    assert_eq!((freed.engine, freed.lane), (None, None));
    assert_eq!(remote.body(&lane_key(&engine, &build(1))), None);
    let last = remote.swaps.lock().last().unwrap().clone();
    let keys: Vec<RecordKey> = last.iter().map(|write| write.key.clone()).collect();
    assert_eq!(
        keys,
        [
            work_ahead_key(&id("b1")).unwrap(),
            lane_key(&engine, &build(1))
        ],
        "the release is one swap"
    );
}

// Another engine works b ahead of a on the remote, and a merged since. This engine, with
// `lanes.pipelining` off, still reads the record and starts no job on b: the switch only
// restricts what lanes here work ahead. With no record it starts b as before.
#[gpui::test]
async fn with_pipelining_off_a_leaf_another_engine_works_ahead_is_not_started(
    cx: &mut TestAppContext,
) {
    use crate::remote_claims::{WorkAheadClaim, work_ahead_key};
    use crate::remote_claims_tests::remote_harness_for;
    use crate::test_support::fake_remote::FakeRemote;
    use bongos_project_repo_model::authority::EngineId;
    use std::sync::Arc;

    let mut tasks = vec![in_review("a"), after(leaf("b"), "a")];
    finish(&mut tasks, "a");
    let laptop = EngineId::new("laptop").unwrap();

    for held in [true, false] {
        let remote = Arc::new(FakeRemote::default());
        if held {
            let elsewhere = WorkAheadClaim {
                parent: id("a"),
                edge: "after".to_string(),
                engine: Some(EngineId::new("desktop").unwrap()),
                lane: Some(build(1)),
                runs_on: None,
                run: None,
            };
            remote.put(
                work_ahead_key(&id("b")).unwrap(),
                toml::to_string(&elsewhere).unwrap(),
            );
        }
        let graph = under_t(&["a", "b"], tasks.clone(), &[]);
        let harness =
            remote_harness_for(&remote, harness(&pipelined(1), graph, &[]), laptop.clone());

        let _started = start(&harness, start_request(), cx).await;

        if held {
            assert!(harness.engine.job_tasks().is_empty(), "b is held elsewhere");
            assert_eq!(
                harness.lane("build", 1).reason,
                Some(WaitReason::WorkedAheadBy { child: id("b") })
            );
        } else {
            assert_eq!(harness.engine.job_tasks(), ["b"]);
        }
        assert!(records(&harness).is_empty(), "no local record is written");
    }
}

// A review run takes the files forward merges changed: the record starts the next stretch empty.
#[gpui::test]
async fn a_review_run_takes_the_changed_files_off_the_record(cx: &mut TestAppContext) {
    use_pipelining(cx);
    let mut review = leaf("b");
    review.open_todo.as_mut().unwrap().name = "review".to_string();
    let graph = under_t(&["a", "b"], vec![in_review("a"), after(review, "a")], &[]);
    let harness = harness(&pipelined(1), graph, &[]);
    let mut seeded = record("b", "a", None);
    seeded.changed = vec!["x.rs".to_string()];
    harness
        .writer
        .transact(|tx| put_work_ahead(tx, &seeded))
        .unwrap();

    let _started = start(&harness, start_request(), cx).await;

    assert_eq!(harness.engine.job_tasks(), ["b"]);
    assert!(records(&harness)[&id("b")].changed.is_empty());
}

// A free active record of an unfinished leaf whose parent was cancelled stays held, so the leaf is
// not picked as if its parent were done before the watcher turns it into a parent change; one
// whose parent is done goes.
#[test]
fn a_cancelled_parent_keeps_its_active_child_held() {
    let mut cancelled = PickTask::leaf("a");
    cancelled.state = TaskState::Cancelled;
    let mut done = PickTask::leaf("d");
    done.state = TaskState::Done;
    let graph = under_t(
        &["a", "b", "d", "e"],
        vec![cancelled, leaf("b"), done, leaf("e")],
        &[],
    );
    let records = BTreeMap::from([
        (id("b"), record("b", "a", None)),
        (id("e"), record("e", "d", None)),
    ]);

    let live = crate::dispatcher::live_work_ahead(records, &graph);

    assert_eq!(live.keys().collect::<Vec<_>>(), [&id("b")]);
}
