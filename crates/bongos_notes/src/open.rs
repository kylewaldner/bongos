//! Opening a note file in a workspace.

use std::path::PathBuf;

use gpui::{App, Entity, TaskExt as _, Window};
use workspace::{OpenOptions, Workspace};

/// Opens the note file at `path` in the active pane of `workspace`, where any file opens by
/// default. Errors are logged. Other views call this to show a note they list.
///
/// `workspace` is updated, so this must not run inside an update of that same workspace; defer it
/// with `Window::defer` when it would.
pub fn open_note(path: PathBuf, workspace: &Entity<Workspace>, window: &mut Window, cx: &mut App) {
    workspace.update(cx, |workspace, cx| {
        workspace
            .open_abs_path(path, OpenOptions::default(), window, cx)
            .detach_and_log_err(cx);
    });
}
