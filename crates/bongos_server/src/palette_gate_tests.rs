//! The palette gates of the server actions refresh the palette filter once per settings change.

use std::cell::Cell;

use command_palette_hooks::CommandPaletteFilter;
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};

use crate::windows::{Close, CloseOthers, List, New, Other};
use crate::{Abort, Finish, Kill, ServerSettings};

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
            filter.is_hidden(&Finish),
            filter.is_hidden(&Abort),
            filter.is_hidden(&Kill),
            filter.is_hidden(&New),
            filter.is_hidden(&Close),
            filter.is_hidden(&CloseOthers),
            filter.is_hidden(&Other),
            filter.is_hidden(&List),
        ]
    })
}

#[gpui::test]
fn the_server_palette_gates_refresh_once_per_settings_change(cx: &mut TestAppContext) {
    FILTER_UPDATES.with(|updates| updates.set(0));
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        ServerSettings::register(cx);
        CommandPaletteFilter::observe(cx, |_| {
            FILTER_UPDATES.with(|updates| updates.set(updates.get() + 1))
        })
        .detach();
        for _ in 0..2 {
            crate::wait::palette_gate().install(cx);
            crate::windows::palette_gate().install(cx);
            crate::kill::palette_gate().install(cx);
        }
    });
    let shown = vec![false; hidden(cx).len()];
    assert_eq!(hidden(cx), shown, "shown by default");

    for enabled in [false, true, false] {
        let before = updates();
        cx.update(|cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.server.get_or_insert_default().enabled = Some(enabled);
                });
            });
        });
        assert_eq!(
            hidden(cx),
            vec![!enabled; shown.len()],
            "enabled = {enabled}"
        );
        assert_eq!(
            updates(),
            before + 1,
            "one filter update, enabled = {enabled}"
        );
    }
}

#[gpui::test]
fn the_server_gates_are_installed_once_each(cx: &mut TestAppContext) {
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        ServerSettings::register(cx);
        for _ in 0..2 {
            crate::wait::palette_gate().install(cx);
            crate::windows::palette_gate().install(cx);
            crate::kill::palette_gate().install(cx);
        }
        let ids: Vec<_> = command_palette_hooks::installed_gates(cx)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(
            ids,
            [
                "server.enabled:wait",
                "server.enabled:windows",
                "server.enabled:kill"
            ]
        );
    });
}
