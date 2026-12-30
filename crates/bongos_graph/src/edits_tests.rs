//! Graph edits of a step landing through [`GraphEdits`] into a real project repository in a
//! temporary directory, for runs of the engine runtime over the scripted runner: a batch lands
//! as one workflow change; a refused batch fails its node with the cause and leaves no working
//! copy; changes of two runs land one at a time and a conflicting one is refused and abandoned;
//! a later node reads a created id; a planning run's task that gains children still completes its
//! todo; with no sink the node fails; a change waits for a person without the approval hook, and the
//! hook approves only a change the engine submitted; a landing with no verdict keeps the change
//! until a later landing lands it; a field submitted again lets go of its own earlier change only,
//! never one of another pass, attempt or fan-out branch.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bongos_project_repo::{ChangeFilter, ChangeState, LandingEvent, MAIN_BRANCH, RepoError};
use bongos_project_repo::{
    CheckInput, CheckOutcome, CheckPhase, LandMode, LandRequest, LandingCheck, LandingResult,
};
use bongos_project_repo_model::Author;
use bongos_project_repo_model::ChangeMeta;
use bongos_work_engine::registry_engine::NeedsYouSource as _;
use bongos_workflow::NodeStatusSource as _;
use bongos_workflow::graph_edits::{
    GRAPH_EDITS_OFF, GraphEditReceipt, GraphEditRequest, GraphEditSink as _, SubmittedNote,
};
use bongos_workflow::runtime::GraphEditSubmission;
use bongos_workflow_model::record::{EndState, Event, TodoRef};
use bongos_workflow_model::template::{Scope as TemplateScope, render};
use bongos_workflow_model::{FailureReason, NodeKey};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::TestAppContext;
use serde_json::json;

use crate::edits::approval_wait_line;
use crate::status::{GraphNeedsYou, LandingStatus};
use crate::test_support::*;

fn plan_key() -> NodeKey {
    NodeKey::new("plan", 1)
}

/// The failure of the last finish of `key`.
fn failure_of(world: &World, run: &str, key: &NodeKey) -> Option<(FailureReason, String)> {
    world
        .state(run)
        .last_finish(key)
        .and_then(|finished| finished.failure.clone())
        .map(|failure| (failure.reason, failure.detail))
}

/// The open and requested changes of `run`.
fn open_changes(world: &World, run: &str) -> usize {
    world
        .repo
        .changes(&ChangeFilter {
            run: Some(run.to_string()),
            ..ChangeFilter::default()
        })
        .unwrap()
        .len()
}

/// Whether the working copies folder holds anything.
fn working_copies_left(world: &World) -> bool {
    std::fs::read_dir(&world.repo.location().working_copies)
        .map(|mut entries| entries.next().is_some())
        .unwrap_or(false)
}

fn ended(world: &World, run: &str) -> Option<EndState> {
    world.state(run).ended.map(|(state, _)| state)
}

// PRD 3, 6: the batch of a step lands as one change by the workflow, with its run and step in the
// trailers; the events record the submission and the landing before the step's finish, and the
// run routes on and ends.
#[gpui::test]
async fn a_steps_batch_lands_as_one_workflow_change_with_run_and_step_trailers(
    cx: &mut TestAppContext,
) {
    let mut world = World::new(cx, Approval::Hook);
    let before = git(&world.repo, &["rev-parse", MAIN_BRANCH]);
    let run = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [
            { "op": "create", "ref": "api", "parent": RUN_TASK, "goal": "Design the API" },
            { "op": "set", "task": "a", "goal": "Goal a, sharper" },
        ]}),
    );

    let receipts = world.drive(cx).await;

    let [
        GraphEditReceipt::Landed {
            commit,
            created,
            change_id,
            project,
        },
    ] = receipts.as_slice()
    else {
        panic!("one landing: {receipts:?}");
    };
    assert_eq!(project, PROJECT_ID);
    let main = git(&world.repo, &["rev-parse", MAIN_BRANCH]);
    assert_eq!(&main, commit);
    assert_eq!(
        git(&world.repo, &["rev-parse", &format!("{main}~1")]),
        before
    );
    let message = git(&world.repo, &["log", "-1", "--format=%B", MAIN_BRANCH]);
    assert!(
        message.starts_with("graph: 1 created, 1 changed by planner"),
        "{message}"
    );
    for trailer in [
        "Bongos-Author-Kind: workflow".to_string(),
        "Bongos-Author: planner".to_string(),
        format!("Bongos-Run: {run}"),
        "Bongos-Step: plan".to_string(),
        format!("Bongos-Change: {change_id}"),
    ] {
        assert!(message.contains(&trailer), "{trailer} in {message}");
    }
    let api = &created["api"];
    let new_file = file_at_main(&world.repo, "tasks/run/tasks/design-the-api/task.toml")
        .expect("the created task is on master");
    assert!(new_file.contains(&format!("id = \"{api}\"")), "{new_file}");
    assert!(
        file_at_main(&world.repo, "tasks/run/tasks/a/task.toml")
            .unwrap()
            .contains("Goal a, sharper")
    );

    let events = world.runtime.events(&run).unwrap();
    let position = |wanted: &dyn Fn(&Event) -> bool| events.iter().position(wanted).unwrap();
    let submitted = position(&|event| matches!(event, Event::GraphEditsSubmitted { .. }));
    let landed = position(&|event| matches!(event, Event::GraphEditsLanded { .. }));
    let finished =
        position(&|event| matches!(event, Event::NodeFinished { key, .. } if *key == plan_key()));
    assert!(submitted < landed && landed < finished);
    assert_eq!(ended(&world, &run), Some(EndState::Succeeded));
    assert_eq!(open_changes(&world, &run), 0);
    assert!(!working_copies_left(&world));
}

// PRD Scenario 2: a batch closing a cycle is refused with the cause, nothing is written, no working
// copy remains, and the step is not retried.
#[gpui::test]
async fn a_batch_closing_a_cycle_fails_the_step_and_leaves_no_working_copy(
    cx: &mut TestAppContext,
) {
    let mut world = World::new(cx, Approval::Hook);
    let before = git(&world.repo, &["rev-parse", MAIN_BRANCH]);
    let run = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "add_edge", "from": "a", "to": "b", "kind": "after" }] }),
    );

    let receipts = world.drive(cx).await;

    assert!(matches!(
        receipts.as_slice(),
        [GraphEditReceipt::Refused { change: None, .. }]
    ));
    let (reason, detail) = failure_of(&world, &run, &plan_key()).unwrap();
    assert_eq!(reason, FailureReason::GraphEditRefused);
    assert!(
        detail.starts_with("graph edit refused: cycle: "),
        "{detail}"
    );
    assert_eq!(ended(&world, &run), Some(EndState::Failed));
    let starts = world
        .runtime
        .runner()
        .started
        .iter()
        .filter(|(_, key)| key.node == "plan")
        .count();
    assert_eq!(starts, 1, "a refused change is never retried");
    assert_eq!(git(&world.repo, &["rev-parse", MAIN_BRANCH]), before);
    assert_eq!(open_changes(&world, &run), 0);
    assert!(!working_copies_left(&world));
}

