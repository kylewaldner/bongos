//! The palette gate of `emacs: toggle meta key` follows the platform and never the settings.

use std::cell::Cell;

use command_palette_hooks::CommandPaletteFilter;
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::SettingsStore;

use crate::actions::ToggleMetaKey;
use crate::meta_key::palette_gate;

thread_local! {
    static FILTER_UPDATES: Cell<usize> = const { Cell::new(0) };
}

fn hidden(cx: &mut TestAppContext) -> bool {
    cx.update(|cx| {
        CommandPaletteFilter::try_global(cx)
            .expect("the palette filter exists")
            .is_hidden(&ToggleMetaKey)
    })
}

#[gpui::test]
fn the_meta_key_gate_does_not_watch_the_settings(cx: &mut TestAppContext) {
    FILTER_UPDATES.with(|updates| updates.set(0));
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        CommandPaletteFilter::observe(cx, |_| {
            FILTER_UPDATES.with(|updates| updates.set(updates.get() + 1))
        })
        .detach();
        palette_gate(false).install_once(cx);
    });
    assert!(hidden(cx), "hidden off macOS");
    let after_install = FILTER_UPDATES.with(Cell::get);
    assert_eq!(after_install, 1, "one filter update to apply the gate");

    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.emacs.get_or_insert_default().macos_meta_key =
                    Some(settings::MacMetaKeyContent::Option);
            });
        });
    });
    assert!(hidden(cx));
    assert_eq!(
        FILTER_UPDATES.with(Cell::get),
        after_install,
        "a settings change does not refresh the gate"
    );
}

#[gpui::test]
fn the_meta_key_gate_shows_the_command_on_macos(cx: &mut TestAppContext) {
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        palette_gate(true).install_once(cx);
    });
    assert!(!hidden(cx), "shown on macOS");
}
