//! Graph edits of a run that lands at its end (`land_at = "run-end"`), through [`GraphEdits`]
//! into a real project repository in a temporary directory, for runs of the engine runtime over
//! the scripted runner, settled as the engine settles them: every node's batch is staged with its
//! ids and lands as one change at the success end, once, and nothing lands after a failure; a
//! landing that waits for a person keeps the run Waiting on you with no run slot; a restart and a
//! quit while it waits re-enter the landing of the same change; a refused landing fails the run
//! at its last node and a retry step lands every node's edits once, with the ids later nodes
//! used and the same todo ids; a run that staged nothing ends at once. The exits: a restart after
//! the landing lands nothing again; a change made but never landed is abandoned at re-entry and
//! one rebuilt change lands; an earlier node's batch that no longer applies fails naming it until
//! a restart; a person's abandon fails the run and a retry asks again; a cancel abandons a waiting
//! change and leaves one under the landing lock to land once; a handover leaves the change to the
//! host, which lands it once.

use std::sync::{Arc, Mutex};

use bongos_project_repo::{
    ChangeFilter, ChangeState, CheckInput, CheckOutcome, CheckPhase, LandingCheck, LandingEvent,
    MAIN_BRANCH,
};
use bongos_work_engine::registry_engine::NeedsYouSource as _;
use bongos_workflow::NodeStatusSource as _;
use bongos_workflow::graph_edits::{
    GraphEditReceipt, GraphEditSink as _, RUN_END_FAILED_PREFIX, RUN_END_HANDED_OVER,
    RUN_END_LANDING, RUN_END_STOPPED,
};
use bongos_workflow::lifecycle::RunStatus;
use bongos_workflow_model::record::{EndState, Event};
use bongos_workflow_model::{FailureReason, NodeKey};
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use gpui::TestAppContext;
use serde_json::{Value, json};

use crate::edits::approval_wait_line;
use crate::status::{GraphNeedsYou, LandingStatus};
use crate::test_support::*;

const API: &str = "tasks/run/tasks/design-the-api/task.toml";
const DOCS: &str = "tasks/run/tasks/design-the-api/tasks/write-the-docs/task.toml";

fn write_key() -> NodeKey {
    NodeKey::new("write", 1)
}

/// `plan` creates `api` under the run's task, `refine` creates `docs` under `@api`, and `write`
/// retitles `@docs` to `docs_goal` and task `a`.
fn script(world: &mut World, docs_goal: &str) {
    let runner = world.runtime.runner_mut();
    runner.script(
        "plan",
        json!({ "edits": { "ops": [
            { "op": "create", "ref": "api", "parent": RUN_TASK, "goal": "Design the API" },
        ]}}),
    );
    runner.script(
        "refine",
        json!({ "edits": { "ops": [
            { "op": "create", "ref": "docs", "parent": "@api", "goal": "Write the docs" },
        ]}}),
    );
    runner.script("write", write_edits(docs_goal));
}

fn write_edits(docs_goal: &str) -> Value {
    json!({ "edits": { "ops": [
        { "op": "set", "task": "@docs", "goal": docs_goal },
        { "op": "set", "task": "a", "goal": "Goal a, after the replan" },
    ]}})
}

pub(crate) fn main_head(world: &World) -> String {
    git(&world.repo, &["rev-parse", MAIN_BRANCH])
}

pub(crate) fn commits_since(world: &World, before: &str) -> String {
    git(
        &world.repo,
        &["rev-list", "--count", &format!("{before}..{MAIN_BRANCH}")],
    )
}

/// The open and requested changes of `run`.
pub(crate) fn open_changes(world: &World, run: &str) -> Vec<String> {
    world
        .repo
        .changes(&ChangeFilter {
            run: Some(run.to_string()),
            ..ChangeFilter::default()
        })
        .unwrap()
        .into_iter()
        .map(|row| row.change_id)
        .collect()
}

pub(crate) fn ended(world: &World, run: &str) -> Option<EndState> {
    world.state(run).ended.map(|(state, _)| state)
}

fn count_events(world: &World, run: &str, wanted: impl Fn(&Event) -> bool) -> usize {
    world
        .runtime
        .events(run)
        .unwrap()
        .iter()
        .filter(|event| wanted(event))
        .count()
}

fn endings_with_change(world: &World, run: &str) -> usize {
    count_events(world, run, |event| {
        matches!(event, Event::Ending { change_id: Some(_) })
    })
}

pub(crate) async fn approval_wait(
    events: &mut futures::channel::mpsc::UnboundedReceiver<(String, LandingEvent)>,
) -> String {
    wait_for_event(events, |_, event| {
        matches!(event, LandingEvent::Waiting { reason, .. } if reason.starts_with("waiting for approval"))
    })
    .await
    .0
}

/// The text of each `definitions/` task file whose goal is `goal`, at `main`.
fn files_with_goal(world: &World, goal: &str) -> Vec<String> {
    git(
        &world.repo,
        &[
            "ls-tree",
            "-r",
            "--name-only",
            MAIN_BRANCH,
            "--",
            "definitions/tasks",
        ],
    )
    .lines()
    .map(|path| git(&world.repo, &["show", &format!("{MAIN_BRANCH}:{path}")]))
    .filter(|text| text.contains(&format!("goal = \"{goal}\"")))
    .collect()
}