// PRD Scenario 2: retagging a started task is refused with the cause, with nothing written.
#[gpui::test]
async fn retagging_a_started_task_fails_the_step_and_leaves_no_working_copy(
    cx: &mut TestAppContext,
) {
    let mut world = World::new(cx, Approval::Hook);
    mark_started(&world.repo, "a");
    let before = git(&world.repo, &["rev-parse", MAIN_BRANCH]);
    let run = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "set", "task": "a", "areas": ["search"] }] }),
    );

    world.drive(cx).await;

    let (reason, detail) = failure_of(&world, &run, &plan_key()).unwrap();
    assert_eq!(reason, FailureReason::GraphEditRefused);
    assert_eq!(
        detail,
        "graph edit refused: started task `Goal a` cannot be retagged"
    );
    assert_eq!(git(&world.repo, &["rev-parse", MAIN_BRANCH]), before);
    assert_eq!(open_changes(&world, &run), 0);
    assert!(!working_copies_left(&world));
}

// A batch reaching outside the declared scope is refused before anything is read or written.
#[gpui::test]
async fn a_batch_outside_the_declared_subtree_is_refused(cx: &mut TestAppContext) {
    let mut world = World::new(cx, Approval::Hook);
    let run = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "set", "task": "other", "goal": "Not mine" }] }),
    );

    world.drive(cx).await;

    let (_, detail) = failure_of(&world, &run, &plan_key()).unwrap();
    assert_eq!(
        detail,
        "graph edit refused: other is outside the declared scope (own subtree of run)"
    );
    assert!(!working_copies_left(&world));
}

// PRD 8: three runs edit one graph, each in its own working copy. The landing queue lands them one
// at a time; of the two that retitle the same task, the second no longer applies after the first
// landed, so it is refused as a conflict and abandoned.
#[gpui::test]
async fn changes_of_several_runs_land_one_at_a_time_and_a_conflicting_one_is_abandoned(
    cx: &mut TestAppContext,
) {
    let mut world = World::new(cx, Approval::ClosedHook);
    let before = git(&world.repo, &["rev-parse", MAIN_BRANCH]);
    let mut events = world.repo.landing_events();
    let retitle = |goal: &str| json!({ "ops": [{ "op": "set", "task": "a", "goal": goal }] });

    // Two runs retitle `a`; their changes wait for approval, both made from the same master.
    let mut submitted = Vec::new();
    for goal in ["Alpha", "Beta"] {
        let run = world.add_run(definition("own-subtree"), retitle(goal));
        let [submission] = world.tick_to_submissions().try_into().unwrap();
        submitted.push((run, world.submit(submission, cx)));
    }
    let mut waiting = std::collections::BTreeSet::new();
    while waiting.len() < 2 {
        let (change_id, _) = wait_for_event(&mut events, |_, event| {
            matches!(event, LandingEvent::Waiting { reason, .. } if reason.to_string().starts_with("waiting for approval"))
        })
        .await;
        waiting.insert(change_id);
    }

    // A third run adds a task elsewhere; once approvals are open its landing wakes the others.
    world.open_hook();
    let third = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "create", "parent": "c", "goal": "Under c" }] }),
    );
    let [submission] = world.tick_to_submissions().try_into().unwrap();
    submitted.push((third.clone(), world.submit(submission, cx)));

    let mut receipts = Vec::new();
    for (run, task) in submitted {
        let receipt = task.await;
        world.end(&run, &plan_key(), receipt.clone());
        receipts.push((run, receipt));
    }

    let landed: Vec<&String> = receipts
        .iter()
        .filter(|(_, receipt)| matches!(receipt, GraphEditReceipt::Landed { .. }))
        .map(|(run, _)| run)
        .collect();
    assert_eq!(landed.len(), 2, "{receipts:?}");
    assert!(landed.contains(&&third));
    let (loser, refused) = receipts
        .iter()
        .find(|(_, receipt)| matches!(receipt, GraphEditReceipt::Refused { .. }))
        .unwrap();
    let GraphEditReceipt::Refused {
        change: Some(change),
        cause,
    } = refused
    else {
        panic!("the refused change was made: {refused:?}");
    };
    assert!(cause.starts_with("conflict in "), "{cause}");
    let (reason, detail) = failure_of(&world, loser, &plan_key()).unwrap();
    assert_eq!(reason, FailureReason::GraphEditRefused);
    assert_eq!(detail, format!("graph edit refused: {cause}"));
    // Abandoned first: no working copy of the loser remains.
    let row = world.repo.change(&change.change_id).unwrap().unwrap();
    assert_eq!(row.state, ChangeState::Abandoned);
    assert!(!world.repo.working_copy_path(&row.name).exists());
    assert_eq!(open_changes(&world, loser), 0);
    // Two commits, one after the other, on master.
    assert_eq!(
        git(
            &world.repo,
            &["rev-list", "--count", &format!("{before}..{MAIN_BRANCH}")]
        ),
        "2"
    );
    assert_eq!(
        git(
            &world.repo,
            &["rev-list", "--merges", "--count", MAIN_BRANCH]
        ),
        "0"
    );
    let winner_goal = if landed.contains(&&receipts[0].0) {
        "Alpha"
    } else {
        "Beta"
    };
    assert!(
        file_at_main(&world.repo, "tasks/run/tasks/a/task.toml")
            .unwrap()
            .contains(winner_goal)
    );
    for (run, _) in &receipts {
        assert_eq!(open_changes(&world, run), 0);
    }
}

