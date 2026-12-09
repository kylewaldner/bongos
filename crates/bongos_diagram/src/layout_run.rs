//! Laying out a diagram with the engine: [`layout_edits`] turns a diagram into the edits that put
//! every box where the [`DugongEngine`] places it. A pinned box (`bongos.pinned`, which a nudge
//! sets) stays where it is unless the pins are cleared, and then the edits unpin it too. All the
//! edits of one layout go into one write.
//!
//! The engine refuses an arrow that starts or ends at a group box and a parent that is not a box;
//! such arrows are left out of the layout and such parents are ignored, so most diagrams lay out.
//! Parents that lead back to their box are an error.

use std::collections::HashSet;

use bongos_diagram_model::layout::{
    DugongEngine, LayoutBox, LayoutEdge, LayoutEngine, LayoutError, LayoutInput, Point,
};
use bongos_diagram_model::{Diagram, Direction, Node};
use gpui::App;

use crate::store::edit::DiagramEdit;

/// The space between boxes of one rank.
pub const NODESEP: f64 = 40.0;
/// The space between ranks.
pub const RANKSEP: f64 = 80.0;

/// The direction `diagram` flows in: `Right` unless it says `Down`.
pub fn direction_of(diagram: &Diagram) -> Direction {
    match diagram
        .bongos
        .as_ref()
        .and_then(|meta| meta.direction.as_ref())
    {
        Some(Direction::Down) => Direction::Down,
        _ => Direction::Right,
    }
}

/// The other direction: `Down` for `Right`, `Right` for `Down`.
pub fn flipped(direction: &Direction) -> Direction {
    match direction {
        Direction::Down => Direction::Right,
        _ => Direction::Down,
    }
}

fn is_pinned(node: &Node) -> bool {
    node.bongos.as_ref().is_some_and(|meta| meta.is_pinned())
}

/// What the engine is given for `diagram` flowing in `direction`. With `clear_pins` no box is
/// pinned.
pub fn layout_input(diagram: &Diagram, direction: Direction, clear_pins: bool) -> LayoutInput {
    let ids: HashSet<&str> = diagram.nodes.iter().map(|node| node.id.as_str()).collect();
    let parent = |node: &Node| {
        node.bongos
            .as_ref()
            .and_then(|meta| meta.parent.clone())
            .filter(|parent| *parent != node.id && ids.contains(parent.as_str()))
    };
    let groups: HashSet<String> = diagram.nodes.iter().filter_map(parent).collect();
    let boxes = diagram
        .nodes
        .iter()
        .map(|node| LayoutBox {
            id: node.id.clone(),
            width: node.width().max(0.0),
            height: node.height().max(0.0),
            parent: parent(node),
            pinned: (!clear_pins && is_pinned(node)).then(|| Point::new(node.x(), node.y())),
        })
        .collect();
    let edges = diagram
        .edges
        .iter()
        .filter(|edge| {
            [&edge.from_node, &edge.to_node]
                .into_iter()
                .all(|end| ids.contains(end.as_str()) && !groups.contains(end))
        })
        .map(|edge| LayoutEdge::new(edge.from_node.clone(), edge.to_node.clone()))
        .collect();
    LayoutInput {
        boxes,
        edges,
        direction,
        nodesep: NODESEP,
        ranksep: RANKSEP,
    }
}

/// The edits that lay `diagram` out flowing in `direction`: a [`DiagramEdit::Place`] for every
/// box, and with `clear_pins` a [`DiagramEdit::SetPinned`] that unpins every pinned box first.
pub fn layout_edits(
    diagram: &Diagram,
    direction: Direction,
    clear_pins: bool,
) -> Result<Vec<DiagramEdit>, LayoutError> {
    let output = DugongEngine.layout(&layout_input(diagram, direction, clear_pins))?;
    let mut edits = Vec::with_capacity(diagram.nodes.len() + 1);
    for node in &diagram.nodes {
        if clear_pins && is_pinned(node) {
            edits.push(DiagramEdit::SetPinned {
                id: node.id.clone(),
                pinned: false,
            });
        }
        let Some(rect) = output.boxes.get(&node.id) else {
            continue;
        };
        edits.push(DiagramEdit::Place {
            id: node.id.clone(),
            x: rect.x.round() as i64,
            y: rect.y.round() as i64,
            width: rect.width.round() as i64,
            height: rect.height.round() as i64,
        });
    }
    Ok(edits)
}

/// Lays `diagram` out in its own direction and writes the place and size of every box back into
/// it. Pinned boxes keep their stored corner.
pub fn apply(diagram: &mut Diagram) -> Result<(), LayoutError> {
    let direction = direction_of(diagram);
    let output = DugongEngine.layout(&layout_input(diagram, direction, false))?;
    for node in &mut diagram.nodes {
        if let Some(rect) = output.boxes.get(&node.id) {
            node.x = serde_json::Number::from(rect.x.round() as i64);
            node.y = serde_json::Number::from(rect.y.round() as i64);
            node.width = serde_json::Number::from(rect.width.round() as i64);
            node.height = serde_json::Number::from(rect.height.round() as i64);
        }
    }
    Ok(())
}

/// Registers this part of diagrams.
pub fn register(_cx: &mut App) {}
