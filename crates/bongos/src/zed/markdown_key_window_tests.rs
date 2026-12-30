//! The keybindings page lists the markdown chords.

use gpui::TestAppContext;

use super::tests::init_keymap_test;

/// The five chords of the Emacs profile and the command each one runs.
const MARKDOWN_KEYS: &[(&str, &str)] = &[
    ("ctrl-c M v", "markdown::ToggleLiveView"),
    ("ctrl-c M i", "markdown::InsertBlock"),
    ("ctrl-c M p", "markdown::MoveBlockUp"),
    ("ctrl-c M n", "markdown::MoveBlockDown"),
    ("ctrl-c M x", "markdown::ToggleCheckbox"),
];

#[gpui::test]
async fn the_binding_page_is_current_and_lists_the_markdown_chords(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let (rendered, checked_in) = super::keybinding_page_tests::rendered_and_checked_in(cx);
    assert!(
        rendered == checked_in,
        "docs/keybindings.md is out of date with the keymaps: rerun the keybindings page test \
         with BONGOS_UPDATE_KEYBINDINGS_PAGE=1 to rewrite it, then commit the file"
    );
    // The page spells the capital as `shift-m`.
    for (input, action) in MARKDOWN_KEYS {
        let letter = input.strip_prefix("ctrl-c M ").unwrap();
        let row = checked_in
            .lines()
            .find(|line| line.starts_with(&format!("| `{action}`")))
            .unwrap_or_else(|| panic!("the page has no row for {action}"));
        for chord in [
            format!("`ctrl-c shift-m {letter}`"),
            format!("`ctrl-k b shift-m {letter}`"),
            format!("`cmd-k b shift-m {letter}`"),
            format!("`space shift-m {letter}`"),
        ] {
            assert!(row.contains(&chord), "{chord} is not in {row}");
        }
    }
}
