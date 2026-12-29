//! The notes commands are on the keybinding page and in the command palette.

use gpui::{BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};

use super::tests::init_keymap_test;

/// The six commands and the keys after the leader that run them.
const CHORDS: &[(&str, &str)] = &[
    ("n n", "notes::New"),
    ("n l", "notes::List"),
    ("n a", "notes::AddLink"),
    ("n o", "notes::OpenDefault"),
    ("n d", "notes::SetDefault"),
    ("n i", "notes::InsertReference"),
];

/// The row of the page that starts with a command's name.
fn page_row<'a>(page: &'a str, action: &str) -> &'a str {
    page.lines()
        .find(|line| line.starts_with(&format!("| `{action}`")))
        .unwrap_or_else(|| panic!("the page has no row for {action}"))
}

#[gpui::test]
async fn the_binding_page_is_current_and_lists_the_notes_commands(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let (rendered, checked_in) = super::keybinding_page_tests::rendered_and_checked_in(cx);
    assert!(
        rendered == checked_in,
        "docs/keybindings.md is out of date with the keymaps: rerun the keybindings page test \
         with BONGOS_UPDATE_KEYBINDINGS_PAGE=1 to rewrite it, then commit the file"
    );
    for (tail, action) in CHORDS {
        let row = page_row(&checked_in, action);
        for chord in [
            format!("`ctrl-c {tail}`"),
            format!("`ctrl-k b {tail}`"),
            format!("`cmd-k b {tail}`"),
            format!("`space {tail}`"),
        ] {
            assert!(row.contains(&chord), "{chord} is not in {row}");
        }
    }
}

#[gpui::test]
async fn the_notes_commands_show_in_the_palette_with_the_default_settings(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        command_palette::init(cx);
        bongos_notes::NotesSettings::register(cx);
        bongos_notes::init_palette(cx);
        assert!(
            bongos_notes::NotesSettings::get_global(cx).enabled,
            "notes.enabled does not default to true"
        );
    });
    let hidden = |name: &str, cx: &mut TestAppContext| -> bool {
        cx.update(|cx| {
            let filter = command_palette_hooks::CommandPaletteFilter::try_global(cx)
                .expect("the command palette filter is set");
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|error| panic!("{name} is not a registered action: {error}"));
            filter.is_hidden(action.as_ref())
        })
    };
    for (_, name) in CHORDS {
        assert!(
            !hidden(name, cx),
            "{name} is hidden from the command palette with the default settings"
        );
    }
    // Turning the setting off hides them again, so the default is what shows them.
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store
                .set_user_settings(r#"{ "notes": { "enabled": false } }"#, cx)
                .result()
                .unwrap();
        });
    });
    for (_, name) in CHORDS {
        assert!(hidden(name, cx), "{name} shows with notes.enabled false");
    }
}
