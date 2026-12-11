//! Validation of proposals against the diagram, and the edits an accepted proposal makes.
//!
//! [`validate`] drops, silently, every proposal that does not resolve: an unknown box id, an arrow
//! that already exists or loops, a kind or style bongos has no name for, an empty title, and on a
//! review diagram a new box that is not one of the code candidates. Duplicates collapse to the
//! first. [`to_edits`] turns a valid op into edits that only add boxes and arrows or set a kind;
//! no existing box is ever moved.
//!
//! The edits are [`SuggestEdit`]s, which mirror the `AddNode`, `AddEdge` and `SetKind` diagram
//! edits one to one, so this crate does not depend on the crate that applies them.

use std::collections::BTreeSet;

use bongos_diagram_model::geometry::{self, Size};
use bongos_diagram_model::layout::Rect;
use bongos_diagram_model::{
    CodeBinding, Diagram, Direction, Edge, EdgeMeta, EdgeStyle, Kind, Node, NodeMeta, NodeType,
};

use crate::prompt::is_review;
use crate::types::{CandidateOrigin, CandidateRef, Candidates, Proposal, SuggestOp};

/// The space between a box and a new box placed beside it, in diagram units.
pub const GAP: f64 = 48.0;

/// The size of a new box on a freeform diagram; on a review diagram it takes its anchor's size.
pub const NEW_BOX_SIZE: Size = Size {
    width: 160.0,
    height: 60.0,
};

/// One change an accepted suggestion makes to a diagram.
#[derive(Clone, Debug, PartialEq)]
pub enum SuggestEdit {
    /// Adds a box.
    AddNode(Node),
    /// Adds an arrow.
    AddEdge(Edge),
    /// Sets what the box `id` stands for.
    SetKind {
        /// The box.
        id: String,
        /// The new kind.
        kind: Option<Kind>,
    },
}

/// The proposals that resolve against `diagram`, in order, duplicates collapsed. `candidates` are
/// the code candidates of the turn; on a review diagram a new box must be one of them, so with no
/// candidates or [`CandidateOrigin::ModelOnly`] every `AddBox` is dropped. On a freeform diagram a
/// new box has no candidates to be bound to, so any binding the model gave is cleared.
pub fn validate(
    proposals: Vec<Proposal>,
    diagram: &Diagram,
    candidates: Option<&Candidates>,
) -> Vec<Proposal> {
    let review = is_review(diagram);
    let mut seen = BTreeSet::new();
    let mut kept = Vec::new();
    for proposal in proposals {
        let Some(op) = resolve(proposal.op, diagram, review, candidates) else {
            continue;
        };
        if seen.insert(key(&op)) {
            kept.push(Proposal {
                op,
                why: proposal.why,
            });
        }
    }
    kept
}

/// The op made tidy (trimmed title, empty labels as none), or `None` when it does not resolve.
fn resolve(
    op: SuggestOp,
    diagram: &Diagram,
    review: bool,
    candidates: Option<&Candidates>,
) -> Option<SuggestOp> {
    match op {
        SuggestOp::AddBox {
            anchor,
            title,
            kind,
            edge_label,
            binding,
        } => {
            let title = title.trim().to_string();
            if title.is_empty() || !has_box(diagram, &anchor) {
                return None;
            }
            let kind = non_empty(kind);
            if kind.as_deref().is_some_and(|kind| !known_kind(kind)) {
                return None;
            }
            let binding = if review {
                Some(matching_candidate(&title, binding.as_ref(), candidates)?.clone())
            } else {
                None
            };
            Some(SuggestOp::AddBox {
                anchor,
                title,
                kind,
                edge_label: non_empty(edge_label),
                binding,
            })
        }
        SuggestOp::AddEdge {
            from,
            to,
            label,
            style,
        } => {
            if from == to || !has_box(diagram, &from) || !has_box(diagram, &to) {
                return None;
            }
            let label = non_empty(label);
            let style = non_empty(style);
            if style.as_deref().is_some_and(|style| !known_style(style)) {
                return None;
            }
            let wanted = label.as_deref().unwrap_or("");
            let exists = diagram.edges.iter().any(|edge| {
                let same_ends = (edge.from_node == from && edge.to_node == to)
                    || (edge.from_node == to && edge.to_node == from);
                same_ends && edge.label_text().trim() == wanted
            });
            if exists {
                return None;
            }
            Some(SuggestOp::AddEdge {
                from,
                to,
                label,
                style,
            })
        }
        SuggestOp::SetKind { id, kind } => {
            let kind = kind.trim().to_string();
            let node = find_box(diagram, &id)?;
            if !known_kind(&kind) {
                return None;
            }
            let current = node.bongos.as_ref().and_then(|meta| meta.kind.as_ref());
            if current.is_some_and(|current| current.as_str() == kind) {
                return None;
            }
            Some(SuggestOp::SetKind { id, kind })
        }
    }
}