// A later node reads the id a create got: the state document and the prompt names carry it, and
// a later node's batch names the task as `@<ref>`.
#[gpui::test]
async fn a_later_node_reads_a_created_id(cx: &mut TestAppContext) {
    let mut world = World::new(cx, Approval::Hook);
    let definition = bongos_workflow_model::parse(
        r#"
schema = 1
name = "planner"
start = "plan"

[graph_edits]
scope = "own-subtree"

[nodes.plan]
kind = "agent"
output = { edits = { type = "graph_edits" }, summary = { type = "text" } }
routes = [{ to = "write" }]

[nodes.write]
kind = "agent"
output = { more = { type = "graph_edits" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#,
    )
    .unwrap();
    world.runtime.runner_mut().script(
        "write",
        json!({ "more": { "ops": [
            { "op": "create", "parent": "@api", "goal": "Write the endpoints" },
        ]}}),
    );
    let run = world.add_run(
        definition,
        json!({ "ops": [{ "op": "create", "ref": "api", "parent": RUN_TASK, "goal": "Design the API" }] }),
    );

    let receipts = world.drive(cx).await;

    assert_eq!(receipts.len(), 2, "{receipts:?}");
    let api = created(&receipts[0])["api"].clone();
    let state = world.state(&run);
    assert_eq!(state.graph_edits["plan"].created["api"], api);
    let mut scope = TemplateScope::new();
    bongos_workflow::graph_edits::add_to_scope(&mut scope, &state);
    assert_eq!(
        render("parent {{nodes.plan.graph_edits.created.api}}", &scope).unwrap(),
        format!("parent {api}")
    );
    let child = file_at_main(
        &world.repo,
        "tasks/run/tasks/design-the-api/tasks/write-the-endpoints/task.toml",
    )
    .expect("the later node's task is under the created one");
    assert!(child.contains("Write the endpoints"));
    assert_eq!(ended(&world, &run), Some(EndState::Succeeded));
}

// Risk 4: a planning run adds children under its own leaf, whose todo it is working on; the
// leaf becomes a group once the change lands. The task keeps its todos (Minor 1: accepted, not
// stripped, since the run's started todo is one of them), and the run's own todo still completes.
#[gpui::test]
async fn a_planning_runs_task_that_gains_children_still_completes_its_todo(
    cx: &mut TestAppContext,
) {
    let mut world = World::new(cx, Approval::Hook);
    world.run_task = "c".to_string();
    mark_todo_started(&world.repo, "c", "t-c");
    let run = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [
            { "op": "create", "parent": "c", "goal": "Export to CSV" },
            { "op": "create", "parent": "c", "goal": "Export to JSON" },
        ]}),
    );

    let receipts = world.drive(cx).await;

    assert!(
        matches!(receipts.as_slice(), [GraphEditReceipt::Landed { .. }]),
        "{receipts:?}"
    );
    let tree = world
        .repo
        .load_work_tree_at(&bongos_project_repo::TreeRef::Commit(
            bongos_project_repo::CommitId(git(&world.repo, &["rev-parse", MAIN_BRANCH])),
        ))
        .await
        .unwrap();
    let task = tree.task_by_id("c").unwrap();
    assert_eq!(task.children.len(), 2);
    assert_eq!(
        bongos_work_model::derive::shape(task, &tree),
        bongos_work_model::derive::Shape::Group
    );
    let todos = &task.file.as_ref().unwrap().todos;
    assert_eq!(todos.len(), 1, "the started todo stays");
    assert_eq!(todos[0].name, "plan");
    let ctx =
        bongos_work_model::commands::Context::new("workflow:planner", bongos_work_model::now());
    let todo = TodoRef {
        index: 0,
        name: "plan".to_string(),
    };
    let change = bongos_workflow::task_link::complete_change(&tree, &ctx, "c", &todo)
        .expect("the run's todo completes on its task, now a group");
    let bongos_work_model::commands::Write::Task { file, .. } = &change.writes[0] else {
        panic!("the task's file is written: {change:?}");
    };
    assert_eq!(file.todos[0].state, bongos_work_model::TodoState::Done);
    assert_eq!(ended(&world, &run), Some(EndState::Succeeded));
}

// With no sink (graph edits off) a step returning a `graph_edits` field fails, and nothing is
// submitted.
#[gpui::test]
async fn with_no_sink_a_step_returning_graph_edits_fails(cx: &mut TestAppContext) {
    let mut world = World::new(cx, Approval::Hook);
    world.runtime.set_graph_edits(false);
    let run = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "create", "parent": RUN_TASK, "goal": "Never" }] }),
    );

    assert!(world.tick_to_submissions().is_empty());
    for _ in 0..5 {
        world.runtime.tick();
    }

    let (reason, detail) = failure_of(&world, &run, &plan_key()).unwrap();
    assert_eq!(reason, FailureReason::GraphEditRefused);
    assert_eq!(detail, GRAPH_EDITS_OFF);
    assert_eq!(ended(&world, &run), Some(EndState::Failed));
    assert!(!working_copies_left(&world));
}

// Without the approval hook a workflow's change waits for a person: the step stays held with the
// reason, holds no session slot, and the run's task needs you. A person abandoning the change
// fails the step, with no working copy left.
#[gpui::test]
async fn without_the_hook_the_change_waits_for_a_person_and_the_step_stays_held(
    cx: &mut TestAppContext,
) {
    let mut world = World::new(cx, Approval::Person);
    let mut events = world.repo.landing_events();
    let run = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "create", "parent": RUN_TASK, "goal": "Wait for me" }] }),
    );
    let [submission] = world.tick_to_submissions().try_into().unwrap();
    let receipt = world.submit(submission, cx);
    let (change_id, _) = wait_for_event(&mut events, |_, event| {
        matches!(event, LandingEvent::Waiting { reason, .. } if reason.to_string().starts_with("waiting for approval"))
    })
    .await;
    world.record_submitted();
    for _ in 0..5 {
        world.runtime.tick();
    }

    assert_eq!(world.runtime.landing_graph_edits(&run), vec![plan_key()]);
    assert_eq!(world.runtime.sessions_in_flight(), 0);
    let state = world.state(&run);
    assert!(state.running.contains_key(&plan_key()));
    assert_eq!(
        state.graph_edits_submitted[&plan_key()],
        vec![(PROJECT_ID.to_string(), change_id.clone())]
    );
    let pending = world.sink.pending();
    let line = cx.update(|cx| LandingStatus(pending.clone()).status(&run, &plan_key(), cx));
    assert_eq!(line.unwrap().line, approval_wait_line(PROJECT_TITLE));
    let asks = cx.update(|cx| GraphNeedsYou(pending.clone()).needs_you(cx));
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].task_id, RUN_TASK);
    assert_eq!(asks[0].reason, "landing: waits for approval in Invoicing");

    cx.update(|cx| world.repo.abandon(&change_id, cx))
        .await
        .unwrap();
    let receipt = receipt.await;
    world.end(&run, &plan_key(), receipt);

    let (reason, detail) = failure_of(&world, &run, &plan_key()).unwrap();
    assert_eq!(reason, FailureReason::GraphEditRefused);
    assert_eq!(detail, "graph edit refused: the change was abandoned");
    assert!(world.runtime.landing_graph_edits(&run).is_empty());
    assert!(pending.borrow().is_empty());
    assert_eq!(open_changes(&world, &run), 0);
    assert!(!working_copies_left(&world));
}

