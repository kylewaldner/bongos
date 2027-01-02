//! The engine's wiring of a run that lands its graph edits at its end (feature 52, D4): its
//! success end waits in the sink's `before_end`, Waiting on you, before anything merges or
//! completes; a failed landing fails the run at its last key, and `workflow: retry step` reaches
//! the end and lands again; a cancel tells the sink; a run that does not land at its end never
//! calls it. A child of the lifecycle tests, with a sink that answers when the test says.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use bongos_workflow_model::FailureReason;
use bongos_workflow_model::definition::Scope;
use futures::channel::oneshot;
use gpui::{App, Task as GpuiTask, TestAppContext};

use super::task_link_tests::{auto_runner, linked};
use super::*;
use crate::graph_edits::{
    GraphEditReceipt, GraphEditRequest, GraphEditSink, GraphEditSinks, RUN_END_FAILED_PREFIX,
    RUN_END_LANDING, RunEndRequest,
};
use crate::task_link::{MERGE_GATE, gate_key};

const ENDER: &str = r#"
schema = 1
name = "ender"
start = "work"

[graph_edits]
scope = "own-subtree"
land_at = "run-end"

[nodes.work]
kind = "agent"
prompt = "work.md"
output = { edits = { type = "graph_edits" }, summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// One `before_end` the sink was asked for: what it was told, and the answer to give.
struct Asked {
    run: String,
    attempt: u32,
    last_key: Option<NodeKey>,
    batches: usize,
    answer: oneshot::Sender<Result<(), String>>,
}

/// A sink that stages every batch with no created task and answers each `before_end` when the
/// test does.
#[derive(Default)]
struct WaitingSink {
    asked: RefCell<Vec<Asked>>,
    stopped: RefCell<Vec<String>>,
    handed: RefCell<Vec<String>>,
}

impl GraphEditSink for WaitingSink {
    fn submit(&self, _request: GraphEditRequest, _cx: &mut App) -> GpuiTask<GraphEditReceipt> {
        GpuiTask::ready(GraphEditReceipt::Staged {
            project: "p".to_string(),
            created: BTreeMap::new(),
        })
    }

    fn before_end(&self, request: RunEndRequest, cx: &mut App) -> GpuiTask<Result<(), String>> {
        let (answer, answered) = oneshot::channel();
        self.asked.borrow_mut().push(Asked {
            run: request.run_id.clone(),
            attempt: request.attempt,
            last_key: request.last_key.clone(),
            batches: request.batches.len(),
            answer,
        });
        cx.spawn(async move |_| {
            answered
                .await
                .unwrap_or_else(|_| Err("the test dropped the answer".to_string()))
        })
    }

    fn run_stopped(&self, run_id: &str, _cx: &mut App) {
        self.stopped.borrow_mut().push(run_id.to_string());
    }

    fn run_handed_over(&self, run_id: &str, _cx: &mut App) {
        self.handed.borrow_mut().push(run_id.to_string());
    }
}

fn world_with_ender() -> World {
    let world = World::new();
    write_definition(world.profile(), "ender", ENDER);
    world
}

fn with_sink(cx: &mut TestAppContext) -> Rc<WaitingSink> {
    let sink = Rc::new(WaitingSink::default());
    cx.update(|cx| GraphEditSinks::set(sink.clone(), cx));
    sink
}

fn edits_runner() -> FakeRunner {
    let mut runner = auto_runner();
    runner.script(
        "work",
        serde_json::json!({
            "edits": { "ops": [{ "op": "create", "parent": LEAF, "goal": "More" }] },
            "summary": "done",
        }),
    );
    runner
}

fn answer(sink: &WaitingSink, result: Result<(), String>) {
    let asked = sink.asked.borrow_mut().pop().expect("before_end was asked");
    asked.answer.send(result).unwrap();
}

/// Answers the `before_end` of attempt `attempt`.
fn answer_attempt(sink: &WaitingSink, attempt: u32, result: Result<(), String>) {
    let mut asked = sink.asked.borrow_mut();
    let position = asked
        .iter()
        .position(|asked| asked.attempt == attempt)
        .expect("before_end of the attempt was asked");
    asked.remove(position).answer.send(result).unwrap();
}

fn start_ender(linked: &super::task_link_tests::Linked, cx: &mut TestAppContext) -> String {
    linked
        .engine
        .lifecycle()
        .runtime_mut()
        .set_graph_edits(true);
    let run = linked.start(with_workflow("ender"), cx);
    linked.drive(cx);
    run
}

fn work_key() -> NodeKey {
    NodeKey::new("work", 1)
}

// The success end waits for the landing, Waiting on you, with nothing merged or completed; a
// refused landing fails the run at its last key, and a retry step lands again and then settles.
#[gpui::test]
fn a_run_end_run_lands_before_it_settles_and_a_refusal_fails_it_at_its_last_key(
    cx: &mut TestAppContext,
) {
    let world = world_with_ender();
    let sink = with_sink(cx);
    let linked = linked(&world, edits_runner(), cx);
    let run = start_ender(&linked, cx);

    {
        let asked = sink.asked.borrow();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].run, run);
        assert_eq!(asked[0].last_key, Some(work_key()));
        assert_eq!(asked[0].batches, 1);
    }
    assert_eq!(linked.status(&run), RunStatus::WaitingOnYou);
    assert!(linked.open_gates(&run).is_empty(), "nothing offered yet");
    assert!(linked.merges.lock().unwrap().is_empty());
    let state = linked.engine.lifecycle().state(&run).unwrap();
    assert_eq!(state.ending, Some(None));
    assert_eq!(crate::present::gates::reasons(&state), [RUN_END_LANDING]);
    // Waiting, it holds no run slot and is never queued.
    assert!(!linked.engine.lifecycle().runtime().is_queued(&run));

    answer(&sink, Err("conflict in tasks/a/task.toml".to_string()));
    linked.drive(cx);
    assert_eq!(linked.status(&run), RunStatus::Failed);
    let state = linked.engine.lifecycle().state(&run).unwrap();
    assert_eq!(state.ending, None, "Ended clears the ending");
    let (_, failure) = state.ended.unwrap();
    let failure = failure.unwrap();
    assert_eq!(failure.reason, FailureReason::GraphEditRefused);
    assert_eq!(failure.node, Some(work_key()));
    assert_eq!(
        failure.detail,
        format!("{RUN_END_FAILED_PREFIX}: conflict in tasks/a/task.toml")
    );
    assert!(linked.merges.lock().unwrap().is_empty());

    cx.update(|cx| linked.engine.retry(&run, None, false, cx))
        .unwrap();
    linked.drive(cx);
    assert_eq!(sink.asked.borrow().len(), 1, "the end is reached again");
    answer(&sink, Ok(()));
    linked.drive(cx);
    // Landed: the run settles as any other, offering its final merge.
    assert_eq!(
        linked.open_gates(&run),
        [(
            MERGE_GATE.to_string(),
            crate::task_link::MERGE_QUESTION.to_string()
        )]
    );
    // Once the gate closes the end is offered again and the landing is asked again: the sink is
    // idempotent by run (the real one finds the change landed), and only then does it end.
    linked.approve(&run, MERGE_GATE, cx);
    assert_eq!(sink.asked.borrow().len(), 1);
    assert_eq!(linked.status(&run), RunStatus::WaitingOnYou);
    answer(&sink, Ok(()));
    linked.drive(cx);
    assert_eq!(linked.status(&run), RunStatus::Succeeded);
    assert_eq!(linked.merges.lock().unwrap().len(), 1);
}

