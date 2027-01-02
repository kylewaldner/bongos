//! The engine's settlement map ([`EngineState::settlements`]) through a run that lands its graph
//! edits at its end: a second settle while the landing waits is taken once after it, a cancel
//! during the landing marks it and waits for its end, a cancel after it is an ordinary cancel,
//! and a restart during it keeps each attempt's entry apart. A sink answers when the test says.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use futures::channel::oneshot;
use gpui::{App, Task as GpuiTask, TestAppContext};

use super::*;
use crate::graph_edits::{
    GraphEditReceipt, GraphEditRequest, GraphEditSink, GraphEditSinks, RUN_END_CANCEL_NOTE,
    RunEndRequest,
};
use crate::task_link::{MERGE_GATE, MERGE_QUESTION};
use crate::test_world::{
    LEAF, Linked, World, auto_runner, linked, with_workflow, write_definition,
};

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

/// A sink that stages every batch and answers each `before_end` when the test does.
#[derive(Default)]
struct WaitingSink {
    asked: RefCell<Vec<(u32, oneshot::Sender<Result<(), String>>)>>,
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
        self.asked.borrow_mut().push((request.attempt, answer));
        cx.spawn(async move |_| {
            answered
                .await
                .unwrap_or_else(|_| Err("the test dropped the answer".to_string()))
        })
    }

    fn run_stopped(&self, run_id: &str, _cx: &mut App) {
        self.stopped.borrow_mut().push(run_id.to_string());
    }

    fn run_handed_over(&self, _run_id: &str, _cx: &mut App) {}
}

impl WaitingSink {
    fn attempts(&self) -> Vec<u32> {
        self.asked
            .borrow()
            .iter()
            .map(|(attempt, _)| *attempt)
            .collect()
    }

    /// Answers the `before_end` of attempt `attempt`.
    fn answer(&self, attempt: u32, result: Result<(), String>) {
        let mut asked = self.asked.borrow_mut();
        let position = asked
            .iter()
            .position(|(asked, _)| *asked == attempt)
            .expect("before_end of the attempt was asked");
        asked.remove(position).1.send(result).unwrap();
    }
}

/// An engine over a fresh world whose run of `ender` waits in its run-end landing.
fn landing_run(cx: &mut TestAppContext) -> (World, Rc<WaitingSink>, Linked, String) {
    let world = World::new();
    write_definition(world.profile(), "ender", ENDER);
    let sink = Rc::new(WaitingSink::default());
    cx.update(|cx| GraphEditSinks::set(sink.clone(), cx));
    let mut runner = auto_runner();
    runner.script(
        "work",
        serde_json::json!({
            "edits": { "ops": [{ "op": "create", "parent": LEAF, "goal": "More" }] },
            "summary": "done",
        }),
    );
    let linked = linked(&world, runner, cx);
    linked
        .engine
        .lifecycle()
        .runtime_mut()
        .set_graph_edits(true);
    let run = linked.start(with_workflow("ender"), cx);
    linked.drive(cx);
    assert_eq!(sink.attempts(), [1]);
    (world, sink, linked, run)
}

/// The settlement entry of attempt `attempt` of `run`, copied out.
fn entry(linked: &Linked, run: &str, attempt: u32) -> Option<EndSettlement> {
    linked
        .engine
        .state()
        .settlements
        .get(&AttemptId::new(run, attempt))
        .copied()
}

const LANDING: EndSettlement = EndSettlement {
    phase: SettlePhase::Landing { cancel: false },
    resettle: false,
};

// A second settle while the landing waits only marks the entry; a failed landing still leaves
// the landing phase before the run fails, and the resettle is taken once, landing nothing again.
#[gpui::test]
fn a_resettle_while_landing_is_taken_once_after_a_failed_landing(cx: &mut TestAppContext) {
    let (_world, sink, linked, run) = landing_run(cx);
    assert_eq!(entry(&linked, &run, 1), Some(LANDING));

    cx.update(|cx| linked.engine.settle_run(run.clone(), cx));
    cx.run_until_parked();
    assert_eq!(
        entry(&linked, &run, 1),
        Some(EndSettlement {
            resettle: true,
            ..LANDING
        })
    );
    assert_eq!(
        sink.attempts(),
        [1],
        "no second landing while one is in flight"
    );

    sink.answer(1, Err("conflict in tasks/a/task.toml".to_string()));
    linked.drive(cx);
    assert_eq!(linked.status(&run), RunStatus::Failed);
    assert_eq!(entry(&linked, &run, 1), None);
    assert!(
        sink.attempts().is_empty(),
        "the failed run is not landed again"
    );
    assert!(linked.engine.state().settlements.is_empty());
}

