//! Every quick project search command is in the command palette, and the binding page lists the
//! keys.

use gpui::TestAppContext;

use super::tests::init_keymap_test;

/// The keys the Emacs profile binds to the mode commands.
const EMACS_KEYS: [&str; 5] = [
    "alt-s p r",
    "alt-s p c",
    "alt-s p w",
    "alt-s p i",
    "alt-s p x",
];

#[gpui::test]
async fn every_quick_command_is_in_the_palette(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        bongos_navigation::init(cx);
        let filter = command_palette_hooks::CommandPaletteFilter::try_global(cx)
            .expect("the command palette filter is set");
        let names: Vec<&str> = cx
            .all_action_names()
            .iter()
            .copied()
            .filter(|name| name.starts_with("project_search::Quick"))
            .collect();
        assert_eq!(names.len(), 16, "{names:?}");
        for name in names {
            let action = cx.build_action(name, None).unwrap();
            assert!(!filter.is_hidden(action.as_ref()), "{name} is hidden");
        }
    });
}

#[gpui::test]
async fn the_binding_page_lists_the_emacs_keys(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let (rendered, checked_in) = super::keybinding_page_tests::rendered_and_checked_in(cx);
    assert!(rendered == checked_in, "docs/keybindings.md is stale");
    for keys in EMACS_KEYS {
        let page_keys = keys.replace("alt-", "M-");
        assert!(
            checked_in.contains(keys) || checked_in.contains(&page_keys),
            "the page does not list {keys}"
        );
    }
}
