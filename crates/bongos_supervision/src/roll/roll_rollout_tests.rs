//! The stop-first rollout over the bench of the roll coordinator's tests: three lanes of the lanes
//! crate's dispatcher, a fake run engine, a real state writer and an injected clock. Every step
//! waits on events; nothing sleeps.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::os::unix::net::UnixStream;
use std::rc::Rc;

use bongos_lanes::{DispatcherRecord, JobCommit, JobEngine as _, LaneEvent, Lanes, RecordedBound};
use bongos_lanes_model::{LaneState, PickBound, TaskId};
use bongos_project_repo::{ClientKind, PeerIdentity, peer_identity};
use bongos_supervision_model::roll::{
    CommitAt, NO_LANE_RUNNING, RerunRow, Restart, RestartBound, StopRow, StopState,
    WAITING_FOR_A_HELD_JOB, rerun_key,
};
use bongos_work_model::commands::Context as WorkContext;
use bongos_work_model::{Author, PersonAtKeyboard};
use bongos_workflow::RunStatus;
use futures::channel::mpsc;
use gpui::{App, Task, TestAppContext};
use tempfile::TempDir;

use crate::core::heal_store::HealOp;
use crate::core::roll_error::AGREE_NEEDS_A_WINDOW;
use crate::core::run_facts::RunFacts;
use crate::roll::roll_coordinator_tests::{
    Bench, DEFINITION, LANES, LIVE_PROMPTS, NOW, PROMPT, Roll, bare_roll, use_of,
};
use crate::roll::roll_rollout::{Agreement, LanesRollout, RolloutLanes, install_rollout};

const LANE_TABLE: &str = "lanes/lanes.toml";

/// The lanes of the bench, counting the rollout's stops and starts.
struct Counted {
    inner: LanesRollout,
    stops: Rc<Cell<usize>>,
    starts: Rc<Cell<usize>>,
}

impl RolloutLanes for Counted {
    fn dispatcher(&self) -> Result<Option<DispatcherRecord>, String> {
        self.inner.dispatcher()
    }

    fn at_rest(&self) -> Result<bool, String> {
        self.inner.at_rest()
    }

    fn stop_all(&self, by: &str, cx: &mut App) -> Result<(), String> {
        self.stops.set(self.stops.get() + 1);
        self.inner.stop_all(by, cx)
    }

    fn start(&self, restart: &Restart, cx: &mut App) -> Task<Result<(), String>> {
        self.starts.set(self.starts.get() + 1);
        self.inner.start(restart, cx)
    }

    fn events(&self) -> mpsc::UnboundedReceiver<LaneEvent> {
        self.inner.events()
    }
}

/// Lanes with no dispatcher ever started.
struct Idle;

impl RolloutLanes for Idle {
    fn dispatcher(&self) -> Result<Option<DispatcherRecord>, String> {
        Ok(None)
    }

    fn at_rest(&self) -> Result<bool, String> {
        Ok(true)
    }

    fn stop_all(&self, _by: &str, _cx: &mut App) -> Result<(), String> {
        panic!("no lane runs, so nothing is stopped")
    }

    fn start(&self, _restart: &Restart, _cx: &mut App) -> Task<Result<(), String>> {
        panic!("no lane ran, so nothing is started again")
    }

    fn events(&self) -> mpsc::UnboundedReceiver<LaneEvent> {
        mpsc::unbounded().1
    }
}

#[derive(Default)]
struct Counts {
    stops: Rc<Cell<usize>>,
    starts: Rc<Cell<usize>>,
}

fn counted(lanes: &Rc<Lanes>, counts: &Counts) -> Rc<dyn RolloutLanes> {
    Rc::new(Counted {
        inner: LanesRollout::new(lanes.clone()),
        stops: counts.stops.clone(),
        starts: counts.starts.clone(),
    })
}

fn install(roll: &Roll, lanes: Rc<dyn RolloutLanes>, cx: &mut TestAppContext) -> Task<()> {
    let coordinator = roll.coordinator.clone();
    let task = cx.update(|cx| install_rollout(coordinator, lanes, cx));
    cx.run_until_parked();
    task
}

/// A person at a window of this process.
fn keyboard() -> WorkContext {
    WorkContext::at_keyboard(PersonAtKeyboard::for_test())
}

