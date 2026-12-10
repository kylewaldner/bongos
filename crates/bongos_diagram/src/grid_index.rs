//! A spatial grid index over the boxes and edge segments of a diagram, in diagram coordinates.
//! Each box and each segment is filed under every grid cell its bounding rectangle touches; a
//! query returns, once each and in ascending order, the boxes and segments filed under the cells a
//! rectangle touches. The answer may hold a few that only share a cell with the rectangle; the
//! caller tests each against the rectangle itself.

use std::collections::{BTreeSet, HashMap};

use bongos_diagram_model::layout::{Point, Rect};

/// The side of a grid cell, in diagram units.
pub const CELL: f64 = 256.0;

/// A rectangle spanning more cells than this is kept apart and offered to every query, so a
/// huge box costs one entry instead of millions.
const MAX_CELLS: i64 = 4096;

/// One segment of one edge: segment `segment` runs from point `segment` to point `segment + 1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SegmentRef {
    pub edge: usize,
    pub segment: usize,
}

type Cell = (i64, i64);

/// See the module documentation.
#[derive(Clone, Debug)]
pub struct GridIndex {
    cell: f64,
    boxes: HashMap<Cell, Vec<usize>>,
    segments: HashMap<Cell, Vec<SegmentRef>>,
    oversize_boxes: Vec<usize>,
    oversize_segments: Vec<SegmentRef>,
}

impl Default for GridIndex {
    fn default() -> Self {
        Self::new(CELL)
    }
}

/// Whether two rectangles overlap; touching borders count.
pub fn intersects(a: &Rect, b: &Rect) -> bool {
    a.x <= b.right() && b.x <= a.right() && a.y <= b.bottom() && b.y <= a.bottom()
}

/// The bounding rectangle of the segment from `a` to `b`.
pub fn segment_bounds(a: Point, b: Point) -> Rect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Rect {
        x,
        y,
        width: (a.x - b.x).abs(),
        height: (a.y - b.y).abs(),
    }
}

fn finite(rect: &Rect) -> bool {
    rect.x.is_finite() && rect.y.is_finite() && rect.width.is_finite() && rect.height.is_finite()
}

/// Removes `item` from the cell `cell`, and the cell when it is empty.
fn remove_from<T: PartialEq>(cells: &mut HashMap<Cell, Vec<T>>, cell: Cell, item: &T) {
    if let Some(items) = cells.get_mut(&cell) {
        items.retain(|i| i != item);
        if items.is_empty() {
            cells.remove(&cell);
        }
    }
}

impl GridIndex {
    /// An empty index with cells of side `cell`.
    pub fn new(cell: f64) -> Self {
        Self {
            cell,
            boxes: HashMap::new(),
            segments: HashMap::new(),
            oversize_boxes: Vec::new(),
            oversize_segments: Vec::new(),
        }
    }

    /// The range of cells `rect` touches, or `None` when it spans more than [`MAX_CELLS`].
    fn cell_range(&self, rect: &Rect) -> Option<(i64, i64, i64, i64)> {
        let left = (rect.x / self.cell).floor() as i64;
        let top = (rect.y / self.cell).floor() as i64;
        let right = (rect.right() / self.cell).floor() as i64;
        let bottom = (rect.bottom() / self.cell).floor() as i64;
        let count = (right - left + 1).saturating_mul(bottom - top + 1);
        (count <= MAX_CELLS).then_some((left, top, right, bottom))
    }

    /// Files box `index` with the rectangle `rect`. A rectangle that is not finite is not filed.
    pub fn insert_box(&mut self, index: usize, rect: Rect) {
        if !finite(&rect) {
            return;
        }
        match self.cell_range(&rect) {
            Some((left, top, right, bottom)) => {
                for x in left..=right {
                    for y in top..=bottom {
                        self.boxes.entry((x, y)).or_default().push(index);
                    }
                }
            }
            None => self.oversize_boxes.push(index),
        }
    }

    /// Files the segment `segment` running from `a` to `b`.
    pub fn insert_segment(&mut self, segment: SegmentRef, a: Point, b: Point) {
        let rect = segment_bounds(a, b);
        if !finite(&rect) {
            return;
        }
        match self.cell_range(&rect) {
            Some((left, top, right, bottom)) => {
                for x in left..=right {
                    for y in top..=bottom {
                        self.segments.entry((x, y)).or_default().push(segment);
                    }
                }
            }
            None => self.oversize_segments.push(segment),
        }
    }

    /// Takes box `index` out of the cells filed with `rect`, the rectangle it was inserted with.
    pub fn remove_box(&mut self, index: usize, rect: Rect) {
        if !finite(&rect) {
            return;
        }
        match self.cell_range(&rect) {
            Some((left, top, right, bottom)) => {
                for x in left..=right {
                    for y in top..=bottom {
                        remove_from(&mut self.boxes, (x, y), &index);
                    }
                }
            }
            None => self.oversize_boxes.retain(|i| *i != index),
        }
    }

    /// Takes `segment` out of the cells filed with the segment from `a` to `b`, the points it was
    /// inserted with.
    pub fn remove_segment(&mut self, segment: SegmentRef, a: Point, b: Point) {
        let rect = segment_bounds(a, b);
        if !finite(&rect) {
            return;
        }
        match self.cell_range(&rect) {
            Some((left, top, right, bottom)) => {
                for x in left..=right {
                    for y in top..=bottom {
                        remove_from(&mut self.segments, (x, y), &segment);
                    }
                }
            }
            None => self.oversize_segments.retain(|s| *s != segment),
        }
    }

    /// The boxes filed under the cells `view` touches, once each, ascending.
    pub fn boxes_in(&self, view: &Rect) -> Vec<usize> {
        let mut found: BTreeSet<usize> = self.oversize_boxes.iter().copied().collect();
        self.visit(&self.boxes, view, |items| {
            found.extend(items.iter().copied())
        });
        found.into_iter().collect()
    }

    /// The segments filed under the cells `view` touches, once each, ascending.
    pub fn segments_in(&self, view: &Rect) -> Vec<SegmentRef> {
        let mut found: BTreeSet<SegmentRef> = self.oversize_segments.iter().copied().collect();
        self.visit(&self.segments, view, |items| {
            found.extend(items.iter().copied())
        });
        found.into_iter().collect()
    }

    /// Calls `f` with the entries of every filled cell `view` touches. When `view` spans more
    /// cells than are filled, the filled cells are walked instead of the view's.
    fn visit<T>(&self, cells: &HashMap<Cell, Vec<T>>, view: &Rect, mut f: impl FnMut(&[T])) {
        if !finite(view) {
            return;
        }
        let left = (view.x / self.cell).floor() as i64;
        let top = (view.y / self.cell).floor() as i64;
        let right = (view.right() / self.cell).floor() as i64;
        let bottom = (view.bottom() / self.cell).floor() as i64;
        let span = (right - left + 1).saturating_mul(bottom - top + 1);
        if span > cells.len() as i64 {
            for (&(x, y), items) in cells {
                if (left..=right).contains(&x) && (top..=bottom).contains(&y) {
                    f(items);
                }
            }
        } else {
            for x in left..=right {
                for y in top..=bottom {
                    if let Some(items) = cells.get(&(x, y)) {
                        f(items);
                    }
                }
            }
        }
    }
}
