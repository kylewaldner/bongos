use std::time::Duration;

use gpui::{BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};

use crate::UnattendedRunsSettings;

#[gpui::test]
fn the_default_settings_turn_unattended_runs_on(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        <bongos_workflow::WorkflowsSettings as settings::Settings>::register(cx);
        crate::init(cx);
        assert!(UnattendedRunsSettings::get_global(cx).enabled);
    });
}

// Turned on, the writer rechecks every `wait.recheck_seconds`, read again when it changes, and the
// `cleanup` hook point is registered.
#[gpui::test]
fn the_recheck_interval_follows_wait_recheck_seconds(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        <bongos_workflow::WorkflowsSettings as settings::Settings>::register(cx);
        crate::init(cx);
        assert!(bongos_pools::HookPoints::is_known(
            crate::env::CLEANUP_POINT,
            cx
        ));
    });
    let set = |seconds: u64, cx: &mut TestAppContext| {
        cx.update(|cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    let unattended = content.unattended_runs.get_or_insert_default();
                    unattended.enabled = Some(true);
                    unattended.wait.get_or_insert_default().recheck_seconds = Some(seconds);
                });
            });
        });
    };
    set(45, cx);
    let participant = cx
        .update(|cx| crate::participant(cx))
        .expect("the participant");
    assert_eq!(participant.interval(), Duration::from_secs(45));
    assert!(cx.update(|cx| crate::env::handler(cx)).is_some());
    set(20, cx);
    assert_eq!(participant.interval(), Duration::from_secs(20));
}

fn start(cx: &mut gpui::App) {
    let store = SettingsStore::new(cx, &settings::default_settings());
    cx.set_global(store);
    <bongos_workflow::WorkflowsSettings as settings::Settings>::register(cx);
    crate::init(cx);
}

fn enable(on: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.unattended_runs.get_or_insert_default().enabled = Some(on);
            });
        });
    });
}

fn held(cx: &gpui::App) -> Vec<(&'static str, usize)> {
    bongos_workflow::EngineExtensions::try_read(cx)
        .map(|extensions| extensions.points())
        .unwrap_or_default()
}

// The points the unattended runs fill while they are on.
const FILLED: [&str; 15] = [
    "run_end_checks",
    "run_judge",
    "run_end_observers",
    "environment_probes",
    "node_start_gates",
    "summary_choices",
    "deferred_approval",
    "model_routing",
    "prereq_goals",
    "project_unattended",
    "start_refusal",
    "unattended_texts",
    "decision_observers",
    "judge_pass",
    "ledger_refusals",
];

#[gpui::test]
fn enabling_disabling_and_enabling_again_registers_each_part_once(cx: &mut TestAppContext) {
    cx.update(start);
    let first = cx.update(|cx| held(cx));
    let all = [
        crate::OneShot::Observing,
        crate::OneShot::Decisions,
        crate::OneShot::Policy,
        crate::OneShot::Checks,
        crate::OneShot::Ledger,
    ];
    cx.update(|cx| {
        let parts = &crate::Unattended::get_mut(cx).registered;
        for part in all {
            assert!(parts.has(part), "{part:?}");
        }
    });
    enable(false, cx);
    enable(true, cx);
    enable(true, cx);
    assert_eq!(cx.update(|cx| held(cx)), first);
    cx.update(|cx| {
        assert!(crate::env::handler(cx).is_some());
        assert!(crate::usage_waits::coordinator(cx).is_some());
    });
}

#[gpui::test]
fn the_accessors_return_the_installed_services(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert!(crate::env::handler(cx).is_none());
        assert!(crate::participant(cx).is_none());
        start(cx);
        assert!(crate::env::handler(cx).is_some());
        assert!(crate::prereq_waits::prereq_waits(cx).is_some());
        assert!(crate::trigger_waits::trigger_waits(cx).is_some());
        assert!(crate::usage_waits::coordinator(cx).is_some());
        assert!(crate::wait_keeping::keeper(cx).is_some());
        assert!(crate::participant(cx).is_some());
        let unattended = crate::Unattended::get_mut(cx);
        assert!(unattended.env.is_some());
        assert!(unattended.prereq.is_some());
        assert!(unattended.triggers.is_some());
        assert!(unattended.usage.is_some());
        assert!(unattended.keeper.is_some());
    });
}

#[gpui::test]
fn every_point_unattended_fills_is_non_empty_while_it_is_on(cx: &mut TestAppContext) {
    cx.update(|cx| {
        start(cx);
        let points = held(cx);
        for name in FILLED {
            let len = points.iter().find(|(point, _)| *point == name);
            assert!(len.is_some_and(|(_, len)| *len > 0), "{name}: {points:?}");
        }
    });
}

#[cfg(debug_assertions)]
#[gpui::test]
#[should_panic(expected = "bongos_workflow::init must run before bongos_unattended::init")]
fn init_before_the_workflow_init_panics_in_debug(cx: &mut TestAppContext) {
    cx.update(|cx| {
        // No settings store yet: the workflow crate's init has not run.
        crate::init(cx);
    });
}
