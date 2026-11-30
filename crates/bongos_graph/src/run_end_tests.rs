//! Graph edits of a run that lands at its end (`land_at = "run-end"`), through [`GraphEdits`]
//! into a real project repository in a temporary directory, for runs of the engine runtime over
//! the scripted runner, settled as the engine settles them: every node's batch is staged with its
//! ids and lands as one change at the success end, once, and nothing lands after a failure; a
//! landing that waits for a person keeps the run Waiting on you with no run slot; a restart and a
//! quit while it waits re-enter the landing of the same change; a refused landing fails the run
//! at its last node and a retry step lands every node's edits once, with the ids later nodes
//! used and the same todo ids; a run that staged nothing ends at once.

use std::sync::{Arc, Mutex};

use bongos_project_repo::{
    ChangeFilter, ChangeState, CheckInput, CheckOutcome, CheckPhase, LandingCheck, LandingEvent,
    MAIN_BRANCH,
};
use bongos_work::NeedsYouSource as _;
use bongos_workflow::NodeStatusSource as _;
use bongos_workflow::graph_edits::{
    GraphEditReceipt, RUN_END_FAILED_PREFIX, RUN_END_LANDING, RUN_END_STOPPED,
};
use bongos_workflow::lifecycle::RunStatus;
use bongos_workflow_model::record::{EndState, Event};
use bongos_workflow_model::{FailureReason, NodeKey};
use futures::FutureExt as _;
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
        assert_eq!(bongos_workflow::gates::reasons(&state), [RUN_END_LANDING]);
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
        Err(bongos_project_repo::LANDING_ABANDONED.to_string())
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
    assert_eq!(bongos_workflow::gates::reasons(&state), [RUN_END_LANDING]);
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
