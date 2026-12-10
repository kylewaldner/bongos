//! Edge routing for freeform diagrams.
//!
//! [`ElbowRouter`] draws an arrow between two boxes as an orthogonal polyline. It tries a bounded
//! set of candidates (a side of each box, with at most two bends, the bends at the middle of the
//! channel between the boxes or a small margin outside either box), drops the ones that run
//! through either joined box, and keeps the one that crosses the fewest other boxes, then the
//! shortest, then the one with the fewest bends, then the first in a fixed order. When no
//! candidate is left (boxes that overlap, say) it goes around the outside of both boxes. It never
//! fails and gives the same route for the same input. It is not a general router: it does not
//! search a graph.
//!
//! One case cannot keep out of both boxes: when one box lies inside the other, the inner box's
//! side is inside the outer box. The route then only keeps out of the inner box and ends on the
//! outer box's border.
//!
//! [`RouteCache`] keeps routes between edits. It watches a grid of cells with a revision per cell;
//! a route is computed again only when its own two boxes changed or an obstacle entered, left or
//! moved in a cell the route could cover.
//!
//! [`layout_subset`] lays out some of a diagram's boxes as a graph of their own and puts the result
//! where the selection was.

use std::collections::{BTreeMap, BTreeSet};

use crate::format::{Diagram, Direction};
use crate::layout::{LayoutBox, LayoutEdge, LayoutEngine, LayoutError, LayoutInput, Point, Rect};

/// How far a bend is put outside a box.
pub const ROUTE_MARGIN: f64 = 16.0;

/// The space between boxes of one rank when a selection is laid out.
const SUBSET_NODESEP: f64 = 40.0;

/// The space between ranks when a selection is laid out.
const SUBSET_RANKSEP: f64 = 60.0;

/// Something that draws an arrow between two boxes.
pub trait ArrowRouter {
    /// The points of an arrow from `from` to `to`, every segment horizontal or vertical. The first
    /// point is on the border of `from` and the last on the border of `to`. `obstacles` are the
    /// other boxes the arrow should go around when it can.
    fn route(&self, from: Rect, to: Rect, obstacles: &[Rect]) -> Vec<Point>;

    /// How far outside the two boxes a route can reach. [`RouteCache`] watches that much room
    /// around the boxes; a router that goes farther must say so.
    fn reach_margin(&self) -> f64 {
        ROUTE_MARGIN
    }
}

/// A side of a box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Top,
    Right,
    Bottom,
    Left,
}

const SIDES: [Side; 4] = [Side::Top, Side::Right, Side::Bottom, Side::Left];

impl Side {
    /// The direction pointing out of the box, as signs.
    fn normal(self) -> (i8, i8) {
        match self {
            Side::Top => (0, -1),
            Side::Right => (1, 0),
            Side::Bottom => (0, 1),
            Side::Left => (-1, 0),
        }
    }

    /// The middle of the side.
    fn anchor(self, r: &Rect) -> Point {
        let c = r.center();
        match self {
            Side::Top => Point::new(c.x, r.y),
            Side::Right => Point::new(r.right(), c.y),
            Side::Bottom => Point::new(c.x, r.bottom()),
            Side::Left => Point::new(r.x, c.y),
        }
    }
}

/// Routes with at most two bends around the boxes in the way.
#[derive(Clone, Copy, Debug)]
pub struct ElbowRouter {
    margin: f64,
}

impl Default for ElbowRouter {
    fn default() -> Self {
        Self {
            margin: ROUTE_MARGIN,
        }
    }
}

impl ElbowRouter {
    /// A router with the default margin, [`ROUTE_MARGIN`].
    pub fn new() -> Self {
        Self::default()
    }

    /// A router that puts bends `margin` outside a box.
    pub fn with_margin(margin: f64) -> Self {
        Self {
            margin: if margin.is_finite() && margin > 0.0 {
                margin
            } else {
                ROUTE_MARGIN
            },
        }
    }

    /// The margin bends are put outside a box.
    pub fn margin(&self) -> f64 {
        self.margin
    }