// A cancel during the landing marks it and waits; the change that lands anyway ends the run
// Succeeded with the note, and the entry goes.
#[gpui::test]
fn a_cancel_during_landing_then_a_landed_change_ends_succeeded_with_the_note(
    cx: &mut TestAppContext,
) {
    let (_world, sink, linked, run) = landing_run(cx);

    cx.update(|cx| linked.engine.cancel(&run, cx)).unwrap();
    assert_eq!(
        entry(&linked, &run, 1),
        Some(EndSettlement {
            phase: SettlePhase::Landing { cancel: true },
            resettle: false,
        })
    );
    assert!(linked.engine.is_cancelling(&run, 1));
    assert_eq!(*sink.stopped.borrow(), std::slice::from_ref(&run));
    assert_eq!(linked.status(&run), RunStatus::WaitingOnYou);

    sink.answer(1, Ok(()));
    linked.drive(cx);
    assert_eq!(linked.status(&run), RunStatus::Succeeded);
    let state = linked.engine.lifecycle().state(&run).unwrap();
    assert_eq!(state.end_note.as_deref(), Some(RUN_END_CANCEL_NOTE));
    assert!(linked.merges.lock().unwrap().is_empty());
    assert_eq!(entry(&linked, &run, 1), None);
    assert!(!linked.engine.is_cancelling(&run, 1));
}

// Once the landing ended the entry is gone: a cancel then is an ordinary cancel, marks nothing
// and ends the run Cancelled at once.
#[gpui::test]
fn a_cancel_after_the_landing_ended_is_an_ordinary_cancel(cx: &mut TestAppContext) {
    let (_world, sink, linked, run) = landing_run(cx);

    sink.answer(1, Ok(()));
    linked.drive(cx);
    assert_eq!(
        linked.open_gates(&run),
        [(MERGE_GATE.to_string(), MERGE_QUESTION.to_string())]
    );
    assert_eq!(entry(&linked, &run, 1), None);

    cx.update(|cx| linked.engine.cancel(&run, cx)).unwrap();
    assert_eq!(entry(&linked, &run, 1), None);
    assert!(!linked.engine.is_cancelling(&run, 1));
    linked.drive(cx);
    assert_eq!(linked.status(&run), RunStatus::Cancelled);
    assert_eq!(
        linked.engine.lifecycle().state(&run).unwrap().end_note,
        None
    );
    assert!(linked.merges.lock().unwrap().is_empty());
    assert!(sink.attempts().is_empty());
}

// A restart during the landing: each attempt has its own entry, the earlier one's goes when its
// landing ends, and the new attempt's once it settles.
#[gpui::test]
fn a_restart_during_landing_keeps_each_attempts_entry(cx: &mut TestAppContext) {
    let (_world, sink, linked, run) = landing_run(cx);

    let restarted = cx.update(|cx| linked.engine.restart(&run, cx)).unwrap();
    assert_eq!(restarted, run);
    linked.drive(cx);
    assert_eq!(sink.attempts(), [1, 2]);
    assert_eq!(entry(&linked, &run, 1), Some(LANDING));
    assert_eq!(entry(&linked, &run, 2), Some(LANDING));

    sink.answer(1, Err("the change was abandoned".to_string()));
    linked.drive(cx);
    assert_eq!(entry(&linked, &run, 1), None);
    assert_eq!(entry(&linked, &run, 2), Some(LANDING));
    assert_eq!(linked.status(&run), RunStatus::WaitingOnYou);

    sink.answer(2, Ok(()));
    linked.drive(cx);
    assert_eq!(
        linked.open_gates(&run),
        [(MERGE_GATE.to_string(), MERGE_QUESTION.to_string())]
    );
    assert!(linked.engine.state().settlements.is_empty());
}
