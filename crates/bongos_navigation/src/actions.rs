//! The `navigation` actions. The six openers start a picker; the others act on the open one
//! and say `No navigation picker` when there is none. Each routes to the module that owns it.

use bongos_emacs::prefix_arg::{Meaning, declare};
use gpui::{App, Context, Window, actions};
use workspace::Workspace;

use crate::{goto_file, lines, switcher, switcher_kill, target};

actions!(
    navigation,
    [
        /// Opens the buffer switcher.
        SwitchBuffer,
        /// Kills the highlighted buffer in the buffer switcher.
        KillBuffer,
        /// Opens the highlighted row in a pane chosen by letter.
        OpenInPane,
        /// Opens the go to file picker; a chosen file opens in the current pane.
        GoToFile,
        /// Opens the go to file picker; a chosen file opens in another pane.
        GoToFileOtherPane,
        /// Opens the go to file picker; a chosen file opens in a split to the right.
        GoToFileSplitRight,
        /// Opens the go to file picker; a chosen file opens in a split below.
        GoToFileSplitDown,
        /// Opens the picker over the lines of the current buffer.
        SearchBufferLines,
    ]
);

/// The actions, none of which has a use for a prefix argument.
pub const IGNORED: [&str; 8] = [
    "navigation::SwitchBuffer",
    "navigation::KillBuffer",
    "navigation::OpenInPane",
    "navigation::GoToFile",
    "navigation::GoToFileOtherPane",
    "navigation::GoToFileSplitRight",
    "navigation::GoToFileSplitDown",
    "navigation::SearchBufferLines",
];

/// The actions that run in an open picker, which echo when none is open.
pub const IN_SESSION: [&str; 2] = ["navigation::KillBuffer", "navigation::OpenInPane"];

type Handler = fn(&mut Workspace, &mut Window, &mut Context<Workspace>);

/// Declares the prefix argument of every action and registers the handlers of every workspace.
pub fn init(cx: &mut App) {
    for name in IGNORED {
        declare(cx, name, Meaning::Ignored);
    }
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        macro_rules! route {
            ($($action:ident => $handler:path),* $(,)?) => {$(
                workspace.register_action(|workspace, _: &$action, window, cx| {
                    let handler: Handler = $handler;
                    handler(workspace, window, cx)
                });
            )*};
        }
        route! {
            SwitchBuffer => switcher::open,
            KillBuffer => switcher_kill::kill,
            OpenInPane => target::open_in_pane,
            GoToFile => goto_file::open_current,
            GoToFileOtherPane => goto_file::open_other_pane,
            GoToFileSplitRight => goto_file::open_split_right,
            GoToFileSplitDown => goto_file::open_split_down,
            SearchBufferLines => lines::open,
        }
    })
    .detach();
}

#[cfg(test)]
#[path = "actions_tests.rs"]
mod tests;