    /// The best route that stays out of every box in `forbidden`.
    fn best(
        &self,
        from: &Rect,
        to: &Rect,
        forbidden: &[Rect],
        obstacles: &[Rect],
    ) -> Option<Vec<Point>> {
        let mut best: Option<(Score, Vec<Point>)> = None;
        for candidate in candidates(from, to, self.margin) {
            if enters_any(&candidate, forbidden) {
                continue;
            }
            let score = Score::of(&candidate, obstacles);
            if best.as_ref().is_none_or(|(s, _)| score.better_than(s)) {
                best = Some((score, candidate));
            }
        }
        if let Some((_, route)) = best {
            return Some(route);
        }
        around(from, to, self.margin, forbidden, obstacles)
    }
}

impl ArrowRouter for ElbowRouter {
    fn route(&self, from: Rect, to: Rect, obstacles: &[Rect]) -> Vec<Point> {
        let exempt: Vec<Rect> = if from.contains(&to) && !to.contains(&from) {
            vec![to]
        } else if to.contains(&from) && !from.contains(&to) {
            vec![from]
        } else {
            Vec::new()
        };
        for forbidden in [vec![from, to], exempt, Vec::new()] {
            if let Some(route) = self.best(&from, &to, &forbidden, obstacles) {
                return route;
            }
        }
        // Unreachable for finite boxes: with nothing forbidden the way around always works.
        vec![Side::Right.anchor(&from), Side::Left.anchor(&to)]
    }

    fn reach_margin(&self) -> f64 {
        self.margin
    }
}

/// How good a route is: fewer crossings, then shorter, then fewer bends.
struct Score {
    crossings: usize,
    length: f64,
    bends: usize,
}

impl Score {
    fn of(route: &[Point], obstacles: &[Rect]) -> Self {
        Self {
            crossings: obstacles.iter().filter(|o| enters(route, o)).count(),
            length: route
                .windows(2)
                .map(|w| (w[1].x - w[0].x).abs() + (w[1].y - w[0].y).abs())
                .sum(),
            bends: route.len().saturating_sub(2),
        }
    }

    fn better_than(&self, other: &Score) -> bool {
        if self.crossings != other.crossings {
            return self.crossings < other.crossings;
        }
        if self.length != other.length {
            return self.length < other.length;
        }
        self.bends < other.bends
    }
}

/// Whether the segment between `p` and `q` (horizontal or vertical) goes through the inside of `r`.
fn segment_enters(p: Point, q: Point, r: &Rect) -> bool {
    if p.x == q.x {
        let (lo, hi) = if p.y <= q.y { (p.y, q.y) } else { (q.y, p.y) };
        p.x > r.x && p.x < r.right() && lo < r.bottom() && hi > r.y
    } else {
        let (lo, hi) = if p.x <= q.x { (p.x, q.x) } else { (q.x, p.x) };
        p.y > r.y && p.y < r.bottom() && lo < r.right() && hi > r.x
    }
}

/// Whether the route goes through the inside of `r`.
fn enters(route: &[Point], r: &Rect) -> bool {
    route.windows(2).any(|w| segment_enters(w[0], w[1], r))
}

fn enters_any(route: &[Point], boxes: &[Rect]) -> bool {
    boxes.iter().any(|r| enters(route, r))
}

fn sign(v: f64) -> i8 {
    if v > 0.0 {
        1
    } else if v < 0.0 {
        -1
    } else {
        0
    }
}

/// Drops repeated points and the middle point of three on a line.
fn simplify(points: Vec<Point>) -> Vec<Point> {
    let mut out: Vec<Point> = Vec::with_capacity(points.len());
    for p in points {
        if out.last() == Some(&p) {
            continue;
        }
        while out.len() >= 2 {
            let a = out[out.len() - 2];
            let b = out[out.len() - 1];
            if (a.x == b.x && b.x == p.x) || (a.y == b.y && b.y == p.y) {
                out.pop();
            } else {
                break;
            }
        }
        out.push(p);
    }
    out
}

fn is_orthogonal(route: &[Point]) -> bool {
    route
        .windows(2)
        .all(|w| w[0].x == w[1].x || w[0].y == w[1].y)
}

fn push_unique(list: &mut Vec<f64>, v: f64) {
    if v.is_finite() && !list.contains(&v) {
        list.push(v);
    }
}

