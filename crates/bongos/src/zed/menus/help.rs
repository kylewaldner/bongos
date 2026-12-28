use gpui::App;

use super::{Entry, MenuPlatform, MenuSpec};

pub fn menu(_platform: MenuPlatform, _cx: &mut App) -> MenuSpec {
    MenuSpec::new(
        "Help",
        vec![Entry::action(
            "View Dependency Licenses",
            zed_actions::OpenLicenses,
        )],
    )
}
