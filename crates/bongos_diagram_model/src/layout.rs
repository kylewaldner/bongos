//! Laying out boxes and edges: a [`LayoutEngine`] turns boxes with sizes, parents and optional
//! pinned positions, plus edges, into a rectangle per box and a list of points per edge.
//! [`DugongEngine`] does it with the `dugong` crate (a port of dagre).
//!
//! The dugong API this module uses, as read from its source (merman `v0.6.2-with-patches`, crates
//! `dugong` and `dugong-graphlib`; license `MIT OR Apache-2.0`):
//!
//! - `dugong::layout_dagreish(g: &mut graphlib::Graph<NodeLabel, EdgeLabel, GraphLabel>)`, behind
//!   the `dagreish` feature, which is on by default. It lays the graph out in place.
//! - `dugong::GraphLabel { rankdir: RankDir, nodesep: f64, ranksep: f64, edgesep: f64,
//!   marginx: f64, marginy: f64, align, ranker, acyclicer: Option<String>, dummy_chains,
//!   nesting_root, node_rank_factor }` with a `Default` (TB, 50, 50, 20, 0, 0).
//! - `dugong::RankDir { TB, BT, LR, RL }`.
//! - `dugong::NodeLabel { width: f64, height: f64, x: Option<f64>, y: Option<f64>, rank, order,
//!   .. }` with a `Default`. After layout `x` and `y` are the center of the box.
//! - `dugong::EdgeLabel { width, height, labelpos, labeloffset, minlen: usize, weight: f64, ..,
//!   points: Vec<dugong::Point> }` with a `Default` whose `weight` is 0 (so this module sets 1).
//!   After layout `points` holds the start on the source box, the interior points, and the end on
//!   the target box (at least three points).
//! - `dugong::Point { x: f64, y: f64 }`.
//! - `dugong::graphlib::Graph<N, E, G>` (N, E, G: `Default`), made by
//!   `Graph::new(GraphOptions { multigraph, compound, directed })`, with
//!   `set_graph(G)`, `set_node(id, N)`, `set_parent(child, parent)`,
//!   `set_edge_named(v, w, name: Option<impl Into<String>>, label: Option<E>)`,
//!   `node(&str) -> Option<&N>` and `edge(v, w, name: Option<&str>) -> Option<&E>`.
//!
//! Group boxes (boxes with children) are laid out by dugong's nesting graph; the group's own
//! size is computed by the engine and the size given for it is ignored. Because the result must
//! hold for any input, every group is afterwards grown to hold its children plus
//! [`GROUP_PADDING`]. An arrow may not start or end at a group box.
//!
//! Pins: a pinned box is laid out like any other, then moved so its top-left corner is at its
//! stored position (its unpinned descendants move with it). Edges keep the interior points the
//! engine chose; the first and last point are put on the facing side of the boxes as they end up,
//! and [`step_path`] makes every segment horizontal or vertical. A pinned group that must grow to
//! hold a child may move its top-left corner.
//!
//! The output depends only on the input: boxes and edges are visited in input order and results
//! are kept in ordered maps.

use std::collections::BTreeMap;
use std::fmt;

use dugong::graphlib::{Graph, GraphOptions};
use dugong::{EdgeLabel, GraphLabel, NodeLabel, RankDir};

use crate::format::Direction;

/// The room kept between a group's border and the boxes inside it.
pub const GROUP_PADDING: f64 = 16.0;

/// How far a self-loop sticks out of its box.
const LOOP_REACH: f64 = 24.0;

/// A point in diagram coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    /// Horizontal position.
    pub x: f64,
    /// Vertical position.
    pub y: f64,
}

impl Point {
    /// A point.
    pub fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// A rectangle: top-left corner and size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
}

impl Rect {
    /// The right edge.
    pub fn right(&self) -> f64 {
        self.x + self.width
    }

    /// The bottom edge.
    pub fn bottom(&self) -> f64 {
        self.y + self.height
    }

    /// The center.
    pub fn center(&self) -> Point {
        Point::new(self.x + self.width / 2.0, self.y + self.height / 2.0)
    }

    /// Whether `other` lies inside this rectangle (borders may touch).
    pub fn contains(&self, other: &Rect) -> bool {
        other.x >= self.x
            && other.y >= self.y
            && other.right() <= self.right()
            && other.bottom() <= self.bottom()
    }
}

