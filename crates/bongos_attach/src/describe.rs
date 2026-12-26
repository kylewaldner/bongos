//! The tools that read the screen as text: `attach_windows` lists the open windows and
//! `attach_describe` describes one (its panes and tabs, the focused editor's visible lines and
//! cursors, the minibuffer and the status bar).

use bongos_attach_model::{
    AttachDescribeInput, AttachDescribeOutput, AttachWindowsOutput, CursorPosition,
    EditorDescription, MinibufferDescription, PaneDescription, PaneItem, StatusSlot, WindowEntry,
};
use bongos_mcp_model::text_content;
use bongos_minibuffer::{SessionView, minibuffer_for_window};
use editor::{Bias, DisplayPoint, Editor, display_map::DisplayRow};
use gpui::{AnyWindowHandle, App, AppContext as _, Focusable as _, Task, Window};
use serde::Serialize;
use serde_json::Value;
use workspace::item::ItemBufferKind;
use workspace::{ItemHandle as _, MultiWorkspace, Workspace};

use crate::input::{WINDOW_NOT_FOUND, resolve_window};
use crate::server::{AttachServer, ToolOutcome};

/// How many rows the editor description covers when the editor has not been drawn yet, so it
/// does not know how many rows fit.
const UNDRAWN_ROWS: u32 = 50;

fn json_answer(output: &impl Serialize) -> ToolOutcome {
    serde_json::to_string(output)
        .map(|text| vec![text_content(&text)])
        .map_err(|error| format!("cannot encode the answer: {error}"))
}

/// The workspace `window` shows: the active one of a multi workspace, or its root workspace.
fn window_workspace(window: &Window, cx: &App) -> Option<gpui::Entity<Workspace>> {
    if let Some(multi_workspace) = window.root::<MultiWorkspace>() {
        return Some(multi_workspace?.read(cx).workspace().clone());
    }
    window.root::<Workspace>().flatten()
}

/// The entry of `handle` in the window list.
fn window_entry(handle: AnyWindowHandle, cx: &mut App) -> Option<WindowEntry> {
    let focused = cx.active_window() == Some(handle);
    cx.update_window(handle, |_, window, cx| {
        let size = window.viewport_size();
        let (width, height) = (f32::from(size.width), f32::from(size.height));
        let mut title = window.window_title();
        if title.is_empty()
            && let Some(item) =
                window_workspace(window, cx).and_then(|w| w.read(cx).active_item(cx))
        {
            title = item.tab_content_text(0, cx).to_string();
        }
        WindowEntry {
            id: handle.window_id().as_u64(),
            title,
            width,
            height,
            scale: window.scale_factor(),
            focused,
            // The platform does not say whether a window is on screen; one with a size is.
            visible: width > 0.0 && height > 0.0,
        }
    })
    .ok()
}

/// `attach_windows`.
pub fn windows(_input: Value, cx: &mut App) -> Task<ToolOutcome> {
    let windows = cx
        .windows()
        .into_iter()
        .filter_map(|handle| window_entry(handle, cx))
        .collect();
    Task::ready(json_answer(&AttachWindowsOutput { windows }))
}

fn describe_panes(
    workspace: &Workspace,
    window: &Window,
    cx: &App,
) -> (Vec<PaneDescription>, Option<gpui::Entity<Editor>>) {
    let active_pane = workspace.active_pane();
    let mut editor = None;
    let panes = workspace
        .panes()
        .iter()
        .map(|pane| {
            let is_active = pane == active_pane;
            let pane_ref = pane.read(cx);
            if is_active {
                editor = pane_ref
                    .active_item()
                    .and_then(|item| item.act_as::<Editor>(cx));
            }
            let items = pane_ref
                .items()
                .map(|item| PaneItem {
                    text: item.tab_content_text(0, cx).to_string(),
                    path: item
                        .project_path(cx)
                        .map(|path| path.path.as_unix_str().to_string()),
                    kind: match item.buffer_kind(cx) {
                        ItemBufferKind::Singleton => "buffer",
                        ItemBufferKind::Multibuffer => "multibuffer",
                        ItemBufferKind::None => "other",
                    }
                    .to_string(),
                    major_mode: Some(item.major_mode(cx).as_str().to_string()),
                    minor_modes: item
                        .minor_modes(cx)
                        .iter()
                        .map(|mode| mode.as_str().to_string())
                        .collect(),
                })
                .collect();
            PaneDescription {
                items,
                active: is_active,
                focused: pane_ref.focus_handle(cx).contains_focused(window, cx),
            }
        })
        .collect();
    (panes, editor)
}

