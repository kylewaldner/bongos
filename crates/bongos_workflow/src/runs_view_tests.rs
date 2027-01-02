use std::panic::{AssertUnwindSafe, catch_unwind};

use gpui::TestAppContext;

use crate::lifecycle::RunStatus;
use crate::runtime::fake::FakeRunner;
use crate::test_world::{LEAF, Linked, World, linked, with_workflow};

fn started(world: &World, cx: &mut TestAppContext) -> (Linked, String) {
    let linked = linked(world, FakeRunner::new(), cx);
    let run = linked.start(with_workflow("single"), cx);
    linked.drive(cx);
    (linked, run)
}

#[gpui::test]
fn a_read_sees_a_started_run(cx: &mut TestAppContext) {
    let world = World::new();
    let (linked, run) = started(&world, cx);
    let (status, task) = linked.engine.read(|view| {
        (
            view.status(&run),
            view.task_of(&run).map(str::to_string),
        )
    });
    assert_eq!(status, Some(RunStatus::Running));
    assert_eq!(task.as_deref(), Some(LEAF));
}

#[gpui::test]
fn the_view_exposes_every_read(cx: &mut TestAppContext) {
    let world = World::new();
    let (linked, run) = started(&world, cx);
    linked.engine.read(|view| {
        assert!(view.state(&run).is_some());
        assert!(view.record(&run).is_some());
        assert!(view.status(&run).is_some_and(RunStatus::is_active));
        assert!(view.current_attempt_dir(&run).is_some());
        let _ = view.consent_grant(&run);
        assert_eq!(view.consent_question(&run), None);
        assert!(view.worktree(&run).is_some());
        assert!(view.run_dir(&run).is_some());
        assert_eq!(view.task_of(&run), Some(LEAF));
        assert_eq!(view.active_runs(), vec![run.clone()]);
        assert_eq!(view.lane_runs(), vec![run.clone()]);
        assert!(!view.is_test_run(&run));
        assert_eq!(view.active_run_id(LEAF), Some(run.clone()));
        assert!(view.open_gates(&run).is_empty());
        assert_eq!(view.project_run(&run), None);
        assert_eq!(view.runs_under(&world.root), vec![run.clone()]);
        assert!(view.binding(&run).is_some());
        assert!(view.run(&run).is_some());
        assert!(view.shown(&run).is_some());
        assert_eq!(view.shown_runs(), vec![run.clone()]);
        assert_eq!(view.shown_active_runs(), vec![run.clone()]);
        assert!(view.events(&run).is_some_and(|events| !events.is_empty()));
        assert!(view.definition(&run).is_some());
        assert!(view.given_back(&run).is_none());
        assert!(view.state("no-such-run").is_none());
    });
}

#[cfg(debug_assertions)]
#[gpui::test]
#[should_panic(expected = "called inside WorkflowEngine::read")]
fn calling_back_into_the_engine_inside_a_read_panics(cx: &mut TestAppContext) {
    let world = World::new();
    let (linked, run) = started(&world, cx);
    linked
        .engine
        .read(|_| linked.engine.lifecycle().status(&run));
}

#[cfg(debug_assertions)]
#[gpui::test]
fn the_reading_flag_resets_after_a_read_and_after_a_panic(cx: &mut TestAppContext) {
    let world = World::new();
    let (linked, run) = started(&world, cx);
    linked.engine.read(|view| view.status(&run));
    assert!(linked.engine.lifecycle().status(&run).is_some());

    let engine = &linked.engine;
    let callback = catch_unwind(AssertUnwindSafe(|| {
        engine.read(|_| engine.lifecycle().status(&run))
    }));
    assert!(callback.is_err(), "a callback inside a read panics");
    let nested = catch_unwind(AssertUnwindSafe(|| {
        engine.read(|_| engine.read(|view| view.status(&run)))
    }));
    assert!(nested.is_err(), "a nested read panics");

    assert!(engine.lifecycle().status(&run).is_some());
    assert!(engine.read(|view| view.status(&run)).is_some());
}
