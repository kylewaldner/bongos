//! Side windows: a surface buffer shown in a dedicated center pane along the left, right or bottom
//! edge of the center group. Opens that pick a pane themselves (the project tree, pickers) skip
//! dedicated panes, so nothing but the surface lands in a side window.

use bongos_buffers_core::{
    live::{self, LiveBuffers},
    surface::{self, Side, SurfaceSize},
};
use bongos_buffers_model::BufferId;
use gpui::{App, Entity, Pixels, Window};
use workspace::{Pane, SplitDirection, Workspace};

/// Installs [`show`] as the core's side handler, so a surface shown while buffers are enabled
/// lands in a side window.
pub(crate) fn init(cx: &mut App) {
    surface::set_side_handler(show, cx);
}

/// Shows buffer `id` in the dedicated pane of its side window in `workspace`, selecting it when
/// the buffer already has one. Otherwise a new dedicated pane is added along the `side` edge of
/// the center group, taking `size` of the window as a flex share.
pub fn show(
    id: BufferId,
    side: Side,
    size: SurfaceSize,
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let known =
        LiveBuffers::global(cx).is_some_and(|registry| registry.read(cx).kind(id).is_some());
    let pane = match known.then(|| existing(id, workspace, window, cx)).flatten() {
        Some(pane) => pane,
        None if !known => {
            // The core echoes that there is no such buffer.
            let pane = workspace.read(cx).active_pane().clone();
            live::show(id, workspace, &pane, window, cx);
            return;
        }
        None => {
            let share = share(side, size, window.viewport_size());
            let pane = workspace.update(cx, |workspace, cx| {
                workspace.split_pane_at_edge(direction(side), share, window, cx)
            });
            pane.update(cx, |pane, cx| pane.set_dedicated(true, cx));
            pane
        }
    };
    live::show(id, workspace, &pane, window, cx);
}

/// The dedicated pane of `workspace` that shows buffer `id` in this window.
fn existing(
    id: BufferId,
    workspace: &Entity<Workspace>,
    window: &Window,
    cx: &App,
) -> Option<Entity<Pane>> {
    let window_id = window.window_handle().window_id();
    let registry = LiveBuffers::global(cx)?;
    let registry = registry.read(cx);
    let pane = registry
        .held_views(id)
        .iter()
        .filter(|view| view.window.window_id() == window_id)
        .find_map(|view| view.pane.as_ref()?.upgrade())?;
    let in_workspace = workspace.read(cx).panes().contains(&pane);
    (in_workspace && pane.read(cx).is_dedicated()).then_some(pane)
}

fn direction(side: Side) -> SplitDirection {
    match side {
        Side::Left => SplitDirection::Left,
        Side::Right => SplitDirection::Right,
        Side::Bottom => SplitDirection::Down,
    }
}

/// The share of the window along `side`'s axis that `size` asks for, from the window's size at
/// the time of showing. The pane group clamps it to a sensible range.
fn share(side: Side, size: SurfaceSize, window: gpui::Size<Pixels>) -> f32 {
    match size {
        SurfaceSize::Fraction(fraction) => fraction,
        SurfaceSize::Pixels(pixels) => {
            let total = match side {
                Side::Left | Side::Right => window.width,
                Side::Bottom => window.height,
            };
            let total = f32::from(total);
            if total > 0. { pixels / total } else { 0.25 }
        }
    }
}

#[cfg(test)]
#[path = "side_tests.rs"]
mod tests;
