//! The palette gate of the supervision actions refreshes the palette filter once per settings
//! change and keeps the heal, supervision, overrun and roll groups together.

use std::cell::Cell;

use bongos_supervision::SupervisionSettings;
use command_palette_hooks::CommandPaletteFilter;
use gpui::{Action, BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};

use crate::roll_command::workflow::Roll;
use crate::{heal_command, overrun_command, supervision_commands};

thread_local! {
    static FILTER_UPDATES: Cell<usize> = const { Cell::new(0) };
}

fn updates() -> usize {
    FILTER_UPDATES.with(Cell::get)
}

/// Whether a heal, a supervision, an overrun and a roll action are hidden.
fn hidden(cx: &mut TestAppContext) -> [bool; 4] {
    cx.update(|cx| {
        let filter = CommandPaletteFilter::try_global(cx).expect("the palette filter exists");
        let actions: [&dyn Action; 4] = [
            &heal_command::Now,
            &supervision_commands::Show,
            &overrun_command::Explain,
            &Roll,
        ];
        actions.map(|action| filter.is_hidden(action))
    })
}

fn start(cx: &mut TestAppContext) {
    FILTER_UPDATES.with(|updates| updates.set(0));
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        SupervisionSettings::register(cx);
        CommandPaletteFilter::observe(cx, |_| {
            FILTER_UPDATES.with(|updates| updates.set(updates.get() + 1))
        })
        .detach();
        heal_command::init(cx);
        heal_command::init_palette(cx);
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
                    content.supervision.get_or_insert_default().enabled = Some(enabled);
                });
            });
        });
        assert_eq!(hidden(cx), [!enabled; 4], "enabled = {enabled}");
        assert_eq!(
            updates(),
            before + 1,
            "one filter update, enabled = {enabled}"
        );
    }
}

#[gpui::test]
fn the_supervision_gate_is_installed_once(cx: &mut TestAppContext) {
    start(cx);
    cx.update(|cx| {
        let gates = command_palette_hooks::installed_gates(cx);
        let ids: Vec<_> = gates.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, ["supervision"]);
        let mut expected = heal_command::action_types();
        expected.extend(supervision_commands::action_types());
        expected.extend(overrun_command::action_types());
        expected.extend(crate::roll_command::action_types());
        assert_eq!(gates[0].1, expected, "every group is in the gate");
    });
}
