use gpui::{App, Menu};

use super::menus::{self, MenuPlatform};

pub fn app_menus(cx: &mut App) -> Vec<Menu> {
    menus::build(MenuPlatform::current(), cx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{MenuItem, TestAppContext};

    fn item_names(items: &[MenuItem], names: &mut Vec<String>) {
        for item in items {
            match item {
                MenuItem::Action { name, .. } => names.push(name.to_string()),
                MenuItem::Submenu(menu) => item_names(&menu.items, names),
                _ => {}
            }
        }
    }

    #[gpui::test]
    fn no_menu_imports_zed_settings(cx: &mut TestAppContext) {
        let menus = cx.update(app_menus);
        let mut names = Vec::new();
        for menu in &menus {
            item_names(&menu.items, &mut names);
        }

        assert!(!names.is_empty());
        let offenders: Vec<_> = names
            .iter()
            .filter(|name| name.contains("Import") && name.contains("Zed"))
            .collect();
        assert!(offenders.is_empty(), "{offenders:?}");
    }

    #[cfg(not(target_os = "windows"))]
    #[gpui::test]
    fn the_bongos_menu_has_the_import_item(cx: &mut TestAppContext) {
        let menus = cx.update(app_menus);
        let holds_import = |menu: &Menu| {
            let mut names = Vec::new();
            item_names(&menu.items, &mut names);
            names.iter().any(|name| name == "Import bongos Settings")
        };
        let bongos = menus.iter().find(|menu| menu.name == "bongos").unwrap();
        assert!(holds_import(bongos));
        let file = menus.iter().find(|menu| menu.name == "File").unwrap();
        assert!(!holds_import(file));
        let names: Vec<_> = bongos
            .items
            .iter()
            .filter_map(|item| match item {
                MenuItem::Action { name, .. } => Some(name.to_string()),
                _ => None,
            })
            .collect();
        let at = names.iter().position(|n| n == "Install CLI").unwrap();
        assert_eq!(names[at + 1], "Import bongos Settings");
    }

    #[gpui::test]
    fn settings_submenu_starts_with_the_settings_editor(cx: &mut TestAppContext) {
        let menus = cx.update(app_menus);
        let settings = menus
            .iter()
            .flat_map(|menu| menu.items.iter())
            .find_map(|item| match item {
                MenuItem::Submenu(menu) if menu.name == "Settings" => Some(menu),
                _ => None,
            })
            .expect("the Settings submenu exists");
        match settings.items.first() {
            Some(MenuItem::Action { name, action, .. }) => {
                assert_eq!(name.as_ref(), "Settings Editor");
                assert_eq!(action.name(), "bongos::OpenSettings");
            }
            _ => panic!("the first Settings item is an action"),
        }
        let mut names = Vec::new();
        item_names(&settings.items, &mut names);
        assert!(!names.iter().any(|name| name == "Open Settings"));
    }

    #[gpui::test]
    fn settings_submenu_has_the_setup_items(cx: &mut TestAppContext) {
        let menus = cx.update(app_menus);
        let settings = menus
            .iter()
            .flat_map(|menu| menu.items.iter())
            .find_map(|item| match item {
                MenuItem::Submenu(menu) if menu.name == "Settings" => Some(menu),
                _ => None,
            })
            .expect("the Settings submenu exists");
        let action_named = |label: &str| {
            settings.items.iter().find_map(|item| match item {
                MenuItem::Action { name, action, .. } if name.as_ref() == label => {
                    Some(action.name())
                }
                _ => None,
            })
        };
        assert_eq!(
            action_named("General Settings"),
            Some("settings::OpenGeneral")
        );
        assert_eq!(
            action_named("Run First-Run Setup"),
            Some("setup::RunFirstRunSetup")
        );
    }
}