// PRD 6: a run-end run's batches are staged as its nodes finish, with nothing landed, and land as
// one change at its success end, once (a second `before_end` finds it landed); a run that fails
// lands nothing.
#[gpui::test]
async fn a_run_end_run_lands_once_at_success_and_nothing_after_a_failure(cx: &mut TestAppContext) {
    let mut world = World::holding_ends(cx, Approval::Hook);
    script(&mut world, "Write the user docs");
    let before = main_head(&world);
    let run = world.add_scripted_run(run_end_definition());

    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
    assert_eq!(main_head(&world), before, "nothing lands per step");
    assert!(open_changes(&world, &run).is_empty());
    let events = world.runtime.events(&run).unwrap().to_vec();
    for node in ["plan", "refine", "write"] {
        let position = |wanted: &dyn Fn(&Event) -> bool| events.iter().position(wanted).unwrap();
        let staged = position(
            &|event| matches!(event, Event::GraphEditsStaged { key, .. } if key.node == node),
        );
        let finished =
            position(&|event| matches!(event, Event::NodeFinished { key, .. } if key.node == node));
        assert!(staged < finished, "{node}");
    }
    let staged = world.state(&run).graph_edits;
    let api = staged["plan"].created["api"].clone();
    let docs = staged["refine"].created["docs"].clone();

    let landed = world.before_end(&run, cx).await;
    assert_eq!(landed, Ok(()));
    world.record_endings();
    assert_eq!(commits_since(&world, &before), "1");
    let message = git(&world.repo, &["log", "-1", "--format=%B", MAIN_BRANCH]);
    assert!(message.contains(&format!("Bongos-Run: {run}")), "{message}");
    assert!(message.contains("Bongos-Step: write"), "{message}");
    let api_file = file_at_main(&world.repo, API).expect("the created task landed");
    assert!(api_file.contains(&format!("id = \"{api}\"")), "{api_file}");
    let docs_file = file_at_main(&world.repo, DOCS).expect("created under @api");
    assert!(
        docs_file.contains(&format!("id = \"{docs}\"")),
        "{docs_file}"
    );
    assert!(docs_file.contains("goal = \"Write the user docs\""));
    assert!(endings_with_change(&world, &run) == 1);

    // Idempotent by run: asked again, it finds the change landed and lands nothing more.
    let head = main_head(&world);
    assert_eq!(world.before_end(&run, cx).await, Ok(()));
    world.record_endings();
    assert_eq!(main_head(&world), head);
    assert_eq!(endings_with_change(&world, &run), 1);
    world.settle_end(&run, Ok(()));
    assert_eq!(ended(&world, &run), Some(EndState::Succeeded));
    assert_eq!(world.state(&run).ending, None);
    assert!(open_changes(&world, &run).is_empty());

    // A run whose last node fails ends Failed: never held at a succeeded end, nothing lands.
    world.runtime.runner_mut().fail("write", 3);
    let failing = world.add_scripted_run(run_end_definition());
    assert!(world.drive_to_end(cx).await.is_empty());
    assert_eq!(ended(&world, &failing), Some(EndState::Failed));
    assert_eq!(world.state(&failing).ending, None);
    assert_eq!(main_head(&world), head);
    assert!(open_changes(&world, &failing).is_empty());
}

// A landing that waits for a person keeps the run Waiting on you with the landing's reason; it
// holds no run slot or session, so a fourth hand-started run starts. A person abandoning the
// change fails the run at its last node.
#[gpui::test]
async fn a_run_end_landing_waiting_for_a_person_parks_the_run_and_a_fourth_run_starts(
    cx: &mut TestAppContext,
) {
    let mut world = World::holding_ends(cx, Approval::Person);
    script(&mut world, "Write the user docs");
    let mut events = world.repo.landing_events();
    let mut waiting = Vec::new();
    for _ in 0..3 {
        let run = world.add_scripted_run(run_end_definition());
        assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
        let landing = world.before_end(&run, cx);
        let change_id = approval_wait(&mut events).await;
        waiting.push((run, landing, change_id));
    }
    world.record_endings();
    for _ in 0..5 {
        world.runtime.tick();
    }

    let pending = world.sink.pending();
    for (run, _, change_id) in &waiting {
        let state = world.state(run);
        assert_eq!(state.ending, Some(Some(change_id.clone())));
        assert_eq!(RunStatus::of(&state), RunStatus::WaitingOnYou);
        assert_eq!(
            bongos_workflow::present::gates::reasons(&state),
            [RUN_END_LANDING]
        );
        assert!(!world.runtime.is_queued(run));
        let line = cx.update(|cx| LandingStatus(pending.clone()).status(run, &write_key(), cx));
        assert_eq!(line.unwrap().line, approval_wait_line(PROJECT_TITLE));
    }
    assert_eq!(world.runtime.sessions_in_flight(), 0);
    // The run's own reason says it; the `graph` source does not repeat it.
    assert!(
        cx.update(|cx| GraphNeedsYou(pending.clone()).needs_you(cx))
            .is_empty()
    );

    let fourth = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "set", "task": "c", "goal": "Goal c, now" }] }),
    );
    world.runtime.tick();
    assert!(
        world
            .runtime
            .runner()
            .started
            .iter()
            .any(|(run, _)| *run == fourth),
        "the waiting runs hold no run slot"
    );

    let (run, landing, change_id) = waiting.pop().unwrap();
    cx.update(|cx| world.repo.abandon(&change_id, cx))
        .await
        .unwrap();
    let landed = landing.await;
    assert_eq!(
        landed,
        Err(crate::edits::landing_abandoned_by(
            &crate::edits::person_name()
        ))
    );
    world.settle_end(&run, landed);
    let state = world.state(&run);
    let (end, failure) = state.ended.clone().unwrap();
    assert_eq!(end, EndState::Failed);
    let failure = failure.unwrap();
    assert_eq!(failure.reason, FailureReason::GraphEditRefused);
    assert_eq!(failure.node, Some(write_key()));
    assert!(
        failure.detail.starts_with(RUN_END_FAILED_PREFIX),
        "{}",
        failure.detail
    );
    assert_eq!(state.ending, None);
}