/// A box to place.
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutBox {
    /// The id, unique within the input.
    pub id: String,
    /// The width. Ignored for a box that has children.
    pub width: f64,
    /// The height. Ignored for a box that has children.
    pub height: f64,
    /// The id of the group box this box sits in.
    pub parent: Option<String>,
    /// Where the box's top-left corner must end up, if it is pinned.
    pub pinned: Option<Point>,
}

impl LayoutBox {
    /// An unpinned box with no parent.
    pub fn new(id: impl Into<String>, width: f64, height: f64) -> Self {
        Self {
            id: id.into(),
            width,
            height,
            parent: None,
            pinned: None,
        }
    }
}

/// An arrow between two boxes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutEdge {
    /// The id of the box it starts at.
    pub from: String,
    /// The id of the box it ends at.
    pub to: String,
}

impl LayoutEdge {
    /// An arrow from one box to another.
    pub fn new(from: impl Into<String>, to: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
        }
    }
}

/// What to lay out.
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutInput {
    /// The boxes.
    pub boxes: Vec<LayoutBox>,
    /// The arrows.
    pub edges: Vec<LayoutEdge>,
    /// The main direction: `Right` for left to right, `Down` for top to bottom. Any other value
    /// is laid out as `Right`.
    pub direction: Direction,
    /// The space between boxes of one rank.
    pub nodesep: f64,
    /// The space between ranks.
    pub ranksep: f64,
}

/// Where everything went.
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutOutput {
    /// The rectangle of every box, by id.
    pub boxes: BTreeMap<String, Rect>,
    /// The points of every arrow, in the order of the input's edges. Every segment is horizontal
    /// or vertical; the first point is on the start box's border and the last on the end box's.
    pub edges: Vec<Vec<Point>>,
}

/// Why a layout could not be made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutError {
    /// Two boxes have this id.
    DuplicateBox(String),
    /// An arrow or a parent names this id and no box has it.
    UnknownBox(String),
    /// The parents of this box lead back to it.
    ParentCycle(String),
    /// An arrow starts or ends at this group box.
    EdgeOnGroup(String),
    /// This box has a size that is not a finite, non-negative number, or a pin that is not finite.
    InvalidBox(String),
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateBox(id) => write!(f, "two boxes have the id {id:?}"),
            Self::UnknownBox(id) => write!(f, "no box has the id {id:?}"),
            Self::ParentCycle(id) => write!(f, "the parents of box {id:?} lead back to it"),
            Self::EdgeOnGroup(id) => write!(f, "an arrow starts or ends at the group box {id:?}"),
            Self::InvalidBox(id) => write!(f, "box {id:?} has an invalid size or position"),
        }
    }
}

impl std::error::Error for LayoutError {}

/// Something that places boxes and routes arrows.
pub trait LayoutEngine {
    /// Lays `input` out.
    fn layout(&self, input: &LayoutInput) -> Result<LayoutOutput, LayoutError>;
}

/// The layout engine built on `dugong`.
#[derive(Clone, Copy, Debug, Default)]
pub struct DugongEngine;

/// The input, checked: every id known, no cycles among parents.
struct Checked {
    /// Index of each box by id.
    index: BTreeMap<String, usize>,
    /// Index of the parent of each box.
    parent: Vec<Option<usize>>,
    /// How many parents each box has above it.
    depth: Vec<usize>,
    /// Whether each box has children.
    is_group: Vec<bool>,
}

impl Checked {
    fn new(input: &LayoutInput) -> Result<Self, LayoutError> {
        let mut index = BTreeMap::new();
        for (i, b) in input.boxes.iter().enumerate() {
            if index.insert(b.id.clone(), i).is_some() {
                return Err(LayoutError::DuplicateBox(b.id.clone()));
            }
            let size_ok = |v: f64| v.is_finite() && v >= 0.0;
            let pin_ok = b.pinned.is_none_or(|p| p.x.is_finite() && p.y.is_finite());
            if !size_ok(b.width) || !size_ok(b.height) || !pin_ok {
                return Err(LayoutError::InvalidBox(b.id.clone()));
            }
        }
        let mut parent = Vec::with_capacity(input.boxes.len());
        let mut is_group = vec![false; input.boxes.len()];
        for b in &input.boxes {
            match &b.parent {
                None => parent.push(None),
                Some(p) => {
                    let &pi = index
                        .get(p)
                        .ok_or_else(|| LayoutError::UnknownBox(p.clone()))?;
                    is_group[pi] = true;
                    parent.push(Some(pi));
                }
            }
        }
        let mut depth = vec![0; input.boxes.len()];
        for (i, b) in input.boxes.iter().enumerate() {
            let mut steps = 0;
            let mut at = parent[i];
            while let Some(p) = at {
                steps += 1;
                if steps > input.boxes.len() {
                    return Err(LayoutError::ParentCycle(b.id.clone()));
                }
                at = parent[p];
            }
            depth[i] = steps;
        }
        for e in &input.edges {
            for id in [&e.from, &e.to] {
                let &i = index
                    .get(id)
                    .ok_or_else(|| LayoutError::UnknownBox(id.clone()))?;
                if is_group[i] {
                    return Err(LayoutError::EdgeOnGroup(id.clone()));
                }
            }
        }
        Ok(Self {
            index,
            parent,
            depth,
            is_group,
        })
    }