/// The command-line client: it claims a person but holds no keyboard marker.
fn cli() -> WorkContext {
    let claimed: Author = serde_json::from_str(r#"{"kind":"person","name":"kim"}"#).unwrap();
    WorkContext::new("cli", at_now()).with_author(claimed)
}

/// The bench clock's `NOW` as a command time.
fn at_now() -> bongos_work_model::Timestamp {
    chrono::DateTime::from_timestamp_millis(NOW)
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        .parse()
        .unwrap()
}

fn only_stop(roll: &Roll) -> StopRow {
    let rows = roll.coordinator.stops().unwrap();
    assert_eq!(rows.len(), 1, "one ask: {rows:?}");
    rows[0].clone()
}

fn rerun_rows(roll: &Roll) -> Vec<String> {
    roll.store
        .scan("roll", "rerun/")
        .unwrap()
        .into_iter()
        .map(|(key, _)| key)
        .collect()
}

fn put_rerun(roll: &Roll, run: &str, commit: &str) {
    let row = RerunRow {
        run: run.to_string(),
        key: "definition:bad step".to_string(),
        heal_id: format!("heal-{run}"),
        commit: commit.to_string(),
    };
    roll.store
        .commit(&[HealOp::put_roll(rerun_key(run), row.to_json())])
        .unwrap();
}

fn set_status(roll: &Roll, run: &str, status: RunStatus) {
    roll.runs.facts.lock().unwrap().insert(
        run.to_string(),
        RunFacts {
            workflow: "w".into(),
            status: Some(status),
            ..RunFacts::default()
        },
    );
}

/// The task `lane` holds.
fn task_of(bench: &Bench, lane: &str) -> Option<String> {
    bench
        .lanes
        .status()
        .unwrap()
        .lanes
        .into_iter()
        .find(|status| status.id.to_string() == lane)
        .and_then(|status| status.task)
        .map(|task| task.0)
}

fn lane_state(bench: &Bench, lane: &str) -> LaneState {
    bench
        .state()
        .lanes
        .iter()
        .find(|(id, _)| id.to_string() == lane)
        .map(|(_, record)| record.state)
        .unwrap()
}

/// The bench running three jobs on `c1`, with `build-3` halted (the start of its second job was
/// refused; it keeps its task), the rollout installed, and a lane-table change `c2` landed and
/// asked about.
async fn lane_table_change_asked(
    cx: &mut TestAppContext,
    counts: &Counts,
) -> (Bench, Task<()>, String) {
    let mut bench = Bench::new(cx);
    bench.start(cx).await;
    let rollout = install(&bench.roll, counted(&bench.lanes, counts), cx);
    bench.engine.refuse_next.set(true);
    bench.end("build-3", RunStatus::Succeeded, cx);
    assert_eq!(lane_state(&bench, "build-3"), LaneState::Halted);
    let halted = task_of(&bench, "build-3");
    assert!(halted.is_some());

    let c2 = bench.land(&[(LANE_TABLE, Some("a"), "b")], "", "", cx);
    let ask = only_stop(&bench.roll);
    assert_eq!((ask.seq, ask.commit.as_str()), (2, c2.as_str()));
    assert_eq!(ask.state, StopState::Asked);
    assert_eq!(bench.roll.runs.asks.lock().unwrap().len(), 1, "one notice");

    // Nothing stops until a person agrees: lanes take jobs on the commit before the change.
    bench.end("build-1", RunStatus::Succeeded, cx);
    assert_eq!(bench.commit_of("build-1"), "c1");
    assert_eq!(counts.stops.get(), 0);
    assert_eq!(task_of(&bench, "build-3"), halted);
    (bench, rollout, c2)
}

#[gpui::test]
async fn a_lane_table_change_stops_every_lane_once_a_person_agrees_and_kills_no_job(
    cx: &mut TestAppContext,
) {
    let counts = Counts::default();
    let (bench, _rollout, c2) = lane_table_change_asked(cx, &counts).await;
    let halted = task_of(&bench, "build-3");
    let mut person = keyboard();
    let name = person.author.name.clone();
    let row = bench
        .roll
        .coordinator
        .agree(2, Agreement::Keyboard(&mut person))
        .unwrap();
    assert_eq!(row.agreed_by(), Some(name.as_str()));
    cx.run_until_parked();
    assert_eq!(counts.stops.get(), 1, "every lane is asked to stop");
    // The running lanes finish their job first.
    for lane in ["build-1", "build-2"] {
        assert_eq!(lane_state(&bench, lane), LaneState::Running, "{lane}");
    }
    assert_eq!(counts.starts.get(), 0);
    // A lane that asks meanwhile is answered stop-first.
    assert!(matches!(
        bench.roll.coordinator.commit_for_job(Some("build-9"), &c2),
        JobCommit::StopFirst(_)
    ));

    bench.end("build-1", RunStatus::Succeeded, cx);
    assert_eq!(counts.starts.get(), 0, "build-2 still runs its job");
    bench.end("build-2", RunStatus::Succeeded, cx);

    let row = only_stop(&bench.roll);
    assert_eq!(row.state, StopState::Applied);
    assert_eq!(bench.roll.coordinator.fleet().unwrap().unwrap().commit, c2);
    assert_eq!(counts.starts.get(), 1, "the dispatcher starts again once");
    let status = bench.lanes.status().unwrap();
    assert_eq!(status.table_commit.as_deref(), Some(c2.as_str()));
    assert_eq!(bench.host.tables.borrow().last(), Some(&c2));
    assert_eq!(lane_state(&bench, "build-3"), LaneState::Halted);
    assert_eq!(
        task_of(&bench, "build-3"),
        halted,
        "the halted lane keeps its task"
    );
    for lane in ["build-1", "build-2"] {
        assert_eq!(bench.commit_of(lane), c2, "{lane} takes the new commit");
    }
    assert_eq!(bench.engine.cancels.get(), 0, "no job was killed");
}

#[test]
fn an_agreement_from_the_cli_is_refused_and_the_ask_stays() {
    let root = TempDir::new().unwrap();
    let roll = bare_roll(&root, 3);
    roll.repo.land(&[(DEFINITION, Some("a"), "b")], "", "");
    roll.coordinator.verified_commit_changed().unwrap();
    assert_eq!(only_stop(&roll).state, StopState::Asked);

    assert_eq!(
        roll.coordinator
            .agree(2, Agreement::Keyboard(&mut cli()))
            .map_err(|error| error.to_string()),
        Err(AGREE_NEEDS_A_WINDOW.to_string())
    );
    let applied = roll
        .coordinator
        .apply(Agreement::Keyboard(&mut cli()))
        .unwrap();
    assert_eq!(applied.refused.as_deref(), Some(AGREE_NEEDS_A_WINDOW));
    assert!(applied.agreed.is_empty());
    // Automatic rolling agrees to nothing either.
    assert!(*roll.automatic.lock().unwrap());
    roll.coordinator.verified_commit_changed().unwrap();
    assert_eq!(only_stop(&roll).state, StopState::Asked);
    assert_eq!(
        use_of(roll.coordinator.commit_for_job(Some("build-1"), "c2")),
        "c1"
    );
}

/// The identity of a client of this process over a socket pair, as it says it is `client`.
fn peer(client: ClientKind) -> PeerIdentity {
    let (ours, _theirs) = UnixStream::pair().unwrap();
    peer_identity(&ours, client).unwrap()
}

#[test]
fn an_agreement_from_a_trusted_window_client_agrees() {
    let root = TempDir::new().unwrap();
    let roll = bare_roll(&root, 3);
    roll.repo.land(&[(DEFINITION, Some("a"), "b")], "", "");
    roll.coordinator.verified_commit_changed().unwrap();
    let window = peer(ClientKind::Window);
    assert!(window.may_attest_person(), "{window:?}");

    let row = roll
        .coordinator
        .agree(
            2,
            Agreement::Client {
                person: "kim",
                peer: &window,
            },
        )
        .unwrap();
    assert_eq!(row.agreed_by(), Some("kim"));
    assert!(matches!(only_stop(&roll).state, StopState::Agreed { .. }));
}

#[test]
fn an_agreement_from_an_untrusted_client_is_refused() {
    let root = TempDir::new().unwrap();
    let roll = bare_roll(&root, 3);
    roll.repo.land(&[(DEFINITION, Some("a"), "b")], "", "");
    roll.coordinator.verified_commit_changed().unwrap();
    let cli = peer(ClientKind::Cli);
    let window = peer(ClientKind::Window);

    for (person, peer) in [("kim", &cli), ("  ", &window)] {
        assert_eq!(
            roll.coordinator
                .agree(2, Agreement::Client { person, peer })
                .map_err(|error| error.to_string()),
            Err(AGREE_NEEDS_A_WINDOW.to_string()),
            "{person:?} {peer:?}"
        );
    }
    assert_eq!(only_stop(&roll).state, StopState::Asked);
}

#[gpui::test]
async fn the_restart_keeps_the_stopped_dispatchers_bound_and_unattended_choice(
    cx: &mut TestAppContext,
) {
    let counts = Counts::default();
    let mut bench = Bench::new(cx);
    bench
        .start_with(
            Some(PickBound::Until(TaskId("i".to_string()))),
            Some(true),
            cx,
        )
        .await;
    let _rollout = install(&bench.roll, counted(&bench.lanes, &counts), cx);
    bench.land(&[(LANE_TABLE, Some("a"), "b")], "", "", cx);
    bench
        .roll
        .coordinator
        .agree(2, Agreement::Keyboard(&mut keyboard()))
        .unwrap();
    cx.run_until_parked();
    for lane in LANES {
        bench.end(lane, RunStatus::Succeeded, cx);
    }

    let row = only_stop(&bench.roll);
    assert_eq!(row.state, StopState::Applied);
    let restart = row.restart.unwrap();
    assert_eq!(restart.bound, Some(RestartBound::Until("i".to_string())));
    assert_eq!(restart.unattended, Some(true));
    assert!(restart.restarted);
    assert_eq!(counts.starts.get(), 1);
    let record = bench
        .writer
        .transact(bongos_lanes::dispatcher_record)
        .unwrap()
        .unwrap();
    assert_eq!(record.ended, None, "the restarted dispatcher runs");
    assert_eq!(
        record.bound,
        Some(RecordedBound::Until(TaskId("i".to_string())))
    );
    assert_eq!(record.unattended.map(|choice| choice.value), Some(true));
}

#[gpui::test]
async fn apply_with_automatic_off_moves_the_applied_commit_to_master(cx: &mut TestAppContext) {
    let mut bench = Bench::new(cx);
    *bench.roll.automatic.lock().unwrap() = false;
    bench.start(cx).await;
    let c2 = bench.land(&[(PROMPT, Some("old"), "new")], LIVE_PROMPTS, "", cx);
    bench.end("build-1", RunStatus::Succeeded, cx);
    assert_eq!(
        bench.commit_of("build-1"),
        "c1",
        "nothing past the applied commit"
    );

    let applied = bench
        .roll
        .coordinator
        .apply(Agreement::Keyboard(&mut keyboard()))
        .unwrap();
    assert_eq!(
        applied.upto,
        Some(CommitAt {
            commit: c2.clone(),
            seq: 2,
            at: NOW
        })
    );
    assert_eq!(applied.refused, None);
    bench.end("build-2", RunStatus::Succeeded, cx);
    assert_eq!(bench.commit_of("build-2"), c2);
    bench.end("build-1", RunStatus::Succeeded, cx);
    assert_eq!(bench.commit_of("build-1"), c2);
    bench.assert_nothing_stopped();
}

/// A coordinator with no dispatcher and the rollout installed.
fn no_dispatcher(root: &TempDir, cx: &mut TestAppContext) -> (Roll, Task<()>) {
    let roll = bare_roll(root, 3);
    let rollout = install(&roll, Rc::new(Idle), cx);
    (roll, rollout)
}

#[gpui::test]
async fn at_rollout_a_cancelled_runs_rerun_row_goes_and_a_failed_one_reruns(
    cx: &mut TestAppContext,
) {
    let root = TempDir::new().unwrap();
    let (roll, _rollout) = no_dispatcher(&root, cx);
    roll.repo.land(&[(DEFINITION, Some("a"), "b")], "", "");
    roll.coordinator.verified_commit_changed().unwrap();
    put_rerun(&roll, "r-cancelled", "c2");
    put_rerun(&roll, "r-failed", "c2");
    set_status(&roll, "r-cancelled", RunStatus::Cancelled);
    set_status(&roll, "r-failed", RunStatus::Failed);

    roll.coordinator
        .agree(2, Agreement::Keyboard(&mut keyboard()))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(only_stop(&roll).state, StopState::Applied);
    assert!(rerun_rows(&roll).is_empty(), "both rows are gone");
    assert_eq!(
        *roll.runs.reruns.lock().unwrap(),
        [("r-failed".to_string(), "c2".to_string())]
    );
    let notes: BTreeMap<String, String> = roll.runs.notes.lock().unwrap().iter().cloned().collect();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert_eq!(notes["r-failed"], "rerun after rollout: rerun on c2");
}

#[gpui::test]
async fn a_fix_landed_after_its_run_was_cancelled_rolls_like_any_change(cx: &mut TestAppContext) {
    let root = TempDir::new().unwrap();
    let (roll, _rollout) = no_dispatcher(&root, cx);
    put_rerun(&roll, "r1", "c2");
    set_status(&roll, "r1", RunStatus::Cancelled);
    // The fix lands after its run was cancelled: it is asked about like any stop-first change.
    roll.repo.land(&[(DEFINITION, Some("a"), "b")], "", "");
    roll.coordinator.verified_commit_changed().unwrap();
    assert_eq!(only_stop(&roll).state, StopState::Asked);
    assert_eq!(roll.runs.asks.lock().unwrap().len(), 1);

    roll.coordinator
        .agree(2, Agreement::Keyboard(&mut keyboard()))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(only_stop(&roll).state, StopState::Applied);
    assert_eq!(roll.coordinator.fleet().unwrap().unwrap().commit, "c2");
    assert_eq!(
        use_of(roll.coordinator.commit_for_job(Some("build-1"), "c2")),
        "c2"
    );
    assert!(rerun_rows(&roll).is_empty());
    assert!(
        roll.runs.reruns.lock().unwrap().is_empty(),
        "nothing reruns"
    );
}

#[gpui::test]
async fn with_no_dispatcher_running_an_agreed_ask_resolves_at_once(cx: &mut TestAppContext) {
    let root = TempDir::new().unwrap();
    let (roll, _rollout) = no_dispatcher(&root, cx);
    *roll.runs.hand_started.lock().unwrap() = vec!["r-by-hand".to_string()];
    roll.repo.land(&[(DEFINITION, Some("a"), "b")], "", "");
    roll.coordinator.verified_commit_changed().unwrap();
    assert_eq!(only_stop(&roll).hand_started, ["r-by-hand"]);

    roll.coordinator
        .agree(2, Agreement::Keyboard(&mut keyboard()))
        .unwrap();
    cx.run_until_parked();
    let row = only_stop(&roll);
    assert_eq!(row.state, StopState::Applied);
    assert_eq!(row.note, NO_LANE_RUNNING);
    assert_eq!(row.restart, None);
}

#[gpui::test]
async fn the_ask_is_written_once_and_a_half_done_rollout_resumes_without_a_second_stop(
    cx: &mut TestAppContext,
) {
    let counts = Counts::default();
    let (bench, rollout, c2) = lane_table_change_asked(cx, &counts).await;
    // Reconciled again, as at a writer's start: still one ask and one notice.
    bench.roll.coordinator.verified_commit_changed().unwrap();
    bench.roll.coordinator.started().unwrap();
    assert_eq!(only_stop(&bench.roll).asked_at, NOW);
    assert_eq!(bench.roll.runs.asks.lock().unwrap().len(), 1);

    bench
        .roll
        .coordinator
        .agree(2, Agreement::Keyboard(&mut keyboard()))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(counts.stops.get(), 1);
    // The writer dies while the lanes finish their jobs.
    drop(rollout);
    bench.end("build-1", RunStatus::Succeeded, cx);
    bench.end("build-2", RunStatus::Succeeded, cx);
    let row = only_stop(&bench.roll);
    assert!(matches!(row.state, StopState::Agreed { .. }), "{row:?}");
    assert_eq!(counts.starts.get(), 0);

    let _rollout = install(&bench.roll, counted(&bench.lanes, &counts), cx);
    assert_eq!(only_stop(&bench.roll).state, StopState::Applied);
    assert_eq!(counts.stops.get(), 1, "no second stop");
    assert_eq!(counts.starts.get(), 1, "one start");
    assert_eq!(
        bench.lanes.status().unwrap().table_commit.as_deref(),
        Some(c2.as_str())
    );
    // Resumed once more: nothing happens again.
    let _again = install(&bench.roll, counted(&bench.lanes, &counts), cx);
    assert_eq!((counts.stops.get(), counts.starts.get()), (1, 1));
    assert_eq!(bench.engine.cancels.get(), 0);
}

#[gpui::test]
async fn a_lane_halted_by_a_failed_run_stays_halted_through_the_rollout_and_its_run_reruns(
    cx: &mut TestAppContext,
) {
    let counts = Counts::default();
    let mut bench = Bench::new(cx);
    bench.start(cx).await;
    let _rollout = install(&bench.roll, counted(&bench.lanes, &counts), cx);
    let (run, _, _) = bench.job_of("build-3");
    bench.end("build-3", RunStatus::Failed, cx);
    assert_eq!(lane_state(&bench, "build-3"), LaneState::Halted);
    let halted = task_of(&bench, "build-3");
    assert!(halted.is_some());
    // The heal's fix for the failure is a stop-first change; its run waits for the rollout.
    let c2 = bench.land(&[(LANE_TABLE, Some("a"), "b")], "", "", cx);
    put_rerun(&bench.roll, &run, &c2);
    bench.roll.runs.facts.lock().unwrap().insert(
        run.clone(),
        RunFacts {
            workflow: "w".into(),
            status: Some(RunStatus::Failed),
            lane: Some("build-3".to_string()),
            ..RunFacts::default()
        },
    );

    bench
        .roll
        .coordinator
        .agree(2, Agreement::Keyboard(&mut keyboard()))
        .unwrap();
    cx.run_until_parked();
    bench.end("build-1", RunStatus::Succeeded, cx);
    assert_eq!(counts.starts.get(), 0, "build-2 still runs its job");
    bench.end("build-2", RunStatus::Succeeded, cx);

    // The halted lane's failed run does not hold the rollout.
    let row = only_stop(&bench.roll);
    assert_eq!(row.state, StopState::Applied);
    assert_eq!(counts.starts.get(), 1, "the dispatcher starts again once");
    assert_eq!(
        bench.lanes.status().unwrap().table_commit.as_deref(),
        Some(c2.as_str())
    );
    // The halted lane keeps its state, task and job through the restart.
    assert_eq!(lane_state(&bench, "build-3"), LaneState::Halted);
    assert_eq!(task_of(&bench, "build-3"), halted);
    assert_eq!(bench.job_of("build-3").0, run);
    assert_eq!(bench.engine.run_status(&run), Some(RunStatus::Failed));
    // Its run, still failed, is rerun on the fix.
    assert!(rerun_rows(&bench.roll).is_empty(), "the row is gone");
    assert_eq!(
        *bench.roll.runs.reruns.lock().unwrap(),
        [(run.clone(), c2.clone())]
    );
    let notes = bench.roll.runs.notes.lock().unwrap().clone();
    assert_eq!(
        notes,
        [(run, format!("rerun after rollout: rerun on {c2}"))]
    );
    assert_eq!(
        bench.engine.cancels.get(),
        0,
        "the rollout cancelled nothing"
    );
}

#[test]
fn a_waiting_rollout_notes_its_ask_and_tells_a_person_once() {
    let root = TempDir::new().unwrap();
    let roll = bare_roll(&root, 3);
    roll.repo.land(&[(DEFINITION, Some("a"), "b")], "", "");
    roll.coordinator.verified_commit_changed().unwrap();

    for _ in 0..2 {
        roll.coordinator.waiting(2, WAITING_FOR_A_HELD_JOB).unwrap();
    }

    assert_eq!(only_stop(&roll).note, WAITING_FOR_A_HELD_JOB);
    let waits = roll.runs.waits.lock().unwrap().clone();
    assert_eq!(waits.len(), 1, "{waits:?}");
    assert_eq!(waits[0].note, WAITING_FOR_A_HELD_JOB);
}

#[gpui::test]
async fn a_refused_rerun_keeps_its_row_for_the_next_rollout(cx: &mut TestAppContext) {
    let root = TempDir::new().unwrap();
    let (roll, _rollout) = no_dispatcher(&root, cx);
    roll.repo.land(&[(DEFINITION, Some("a"), "b")], "", "");
    roll.coordinator.verified_commit_changed().unwrap();
    put_rerun(&roll, "r-refused", "c2");
    set_status(&roll, "r-refused", RunStatus::Failed);
    *roll.runs.refuse.lock().unwrap() = true;

    roll.coordinator
        .agree(2, Agreement::Keyboard(&mut keyboard()))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(only_stop(&roll).state, StopState::Applied);
    let rows = rerun_rows(&roll);
    assert!(
        rows.len() == 1 && rows[0].ends_with("r-refused"),
        "the row stays: {rows:?}"
    );
    let notes = roll.runs.notes.lock().unwrap().clone();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].1.starts_with("rerun after rollout: refused: "),
        "{notes:?}"
    );

    // The next pass reruns it and the row goes.
    *roll.runs.refuse.lock().unwrap() = false;
    assert_eq!(
        roll.coordinator.rerun_after_rollout().unwrap(),
        ["r-refused"]
    );
    assert!(rerun_rows(&roll).is_empty());
}

