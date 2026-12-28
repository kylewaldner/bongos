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
            Entry::os_action("Paste", editor::actions::Paste, OsAction::Paste),
            Entry::os_action(
                "Select All",
                editor::actions::SelectAll,
                OsAction::SelectAll,
            ),
            Entry::Separator,
            Entry::Submenu(find_and_replace()),
            Entry::action("Go to Line…", bongos_emacs::actions::GotoLine::default()),
            Entry::Separator,
            Entry::action(
                "Toggle Line Comment",
                editor::actions::ToggleComments::default(),
            ),
        ],
    )
}

/// The Emacs search and replace commands, which run bongos isearch and query replace.
fn find_and_replace() -> MenuSpec {
    MenuSpec::new(
        "Find and Replace",
        vec![
            Entry::action("Search Forward", bongos_isearch::actions::Forward),
            Entry::action("Search Backward", bongos_isearch::actions::Backward),
            Entry::action(
                "Regexp Search Forward",
                bongos_isearch::actions::ForwardRegexp,
            ),
            Entry::action(
                "Regexp Search Backward",
                bongos_isearch::actions::BackwardRegexp,
            ),
            Entry::Separator,
            Entry::action("Query Replace", bongos_query_replace::actions::QueryReplace),
            Entry::action(
                "Query Replace Regexp",
                bongos_query_replace::actions::QueryReplaceRegexp,
            ),
            Entry::action(
                "Replace String",
                bongos_query_replace::actions::ReplaceString,
            ),
            Entry::action(
                "Replace Regexp",
                bongos_query_replace::actions::ReplaceRegexp,
            ),
        ],
    )
}
