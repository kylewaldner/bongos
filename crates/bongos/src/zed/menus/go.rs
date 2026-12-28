use gpui::App;

use super::{Entry, MenuPlatform, MenuSpec};

pub fn menu(_platform: MenuPlatform, _cx: &mut App) -> MenuSpec {
    MenuSpec::new(
        "Go",
        vec![
            Entry::action("Back", workspace::GoBack),
            Entry::action("Forward", workspace::GoForward),
            Entry::Separator,
            Entry::action("Go to File…", bongos_navigation::actions::GoToFile),
            Entry::action("Switch Buffer…", bongos_navigation::actions::SwitchBuffer),
            Entry::Separator,
            Entry::action(
                "Go to Symbol in Editor…",
                zed_actions::outline::ToggleOutline,
            ),
            Entry::action(
                "Go to Line…",
                bongos_emacs::actions::GotoLine::default(),
            ),
            Entry::Separator,
            Entry::action(
                "Go to Definition",
                bongos_emacs::actions::XrefFindDefinitions,
            ),
            Entry::action(
                "Find All References",
                editor::actions::FindAllReferences::default(),
            ),
            Entry::Separator,
            Entry::action("Next Problem", editor::actions::GoToDiagnostic::default()),
            Entry::action(
                "Previous Problem",
                editor::actions::GoToPreviousDiagnostic::default(),
            ),
        ],
    )
}
