use gpui::App;

use super::{Entry, MenuPlatform, MenuSpec};

pub fn menu(_platform: MenuPlatform, _cx: &mut App) -> MenuSpec {
    MenuSpec::new(
        "Go",
        vec![
            Entry::action("Back", workspace::GoBack),
            Entry::action("Forward", workspace::GoForward),
            Entry::Separator,
            Entry::action("Command Palette...", zed_actions::command_palette::Toggle),
            Entry::Separator,
            Entry::action("Go to File...", workspace::ToggleFileFinder::default()),
            Entry::action(
                "Go to Symbol in Editor...",
                zed_actions::outline::ToggleOutline,
            ),
            Entry::action("Go to Line/Column...", editor::actions::ToggleGoToLine),
            Entry::Separator,
            Entry::action("Go to Definition", editor::actions::GoToDefinition),
            Entry::action("Go to Declaration", editor::actions::GoToDeclaration),
            Entry::action("Go to Type Definition", editor::actions::GoToTypeDefinition),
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

pub fn run_menu(_platform: MenuPlatform, _cx: &mut App) -> MenuSpec {
    MenuSpec::new(
        "Run",
        vec![
            Entry::action(
                "Spawn Task",
                zed_actions::Spawn::ViaModal {
                    reveal_target: None,
                },
            ),
            Entry::action("Start Debugger", debugger_ui::Start),
            Entry::Separator,
            Entry::action("Edit tasks.json...", crate::zed::OpenProjectTasks),
            Entry::action("Edit debug.json...", zed_actions::OpenProjectDebugTasks),
            Entry::Separator,
            Entry::action("Continue", debugger_ui::Continue),
            Entry::action("Step Over", debugger_ui::StepOver),
            Entry::action("Step Into", debugger_ui::StepInto),
            Entry::action("Step Out", debugger_ui::StepOut),
            Entry::Separator,
            Entry::action("Toggle Breakpoint", editor::actions::ToggleBreakpoint),
            Entry::action("Edit Breakpoint", editor::actions::EditLogBreakpoint),
            Entry::action("Clear All Breakpoints", debugger_ui::ClearAllBreakpoints),
        ],
    )
}
