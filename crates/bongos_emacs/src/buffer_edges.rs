//! "End of buffer" and "Beginning of buffer": under the Emacs base keymap, a `MoveDown` or
//! `MoveUp` that reached the workspace (an editor that moved handles the action and stops it, one
//! that could not move lets it propagate) with the cursor of the focused full editor on the last or
//! first row says so in the echo area. The action keeps propagating.

use editor::Editor;
use gpui::{App, Context, Focusable as _, Window};
use settings::{BaseKeymap, Settings as _};
use workspace::Workspace;
use zed_actions::editor::{MoveDown, MoveUp};

/// Which end of the buffer an unmoved cursor is at, for `down`, as the echo says it.
pub(crate) fn edge_message(down: bool, row: u32, last_row: u32) -> Option<&'static str> {
    match down {
        true if row >= last_row => Some("End of buffer"),
        false if row == 0 => Some("Beginning of buffer"),
        _ => None,
    }
}

fn at_edge(
    workspace: &Workspace,
    down: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<&'static str> {
    if *BaseKeymap::get_global(cx) != BaseKeymap::Emacs {
        return None;
    }
    let editor = workspace.active_item_as::<Editor>(cx)?;
    if !editor.focus_handle(cx).is_focused(window) {
        return None;
    }
    editor.update(cx, |editor, cx| {
        if !editor.mode().is_full() || editor.selections.count() != 1 {
            return None;
        }
        let display = editor.display_snapshot(cx);
        let row = editor.selections.newest_display(&display).head().row().0;
        edge_message(down, row, display.max_point().row().0)
    })
}

fn report(workspace: &mut Workspace, down: bool, window: &mut Window, cx: &mut Context<Workspace>) {
    if let Some(text) = at_edge(workspace, down, window, cx) {
        bongos_minibuffer::message(window, cx, text);
    }
    cx.propagate();
}

/// Registers the listeners on every workspace.
pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace.register_action(|workspace, _: &MoveDown, window, cx| {
            report(workspace, true, window, cx)
        });
        workspace.register_action(|workspace, _: &MoveUp, window, cx| {
            report(workspace, false, window, cx)
        });
    })
    .detach();
}
