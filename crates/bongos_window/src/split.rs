//! Splitting the focused window (pane) and deleting it. Neither closes a tab or a buffer: a split
//! shows a clone of a recent item in the new window, and a deleted window hands its tabs to its
//! neighbor.
//!
//! While `buffers.enabled` is on, a split and a move of a listed buffer follow the buffer's show
//! rule instead: a buffer shown twice gets a new view in the new window, and a buffer shown once
//! moves its one view there. A window a move leaves without tabs shows the most recent other
//! buffer, else the registry's empty window fallback.

use bongos_buffers_core::live;
use bongos_buffers_model::BufferId;
use bongos_emacs::prefix_arg;
use gpui::{App, Context, Entity, Focusable as _, Task, Window};
use util::ResultExt as _;
use workspace::{Pane, SplitDirection, Workspace, item::ItemHandle};

use crate::actions::{DeleteWindow, MoveBufferToPane, SplitWindowBelow, SplitWindowRight};
use crate::layout;
use crate::picker::pick_pane;
use crate::targets::{clone_for_split, is_side_window, is_surface, recent_other_item, targets};

const SOLE_PANE: &str = "Sole pane";

/// Splits the focused center window, putting the new one below it.
pub(crate) fn split_window_below(
    workspace: &mut Workspace,
    _: &SplitWindowBelow,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    split_focused(workspace, SplitDirection::Down, window, cx);
}

/// Splits the focused center window, putting the new one to its right.
pub(crate) fn split_window_right(
    workspace: &mut Workspace,
    _: &SplitWindowRight,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    split_focused(workspace, SplitDirection::Right, window, cx);
}

/// Takes the prefix argument (with one, focus stays in the focused window), un-zooms, and splits
/// the focused center window.
fn split_focused(
    workspace: &mut Workspace,
    direction: SplitDirection,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let keep_focus = prefix_arg::take(window, cx).is_some();
    if workspace.zoomed_item().is_some() {
        workspace.unzoom(window, cx);
    }
    let pane = workspace.active_pane().clone();
    split_pane_by_show_rule(workspace, pane, direction, keep_focus, window, cx).detach();
}

