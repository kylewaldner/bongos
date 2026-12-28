//! The key of the `github: status` buffer: `github::ActOnStatusLine` acts on the line under the
//! cursor. A held line releases its task (through the release confirmation), the pause line
//! clears the pause (through its confirmation), any other line does nothing.

use std::any::Any;

use command_palette_hooks::CommandPaletteFilter;
use editor::{Addon, Editor};
use gpui::{App, Context, KeyContext, Window};
use workspace::Workspace;

use crate::actions::github;

/// The key context of the status buffer.
pub const KEY_CONTEXT: &str = "GithubStatus";

/// What a line of the status text stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatusLine {
    /// A task kept halted.
    Held(String),
    /// The recorded pause.
    Pause,
}

/// The line `row` (zero based) of `text`, when it is a held line (in the "held" section, as
/// `HeldView::lines` writes it) or the first line of the "pause" section of a recorded pause.
pub fn classify(text: &str, row: usize) -> Option<StatusLine> {
    let mut section = "";
    for (index, line) in text.lines().enumerate() {
        if !line.starts_with(' ') && !line.is_empty() {
            section = line;
        }
        if index != row {
            continue;
        }
        let body = line
            .strip_prefix("    ")
            .filter(|body| !body.starts_with(' '))?;
        return match section {
            "held" => body
                .split_once(": class ")
                .filter(|(task, _)| !task.is_empty())
                .map(|(task, _)| StatusLine::Held(task.to_string())),
            "pause" if body.starts_with("ends ") || body.starts_with("ended ") => {
                Some(StatusLine::Pause)
            }
            _ => None,
        };
    }
    None
}

/// The action `enter` takes on the line: release the held task, or clear the pause.
pub fn line_action(text: &str, row: usize) -> Option<Box<dyn gpui::Action>> {
    match classify(text, row)? {
        StatusLine::Held(task) => Some(Box::new(github::ReleaseTaskFor { task })),
        StatusLine::Pause => Some(Box::new(github::ClearPause)),
    }
}

/// Whether the command palette shows `github::ActOnStatusLine`, so that its key may be named.
pub fn act_is_offered(cx: &App) -> bool {
    !CommandPaletteFilter::try_global(cx)
        .is_some_and(|filter| filter.is_hidden(&github::ActOnStatusLine))
}

/// The hint of the line `row`: what acting on it does, naming `enter` only while the action is
/// shown. `None` for a line nothing acts on.
pub fn line_hint(text: &str, row: usize, cx: &App) -> Option<String> {
    let what = match classify(text, row)? {
        StatusLine::Held(task) => format!("release task {task}"),
        StatusLine::Pause => "clear the pause".to_string(),
    };
    Some(if act_is_offered(cx) {
        format!("enter: {what}")
    } else {
        what
    })
}

/// Marks an editor as the status buffer: adds [`KEY_CONTEXT`] to its key context.
pub struct StatusAddon;

impl Addon for StatusAddon {
    fn extend_key_context(&self, context: &mut KeyContext, _: &App) {
        context.add(KEY_CONTEXT);
    }

    fn to_any(&self) -> &dyn Any {
        self
    }
}

/// Registers [`StatusAddon`] on `editor`.
pub fn attach(editor: &mut Editor) {
    editor.register_addon(StatusAddon);
}

/// The handler of `github::ActOnStatusLine`: dispatches the action of the line under the cursor
/// of the active status buffer.
pub fn act_on_status_line(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(editor) = workspace.active_item_as::<Editor>(cx) else {
        return;
    };
    let action = editor.update(cx, |editor, cx| {
        editor.addon::<StatusAddon>()?;
        let snapshot = editor.display_snapshot(cx);
        let row = editor
            .selections
            .newest::<multi_buffer::MultiBufferPoint>(&snapshot)
            .head()
            .row as usize;
        line_action(&editor.text(cx), row)
    });
    if let Some(action) = action {
        window.dispatch_action(action, cx);
    }
}