// A cancel while the landing waits tells the sink, which abandons what it holds open.
#[gpui::test]
fn a_cancel_while_the_run_end_landing_waits_tells_the_sink(cx: &mut TestAppContext) {
    let world = world_with_ender();
    let sink = with_sink(cx);
    let linked = linked(&world, edits_runner(), cx);
    let run = start_ender(&linked, cx);
    assert_eq!(sink.asked.borrow().len(), 1);

    cx.update(|cx| linked.engine.cancel(&run, cx)).unwrap();
    assert_eq!(*sink.stopped.borrow(), std::slice::from_ref(&run));
    // The cancel waits for the landing's end: the change may hold the landing lock.
    linked.drive(cx);
    assert_eq!(linked.status(&run), RunStatus::WaitingOnYou);
    answer(&sink, Err("the change was abandoned".to_string()));
    linked.drive(cx);
    assert_eq!(linked.status(&run), RunStatus::Cancelled);
    let state = linked.engine.lifecycle().state(&run).unwrap();
    assert_eq!(state.end_note, None);
    assert!(linked.merges.lock().unwrap().is_empty());
}

// A cancel that came once the change held the landing lock (46 refused to abandon it), whose
// change then landed: the run ends Succeeded with the note, and nothing else of its settlement
// runs (no merge offered).
#[gpui::test]
fn a_cancel_whose_change_lands_anyway_ends_the_run_succeeded_with_the_note(
    cx: &mut TestAppContext,
) {
    let world = world_with_ender();
    let sink = with_sink(cx);
    let linked = linked(&world, edits_runner(), cx);
    let run = start_ender(&linked, cx);

    cx.update(|cx| linked.engine.cancel(&run, cx)).unwrap();
    answer(&sink, Ok(()));
    linked.drive(cx);
    assert_eq!(linked.status(&run), RunStatus::Succeeded);
    let state = linked.engine.lifecycle().state(&run).unwrap();
    assert_eq!(
        state.end_note.as_deref(),
        Some(crate::graph_edits::RUN_END_CANCEL_NOTE)
    );
    assert_eq!(
        crate::graph_edits::RUN_END_CANCEL_NOTE,
        "cancel arrived after the graph edits landed"
    );
    assert!(!state.cancelled);
    assert!(linked.open_gates(&run).is_empty());
    assert!(linked.merges.lock().unwrap().is_empty());
}

