//! The palette gate of task checks refreshes the palette filter once per settings change.

use std::cell::Cell;

use command_palette_hooks::CommandPaletteFilter;
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};

use bongos_checks::TaskChecksSettings;

thread_local! {
    static FILTER_UPDATES: Cell<usize> = const { Cell::new(0) };
}

fn updates() -> usize {
    FILTER_UPDATES.with(Cell::get)
}

fn hidden(cx: &mut TestAppContext) -> Vec<bool> {
    cx.update(|cx| {
        let filter = CommandPaletteFilter::try_global(cx).expect("the palette filter exists");
        vec![
            filter.is_hidden(&crate::actions::task::RunChecks),
            filter.is_hidden(&crate::actions::checks::FlakyTests),
        ]
    })
}

fn set(cx: &mut TestAppContext, enabled: bool, flaky: bool) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let checks = content.task_checks.get_or_insert_default();
                checks.enabled = Some(enabled);
                checks.flaky_registry = Some(flaky);
            });
        });
    });
}

#[gpui::test]
fn the_palette_gate_refreshes_once_per_settings_change(cx: &mut TestAppContext) {
    FILTER_UPDATES.with(|updates| updates.set(0));
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        TaskChecksSettings::register(cx);
        CommandPaletteFilter::observe(cx, |_| {
            FILTER_UPDATES.with(|updates| updates.set(updates.get() + 1))
        })
        .detach();
        crate::actions::init_palette(cx);
        crate::actions::init_palette(cx);
    });
    for (enabled, flaky, expected) in [
        (false, true, [true, true]),
        (true, false, [false, true]),
        (true, true, [false, false]),
        (false, false, [true, true]),
    ] {
        let before = updates();
        set(cx, enabled, flaky);
        assert_eq!(hidden(cx), expected, "enabled = {enabled}, flaky = {flaky}");
        assert_eq!(
            updates(),
            before + 1,
            "one filter update, enabled = {enabled}"
        );
    }
}
