use gpui::App;

use super::{Entry, MenuPlatform, MenuSpec};

pub fn menu(_platform: MenuPlatform, _cx: &mut App) -> MenuSpec {
    MenuSpec::new(
        "Window",
        vec![
            Entry::action("Minimize", super::super::Minimize),
            Entry::action("Zoom", super::super::Zoom),
        ],
    )
}
