//! Opening a shell as a terminal buffer: the one function every `terminal: open` command calls.

use std::path::PathBuf;

use ::terminal::terminal_settings::TerminalSettings;
use bongos_work::show_toast;
use gpui::{App, Entity, Window};
use project::Project;
use settings::{Settings as _, TerminalPosition};
use terminal_view::{buffer, terminals};
use util::ResultExt as _;
use workspace::{MultiWorkspace, Workspace};

use crate::position::{Placement, ask_position, new_pane, zoom_if_full_screen};

/// Starts a shell in `directory` and shows it as a terminal buffer in the window's active
/// workspace, in the place the `terminal.default_position` setting names. The buffer is registered under `project`, or under none (it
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
    open_shell_terminal_placed(directory, project, Placement::Setting, window, cx)
}

/// [`open_shell_terminal`] that, with [`Placement::Ask`], first reads the position in the
/// minibuffer (the setting's value first); cancelling opens nothing, and the setting is left as
/// it is.
pub fn open_shell_terminal_placed(
    directory: PathBuf,
    project: Option<Entity<Project>>,
    placement: Placement,
    window: &mut Window,
    cx: &mut App,
) {
    let setting = TerminalSettings::get_global(cx).default_position;
    if placement == Placement::Setting {
        open_at(directory, project, setting, window, cx);
        return;
    }
    let Some(workspace) = active_workspace(window, cx) else {
        return;
    };
    workspace.update(cx, |workspace, cx| {
        ask_position(
            workspace,
            setting,
            window,
            cx,
            move |position, window, cx| {
                window.defer(cx, move |window, cx| {
                    open_at(directory, project, position, window, cx)
                })
            },
        )
    });
}

/// Starts a shell in `directory` and shows it as a terminal buffer placed at `position`.
fn open_at(
    directory: PathBuf,
    project: Option<Entity<Project>>,
    position: TerminalPosition,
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
                    let pane = workspace.update(cx, |workspace, cx| {
                        new_pane(workspace, position, window, cx)
                    });
                    buffer::show_terminal_buffer_in(
                        terminal, project, &workspace, &pane, window, cx,
                    );
                    zoom_if_full_screen(position, &pane, window, cx);
                })
                .log_err();
            }
            Err(error) => {
                cx.update(|_, cx| {
                    workspace.update(cx, |workspace, cx| {
                        show_toast(workspace, format!("Cannot open a terminal: {error:#}"), cx)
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
