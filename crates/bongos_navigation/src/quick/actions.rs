//! The `project_search` actions of quick project search. They are hidden from the command palette
//! and unbound until the feature is finished. The openers start or change a session; the others
//! act on the open one and say `No navigation picker` when there is none. Each routes to the
//! module that owns it.

use std::any::TypeId;

use bongos_emacs::prefix_arg::{Meaning, declare};
use command_palette_hooks::CommandPaletteFilter;
use gpui::{App, Context, Window, actions};
use workspace::Workspace;

use crate::quick::{modes, patterns, replace, session, to_buffer};
use crate::registry;

actions!(
    project_search,
    [
        /// Opens quick project search.
        Quick,
        /// Opens quick project search with regex mode, or sets it on the open one.
        QuickRegex,
        /// Opens quick project search with case sensitivity, or sets it on the open one.
        QuickCaseSensitive,
        /// Opens quick project search with whole word mode, or sets it on the open one.
        QuickWholeWord,
        /// Asks for an include pattern, then opens quick project search with it.
        QuickInclude,
        /// Asks for an exclude pattern, then opens quick project search with it.
        QuickExclude,
        /// Opens the results of quick project search in a buffer.
        QuickToBuffer,
        /// Switches regex mode in quick project search.
        QuickToggleRegex,
        /// Switches case sensitivity in quick project search.
        QuickToggleCaseSensitive,
        /// Switches whole word mode in quick project search.
        QuickToggleWholeWord,
        /// Asks for the include pattern of quick project search.
        QuickSetInclude,
        /// Asks for the exclude pattern of quick project search.
        QuickSetExclude,
        /// Limits quick project search to a directory.
        QuickScopeDirectory,
        /// Limits quick project search to the open buffers.
        QuickScopeOpenBuffers,
        /// Shows or hides the replacement field of quick project search.
        QuickToggleReplace,
        /// Replaces every match of quick project search.
        QuickReplaceAll,
    ]
);

/// The actions that read a prefix argument.
pub const READS: [&str; 1] = ["project_search::Quick"];

/// The actions that have no use for a prefix argument.
pub const IGNORED: [&str; 15] = [
    "project_search::QuickRegex",
    "project_search::QuickCaseSensitive",
    "project_search::QuickWholeWord",
    "project_search::QuickInclude",
    "project_search::QuickExclude",
    "project_search::QuickToBuffer",
    "project_search::QuickToggleRegex",
    "project_search::QuickToggleCaseSensitive",
    "project_search::QuickToggleWholeWord",
    "project_search::QuickSetInclude",
    "project_search::QuickSetExclude",
    "project_search::QuickScopeDirectory",
    "project_search::QuickScopeOpenBuffers",
    "project_search::QuickToggleReplace",
    "project_search::QuickReplaceAll",
];

/// The actions that run in an open session, which echo when none is open.
pub const IN_SESSION: [&str; 10] = [
    "project_search::QuickToBuffer",
    "project_search::QuickToggleRegex",
    "project_search::QuickToggleCaseSensitive",
    "project_search::QuickToggleWholeWord",
    "project_search::QuickSetInclude",
    "project_search::QuickSetExclude",
    "project_search::QuickScopeDirectory",
    "project_search::QuickScopeOpenBuffers",
    "project_search::QuickToggleReplace",
    "project_search::QuickReplaceAll",
];

type Handler = fn(&mut Workspace, &mut Window, &mut Context<Workspace>);

/// Every action, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<Quick>(),
        TypeId::of::<QuickRegex>(),
        TypeId::of::<QuickCaseSensitive>(),
        TypeId::of::<QuickWholeWord>(),
        TypeId::of::<QuickInclude>(),
        TypeId::of::<QuickExclude>(),
        TypeId::of::<QuickToBuffer>(),
        TypeId::of::<QuickToggleRegex>(),
        TypeId::of::<QuickToggleCaseSensitive>(),
        TypeId::of::<QuickToggleWholeWord>(),
        TypeId::of::<QuickSetInclude>(),
        TypeId::of::<QuickSetExclude>(),
        TypeId::of::<QuickScopeDirectory>(),
        TypeId::of::<QuickScopeOpenBuffers>(),
        TypeId::of::<QuickToggleReplace>(),
        TypeId::of::<QuickReplaceAll>(),
    ]
}

/// Declares the prefix argument of every action, hides them from the command palette and
/// registers the handlers of every workspace.
pub fn init(cx: &mut App) {
    for name in READS {
        declare(cx, name, Meaning::Reads);
    }
    for name in IGNORED {
        declare(cx, name, Meaning::Ignored);
    }
    let types = action_types();
    CommandPaletteFilter::update_global(cx, |filter, _| filter.hide_action_types(&types));
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        macro_rules! route {
            ($($action:ident => $handler:path),* $(,)?) => {$(
                workspace.register_action(|workspace, _: &$action, window, cx| {
                    let handler: Handler = $handler;
                    handler(workspace, window, cx)
                });
            )*};
        }
        macro_rules! in_session {
            ($($action:ident => $handler:path),* $(,)?) => {$(
                workspace.register_action(|workspace, _: &$action, window, cx| {
                    registry::in_session(window, cx, |session, window, cx| {
                        $handler(workspace, session, window, cx)
                    });
                });
            )*};
        }
        route! {
            Quick => session::open,
            QuickRegex => modes::regex,
            QuickCaseSensitive => modes::case_sensitive,
            QuickWholeWord => modes::whole_word,
            QuickInclude => patterns::include,
            QuickExclude => patterns::exclude,
        }
        in_session! {
            QuickToBuffer => to_buffer::to_buffer,
            QuickToggleRegex => modes::toggle_regex,
            QuickToggleCaseSensitive => modes::toggle_case_sensitive,
            QuickToggleWholeWord => modes::toggle_whole_word,
            QuickSetInclude => patterns::set_include,
            QuickSetExclude => patterns::set_exclude,
            QuickScopeDirectory => patterns::scope_directory,
            QuickScopeOpenBuffers => modes::scope_open_buffers,
            QuickToggleReplace => replace::toggle,
            QuickReplaceAll => replace::replace_all,
        }
    })
    .detach();
}

#[cfg(test)]
#[path = "actions_tests.rs"]
mod tests;
