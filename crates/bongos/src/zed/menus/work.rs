use gpui::App;

use super::{Entry, MenuPlatform, MenuSpec};

pub fn menu(_platform: MenuPlatform, _cx: &mut App) -> MenuSpec {
    MenuSpec::new(
        "Work",
        vec![
            Entry::action("Work", bongos_work::work::Show),
            Entry::action("New Task", bongos_work::task::New),
            Entry::action("Start Work", bongos_work::task::Start),
            Entry::action("Task Details", bongos_work::task::ShowDetails),
            Entry::action("Projects", bongos_work::project::List),
            Entry::action("Open Project…", bongos_work::project::Open),
            Entry::Separator,
            Entry::action("Lanes", bongos_lanes_ui::actions::lanes::Show),
            Entry::action("Start Lanes", bongos_lanes_ui::actions::lanes::Start),
            Entry::action("Stop Lanes", bongos_lanes_ui::actions::lanes::Stop),
            Entry::Separator,
            Entry::action("Inbox", bongos_inbox::Open),
        ],
    )
}