// A restart while the landing waits: the run is loaded held, never queued or executing, and with
// no `Ended`; the engine re-enters `before_end`, which re-awaits the same change (the only one
// listed) instead of making another, and only its landing ends the run.
#[gpui::test]
async fn a_restart_while_the_run_end_landing_waits_re_awaits_the_same_change(
    cx: &mut TestAppContext,
) {
    let mut world = World::holding_ends(cx, Approval::ClosedHook);
    script(&mut world, "Write the user docs");
    let before = main_head(&world);
    let mut events = world.repo.landing_events();
    let run = world.add_scripted_run(run_end_definition());
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
    let landing = world.before_end(&run, cx);
    let change_id = approval_wait(&mut events).await;
    world.record_endings();
    drop(landing);

    world.restart();
    assert!(!world.runtime.is_queued(&run));
    assert_eq!(world.runtime.take_settling(), std::slice::from_ref(&run));
    for _ in 0..5 {
        world.runtime.tick();
    }
    assert!(world.runtime.runner().started.is_empty(), "never executing");
    let state = world.state(&run);
    assert_eq!(state.ending, Some(Some(change_id.clone())));
    assert_eq!(state.ended, None);
    assert!(state.interrupted.is_empty());
    assert_eq!(RunStatus::of(&state), RunStatus::WaitingOnYou);
    let listed = world.repo.changes(&ChangeFilter::default()).unwrap();
    assert_eq!(
        listed
            .iter()
            .map(|row| (row.change_id.clone(), row.state))
            .collect::<Vec<_>>(),
        [(change_id.clone(), ChangeState::Requested)]
    );

    world.open_hook();
    let landed = world.before_end(&run, cx).await;
    assert_eq!(landed, Ok(()));
    world.record_endings();
    assert_eq!(endings_with_change(&world, &run), 1, "no second change");
    assert_eq!(commits_since(&world, &before), "1");
    let message = git(&world.repo, &["log", "-1", "--format=%B", MAIN_BRANCH]);
    assert!(
        message.contains(&format!("Bongos-Change: {change_id}")),
        "{message}"
    );
    assert_eq!(world.state(&run).ended, None, "only the engine ends it");
    world.settle_end(&run, Ok(()));
    assert_eq!(ended(&world, &run), Some(EndState::Succeeded));
}

// A quit while the landing waits appends no `Interrupted`: the run has no process. The next load
// replays it from its `Ending` as Waiting on you, "landing".
#[gpui::test]
async fn a_quit_while_the_run_end_landing_waits_interrupts_nothing(cx: &mut TestAppContext) {
    let mut world = World::holding_ends(cx, Approval::ClosedHook);
    script(&mut world, "Write the user docs");
    let mut events = world.repo.landing_events();
    let run = world.add_scripted_run(run_end_definition());
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
    let landing = world.before_end(&run, cx);
    approval_wait(&mut events).await;
    world.record_endings();

    world.runtime.quit();
    drop(landing);
    assert_eq!(
        count_events(&world, &run, |event| matches!(
            event,
            Event::Interrupted { .. }
        )),
        0
    );

    world.restart();
    let state = world.state(&run);
    assert!(state.interrupted.is_empty());
    assert_eq!(RunStatus::of(&state), RunStatus::WaitingOnYou);
    assert_eq!(
        bongos_workflow::present::gates::reasons(&state),
        [RUN_END_LANDING]
    );
    assert!(RUN_END_LANDING.starts_with("landing"));
    assert!(!world.runtime.is_queued(&run));
}

/// A landing check that refuses the first change it sees and passes the rest, keeping the text of
/// the created `api` task in each change it checked.
struct RefuseFirst(Mutex<Vec<String>>);

impl LandingCheck for RefuseFirst {
    fn name(&self) -> &str {
        "first-no"
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::BeforeQueue
    }

    fn run(&self, input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        let api =
            std::fs::read_to_string(input.root.join("definitions").join(API)).unwrap_or_default();
        let mut seen = self.0.lock().unwrap();
        seen.push(api);
        let outcome = if seen.len() == 1 {
            CheckOutcome::fail("not this time")
        } else {
            CheckOutcome::Pass
        };
        async move { outcome }.boxed()
    }
}