// A workflow's change landing while master is split waits for the split to resolve, and the run
// view shows the split rather than a wait for approval.
#[gpui::test]
async fn a_change_landing_while_master_is_split_shows_the_split_wait(cx: &mut TestAppContext) {
    let mut world = World::new(cx, Approval::Hook);
    let mut events = world.repo.landing_events();
    world
        .repo
        .plant_split_master_for_test(&bongos_project_repo::SplitMaster {
            change_id: "earlier".to_string(),
            main: "main-commit".to_string(),
            verified: "verified-commit".to_string(),
            old: "old-commit".to_string(),
        })
        .unwrap();
    let run = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "create", "parent": RUN_TASK, "goal": "Wait for the split" }] }),
    );
    let [submission] = world.tick_to_submissions().try_into().unwrap();
    let receipt = world.submit(submission, cx);
    let (change_id, _) = wait_for_event(&mut events, |_, event| {
        matches!(
            event,
            LandingEvent::Waiting {
                reason: bongos_project_repo::LandingWait::MasterSplit,
                ..
            }
        )
    })
    .await;

    let pending = world.sink.pending();
    let line = cx.update(|cx| LandingStatus(pending.clone()).status(&run, &plan_key(), cx));
    assert_eq!(
        line.unwrap().line,
        format!("landing: master is split in {PROJECT_TITLE}")
    );

    cx.update(|cx| world.repo.abandon(&change_id, cx))
        .await
        .unwrap();
    receipt.await;
}

/// A landing check with no verdict on its first call, then a pass.
struct NoVerdictOnce(AtomicBool);

impl LandingCheck for NoVerdictOnce {
    fn name(&self) -> &str {
        "flaky"
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::BeforeQueue
    }

    fn run(&self, _input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        let outcome = if self.0.swap(true, Ordering::SeqCst) {
            CheckOutcome::Pass
        } else {
            CheckOutcome::no_verdict("not sure")
        };
        async move { outcome }.boxed()
    }
}

// 46's no verdict is neither landed nor refused: the change stays open and the step held with the
// reason, and a later landing of the change (`c`) completes the step.
#[gpui::test]
async fn a_landing_with_no_verdict_keeps_the_change_until_a_later_landing_lands_it(
    cx: &mut TestAppContext,
) {
    let mut world = World::new(cx, Approval::Hook);
    world
        .repo
        .add_landing_check(Arc::new(NoVerdictOnce(AtomicBool::new(false))));
    let mut events = world.repo.landing_events();
    let run = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "create", "parent": RUN_TASK, "goal": "Land me later" }] }),
    );
    let [submission] = world.tick_to_submissions().try_into().unwrap();
    let receipt = world.submit(submission, cx);
    let (change_id, _) = wait_for_event(&mut events, |_, event| {
        matches!(event, LandingEvent::Ended { .. })
    })
    .await;
    world.record_submitted();
    for _ in 0..5 {
        world.runtime.tick();
    }

    assert_eq!(world.runtime.landing_graph_edits(&run), vec![plan_key()]);
    assert!(failure_of(&world, &run, &plan_key()).is_none());
    assert_eq!(open_changes(&world, &run), 1);
    assert!(working_copies_left(&world));
    let pending = world.sink.pending();
    let line = cx.update(|cx| LandingStatus(pending.clone()).status(&run, &plan_key(), cx));
    assert_eq!(line.unwrap().line, "landing: no verdict: flaky: not sure");

    let mut author = Author::workflow("planner");
    author.run = Some(run.clone());
    author.step = Some("plan".to_string());
    let again = LandRequest {
        meta: ChangeMeta::new("graph: again", author),
        mode: LandMode::Land,
    };
    let landed = cx
        .update(|cx| world.repo.land(&change_id, again, cx))
        .await
        .unwrap();
    assert!(matches!(landed, LandingResult::Landed { .. }), "{landed:?}");
    let receipt = receipt.await;
    assert!(
        matches!(&receipt, GraphEditReceipt::Landed { change_id: landed, .. } if *landed == change_id),
        "{receipt:?}"
    );
    world.end(&run, &plan_key(), receipt);
    for _ in 0..20 {
        if !world.runtime.tick() {
            break;
        }
    }

    assert_eq!(ended(&world, &run), Some(EndState::Succeeded));
    assert!(pending.borrow().is_empty());
    assert_eq!(open_changes(&world, &run), 0);
    assert!(!working_copies_left(&world));
}

// The hook approves only a change with its `graph/submitted` row: a change whose author names a
// live run of a graph-edit definition, made by hand without the row, waits for a person.
#[gpui::test]
async fn a_change_naming_a_live_run_without_a_submitted_row_waits_for_a_person(
    cx: &mut TestAppContext,
) {
    let world = World::new(cx, Approval::Hook);
    let mut events = world.repo.landing_events();
    let run = "01900000-0000-7000-8000-000000000099";
    world.runs.add(
        run,
        profile_run(&definition("own-subtree"), &world.repo, RUN_TASK),
    );
    let mut author = Author::workflow("planner");
    author.run = Some(run.to_string());
    author.step = Some("plan".to_string());
    let copy = world
        .repo
        .create_working_copy("by-hand", "work/", &author, now())
        .await
        .unwrap();
    std::fs::write(
        copy.path.join("definitions/tasks/run/tasks/c/task.toml"),
        task_toml("c", "Goal c by hand", ""),
    )
    .unwrap();
    let request = LandRequest {
        meta: ChangeMeta::new("by hand", author),
        mode: LandMode::Land,
    };
    let landing = cx.update(|cx| world.repo.land(&copy.change_id, request, cx));

    let (_, event) = wait_for_event(&mut events, |id, event| {
        id == copy.change_id && matches!(event, LandingEvent::Waiting { .. })
    })
    .await;
    let LandingEvent::Waiting { reason, .. } = event else {
        unreachable!()
    };
    assert!(
        reason
            .to_string()
            .contains("change not submitted by the graph edit engine"),
        "{reason}"
    );
    cx.update(|cx| world.repo.abandon(&copy.change_id, cx))
        .await
        .unwrap();
    assert!(matches!(
        landing.await.unwrap(),
        bongos_project_repo::LandingResult::Abandoned
    ));
}