    /// Whether `ancestor` is above `of`.
    fn is_ancestor(&self, ancestor: usize, of: usize) -> bool {
        let mut at = self.parent[of];
        while let Some(p) = at {
            if p == ancestor {
                return true;
            }
            at = self.parent[p];
        }
        false
    }
}

impl LayoutEngine for DugongEngine {
    fn layout(&self, input: &LayoutInput) -> Result<LayoutOutput, LayoutError> {
        let checked = Checked::new(input)?;
        let vertical = matches!(input.direction, Direction::Down);

        let mut graph: Graph<NodeLabel, EdgeLabel, GraphLabel> = Graph::new(GraphOptions {
            multigraph: true,
            compound: true,
            directed: true,
        });
        graph.set_graph(GraphLabel {
            rankdir: if vertical { RankDir::TB } else { RankDir::LR },
            nodesep: input.nodesep.max(0.0),
            ranksep: input.ranksep.max(0.0),
            ..GraphLabel::default()
        });
        for b in &input.boxes {
            graph.set_node(
                b.id.clone(),
                NodeLabel {
                    width: b.width,
                    height: b.height,
                    ..NodeLabel::default()
                },
            );
        }
        for b in &input.boxes {
            if let Some(parent) = &b.parent {
                graph.set_parent(b.id.clone(), parent.clone());
            }
        }
        for (i, e) in input.edges.iter().enumerate() {
            graph.set_edge_named(
                e.from.clone(),
                e.to.clone(),
                Some(format!("e{i}")),
                Some(EdgeLabel {
                    weight: 1.0,
                    ..EdgeLabel::default()
                }),
            );
        }

        dugong::layout_dagreish(&mut graph);

        // Rectangles, from the engine's centers.
        let mut rects: Vec<Rect> = Vec::with_capacity(input.boxes.len());
        for b in &input.boxes {
            let (cx, cy, w, h) = match graph.node(&b.id) {
                Some(n) => (n.x.unwrap_or(0.0), n.y.unwrap_or(0.0), n.width, n.height),
                None => (0.0, 0.0, b.width, b.height),
            };
            rects.push(Rect {
                x: cx - w / 2.0,
                y: cy - h / 2.0,
                width: w,
                height: h,
            });
        }

        // Interior points of every edge, from the engine: all but its first and last point.
        let interiors: Vec<Vec<Point>> = input
            .edges
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let name = format!("e{i}");
                let points = graph
                    .edge(&e.from, &e.to, Some(&name))
                    .map(|l| l.points.as_slice())
                    .unwrap_or(&[]);
                if points.len() > 2 {
                    points[1..points.len() - 1]
                        .iter()
                        .map(|p| Point::new(p.x, p.y))
                        .collect()
                } else {
                    Vec::new()
                }
            })
            .collect();

        // Pins, outermost first, so a pinned child inside a pinned group wins.
        let mut order: Vec<usize> = (0..input.boxes.len()).collect();
        order.sort_by_key(|&i| (checked.depth[i], i));
        for &i in &order {
            let Some(pin) = input.boxes[i].pinned else {
                continue;
            };
            let (dx, dy) = (pin.x - rects[i].x, pin.y - rects[i].y);
            rects[i].x = pin.x;
            rects[i].y = pin.y;
            if checked.is_group[i] {
                for j in 0..rects.len() {
                    if checked.is_ancestor(i, j) && input.boxes[j].pinned.is_none() {
                        rects[j].x += dx;
                        rects[j].y += dy;
                    }
                }
            }
        }

        // Every group holds its children, innermost first.
        for &i in order.iter().rev() {
            if !checked.is_group[i] {
                continue;
            }
            let mut grown = rects[i];
            for j in 0..rects.len() {
                if checked.parent[j] == Some(i) {
                    let c = rects[j];
                    let left = grown.x.min(c.x - GROUP_PADDING);
                    let top = grown.y.min(c.y - GROUP_PADDING);
                    let right = grown.right().max(c.right() + GROUP_PADDING);
                    let bottom = grown.bottom().max(c.bottom() + GROUP_PADDING);
                    grown = Rect {
                        x: left,
                        y: top,
                        width: right - left,
                        height: bottom - top,
                    };
                }
            }
            rects[i] = grown;
        }

        let edges = input
            .edges
            .iter()
            .zip(&interiors)
            .map(|(e, interior)| {
                let from = rects[checked.index[&e.from]];
                let to = rects[checked.index[&e.to]];
                route(from, to, interior, e.from == e.to, vertical)
            })
            .collect();

        let boxes = input
            .boxes
            .iter()
            .zip(&rects)
            .map(|(b, r)| (b.id.clone(), *r))
            .collect();
        Ok(LayoutOutput { boxes, edges })
    }
}

