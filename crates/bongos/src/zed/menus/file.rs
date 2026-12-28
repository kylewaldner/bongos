use gpui::App;

use super::{Entry, MenuPlatform, MenuSpec};

pub fn menu(platform: MenuPlatform, cx: &mut App) -> MenuSpec {
    let mac = platform == MenuPlatform::MacOs;
    let server_on = bongos_server::survival::keeps_running(cx);
    let mut entries = vec![
        Entry::action("New", workspace::NewFile),
        Entry::action("New Window", workspace::NewWindow),
        Entry::Separator,
    ];
    if !mac {
        entries.push(Entry::action("Open File...", workspace::OpenFiles));
    }
    entries.push(Entry::action(
        if mac { "Open…" } else { "Open Folder..." },
        workspace::Open::default(),
    ));
    entries.extend([
        Entry::action("Open Recent…", zed_actions::OpenRecent::default()),
        Entry::Separator,
        Entry::action("Add Folder to Project…", workspace::AddFolderToProject),
        Entry::Separator,
        Entry::action("Save", workspace::Save { save_intent: None }),
        Entry::action("Save As…", workspace::SaveAs),
        Entry::action("Save All", workspace::SaveAll { save_intent: None }),
        Entry::Separator,
        Entry::action(
            "Close Editor",
            workspace::CloseActiveItem {
                save_intent: None,
                close_pinned: true,
            },
        ),
        Entry::action("Close Project", workspace::CloseProject),
    ]);
    if server_on {
        entries.push(Entry::action("Close Window", bongos_server::windows::Close));
    } else {
        entries.push(Entry::action("Close Window", workspace::CloseWindow));
    }
    MenuSpec::new("File", entries)
}