/// Every orthogonal route with at most two bends that leaves `from` and arrives at `to` straight
/// out of and into a side, in a fixed order.
fn candidates(from: &Rect, to: &Rect, margin: f64) -> Vec<Vec<Point>> {
    let mut xs = Vec::new();
    if from.right() < to.x {
        push_unique(&mut xs, (from.right() + to.x) / 2.0);
    } else if to.right() < from.x {
        push_unique(&mut xs, (to.right() + from.x) / 2.0);
    }
    for v in [
        from.x - margin,
        from.right() + margin,
        to.x - margin,
        to.right() + margin,
    ] {
        push_unique(&mut xs, v);
    }
    let mut ys = Vec::new();
    if from.bottom() < to.y {
        push_unique(&mut ys, (from.bottom() + to.y) / 2.0);
    } else if to.bottom() < from.y {
        push_unique(&mut ys, (to.bottom() + from.y) / 2.0);
    }
    for v in [
        from.y - margin,
        from.bottom() + margin,
        to.y - margin,
        to.bottom() + margin,
    ] {
        push_unique(&mut ys, v);
    }

    let mut out = Vec::new();
    for sa in SIDES {
        for sb in SIDES {
            let (a, b) = (sa.anchor(from), sb.anchor(to));
            let (na, nb) = (sa.normal(), sb.normal());
            let mut raw = vec![
                vec![a, b],
                vec![a, Point::new(b.x, a.y), b],
                vec![a, Point::new(a.x, b.y), b],
            ];
            for &cx in &xs {
                raw.push(vec![a, Point::new(cx, a.y), Point::new(cx, b.y), b]);
            }
            for &cy in &ys {
                raw.push(vec![a, Point::new(a.x, cy), Point::new(b.x, cy), b]);
            }
            for points in raw {
                let route = simplify(points);
                if let Some(route) = accept(route, na, nb) {
                    out.push(route);
                }
            }
        }
    }
    out
}

/// The route if it is orthogonal, leaves along `na` and arrives against `nb`.
fn accept(route: Vec<Point>, na: (i8, i8), nb: (i8, i8)) -> Option<Vec<Point>> {
    if route.len() == 1 {
        // The two anchors are one point (boxes that touch at their middles).
        return Some(vec![route[0], route[0]]);
    }
    if !is_orthogonal(&route) {
        return None;
    }
    let first = (sign(route[1].x - route[0].x), sign(route[1].y - route[0].y));
    let n = route.len();
    let last = (
        sign(route[n - 1].x - route[n - 2].x),
        sign(route[n - 1].y - route[n - 2].y),
    );
    (first == na && last == (-nb.0, -nb.1)).then_some(route)
}

/// The shortest route that leaves a side of `from` straight out to a frame around both boxes,
/// follows the frame, and comes straight back in to a side of `to`, avoiding `forbidden`.
fn around(
    from: &Rect,
    to: &Rect,
    margin: f64,
    forbidden: &[Rect],
    obstacles: &[Rect],
) -> Option<Vec<Point>> {
    let left = from.x.min(to.x) - margin;
    let top = from.y.min(to.y) - margin;
    let right = from.right().max(to.right()) + margin;
    let bottom = from.bottom().max(to.bottom()) + margin;
    // Clockwise from the top left; edge `i` runs from corner `i` to corner `i + 1`.
    let corners = [
        Point::new(left, top),
        Point::new(right, top),
        Point::new(right, bottom),
        Point::new(left, bottom),
    ];
    let edge_of = |side: Side| match side {
        Side::Top => 0,
        Side::Right => 1,
        Side::Bottom => 2,
        Side::Left => 3,
    };
    let on_frame = |side: Side, p: Point| match side {
        Side::Top => Point::new(p.x, top),
        Side::Right => Point::new(right, p.y),
        Side::Bottom => Point::new(p.x, bottom),
        Side::Left => Point::new(left, p.y),
    };

    let mut best: Option<(Score, Vec<Point>)> = None;
    for sa in SIDES {
        for sb in SIDES {
            let (a, b) = (sa.anchor(from), sb.anchor(to));
            let (p, q) = (on_frame(sa, a), on_frame(sb, b));
            if enters_any(&[a, p], forbidden) || enters_any(&[q, b], forbidden) {
                continue;
            }
            let (ep, eq) = (edge_of(sa), edge_of(sb));
            let mut ways: Vec<Vec<Point>> = Vec::new();
            if ep == eq {
                ways.push(vec![a, p, q, b]);
            } else {
                let mut clockwise = vec![a, p];
                let mut i = (ep + 1) % 4;
                loop {
                    clockwise.push(corners[i]);
                    if i == eq {
                        break;
                    }
                    i = (i + 1) % 4;
                }
                clockwise.extend([q, b]);
                ways.push(clockwise);

                let mut counter = vec![a, p];
                let mut i = ep;
                loop {
                    counter.push(corners[i]);
                    if i == (eq + 1) % 4 {
                        break;
                    }
                    i = (i + 3) % 4;
                }
                counter.extend([q, b]);
                ways.push(counter);
            }
            for way in ways {
                let route = simplify(way);
                if route.len() < 2 || !is_orthogonal(&route) {
                    continue;
                }
                let score = Score::of(&route, obstacles);
                if best.as_ref().is_none_or(|(s, _)| score.better_than(s)) {
                    best = Some((score, route));
                }
            }
        }
    }
    best.map(|(_, route)| route)
}

