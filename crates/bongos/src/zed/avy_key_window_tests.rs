//! The actions of Avy jump are documented and stay in the command palette.

use gpui::TestAppContext;

use super::tests::init_keymap_test;

const KEYS: [(&str, &str); 3] = [
    ("alt-;", "avy::GotoCharTimer"),
    ("ctrl-;", "avy::GotoWord1"),
    ("ctrl-alt-;", "avy::GotoLine"),
];

#[gpui::test]
async fn the_actions_are_documented_and_in_the_command_palette(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        command_palette::init(cx);
        let registered = cx.all_action_names().to_vec();
        let filter = command_palette_hooks::CommandPaletteFilter::try_global(cx)
            .expect("the command palette filter is set");
        for (_, name) in KEYS {
            assert!(registered.contains(&name), "{name} is not an action");
            let documentation = cx.action_documentation().get(name).copied();
            assert!(
                documentation.is_some_and(|text| !text.trim().is_empty()),
                "{name} has no doc comment"
            );
            let action = cx.build_action(name, None).unwrap();
            assert!(!filter.is_hidden(action.as_ref()), "{name} is hidden");
        }
        // The key-less toggle stays in the palette.
        let toggle = "editor::ToggleLineNumbers";
        assert!(registered.contains(&toggle));
        let action = cx.build_action(toggle, None).unwrap();
        assert!(!filter.is_hidden(action.as_ref()), "{toggle} is hidden");
    });
}
