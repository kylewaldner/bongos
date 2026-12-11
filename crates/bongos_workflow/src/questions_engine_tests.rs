//! Questions and decisions through the engine: an attended question holds with no process and
//! `WorkflowEngine::answer` resumes it; an unattended run's decision reaches the observers of
//! `WorkflowEngine::observe_decisions` (the feed the decisions store keeps). A child of the
//! lifecycle tests, so it shares their world and scripted runner; no process, no sleep.

use std::cell::RefCell;
use std::rc::Rc;

use bongos_workflow_model::record::Event;
use gpui::{BorrowAppContext as _, TestAppContext};
use serde_json::json;

use super::task_link_tests::{Linked, auto_runner, linked};
use super::*;
use crate::RunId;

const SESSION: &str = "sess-work-0001";

fn work() -> NodeKey {
    NodeKey::new("work", 1)
}

/// An engine over `world` with unattended runs on, whose `work` node asks a question first.
fn asking(world: &World, cx: &mut TestAppContext) -> Linked {
    let mut runner = auto_runner();
    runner.resumable = true;
    runner.session("work", SESSION);
    runner
        .script_next(
            "work",
            json!({
                "summary": "asked",
                "bongos_question": {
                    "question": "Which parser?",
                    "options": ["nom", "pest"],
                    "recommended": "pest",
                    "why": "both fit",
                },
            }),
        )
        .script("work", json!({ "summary": "done" }));
    let linked = linked(world, runner, cx);
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.unattended_runs.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    let mut settings = world.settings();
    settings.env_waits = true;
    linked.engine.lifecycle().set_settings(settings);
    linked
}

fn start(linked: &Linked, unattended: bool, cx: &mut TestAppContext) -> RunId {
    let mut request = StartRequest::new(LEAF);
    request.unattended = Some(UnattendedChoice {
        value: unattended,
        source: UnattendedSource::Start,
    });
    let run = linked.start(request, cx);
    linked.drive(cx);
    run
}

// Attended: the question holds with no try running, and the engine's answer resumes the session
// and the run goes on.
#[gpui::test]
fn an_attended_question_holds_until_the_engine_is_given_an_answer(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = asking(&world, cx);
    let run = start(&linked, false, cx);
    assert_eq!(linked.engine.held_questions(&run), [work()]);
    assert!(linked.engine.blocked_steps(&run).is_empty());
    {
        let state = linked.engine.lifecycle().state(&run).unwrap();
        assert!(state.running.is_empty(), "no try runs while it holds");
        assert!(state.ended.is_none());
        assert!(state.decisions.is_empty());
    }
    // Only a held key takes an answer.
    let wrong = NodeKey::new("work", 2);
    assert!(
        cx.update(|cx| linked.engine.answer(&run, &wrong, "pest", "ana", cx))
            .is_err()
    );

    cx.update(|cx| linked.engine.answer(&run, &work(), "pest", "ana", cx))
        .unwrap();
    linked.drive(cx);
    let lifecycle = linked.engine.lifecycle();
    let state = lifecycle.state(&run).unwrap();
    assert!(state.questions.is_empty());
    let events = lifecycle.runtime().events(&run).unwrap().to_vec();
    // The step finished with the answer and the run went on to its merge gate.
    assert!(state.ended.is_none());
    assert_eq!(
        lifecycle.open_gates(&run),
        [NodeKey::new("@merge", 1)],
        "{events:#?}"
    );
    assert!(events.iter().any(|event| matches!(
        event,
        Event::QuestionAnswered { key, answer, by } if *key == work() && answer == "pest" && by == "ana"
    )));
}

// Unattended: the question becomes a decision, which the engine hands to every observer once,
// with its run and task; the run goes on with the default.
#[gpui::test]
fn an_unattended_decision_reaches_the_decision_observers(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = asking(&world, cx);
    let seen: Rc<RefCell<Vec<crate::NewDecision>>> = Rc::default();
    let recorded = seen.clone();
    cx.update(|cx| {
        WorkflowEngine::observe_decisions(cx, move |decision, _| {
            recorded.borrow_mut().push(decision.clone())
        })
    });
    let run = start(&linked, true, cx);
    linked.drive(cx);

    let seen = seen.borrow();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].run, run);
    assert_eq!(seen[0].task_id, LEAF);
    assert_eq!(seen[0].decision.key, work());
    assert_eq!(seen[0].decision.decision.question, "Which parser?");
    assert_eq!(seen[0].decision.decision.default, "pest");
    assert!(linked.engine.held_questions(&run).is_empty());
    // The step went on with the default, and the run to its merge gate.
    assert_eq!(linked.engine.open_gates(&run), [NodeKey::new("@merge", 1)]);
}
