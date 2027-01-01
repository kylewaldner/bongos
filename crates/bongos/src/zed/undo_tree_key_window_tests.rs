//! Settings > Keymap shows human names for the undo actions.

use gpui::TestAppContext;

use super::tests::init_keymap_test;

#[gpui::test]
async fn settings_keymap_shows_human_names_for_the_actions(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for (name, humanized) in [
        ("undo_tree::Vundo", "undo tree: vundo"),
        ("editor::Undo", "editor: undo"),
        ("editor::Redo", "editor: redo"),
    ] {
        cx.update(|cx| assert!(cx.all_action_names().contains(&name), "{name}"));
        assert_eq!(command_palette::humanize_action_name(name), humanized);
    }
}