// A refused landing is abandoned and fails the run at its last node; a retry step reruns only
// that node, and the rebuilt change holds every node's edits, each created task exactly once,
// with the ids later nodes used and the same todo ids as the first change.
#[gpui::test]
async fn a_refused_run_end_landing_then_a_retry_step_lands_every_nodes_edits_once(
    cx: &mut TestAppContext,
) {
    let mut world = World::holding_ends(cx, Approval::Hook);
    let check = Arc::new(RefuseFirst(Mutex::new(Vec::new())));
    world.repo.add_landing_check(check.clone());
    script(&mut world, "Write the user docs");
    let before = main_head(&world);
    let run = world.add_scripted_run(run_end_definition());
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
    let staged = world.state(&run).graph_edits;
    let api = staged["plan"].created["api"].clone();
    let docs = staged["refine"].created["docs"].clone();

    let landed = world.before_end(&run, cx).await;
    let cause = landed.clone().unwrap_err();
    assert!(cause.contains("not this time"), "{cause}");
    world.settle_end(&run, landed);
    let state = world.state(&run);
    let (end, failure) = state.ended.clone().unwrap();
    assert_eq!(end, EndState::Failed);
    assert_eq!(failure.unwrap().node, Some(write_key()));
    assert_eq!(main_head(&world), before);
    assert!(open_changes(&world, &run).is_empty(), "abandoned");
    let first_change = state.ending_changes[0].clone();
    assert_eq!(
        world.repo.change(&first_change).unwrap().unwrap().state,
        ChangeState::Abandoned
    );

    // `workflow: retry step` reruns the last node, with new edits of its own.
    let keys = bongos_workflow_model::scheduler::retry_set(
        &run_end_definition(),
        &state,
        &bongos_workflow_model::Limits::default(),
    );
    assert_eq!(keys, [write_key()]);
    world
        .runtime
        .runner_mut()
        .script("write", write_edits("Write the final docs"));
    world.runtime.rerun(&run, write_key()).unwrap();
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
    let started = |node: &str| {
        world
            .runtime
            .runner()
            .started
            .iter()
            .filter(|(_, key)| key.node == node)
            .count()
    };
    assert_eq!(
        (started("plan"), started("refine"), started("write")),
        (1, 1, 2)
    );

    assert_eq!(world.before_end(&run, cx).await, Ok(()));
    world.record_endings();
    world.settle_end(&run, Ok(()));
    assert_eq!(ended(&world, &run), Some(EndState::Succeeded));
    assert_eq!(commits_since(&world, &before), "1");
    let api_files = files_with_goal(&world, "Design the API");
    assert_eq!(api_files.len(), 1, "created once");
    assert!(api_files[0].contains(&format!("id = \"{api}\"")));
    let docs_file = file_at_main(&world.repo, DOCS).expect("docs under the same api");
    assert!(
        docs_file.contains(&format!("id = \"{docs}\"")),
        "{docs_file}"
    );
    assert!(
        docs_file.contains("goal = \"Write the final docs\""),
        "the latest try's edits: {docs_file}"
    );
    assert!(files_with_goal(&world, "Write the user docs").is_empty());
    assert!(
        file_at_main(&world.repo, "tasks/run/tasks/a/task.toml")
            .unwrap()
            .contains("Goal a, after the replan")
    );
    // The rebuilt change wrote the created task with the same todo ids.
    let seen = check.0.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(seen[0].contains("[[todos]]"), "{}", seen[0]);
    assert_eq!(seen[0], seen[1]);
    assert_eq!(seen[1].trim_end(), api_files[0].trim_end());
}

// A run-end run whose nodes wrote no batch ends at once: no change is made.
#[gpui::test]
async fn a_run_end_run_with_no_batch_ends_at_once(cx: &mut TestAppContext) {
    let mut world = World::holding_ends(cx, Approval::Hook);
    world
        .runtime
        .runner_mut()
        .script("plan", json!({ "summary": "nothing to change" }));
    let before = main_head(&world);
    let run = world.add_scripted_run(run_end_without_edits());
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));

    let landed = world.before_end(&run, cx).await;
    assert_eq!(landed, Ok(()));
    world.record_endings();
    world.settle_end(&run, landed);
    assert_eq!(ended(&world, &run), Some(EndState::Succeeded));
    assert_eq!(main_head(&world), before);
    assert_eq!(endings_with_change(&world, &run), 0);
    assert!(
        world
            .repo
            .changes(&ChangeFilter::default())
            .unwrap()
            .is_empty()
    );
}

// Concurrent callers: two `before_end`s of one run share one landing, so one change lands once.
#[gpui::test]
async fn two_before_ends_of_one_run_land_one_change_once(cx: &mut TestAppContext) {
    let mut world = World::holding_ends(cx, Approval::Hook);
    script(&mut world, "Write the user docs");
    let before = main_head(&world);
    let run = world.add_scripted_run(run_end_definition());
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));

    let first = world.before_end(&run, cx);
    let second = world.before_end(&run, cx);
    assert_eq!(first.await, Ok(()));
    assert_eq!(second.await, Ok(()));
    world.record_endings();
    assert_eq!(endings_with_change(&world, &run), 1);
    assert_eq!(commits_since(&world, &before), "1");
    assert_eq!(files_with_goal(&world, "Design the API").len(), 1);
}

// `workflow: restart` while the run-end landing waits for approval: the earlier attempt's change
// is abandoned, and when the new attempt reaches its end exactly one change lands, holding the new
// attempt's edits, recorded on the new attempt, and the run settles.
#[gpui::test]
async fn a_workflow_restart_while_the_run_end_landing_waits_lands_the_new_attempt_once(
    cx: &mut TestAppContext,
) {
    let mut world = World::holding_ends(cx, Approval::ClosedHook);
    script(&mut world, "Write the user docs");
    let before = main_head(&world);
    let mut events = world.repo.landing_events();
    let run = world.add_scripted_run(run_end_definition());
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
    let old = world.before_end_of(&run, 1, cx);
    let old_change = approval_wait(&mut events).await;
    world.record_endings();

    world.restart_run(&run, 2, cx);
    script(&mut world, "Write the final docs");
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
    world.open_hook();
    let new = world.before_end_of(&run, 2, cx);
    assert_eq!(new.await, Ok(()));
    assert_eq!(
        old.await,
        Err(bongos_project_repo::LANDING_ABANDONED.to_string())
    );
    world.record_endings();

    assert_eq!(
        commits_since(&world, &before),
        "1",
        "exactly one change landed"
    );
    assert_eq!(
        world.repo.change(&old_change).unwrap().unwrap().state,
        ChangeState::Abandoned
    );
    let state = world.state(&run);
    assert_eq!(state.ending_changes.len(), 1);
    assert_ne!(state.ending_changes[0], old_change);
    let message = git(&world.repo, &["log", "-1", "--format=%B", MAIN_BRANCH]);
    assert!(
        message.contains(&format!("Bongos-Change: {}", state.ending_changes[0])),
        "{message}"
    );
    assert_eq!(files_with_goal(&world, "Design the API").len(), 1);
    assert!(files_with_goal(&world, "Write the user docs").is_empty());
    let docs = file_at_main(&world.repo, DOCS).expect("the new attempt's docs landed");
    assert!(docs.contains("goal = \"Write the final docs\""), "{docs}");
    assert!(open_changes(&world, &run).is_empty());
    world.settle_end(&run, Ok(()));
    assert_eq!(ended(&world, &run), Some(EndState::Succeeded));
}