// 48's handover of a run waiting at its end: the engine tells the sink, which drops its landing
// here, and the run leaves this engine without being interrupted; the landing's late end settles
// nothing here.
#[gpui::test]
fn a_handover_of_an_ending_run_tells_the_sink_and_settles_nothing_here(cx: &mut TestAppContext) {
    let world = world_with_ender();
    let sink = with_sink(cx);
    let linked = linked(&world, edits_runner(), cx);
    let run = start_ender(&linked, cx);
    assert_eq!(sink.asked.borrow().len(), 1);

    cx.update(|cx| {
        linked
            .engine
            .hand_over_runs(4242, std::slice::from_ref(&run), cx)
    });
    assert_eq!(*sink.handed.borrow(), std::slice::from_ref(&run));
    assert!(sink.stopped.borrow().is_empty(), "never abandoned here");
    assert!(linked.engine.live_run(&run).is_none());
    answer(
        &sink,
        Err(crate::graph_edits::RUN_END_HANDED_OVER.to_string()),
    );
    linked.drive(cx);
    assert!(linked.engine.live_run(&run).is_none());
    assert!(linked.merges.lock().unwrap().is_empty());
}

// A run whose definition lands per step settles as today: the sink is never asked.
#[gpui::test]
fn a_run_that_does_not_land_at_its_end_never_asks_the_sink(cx: &mut TestAppContext) {
    let world = World::new();
    let sink = with_sink(cx);
    let linked = linked(&world, auto_runner(), cx);
    let run = linked.start(with_workflow("single"), cx);
    linked.drive(cx);

    assert!(sink.asked.borrow().is_empty());
    assert_eq!(linked.engine.lifecycle().state(&run).unwrap().ending, None);
    assert_eq!(
        linked.open_gates(&run),
        [(
            MERGE_GATE.to_string(),
            crate::task_link::MERGE_QUESTION.to_string()
        )]
    );
    cx.update(|cx| linked.engine.approve(&run, &gate_key(MERGE_GATE), None, cx))
        .unwrap();
    linked.drive(cx);
    assert_eq!(linked.status(&run), RunStatus::Succeeded);
}

// A restart while the landing waits tells the sink the attempt stopped; the new attempt reaches its
// own end and its own landing is asked for, although the earlier attempt's is still in flight;
// the earlier landing's late answer settles nothing, and the new attempt's answer settles the run.
#[gpui::test]
fn a_restart_while_the_run_end_landing_waits_lands_and_settles_the_new_attempt(
    cx: &mut TestAppContext,
) {
    let world = world_with_ender();
    let sink = with_sink(cx);
    let linked = linked(&world, edits_runner(), cx);
    let run = start_ender(&linked, cx);
    assert_eq!(sink.asked.borrow().len(), 1);
    assert_eq!(sink.asked.borrow()[0].attempt, 1);

    let restarted = cx.update(|cx| linked.engine.restart(&run, cx)).unwrap();
    assert_eq!(restarted, run);
    assert_eq!(*sink.stopped.borrow(), std::slice::from_ref(&run));
    linked.drive(cx);
    {
        let asked = sink.asked.borrow();
        assert_eq!(
            asked.iter().map(|asked| asked.attempt).collect::<Vec<_>>(),
            [1, 2],
            "the new attempt is not left to the earlier one's settlement"
        );
        assert_eq!(asked[1].run, run);
        assert_eq!(asked[1].batches, 1);
    }
    assert_eq!(linked.status(&run), RunStatus::WaitingOnYou);

    // The earlier attempt's landing ends (its change abandoned): nothing is settled with it.
    answer_attempt(&sink, 1, Err("the change was abandoned".to_string()));
    linked.drive(cx);
    assert_eq!(linked.status(&run), RunStatus::WaitingOnYou);
    let state = linked.engine.lifecycle().state(&run).unwrap();
    assert_eq!(state.ended, None);
    assert_eq!(state.ending, Some(None));
    assert!(linked.merges.lock().unwrap().is_empty());

    answer_attempt(&sink, 2, Ok(()));
    linked.drive(cx);
    assert_eq!(
        linked.open_gates(&run),
        [(
            MERGE_GATE.to_string(),
            crate::task_link::MERGE_QUESTION.to_string()
        )]
    );
    linked.approve(&run, MERGE_GATE, cx);
    answer_attempt(&sink, 2, Ok(()));
    linked.drive(cx);
    assert_eq!(linked.status(&run), RunStatus::Succeeded);
    assert_eq!(linked.merges.lock().unwrap().len(), 1);
    assert!(sink.asked.borrow().is_empty());
}

