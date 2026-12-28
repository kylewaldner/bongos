use gpui::App;

use super::{MenuPlatform, MenuSpec};

pub fn menu(_platform: MenuPlatform, _cx: &mut App) -> MenuSpec {
    MenuSpec::empty("Notes")
}