// A run stopped while its run-end change is built lands nothing: stopped before `Ending` is
// recorded, the change is abandoned unrecorded; stopped after it is recorded but before its
// landing is asked for, the recorded change is abandoned unlanded.
#[gpui::test]
async fn a_run_stopped_while_its_run_end_change_is_built_lands_nothing(cx: &mut TestAppContext) {
    let mut world = World::holding_ends(cx, Approval::Hook);
    script(&mut world, "Write the user docs");
    let before = main_head(&world);

    let run = world.add_scripted_run(run_end_definition());
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
    world.current_checks.set(0);
    assert_eq!(
        world.before_end(&run, cx).await,
        Err(RUN_END_STOPPED.to_string())
    );
    world.record_endings();
    assert_eq!(endings_with_change(&world, &run), 0, "never recorded");
    assert!(open_changes(&world, &run).is_empty(), "abandoned");
    assert_eq!(main_head(&world), before);

    let second = world.add_scripted_run(run_end_definition());
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&second));
    world.current_checks.set(1);
    assert_eq!(
        world.before_end(&second, cx).await,
        Err(RUN_END_STOPPED.to_string())
    );
    world.record_endings();
    assert_eq!(endings_with_change(&world, &second), 1);
    let change = world.state(&second).ending_changes[0].clone();
    assert_eq!(
        world.repo.change(&change).unwrap().unwrap().state,
        ChangeState::Abandoned
    );
    assert!(open_changes(&world, &second).is_empty());
    assert_eq!(main_head(&world), before, "nothing landed");
}

// Staging follows the engine's word, not only `land_at`: a run whose earlier key was staged (as a
// rebalancer's verify run is with no `land_at = "run-end"`) checks its next batch on top of it,
// with the ids its creates got.
#[gpui::test]
async fn a_run_staged_by_the_engine_checks_each_batch_after_the_earlier_ones(
    cx: &mut TestAppContext,
) {
    let mut world = World::new(cx, Approval::Hook);
    script(&mut world, "Write the user docs");
    let mut definition = run_end_definition();
    definition.graph_edits.as_mut().unwrap().land_at =
        bongos_workflow_model::definition::LandAt::Step;
    let run = world.add_scripted_run(definition);

    let plan = world.tick_to_submissions();
    assert_eq!(plan.len(), 1);
    assert!(plan[0].earlier.is_empty());
    let plan_batch = plan[0].batch.clone();
    let created: std::collections::BTreeMap<String, String> =
        [("api".to_string(), "id-api".to_string())].into();
    world.end(
        &run,
        &plan[0].key,
        GraphEditReceipt::Staged {
            project: PROJECT_ID.to_string(),
            created,
        },
    );

    let refine = world.tick_to_submissions();
    assert_eq!(refine.len(), 1);
    assert_eq!(refine[0].key.node, "refine");
    assert_eq!(refine[0].earlier, [plan_batch]);
    assert_eq!(
        refine[0].refs.get("api").map(String::as_str),
        Some("id-api")
    );
}

/// An in-queue landing check, which runs while its change holds the landing lock: it tells the
/// test when it starts and passes once the test lets it go.
struct HoldInQueue {
    started: Mutex<Option<oneshot::Sender<()>>>,
    release: Mutex<Option<oneshot::Receiver<()>>>,
}

impl LandingCheck for HoldInQueue {
    fn name(&self) -> &str {
        "hold-in-queue"
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::InQueue
    }

    fn run(&self, _input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        if let Some(started) = self.started.lock().unwrap().take() {
            started.send(()).ok();
        }
        let release = self.release.lock().unwrap().take();
        async move {
            if let Some(release) = release {
                release.await.ok();
            }
            CheckOutcome::Pass
        }
        .boxed()
    }
}

/// Adds a [`HoldInQueue`] check to the world's project: the receiver of its start and the sender
/// that lets it pass.
fn hold_in_queue(world: &World) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
    let (started, on_start) = oneshot::channel();
    let (let_go, release) = oneshot::channel();
    world.repo.add_landing_check(Arc::new(HoldInQueue {
        started: Mutex::new(Some(started)),
        release: Mutex::new(Some(release)),
    }));
    (on_start, let_go)
}

fn change_state(world: &World, change_id: &str) -> ChangeState {
    world.repo.change(change_id).unwrap().unwrap().state
}

/// Makes a working copy of `run`'s end as `before_end` does, without asking it to land: what a
/// quit, crash or handover leaves between making the change and landing it.
fn unlanded_copy(world: &World, run: &str) -> String {
    let author = crate::edits::workflow_author("replanner", run, "write");
    futures::executor::block_on(crate::edits::working_copy(
        &world.repo,
        run,
        "write",
        &author,
        now(),
    ))
    .unwrap()
    .change_id
}

