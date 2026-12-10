//! Window commands of the session: open another window on the same project, close this one, close
//! every other one, move to another window, and list the windows.
//!
//! [`New`] opens an OS window with one workspace over the active project of the window it was
//! invoked in (the project the session shares between windows on the same folders), its docks
//! open and showing the same panels, and a copy of the active item in its center pane, the same
//! buffer with its own cursor. Without an active item the new window shows an empty pane on the
//! same project. The new window is the most recent one. When it cannot be opened, the error is
//! echoed and nothing else changes.
//!
//! [`Close`] closes the window the way the close-window action does; with the server on a closed
//! window asks nothing about unsaved buffers, which stay in the session (and in the recovery
//! store), and closing the last window does not quit. [`CloseOthers`] closes every other window
//! open when it was invoked; a window that opens meanwhile stays.
//!
//! [`Other`] focuses the next window in recency order, the session's order of the windows (the
//! one focused last first). Focusing a window makes it the most recent, so repeating the command
//! goes back and forth between the two most recent windows: with windows A, B and C focused in
//! that order (C is the most recent), `Other` goes to B, then to C again. A prefix argument of N
//! goes to the Nth window of the recency order, counting the current window as the first, so
//! `C-u 2` is what `Other` does and `C-u 3` goes to the third most recent window. A prefix that
//! names no window echoes that and changes nothing, and with one window the command does nothing.
//!
//! [`List`] lists the windows in recency order in the minibuffer, one row per window labeled
//! "<active item> — <focused task>". The task is the one the work view has focused, which is shared
//! by every window, so every row shows the same task; a row says "no task" when none is focused.
//! The window under the cursor is previewed in the panel under the list (its active item and the
//! focused task) without raising it, so the keys keep going to the list and the recency order does
//! not change while browsing. RET focuses the chosen window, and `M-o` offers to close it.
//! Cancelling changes nothing.
//!
//! The commands act only while the server is on (`server.enabled`); while it is off they say so
//! and do nothing, and the command palette does not show them.

use std::sync::Arc;

use anyhow::Result;
use bongos_emacs::prefix_arg::{self, Meaning};
use bongos_minibuffer::{Candidate, Outcome, Source as RowSource, Value};
use bongos_work::{Focus, WorkStore, breadcrumb};
use command_palette_hooks::CommandPaletteFilter;
use gpui::{
    Action as _, AnyWindowHandle, App, Context, Entity, SharedString, Task, Window, WindowHandle,
    actions,
};
use project::Project;
use settings::{Settings as _, SettingsStore};
use workspace::{
    AppState, CloseWindow, DockStructure, MinibufferMessageKind, MultiWorkspace, OpenResult,
    Workspace, item::ItemHandle,
};

use crate::ServerSettings;
use crate::session::Session;
use crate::wait::{echo, echo_in};

actions!(
    window,
    [
        /// Opens a new window on the same project, showing the same docks and a copy of the
        /// active item, and makes it the most recent window.
        New,
        /// Closes this window without asking about unsaved buffers, which the session keeps.
        /// Closing the last window keeps bongos running.
        Close,
        /// Closes every other window, without asking about unsaved buffers, which the session
        /// keeps.
        CloseOthers,
        /// Focuses the next window in recency order. A prefix argument N focuses the Nth window
        /// of that order, the current window being the first.
        Other,
        /// Lists the windows in recency order in the minibuffer: RET focuses the chosen one and
        /// M-o offers to close it.
        List,
    ]
);

/// The minibuffer host of the window list.
pub(crate) const HOST: &str = "window_list";

/// What a window command says while the server is off.
pub const SERVER_OFF: &str = "Window commands need the server on (server.enabled)";

/// What [`Other`] says when its prefix argument names no window.
pub const NO_SUCH_WINDOW: &str = "No such window";

/// The task a row shows when the work view has none focused.
pub const NO_TASK: &str = "no task";

/// The key of the M-o entry that closes the chosen window.
pub const CLOSE_KEY: char = 'c';

pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &New, window, cx| {
            new(workspace, window, cx);
        });
        workspace.register_action(|_, _: &Close, window, cx| close(window, cx));
        workspace.register_action(|_, _: &CloseOthers, window, cx| close_others(window, cx));
        workspace.register_action(|_, _: &Other, window, cx| other(window, cx));
        workspace.register_action(|workspace, _: &List, window, cx| list(workspace, window, cx));
    })
    .detach();
    prefix_arg::declare(cx, Other::name_for_type(), Meaning::Reads);
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

/// Shows the window commands in the command palette only while the server is on.
fn sync_palette(cx: &mut App) {
    let enabled = ServerSettings::get_global(cx).enabled;
    let types = [
        std::any::TypeId::of::<New>(),
        std::any::TypeId::of::<Close>(),
        std::any::TypeId::of::<CloseOthers>(),
        std::any::TypeId::of::<Other>(),
        std::any::TypeId::of::<List>(),
    ];
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

/// Whether the session is on, so the window commands act.
fn session_on(cx: &App) -> bool {
    Session::global(cx).is_some_and(|session| session.read(cx).is_enabled())
}

fn new(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if !session_on(cx) {
        echo(window, cx, SERVER_OFF, MinibufferMessageKind::Message);
        return;
    }
    let source = window.window_handle();
    let open = open_from(workspace, window, cx);
    cx.spawn(async move |_, cx| {
        if let Err(error) = open.await {
            log::error!("opening a new window failed: {error:#}");
            echo_in(
                source,
                format!("Could not open a new window: {error:#}"),
                MinibufferMessageKind::Error,
                cx,
            );
        }
    })
    .detach();
}

/// Opens a new window from `source`, the way [`New`] does from that window: on its active
/// project, with its docks and a copy of its active item.
pub fn open_new_window(
    source: WindowHandle<MultiWorkspace>,
    cx: &mut App,
) -> Task<Result<OpenResult>> {
    let captured = source.update(cx, |multi_workspace, window, cx| {
        Source::of(multi_workspace.workspace().read(cx), window, cx)
    });
    match captured {
        Ok(captured) => open(captured, cx),
        Err(error) => Task::ready(Err(error)),
    }
}

/// What a new window takes from the window it was opened from.
struct Source {
    project: Entity<Project>,
    app_state: Arc<AppState>,
    docks: DockStructure,
    item: Option<Box<dyn ItemHandle>>,
}

impl Source {
    fn of(workspace: &Workspace, window: &Window, cx: &App) -> Self {
        Source {
            project: workspace.project().clone(),
            app_state: workspace.app_state().clone(),
            docks: workspace.capture_dock_state(window, cx),
            item: workspace.active_item(cx).filter(|item| item.can_split(cx)),
        }
    }
}

fn open_from(workspace: &Workspace, window: &Window, cx: &mut App) -> Task<Result<OpenResult>> {
    open(Source::of(workspace, window, cx), cx)
}

fn open(source: Source, cx: &mut App) -> Task<Result<OpenResult>> {
    let Source {
        project,
        app_state,
        docks,
        item,
    } = source;
    let open = Workspace::new_window_on_project(
        project,
        app_state,
        move |workspace, window, cx| workspace.set_dock_structure(docks, window, cx),
        cx,
    );
    cx.spawn(async move |cx| {
        let result = open.await?;
        // The window is open either way; without the copy it shows an empty pane.
        if let Some(item) = item
            && let Err(error) = show_copy(item, &result, cx).await
        {
            log::error!("showing the active item in the new window failed: {error:#}");
        }
        cx.update(|cx| {
            if let Some(session) = Session::global(cx) {
                session.update(cx, |session, cx| session.bring_to_front(result.window, cx));
            }
        });
        Ok(result)
    })
}

/// Shows a copy of `item` (the same buffer, its own cursor) in the new window's center pane.
async fn show_copy(
    item: Box<dyn ItemHandle>,
    opened: &OpenResult,
    cx: &mut gpui::AsyncApp,
) -> Result<()> {
    let workspace = opened.workspace.clone();
    let copy = opened
        .window
        .update(cx, |_, window, cx| {
            let workspace_id = workspace.read(cx).database_id();
            item.clone_on_split(workspace_id, window, cx)
        })?
        .await;
    if let Some(copy) = copy {
        opened.window.update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.add_item_to_active_pane(copy, None, true, window, cx);
            });
        })?;
    }
    Ok(())
}

