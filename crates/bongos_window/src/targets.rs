//! The windows (panes) a window command can act on, in reading order, and the item a new window
//! shows.

use bongos_buffers_core::{
    live::{self, LiveBuffers},
    surface::SURFACE_KIND,
};
use gpui::{App, Entity, Task, Window};
use workspace::{Pane, Workspace, item::ItemHandle};

/// The home-row letters that label targets, then the top row.
const LETTERS: [char; 19] = [
    'a', 's', 'd', 'f', 'g', 'h', 'j', 'k', 'l', 'q', 'w', 'e', 'r', 't', 'y', 'u', 'i', 'o', 'p',
];

/// The first `n` labels: the home row, then the top row. Beyond 19 targets the rest get none.
pub fn letters(n: usize) -> Vec<char> {
    LETTERS.iter().copied().take(n).collect()
}

/// Whether `pane` is a side window: a dedicated center pane whose current tab is a surface
/// buffer, such as the project tree or the git panel shown along an edge of the center.
pub fn is_side_window(pane: &Entity<Pane>, cx: &App) -> bool {
    let pane = pane.read(cx);
    pane.is_dedicated()
        && pane
            .active_item()
            .is_some_and(|item| is_surface(item.as_ref(), cx))
}

/// Whether `item` is a view of a surface buffer.
pub(crate) fn is_surface(item: &dyn ItemHandle, cx: &App) -> bool {
    let Some(id) = live::id_for_item(item, cx) else {
        return false;
    };
    LiveBuffers::global(cx)
        .and_then(|registry| registry.read(cx).kind(id))
        .is_some_and(|kind| kind.kind_name() == SURFACE_KIND)
}

/// Every pane a window command can target, in reading order: the center panes, left before
/// right and top before bottom, panes along the edges included. Side windows (see
/// [`is_side_window`]) are skipped, as they show no editor or terminal. A zoomed pane does not
/// hide the others.
pub fn targets(workspace: &Workspace, _window: &Window, cx: &App) -> Vec<Entity<Pane>> {
    workspace
        .center_panes()
        .into_iter()
        .filter(|pane| !is_side_window(pane, cx))
        .collect()
}

/// The item a new window should show: the most recently activated item of any center pane other
/// than `pane`'s active item that can be split, else `pane`'s active item if it can be split,
/// else none. The caller clones the returned item with [`clone_for_split`].
pub fn recent_other_item(
    workspace: &Workspace,
    pane: &Entity<Pane>,
    cx: &App,
) -> Option<Box<dyn ItemHandle>> {
    let current = pane.read(cx).active_item();
    let current_id = current.as_ref().map(|item| item.item_id());
    let recent = workspace.recently_activated_items(cx);
    let mut best: Option<(usize, Box<dyn ItemHandle>)> = None;
    for center in workspace.center_panes() {
        for item in center.read(cx).items() {
            if Some(item.item_id()) == current_id || !item.can_split(cx) {
                continue;
            }
            let stamp = recent.get(&item.item_id()).copied().unwrap_or(0);
            if best.as_ref().is_none_or(|(top, _)| stamp > *top) {
                best = Some((stamp, item.boxed_clone()));
            }
        }
    }
    best.map(|(_, item)| item)
        .or_else(|| current.filter(|item| item.can_split(cx)))
}

/// Clones `item` for display in a new window.
pub fn clone_for_split(
    workspace: &Workspace,
    item: &dyn ItemHandle,
    window: &mut Window,
    cx: &mut App,
) -> Task<Option<Box<dyn ItemHandle>>> {
    item.clone_on_split(workspace.database_id(), window, cx)
}
