//! Copy and paste of a part of a diagram: the selected boxes, the arrows among them and the
//! members of copied groups, as a [`Fragment`] that can be pasted into any diagram with fresh ids.
//! Pure data; the app turns a pasted fragment into edits.

use std::collections::BTreeSet;

use serde_json::Number;

use crate::format::{Diagram, Edge, Node};
use crate::geometry::GRID_SIZE;
use crate::outline;

/// A part of a diagram: boxes (sticky notes and groups included) and the arrows among them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fragment {
    /// The boxes, in the order of the diagram they came from.
    pub nodes: Vec<Node>,
    /// The arrows whose two ends are both in `nodes`.
    pub edges: Vec<Edge>,
}

/// Which paste of a fragment this is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Paste {
    /// How many times the fragment was pasted before, plus one for the first paste. Positions
    /// move by one grid step right and down per repeat; 0 leaves them where they were.
    pub repeat: u32,
}

/// The selected boxes (an id the diagram does not hold is ignored), the members of the selected
/// groups (found through their `parent`, at any depth) and the arrows with both ends among them.
/// A box whose group is not kept loses its `parent`.
pub fn extract(diagram: &Diagram, ids: &[String]) -> Fragment {
    let mut keep: BTreeSet<&str> = diagram
        .nodes
        .iter()
        .map(|node| node.id.as_str())
        .filter(|id| ids.iter().any(|selected| selected == id))
        .collect();
    loop {
        let before = keep.len();
        for node in &diagram.nodes {
            if parent(node).is_some_and(|parent| keep.contains(parent)) {
                keep.insert(node.id.as_str());
            }
        }
        if keep.len() == before {
            break;
        }
    }
    let nodes = diagram
        .nodes
        .iter()
        .filter(|node| keep.contains(node.id.as_str()))
        .cloned()
        .map(|mut node| {
            if parent(&node).is_some_and(|parent| !keep.contains(parent)) {
                if let Some(meta) = node.bongos.as_mut() {
                    meta.parent = None;
                }
            }
            node
        })
        .collect();
    let edges = diagram
        .edges
        .iter()
        .filter(|edge| {
            keep.contains(edge.from_node.as_str()) && keep.contains(edge.to_node.as_str())
        })
        .cloned()
        .collect();
    Fragment { nodes, edges }
}

/// The fragment as new content for `diagram`. Every box and arrow gets an id the diagram does not
/// hold and no other pasted item holds: the old id when `paste.repeat` is 0 and it is free, else
/// the old id with `-<n>` after it, for the smallest `n` at least `paste.repeat` (and 1) that is
/// free. Arrows point at the new box ids, `parent` follows the renamed groups, and positions move
/// by `paste.repeat` grid steps right and down. The diagram is not changed.
pub fn paste(fragment: &Fragment, diagram: &Diagram, paste: Paste) -> Fragment {
    let mut used: BTreeSet<String> = diagram
        .nodes
        .iter()
        .map(|node| node.id.clone())
        .chain(diagram.edges.iter().map(|edge| edge.id.clone()))
        .collect();
    let mut fresh = |old: &str| -> String {
        let mut id = old.to_string();
        let mut n = paste.repeat.max(1);
        while paste.repeat > 0 && id == old || used.contains(&id) {
            id = format!("{old}-{n}");
            n += 1;
        }
        used.insert(id.clone());
        id
    };
    let renames: Vec<(String, String)> = fragment
        .nodes
        .iter()
        .map(|node| (node.id.clone(), fresh(&node.id)))
        .collect();
    let new_id = |old: &str| -> Option<&str> {
        renames
            .iter()
            .find(|(from, _)| from == old)
            .map(|(_, to)| to.as_str())
    };
    let step = i64::from(paste.repeat) * GRID_SIZE as i64;
    let nodes = fragment
        .nodes
        .iter()
        .map(|node| {
            let mut node = node.clone();
            node.id = new_id(&node.id).unwrap_or(&node.id).to_string();
            node.x = shifted(&node.x, step);
            node.y = shifted(&node.y, step);
            if let Some(meta) = node.bongos.as_mut() {
                meta.parent = meta.parent.as_deref().and_then(new_id).map(str::to_string);
            }
            node
        })
        .collect();
    let edges = fragment
        .edges
        .iter()
        .filter_map(|edge| {
            let from = new_id(&edge.from_node)?.to_string();
            let to = new_id(&edge.to_node)?.to_string();
            let mut edge = edge.clone();
            edge.id = fresh(&edge.id);
            edge.from_node = from;
            edge.to_node = to;
            Some(edge)
        })
        .collect();
    Fragment { nodes, edges }
}

/// The outline text of a fragment (boxes, arrows, groups and decisions), for the kill ring.
pub fn outline_of(fragment: &Fragment) -> String {
    let mut out = format!(
        "# Outline: copied fragment\n\n- {} boxes, {} arrows. Positions are approximate hints, not exact.\n",
        fragment.nodes.len(),
        fragment.edges.len()
    );
    out.push_str(&outline::sections(&fragment.nodes, &fragment.edges, &[]));
    out
}

fn parent(node: &Node) -> Option<&str> {
    node.bongos.as_ref().and_then(|meta| meta.parent.as_deref())
}

/// The number moved by `by`; a fraction stays a fraction.
fn shifted(number: &Number, by: i64) -> Number {
    if let Some(whole) = number.as_i64() {
        return Number::from(whole + by);
    }
    number
        .as_f64()
        .and_then(|value| Number::from_f64(value + by as f64))
        .unwrap_or_else(|| number.clone())
}

#[cfg(test)]
#[path = "clip_tests.rs"]
mod tests;