#[gpui::test]
async fn a_paused_lane_keeps_its_task_through_the_restart(cx: &mut TestAppContext) {
    let counts = Counts::default();
    let mut bench = Bench::new(cx);
    bench.start(cx).await;
    let _rollout = install(&bench.roll, counted(&bench.lanes, &counts), cx);
    // A cancel of its job pauses build-3; it keeps its task.
    let (run, task, _) = bench.job_of("build-3");
    bench.end("build-3", RunStatus::Cancelled, cx);
    assert_eq!(lane_state(&bench, "build-3"), LaneState::Paused);
    assert_eq!(task_of(&bench, "build-3"), Some(task.clone()));

    let c2 = bench.land(&[(LANE_TABLE, Some("a"), "b")], "", "", cx);
    bench
        .roll
        .coordinator
        .agree(2, Agreement::Keyboard(&mut keyboard()))
        .unwrap();
    cx.run_until_parked();
    bench.end("build-1", RunStatus::Succeeded, cx);
    bench.end("build-2", RunStatus::Succeeded, cx);

    // The paused lane is at rest: it does not hold the rollout.
    assert_eq!(only_stop(&bench.roll).state, StopState::Applied);
    assert_eq!(counts.starts.get(), 1, "the dispatcher starts again once");
    assert_eq!(
        bench.lanes.status().unwrap().table_commit.as_deref(),
        Some(c2.as_str())
    );
    // Through the restart it stays paused with its task, which no other lane took.
    assert_eq!(lane_state(&bench, "build-3"), LaneState::Paused);
    assert_eq!(task_of(&bench, "build-3"), Some(task.clone()));
    assert!(
        bench.jobs().iter().all(|(_, _, each, _)| *each != task),
        "no lane took the paused lane's task: {:?}",
        bench.jobs()
    );
    assert_eq!(bench.engine.run_status(&run), Some(RunStatus::Cancelled));
    assert_eq!(
        bench.engine.cancels.get(),
        0,
        "the rollout cancelled nothing"
    );
}

