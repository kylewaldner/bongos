//! Outline of a freeform diagram: a Markdown text that lists every box, arrow, group and note, in
//! the order the arrows flow, so a person or an agent can read the sketch without the canvas.
//! Positions appear only as approximate hints. The text is deterministic: the same input gives
//! the same bytes.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use crate::format::{Diagram, Edge, EdgeStyle, Node, NodeRole, NodeType};

/// A note on a box, as the outline lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineNote {
    /// What the note is anchored to: a box id.
    pub anchor: String,
    /// The text of the note.
    pub text: String,
}

/// The Markdown outline of a diagram. `canvas_path` is the path of the diagram file (the model does
/// not hold it) and `notes` are the notes of its boxes.
pub fn render(diagram: &Diagram, canvas_path: &str, notes: &[OutlineNote]) -> String {
    let title = diagram
        .bongos
        .as_ref()
        .and_then(|meta| meta.title.as_deref())
        .filter(|title| !title.is_empty())
        .unwrap_or("Untitled");
    let kind = if diagram.is_freeform() {
        "freeform"
    } else {
        "not freeform"
    };
    let mut out = format!("# Outline: {title}\n\n- Kind: {kind}\n- Canvas: {canvas_path}\n");
    out.push_str("- Positions are approximate hints, not exact.\n");
    out.push_str(&sections(&diagram.nodes, &diagram.edges, notes));
    out
}

/// The sections of an outline (boxes, arrows, groups, notes, decisions) for these nodes and edges.
pub(crate) fn sections(nodes: &[Node], edges: &[Edge], notes: &[OutlineNote]) -> String {
    let order = flow_order(nodes, edges);
    let rank: BTreeMap<&str, usize> = order
        .iter()
        .enumerate()
        .map(|(rank, node)| (node.id.as_str(), rank))
        .collect();
    let by_id: BTreeMap<&str, &Node> = nodes.iter().map(|node| (node.id.as_str(), node)).collect();
    let boxes: Vec<&Node> = order
        .iter()
        .copied()
        .filter(|node| node.node_type != NodeType::Group)
        .collect();
    let groups: Vec<&Node> = order
        .iter()
        .copied()
        .filter(|node| node.node_type == NodeType::Group)
        .collect();
    let rank_of = |id: &str| rank.get(id).copied().unwrap_or(usize::MAX);
    let mut arrows: Vec<&Edge> = edges.iter().collect();
    arrows.sort_by(|a, b| {
        (rank_of(&a.from_node), rank_of(&a.to_node), &a.id).cmp(&(
            rank_of(&b.from_node),
            rank_of(&b.to_node),
            &b.id,
        ))
    });

    let mut out = String::from("\n## Boxes\n\n");
    if boxes.is_empty() {
        out.push_str("None.\n");
    }
    for node in &boxes {
        out.push_str(&box_line(node, &by_id));
        out.push('\n');
    }

    out.push_str("\n## Arrows\n\n");
    if arrows.is_empty() {
        out.push_str("None.\n");
    }
    for edge in &arrows {
        let label = match edge.label_text() {
            "" => String::new(),
            text => format!(" \"{}\"", one_line(text)),
        };
        out.push_str(&format!(
            "- {}: {} -> {}{label} ({})\n",
            edge.id,
            edge.from_node,
            edge.to_node,
            style_word(edge)
        ));
    }

    out.push_str("\n## Groups\n\n");
    if groups.is_empty() {
        out.push_str("None.\n");
    }
    for group in &groups {
        let members: Vec<&str> = order
            .iter()
            .filter(|node| parent_of(node) == Some(group.id.as_str()))
            .map(|node| node.id.as_str())
            .collect();
        let members = if members.is_empty() {
            "no members".to_string()
        } else {
            members.join(", ")
        };
        out.push_str(&format!(
            "- {} \"{}\": {members}\n",
            group.id,
            one_line(&group.title())
        ));
    }

    out.push_str("\n## Notes\n\n");
    if notes.is_empty() {
        out.push_str("None.\n");
    }
    for note in notes {
        let mut lines = note.text.lines();
        out.push_str(&format!(
            "- on {}: {}\n",
            note.anchor,
            lines.next().unwrap_or("")
        ));
        for line in lines {
            out.push_str(&format!("  {line}\n"));
        }
    }

    let mut decisions = Vec::new();
    for node in &boxes {
        if !matches!(role_of(node), None | Some(NodeRole::Box)) {
            continue;
        }
        if node.title().is_empty() {
            decisions.push(format!("- Box {} has no title.\n", node.id));
        }
        if kind_of(node).is_none() {
            decisions.push(format!("- Box {} has no kind.\n", node.id));
        }
    }
    for edge in &arrows {
        if edge.label_text().is_empty() {
            decisions.push(format!("- Arrow {} has no label.\n", edge.id));
        }
    }
    if !decisions.is_empty() {
        out.push_str("\n## Needs a decision\n\n");
        for line in decisions {
            out.push_str(&line);
        }
    }
    out
}

