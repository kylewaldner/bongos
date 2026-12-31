use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use bongos_lanes::{LaneWaitAction, LaneWaitHandler as _, LaneWaitHandlers};
use bongos_lanes_model::{LaneId, LaneRecord, LaneState, WaitReason};
use bongos_project_repo::{Location, StateApplyHooks, StateStore, StateWriter};
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::SettingsStore;
use tempfile::TempDir;

use crate::lane_waits::{
    EnvironmentWaits, LaneWaitRow, RowPlace, UNATTENDED_NAMESPACE, lane_wait_key,
};

/// The wait the lanes give a lane whose drive is missing.
const UNMOUNTED: &str = "/mnt/fast is not mounted";

/// A writer over a state directory inside `root`, with its own hook registry.
fn writer(root: &TempDir) -> Arc<StateWriter> {
    let folder = root.path().join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let location = Location {
        id: "project-1".to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    };
    Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap())
}

fn build(index: u32) -> LaneId {
    LaneId::new("build", index)
}

/// Default settings with unattended runs `on` and a recheck every 30 seconds, and `init` run.
fn setup(on: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        <bongos_workflow::WorkflowsSettings as settings::Settings>::register(cx);
        crate::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let unattended = content.unattended_runs.get_or_insert_default();
                unattended.enabled = Some(on);
                unattended.wait.get_or_insert_default().recheck_seconds = Some(30);
            });
        });
    });
}

/// The handler over `writer`, whose clock gives `t1`, `t2`, ... at each row it writes.
fn handler(writer: &Arc<StateWriter>) -> EnvironmentWaits {
    let writer = writer.clone();
    let ticks = Rc::new(Cell::new(0));
    EnvironmentWaits::new(Box::new(move |_| {
        ticks.set(ticks.get() + 1);
        Some(RowPlace {
            writer: writer.clone(),
            now: format!("t{}", ticks.get()),
            project: "project-1".to_string(),
        })
    }))
}

async fn ask(
    handler: &EnvironmentWaits,
    lane: &LaneId,
    reason: &WaitReason,
    cx: &mut TestAppContext,
) -> LaneWaitAction {
    let answer = cx.update(|cx| handler.on_wait(lane, reason, cx));
    answer.await
}

fn row(writer: &StateWriter, lane: &LaneId) -> Option<LaneWaitRow> {
    writer
        .read(|read| read.kv(UNATTENDED_NAMESPACE).get(&lane_wait_key(lane)))
        .unwrap()
        .map(|value| value.try_into().unwrap())
}

// `init` registers the lane wait handler with the lanes.
#[gpui::test]
fn init_registers_the_lane_wait_handler(cx: &mut TestAppContext) {
    setup(false, cx);
    cx.update(|cx| assert_eq!(LaneWaitHandlers::handlers(cx).len(), 1));
}

// A lane whose drive is missing is rechecked after `recheck_seconds`, never handed to a person,
// and its row keeps when the wait began and how often it was checked.
#[gpui::test]
async fn an_environment_wait_is_rechecked_and_never_asked(cx: &mut TestAppContext) {
    setup(true, cx);
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let handler = handler(&writer);
    let unmounted = WaitReason::Environment(UNMOUNTED.to_string());
    let recheck = LaneWaitAction::RecheckAfter(Duration::from_secs(30));

    assert_eq!(ask(&handler, &build(1), &unmounted, cx).await, recheck);
    let first = LaneWaitRow {
        reason: UNMOUNTED.to_string(),
        since: "t1".to_string(),
        tries: 1,
        reading: None,
        ask: None,
        next_check: None,
    };
    assert_eq!(row(&writer, &build(1)), Some(first.clone()));

    // Asked again by a pass before the recheck is due: the same answer, and the row as it was,
    // since a row write is itself a pass trigger.
    assert_eq!(ask(&handler, &build(1), &unmounted, cx).await, recheck);
    assert_eq!(row(&writer, &build(1)), Some(first));

    // At the recheck the wait counts one more try and keeps its start.
    cx.executor().advance_clock(Duration::from_secs(30));
    assert_eq!(ask(&handler, &build(1), &unmounted, cx).await, recheck);
    let second = row(&writer, &build(1)).unwrap();
    assert_eq!((second.since.as_str(), second.tries), ("t1", 2));

    // A new environment reason starts a new wait.
    let floor = WaitReason::Environment("the disk of build-1 is below its floor".to_string());
    assert_eq!(ask(&handler, &build(1), &floor, cx).await, recheck);
    let third = row(&writer, &build(1)).unwrap();
    assert_eq!(third.reason, "the disk of build-1 is below its floor");
    assert_eq!(third.tries, 1);
    assert_ne!(third.since, "t1");

    // Each lane has its own row.
    assert_eq!(ask(&handler, &build(2), &unmounted, cx).await, recheck);
    assert_eq!(row(&writer, &build(2)).unwrap().tries, 1);
}

