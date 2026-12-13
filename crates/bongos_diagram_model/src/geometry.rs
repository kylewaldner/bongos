//! Geometry helpers for freeform diagrams.
//!
//! Pure functions over ids and rectangles: snapping to the grid and to nearby
//! boxes, aligning and distributing, resizing, finding a free slot beside a
//! box, and deciding group membership after a drop. Nothing here edits a
//! diagram; callers turn the results into edits.

use crate::format::Direction;
use crate::layout::{Point, Rect};

/// The default grid size, in model units.
pub const GRID_SIZE: f64 = 16.0;

/// How close, in screen pixels, a position must be to snap.
pub const SNAP_PIXELS: f64 = 6.0;

/// The smallest width a resized box may have.
pub const MIN_WIDTH: f64 = 48.0;

/// The smallest height a resized box may have.
pub const MIN_HEIGHT: f64 = 32.0;

/// An axis of the canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    /// Positions along x; a guide on this axis is a vertical line.
    X,
    /// Positions along y; a guide on this axis is a horizontal line.
    Y,
}

/// A guide line shown while a snap is active.
#[derive(Clone, Debug, PartialEq)]
pub struct Guide {
    /// `X` for a vertical line at `position`, `Y` for a horizontal one.
    pub axis: Axis,
    /// The coordinate of the line.
    pub position: f64,
    /// The id of the neighbor box whose edge or center the line follows.
    pub source: String,
}

/// A width and a height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Size {
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
}

/// The outcome of a snap: the position to use and the guides to draw.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapped {
    /// The snapped top-left position.
    pub position: Point,
    /// One guide per axis that snapped to a neighbor; grid snaps give none.
    pub guides: Vec<Guide>,
}

/// The snap threshold in model units for a zoom factor.
pub fn snap_threshold(zoom: f64) -> f64 {
    SNAP_PIXELS / if zoom > 0.0 { zoom } else { 1.0 }
}

/// The lines (left, center, right or top, center, bottom) of a rectangle on an axis.
fn lines(rect: &Rect, axis: Axis) -> [f64; 3] {
    match axis {
        Axis::X => [rect.x, rect.x + rect.width / 2.0, rect.right()],
        Axis::Y => [rect.y, rect.y + rect.height / 2.0, rect.bottom()],
    }
}

/// The shift that brings the nearest of `own` onto a neighbor line or grid line.
///
/// A neighbor line within the threshold beats the grid at equal distance.
/// Returns the shift and, for a neighbor snap, the guide.
fn snap_axis(
    own: &[f64],
    axis: Axis,
    neighbors: &[(String, Rect)],
    grid: f64,
    threshold: f64,
) -> Option<(f64, Option<Guide>)> {
    let mut best: Option<(f64, Option<Guide>)> = None;
    let mut best_distance = f64::INFINITY;
    for (id, rect) in neighbors {
        for line in lines(rect, axis) {
            for value in own {
                let shift = line - value;
                if shift.abs() <= threshold && shift.abs() < best_distance {
                    best_distance = shift.abs();
                    best = Some((
                        shift,
                        Some(Guide {
                            axis,
                            position: line,
                            source: id.clone(),
                        }),
                    ));
                }
            }
        }
    }
    if grid > 0.0 {
        for value in own {
            let shift = (value / grid).round() * grid - value;
            if shift.abs() <= threshold && shift.abs() < best_distance {
                best_distance = shift.abs();
                best = Some((shift, None));
            }
        }
    }
    best
}

