use gpui::App;

use super::{Entry, MenuPlatform, MenuSpec};

pub fn menu(_platform: MenuPlatform, _cx: &mut App) -> MenuSpec {
    MenuSpec::new(
        "Help",
        vec![
            Entry::action("Key Bindings", zed_actions::OpenKeymap),
            Entry::action("Run Command…", zed_actions::command_palette::Toggle),
            Entry::Separator,
            Entry::action("View Dependency Licenses", zed_actions::OpenLicenses),
            Entry::Separator,
            Entry::action("About bongos", zed_actions::About),
        ],
    )
}
