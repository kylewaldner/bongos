use gpui::App;

use super::{Entry, MenuPlatform, MenuSpec};

pub fn menu(_platform: MenuPlatform, _cx: &mut App) -> MenuSpec {
    MenuSpec::new(
        "Notes",
        vec![
            Entry::action("New Note", bongos_notes::notes::New),
            Entry::action("Find Note…", bongos_notes::notes::List),
            Entry::action("Open Default Note", bongos_notes::notes::OpenDefault),
            Entry::Separator,
            Entry::action("New Scratch Buffer", bongos_buffers::actions::NewScratch),
            Entry::action("Scratch Buffers", bongos_buffers::actions::Scratch),
            Entry::Separator,
            Entry::action("New Scratch Note", bongos_scratch::scratch::New),
            Entry::action("Scratch Notes", bongos_scratch::scratch::List),
        ],
    )
}