#[gpui::test]
async fn a_lane_at_a_gate_holds_the_rollout_until_its_answer(cx: &mut TestAppContext) {
    let counts = Counts::default();
    let mut bench = Bench::new(cx);
    bench.start(cx).await;
    let _rollout = install(&bench.roll, counted(&bench.lanes, &counts), cx);
    let (run, ..) = bench.job_of("build-3");
    cx.update(|cx| bench.engine.set(&run, RunStatus::WaitingOnYou, cx));
    cx.run_until_parked();
    assert_eq!(lane_state(&bench, "build-3"), LaneState::Running);

    let c2 = bench.land(&[(LANE_TABLE, Some("a"), "b")], "", "", cx);
    bench
        .roll
        .coordinator
        .agree(2, Agreement::Keyboard(&mut keyboard()))
        .unwrap();
    cx.run_until_parked();
    bench.end("build-1", RunStatus::Succeeded, cx);
    bench.end("build-2", RunStatus::Succeeded, cx);

    // The lane at the gate waits for its answer: nothing is applied or started, nothing killed.
    assert!(
        matches!(only_stop(&bench.roll).state, StopState::Agreed { .. }),
        "{:?}",
        only_stop(&bench.roll)
    );
    assert_eq!(counts.starts.get(), 0);
    assert_eq!(lane_state(&bench, "build-3"), LaneState::Running);
    assert_eq!(bench.job_of("build-3").0, run);
    assert_eq!(bench.engine.run_status(&run), Some(RunStatus::WaitingOnYou));
    assert_eq!(bench.engine.cancels.get(), 0);

    // The person answers and the job finishes: then the rollout applies and restarts once.
    cx.update(|cx| bench.engine.set(&run, RunStatus::Running, cx));
    cx.run_until_parked();
    bench.end("build-3", RunStatus::Succeeded, cx);
    assert_eq!(only_stop(&bench.roll).state, StopState::Applied);
    assert_eq!(bench.roll.coordinator.fleet().unwrap().unwrap().commit, c2);
    assert_eq!(counts.starts.get(), 1);
    assert_eq!(bench.engine.cancels.get(), 0);
}
