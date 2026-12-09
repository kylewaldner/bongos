//! Running the layout on a diagram: boxes and arrows go to the layout engine and the places it
//! chose are written back into the boxes. Pinned boxes keep their stored top-left corner.

use bongos_diagram_model::layout::{
    DugongEngine, LayoutBox, LayoutEdge, LayoutEngine, LayoutError, LayoutInput, Point,
};
use bongos_diagram_model::{Diagram, Direction};
use gpui::App;
use serde_json::Number;

/// The room between boxes of one rank and between ranks.
const SEPARATION: f64 = 50.0;

fn number(value: f64) -> Number {
    Number::from(value.round() as i64)
}

/// Lays `diagram` out and sets the place and size of every box. The direction is the diagram's
/// own, `Right` when it has none.
pub fn apply(diagram: &mut Diagram) -> Result<(), LayoutError> {
    let direction = diagram
        .bongos
        .as_ref()
        .and_then(|meta| meta.direction.clone())
        .unwrap_or(Direction::Right);
    let boxes = diagram
        .nodes
        .iter()
        .map(|node| {
            let meta = node.bongos.as_ref();
            let pinned = meta.filter(|meta| meta.is_pinned()).map(|_| {
                Point::new(
                    node.x.as_f64().unwrap_or(0.0),
                    node.y.as_f64().unwrap_or(0.0),
                )
            });
            LayoutBox {
                id: node.id.clone(),
                width: node.width.as_f64().unwrap_or(0.0),
                height: node.height.as_f64().unwrap_or(0.0),
                parent: meta.and_then(|meta| meta.parent.clone()),
                pinned,
            }
        })
        .collect();
    let edges = diagram
        .edges
        .iter()
        .map(|edge| LayoutEdge::new(edge.from_node.clone(), edge.to_node.clone()))
        .collect();
    let output = DugongEngine.layout(&LayoutInput {
        boxes,
        edges,
        direction,
        nodesep: SEPARATION,
        ranksep: SEPARATION,
    })?;
    for node in &mut diagram.nodes {
        if let Some(rect) = output.boxes.get(&node.id) {
            node.x = number(rect.x);
            node.y = number(rect.y);
            node.width = number(rect.width);
            node.height = number(rect.height);
        }
    }
    Ok(())
}

/// Registers this part of diagrams.
pub fn register(_cx: &mut App) {}
