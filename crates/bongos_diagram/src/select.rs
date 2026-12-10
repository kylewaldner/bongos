//! Selecting boxes on the canvas, as pure functions over a [`Diagram`]: where each selection command
//! goes from the selected box (through [`bongos_diagram_model::nav`]), which arrows `f` and `B` can
//! follow, the edits of expand and collapse, the diagram as shown with boxes moved over the file,
//! and what the popover of a clicked box says. The tab ([`crate::view::DiagramView`]) holds the
//! selection and runs these.

use std::collections::{HashMap, HashSet};

use bongos_diagram_model::nav::{self, NavDirection};
use bongos_diagram_model::{Diagram, Node, NodeMeta};
use serde_json::Number;

use crate::store::edit::DiagramEdit;

/// A selection command that moves from one box to another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    /// The next box in reading order (Tab).
    Next,
    /// The previous box in reading order (Shift-Tab).
    Previous,
    /// The nearest box in a direction (the arrows).
    Toward(NavDirection),
    /// The group the box is in (`^`).
    Parent,
    /// The first box in the group (`v`).
    FirstChild,
}

/// Where `step` goes from `current` in `diagram`; `None` when it goes nowhere. Next and Previous
/// start from the first or last box when nothing is selected; the others need a selected box.
pub fn step(diagram: &Diagram, current: Option<&str>, step: Move) -> Option<String> {
    match step {
        Move::Next => nav::next_in_reading_order(diagram, current),
        Move::Previous => nav::prev_in_reading_order(diagram, current),
        Move::Toward(direction) => nav::nearest_in_direction(diagram, current?, direction),
        Move::Parent => nav::parent(diagram, current?),
        Move::FirstChild => nav::first_child(diagram, current?),
    }
}

/// An arrow `f` or `B` can follow: the arrow, the box at its other end, and how a pick lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EdgeChoice {
    pub edge: String,
    pub target: String,
    pub label: String,
}

/// Where following an arrow out of or into a box leads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Follow {
    /// The box has no such arrow to a visible box.
    Nowhere,
    /// Exactly one: its other end.
    One(String),
    /// Several, for the person to pick from, in the order of the file.
    Several(Vec<EdgeChoice>),
}

fn node_of<'a>(diagram: &'a Diagram, id: &str) -> Option<&'a Node> {
    diagram.nodes.iter().find(|node| node.id == id)
}

/// The title of the box `id`, or its id when it has none.
pub fn title_of(diagram: &Diagram, id: &str) -> String {
    node_of(diagram, id)
        .map(Node::title)
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| id.to_string())
}

/// The arrows leaving (`out`) or entering the box `from` that lead to a visible box.
pub fn follow(diagram: &Diagram, from: &str, out: bool) -> Follow {
    let edges = if out {
        nav::edges_out(diagram, from)
    } else {
        nav::edges_in(diagram, from)
    };
    let mut choices: Vec<EdgeChoice> = edges
        .into_iter()
        .map(|edge| {
            let target = if out { &edge.to_node } else { &edge.from_node };
            let arrow = if out { "→" } else { "←" };
            let mut label = format!("{arrow} {}", title_of(diagram, target));
            if !edge.label_text().is_empty() {
                label.push_str(&format!("  ({})", edge.label_text()));
            }
            EdgeChoice {
                edge: edge.id.clone(),
                target: target.clone(),
                label,
            }
        })
        .collect();
    match choices.len() {
        0 => Follow::Nowhere,
        1 => Follow::One(choices.remove(0).target),
        _ => Follow::Several(choices),
    }
}

/// Whether some box of `diagram` is in the group `id`.
pub fn has_children(diagram: &Diagram, id: &str) -> bool {
    diagram.nodes.iter().any(|node| {
        node.id != id && node.bongos.as_ref().and_then(|meta| meta.parent.as_deref()) == Some(id)
    })
}

fn is_collapsed(node: &Node) -> bool {
    node.bongos.as_ref().is_some_and(NodeMeta::is_collapsed)
}