// A landing that finds the change already landing is awaited, not counted as a no verdict: the
// retry policy hears the first landing's end, here the abandon of the change.
#[gpui::test]
async fn a_retried_landing_of_a_change_already_landing_waits_for_the_end_of_that_landing(
    cx: &mut TestAppContext,
) {
    let world = World::new(cx, Approval::Person);
    let mut events = world.repo.landing_events();
    let mut author = Author::workflow("planner");
    author.step = Some("plan".to_string());
    let copy = world
        .repo
        .create_working_copy("held-by-hand", "work/", &author, now())
        .await
        .unwrap();
    std::fs::write(
        copy.path.join("definitions/tasks/run/tasks/c/task.toml"),
        task_toml("c", "Goal c by hand", ""),
    )
    .unwrap();
    let request = LandRequest {
        meta: ChangeMeta::new("held", author.clone()),
        mode: LandMode::Land,
    };
    let first = cx.update(|cx| world.repo.land(&copy.change_id, request, cx));
    wait_for_event(&mut events, |id, event| {
        id == copy.change_id && matches!(event, LandingEvent::Waiting { .. })
    })
    .await;

    let repo = world.repo.clone();
    let change_id = copy.change_id.clone();
    let second = cx.spawn(async move |mut cx| {
        crate::edits::land_change_with(
            &repo,
            &change_id,
            ChangeMeta::new("held again", author),
            crate::edits::NoVerdictPolicy::Retry(2),
            &mut cx,
        )
        .await
    });
    // Park until the second land has called `repo.land` and been answered AlreadyLanding; it
    // then waits on the first landing, so the abandon cannot reach it first.
    cx.run_until_parked();
    cx.update(|cx| world.repo.abandon(&copy.change_id, cx))
        .await
        .unwrap();
    assert!(matches!(
        first.await.unwrap(),
        bongos_project_repo::LandingResult::Abandoned
    ));
    let second = second.await.unwrap();
    assert!(
        matches!(second, bongos_project_repo::LandingResult::Abandoned),
        "{second:?}"
    );
}

// A result that fails the node's schema is not a typed result: nothing of it is submitted, and
// the step fails `node output invalid` with master unchanged.
#[gpui::test]
async fn an_invalid_result_submits_no_graph_edits(cx: &mut TestAppContext) {
    let mut world = World::new(cx, Approval::Hook);
    let before = git(&world.repo, &["rev-parse", MAIN_BRANCH]);
    let definition = bongos_workflow_model::parse(
        r#"
schema = 1
name = "planner"
start = "plan"

[graph_edits]
scope = "own-subtree"

[nodes.plan]
kind = "agent"
output = { edits = { type = "graph_edits" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#,
    )
    .unwrap();
    // The scripted result also has `summary`, which this node does not declare.
    let run = world.add_run(
        definition,
        json!({ "ops": [{ "op": "create", "parent": RUN_TASK, "goal": "Never" }] }),
    );

    assert!(world.drive(cx).await.is_empty());

    let failure = world.state(&run).ended.and_then(|(_, failure)| failure);
    assert_eq!(
        failure.map(|failure| failure.reason),
        Some(FailureReason::NodeOutputInvalid)
    );
    assert_eq!(git(&world.repo, &["rev-parse", MAIN_BRANCH]), before);
    assert!(!working_copies_left(&world));
}

// A node's field submitted again (a crash left its key interrupted while its change waited for
// approval, and the resume submits anew in a new process): the earlier change, still asked to
// land with no landing of it running, is abandoned first, so one submission never leaves two
// changes, and the new one lands once.
#[gpui::test]
async fn a_field_submitted_again_abandons_its_earlier_change_and_lands_once(
    cx: &mut TestAppContext,
) {
    let mut world = World::new(cx, Approval::ClosedHook);
    let before = git(&world.repo, &["rev-parse", MAIN_BRANCH]);
    let mut events = world.repo.landing_events();
    let run = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "set", "task": "a", "goal": "Goal a, once" }] }),
    );
    let [submission] = world.tick_to_submissions().try_into().unwrap();
    let first = world.submit(submission.clone(), cx);
    let (earlier, _) = wait_for_event(&mut events, |_, event| {
        matches!(event, LandingEvent::Waiting { reason, .. } if reason.to_string().starts_with("waiting for approval"))
    })
    .await;
    // The process ends: its wait is gone, and a new one serves the resumed key.
    drop(first);
    world.new_sink();

    world.open_hook();
    let receipt = world.submit(submission, cx).await;
    let GraphEditReceipt::Landed { change_id, .. } = &receipt else {
        panic!("landed: {receipt:?}");
    };
    assert_ne!(*change_id, earlier);
    assert_eq!(
        world.repo.change(&earlier).unwrap().unwrap().state,
        ChangeState::Abandoned
    );
    assert_eq!(open_changes(&world, &run), 0);
    assert_eq!(
        git(
            &world.repo,
            &["rev-list", "--count", &format!("{before}..{MAIN_BRANCH}")]
        ),
        "1"
    );
}

/// `submission` with `key` and the batch setting task `task`'s goal to `goal`.
fn resubmission(
    submission: &GraphEditSubmission,
    key: NodeKey,
    task: &str,
    goal: &str,
) -> GraphEditSubmission {
    GraphEditSubmission {
        key,
        batch: json!({ "ops": [{ "op": "set", "task": task, "goal": goal }] }),
        ..submission.clone()
    }
}

/// The receipt of `request`, handed straight to the world's sink.
async fn submit_request(
    world: &World,
    request: GraphEditRequest,
    cx: &mut TestAppContext,
) -> GraphEditReceipt {
    let sink = world.sink.clone();
    cx.update(|cx| sink.submit(request, cx)).await
}

/// The change id of a landed receipt.
fn landed_change(receipt: &GraphEditReceipt) -> String {
    match receipt {
        GraphEditReceipt::Landed { change_id, .. } => change_id.clone(),
        other => panic!("landed: {other:?}"),
    }
}

// A loop's second pass of a node submits after the first pass's change landed: the landed change
// of the other pass neither blocks the new submission nor is touched, and both land.
#[gpui::test]
async fn a_loops_second_pass_lands_after_the_first_passs_change_landed(cx: &mut TestAppContext) {
    let mut world = World::new(cx, Approval::Hook);
    let before = git(&world.repo, &["rev-parse", MAIN_BRANCH]);
    let run = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "set", "task": "a", "goal": "Goal a, pass 1" }] }),
    );
    let [submission] = world.tick_to_submissions().try_into().unwrap();
    let first = landed_change(&world.submit(submission.clone(), cx).await);

    let second = resubmission(&submission, NodeKey::new("plan", 2), "a", "Goal a, pass 2");
    let second = landed_change(&world.submit(second, cx).await);

    assert_ne!(first, second);
    assert_eq!(
        world.repo.change(&first).unwrap().unwrap().state,
        ChangeState::Landed
    );
    assert!(
        file_at_main(&world.repo, "tasks/run/tasks/a/task.toml")
            .unwrap()
            .contains("Goal a, pass 2")
    );
    assert_eq!(
        git(
            &world.repo,
            &["rev-list", "--count", &format!("{before}..{MAIN_BRANCH}")]
        ),
        "2"
    );
    assert_eq!(open_changes(&world, &run), 0);
}

