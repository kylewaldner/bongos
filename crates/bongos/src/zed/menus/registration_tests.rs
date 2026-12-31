//! `bongos_keymap_tests` builds every action its keymaps and `app_menu_actions.txt` name, but it
//! cannot call the app's menus, so this file keeps that list equal to the menus.

use std::collections::BTreeSet;

use gpui::{Menu, MenuItem, TestAppContext};

use super::{MenuPlatform, build};
use crate::zed::tests::init_test;

const LISTED: &str = include_str!("../../../../bongos_keymap_tests/app_menu_actions.txt");
const REGENERATE: &str = "BONGOS_UPDATE_MENU_ACTIONS=1 script/bongos/test bongos";

fn collect(items: &[MenuItem], names: &mut BTreeSet<String>) {
    for item in items {
        match item {
            MenuItem::Action { action, .. } => {
                names.insert(action.name().to_string());
            }
            MenuItem::Submenu(menu) => collect(&menu.items, names),
            MenuItem::SystemMenu(_) | MenuItem::Separator => {}
        }
    }
}

fn names_of(menus: &[Menu], names: &mut BTreeSet<String>) {
    for menu in menus {
        collect(&menu.items, names);
    }
}

#[gpui::test]
fn app_menu_actions_txt_is_current(cx: &mut TestAppContext) {
    init_test(cx);
    let mut names = BTreeSet::new();
    for platform in [MenuPlatform::Linux, MenuPlatform::MacOs] {
        let menus = cx.update(|cx| build(platform, cx));
        names_of(&menus, &mut names);
    }
    let mut expected = String::new();
    for name in &names {
        expected.push_str(name);
        expected.push('\n');
    }
    if std::env::var("BONGOS_UPDATE_MENU_ACTIONS").is_ok_and(|value| value == "1") {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../bongos_keymap_tests/app_menu_actions.txt"
        );
        std::fs::write(path, &expected).expect("write app_menu_actions.txt");
        return;
    }
    assert_eq!(
        LISTED, expected,
        "app_menu_actions.txt differs from the app menus; regenerate it with `{REGENERATE}`"
    );
}
