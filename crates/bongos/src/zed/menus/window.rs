use gpui::App;

use super::{Entry, MenuPlatform, MenuSpec};

pub fn menu(_platform: MenuPlatform, _cx: &mut App) -> MenuSpec {
    MenuSpec::new(
        "Window",
        vec![
            Entry::action("Split Right", bongos_window::actions::SplitWindowRight),
            Entry::action("Split Down", bongos_window::actions::SplitWindowBelow),
            Entry::Separator,
            Entry::action("Other Window", bongos_window::actions::SwitchWindow),
            Entry::action(
                "Close Other Windows",
                bongos_window::actions::ToggleDeleteOtherWindows,
            ),
            Entry::action("Delete Window", bongos_window::actions::DeleteWindow),
            Entry::action("Balance Windows", bongos_window::actions::BalancePanes),
            Entry::Separator,
            Entry::action("Minimize", super::super::Minimize),
            Entry::action("Zoom", super::super::Zoom),
        ],
    )
}
