//! Scrolling the other window a page at a time, without moving focus.

use editor::{Editor, scroll::ScrollAmount};
use gpui::{Context, Window};
use workspace::Workspace;

use crate::{actions, targets::targets};

/// Scrolls the editor of the next window (the one after the focused window in the order
/// `SwitchWindow` uses, wrapping around) by `pages`. Nothing happens with a single window or when
/// the other window does not show an editor. Focus stays where it is.
fn scroll_other(
    workspace: &mut Workspace,
    pages: f32,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let panes = targets(workspace, window, cx);
    let current = workspace.focused_pane(window, cx);
    let other = match panes.iter().position(|pane| *pane == current) {
        Some(ix) => panes[(ix + 1) % panes.len()].clone(),
        None => match panes.first() {
            Some(first) => first.clone(),
            None => return,
        },
    };
    if other == current {
        return;
    }
    let Some(editor) = other
        .read(cx)
        .active_item()
        .and_then(|item| item.act_as::<Editor>(cx))
    else {
        return;
    };
    editor.update(cx, |editor, cx| {
        editor.scroll_screen(&ScrollAmount::Page(pages), window, cx)
    });
}

/// Scrolls the other window down a page.
pub(crate) fn scroll_other_window(
    workspace: &mut Workspace,
    _: &actions::ScrollOtherWindow,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    scroll_other(workspace, 1.0, window, cx);
}

/// Scrolls the other window up a page.
pub(crate) fn scroll_other_window_down(
    workspace: &mut Workspace,
    _: &actions::ScrollOtherWindowDown,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    scroll_other(workspace, -1.0, window, cx);
}
