//! Which editor a pane item stands for, for the commands that act on "the active editor".

use editor::Editor;
use gpui::{App, Entity, Focusable as _};
use workspace::ItemHandle;

/// The editor `item` is, or wraps as its whole view: an item that acts as an editor and hands
/// that editor's focus handle as its own. That admits a scratch note's tab, and also the diff
/// views (commit, text, file and project diffs) while their editor has the focus. Views that
/// keep a focus of their own beside the editor they act as, such as the markdown preview, the
/// language server log, project search and diagnostics, are left out.
pub fn item_editor(item: &dyn ItemHandle, cx: &App) -> Option<Entity<Editor>> {
    if let Some(editor) = item.downcast::<Editor>() {
        return Some(editor);
    }
    let editor = item.act_as::<Editor>(cx)?;
    (item.item_focus_handle(cx) == editor.focus_handle(cx)).then_some(editor)
}
