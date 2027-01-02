//! Tests of environment waits through the engine: with no probe a wait is `Ask` and only a person
//! clears it, the probe's action and rechecks (`probe now`), its refusal when nothing waits, and
//! what the Runs panel and run view say of a waiting run. A child of the lifecycle tests, so it
//! shares their world, definitions and scripted runner. Rechecks answer at once; nothing sleeps.

use std::cell::RefCell;
use std::collections::VecDeque;

use bongos_workflow_model::{ClearedBy, EnvWait, Failure, FailureReason, WaitAction, WaitKey};
use gpui::{App, BorrowAppContext as _, Task as GpuiTask, TestAppContext};

use super::task_link_tests::{Linked, linked};
use super::*;
use crate::env_waits::{EnvironmentProbe, EnvironmentProbes, Recheck};
use crate::present::runs_panel::RunRow;

/// A probe whose rechecks answer from a script, in order.
struct ScriptedProbe {
    action: WaitAction,
    answers: RefCell<VecDeque<Recheck>>,
}

impl EnvironmentProbe for ScriptedProbe {
    fn action_for(&self, _failure: &Failure) -> WaitAction {
        self.action
    }

    fn recheck(
        &self,
        _run: &str,
        _key: &WaitKey,
        _wait: &EnvWait,
        _cx: &mut App,
    ) -> GpuiTask<Recheck> {
        let answer = self
            .answers
            .borrow_mut()
            .pop_front()
            .expect("a scripted recheck");
        GpuiTask::ready(answer)
    }
}