/// The rows of `editor` in its scroll viewport, numbered by buffer row from 1, its cursors and
/// the text of its first non-empty selection.
fn describe_editor(editor: &gpui::Entity<Editor>, cx: &mut App) -> EditorDescription {
    editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        let top = editor.scroll_position(cx).y.max(0.0) as u32;
        let rows = editor
            .visible_line_count()
            .map_or(UNDRAWN_ROWS, |count| count.ceil() as u32);
        let last = snapshot.max_point().row().0;
        let buffer = snapshot.buffer_snapshot();
        let visible_lines = (top..=last.min(top.saturating_add(rows.saturating_sub(1))))
            .map(|row| {
                let row = DisplayRow(row);
                let start = snapshot.display_point_to_point(DisplayPoint::new(row, 0), Bias::Left);
                let end = snapshot.display_point_to_point(
                    DisplayPoint::new(row, snapshot.line_len(row)),
                    Bias::Right,
                );
                let text: String = buffer.text_for_range(start..end).collect();
                format!("{}: {text}", start.row + 1)
            })
            .collect();
        let selections = editor.selections.all_adjusted(&snapshot);
        let cursors = selections
            .iter()
            .map(|selection| {
                let head = selection.head();
                CursorPosition {
                    row: head.row + 1,
                    column: head.column + 1,
                }
            })
            .collect();
        let selection = selections
            .iter()
            .find(|selection| selection.start != selection.end)
            .map(|selection| {
                buffer
                    .text_for_range(selection.start..selection.end)
                    .collect()
            });
        EditorDescription {
            visible_lines,
            cursors,
            selection,
        }
    })
}

fn describe_minibuffer(
    workspace: &Workspace,
    handle: AnyWindowHandle,
    cx: &App,
) -> MinibufferDescription {
    let session = workspace
        .modal_layer()
        .read(cx)
        .active_modal::<SessionView>();
    let echo = minibuffer_for_window(handle, cx).and_then(|minibuffer| {
        let minibuffer = minibuffer.read(cx);
        minibuffer
            .echo_visible()
            .then(|| minibuffer.echo_line().map(|line| line.text.to_string()))
            .flatten()
    });
    MinibufferDescription {
        prompt: session
            .as_ref()
            .map(|session| session.read(cx).prompt_text().to_string()),
        input: session.map(|session| session.read(cx).input(cx)),
        echo,
    }
}

fn describe_window(handle: AnyWindowHandle, cx: &mut App) -> Result<AttachDescribeOutput, String> {
    cx.update_window(handle, |_, window, cx| {
        let workspace = window_workspace(window, cx).ok_or("the window has no workspace")?;
        let (panes, editor, minibuffer, status_bar) = {
            let workspace = workspace.read(cx);
            let (panes, editor) = describe_panes(workspace, window, cx);
            let status_bar = workspace
                .status_bar()
                .read(cx)
                .agent_texts(cx)
                .into_iter()
                .map(|(slot, text)| StatusSlot { slot, text })
                .collect();
            (
                panes,
                editor,
                describe_minibuffer(workspace, handle, cx),
                status_bar,
            )
        };
        Ok(AttachDescribeOutput {
            panes,
            editor: editor.map(|editor| describe_editor(&editor, cx)),
            minibuffer,
            status_bar,
            native_dialog_open: false,
        })
    })
    .map_err(|_| WINDOW_NOT_FOUND.to_string())?
}

/// `attach_describe { window? }`. While a native dialog is open the window cannot be read, so
/// the answer is only that.
pub fn describe(input: Value, cx: &mut App) -> Task<ToolOutcome> {
    let input: AttachDescribeInput = match serde_json::from_value(input) {
        Ok(input) => input,
        Err(error) => return Task::ready(Err(format!("invalid arguments: {error}"))),
    };
    if cx.native_dialogs_open() > 0 {
        return Task::ready(json_answer(&AttachDescribeOutput {
            native_dialog_open: true,
            ..Default::default()
        }));
    }
    let outcome = resolve_window(input.window, cx)
        .and_then(|handle| describe_window(handle, cx))
        .and_then(|output| json_answer(&output));
    Task::ready(outcome)
}

/// Registers the window and description tools' handlers on `server`.
pub fn register(server: &mut AttachServer) {
    server.register_handler("attach_windows", windows);
    server.register_handler("attach_describe", describe);
}

#[cfg(test)]
#[path = "describe_tests.rs"]
mod tests;