/// Whether two bindings name the same code: same file and symbol, or same file and lines.
pub fn same_code(a: &CodeBinding, b: &CodeBinding) -> bool {
    a.path == b.path
        && match (&a.symbol, &b.symbol) {
            (Some(x), Some(y)) => x == y,
            _ => a.start_line == b.start_line && a.end_line == b.end_line,
        }
}

/// `candidates` without the ones already on `diagram`: a candidate whose code a box is bound to,
/// or whose title a box has. With none left the origin becomes [`CandidateOrigin::ModelOnly`].
pub fn remove_on_canvas(mut candidates: Candidates, diagram: &Diagram) -> Candidates {
    let bound: Vec<&CodeBinding> = diagram
        .nodes
        .iter()
        .filter_map(|node| node.bongos.as_ref()?.code.as_ref())
        .collect();
    let titles: BTreeSet<String> = diagram
        .nodes
        .iter()
        .map(|node| node.title().trim().to_string())
        .filter(|title| !title.is_empty())
        .collect();
    candidates.items.retain(|item| {
        let on_canvas = item
            .binding
            .as_ref()
            .is_some_and(|binding| bound.iter().any(|other| same_code(binding, other)));
        !on_canvas && !titles.contains(item.title.trim())
    });
    if candidates.items.is_empty() {
        candidates.origin = CandidateOrigin::ModelOnly;
    }
    candidates
}

/// The label of the arrow to a lone candidate that has none.
pub const SINGLE_CANDIDATE_LABEL: &str = "calls";

/// The proposal for the one code candidate left, made without asking a model: a box for it
/// beside `anchor`, joined by the candidate's label (`calls` when it has none). `None` unless
/// exactly one candidate came from the code.
pub fn single_candidate(candidates: &Candidates, anchor: &str) -> Option<Proposal> {
    if candidates.origin == CandidateOrigin::ModelOnly {
        return None;
    }
    let [candidate] = candidates.items.as_slice() else {
        return None;
    };
    let label = candidate
        .label
        .clone()
        .filter(|label| !label.trim().is_empty())
        .unwrap_or_else(|| SINGLE_CANDIDATE_LABEL.to_string());
    Some(Proposal {
        op: SuggestOp::AddBox {
            anchor: anchor.to_string(),
            title: candidate.title.trim().to_string(),
            kind: None,
            edge_label: Some(label),
            binding: Some(candidate.clone()),
        },
        why: None,
    })
}

/// The candidate a review `AddBox` stands for: same title, and when the op names a binding, the
/// same title and code too. `None` when there is no such candidate or no candidates at all.
fn matching_candidate<'a>(
    title: &str,
    binding: Option<&CandidateRef>,
    candidates: Option<&'a Candidates>,
) -> Option<&'a CandidateRef> {
    let candidates = candidates.filter(|c| c.origin != CandidateOrigin::ModelOnly)?;
    candidates.items.iter().find(|candidate| {
        candidate.title.trim() == title
            && binding.is_none_or(|binding| {
                binding.title.trim() == title && binding.binding == candidate.binding
            })
    })
}

/// What two proposals share when they are the same change.
fn key(op: &SuggestOp) -> (u8, String, String, String) {
    match op {
        SuggestOp::AddBox { anchor, title, .. } => {
            (0, anchor.clone(), title.to_lowercase(), String::new())
        }
        SuggestOp::AddEdge {
            from, to, label, ..
        } => {
            let (a, b) = if from <= to { (from, to) } else { (to, from) };
            (1, a.clone(), b.clone(), label.clone().unwrap_or_default())
        }
        SuggestOp::SetKind { id, .. } => (2, id.clone(), String::new(), String::new()),
    }
}

fn non_empty(text: Option<String>) -> Option<String> {
    text.map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

/// The box `id`: a node that is not a group. A group frames boxes; it is never an anchor or an
/// arrow end of a suggestion, and its kind is not set.
fn find_box<'a>(diagram: &'a Diagram, id: &str) -> Option<&'a Node> {
    diagram
        .nodes
        .iter()
        .find(|node| node.id == id && node.node_type != NodeType::Group)
}