// `workflow: restart` re-runs a node whose per-step change landed in the earlier attempt: the new
// attempt's submission of the same key lands, and the earlier attempt's landed change is left
// alone.
#[gpui::test]
async fn a_new_attempt_lands_after_the_earlier_attempts_step_change_landed(
    cx: &mut TestAppContext,
) {
    let mut world = World::new(cx, Approval::Hook);
    let run = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "set", "task": "a", "goal": "Goal a, attempt 1" }] }),
    );
    let [submission] = world.tick_to_submissions().try_into().unwrap();
    let first = landed_change(&world.submit(submission.clone(), cx).await);

    let again = resubmission(&submission, plan_key(), "a", "Goal a, attempt 2");
    let mut request = world.request(again);
    request.attempt = 2;
    let second = landed_change(&submit_request(&world, request, cx).await);

    assert_ne!(first, second);
    assert_eq!(
        world.repo.change(&first).unwrap().unwrap().state,
        ChangeState::Landed
    );
    assert!(
        file_at_main(&world.repo, "tasks/run/tasks/a/task.toml")
            .unwrap()
            .contains("Goal a, attempt 2")
    );
    assert_eq!(open_changes(&world, &run), 0);
}

// Two fan-out branches of one node submit at once: each lands its own change, and neither
// abandons the other's working copy while it is being made or waits to land.
#[gpui::test]
async fn two_fan_out_branches_of_a_node_land_their_own_changes(cx: &mut TestAppContext) {
    let mut world = World::new(cx, Approval::Hook);
    let before = git(&world.repo, &["rev-parse", MAIN_BRANCH]);
    let run = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "set", "task": "a", "goal": "Goal a, unused" }] }),
    );
    let [submission] = world.tick_to_submissions().try_into().unwrap();
    let branch = |index| NodeKey::new("plan", 1).in_branch("fan", index);
    let left = resubmission(&submission, branch(0), "a", "Goal a, branch 0");
    let right = resubmission(&submission, branch(1), "c", "Goal c, branch 1");

    let left = world.submit(left, cx);
    let right = world.submit(right, cx);
    let (left, right) = futures::join!(left, right);
    let (left, right) = (landed_change(&left), landed_change(&right));

    assert_ne!(left, right);
    for change in [&left, &right] {
        assert_eq!(
            world.repo.change(change).unwrap().unwrap().state,
            ChangeState::Landed
        );
    }
    assert!(
        file_at_main(&world.repo, "tasks/run/tasks/a/task.toml")
            .unwrap()
            .contains("Goal a, branch 0")
    );
    assert!(
        file_at_main(&world.repo, "tasks/run/tasks/c/task.toml")
            .unwrap()
            .contains("Goal c, branch 1")
    );
    assert_eq!(
        git(
            &world.repo,
            &["rev-list", "--count", &format!("{before}..{MAIN_BRANCH}")]
        ),
        "2"
    );
    assert_eq!(open_changes(&world, &run), 0);
}

// A crash after a field's change landed but before its landing was recorded: the resumed key
// submits the field again, and the record names the change as submitted and not landed. The
// landed change is given back as the field's landing with the ids its creates got; the batch is
// not applied a second time, so no task is created twice, and the step ends landed.
#[gpui::test]
async fn a_field_whose_landing_was_never_recorded_lands_once_when_submitted_again(
    cx: &mut TestAppContext,
) {
    let mut world = World::new(cx, Approval::Hook);
    let before = git(&world.repo, &["rev-parse", MAIN_BRANCH]);
    let run = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "create", "ref": "api", "parent": RUN_TASK, "goal": "Design the API" }] }),
    );
    let [submission] = world.tick_to_submissions().try_into().unwrap();
    let first = world.submit(submission.clone(), cx).await;
    let first_change = landed_change(&first);
    // `GraphEditsSubmitted` is recorded; the process ends before `GraphEditsLanded`.
    world.record_submitted();
    world.new_sink();

    let again = world.submit(submission, cx).await;

    assert_eq!(landed_change(&again), first_change);
    assert_eq!(created(&again), created(&first));
    assert_eq!(created(&again).len(), 1);
    assert_eq!(
        git(
            &world.repo,
            &["rev-list", "--count", &format!("{before}..{MAIN_BRANCH}")]
        ),
        "1"
    );
    let tasks = git(
        &world.repo,
        &[
            "ls-tree",
            "--name-only",
            MAIN_BRANCH,
            "definitions/tasks/run/tasks/",
        ],
    );
    assert_eq!(
        tasks
            .lines()
            .filter(|path| path.contains("design-the-api"))
            .count(),
        1,
        "{tasks}"
    );
    world.end(&run, &plan_key(), again);
    for _ in 0..20 {
        if !world.runtime.tick() {
            break;
        }
    }
    assert_eq!(ended(&world, &run), Some(EndState::Succeeded));
    assert!(world.state(&run).graph_edits_submitted.is_empty());
    assert_eq!(open_changes(&world, &run), 0);
}

// A retry of a step whose change landed and was recorded: the same key and attempt submit again,
// and the record no longer names the landed change, so the new batch lands as a second change.
#[gpui::test]
async fn a_retry_after_a_recorded_landing_lands_a_new_change(cx: &mut TestAppContext) {
    let mut world = World::new(cx, Approval::Hook);
    let before = git(&world.repo, &["rev-parse", MAIN_BRANCH]);
    let run = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "set", "task": "a", "goal": "Goal a, try 1" }] }),
    );
    let [submission] = world.tick_to_submissions().try_into().unwrap();
    let first = world.submit(submission.clone(), cx).await;
    let first_change = landed_change(&first);
    world.end(&run, &plan_key(), first);

    let retry = resubmission(&submission, plan_key(), "a", "Goal a, try 2");
    let second = landed_change(&world.submit(retry, cx).await);

    assert_ne!(second, first_change);
    assert!(
        file_at_main(&world.repo, "tasks/run/tasks/a/task.toml")
            .unwrap()
            .contains("Goal a, try 2")
    );
    assert_eq!(
        git(
            &world.repo,
            &["rev-list", "--count", &format!("{before}..{MAIN_BRANCH}")]
        ),
        "2"
    );
}

// A crash between making a field's working copy and writing its submitted row left an open
// change with no row: the field submitted again abandons it, so two open copies never exist.
#[gpui::test]
async fn a_field_submitted_again_abandons_its_copy_left_without_a_row(cx: &mut TestAppContext) {
    let mut world = World::new(cx, Approval::Hook);
    let run = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "set", "task": "a", "goal": "Goal a, once" }] }),
    );
    let [submission] = world.tick_to_submissions().try_into().unwrap();
    let mut author = Author::workflow("planner");
    author.run = Some(run.clone());
    author.step = Some("plan".to_string());
    let prefix = world.repo.land_options().branch_prefix;
    let left = world
        .repo
        .create_working_copy(
            &crate::edits::copy_base(&run, "plan"),
            &prefix,
            &author,
            now(),
        )
        .await
        .unwrap();

    let landed = landed_change(&world.submit(submission, cx).await);

    assert_ne!(landed, left.change_id);
    assert_eq!(
        world.repo.change(&left.change_id).unwrap().unwrap().state,
        ChangeState::Abandoned
    );
    assert_eq!(open_changes(&world, &run), 0);
}

