//! The palette gate of the workflow actions refreshes the palette filter once per settings change
//! and keeps the actions of unattended runs behind both `workflows.enabled` and
//! `unattended_runs.enabled`.

use std::cell::Cell;

use bongos_workflow::{ViewHooks, WorkflowsSettings};
use command_palette_hooks::CommandPaletteFilter;
use gpui::{Action, BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};

use crate::actions::workflow::{Run, ToolPolicy};

thread_local! {
    static FILTER_UPDATES: Cell<usize> = const { Cell::new(0) };
}

fn updates() -> usize {
    FILTER_UPDATES.with(Cell::get)
}

/// Whether a plain workflow action and the unattended one are hidden.
fn hidden(cx: &mut TestAppContext) -> [bool; 2] {
    cx.update(|cx| {
        let filter = CommandPaletteFilter::try_global(cx).expect("the palette filter exists");
        let actions: [&dyn Action; 2] = [&Run, &ToolPolicy];
        actions.map(|action| filter.is_hidden(action))
    })
}

fn update_settings(cx: &mut TestAppContext, workflows: bool, unattended: bool) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.workflows.get_or_insert_default().enabled = Some(workflows);
                content.unattended_runs.get_or_insert_default().enabled = Some(unattended);
            });
        });
    });
}

fn start(cx: &mut TestAppContext) {
    FILTER_UPDATES.with(|updates| updates.set(0));
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        WorkflowsSettings::register(cx);
        CommandPaletteFilter::observe(cx, |_| {
            FILTER_UPDATES.with(|updates| updates.set(updates.get() + 1))
        })
        .detach();
        crate::actions::init_palette(cx);
        crate::actions::init_palette(cx);
    });
}

#[gpui::test]
fn the_palette_gate_refreshes_once_per_settings_change(cx: &mut TestAppContext) {
    start(cx);
    cx.update(|cx| assert!(ViewHooks::is_installed(cx), "the view hooks are installed"));
    let steps = [
        ((true, true), [false, false]),
        ((true, false), [false, true]),
        ((false, true), [true, true]),
        ((false, false), [true, true]),
        ((true, true), [false, false]),
    ];
    for ((workflows, unattended), expected) in steps {
        let before = updates();
        update_settings(cx, workflows, unattended);
        assert_eq!(
            hidden(cx),
            expected,
            "workflows = {workflows}, unattended runs = {unattended}"
        );
        assert_eq!(
            updates(),
            before + 1,
            "one filter update, workflows = {workflows}, unattended runs = {unattended}"
        );
    }
}

#[gpui::test]
fn the_workflow_gate_is_installed_once(cx: &mut TestAppContext) {
    start(cx);
    cx.update(|cx| {
        let gates = command_palette_hooks::installed_gates(cx);
        let ids: Vec<_> = gates.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, ["workflows"]);
        let mut expected = crate::action_types();
        expected.extend(crate::unattended_action_types());
        assert_eq!(gates[0].1, expected);
    });
}