/// A cell of the obstacle grid.
type Cell = (i64, i64);

/// A route kept by [`RouteCache`] and what it was computed from.
struct Entry {
    from: Rect,
    to: Rect,
    /// The cells the route could cover, each with its revision when the route was computed.
    stamp: Vec<(Cell, u64)>,
    route: Vec<Point>,
}

/// Routes kept between edits. See the module docs.
pub struct RouteCache {
    cell_size: f64,
    obstacles: BTreeMap<String, Rect>,
    revisions: BTreeMap<Cell, u64>,
    entries: BTreeMap<String, Entry>,
    recomputed: u64,
}

impl RouteCache {
    /// An empty cache with a grid of square cells `cell_size` wide (at least 1).
    pub fn new(cell_size: f64) -> Self {
        let cell_size = if cell_size.is_finite() {
            cell_size.max(1.0)
        } else {
            1.0
        };
        Self {
            cell_size,
            obstacles: BTreeMap::new(),
            revisions: BTreeMap::new(),
            entries: BTreeMap::new(),
            recomputed: 0,
        }
    }

    /// How many routes have been computed (not served from the cache) so far.
    pub fn recomputed(&self) -> u64 {
        self.recomputed
    }

    /// How many routes are kept.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no route is kept.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Forgets the route of an edge (call it when the edge is deleted).
    pub fn remove_edge(&mut self, edge_key: &str) {
        self.entries.remove(edge_key);
    }

    /// Sets the whole set of obstacles, by key. The revision of every cell an obstacle entered,
    /// left or moved in goes up.
    pub fn set_obstacles(&mut self, obstacles: &BTreeMap<String, Rect>) {
        let removed: Vec<String> = self
            .obstacles
            .keys()
            .filter(|k| !obstacles.contains_key(*k))
            .cloned()
            .collect();
        for key in removed {
            self.set_obstacle(&key, None);
        }
        for (key, rect) in obstacles {
            self.set_obstacle(key, Some(*rect));
        }
    }

    /// Puts one obstacle at `rect`, or takes it away for `None`.
    pub fn set_obstacle(&mut self, key: &str, rect: Option<Rect>) {
        if self.obstacles.get(key).copied() == rect {
            return;
        }
        if let Some(old) = self.obstacles.get(key).copied() {
            self.bump(&old);
        }
        match rect {
            Some(new) => {
                self.bump(&new);
                self.obstacles.insert(key.to_string(), new);
            }
            None => {
                self.obstacles.remove(key);
            }
        }
    }

    /// The route of an edge from `from` to `to`, around the obstacles set so far. It is computed
    /// again only when `from` or `to` changed since the last call for this key, or the revision of
    /// a cell around the two boxes changed.
    pub fn route_edge(
        &mut self,
        router: &dyn ArrowRouter,
        edge_key: &str,
        from: Rect,
        to: Rect,
    ) -> &[Point] {
        let margin = router.reach_margin();
        let area = self.cells(&reach(&from, &to, margin));
        let fresh = self.entries.get(edge_key).is_some_and(|e| {
            e.from == from
                && e.to == to
                && e.stamp.len() == area.len()
                && e.stamp
                    .iter()
                    .zip(&area)
                    .all(|((cell, rev), a)| cell == a && *rev == self.revision(cell))
        });
        if !fresh {
            let reach = reach(&from, &to, margin);
            let nearby: Vec<Rect> = self
                .obstacles
                .values()
                .filter(|o| **o != from && **o != to && overlaps(o, &reach))
                .copied()
                .collect();
            let route = router.route(from, to, &nearby);
            let stamp = area.iter().map(|c| (*c, self.revision(c))).collect();
            self.recomputed += 1;
            self.entries.insert(
                edge_key.to_string(),
                Entry {
                    from,
                    to,
                    stamp,
                    route,
                },
            );
        }
        &self.entries[edge_key].route
    }