/// The number of tasks under the run's task at main whose folder names `slug`.
fn tasks_named(world: &World, slug: &str) -> usize {
    git(
        &world.repo,
        &[
            "ls-tree",
            "--name-only",
            MAIN_BRANCH,
            "definitions/tasks/run/tasks/",
        ],
    )
    .lines()
    .filter(|path| path.contains(slug))
    .count()
}

// A node with two graph edit fields: the first lands and its landing is recorded, then the
// process crashes while the second is being made. The try rerun after the reload submits the
// first field again: the record still names its change as submitted since the key's last finish,
// so the landed change is given back and its batch is not applied a second time.
#[gpui::test]
async fn a_try_rerun_after_a_crash_during_its_second_field_lands_the_first_once(
    cx: &mut TestAppContext,
) {
    let mut world = World::new(cx, Approval::Hook);
    let before = git(&world.repo, &["rev-parse", MAIN_BRANCH]);
    let text = planner_text("own-subtree", "").replace(
        "edits = { type = \"graph_edits\" },",
        "edits = { type = \"graph_edits\" }, more = { type = \"graph_edits\" },",
    );
    let run = world.add_run(bongos_workflow_model::parse(&text).unwrap(), json!(null));
    world.runtime.runner_mut().script(
        "plan",
        json!({
            "edits": { "ops": [{ "op": "create", "ref": "api", "parent": RUN_TASK, "goal": "Design the API" }] },
            "more": { "ops": [{ "op": "create", "ref": "ui", "parent": RUN_TASK, "goal": "Design the UI" }] },
            "summary": "planned",
        }),
    );
    let [first] = world.tick_to_submissions().try_into().unwrap();
    assert_eq!(first.field, "edits");
    let landed = world.submit(first.clone(), cx).await;
    let first_change = landed_change(&landed);
    world.end(&run, &plan_key(), landed.clone());
    let [second] = world.tick_to_submissions().try_into().unwrap();
    assert_eq!(second.field, "more");
    assert!(world.state(&run).graph_edits_submitted.is_empty());

    // The process crashes before the second field's change is made; the reload reads the log.
    world.restart();
    assert_eq!(
        world.state(&run).graph_edits_since_finish[&plan_key()],
        vec![(PROJECT_ID.to_string(), first_change.clone())]
    );
    let again = world.submit(first, cx).await;

    assert_eq!(landed_change(&again), first_change);
    assert_eq!(created(&again), created(&landed));
    assert_eq!(
        git(
            &world.repo,
            &["rev-list", "--count", &format!("{before}..{MAIN_BRANCH}")]
        ),
        "1"
    );
    assert_eq!(tasks_named(&world, "design-the-api"), 1);
    assert_eq!(open_changes(&world, &run), 0);
}

// The record does not take a field's submission (its write failed, or the key was let go): the
// sink never lands the change; it abandons it and refuses the field, and main is untouched.
#[gpui::test]
async fn a_submission_the_record_does_not_take_is_refused_and_never_lands(cx: &mut TestAppContext) {
    let mut world = World::new(cx, Approval::Hook);
    let before = git(&world.repo, &["rev-parse", MAIN_BRANCH]);
    let run = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "set", "task": "a", "goal": "Goal a, never" }] }),
    );
    let [submission] = world.tick_to_submissions().try_into().unwrap();
    let mut request = world.request(submission);
    let (sender, receiver) = futures::channel::oneshot::channel::<SubmittedNote>();
    request.submitted = Some(sender);
    cx.foreground_executor()
        .spawn(async move {
            if let Ok(note) = receiver.await {
                note.recorded.send(Err("the disk is full".to_string())).ok();
            }
        })
        .detach();

    let receipt = submit_request(&world, request, cx).await;

    let GraphEditReceipt::Refused {
        change: Some(change),
        cause,
    } = &receipt
    else {
        panic!("refused with its change: {receipt:?}");
    };
    assert_eq!(cause, "the disk is full");
    assert_eq!(
        world.repo.change(&change.change_id).unwrap().unwrap().state,
        ChangeState::Abandoned
    );
    assert_eq!(git(&world.repo, &["rev-parse", MAIN_BRANCH]), before);
    assert_eq!(open_changes(&world, &run), 0);
    assert!(!working_copies_left(&world));
}

/// The request of a step's field `field` whose batch creates `reference` with `goal` under the
/// run's task, as a tool call of the step makes it (`create_children#<token>`): nothing of it is
/// recorded by the engine.
fn field_request(
    world: &World,
    submission: &GraphEditSubmission,
    field: &str,
    reference: &str,
    goal: &str,
) -> GraphEditRequest {
    let mut request = world.request(GraphEditSubmission {
        batch: json!({ "ops": [
            { "op": "create", "ref": reference, "parent": RUN_TASK, "goal": goal },
        ]}),
        ..submission.clone()
    });
    request.field = field.to_string();
    request
}

// Two calls of one step, each its own field of the same key and attempt: they land as two changes
// in order, and the second is never answered with the first's landing.
#[gpui::test]
async fn two_fields_of_one_key_land_as_two_changes_in_order(cx: &mut TestAppContext) {
    let mut world = World::new(cx, Approval::Hook);
    let before = git(&world.repo, &["rev-parse", MAIN_BRANCH]);
    let run = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "set", "task": "a", "goal": "Goal a, unused" }] }),
    );
    let [submission] = world.tick_to_submissions().try_into().unwrap();

    let one = field_request(
        &world,
        &submission,
        "create_children#1",
        "api",
        "Design the API",
    );
    let first = submit_request(&world, one, cx).await;
    let two = field_request(
        &world,
        &submission,
        "create_children#2",
        "ui",
        "Design the UI",
    );
    let second = submit_request(&world, two, cx).await;

    let (
        GraphEditReceipt::Landed { commit: one, .. },
        GraphEditReceipt::Landed { commit: two, .. },
    ) = (&first, &second)
    else {
        panic!("two landings: {first:?} {second:?}");
    };
    assert_ne!(landed_change(&first), landed_change(&second));
    assert_eq!(created(&first).keys().collect::<Vec<_>>(), ["api"]);
    assert_eq!(created(&second).keys().collect::<Vec<_>>(), ["ui"]);
    assert_eq!(git(&world.repo, &["rev-parse", MAIN_BRANCH]), *two);
    assert_eq!(git(&world.repo, &["rev-parse", &format!("{two}~1")]), *one);
    assert_eq!(
        git(&world.repo, &["rev-parse", &format!("{one}~1")]),
        before
    );
    for slug in ["design-the-api", "design-the-ui"] {
        assert_eq!(tasks_named(&world, slug), 1, "{slug}");
    }
    assert_eq!(open_changes(&world, &run), 0);
}

