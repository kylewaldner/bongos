//! The keymap tests crate stands in for the app's own actions that the shipped keymaps name, since
//! no other crate can link this binary's actions. Each name it lists must still be an action this
//! app registers, so renaming or removing one fails here.

use gpui::TestAppContext;

const APP_ACTIONS: &str = include_str!("../../../bongos_keymap_tests/app_actions.txt");

#[gpui::test]
fn every_stand_in_names_an_action_the_app_registers(cx: &mut TestAppContext) {
    let names: Vec<&str> = APP_ACTIONS
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    assert!(!names.is_empty(), "app_actions.txt lists no actions");
    cx.update(|cx| {
        for name in names {
            assert!(
                cx.build_action(name, None).is_ok(),
                "{name} is listed in app_actions.txt but the app registers no such action"
            );
        }
    });
}
