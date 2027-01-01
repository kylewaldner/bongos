//! The symbol and history keys are registered actions and carry the names Settings > Keymap and the
//! command palette show for them. The keymap queries are the `symbol` table of
//! `bongos_keymap_tests`.

use gpui::TestAppContext;

use super::tests::init_keymap_test;

/// The new keys' actions and the name Settings > Keymap and the command palette show for each.
const KEYS: [(&str, &str); 5] = [
    ("emacs::SymbolJumpNext", "emacs: symbol jump next"),
    ("emacs::SymbolJumpPrev", "emacs: symbol jump prev"),
    ("emacs::SymbolOverlayPut", "emacs: symbol overlay put"),
    (
        "emacs::SymbolOverlayRemoveAll",
        "emacs: symbol overlay remove all",
    ),
    ("emacs::XrefHistoryList", "emacs: xref history list"),
];

#[gpui::test]
async fn the_symbol_and_history_actions_are_registered_and_named(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        let names = cx.all_action_names();
        for (action, shown) in KEYS {
            assert!(names.contains(&action), "{action} is registered");
            assert_eq!(command_palette::humanize_action_name(action), shown);
        }
    });
}

#[gpui::test]
async fn pane_go_back_is_registered(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| assert!(cx.all_action_names().contains(&"pane::GoBack")));
}
