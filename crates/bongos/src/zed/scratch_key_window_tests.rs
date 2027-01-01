//! The scratch commands are on the keybinding page and in the command palette.

use gpui::TestAppContext;

use super::tests::init_keymap_test;

/// The commands and the keys after the leader that run them.
const CHORDS: &[(&str, &str)] = &[
    ("n", "scratch::New"),
    ("l", "scratch::List"),
    ("s", "scratch::Sort"),
];

/// The row of the page that starts with a command's name.
fn page_row<'a>(page: &'a str, action: &str) -> &'a str {
    page.lines()
        .find(|line| line.starts_with(&format!("| `{action}`")))
        .unwrap_or_else(|| panic!("the page has no row for {action}"))
}

#[gpui::test]
async fn the_binding_page_is_current_and_lists_the_scratch_commands(cx: &mut TestAppContext) {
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
            format!("`ctrl-c s {tail}`"),
            format!("`ctrl-k b s {tail}`"),
            format!("`cmd-k b s {tail}`"),
            format!("`space s {tail}`"),
        ] {
            assert!(row.contains(&chord), "{chord} is not in {row}");
        }
    }
    // The list's own keys are in the panel key table.
    for (input, action) in [
        ("enter", "scratch_list::Open"),
        ("g", "scratch_list::Refresh"),
        ("q", "scratch_list::Close"),
    ] {
        let line = format!("| `ScratchList` | `{input}` | `{action}` |");
        assert!(checked_in.contains(&line), "the page lacks {line}");
    }
}

#[gpui::test]
async fn the_scratch_commands_show_in_the_palette_with_the_default_settings(
    cx: &mut TestAppContext,
) {
    init_keymap_test(cx);
    cx.update(|cx| {
        command_palette::init(cx);
        bongos_scratch::init(cx);
        bongos_scratch::init_palette(cx);
    });
    cx.update(|cx| {
        let filter = command_palette_hooks::CommandPaletteFilter::try_global(cx)
            .expect("the command palette filter is set");
        for name in ["scratch::New", "scratch::List", "scratch::Sort"] {
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|error| panic!("{name} is not a registered action: {error}"));
            assert!(
                !filter.is_hidden(action.as_ref()),
                "{name} is hidden from the command palette with the default settings"
            );
        }
    });
}