/// The points of one arrow: on the facing side of `from`, the engine's interior points, on the
/// facing side of `to`, with every segment made horizontal or vertical.
fn route(from: Rect, to: Rect, interior: &[Point], is_loop: bool, vertical: bool) -> Vec<Point> {
    let direction = if vertical {
        Direction::Down
    } else {
        Direction::Right
    };
    if is_loop {
        let (c, r) = (from.center(), from);
        let points = if vertical {
            vec![
                Point::new(c.x - r.width / 4.0, r.bottom()),
                Point::new(c.x - r.width / 4.0, r.bottom() + LOOP_REACH),
                Point::new(c.x + r.width / 4.0, r.bottom() + LOOP_REACH),
                Point::new(c.x + r.width / 4.0, r.bottom()),
            ]
        } else {
            vec![
                Point::new(r.right(), c.y - r.height / 4.0),
                Point::new(r.right() + LOOP_REACH, c.y - r.height / 4.0),
                Point::new(r.right() + LOOP_REACH, c.y + r.height / 4.0),
                Point::new(r.right(), c.y + r.height / 4.0),
            ]
        };
        return step_path(&points, &direction);
    }
    let toward_start = interior.first().copied().unwrap_or(to.center());
    let toward_end = interior.last().copied().unwrap_or(from.center());
    let mut points = Vec::with_capacity(interior.len() + 2);
    points.push(side_point(from, toward_start, vertical));
    points.extend_from_slice(interior);
    points.push(side_point(to, toward_end, vertical));
    step_path(&points, &direction)
}

/// The middle of the side of `rect` that faces `toward`: left or right when laying out left to
/// right, top or bottom when laying out top to bottom.
fn side_point(rect: Rect, toward: Point, vertical: bool) -> Point {
    let c = rect.center();
    if vertical {
        Point::new(
            c.x,
            if toward.y >= c.y {
                rect.bottom()
            } else {
                rect.y
            },
        )
    } else {
        Point::new(
            if toward.x >= c.x {
                rect.right()
            } else {
                rect.x
            },
            c.y,
        )
    }
}

