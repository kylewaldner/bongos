//! The typed edits of a diagram. The store applies an edit to the file as it is on disk right
//! before writing, and again to a fresh read when the file changed under it, so an edit names what
//! it changes (a box by id, a field) and never holds a copy of the whole diagram.

use std::fmt;

use bongos_diagram_model::{CodeBinding, Diagram, Direction, Edge, Node, NodeMeta};
use serde_json::Number;

/// One change to a diagram.
#[derive(Clone, Debug, PartialEq)]
pub enum DiagramEdit {
    /// Moves the box `id` by `dx` and `dy`.
    Nudge { id: String, dx: i64, dy: i64 },
    /// Puts the box `id` at `x`, `y`, keeping its size: where it was dropped. Applying it again
    /// changes nothing.
    MoveTo { id: String, x: i64, y: i64 },
    /// Puts the box `id` at `x`, `y` with the size `width` by `height`, where a layout placed it.
    Place {
        id: String,
        x: i64,
        y: i64,
        width: i64,
        height: i64,
    },
    /// Collapses or expands the box `id`.
    SetCollapsed { id: String, collapsed: bool },
    /// Pins or unpins the box `id`, so the layout leaves it where it is or not.
    SetPinned { id: String, pinned: bool },
    /// Sets or clears the note path (`bongos.note`) of the box `id`.
    SetNote { id: String, note: Option<String> },
    /// Binds the box `id` to other code, or unbinds it.
    Rebind {
        id: String,
        code: Option<CodeBinding>,
    },
    /// Sets or clears the direction the layout of the diagram flows in.
    SetDirection { direction: Option<Direction> },
    /// Sets or clears the title of the diagram.
    SetTitle { title: Option<String> },
    /// Every box whose note is `old` gets `new` instead: the note was renamed or moved.
    RenameNote { old: String, new: String },
    /// Adds a box.
    AddNode(Node),
    /// Removes the box `id` and every arrow to or from it.
    RemoveNode { id: String },
    /// Adds an arrow.
    AddEdge(Edge),
    /// Removes the arrow `id`.
    RemoveEdge { id: String },
}

/// Why an edit could not be applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditError {
    /// The diagram has no box with this id.
    NoBox(String),
    /// The diagram has no arrow with this id.
    NoEdge(String),
    /// A box or arrow with this id is already there.
    Taken(String),
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EditError::NoBox(id) => write!(f, "the diagram has no box {id}"),
            EditError::NoEdge(id) => write!(f, "the diagram has no arrow {id}"),
            EditError::Taken(id) => write!(f, "the diagram already has {id}"),
        }
    }
}

impl std::error::Error for EditError {}

fn node<'a>(diagram: &'a mut Diagram, id: &str) -> Result<&'a mut Node, EditError> {
    diagram
        .nodes
        .iter_mut()
        .find(|node| node.id == id)
        .ok_or_else(|| EditError::NoBox(id.to_string()))
}

fn meta(node: &mut Node) -> &mut NodeMeta {
    node.bongos.get_or_insert_with(NodeMeta::default)
}

/// `value + delta`, kept an integer when `value` is one.
fn shift(value: &Number, delta: i64) -> Number {
    if let Some(whole) = value.as_i64() {
        return whole.saturating_add(delta).into();
    }
    let moved = value.as_f64().unwrap_or(0.0) + delta as f64;
    Number::from_f64(moved).unwrap_or_else(|| value.clone())
}

/// Applies `edit` to `diagram`. On an error the diagram is unchanged.
pub fn apply(diagram: &mut Diagram, edit: &DiagramEdit) -> Result<(), EditError> {
    match edit {
        DiagramEdit::Nudge { id, dx, dy } => {
            let node = node(diagram, id)?;
            node.x = shift(&node.x, *dx);
            node.y = shift(&node.y, *dy);
        }
        DiagramEdit::MoveTo { id, x, y } => {
            let node = node(diagram, id)?;
            node.x = (*x).into();
            node.y = (*y).into();
        }
        DiagramEdit::Place {
            id,
            x,
            y,
            width,
            height,
        } => {
            let node = node(diagram, id)?;
            node.x = (*x).into();
            node.y = (*y).into();
            node.width = (*width).into();
            node.height = (*height).into();
        }
        DiagramEdit::SetCollapsed { id, collapsed } => {
            meta(node(diagram, id)?).collapsed = Some(*collapsed);
        }
        DiagramEdit::SetPinned { id, pinned } => {
            meta(node(diagram, id)?).pinned = Some(*pinned);
        }
        DiagramEdit::SetNote { id, note } => {
            let node = node(diagram, id)?;
            match note {
                Some(note) => meta(node).note = Some(note.clone()),
                None => {
                    if let Some(meta) = &mut node.bongos {
                        meta.note = None;
                    }
                }
            }
        }
        DiagramEdit::Rebind { id, code } => {
            let node = node(diagram, id)?;
            match code {
                Some(code) => meta(node).code = Some(code.clone()),
                None => {
                    if let Some(meta) = &mut node.bongos {
                        meta.code = None;
                    }
                }
            }
        }
        DiagramEdit::SetDirection { direction } => match direction {
            Some(direction) => {
                diagram
                    .bongos
                    .get_or_insert_with(Default::default)
                    .direction = Some(direction.clone())
            }
            None => {
                if let Some(meta) = &mut diagram.bongos {
                    meta.direction = None;
                }
            }
        },
        DiagramEdit::SetTitle { title } => match title {
            Some(title) => {
                diagram.bongos.get_or_insert_with(Default::default).title = Some(title.clone())
            }
            None => {
                if let Some(meta) = &mut diagram.bongos {
                    meta.title = None;
                }
            }
        },
        DiagramEdit::RenameNote { old, new } => {
            for node in &mut diagram.nodes {
                if let Some(meta) = &mut node.bongos
                    && meta.note.as_deref() == Some(old.as_str())
                {
                    meta.note = Some(new.clone());
                }
            }
        }
        DiagramEdit::AddNode(new) => {
            if diagram.nodes.iter().any(|node| node.id == new.id) {
                return Err(EditError::Taken(new.id.clone()));
            }
            diagram.nodes.push(new.clone());
        }
        DiagramEdit::RemoveNode { id } => {
            let before = diagram.nodes.len();
            diagram.nodes.retain(|node| node.id != *id);
            if diagram.nodes.len() == before {
                return Err(EditError::NoBox(id.clone()));
            }
            diagram
                .edges
                .retain(|edge| edge.from_node != *id && edge.to_node != *id);
        }
        DiagramEdit::AddEdge(new) => {
            if diagram.edges.iter().any(|edge| edge.id == new.id) {
                return Err(EditError::Taken(new.id.clone()));
            }
            diagram.edges.push(new.clone());
        }
        DiagramEdit::RemoveEdge { id } => {
            let before = diagram.edges.len();
            diagram.edges.retain(|edge| edge.id != *id);
            if diagram.edges.len() == before {
                return Err(EditError::NoEdge(id.clone()));
            }
        }
    }
    Ok(())
}

/// Applies every edit of `edits` in order, all or nothing: on an error `diagram` is unchanged.
pub fn apply_all(diagram: &mut Diagram, edits: &[DiagramEdit]) -> Result<(), EditError> {
    let mut edited = diagram.clone();
    for edit in edits {
        apply(&mut edited, edit)?;
    }
    *diagram = edited;
    Ok(())
}
