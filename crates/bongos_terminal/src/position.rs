//! Where a new shell terminal is placed in the center: the `terminal.default_position` setting, or
//! the position asked for in the minibuffer when the open command had a prefix argument.

use bongos_emacs::prefix_arg;
use bongos_minibuffer::{Candidate, Outcome, Session, Source};
use gpui::{App, Entity, Window};
use settings::TerminalPosition;
use workspace::{Member, Pane, PaneAxis, SplitDirection, Workspace, ZoomIn};

use crate::MINIBUFFER_NAME;

/// The share of the height the new pane takes for `bottom`.
pub const BOTTOM_HEIGHT_SHARE: f32 = 0.30;
/// The share of the width the new pane takes for the two column positions.
pub const COLUMN_WIDTH_SHARE: f32 = 0.35;
/// The share of the width the new pane takes for the two full-height positions.
pub const FULL_WIDTH_SHARE: f32 = 0.50;

/// The six positions, in the order the setting lists them.
pub const POSITIONS: [TerminalPosition; 6] = [
    TerminalPosition::Bottom,
    TerminalPosition::RightSideColumn,
    TerminalPosition::LeftSideColumn,
    TerminalPosition::RightSideFull,
    TerminalPosition::LeftSideFull,
    TerminalPosition::FullScreen,
];

/// Whether an open command places its terminal by the setting or asks for a position first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// The `terminal.default_position` setting decides.
    Setting,
    /// The position is read in the minibuffer; the setting stays as it is.
    Ask,
}

impl Placement {
    /// [`Placement::Ask`] when the command was invoked with a prefix argument (which this takes),
    /// else [`Placement::Setting`].
    pub fn from_prefix(window: &mut Window, cx: &mut App) -> Self {
        if prefix_arg::take(window, cx).is_some() {
            Self::Ask
        } else {
            Self::Setting
        }
    }
}

/// The name of `position` as the setting spells it.
pub fn position_name(position: TerminalPosition) -> &'static str {
    match position {
        TerminalPosition::Bottom => "bottom",
        TerminalPosition::RightSideColumn => "right_side_column",
        TerminalPosition::LeftSideColumn => "left_side_column",
        TerminalPosition::RightSideFull => "right_side_full",
        TerminalPosition::LeftSideFull => "left_side_full",
        TerminalPosition::FullScreen => "full_screen",
    }
}

/// The six positions with `first` in front and the others in their usual order.
pub fn ordered_positions(first: TerminalPosition) -> Vec<TerminalPosition> {
    std::iter::once(first)
        .chain(POSITIONS.into_iter().filter(|position| *position != first))
        .collect()
}

/// Reads a position in the minibuffer (the setting's value first) and calls `then` with it. Cancelling
/// calls nothing.
pub fn ask_position(
    workspace: &mut Workspace,
    setting: TerminalPosition,
    window: &mut Window,
    cx: &mut gpui::Context<Workspace>,
    then: impl FnOnce(TerminalPosition, &mut Window, &mut App) + 'static,
) {
    let candidates = ordered_positions(setting)
        .into_iter()
        .map(|position| Candidate::new(position_name(position), position))
        .collect();
    let session = Session::completing_read(MINIBUFFER_NAME, "Open the terminal at: ")
        .source(Source::Fixed(candidates))
        .on_confirm(move |outcome, window, cx| {
            if let Outcome::Candidate(value) = outcome
                && let Some(position) = value.downcast_ref::<TerminalPosition>()
            {
                then(*position, window, cx);
            }
        });
    bongos_minibuffer::open(workspace, session, window, cx);
}

/// Makes the pane a new terminal goes in: a split of the center by `position`, or, for
/// `full_screen`, the active pane itself. The new pane is empty and not yet focused.
pub fn new_pane(
    workspace: &mut Workspace,
    position: TerminalPosition,
    window: &mut Window,
    cx: &mut gpui::Context<Workspace>,
) -> Entity<Pane> {
    if workspace.zoomed_item().is_some() && position != TerminalPosition::FullScreen {
        workspace.unzoom(window, cx);
    }
    let active = workspace.active_pane().clone();
    match position {
        TerminalPosition::Bottom => split_with_share(
            workspace,
            active,
            SplitDirection::Down,
            BOTTOM_HEIGHT_SHARE,
            window,
            cx,
        ),
        TerminalPosition::RightSideColumn => column(workspace, SplitDirection::Right, window, cx),
        TerminalPosition::LeftSideColumn => column(workspace, SplitDirection::Left, window, cx),
        TerminalPosition::RightSideFull => {
            workspace.split_pane_at_edge(SplitDirection::Right, FULL_WIDTH_SHARE, window, cx)
        }
        TerminalPosition::LeftSideFull => {
            workspace.split_pane_at_edge(SplitDirection::Left, FULL_WIDTH_SHARE, window, cx)
        }
        TerminalPosition::FullScreen => active,
    }
}

/// A column on one side: the new pane joins the outermost horizontal axis of the center when the
/// root of the center is one, else it splits the active pane sideways.
fn column(
    workspace: &mut Workspace,
    direction: SplitDirection,
    window: &mut Window,
    cx: &mut gpui::Context<Workspace>,
) -> Entity<Pane> {
    let root_is_horizontal = matches!(
        &workspace.center_group().root,
        Member::Axis(axis) if axis.axis == direction.axis()
    );
    if root_is_horizontal {
        return workspace.split_pane_at_edge(direction, COLUMN_WIDTH_SHARE, window, cx);
    }
    let active = workspace.active_pane().clone();
    split_with_share(workspace, active, direction, COLUMN_WIDTH_SHARE, window, cx)
}

fn split_with_share(
    workspace: &mut Workspace,
    pane: Entity<Pane>,
    direction: SplitDirection,
    share: f32,
    window: &mut Window,
    cx: &mut gpui::Context<Workspace>,
) -> Entity<Pane> {
    let new_pane = workspace.split_pane(pane, direction, window, cx);
    if let Some((axis, index)) = containing_axis(&workspace.center_group().root, &new_pane) {
        set_share(axis, index, share);
    }
    new_pane
}

/// The axis that holds `pane` directly, and the pane's index in it.
fn containing_axis<'a>(member: &'a Member, pane: &Entity<Pane>) -> Option<(&'a PaneAxis, usize)> {
    let Member::Axis(axis) = member else {
        return None;
    };
    for (index, child) in axis.members.iter().enumerate() {
        match child {
            Member::Pane(candidate) if candidate == pane => return Some((axis, index)),
            Member::Pane(_) => {}
            Member::Axis(_) => {
                if let Some(found) = containing_axis(child, pane) {
                    return Some(found);
                }
            }
        }
    }
    None
}

/// Gives member `index` `share` of the axis and splits the rest evenly.
fn set_share(axis: &PaneAxis, index: usize, share: f32) {
    let count = axis.members.len();
    if count < 2 {
        return;
    }
    let others = (1. - share) * count as f32 / (count - 1) as f32;
    let mut flexes = axis.flexes.lock();
    *flexes = vec![others; count];
    flexes[index] = share * count as f32;
}

/// Zooms `pane` when `position` is `full_screen`.
pub fn zoom_if_full_screen(
    position: TerminalPosition,
    pane: &Entity<Pane>,
    window: &mut Window,
    cx: &mut App,
) {
    if position == TerminalPosition::FullScreen {
        pane.update(cx, |pane, cx| pane.zoom_in(&ZoomIn, window, cx));
    }
}

#[cfg(test)]
#[path = "position_tests.rs"]
mod tests;
