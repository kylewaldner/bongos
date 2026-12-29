//! The palette gate of the unattended runs actions refreshes the palette filter once per settings
//! change.

use std::cell::Cell;

use bongos_unattended::UnattendedRunsSettings;
use command_palette_hooks::CommandPaletteFilter;
use gpui::{Action, BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};

use crate::ProbeNow;
use crate::decision_command::Accept;
use crate::ledger_view::ledger_view::Show;

thread_local! {
    static FILTER_UPDATES: Cell<usize> = const { Cell::new(0) };
}

fn updates() -> usize {
    FILTER_UPDATES.with(Cell::get)
}

fn hidden(cx: &mut TestAppContext) -> [bool; 3] {
    cx.update(|cx| {
        let filter = CommandPaletteFilter::try_global(cx).expect("the palette filter exists");
        let actions: [&dyn Action; 3] = [&ProbeNow, &Accept, &Show];
        actions.map(|action| filter.is_hidden(action))
    })
}

fn start(cx: &mut TestAppContext) {
    FILTER_UPDATES.with(|updates| updates.set(0));
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        UnattendedRunsSettings::register(cx);
        CommandPaletteFilter::observe(cx, |_| {
            FILTER_UPDATES.with(|updates| updates.set(updates.get() + 1))
        })
        .detach();
        crate::init_palette(cx);
        crate::init_palette(cx);
    });
}

#[gpui::test]
fn the_palette_gate_refreshes_once_per_settings_change(cx: &mut TestAppContext) {
    start(cx);
    for enabled in [true, false, true] {
        let before = updates();
        cx.update(|cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.unattended_runs.get_or_insert_default().enabled = Some(enabled);
                });
            });
        });
        assert_eq!(hidden(cx), [!enabled; 3], "enabled = {enabled}");
        assert_eq!(
            updates(),
            before + 1,
            "one filter update, enabled = {enabled}"
        );
    }
}

#[gpui::test]
fn the_unattended_gate_is_installed_once(cx: &mut TestAppContext) {
    start(cx);
    cx.update(|cx| {
        let gates = command_palette_hooks::installed_gates(cx);
        let ids: Vec<_> = gates.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, ["unattended"]);
        assert_eq!(gates[0].1, crate::action_types());
    });
}
