use gpui::App;

use super::{Entry, MenuPlatform, MenuSpec};

pub fn menu(_platform: MenuPlatform, cx: &mut App) -> MenuSpec {
    let close_window = if bongos_server::survival::keeps_running(cx) {
        Entry::action("Close Window", bongos_server::windows::Close)
    } else {
        Entry::action("Close Window", workspace::CloseWindow)
    };
    MenuSpec::new(
        "File",
        vec![
            Entry::action("New", workspace::NewFile),
            Entry::action("New Window", workspace::NewWindow),
            Entry::Separator,
            Entry::action("Open File…", workspace::OpenFiles),
            Entry::action("Open Folder…", workspace::Open::default()),
            Entry::action("Open Recent…", zed_actions::OpenRecent::default()),
            Entry::action("Add Folder to Project…", workspace::AddFolderToProject),
            Entry::Separator,
            Entry::action("Save", workspace::Save { save_intent: None }),
            Entry::action("Save As…", workspace::SaveAs),
            Entry::action("Save All", workspace::SaveAll { save_intent: None }),
            Entry::Separator,
            Entry::action("Close Buffer", bongos_buffers::actions::KillBuffer),
            close_window,
            Entry::Separator,
            Entry::action("Quit bongos", zed_actions::Quit),
        ],
    )
}