    fn revision(&self, cell: &Cell) -> u64 {
        self.revisions.get(cell).copied().unwrap_or(0)
    }

    fn bump(&mut self, rect: &Rect) {
        for cell in self.cells(rect) {
            *self.revisions.entry(cell).or_insert(0) += 1;
        }
    }

    fn cells(&self, r: &Rect) -> Vec<Cell> {
        let index = |v: f64| (v / self.cell_size).floor() as i64;
        let (x0, x1) = (index(r.x), index(r.right()));
        let (y0, y1) = (index(r.y), index(r.bottom()));
        let mut out = Vec::new();
        for cy in y0..=y1 {
            for cx in x0..=x1 {
                out.push((cx, cy));
            }
        }
        out
    }
}

/// The rectangle around both boxes and `margin`.
fn reach(from: &Rect, to: &Rect, margin: f64) -> Rect {
    let x = from.x.min(to.x) - margin;
    let y = from.y.min(to.y) - margin;
    Rect {
        x,
        y,
        width: from.right().max(to.right()) + margin - x,
        height: from.bottom().max(to.bottom()) + margin - y,
    }
}

/// Whether the insides of two rectangles meet.
fn overlaps(a: &Rect, b: &Rect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

/// Lays out the boxes named in `ids`, and the arrows among them, as a graph of their own with
/// `engine`, in the diagram's direction (`Right` when it names none). The result is moved so the
/// top-left corner of its bounding box is where the top-left corner of the selected boxes is now.
///
/// It returns the new rectangle of each selected box and changes nothing in `diagram`; boxes that
/// are not selected are not part of the layout. An id that no box has is an error
/// ([`LayoutError::UnknownBox`]); a repeated id counts once. Group boxes are laid out as plain
/// boxes of their current size.
pub fn layout_subset(
    diagram: &Diagram,
    ids: &[String],
    engine: &dyn LayoutEngine,
) -> Result<BTreeMap<String, Rect>, LayoutError> {
    let wanted: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
    for id in &wanted {
        if !diagram.nodes.iter().any(|n| n.id == *id) {
            return Err(LayoutError::UnknownBox((*id).to_string()));
        }
    }

    let mut boxes = Vec::new();
    let (mut old_left, mut old_top) = (f64::INFINITY, f64::INFINITY);
    for node in diagram
        .nodes
        .iter()
        .filter(|n| wanted.contains(n.id.as_str()))
    {
        let number = |n: &serde_json::Number| n.as_f64().unwrap_or(0.0);
        old_left = old_left.min(number(&node.x));
        old_top = old_top.min(number(&node.y));
        boxes.push(LayoutBox::new(
            node.id.clone(),
            number(&node.width),
            number(&node.height),
        ));
    }
    if boxes.is_empty() {
        return Ok(BTreeMap::new());
    }
    let edges = diagram
        .edges
        .iter()
        .filter(|e| wanted.contains(e.from_node.as_str()) && wanted.contains(e.to_node.as_str()))
        .map(|e| LayoutEdge::new(e.from_node.clone(), e.to_node.clone()))
        .collect();
    let direction = diagram
        .bongos
        .as_ref()
        .and_then(|meta| meta.direction.clone())
        .unwrap_or(Direction::Right);

    let output = engine.layout(&LayoutInput {
        boxes,
        edges,
        direction,
        nodesep: SUBSET_NODESEP,
        ranksep: SUBSET_RANKSEP,
    })?;

    let new_left = output
        .boxes
        .values()
        .map(|r| r.x)
        .fold(f64::INFINITY, f64::min);
    let new_top = output
        .boxes
        .values()
        .map(|r| r.y)
        .fold(f64::INFINITY, f64::min);
    let (dx, dy) = (old_left - new_left, old_top - new_top);
    Ok(output
        .boxes
        .into_iter()
        .map(|(id, r)| {
            (
                id,
                Rect {
                    x: r.x + dx,
                    y: r.y + dy,
                    ..r
                },
            )
        })
        .collect())
}

#[cfg(test)]
#[path = "route_tests.rs"]
mod tests;