// Two fields of one key waiting for approval at once each keep their landing: both show, and a
// stopped run abandons both.
#[gpui::test]
async fn two_fields_of_one_key_waiting_to_land_are_both_abandoned_when_the_run_stops(
    cx: &mut TestAppContext,
) {
    let mut world = World::new(cx, Approval::ClosedHook);
    let before = git(&world.repo, &["rev-parse", MAIN_BRANCH]);
    let mut events = world.repo.landing_events();
    let run = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "set", "task": "a", "goal": "Goal a, unused" }] }),
    );
    let [submission] = world.tick_to_submissions().try_into().unwrap();
    let waiting = |event: &LandingEvent| matches!(event, LandingEvent::Waiting { reason, .. } if reason.to_string().starts_with("waiting for approval"));

    let sink = world.sink.clone();
    let one = field_request(
        &world,
        &submission,
        "create_children#1",
        "api",
        "Design the API",
    );
    let first = cx.update(|cx| sink.submit(one, cx));
    let (first_change, _) = wait_for_event(&mut events, |_, event| waiting(event)).await;
    let two = field_request(
        &world,
        &submission,
        "create_children#2",
        "ui",
        "Design the UI",
    );
    let second = cx.update(|cx| sink.submit(two, cx));
    let (second_change, _) = wait_for_event(&mut events, |change, event| {
        change != first_change && waiting(event)
    })
    .await;

    let pending = world.sink.pending();
    assert_eq!(pending.borrow().len(), 2);
    let line = cx.update(|cx| LandingStatus(pending.clone()).status(&run, &plan_key(), cx));
    assert_eq!(line.unwrap().line, approval_wait_line(PROJECT_TITLE));

    cx.update(|cx| sink.run_stopped(&run, cx));
    let (first, second) = futures::join!(first, second);
    for receipt in [&first, &second] {
        assert!(
            matches!(receipt, GraphEditReceipt::Refused { .. }),
            "{receipt:?}"
        );
    }
    for change in [&first_change, &second_change] {
        assert_eq!(
            world.repo.change(change).unwrap().unwrap().state,
            ChangeState::Abandoned
        );
    }
    assert!(pending.borrow().is_empty());
    assert_eq!(git(&world.repo, &["rev-parse", MAIN_BRANCH]), before);
    assert_eq!(open_changes(&world, &run), 0);
}

fn copy_author() -> Author {
    let mut author = Author::workflow("planner");
    author.run = Some("run-1".to_string());
    author.step = Some("plan".to_string());
    author
}

async fn make_copy(world: &World, name: &str) -> bongos_project_repo::WorkingCopy {
    let prefix = world.repo.land_options().branch_prefix;
    world
        .repo
        .create_working_copy(name, &prefix, &copy_author(), now())
        .await
        .unwrap()
}

fn name_taken(error: &anyhow::Error, name: &str) -> bool {
    matches!(
        error.downcast_ref::<RepoError>(),
        Some(RepoError::WorkingCopyExists { name: taken }) if taken == name
    )
}

#[gpui::test]
async fn a_free_working_copy_name_is_used_as_it_is(cx: &mut TestAppContext) {
    let world = World::new(cx, Approval::Hook);
    let copy = crate::edits::working_copy_named(&world.repo, "alpha", &copy_author(), now())
        .await
        .unwrap();
    assert_eq!(copy.path, world.repo.working_copy_path("alpha"));
}

#[gpui::test]
async fn a_name_an_earlier_copy_kept_gets_the_next_number(cx: &mut TestAppContext) {
    let world = World::new(cx, Approval::Hook);
    let first = make_copy(&world, "alpha").await;
    let second = crate::edits::working_copy_named(&world.repo, "alpha", &copy_author(), now())
        .await
        .unwrap();
    let third = crate::edits::working_copy_named(&world.repo, "alpha", &copy_author(), now())
        .await
        .unwrap();
    assert_eq!(second.path, world.repo.working_copy_path("alpha-2"));
    assert_eq!(third.path, world.repo.working_copy_path("alpha-3"));
    assert!(first.path.exists());
    assert_ne!(first.change_id, second.change_id);
}

// The loser of a race for one name sees the winner's copy at its check, which is what pre-creating
// the name stands for: it gets WorkingCopyExists by downcast, takes the next name, and the
// winner's copy is untouched.
#[gpui::test]
async fn a_creator_that_loses_a_race_for_a_name_takes_the_next_one(cx: &mut TestAppContext) {
    let world = World::new(cx, Approval::Hook);
    let winner = make_copy(&world, "alpha").await;
    let prefix = world.repo.land_options().branch_prefix;
    let refused = world
        .repo
        .create_working_copy("alpha", &prefix, &copy_author(), now())
        .await
        .unwrap_err();
    assert!(name_taken(&refused, "alpha"), "{refused:#}");
    assert_eq!(
        refused.to_string(),
        "there is already a working copy named alpha"
    );

    let loser = crate::edits::working_copy_named(&world.repo, "alpha", &copy_author(), now())
        .await
        .unwrap();
    assert_eq!(loser.path, world.repo.working_copy_path("alpha-2"));
    assert_ne!(loser.change_id, winner.change_id);
    let row = world.repo.change(&winner.change_id).unwrap().unwrap();
    assert_eq!(row.state, ChangeState::Open);
    assert_eq!(row.branch, winner.branch);
    assert!(winner.path.exists());
}

#[gpui::test]
async fn another_create_failure_is_returned_at_once(cx: &mut TestAppContext) {
    let world = World::new(cx, Approval::Hook);
    let error = crate::edits::working_copy_named(&world.repo, "", &copy_author(), now())
        .await
        .unwrap_err();
    assert!(error.downcast_ref::<RepoError>().is_none(), "{error:#}");
    assert!(error.to_string().contains("needs a name"), "{error:#}");
    assert!(!working_copies_left(&world));
}

#[gpui::test]
async fn with_all_twenty_names_taken_the_last_error_is_working_copy_exists(
    cx: &mut TestAppContext,
) {
    let world = World::new(cx, Approval::Hook);
    make_copy(&world, "alpha").await;
    for attempt in 2..=20 {
        make_copy(&world, &format!("alpha-{attempt}")).await;
    }
    let error = crate::edits::working_copy_named(&world.repo, "alpha", &copy_author(), now())
        .await
        .unwrap_err();
    assert!(name_taken(&error, "alpha-20"), "{error:#}");
    assert!(!world.repo.working_copy_path("alpha-21").exists());
}