/// Splits the center pane `pane` in `direction`. The new pane shows a clone of
/// [`recent_other_item`]; the clone resolves before the pane is added, so no empty pane shows
/// meanwhile. When there is no item to clone the new pane is empty; when the clone yields
/// nothing, or `pane` left the center before it resolved, no pane is added. The new pane is
/// focused unless `keep_focus`, which leaves focus in `pane`. Resolves to the new pane.
///
/// This is the plain split, whatever `buffers.enabled` says; the window commands use
/// [`split_pane_by_show_rule`].
pub fn split_pane(
    workspace: &mut Workspace,
    pane: Entity<Pane>,
    direction: SplitDirection,
    keep_focus: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Option<Entity<Pane>>> {
    split_pane_with(workspace, pane, direction, keep_focus, false, window, cx)
}

/// [`split_pane`] for the window commands: while `buffers.enabled` is on and the item to show
/// belongs to a listed buffer, the new pane shows the buffer by its show rule instead (see
/// [`split_showing_buffer`]).
pub(crate) fn split_pane_by_show_rule(
    workspace: &mut Workspace,
    pane: Entity<Pane>,
    direction: SplitDirection,
    keep_focus: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Option<Entity<Pane>>> {
    split_pane_with(workspace, pane, direction, keep_focus, true, window, cx)
}

fn split_pane_with(
    workspace: &mut Workspace,
    pane: Entity<Pane>,
    direction: SplitDirection,
    keep_focus: bool,
    by_show_rule: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Option<Entity<Pane>>> {
    if by_show_rule
        && live::enabled(cx)
        && let Some(item) = recent_other_buffer_item(workspace, &pane, cx)
        && let Some(id) = live::id_for_item(item.as_ref(), cx)
    {
        return split_showing_buffer(pane, direction, keep_focus, id, item.item_id(), window, cx);
    }
    let Some(item) = recent_other_item(workspace, &pane, cx) else {
        let new_pane = workspace.split_pane(pane.clone(), direction, window, cx);
        if keep_focus {
            window.focus(&pane.focus_handle(cx), cx);
        }
        return Task::ready(Some(new_pane));
    };
    let clone = clone_for_split(workspace, item.as_ref(), window, cx);
    let source = pane.downgrade();
    cx.spawn_in(window, async move |workspace, cx| {
        let clone = clone.await?;
        workspace
            .update_in(cx, |workspace, window, cx| {
                let pane = source.upgrade()?;
                if !workspace.center_panes().contains(&pane) {
                    return None;
                }
                let nav_history = pane.read(cx).fork_nav_history();
                let new_pane = workspace.split_pane(pane.clone(), direction, window, cx);
                new_pane.update(cx, |new_pane, cx| {
                    new_pane.set_nav_history(nav_history, cx);
                    new_pane.add_item(clone, !keep_focus, !keep_focus, None, window, cx);
                });
                if keep_focus {
                    window.focus(&pane.focus_handle(cx), cx);
                }
                Some(new_pane)
            })
            .ok()
            .flatten()
    })
}

/// Like [`recent_other_item`], also counting items of listed buffers that cannot be cloned, since
/// their buffer's show rule says how a second window shows them.
fn recent_other_buffer_item(
    workspace: &Workspace,
    pane: &Entity<Pane>,
    cx: &App,
) -> Option<Box<dyn ItemHandle>> {
    let usable =
        |item: &dyn ItemHandle| item.can_split(cx) || live::id_for_item(item, cx).is_some();
    let current = pane.read(cx).active_item();
    let current_id = current.as_ref().map(|item| item.item_id());
    let recent = workspace.recently_activated_items(cx);
    let mut best: Option<(usize, Box<dyn ItemHandle>)> = None;
    for center in workspace.center_panes() {
        for item in center.read(cx).items() {
            if Some(item.item_id()) == current_id || !usable(item.as_ref()) {
                continue;
            }
            let stamp = recent.get(&item.item_id()).copied().unwrap_or(0);
            if best.as_ref().is_none_or(|(top, _)| stamp > *top) {
                best = Some((stamp, item.boxed_clone()));
            }
        }
    }
    best.map(|(_, item)| item)
        .or_else(|| current.filter(|item| usable(item.as_ref())))
}

/// Splits `pane` and shows buffer `id` in the new pane by its show rule: a buffer shown twice
/// gets a new view, with its own point; a buffer shown once moves its one view `item_id` there,
/// and the pane it left, when that left it without tabs, shows the most recent other buffer
/// (see [`show_other_buffer_if_empty`]). Runs once the workspace is no longer being updated,
/// since the registry updates it. Focus goes to the new pane unless `keep_focus`.
fn split_showing_buffer(
    pane: Entity<Pane>,
    direction: SplitDirection,
    keep_focus: bool,
    id: BufferId,
    item_id: gpui::EntityId,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Option<Entity<Pane>>> {
    let source = pane.downgrade();
    cx.spawn_in(window, async move |workspace, cx| {
        cx.update(|window, cx| {
            let workspace = workspace.upgrade()?;
            let pane = source.upgrade()?;
            let (new_pane, left) = workspace.update(cx, |workspace, cx| {
                if !workspace.center_panes().contains(&pane) {
                    return None;
                }
                let left = workspace.pane_for_item_id(item_id);
                let nav_history = pane.read(cx).fork_nav_history();
                let new_pane = workspace.split_pane(pane.clone(), direction, window, cx);
                new_pane.update(cx, |new_pane, cx| new_pane.set_nav_history(nav_history, cx));
                Some((new_pane, left))
            })?;
            live::show(id, &workspace, &new_pane, window, cx);
            if let Some(left) = left {
                show_other_buffer_if_empty(&workspace, &left, Some(id), window, cx);
            }
            let focused = if keep_focus { &pane } else { &new_pane };
            focus_active(focused, window, cx);
            Some(new_pane)
        })
        .ok()
        .flatten()
    })
}

/// Focuses `pane`'s current tab, or the pane when it has none.
fn focus_active(pane: &Entity<Pane>, window: &mut Window, cx: &mut App) {
    let handle = match pane.read(cx).active_item() {
        Some(item) => item.item_focus_handle(cx),
        None => pane.focus_handle(cx),
    };
    window.focus(&handle, cx);
}

/// When `pane` has no tab, shows in it the most recent buffer, other than `except`, that no pane
/// of this OS window shows. With none, the pane stays empty for the registry's empty window
/// fallback, which a pane emptied of a listed buffer's view gets.
fn show_other_buffer_if_empty(
    workspace: &Entity<Workspace>,
    pane: &Entity<Pane>,
    except: Option<BufferId>,
    window: &mut Window,
    cx: &mut App,
) {
    if pane.read(cx).items_len() > 0 {
        return;
    }
    let this_window = window.window_handle();
    let other = live::list(cx)
        .into_iter()
        .find(|row| Some(row.id) != except && !row.shown_in.contains(&this_window));
    if let Some(row) = other {
        live::show(row.id, workspace, pane, window, cx);
    }
}

/// Picks another window and moves the focused window's current tab into it. While
/// `buffers.enabled` is on and the tab is a view of a listed buffer, the view itself moves, with
/// its point, and a source window left without tabs shows the most recent other buffer (see
/// [`show_other_buffer_if_empty`]); otherwise it is the plain tab move of
/// [`layout::move_buffer_to_pane`].
pub(crate) fn move_buffer_to_pane(
    workspace: &mut Workspace,
    action: &MoveBufferToPane,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let source = workspace.active_pane().clone();
    let current = source.read(cx).active_item();
    let listed = current.filter(|_| live::enabled(cx)).and_then(|item| {
        let id = live::id_for_item(item.as_ref(), cx)?;
        Some((item.boxed_clone(), item.item_id(), id))
    });
    let Some((item, item_id, id)) = listed.filter(|_| workspace.center_panes().contains(&source))
    else {
        layout::move_buffer_to_pane(workspace, action, window, cx);
        return;
    };
    let handle = cx.entity().downgrade();
    pick_pane(workspace, window, cx, move |destination, window, cx| {
        // The pick may arrive while the workspace is being updated.
        window.defer(cx, move |window, cx| {
            let Some(workspace) = handle.upgrade() else {
                return;
            };
            let moved = workspace.update(cx, |workspace, cx| {
                source != destination
                    && workspace.center_panes().contains(&source)
                    && targets(workspace, window, cx).contains(&destination)
                    && workspace.move_item_keeping_pane(
                        &source,
                        &destination,
                        item_id,
                        true,
                        window,
                        cx,
                    )
            });
            if !moved {
                return;
            }
            show_other_buffer_if_empty(&workspace, &source, Some(id), window, cx);
            // A destination that already shows the file keeps its tab: activate that one.
            if destination.read(cx).index_for_item(item.as_ref()).is_none() {
                layout::focus_same_entry(&destination, item.as_ref(), window, cx);
            } else {
                focus_active(&destination, window, cx);
            }
        });
    });
}

/// Un-zooms, then closes the focused window: it hands its tabs to its neighbor, which gets
/// focus, and its dedication ends with it. A side window hides its surface buffers instead of
/// handing them over: they stay listed, and no window shows them. No buffer is killed: the tabs
/// move, and while `buffers.enabled` is on a neighbor left without tabs shows the most recent
/// buffer. The only center window stays, and the echo area says so.
pub(crate) fn delete_window(
    workspace: &mut Workspace,
    _: &DeleteWindow,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if workspace.zoomed_item().is_some() {
        workspace.unzoom(window, cx);
    }
    let current = workspace.active_pane().clone();
    let Some(sibling) = workspace
        .center_sibling(&current)
        .filter(|sibling| *sibling != current)
    else {
        bongos_minibuffer::message(window, cx, SOLE_PANE);
        return;
    };
    let to_hide: Vec<Box<dyn ItemHandle>> = if is_side_window(&current, cx) {
        current
            .read(cx)
            .items()
            .filter(|item| is_surface(item.as_ref(), cx))
            .map(|item| item.boxed_clone())
            .collect()
    } else {
        Vec::new()
    };
    let closed = workspace
        .close_pane_keeping_tabs(&current, &sibling, window, cx)
        .log_err();
    if closed.is_some() {
        current.update(cx, |pane, cx| pane.set_dedicated(false, cx));
        window.focus(&sibling.focus_handle(cx), cx);
        let fill = live::enabled(cx);
        if !to_hide.is_empty() || (fill && sibling.read(cx).items_len() == 0) {
            let workspace = cx.entity();
            // The registry updates the workspace, so this waits for its update to end.
            window.defer(cx, move |window, cx| {
                for item in &to_hide {
                    live::hide(item.as_ref(), window, cx);
                }
                if fill {
                    show_other_buffer_if_empty(&workspace, &sibling, None, window, cx);
                }
            });
        }
    }
}