/// Snap a box at `position` with `size`.
///
/// Per axis, the box's left, center and right (or top, center and bottom)
/// snap to the nearest of the grid lines and the edges and centers of
/// `neighbors`, within `6 / zoom` model units. With `enabled` false the input
/// comes back unchanged with no guides.
pub fn snap(
    position: Point,
    size: Size,
    neighbors: &[(String, Rect)],
    grid: f64,
    zoom: f64,
    enabled: bool,
) -> Snapped {
    if !enabled {
        return Snapped {
            position,
            guides: Vec::new(),
        };
    }
    let threshold = snap_threshold(zoom);
    let mut result = position;
    let mut guides = Vec::new();
    let own_x = [
        position.x,
        position.x + size.width / 2.0,
        position.x + size.width,
    ];
    if let Some((shift, guide)) = snap_axis(&own_x, Axis::X, neighbors, grid, threshold) {
        result.x += shift;
        guides.extend(guide);
    }
    let own_y = [
        position.y,
        position.y + size.height / 2.0,
        position.y + size.height,
    ];
    if let Some((shift, guide)) = snap_axis(&own_y, Axis::Y, neighbors, grid, threshold) {
        result.y += shift;
        guides.extend(guide);
    }
    Snapped {
        position: result,
        guides,
    }
}

/// How `align` lines boxes up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    /// Left edges on the leftmost left edge.
    Left,
    /// Right edges on the rightmost right edge.
    Right,
    /// Top edges on the topmost top edge.
    Top,
    /// Bottom edges on the bottommost bottom edge.
    Bottom,
    /// Horizontal centers on the center of the selection's bounds.
    CenterX,
    /// Vertical centers on the center of the selection's bounds.
    CenterY,
}

/// New positions that align `boxes`, in input order. Empty input gives empty output.
pub fn align(boxes: &[(String, Rect)], how: Align) -> Vec<(String, Point)> {
    if boxes.is_empty() {
        return Vec::new();
    }
    let min_x = boxes.iter().map(|(_, r)| r.x).fold(f64::INFINITY, f64::min);
    let max_x = boxes
        .iter()
        .map(|(_, r)| r.right())
        .fold(f64::NEG_INFINITY, f64::max);
    let min_y = boxes.iter().map(|(_, r)| r.y).fold(f64::INFINITY, f64::min);
    let max_y = boxes
        .iter()
        .map(|(_, r)| r.bottom())
        .fold(f64::NEG_INFINITY, f64::max);
    boxes
        .iter()
        .map(|(id, r)| {
            let mut p = Point::new(r.x, r.y);
            match how {
                Align::Left => p.x = min_x,
                Align::Right => p.x = max_x - r.width,
                Align::Top => p.y = min_y,
                Align::Bottom => p.y = max_y - r.height,
                Align::CenterX => p.x = (min_x + max_x) / 2.0 - r.width / 2.0,
                Align::CenterY => p.y = (min_y + max_y) / 2.0 - r.height / 2.0,
            }
            (id.clone(), p)
        })
        .collect()
}

/// New positions that give `boxes` equal gaps along `axis` (`X` spreads
/// horizontally, `Y` vertically), in order of position.
///
/// The first and last boxes stay where they are. With fewer than three boxes
/// there is nothing to distribute and the positions come back unchanged.
pub fn distribute(boxes: &[(String, Rect)], axis: Axis) -> Vec<(String, Point)> {
    let start = |r: &Rect| if axis == Axis::X { r.x } else { r.y };
    let extent = |r: &Rect| if axis == Axis::X { r.width } else { r.height };
    let mut sorted: Vec<&(String, Rect)> = boxes.iter().collect();
    sorted.sort_by(|a, b| start(&a.1).total_cmp(&start(&b.1)));
    if sorted.len() < 3 {
        return sorted
            .iter()
            .map(|(id, r)| (id.clone(), Point::new(r.x, r.y)))
            .collect();
    }
    let first = sorted[0].1;
    let last = sorted[sorted.len() - 1].1;
    let total: f64 = sorted.iter().map(|(_, r)| extent(r)).sum();
    let gap = (start(&last) + extent(&last) - start(&first) - total) / (sorted.len() - 1) as f64;
    let mut cursor = start(&first);
    sorted
        .iter()
        .map(|(id, r)| {
            let at = cursor;
            cursor += extent(r) + gap;
            let p = if axis == Axis::X {
                Point::new(at, r.y)
            } else {
                Point::new(r.x, at)
            };
            (id.clone(), p)
        })
        .collect()
}

