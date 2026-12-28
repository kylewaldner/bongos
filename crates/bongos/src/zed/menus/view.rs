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
        Entry::action(
            "Reset All Zoom",
            zed_actions::ResetAllZoom { persist: false },
        ),
        Entry::Separator,
        Entry::Submenu(MenuSpec::new(
            "Editor Layout",
            vec![
                Entry::action("Split Up", workspace::SplitUp::default()),
                Entry::action("Split Down", workspace::SplitDown::default()),
                Entry::action("Split Left", workspace::SplitLeft::default()),
                Entry::action("Split Right", workspace::SplitRight::default()),
            ],
        )),
        Entry::Separator,
        Entry::action("Project Tree", super::super::surfaces::Show),
        Entry::action("Outline", super::super::surfaces::ShowOutline),
        Entry::action("Git", super::super::surfaces::ShowPanel),
        Entry::action("Debugger", super::super::surfaces::ShowDebugger),
        Entry::Separator,
        Entry::action("Diagnostics", diagnostics::Deploy),
        Entry::Separator,
    ];
    if ReleaseChannel::try_global(cx) == Some(ReleaseChannel::Dev) {
        entries.push(Entry::action("Toggle GPUI Inspector", dev::ToggleInspector));
    }
    MenuSpec::new("View", entries)
}