/// Writes `lane`'s record in `state` with `reason`.
fn set_lane(writer: &StateWriter, lane: &LaneId, state: LaneState, reason: Option<WaitReason>) {
    let mut record = LaneRecord::new(lane, state);
    record.reason = reason;
    writer
        .transact(|tx| bongos_lanes::put_lane(tx, &record))
        .unwrap();
}

// Once a lane no longer waits on its environment its row goes, so the next wait with the same
// reason starts afresh, even within a recheck of the last row write.
#[gpui::test]
async fn a_wait_that_ended_starts_afresh(cx: &mut TestAppContext) {
    setup(true, cx);
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let handler = handler(&writer);
    let unmounted = WaitReason::Environment(UNMOUNTED.to_string());

    set_lane(
        &writer,
        &build(1),
        LaneState::Waiting,
        Some(unmounted.clone()),
    );
    set_lane(
        &writer,
        &build(2),
        LaneState::Waiting,
        Some(unmounted.clone()),
    );
    ask(&handler, &build(1), &unmounted, cx).await;
    ask(&handler, &build(2), &unmounted, cx).await;
    cx.run_until_parked();
    assert_eq!(row(&writer, &build(1)).unwrap().since, "t1");

    // The drive is back and the lane runs: its row goes, the other lane's stays.
    set_lane(&writer, &build(1), LaneState::Running, None);
    cx.run_until_parked();
    assert_eq!(row(&writer, &build(1)), None);
    assert_eq!(row(&writer, &build(2)).unwrap().since, "t2");

    // It waits on the same drive again: a new wait, one try, a new start.
    set_lane(
        &writer,
        &build(1),
        LaneState::Waiting,
        Some(unmounted.clone()),
    );
    ask(&handler, &build(1), &unmounted, cx).await;
    cx.run_until_parked();
    let again = row(&writer, &build(1)).unwrap();
    assert_eq!((again.since.as_str(), again.tries), ("t3", 1));
}

// A lane waiting on anything but its environment keeps the lanes' own handling, and gets no row.
#[gpui::test]
async fn a_wait_on_anything_but_the_environment_is_kept(cx: &mut TestAppContext) {
    setup(true, cx);
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let handler = handler(&writer);
    for reason in [
        WaitReason::Failed("the job failed".to_string()),
        WaitReason::Other("waiting".to_string()),
        WaitReason::Hook {
            point: "before_job".to_string(),
            message: "held".to_string(),
        },
        WaitReason::Pool {
            name: "release".to_string(),
            detail: String::new(),
        },
    ] {
        assert_eq!(
            ask(&handler, &build(1), &reason, cx).await,
            LaneWaitAction::Keep,
            "{reason:?}"
        );
    }
    assert_eq!(row(&writer, &build(1)), None);
}

// While unattended runs are off an environment wait behaves as before.
#[gpui::test]
async fn with_unattended_runs_off_an_environment_wait_is_kept(cx: &mut TestAppContext) {
    setup(false, cx);
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let handler = handler(&writer);
    let unmounted = WaitReason::Environment(UNMOUNTED.to_string());
    assert_eq!(
        ask(&handler, &build(1), &unmounted, cx).await,
        LaneWaitAction::Keep
    );
    assert_eq!(row(&writer, &build(1)), None);
}
