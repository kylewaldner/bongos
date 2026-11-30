//! The engine's wiring of a run that lands its graph edits at its end (feature 52, D4): its
//! success end waits in the sink's `before_end`, Waiting on you, before anything merges or
//! completes; a failed landing fails the run at its last key, and `workflow: retry step` reaches
//! the end and lands again; a cancel tells the sink; a run that does not land at its end never
//! calls it. A child of the lifecycle tests, with a sink that answers when the test says.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use bongos_workflow_model::FailureReason;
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
    assert_eq!(crate::gates::reasons(&state), [RUN_END_LANDING]);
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
    answer(&sink, Err("the change was abandoned".to_string()));
    linked.drive(cx);
    assert_eq!(linked.status(&run), RunStatus::Cancelled);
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
    let reasons = crate::gates::reasons(&state);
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