// Once the landing ended and the run waits on its final merge, it says only that: the landing's
// reason is gone although `Ending` stays until the run ends.
#[gpui::test]
fn a_run_waiting_on_its_merge_after_the_landing_no_longer_shows_the_landing(
    cx: &mut TestAppContext,
) {
    let world = world_with_ender();
    let sink = with_sink(cx);
    let linked = linked(&world, edits_runner(), cx);
    let run = start_ender(&linked, cx);
    answer(&sink, Ok(()));
    linked.drive(cx);

    let state = linked.engine.lifecycle().state(&run).unwrap();
    assert!(state.ending.is_some(), "only Ended clears it");
    assert_eq!(linked.open_gates(&run).len(), 1);
    let reasons = crate::present::gates::reasons(&state);
    assert!(!reasons.is_empty());
    assert!(
        !reasons.iter().any(|reason| reason == RUN_END_LANDING),
        "{reasons:?}"
    );
    let lifecycle = linked.engine.lifecycle();
    assert_eq!(
        cx.update(|cx| crate::graph_edits::run_end_line(&lifecycle, &run, cx)),
        None
    );
}

const STEPPER: &str = r#"
schema = 1
name = "stepper"
start = "work"

[graph_edits]
scope = "own-subtree"

[nodes.work]
kind = "agent"
prompt = "work.md"
output = { edits = { type = "graph_edits" }, summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// What a per-step request told the sink.
#[derive(Debug, PartialEq)]
struct Told {
    run: String,
    attempt: u32,
    node: NodeKey,
    workflow: String,
    scope: Option<Scope>,
    hash: String,
    layer: String,
    task: String,
}

/// A sink that answers each per-step request with a landing.
#[derive(Default)]
struct LandingSink {
    asked: RefCell<Vec<Told>>,
}

impl GraphEditSink for LandingSink {
    fn submit(&self, mut request: GraphEditRequest, _cx: &mut App) -> GpuiTask<GraphEditReceipt> {
        self.asked.borrow_mut().push(Told {
            run: request.run_id.clone(),
            attempt: request.attempt,
            node: request.node.clone(),
            workflow: request.workflow.clone(),
            scope: request.decl.as_ref().map(|decl| decl.scope.value),
            hash: request.definition_hash.clone(),
            layer: request.layer.clone(),
            task: request.run_task.clone(),
        });
        // The answer is not awaited: the receipt is ready at once.
        drop(request.tell_submitted(crate::graph_edits::SubmittedChange {
            project: "p".to_string(),
            change_id: "change-1".to_string(),
        }));
        GpuiTask::ready(GraphEditReceipt::Landed {
            project: "p".to_string(),
            change_id: "change-1".to_string(),
            commit: "c0ffee".to_string(),
            created: BTreeMap::new(),
        })
    }
}

// The engine hands a step's graph edits to the sink with what its record says of the run (its
// attempt, workflow, declaration, definition hash, layer and task), records the submission and
// the landing, and `live_run` reads the same run: its record, current attempt, state and
// definition. A run it does not hold reads as none.
#[gpui::test]
fn the_engine_submits_a_steps_graph_edits_and_live_run_reads_the_run(cx: &mut TestAppContext) {
    let world = World::new();
    write_definition(world.profile(), "stepper", STEPPER);
    let sink = Rc::new(LandingSink::default());
    cx.update(|cx| GraphEditSinks::set(sink.clone(), cx));
    let linked = linked(&world, edits_runner(), cx);
    linked
        .engine
        .lifecycle()
        .runtime_mut()
        .set_graph_edits(true);
    let run = linked.start(with_workflow("stepper"), cx);
    linked.drive(cx);

    let live = linked.engine.live_run(&run).expect("the run is live");
    assert_eq!(live.record.id, run);
    assert_eq!(live.record.workflow, "stepper");
    assert_eq!(live.record.layer, "profile");
    assert_eq!(live.attempt.n, 1);
    assert!(live.attempt.definition_hash.starts_with("fnv1a64:"));
    assert_eq!(live.definition.name, "stepper");
    assert!(live.definition.graph_edits.is_some());
    // The receipt ended the hold: the landing is recorded for later nodes to read.
    assert_eq!(live.state.graph_edits["work"].commit, "c0ffee");
    assert!(live.state.running.is_empty());
    assert_eq!(
        *sink.asked.borrow(),
        vec![Told {
            run: run.clone(),
            attempt: 1,
            node: work_key(),
            workflow: "stepper".to_string(),
            scope: Some(Scope::OwnSubtree),
            hash: live.attempt.definition_hash.clone(),
            layer: "profile".to_string(),
            task: LEAF.to_string(),
        }]
    );
    // The index any thread may hold reads the same; a run of an old-format project has no
    // project repository, and a run the engine does not hold reads as none.
    let index = linked.engine.live_run_index();
    assert_eq!(index.live_run(&run), Some(live));
    assert!(index.project_of(&run).is_none());
    assert!(
        linked
            .engine
            .live_run("01900000-0000-7000-8000-000000000999")
            .is_none()
    );
}

const PROBED: &str = r#"
schema = 1
name = "probed"
start = "probe"

[nodes.probe]
kind = "program"
use = "group-finish-guard"
output = { link = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// A built-in that records whether the run had a documents view when each try started, and
/// fails the try.
#[derive(Default)]
struct ViewProbe {
    seen: std::sync::Mutex<Vec<bool>>,
}

impl crate::builtin_nodes::BuiltinNode for ViewProbe {
    fn start(
        &self,
        start: crate::builtin_nodes::BuiltinStart<'_>,
    ) -> Result<(), bongos_workflow_model::Failure> {
        let run_dir = &start.binding.expect("bound").run_dir;
        self.seen
            .lock()
            .unwrap()
            .push(crate::present::documents_view::MaterializedView::load(run_dir).is_some());
        Err(bongos_workflow_model::Failure::new(
            FailureReason::DocumentRefused,
            Some(start.key.clone()),
            "probe",
        ))
    }

    fn poll(&self) -> Vec<crate::runtime::Finish> {
        Vec::new()
    }

    fn stop(&self, _tries: &[(String, NodeKey)]) {}
}

// A restart builds the new attempt's documents view before the attempt's first node starts: a
// node never sees the view the previous attempt left behind.
#[gpui::test]
fn a_restarted_attempts_first_node_never_sees_the_previous_attempts_view(cx: &mut TestAppContext) {
    let world = World::new();
    write_definition(world.profile(), "probed", PROBED);
    let linked = linked(&world, auto_runner(), cx);
    let probe = Arc::new(ViewProbe::default());
    let builtins = crate::builtin_nodes::BuiltinNodes::default();
    builtins.insert("group-finish-guard", probe.clone());
    linked
        .engine
        .lifecycle()
        .runtime_mut()
        .set_builtins(builtins);

    let run = linked.start(with_workflow("probed"), cx);
    linked.drive(cx);
    assert_eq!(*probe.seen.lock().unwrap(), [false]);
    let run_dir = linked.engine.lifecycle().binding(&run).unwrap().run_dir;
    std::fs::create_dir_all(&run_dir).unwrap();
    // A record that parses, so the probe would see it if it ran before the old view is removed.
    std::fs::write(
        run_dir.join(crate::present::documents_view::VIEW_RECORD),
        r#"{"view":{"commit":"stale"},"task_path":"definitions/probed/documents"}"#,
    )
    .unwrap();
    assert!(crate::present::documents_view::MaterializedView::load(&run_dir).is_some());

    cx.update(|cx| linked.engine.restart(&run, cx)).unwrap();
    linked.drive(cx);
    // Project writes are off, so the new attempt has no view: the old one was removed before the
    // new attempt's first node started.
    assert_eq!(*probe.seen.lock().unwrap(), [false, false]);
}
