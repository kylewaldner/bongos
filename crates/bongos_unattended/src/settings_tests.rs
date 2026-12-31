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
