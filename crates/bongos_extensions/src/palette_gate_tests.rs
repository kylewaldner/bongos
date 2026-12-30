//! The palette gate of the extensions actions refreshes the palette filter once per settings change.

use std::cell::Cell;

use command_palette_hooks::CommandPaletteFilter;
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};

use crate::{InstallFromGit, LanguageExtensionsSettings, ShowBuildLog, init_palette};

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
            filter.is_hidden(&InstallFromGit::default()),
            filter.is_hidden(&ShowBuildLog::default()),
        ]
    })
}

#[gpui::test]
fn the_extensions_palette_gate_refreshes_once_per_settings_change(cx: &mut TestAppContext) {
    FILTER_UPDATES.with(|updates| updates.set(0));
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        LanguageExtensionsSettings::register(cx);
        CommandPaletteFilter::observe(cx, |_| {
            FILTER_UPDATES.with(|updates| updates.set(updates.get() + 1))
        })
        .detach();
        init_palette(cx);
        init_palette(cx);
    });
    let shown = vec![false; hidden(cx).len()];
    assert_eq!(hidden(cx), shown, "shown by default");

    for enabled in [false, true, false] {
        let before = updates();
        cx.update(|cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content
                        .extension
                        .language_extensions
                        .get_or_insert_default()
                        .enabled = Some(enabled);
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