// 46's record, not a trailer: a restart after the change landed but before the run's `Ended`
// re-enters `before_end`, which finds the change landed (path (a)) and lands nothing again.
#[gpui::test]
async fn a_restart_after_the_landing_but_before_ended_lands_nothing_again(cx: &mut TestAppContext) {
    let mut world = World::holding_ends(cx, Approval::Hook);
    script(&mut world, "Write the user docs");
    let before = main_head(&world);
    let run = world.add_scripted_run(run_end_definition());
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
    assert_eq!(world.before_end(&run, cx).await, Ok(()));
    world.record_endings();
    let change = world.state(&run).ending_changes[0].clone();
    assert_eq!(change_state(&world, &change), ChangeState::Landed);

    // The process quits before the engine appends `Ended`.
    world.restart();
    assert_eq!(world.runtime.take_settling(), std::slice::from_ref(&run));
    let state = world.state(&run);
    assert_eq!(state.ending, Some(Some(change.clone())));
    assert_eq!(state.ended, None);
    assert_eq!(world.before_end(&run, cx).await, Ok(()));
    world.record_endings();
    assert_eq!(commits_since(&world, &before), "1", "landed once");
    assert_eq!(endings_with_change(&world, &run), 1, "no second change");
    assert!(
        world
            .repo
            .changes(&ChangeFilter::default())
            .unwrap()
            .is_empty()
    );
    world.settle_end(&run, Ok(()));
    assert_eq!(ended(&world, &run), Some(EndState::Succeeded));
}

// A run interrupted between making its run-end change and landing it: on reload the change its
// `Ending` names (open, never asked to land) and one never recorded are both abandoned, and one
// rebuilt change lands, so two working copies never exist.
#[gpui::test]
async fn a_run_interrupted_between_making_its_change_and_landing_it_lands_one_rebuilt_change(
    cx: &mut TestAppContext,
) {
    let mut world = World::holding_ends(cx, Approval::Hook);
    script(&mut world, "Write the user docs");
    let before = main_head(&world);
    let run = world.add_scripted_run(run_end_definition());
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
    world.runtime.begin_ending(&run).unwrap();
    let recorded = unlanded_copy(&world, &run);
    world.runtime.record_ending(&run, &recorded).unwrap();
    // A second crash, after making another copy and before recording it.
    let unrecorded = unlanded_copy(&world, &run);
    assert_eq!(open_changes(&world, &run).len(), 2);

    world.restart();
    assert_eq!(world.runtime.take_settling(), std::slice::from_ref(&run));
    assert_eq!(world.before_end(&run, cx).await, Ok(()));
    world.record_endings();

    assert_eq!(change_state(&world, &recorded), ChangeState::Abandoned);
    assert_eq!(change_state(&world, &unrecorded), ChangeState::Abandoned);
    assert!(
        open_changes(&world, &run).is_empty(),
        "no working copy left"
    );
    assert_eq!(commits_since(&world, &before), "1");
    let state = world.state(&run);
    assert_eq!(state.ending_changes.len(), 2);
    let rebuilt = state.ending_changes[1].clone();
    assert_eq!(change_state(&world, &rebuilt), ChangeState::Landed);
    let landed: Vec<_> = world
        .repo
        .changes(&ChangeFilter {
            state: Some(ChangeState::Landed),
            ..ChangeFilter::default()
        })
        .unwrap();
    assert_eq!(landed.len(), 1);
    assert_eq!(files_with_goal(&world, "Design the API").len(), 1);
    world.settle_end(&run, Ok(()));
    assert_eq!(ended(&world, &run), Some(EndState::Succeeded));
}

// Master moved so that an earlier node's batch no longer applies (the task it removes was
// started): the rebuild fails naming that node, a retry step fails the same way, and only
// `workflow: restart`, which reruns every node on the new master, lands.
#[gpui::test]
async fn an_earlier_nodes_batch_that_no_longer_applies_fails_naming_it_and_a_restart_recovers(
    cx: &mut TestAppContext,
) {
    let mut world = World::holding_ends(cx, Approval::Hook);
    let scripted = |world: &mut World, plan: Value| {
        let runner = world.runtime.runner_mut();
        runner.script("plan", plan);
        runner.script(
            "refine",
            json!({ "edits": { "ops": [
                { "op": "create", "ref": "docs", "parent": RUN_TASK, "goal": "Write the docs" },
            ]}}),
        );
        runner.script("write", write_edits("Write the user docs"));
    };
    scripted(
        &mut world,
        json!({ "edits": { "ops": [{ "op": "remove", "task": "c" }] } }),
    );
    let before = main_head(&world);
    let run = world.add_scripted_run(run_end_definition());
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
    mark_started(&world.repo, "c");

    let landed = world.before_end(&run, cx).await;
    let cause = landed.clone().unwrap_err();
    assert!(
        cause.starts_with("graph edits of node plan no longer apply: "),
        "{cause}"
    );
    assert!(
        cause.ends_with("; workflow: restart re-runs every node"),
        "{cause}"
    );
    world.settle_end(&run, landed);
    assert_eq!(ended(&world, &run), Some(EndState::Failed));
    assert!(open_changes(&world, &run).is_empty());

    // `workflow: retry step` reruns the last node, whose batch is checked on top of the earlier
    // ones: it fails the same way, naming the same node.
    world.runtime.rerun(&run, write_key()).unwrap();
    assert!(world.drive_to_end(cx).await.is_empty());
    assert_eq!(ended(&world, &run), Some(EndState::Failed));
    let failure = world
        .state(&run)
        .last_finish(&write_key())
        .and_then(|finished| finished.failure.clone())
        .unwrap();
    assert_eq!(failure.reason, FailureReason::GraphEditRefused);
    assert_eq!(failure.detail, format!("graph edit refused: {cause}"));
    assert_eq!(main_head(&world), before);

    // `workflow: restart` reruns every node on the current master, and lands.
    world.restart_run(&run, 2, cx);
    scripted(
        &mut world,
        json!({ "edits": { "ops": [{ "op": "set", "task": "b", "goal": "Goal b, later" }] } }),
    );
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
    assert_eq!(world.before_end_of(&run, 2, cx).await, Ok(()));
    world.record_endings();
    assert_eq!(commits_since(&world, &before), "1");
    assert!(
        file_at_main(&world.repo, "tasks/run/tasks/b/task.toml")
            .unwrap()
            .contains("Goal b, later")
    );
    assert!(file_at_main(&world.repo, "tasks/run/tasks/c/task.toml").is_some());
}

