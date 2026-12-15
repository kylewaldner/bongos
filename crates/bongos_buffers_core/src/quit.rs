//! Quitting and closing windows with hidden buffers.
//!
//! Closing a tab only hides a listed buffer, so a buffer with unsaved changes can be hidden from
//! every pane. While `buffers.enabled` is on, the workspace's hidden dirty items hook lists those
//! buffers, one view of each, so quitting (or closing the last window) asks about them along with
//! the shown ones, each buffer once. Closing a window while another stays open keeps its buffers:
//! they stay listed, and one with unsaved changes gets a hidden view in an open window so the
//! quit can still ask about it.
//!
//! Hiding never saves. Closing a tab of a listed buffer drops the tab with no save, even when the
//! close asked to save first: the hide hook runs inside the pane's update and must not touch the
//! pane or the workspace, so it cannot start a save. Nothing is lost by it, since the edits stay
//! in the buffer, the buffer list marks it modified and the quit asks about it. Killing a buffer
//! does not go through that close: the kill asks about unsaved changes itself.

use gpui::App;

use crate::live;

/// Installs the hidden dirty items hook while `on` and removes it while off.
pub(crate) fn sync(on: bool, cx: &mut App) {
    if on {
        workspace::buffers::set_hidden_dirty_hook(live::hidden_dirty_views, cx);
    } else {
        workspace::buffers::clear_hidden_dirty_hook(cx);
    }
}
