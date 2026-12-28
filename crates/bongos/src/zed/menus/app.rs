use gpui::{App, SystemMenuType};

use super::{Entry, MenuPlatform, MenuSpec};

/// The application menu, the one menu that differs between platforms: macOS adds About, Services,
/// Hide and Quit, which the other platforms keep in Help and File.
pub fn menu(platform: MenuPlatform, _cx: &mut App) -> MenuSpec {
    let mac = platform == MenuPlatform::MacOs;
    let mut entries = Vec::new();
    if mac {
        entries.push(Entry::action("About bongos", zed_actions::About));
        entries.push(Entry::Separator);
    }
    entries.push(Entry::Submenu(MenuSpec::new(
        "Settings",
        vec![
            Entry::action("Settings Editor", zed_actions::settings::OpenEditor),
            Entry::action("Open Settings", zed_actions::OpenSettings),
            Entry::action("General Settings", zed_actions::settings::OpenGeneral),
            Entry::action("Run First-Run Setup", bongos_setup::setup::RunFirstRunSetup),
            Entry::action("Open Settings File", super::super::OpenSettingsFile),
            Entry::action("Open Project Settings", zed_actions::OpenProjectSettings),
            Entry::action(
                "Open Project Settings File",
                super::super::OpenProjectSettingsFile,
            ),
            Entry::action("Open Default Settings", super::super::OpenDefaultSettings),
            Entry::Separator,
            Entry::action("Open Keymap", zed_actions::OpenKeymap),
            Entry::action("Open Keymap File", zed_actions::OpenKeymapFile),
            Entry::action("Open Default Key Bindings", zed_actions::OpenDefaultKeymap),
            Entry::Separator,
            Entry::action(
                "Select Theme...",
                zed_actions::theme_selector::Toggle::default(),
            ),
        ],
    )));
    entries.push(Entry::Separator);
    if mac {
        entries.push(Entry::SystemMenu("Services", SystemMenuType::Services));
        entries.push(Entry::Separator);
    }
    entries.push(Entry::action(
        "Extensions",
        zed_actions::Extensions::default(),
    ));
    #[cfg(not(target_os = "windows"))]
    {
        entries.push(Entry::action("Install CLI", bongos_app::InstallCli));
        entries.push(Entry::action(
            "Import bongos Settings",
            bongos_app::ImportBongosSettings,
        ));
    }
    if mac {
        entries.push(Entry::Separator);
        entries.push(Entry::action("Hide bongos", super::super::Hide));
        entries.push(Entry::action("Hide Others", super::super::HideOthers));
        entries.push(Entry::action("Show All", super::super::ShowAll));
        entries.push(Entry::Separator);
        entries.push(Entry::action("Quit bongos", zed_actions::Quit));
    }
    MenuSpec::new("bongos", entries)
}