// `project: abandon` by a person while the landing waits fails the run with "landing abandoned by
// <person>"; a retry step reaches the end again and its rebuilt change asks again.
#[gpui::test]
async fn a_person_abandoning_the_change_while_it_waits_fails_the_run_and_a_retry_asks_again(
    cx: &mut TestAppContext,
) {
    let mut world = World::holding_ends(cx, Approval::Person);
    script(&mut world, "Write the user docs");
    let before = main_head(&world);
    let mut events = world.repo.landing_events();
    let run = world.add_scripted_run(run_end_definition());
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
    let landing = world.before_end(&run, cx);
    let first = approval_wait(&mut events).await;
    world.record_endings();

    cx.update(|cx| world.repo.abandon(&first, cx))
        .await
        .unwrap();
    let landed = landing.await;
    let cause = crate::edits::landing_abandoned_by(&crate::edits::person_name());
    assert_eq!(landed, Err(cause.clone()));
    world.settle_end(&run, landed);
    let (end, failure) = world.state(&run).ended.unwrap();
    assert_eq!(end, EndState::Failed);
    let failure = failure.unwrap();
    assert_eq!(failure.node, Some(write_key()));
    assert_eq!(failure.detail, format!("{RUN_END_FAILED_PREFIX}: {cause}"));

    world.runtime.rerun(&run, write_key()).unwrap();
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
    let _landing = world.before_end(&run, cx);
    let second = approval_wait(&mut events).await;
    world.record_endings();
    assert_ne!(second, first, "a rebuilt change");
    assert_eq!(change_state(&world, &second), ChangeState::Requested);
    assert_eq!(open_changes(&world, &run), std::slice::from_ref(&second));
    assert_eq!(world.state(&run).ending, Some(Some(second)));
    assert_eq!(main_head(&world), before);
}

// `workflow: cancel` while the landing waits for approval abandons the change: nothing lands (the
// engine then ends the run Cancelled). A cancel once the change holds the landing lock cannot
// abandon it: the landing goes on, and the change lands once (the engine then ends the run
// Succeeded with its note).
#[gpui::test]
async fn a_cancel_while_waiting_abandons_and_one_after_the_landing_lock_lands_once(
    cx: &mut TestAppContext,
) {
    let mut world = World::holding_ends(cx, Approval::ClosedHook);
    script(&mut world, "Write the user docs");
    let before = main_head(&world);
    let mut events = world.repo.landing_events();
    let run = world.add_scripted_run(run_end_definition());
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
    let landing = world.before_end(&run, cx);
    let waiting = approval_wait(&mut events).await;
    world.record_endings();
    let sink = world.sink.clone();
    cx.update(|cx| sink.run_stopped(&run, cx));
    assert_eq!(
        landing.await,
        Err(bongos_project_repo::LANDING_ABANDONED.to_string())
    );
    assert_eq!(change_state(&world, &waiting), ChangeState::Abandoned);
    assert!(open_changes(&world, &run).is_empty());
    assert_eq!(main_head(&world), before);

    // A second run, whose change is under the landing lock when the cancel comes.
    world.open_hook();
    let (on_start, let_go) = hold_in_queue(&world);
    let locked = world.add_scripted_run(run_end_definition());
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&locked));
    let landing = world.before_end(&locked, cx);
    on_start.await.unwrap();
    world.record_endings();
    let change = world.state(&locked).ending_changes[0].clone();
    let refused = cx.update(|cx| world.repo.abandon(&change, cx)).await;
    assert!(
        matches!(refused, Err(bongos_project_repo::AbandonRefused::Landing)),
        "{refused:?}"
    );
    cx.update(|cx| sink.run_stopped(&locked, cx));
    let_go.send(()).unwrap();
    assert_eq!(landing.await, Ok(()));
    assert_eq!(change_state(&world, &change), ChangeState::Landed);
    assert_eq!(commits_since(&world, &before), "1", "landed once");
}