/// An engine with environment waits on (the setting and its lifecycle), whose `work` fails once
/// on a full disk.
fn waiting_engine(world: &World, cx: &mut TestAppContext) -> Linked {
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner.fail_as("work", 1, FailureReason::DiskBelowFloor);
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

fn wait_of(linked: &Linked, run: &str) -> Option<EnvWait> {
    let state = linked.engine.lifecycle().state(run)?;
    state.env_waits.get(&Some(NodeKey::new("work", 1))).cloned()
}

#[gpui::test]
fn with_no_probe_the_wait_is_ask_and_only_a_persons_resume_clears_it(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = waiting_engine(&world, cx);
    let run = linked.start(with_workflow("single"), cx);
    linked.drive(cx);

    let wait = wait_of(&linked, &run).expect("the run waits");
    assert_eq!(wait.action, WaitAction::Ask);
    assert_eq!(linked.status(&run), RunStatus::WaitingOnYou);
    assert_eq!(
        linked.runner.lock().unwrap().started.len(),
        1,
        "not retried"
    );
    let row = linked.engine.read(|view| RunRow::of(view, &run)).unwrap();
    assert_eq!(
        row.status_text(),
        "Waiting on environment: disk below floor, work: scripted failure"
    );
    let data = crate::present::run_view::RunData::of(&linked.engine, &run, 6).unwrap();
    let text = crate::present::run_view::Snapshot::build(&data, None)
        .text(crate::present::run_view::Mode::List);
    assert!(
        text.contains("Waiting on environment: disk below floor, work"),
        "{text}"
    );
    // Nothing can recheck it.
    assert!(cx.update(|cx| linked.engine.probe_now(&run, cx)).is_err());

    cx.update(|cx| linked.engine.resume(&run, cx)).unwrap();
    linked.drive(cx);
    assert!(wait_of(&linked, &run).is_none());
    assert_eq!(linked.runner.lock().unwrap().started.len(), 2);
    assert_eq!(linked.finished(&run), ["work", "work"]);
}

#[gpui::test]
fn probe_now_keeps_a_wait_still_down_and_clears_one_that_is_fine(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = waiting_engine(&world, cx);
    cx.update(|cx| {
        EnvironmentProbes::set(
            Rc::new(ScriptedProbe {
                action: WaitAction::Wait,
                answers: RefCell::new(VecDeque::from([
                    Recheck::Still("2% free".to_string()),
                    Recheck::Clear,
                ])),
            }),
            cx,
        )
    });
    let run = linked.start(with_workflow("single"), cx);
    linked.drive(cx);
    let wait = wait_of(&linked, &run).expect("the run waits");
    assert_eq!(wait.action, WaitAction::Wait);
    // A wait that goes on by itself is not the person's.
    assert_eq!(linked.status(&run), RunStatus::Running);

    cx.update(|cx| linked.engine.probe_now(&run, cx)).unwrap();
    cx.run_until_parked();
    let wait = wait_of(&linked, &run).expect("still waiting");
    assert_eq!(wait.reading.as_deref(), Some("2% free"));
    assert_eq!(linked.runner.lock().unwrap().started.len(), 1);

    cx.update(|cx| linked.engine.probe_now(&run, cx)).unwrap();
    cx.run_until_parked();
    linked.drive(cx);
    assert!(wait_of(&linked, &run).is_none());
    let events = logged_events(&world, &run);
    assert!(events.iter().any(|event| matches!(
        event,
        Event::EnvWaitCleared {
            by: ClearedBy::Recheck,
            ..
        }
    )));
    assert_eq!(linked.finished(&run), ["work", "work"]);
}

#[gpui::test]
fn probe_now_and_clear_are_refused_when_nothing_waits(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = waiting_engine(&world, cx);
    linked
        .runner
        .lock()
        .unwrap()
        .fail_as("work", 0, FailureReason::DiskBelowFloor);
    let run = linked.start(with_workflow("single"), cx);
    linked.drive(cx);
    assert!(wait_of(&linked, &run).is_none());
    let refusal = cx
        .update(|cx| linked.engine.probe_now(&run, cx))
        .unwrap_err();
    assert!(
        refusal
            .to_string()
            .contains("not waiting on the environment"),
        "{refusal}"
    );
    assert!(
        cx.update(|cx| {
            linked
                .engine
                .clear_wait(&run, &Some(NodeKey::new("work", 1)), ClearedBy::Person, cx)
        })
        .is_err()
    );
}

fn logged_events(world: &World, run: &str) -> Vec<Event> {
    let bytes = fs::read(events_of(world, run)).unwrap();
    bongos_workflow_model::record::parse_log(&bytes)
        .unwrap()
        .events
}

/// A probe that words its waits itself and rechecks none of them.
struct WordingProbe;

impl EnvironmentProbe for WordingProbe {
    fn action_for(&self, _failure: &Failure) -> WaitAction {
        WaitAction::Wait
    }

    fn wait_for(&self, due: &crate::env_waits::WaitDue<'_>) -> EnvWait {
        EnvWait {
            waits_for: format!("worded for run {} at {}", due.run, due.key.node),
            ..EnvWait::for_failure(due.failure, WaitAction::Wait, due.now)
        }
    }

    fn checks(&self, _wait: &EnvWait) -> bool {
        false
    }

    fn recheck(
        &self,
        _run: &str,
        _key: &WaitKey,
        _wait: &EnvWait,
        _cx: &mut App,
    ) -> GpuiTask<Recheck> {
        panic!("a wait the probe does not check is never rechecked");
    }
}

#[gpui::test]
fn the_probe_words_each_wait_and_a_wait_it_does_not_check_is_left_to_a_person(
    cx: &mut TestAppContext,
) {
    let world = World::new();
    let linked = waiting_engine(&world, cx);
    cx.update(|cx| EnvironmentProbes::set(Rc::new(WordingProbe), cx));
    let run = linked.start(with_workflow("single"), cx);
    linked.drive(cx);
    let wait = wait_of(&linked, &run).expect("the run waits");
    assert_eq!(wait.waits_for, format!("worded for run {run} at work"));
    let refusal = cx
        .update(|cx| linked.engine.probe_now(&run, cx))
        .unwrap_err();
    assert!(
        refusal.to_string().contains("Nothing can check"),
        "{refusal}"
    );
    // A person's clear is timed by the lifecycle's clock.
    cx.update(|cx| {
        linked
            .engine
            .clear_wait(&run, &Some(NodeKey::new("work", 1)), ClearedBy::Person, cx)
    })
    .unwrap();
    let events = logged_events(&world, &run);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::EnvWaitCleared { at: Some(_), .. }))
    );
}