/// The handle being dragged in a resize.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    /// Top edge.
    North,
    /// Bottom edge.
    South,
    /// Right edge.
    East,
    /// Left edge.
    West,
    /// Top-right corner.
    NorthEast,
    /// Top-left corner.
    NorthWest,
    /// Bottom-right corner.
    SouthEast,
    /// Bottom-left corner.
    SouthWest,
}

impl Handle {
    fn moves_west(self) -> bool {
        matches!(self, Self::West | Self::NorthWest | Self::SouthWest)
    }
    fn moves_east(self) -> bool {
        matches!(self, Self::East | Self::NorthEast | Self::SouthEast)
    }
    fn moves_north(self) -> bool {
        matches!(self, Self::North | Self::NorthEast | Self::NorthWest)
    }
    fn moves_south(self) -> bool {
        matches!(self, Self::South | Self::SouthEast | Self::SouthWest)
    }
}

/// The outcome of a resize.
#[derive(Clone, Debug, PartialEq)]
pub struct Resized {
    /// The new rectangle, never smaller than `MIN_WIDTH` by `MIN_HEIGHT`.
    pub rect: Rect,
    /// Guides for the moving edges that snapped to a neighbor.
    pub guides: Vec<Guide>,
}

/// Resize `rect` by dragging `handle` by `delta`.
///
/// The moving edge snaps like `snap` does (grid and neighbor edges and
/// centers), then the result is clamped so the box is at least 48 by 32; the
/// edge opposite the handle never moves.
pub fn resize(
    rect: Rect,
    handle: Handle,
    delta: Point,
    neighbors: &[(String, Rect)],
    grid: f64,
    zoom: f64,
    snapping: bool,
) -> Resized {
    let threshold = snap_threshold(zoom);
    let mut guides = Vec::new();
    let mut moving = |value: f64, axis: Axis| -> f64 {
        if !snapping {
            return value;
        }
        match snap_axis(&[value], axis, neighbors, grid, threshold) {
            Some((shift, guide)) => {
                guides.extend(guide);
                value + shift
            }
            None => value,
        }
    };
    let (mut left, mut right) = (rect.x, rect.right());
    let (mut top, mut bottom) = (rect.y, rect.bottom());
    if handle.moves_west() {
        left = moving(left + delta.x, Axis::X).min(right - MIN_WIDTH);
    } else if handle.moves_east() {
        right = moving(right + delta.x, Axis::X).max(left + MIN_WIDTH);
    }
    if handle.moves_north() {
        top = moving(top + delta.y, Axis::Y).min(bottom - MIN_HEIGHT);
    } else if handle.moves_south() {
        bottom = moving(bottom + delta.y, Axis::Y).max(top + MIN_HEIGHT);
    }
    // A guide whose edge was clamped away from the snapped line is stale.
    guides.retain(|g| match g.axis {
        Axis::X => g.position == left || g.position == right,
        Axis::Y => g.position == top || g.position == bottom,
    });
    Resized {
        rect: Rect {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        },
        guides,
    }
}