fn close(window: &mut Window, cx: &mut App) {
    if !session_on(cx) {
        echo(window, cx, SERVER_OFF, MinibufferMessageKind::Message);
        return;
    }
    let Some(handle) = window.window_handle().downcast::<MultiWorkspace>() else {
        return;
    };
    // Deferred: the window is being updated by this action's dispatch.
    cx.defer(move |cx| close_window(handle, cx));
}

fn close_others(window: &mut Window, cx: &mut App) {
    if !session_on(cx) {
        echo(window, cx, SERVER_OFF, MinibufferMessageKind::Message);
        return;
    }
    let this = window.window_handle();
    // The windows open now; one that opens while they close stays.
    let others = cx
        .windows()
        .into_iter()
        .filter(|window| window.window_id() != this.window_id())
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .collect::<Vec<_>>();
    cx.defer(move |cx| {
        for window in others {
            close_window(window, cx);
        }
    });
}

/// Makes `window` the most recent window and raises it.
fn focus_window(window: AnyWindowHandle, cx: &mut App) {
    if let Some(handle) = window.downcast::<MultiWorkspace>()
        && let Some(session) = Session::global(cx)
    {
        session.update(cx, |session, cx| session.bring_to_front(handle, cx));
    }
    if let Err(error) = window.update(cx, |_, window, _| window.activate_window()) {
        log::warn!("focusing a window that is already gone: {error:#}");
    }
}

fn other(window: &mut Window, cx: &mut App) {
    let prefix = prefix_arg::take(window, cx);
    if !session_on(cx) {
        echo(window, cx, SERVER_OFF, MinibufferMessageKind::Message);
        return;
    }
    let this = window.window_handle();
    let order = recency_from(this, cx);
    // Without a prefix the next window, the second of the order, as `C-u 2`.
    let position = prefix.map_or(2, |prefix| prefix.value());
    if order.len() < 2 {
        return;
    }
    let target = usize::try_from(position)
        .ok()
        .and_then(|position| position.checked_sub(1))
        .and_then(|index| order.get(index));
    match target {
        Some(target) if *target == this => {}
        // Deferred: the window is being updated by this action's dispatch.
        Some(target) => {
            let target = *target;
            cx.defer(move |cx| focus_window(target, cx));
        }
        None => echo(window, cx, NO_SUCH_WINDOW, MinibufferMessageKind::Message),
    }
}

/// The open windows in recency order with `current` first, as it is the window being used.
fn recency_from(current: AnyWindowHandle, cx: &App) -> Vec<AnyWindowHandle> {
    let Some(session) = Session::global(cx) else {
        return vec![current];
    };
    let mut order = vec![current];
    order.extend(
        session
            .read(cx)
            .windows_by_recency(cx)
            .into_iter()
            .map(AnyWindowHandle::from)
            .filter(|window| window.window_id() != current.window_id()),
    );
    order
}

/// The name of the task the work view has focused, if any.
fn focused_task(cx: &App) -> Option<String> {
    let focus = Focus::global(cx)?;
    let id = focus.read(cx).task_id()?.to_string();
    let tree = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot());
    Some(tree.and_then(|tree| breadcrumb(&tree, &id)).unwrap_or(id))
}

/// The title of the active item of `workspace`, or "empty" when it has none.
fn item_title(workspace: &Workspace, cx: &App) -> SharedString {
    workspace
        .active_item(cx)
        .map_or(SharedString::new_static("empty"), |item| {
            item.tab_content_text(0, cx)
        })
}

