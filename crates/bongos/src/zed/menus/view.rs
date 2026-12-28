use gpui::App;
use release_channel::ReleaseChannel;
use zed_actions::dev;

use super::{Entry, MenuPlatform, MenuSpec};

pub fn menu(_platform: MenuPlatform, cx: &mut App) -> MenuSpec {
    let mut entries = vec![
        Entry::action(
            "Zoom In",
            zed_actions::IncreaseBufferFontSize { persist: false },
        ),
        Entry::action(
            "Zoom Out",
            zed_actions::DecreaseBufferFontSize { persist: false },
        ),
        Entry::action(
            "Reset Zoom",
            zed_actions::ResetBufferFontSize { persist: false },
        ),
        Entry::Separator,
        Entry::action("Split Right", bongos_window::actions::SplitWindowRight),
        Entry::action("Split Down", bongos_window::actions::SplitWindowBelow),
        Entry::action("Balance Windows", bongos_window::actions::BalancePanes),
        Entry::Separator,
        Entry::action("Full Screen", super::super::ToggleFullScreen),
        Entry::Separator,
        Entry::action("Project Tree", super::super::surfaces::Show),
        Entry::action("Outline", super::super::surfaces::ShowOutline),
        Entry::action("Git", super::super::surfaces::ShowPanel),
        Entry::action("Debugger", super::super::surfaces::ShowDebugger),
        Entry::action("Diagnostics", diagnostics::Deploy),
    ];
    if ReleaseChannel::try_global(cx) == Some(ReleaseChannel::Dev) {
        entries.push(Entry::Separator);
        entries.push(Entry::action("Toggle GPUI Inspector", dev::ToggleInspector));
    }
    MenuSpec::new("View", entries)
}