// 48's handover of a run waiting at its end: it is handed over, never marked interrupted; the
// window drops its landing without touching the change, and the host re-enters `before_end` and
// lands the same change once.
#[gpui::test]
async fn a_handed_over_ending_run_is_never_interrupted_and_the_host_lands_its_change_once(
    cx: &mut TestAppContext,
) {
    const HOST_PID: u32 = 4242;
    let mut world = World::holding_ends(cx, Approval::ClosedHook);
    script(&mut world, "Write the user docs");
    let before = main_head(&world);
    let mut events = world.repo.landing_events();
    let run = world.add_scripted_run(run_end_definition());
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
    let window = world.before_end(&run, cx);
    let change = approval_wait(&mut events).await;
    world.record_endings();

    world.hand_over(&run, HOST_PID, cx);
    assert_eq!(window.await, Err(RUN_END_HANDED_OVER.to_string()));
    // The window's landing is gone (in the app it is in another process): its dropped `land`
    // runs no more.
    cx.run_until_parked();
    assert!(!world.repo.landing_in_process(&change));
    assert_eq!(
        change_state(&world, &change),
        ChangeState::Requested,
        "the window left the change alone"
    );
    let log = world.runtime.events(&run).unwrap().to_vec();
    let ending = log
        .iter()
        .rposition(|event| matches!(event, Event::Ending { .. }))
        .unwrap();
    let handed = log
        .iter()
        .position(|event| *event == Event::HandedOver { to_pid: HOST_PID })
        .unwrap();
    assert!(ending < handed);
    assert!(
        !log.iter()
            .any(|event| matches!(event, Event::Interrupted { .. }))
    );

    // The host parks it, never queued or executing, and re-enters the landing.
    assert_eq!(world.runtime.take_settling(), std::slice::from_ref(&run));
    assert!(!world.runtime.is_queued(&run));
    let state = world.state(&run);
    assert!(state.interrupted.is_empty());
    assert_eq!(state.ending, Some(Some(change.clone())));
    assert_eq!(RunStatus::of(&state), RunStatus::WaitingOnYou);
    world.open_hook();
    assert_eq!(world.before_end(&run, cx).await, Ok(()));
    world.record_endings();
    assert!(world.runtime.runner().started.is_empty(), "never executing");
    assert_eq!(endings_with_change(&world, &run), 1, "the same change");
    assert_eq!(change_state(&world, &change), ChangeState::Landed);
    assert_eq!(commits_since(&world, &before), "1");
    world.settle_end(&run, Ok(()));
    assert_eq!(ended(&world, &run), Some(EndState::Succeeded));
}

// A restart while the earlier attempt's change holds the landing lock: the stop cannot abandon it
// and it lands. The new attempt then fails clearly instead of building a second change on top,
// also when asked again; only another restart lands.
#[gpui::test]
async fn a_new_attempt_fails_clearly_when_the_stopped_attempts_change_landed(
    cx: &mut TestAppContext,
) {
    let mut world = World::holding_ends(cx, Approval::Hook);
    script(&mut world, "Write the user docs");
    let before = main_head(&world);
    let (on_start, let_go) = hold_in_queue(&world);
    let run = world.add_scripted_run(run_end_definition());
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
    let old = world.before_end_of(&run, 1, cx);
    on_start.await.unwrap();
    world.record_endings();
    let old_change = world.state(&run).ending_changes[0].clone();

    world.restart_run(&run, 2, cx);
    script(&mut world, "Write the final docs");
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
    let new = world.before_end_of(&run, 2, cx);
    let_go.send(()).unwrap();
    assert_eq!(old.await, Ok(()));
    let cause = new.await.unwrap_err();
    assert!(
        cause.contains(&format!(
            "landed as change {old_change} after it was stopped"
        )),
        "{cause}"
    );
    assert!(
        cause.ends_with("workflow: restart re-runs every node"),
        "{cause}"
    );
    assert_eq!(world.before_end_of(&run, 2, cx).await, Err(cause));
    world.record_endings();
    assert_eq!(commits_since(&world, &before), "1", "no second change");
    assert_eq!(endings_with_change(&world, &run), 0);
    assert!(open_changes(&world, &run).is_empty());
}

// A node retried after the run's change landed (its settlement failed later): its new edits
// cannot join the landed change, and the run is told so, naming the node, instead of losing them.
#[gpui::test]
async fn a_batch_retried_after_the_change_landed_is_reported_not_dropped(cx: &mut TestAppContext) {
    // Retitles only, so the earlier batches still apply on the master that holds them.
    let mut world = World::holding_ends(cx, Approval::Hook);
    let retitle = |task: &str, goal: &str| json!({ "edits": { "ops": [{ "op": "set", "task": task, "goal": goal }] } });
    let runner = world.runtime.runner_mut();
    runner.script("plan", retitle("a", "Goal a, planned"));
    runner.script("refine", retitle("b", "Goal b, refined"));
    runner.script("write", retitle("c", "Goal c, written"));
    let run = world.add_scripted_run(run_end_definition());
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
    assert_eq!(world.before_end(&run, cx).await, Ok(()));
    world.record_endings();
    // Asked again with the same batches, it finds them landed.
    assert_eq!(world.before_end(&run, cx).await, Ok(()));
    world.settle_end(&run, Err("the final merge failed".to_string()));
    let head = main_head(&world);

    world
        .runtime
        .runner_mut()
        .script("write", retitle("c", "Goal c, written again"));
    world.runtime.rerun(&run, write_key()).unwrap();
    assert_eq!(world.drive_to_end(cx).await, std::slice::from_ref(&run));
    let cause = world.before_end(&run, cx).await.unwrap_err();
    assert!(
        cause.starts_with("graph edits of node write came after the run's graph edits landed"),
        "{cause}"
    );
    assert_eq!(main_head(&world), head, "nothing lands again");
    assert!(
        file_at_main(&world.repo, "tasks/run/tasks/c/task.toml")
            .unwrap()
            .contains("Goal c, written\"")
    );
}