/// One row per window in recency order, `current` (whose workspace is `current_workspace`, as
/// the window is being updated and cannot be read) first: "<active item> — <focused task>". The
/// value of a row is the window's handle.
pub(crate) fn rows(
    current: AnyWindowHandle,
    current_workspace: &Workspace,
    cx: &App,
) -> Vec<Candidate> {
    let task = focused_task(cx).unwrap_or_else(|| NO_TASK.to_string());
    recency_from(current, cx)
        .into_iter()
        .map(|window| {
            let item = if window.window_id() == current.window_id() {
                item_title(current_workspace, cx)
            } else {
                window
                    .downcast::<MultiWorkspace>()
                    .and_then(|handle| {
                        handle
                            .read_with(cx, |multi_workspace, cx| {
                                item_title(multi_workspace.workspace().read(cx), cx)
                            })
                            .ok()
                    })
                    .unwrap_or_else(|| SharedString::new_static("empty"))
            };
            Candidate::new(format!("{item} — {task}"), window)
        })
        .collect()
}

/// The text of the panel under the list for each window: its active item and the focused task.
/// Taken when the list opens, as the window the list is in is being updated and cannot be read
/// later.
fn previews(
    current: AnyWindowHandle,
    current_workspace: &Workspace,
    cx: &App,
) -> Vec<(AnyWindowHandle, SharedString)> {
    let task = focused_task(cx).unwrap_or_else(|| NO_TASK.to_string());
    recency_from(current, cx)
        .into_iter()
        .map(|window| {
            let item = if window.window_id() == current.window_id() {
                item_title(current_workspace, cx)
            } else {
                window
                    .downcast::<MultiWorkspace>()
                    .and_then(|handle| {
                        handle
                            .read_with(cx, |multi_workspace, cx| {
                                item_title(multi_workspace.workspace().read(cx), cx)
                            })
                            .ok()
                    })
                    .unwrap_or_else(|| SharedString::new_static("empty"))
            };
            (window, format!("Item: {item}\nTask: {task}").into())
        })
        .collect()
}

fn window_of(value: &Value) -> Option<AnyWindowHandle> {
    value.downcast_ref::<AnyWindowHandle>().copied()
}

fn list(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if !session_on(cx) {
        echo(window, cx, SERVER_OFF, MinibufferMessageKind::Message);
        return;
    }
    let origin = window.window_handle();
    let rows = rows(origin, workspace, cx);
    let previews = previews(origin, workspace, cx);
    // The second row is the window `Other` would go to.
    let selected = usize::from(rows.len() > 1);
    let prompt = bongos_minibuffer::Session::completing_read(HOST, "Window: ")
        .source(RowSource::Fixed(rows))
        .initial_selection(selected)
        .no_history()
        .detail(move |value, _| {
            let target = window_of(value)?;
            previews
                .iter()
                .find(|(window, _)| window.window_id() == target.window_id())
                .map(|(_, text)| text.clone())
        })
        .on_confirm(move |outcome, _, cx| {
            if let Outcome::Candidate(value) = outcome
                && let Some(target) = window_of(&value)
            {
                cx.defer(move |cx| focus_window(target, cx));
            }
        })
        .action("Close", CLOSE_KEY, move |value, _, cx| {
            let Some(target) = window_of(&value) else {
                return;
            };
            if let Some(target) = target.downcast::<MultiWorkspace>() {
                cx.defer(move |cx| close_window(target, cx));
            }
        });
    bongos_minibuffer::open(workspace, prompt, window, cx);
}

/// Closes `window` as the close-window action does.
fn close_window(window: WindowHandle<MultiWorkspace>, cx: &mut App) {
    let closed = window.update(cx, |multi_workspace, window, cx| {
        multi_workspace.close_window(&CloseWindow, window, cx)
    });
    if let Err(error) = closed {
        log::warn!("closing a window that is already gone: {error:#}");
    }
}
