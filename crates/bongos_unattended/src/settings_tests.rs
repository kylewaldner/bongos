use std::time::Duration;

use gpui::{BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};

use crate::UnattendedRunsSettings;

#[gpui::test]
fn the_default_settings_turn_unattended_runs_on(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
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

// Every command of unattended runs (the ones with a key under `C-c f S`) is hidden from the command
// palette while `unattended_runs.enabled` is false and shown while it is true.
#[gpui::test]
fn the_commands_are_in_the_palette_only_while_unattended_runs_are_on(cx: &mut TestAppContext) {
    use command_palette_hooks::CommandPaletteFilter;
    use gpui::Action;

    fn hidden(cx: &gpui::App) -> Vec<bool> {
        let filter = CommandPaletteFilter::try_global(cx).expect("the filter is set");
        let commands: Vec<Box<dyn Action>> = vec![
            Box::new(crate::ProbeNow),
            Box::new(crate::ledger_view::ledger_view::Show),
            Box::new(crate::throughput_command::ThroughputReport),
            Box::new(crate::decision_command::Accept),
            Box::new(crate::decision_command::Overturn),
            Box::new(crate::progress_report::ProgressReport),
            Box::new(crate::routing_command::AddTable),
        ];
        commands
            .iter()
            .map(|command| filter.is_hidden(command.as_ref()))
            .collect()
    }

    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        command_palette_hooks::init(cx);
        crate::init(cx);
        crate::init_palette(cx);
        assert_eq!(hidden(cx), vec![false; 7]);
    });
    for (enabled, hidden_now) in [(false, true), (true, false)] {
        cx.update(|cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.unattended_runs.get_or_insert_default().enabled = Some(enabled);
                });
            });
        });
        cx.update(|cx| assert_eq!(hidden(cx), vec![hidden_now; 7]));
    }
}