/// The edit that collapses (or expands) the box `id`; none when it holds no box or already is so.
pub fn collapse_edits(diagram: &Diagram, id: &str, collapsed: bool) -> Vec<DiagramEdit> {
    match node_of(diagram, id) {
        Some(node) if has_children(diagram, id) && is_collapsed(node) != collapsed => {
            vec![DiagramEdit::SetCollapsed {
                id: id.to_string(),
                collapsed,
            }]
        }
        _ => Vec::new(),
    }
}

/// The edits that collapse (or expand) every group of `diagram` that is not so yet.
pub fn collapse_all_edits(diagram: &Diagram, collapsed: bool) -> Vec<DiagramEdit> {
    diagram
        .nodes
        .iter()
        .flat_map(|node| collapse_edits(diagram, &node.id, collapsed))
        .collect()
}

/// The ids of the boxes of `diagram` that show: none of their groups is collapsed.
pub fn visible_ids(diagram: &Diagram) -> HashSet<String> {
    nav::reading_order(diagram).into_iter().collect()
}

/// `id` when it shows, else the nearest group around it that shows; `None` when the box is gone.
pub fn shown_or_group(diagram: &Diagram, id: &str) -> Option<String> {
    let visible = visible_ids(diagram);
    let mut current = id.to_string();
    let mut seen = HashSet::new();
    loop {
        if visible.contains(&current) {
            return Some(current);
        }
        if !seen.insert(current.clone()) {
            return None;
        }
        current = nav::parent(diagram, &current)?;
    }
}

/// Where a box is shown instead of where the file has it: its top-left corner.
pub type Placed = HashMap<String, (f64, f64)>;

fn number(value: f64) -> Number {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        (value as i64).into()
    } else {
        Number::from_f64(value).unwrap_or_else(|| 0.into())
    }
}

/// `diagram` with each box of `placed` moved to its place. A box placed by a nudge is pinned
/// there, as the file will have it once the nudge is written.
pub fn with_placed(diagram: &Diagram, placed: &Placed) -> Diagram {
    let mut shown = diagram.clone();
    for node in &mut shown.nodes {
        if let Some(&(x, y)) = placed.get(&node.id) {
            node.x = number(x);
            node.y = number(y);
            node.bongos.get_or_insert_with(NodeMeta::default).pinned = Some(true);
        }
    }
    shown
}

/// What the popover of a clicked box says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxSummary {
    pub id: String,
    pub title: String,
    /// The kind of the box, `box` when it has none.
    pub kind: String,
    /// The code the box is bound to and the state of the binding: `src/a.rs:3-9 (ok)`.
    pub binding: Option<String>,
    /// The path of the box's note, relative to the task's directory.
    pub note: Option<String>,
}

/// The popover of the box `id`, `None` when there is no such box.
pub fn summary(diagram: &Diagram, id: &str) -> Option<BoxSummary> {
    let node = node_of(diagram, id)?;
    let meta = node.bongos.as_ref();
    let kind = meta
        .and_then(|meta| meta.kind.as_ref())
        .map_or("box", |kind| kind.as_str())
        .to_string();
    let binding = meta.and_then(|meta| meta.code.as_ref()).map(|code| {
        format!(
            "{}:{}-{} ({})",
            code.path,
            code.start_line,
            code.end_line,
            code.state().as_str()
        )
    });
    Some(BoxSummary {
        id: id.to_string(),
        title: title_of(diagram, id),
        kind,
        binding,
        note: meta.and_then(|meta| meta.note.clone()),
    })
}

/// How long a note excerpt may be, in characters.
pub const EXCERPT_CHARS: usize = 160;

/// The start of a note for the popover: its first lines of text after the title heading and the
/// header line, on one line, cut at [`EXCERPT_CHARS`].
pub fn note_excerpt(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#') && !line.starts_with("diagram:"))
        .take(3)
        .collect();
    let joined = lines.join(" ");
    if joined.chars().count() <= EXCERPT_CHARS {
        return joined;
    }
    let mut cut: String = joined.chars().take(EXCERPT_CHARS - 1).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
#[path = "select_tests.rs"]
mod tests;
