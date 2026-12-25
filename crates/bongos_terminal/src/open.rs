//! Opening a shell as a terminal buffer: the one function every `terminal: open` command calls.

use std::path::PathBuf;

use bongos_work::show_toast;
use gpui::{App, Entity, Window};
use project::Project;
use terminal_view::{buffer, terminals};
use util::ResultExt as _;
use workspace::{MultiWorkspace, Workspace};

/// Starts a shell in `directory` and shows it as a terminal buffer in the active center pane of
/// the window's active workspace. The buffer is registered under `project`, or under none (it
/// then belongs to the global buffer list only). The shell itself is spawned through the
/// workspace's project. When it cannot be spawned nothing is registered and a toast says why.
///
/// Call it with no lease on the workspace held (from a command handler, defer it first).
pub fn open_shell_terminal(
    directory: PathBuf,
    project: Option<Entity<Project>>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(workspace) = active_workspace(window, cx) else {
        return;
    };
    let spawning_project = workspace.read(cx).project().clone();
    if !terminals::is_enabled_in_workspace(workspace.read(cx), cx) {
        workspace.update(cx, |workspace, cx| {
            show_toast(
                workspace,
                "Cannot open a terminal: terminal not yet supported for remote projects"
                    .to_string(),
                cx,
            )
        });
        return;
    }
    let creating = terminals::create_shell_terminal(&spawning_project, false, Some(directory), cx);
    let project = project.map(|project| project.downgrade());
    window
        .spawn(cx, async move |cx| match creating.await {
            Ok(terminal) => {
                cx.update(|window, cx| {
                    buffer::show_terminal_buffer(terminal, project, &workspace, window, cx)
                })
                .log_err();
            }
            Err(error) => {
                cx.update(|_, cx| {
                    workspace.update(cx, |workspace, cx| {
                        show_toast(
                            workspace,
                            format!("Cannot open a terminal: {error:#}"),
                            cx,
                        )
                    })
                })
                .log_err();
            }
        })
        .detach();
}

fn active_workspace(window: &Window, cx: &App) -> Option<Entity<Workspace>> {
    if let Some(multi_workspace) = window.root::<MultiWorkspace>() {
        return Some(multi_workspace?.read(cx).workspace().clone());
    }
    window.root::<Workspace>().flatten()
}
