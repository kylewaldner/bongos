use gpui::{App, OsAction};

use super::{Entry, MenuPlatform, MenuSpec};

pub fn menu(_platform: MenuPlatform, _cx: &mut App) -> MenuSpec {
    MenuSpec::new(
        "Edit",
        vec![
            Entry::os_action("Undo", editor::actions::Undo, OsAction::Undo),
            Entry::os_action("Redo", editor::actions::Redo, OsAction::Redo),
            Entry::Separator,
            Entry::os_action("Cut", editor::actions::Cut, OsAction::Cut),
            Entry::os_action("Copy", editor::actions::Copy, OsAction::Copy),
            Entry::action("Copy and Trim", editor::actions::CopyAndTrim),
            Entry::os_action("Paste", editor::actions::Paste, OsAction::Paste),
            Entry::Separator,
            Entry::action("Find", search::buffer_search::Deploy::find()),
            Entry::action("Find in Project", workspace::DeploySearch::default()),
            Entry::Separator,
            Entry::action(
                "Toggle Line Comment",
                editor::actions::ToggleComments::default(),
            ),
        ],
    )
}

pub fn selection_menu(_platform: MenuPlatform, _cx: &mut App) -> MenuSpec {
    MenuSpec::new(
        "Selection",
        vec![
            Entry::os_action(
                "Select All",
                editor::actions::SelectAll,
                OsAction::SelectAll,
            ),
            Entry::action("Expand Selection", editor::actions::SelectLargerSyntaxNode),
            Entry::action("Shrink Selection", editor::actions::SelectSmallerSyntaxNode),
            Entry::action("Select Next Sibling", editor::actions::SelectNextSyntaxNode),
            Entry::action(
                "Select Previous Sibling",
                editor::actions::SelectPreviousSyntaxNode,
            ),
            Entry::Separator,
            Entry::action(
                "Add Cursor Above",
                editor::actions::AddSelectionAbove {
                    skip_soft_wrap: true,
                },
            ),
            Entry::action(
                "Add Cursor Below",
                editor::actions::AddSelectionBelow {
                    skip_soft_wrap: true,
                },
            ),
            Entry::action(
                "Select Next Occurrence",
                editor::actions::SelectNext {
                    replace_newest: false,
                },
            ),
            Entry::action(
                "Select Previous Occurrence",
                editor::actions::SelectPrevious {
                    replace_newest: false,
                },
            ),
            Entry::action("Select All Occurrences", editor::actions::SelectAllMatches),
            Entry::Separator,
            Entry::action("Move Line Up", editor::actions::MoveLineUp),
            Entry::action("Move Line Down", editor::actions::MoveLineDown),
            Entry::action("Duplicate Selection", editor::actions::DuplicateLineDown),
        ],
    )
}