fn role_of(node: &Node) -> Option<&NodeRole> {
    node.bongos.as_ref().and_then(|meta| meta.role.as_ref())
}

fn kind_of(node: &Node) -> Option<&str> {
    node.bongos
        .as_ref()
        .and_then(|meta| meta.kind.as_ref())
        .map(|kind| kind.as_str())
}

fn parent_of(node: &Node) -> Option<&str> {
    node.bongos.as_ref().and_then(|meta| meta.parent.as_deref())
}

/// The arrow style as a word: solid (call or no style), dashed (async), dotted (data).
fn style_word(edge: &Edge) -> String {
    match edge.bongos.as_ref().and_then(|meta| meta.style.as_ref()) {
        None | Some(EdgeStyle::Call) => "solid".to_string(),
        Some(EdgeStyle::Async) => "dashed".to_string(),
        Some(EdgeStyle::Data) => "dotted".to_string(),
        Some(EdgeStyle::Other(other)) => other.clone(),
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn box_line(node: &Node, by_id: &BTreeMap<&str, &Node>) -> String {
    let mut line = format!("- {} \"{}\"", node.id, one_line(&node.title()));
    let mut details = Vec::new();
    if let Some(kind) = kind_of(node) {
        details.push(format!("kind: {kind}"));
    }
    if let Some(role) = role_of(node).filter(|role| **role != NodeRole::Box) {
        details.push(format!("role: {}", role.as_str()));
    }
    if let Some(parent) = parent_of(node) {
        let name = by_id.get(parent).map(|group| one_line(&group.title()));
        details.push(match name {
            Some(name) if !name.is_empty() => format!("group: {parent} \"{name}\""),
            _ => format!("group: {parent}"),
        });
    }
    if let Some(meta) = node.bongos.as_ref() {
        if let Some(code) = &meta.code {
            let symbol = code
                .symbol
                .as_deref()
                .map(|symbol| format!(" {symbol}"))
                .unwrap_or_default();
            details.push(format!(
                "code: {}:{}-{}{symbol}",
                code.path, code.start_line, code.end_line
            ));
        }
        if meta.bound_by.as_deref() == Some("agent") {
            details.push("bound by agent".to_string());
        }
    }
    if !details.is_empty() {
        line.push_str(&format!(" ({})", details.join(", ")));
    }
    line.push_str(&format!(
        " near {},{} (approximate)",
        node.x().round() as i64,
        node.y().round() as i64
    ));
    line
}

fn position_order(a: &Node, b: &Node) -> Ordering {
    a.y()
        .total_cmp(&b.y())
        .then(a.x().total_cmp(&b.x()))
        .then_with(|| a.id.cmp(&b.id))
}

/// The nodes in the order the arrows flow: a node comes after the nodes with arrows into it;
/// ties go by position (top to bottom, left to right), then id. In a cycle the first node by
/// position is taken to break it.
fn flow_order<'a>(nodes: &'a [Node], edges: &[Edge]) -> Vec<&'a Node> {
    let mut sorted: Vec<&Node> = nodes.iter().collect();
    sorted.sort_by(|a, b| position_order(a, b));
    let known: BTreeSet<&str> = sorted.iter().map(|node| node.id.as_str()).collect();
    let mut incoming: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for edge in edges {
        let (from, to) = (edge.from_node.as_str(), edge.to_node.as_str());
        if from != to && known.contains(from) && known.contains(to) {
            incoming.entry(to).or_default().insert(from);
        }
    }
    let mut placed: BTreeSet<&str> = BTreeSet::new();
    let mut order = Vec::with_capacity(sorted.len());
    while order.len() < sorted.len() {
        let next = sorted
            .iter()
            .find(|node| {
                !placed.contains(node.id.as_str())
                    && incoming
                        .get(node.id.as_str())
                        .is_none_or(|from| from.iter().all(|id| placed.contains(id)))
            })
            .or_else(|| {
                sorted
                    .iter()
                    .find(|node| !placed.contains(node.id.as_str()))
            });
        let Some(node) = next else { break };
        placed.insert(node.id.as_str());
        order.push(*node);
    }
    order
}

#[cfg(test)]
#[path = "outline_tests.rs"]
pub(crate) mod tests;