fn has_box(diagram: &Diagram, id: &str) -> bool {
    find_box(diagram, id).is_some()
}

/// Whether `name` is one of [`Kind`]'s names.
pub fn known_kind(name: &str) -> bool {
    !matches!(Kind::from_name(name), Kind::Other(_))
}

/// Whether `name` is one of [`EdgeStyle`]'s names.
pub fn known_style(name: &str) -> bool {
    !matches!(EdgeStyle::from_name(name), EdgeStyle::Other(_))
}

/// The edits that carry out `op` on `diagram`: a new box (with a fresh id, placed beside its
/// anchor in the diagram's direction by [`geometry::place_beside`]) and its arrow, a new arrow, or
/// a kind. Never an edit that moves or resizes an existing box. Empty when the op names a box the
/// diagram does not have.
pub fn to_edits(op: &SuggestOp, diagram: &Diagram) -> Vec<SuggestEdit> {
    match op {
        SuggestOp::AddBox {
            anchor,
            title,
            kind,
            edge_label,
            binding,
        } => {
            let Some(from) = find_box(diagram, anchor) else {
                return Vec::new();
            };
            let occupied: Vec<Rect> = diagram.nodes.iter().map(rect_of).collect();
            let size = if is_review(diagram) {
                Size {
                    width: from.width(),
                    height: from.height(),
                }
            } else {
                NEW_BOX_SIZE
            };
            let at = geometry::place_beside(
                rect_of(from),
                direction(diagram),
                GAP,
                &occupied,
                Some(size),
            );
            let id = fresh_node_id(diagram);
            let mut node = Node::new(
                &id,
                NodeType::Text,
                at.x.round() as i64,
                at.y.round() as i64,
                size.width.round() as i64,
                size.height.round() as i64,
            );
            node.text = Some(title.trim().to_string());
            let code = binding.as_ref().and_then(|binding| binding.binding.clone());
            let kind = kind.as_deref().map(Kind::from_name);
            if kind.is_some() || code.is_some() {
                node.bongos = Some(NodeMeta {
                    kind,
                    code,
                    ..NodeMeta::default()
                });
            }
            let mut edge = Edge::new(fresh_edge_id(diagram), anchor.clone(), id);
            edge.label = edge_label.clone().filter(|label| !label.trim().is_empty());
            vec![SuggestEdit::AddNode(node), SuggestEdit::AddEdge(edge)]
        }
        SuggestOp::AddEdge {
            from,
            to,
            label,
            style,
        } => {
            if !has_box(diagram, from) || !has_box(diagram, to) {
                return Vec::new();
            }
            let mut edge = Edge::new(fresh_edge_id(diagram), from.clone(), to.clone());
            edge.label = label.clone().filter(|label| !label.trim().is_empty());
            if let Some(style) = style.as_deref().filter(|style| !style.trim().is_empty()) {
                edge.bongos = Some(EdgeMeta {
                    style: Some(EdgeStyle::from_name(style.trim())),
                    ..EdgeMeta::default()
                });
            }
            vec![SuggestEdit::AddEdge(edge)]
        }
        SuggestOp::SetKind { id, kind } => {
            if !has_box(diagram, id) {
                return Vec::new();
            }
            vec![SuggestEdit::SetKind {
                id: id.clone(),
                kind: Some(Kind::from_name(kind.trim())),
            }]
        }
    }
}

fn direction(diagram: &Diagram) -> Direction {
    diagram
        .bongos
        .as_ref()
        .and_then(|meta| meta.direction.clone())
        .unwrap_or(Direction::Right)
}

fn rect_of(node: &Node) -> Rect {
    Rect {
        x: node.x(),
        y: node.y(),
        width: node.width(),
        height: node.height(),
    }
}

/// A box id the diagram does not have: `n1`, `n2` and so on.
fn fresh_node_id(diagram: &Diagram) -> String {
    (1..)
        .map(|n| format!("n{n}"))
        .find(|id| diagram.nodes.iter().all(|node| &node.id != id))
        .unwrap_or_default()
}

/// An arrow id the diagram does not have: `e1`, `e2` and so on.
fn fresh_edge_id(diagram: &Diagram) -> String {
    (1..)
        .map(|n| format!("e{n}"))
        .find(|id| diagram.edges.iter().all(|edge| &edge.id != id))
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "validate_tests.rs"]
mod tests;