/// Whether two rectangles overlap; touching edges do not count.
fn overlaps(a: &Rect, b: &Rect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

/// The most candidate offsets tried before giving up on a free slot.
const MAX_SLOT_STEPS: usize = 10_000;

/// The cross-axis step multiple for the n-th candidate: 0, +1, -1, +2, -2, ...
fn step_multiple(n: usize) -> f64 {
    let k = n.div_ceil(2) as f64;
    if n % 2 == 1 { k } else { -k }
}

/// The first free slot, trying offsets 0, +1, -1, +2, -2, ... in steps of
/// `step` along the other axis. Falls back to the unshifted slot.
fn first_free(slot: Rect, step: f64, along_x: bool, occupied: &[Rect]) -> Rect {
    for n in 0..MAX_SLOT_STEPS {
        let shift = step_multiple(n) * step;
        let mut candidate = slot;
        if along_x {
            candidate.x += shift;
        } else {
            candidate.y += shift;
        }
        if !occupied.iter().any(|o| overlaps(&candidate, o)) {
            return candidate;
        }
    }
    slot
}

/// The first free slot beside `from` in the flow `direction`, `gap` away.
///
/// The slot is `size` (default: the size of `from`). When the slot straight
/// ahead is taken, it tries the offsets 0, +1, -1, +2, -2, ... along the cross
/// axis (down then up for a rightward flow, right then left for a downward
/// one), each a slot size plus `gap` apart. A slot is free when it overlaps no
/// `occupied` rectangle; touching edges are allowed. Returns the top-left.
pub fn place_beside(
    from: Rect,
    direction: Direction,
    gap: f64,
    occupied: &[Rect],
    size: Option<Size>,
) -> Point {
    let size = size.unwrap_or(Size {
        width: from.width,
        height: from.height,
    });
    let down = matches!(direction, Direction::Down);
    let slot = if down {
        Rect {
            x: from.x,
            y: from.bottom() + gap,
            width: size.width,
            height: size.height,
        }
    } else {
        Rect {
            x: from.right() + gap,
            y: from.y,
            width: size.width,
            height: size.height,
        }
    };
    let step = if down { size.width } else { size.height } + gap;
    let free = first_free(slot, step, down, occupied);
    Point::new(free.x, free.y)
}

/// Like `place_beside`, but across the flow: below `from` for a rightward
/// flow, to its right for a downward one. Candidates step along the flow axis
/// in the order 0, +1, -1, +2, -2, ...
pub fn place_across(
    from: Rect,
    direction: Direction,
    gap: f64,
    occupied: &[Rect],
    size: Option<Size>,
) -> Point {
    let size = size.unwrap_or(Size {
        width: from.width,
        height: from.height,
    });
    let down = matches!(direction, Direction::Down);
    let slot = if down {
        Rect {
            x: from.right() + gap,
            y: from.y,
            width: size.width,
            height: size.height,
        }
    } else {
        Rect {
            x: from.x,
            y: from.bottom() + gap,
            width: size.width,
            height: size.height,
        }
    };
    let step = if down { size.height } else { size.width } + gap;
    let free = first_free(slot, step, !down, occupied);
    Point::new(free.x, free.y)
}

/// A group frame a dropped item may land in.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupFrame {
    /// The group's id.
    pub id: String,
    /// The group's frame.
    pub rect: Rect,
    /// Whether the group already sits inside another group.
    pub has_parent: bool,
}

/// What a drop does to the dropped item's group membership.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Membership {
    /// Join the group with this id.
    Join(String),
    /// Belong to no group.
    Leave,
    /// A group may not join a group that has a parent; groups nest one level.
    Refused,
}

/// Decide membership after dropping `id` (at `rect`).
///
/// The item joins the frame its center lies in (borders count). When several
/// contain the center, the smallest wins, and the last one listed among equals.
/// An item never joins itself. A group (`is_group`) dropped into a frame that
/// has a parent is `Refused`.
pub fn membership_after_drop(
    id: &str,
    rect: Rect,
    is_group: bool,
    frames: &[GroupFrame],
) -> Membership {
    let center = rect.center();
    let mut best: Option<&GroupFrame> = None;
    for frame in frames {
        let r = &frame.rect;
        let inside =
            center.x >= r.x && center.x <= r.right() && center.y >= r.y && center.y <= r.bottom();
        if frame.id == id || !inside {
            continue;
        }
        let smaller_or_equal =
            best.is_none_or(|b| r.width * r.height <= b.rect.width * b.rect.height);
        if smaller_or_equal {
            best = Some(frame);
        }
    }
    match best {
        None => Membership::Leave,
        Some(frame) if is_group && frame.has_parent => Membership::Refused,
        Some(frame) => Membership::Join(frame.id.clone()),
    }
}

#[cfg(test)]
#[path = "geometry_tests.rs"]
mod tests;