/// Step interpolation: between two consecutive points that differ in both coordinates, a
/// horizontal, a vertical and a horizontal segment when the direction is `Right` (any
/// direction but `Down`), a vertical, a horizontal and a vertical one when it is `Down`. Every
/// segment of the result is horizontal or vertical, and the given points are all kept.
pub fn step_path(points: &[Point], direction: &Direction) -> Vec<Point> {
    let vertical = matches!(direction, Direction::Down);
    let mut out: Vec<Point> = Vec::with_capacity(points.len() * 3);
    for &p in points {
        if let Some(&last) = out.last() {
            if last == p {
                continue;
            }
            if last.x != p.x && last.y != p.y {
                if vertical {
                    let mid = (last.y + p.y) / 2.0;
                    out.push(Point::new(last.x, mid));
                    out.push(Point::new(p.x, mid));
                } else {
                    let mid = (last.x + p.x) / 2.0;
                    out.push(Point::new(mid, last.y));
                    out.push(Point::new(mid, p.y));
                }
            }
        }
        out.push(p);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chain(direction: Direction) -> LayoutInput {
        let ids = ["a", "b", "c", "d", "e"];
        LayoutInput {
            boxes: ids
                .iter()
                .map(|id| LayoutBox::new(*id, 80.0, 40.0))
                .collect(),
            edges: ids
                .windows(2)
                .map(|w| LayoutEdge::new(w[0], w[1]))
                .collect(),
            direction,
            nodesep: 20.0,
            ranksep: 40.0,
        }
    }

    fn run(input: &LayoutInput) -> LayoutOutput {
        DugongEngine.layout(input).expect("layout")
    }

    fn is_orthogonal(points: &[Point]) -> bool {
        points
            .windows(2)
            .all(|w| w[0].x == w[1].x || w[0].y == w[1].y)
    }

    #[test]
    fn chain_goes_left_to_right() {
        let out = run(&chain(Direction::Right));
        let xs: Vec<f64> = ["a", "b", "c", "d", "e"]
            .iter()
            .map(|id| out.boxes[*id].x)
            .collect();
        assert!(xs.windows(2).all(|w| w[0] < w[1]), "{xs:?}");
    }

    #[test]
    fn chain_goes_top_to_bottom() {
        let out = run(&chain(Direction::Down));
        let ys: Vec<f64> = ["a", "b", "c", "d", "e"]
            .iter()
            .map(|id| out.boxes[*id].y)
            .collect();
        assert!(ys.windows(2).all(|w| w[0] < w[1]), "{ys:?}");
    }

    #[test]
    fn pinned_box_stays_and_its_edges_end_on_its_side() {
        let mut input = chain(Direction::Right);
        input.boxes[2].pinned = Some(Point::new(500.0, 300.0));
        let out = run(&input);
        let c = out.boxes["c"];
        assert_eq!((c.x, c.y), (500.0, 300.0));
        let into = out.edges[1].last().copied().expect("point");
        assert!(into.x == c.x || into.x == c.right());
        assert!(into.y >= c.y && into.y <= c.bottom());
        let from = out.edges[2].first().copied().expect("point");
        assert!(from.x == c.right() || from.x == c.x);
        assert!(from.y >= c.y && from.y <= c.bottom());
        for edge in &out.edges {
            assert!(is_orthogonal(edge), "{edge:?}");
        }
    }

    #[test]
    fn children_sit_inside_their_parent() {
        let mut input = chain(Direction::Right);
        input.boxes.push(LayoutBox::new("g", 0.0, 0.0));
        input.boxes[1].parent = Some("g".to_string());
        input.boxes[2].parent = Some("g".to_string());
        let out = run(&input);
        let g = out.boxes["g"];
        for id in ["b", "c"] {
            assert!(
                g.contains(&out.boxes[id]),
                "{id}: {g:?} {:?}",
                out.boxes[id]
            );
        }
        // A pinned child far away still ends up inside.
        input.boxes[2].pinned = Some(Point::new(900.0, 900.0));
        let out = run(&input);
        let g = out.boxes["g"];
        for id in ["b", "c"] {
            assert!(
                g.contains(&out.boxes[id]),
                "{id}: {g:?} {:?}",
                out.boxes[id]
            );
        }
    }

    #[test]
    fn step_path_segments_are_horizontal_or_vertical() {
        let points = [
            Point::new(0.0, 0.0),
            Point::new(10.0, 7.0),
            Point::new(10.0, 20.0),
            Point::new(-4.0, 33.0),
        ];
        for direction in [Direction::Right, Direction::Down] {
            let path = step_path(&points, &direction);
            assert!(is_orthogonal(&path), "{path:?}");
            assert_eq!(path.first(), points.first());
            assert_eq!(path.last(), points.last());
        }
    }

    #[test]
    fn same_input_same_output() {
        let mut input = chain(Direction::Right);
        input.boxes.push(LayoutBox::new("g", 0.0, 0.0));
        input.boxes[1].parent = Some("g".to_string());
        input.edges.push(LayoutEdge::new("a", "d"));
        input.boxes[3].pinned = Some(Point::new(10.0, 10.0));
        assert_eq!(run(&input), run(&input));
    }

    #[test]
    fn bad_input_is_an_error() {
        let mut input = chain(Direction::Right);
        input.edges.push(LayoutEdge::new("a", "zzz"));
        assert_eq!(
            DugongEngine.layout(&input),
            Err(LayoutError::UnknownBox("zzz".to_string()))
        );
        let mut input = chain(Direction::Right);
        input.boxes[0].parent = Some("b".to_string());
        input.boxes[1].parent = Some("a".to_string());
        assert!(matches!(
            DugongEngine.layout(&input),
            Err(LayoutError::ParentCycle(_))
        ));
    }
}
