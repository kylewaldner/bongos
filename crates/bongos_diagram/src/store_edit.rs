//! The typed edits of a diagram. The store applies an edit to the file as it is on disk right
//! before writing, and again to a fresh read when the file changed under it, so an edit names what
//! it changes (a box by id, a field) and never holds a copy of the whole diagram.
//!
//! [`invert`] gives the edits that undo one edit, from the diagram as it was before. Applying an edit
//! and then its inverse gives back the same file byte for byte, unknown keys and the difference
//! between an absent and an empty `bongos` object included: an edit that creates a `bongos` object
//! is undone by clearing the field and then dropping the object if nothing else is in it. A restored
//! box or arrow is pushed at the end; [`render`](bongos_diagram_model::render) sorts boxes and
//! arrows by id, so the position in the list does not change the file.

use std::fmt;

use bongos_diagram_model::{
    CodeBinding, Diagram, DiagramKind, DiagramMeta, Direction, Edge, EdgeMeta, EdgeStyle, Kind,
    Node, NodeMeta, NodeRole, Published,
};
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
    /// Removes the box `id` and the arrows in `arrows`, and refuses with
    /// [`EditError::HasOtherArrows`] when an arrow not listed touches the box, so an arrow another
    /// tool drew to it meanwhile is never lost. It is the inverse of an added or restored box (with
    /// no arrows listed: the step's own arrows are removed first) and what a recorded delete does
    /// again on redo (see [`guard_all`]).
    RemoveNodeChecked { id: String, arrows: Vec<String> },
    /// Adds an arrow.
    AddEdge(Edge),
    /// Removes the arrow `id`.
    RemoveEdge { id: String },
    /// Sets or clears the text of the box `id`.
    SetText { id: String, text: Option<String> },
    /// Sets or clears the label of the box or arrow `id` (a box is looked for first).
    SetLabel { id: String, label: Option<String> },
    /// Sets or clears what the box `id` stands for.
    SetKind { id: String, kind: Option<Kind> },
    /// Sets or clears how the box `id` is drawn.
    SetRole { id: String, role: Option<NodeRole> },
    /// Sets or clears the group box the box `id` belongs to.
    SetParent { id: String, parent: Option<String> },
    /// Sets or clears who placed the box `id` and keeps it in place.
    SetBoundBy {
        id: String,
        bound_by: Option<String>,
    },
    /// Sets or clears the style of the arrow `id`.
    SetEdgeStyle {
        id: String,
        style: Option<EdgeStyle>,
    },
    /// Swaps the two ends of the arrow `id`: box, side and end shape.
    ReverseEdge { id: String },
    /// Sets or clears the shape at the start (`from`) and at the end (`to`) of the arrow `id`.
    SetEdgeEnds {
        id: String,
        from: Option<String>,
        to: Option<String>,
    },
    /// Sets or clears what the whole diagram is for.
    SetDiagramKind { kind: Option<DiagramKind> },
    /// Sets or clears where the diagram was last published (`bongos.published`). A publish is not
    /// a change to the canvas: it is written on its own, never recorded in the undo history.
    SetPublished(Option<Published>),
    /// Adds back a box that was removed, with every key it had. Fails when its id is taken.
    Restore(Node),
    /// Adds back an arrow that was removed, with every key it had. Fails when its id is taken or
    /// when a box at either end is gone.
    RestoreEdge(Edge),
    /// Puts the box `id` at exactly `x`, `y`, as the numbers were written (an inverse of a move).
    SetPosition { id: String, x: Number, y: Number },
    /// Puts the box `id` at exactly this position and size, as the numbers were written (an inverse
    /// of a layout).
    SetBounds {
        id: String,
        x: Number,
        y: Number,
        width: Number,
        height: Number,
    },
    /// Removes the `pinned` field of the box `id` (it was absent before it was set).
    ClearPinned { id: String },
    /// Removes the `collapsed` field of the box `id` (it was absent before it was set).
    ClearCollapsed { id: String },
    /// Removes the `bongos` object of the box `id` when nothing is in it. It ends an inverse that
    /// undoes the creation of the object. It has no inverse of its own.
    DropEmptyNodeMeta { id: String },
    /// Removes the `bongos` object of the arrow `id` when nothing is in it. It has no inverse.
    DropEmptyEdgeMeta { id: String },
    /// Removes the `bongos` object of the diagram when it holds only what a new one holds. It has
    /// no inverse.
    DropEmptyDiagramMeta,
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
    /// The diagram has neither a box nor an arrow with this id.
    NoItem(String),
    /// The box has an arrow that the edit did not account for, drawn after the step: removing the
    /// box would lose it.
    HasOtherArrows(String),
    /// An undo or redo of the diagram is being written: a change made now would be computed
    /// against the diagram before it.
    Saving,
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EditError::NoBox(id) => write!(f, "the diagram has no box {id}"),
            EditError::NoEdge(id) => write!(f, "the diagram has no arrow {id}"),
            EditError::Taken(id) => write!(f, "the diagram already has {id}"),
            EditError::NoItem(id) => write!(f, "the diagram has no box or arrow {id}"),
            EditError::HasOtherArrows(id) => write!(
                f,
                "the box {id} has arrows that were added since; delete them first"
            ),
            EditError::Saving => write!(f, "the last undo or redo is still being saved"),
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

fn edge<'a>(diagram: &'a mut Diagram, id: &str) -> Result<&'a mut Edge, EditError> {
    diagram
        .edges
        .iter_mut()
        .find(|edge| edge.id == id)
        .ok_or_else(|| EditError::NoEdge(id.to_string()))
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

/// Sets (`Some`) or clears (`None`) one field of the `bongos` object of the box `id`. Clearing
/// never creates the object.
fn set_field<T: Clone>(
    diagram: &mut Diagram,
    id: &str,
    value: &Option<T>,
    field: fn(&mut NodeMeta) -> &mut Option<T>,
) -> Result<(), EditError> {
    let node = node(diagram, id)?;
    match value {
        Some(value) => *field(meta(node)) = Some(value.clone()),
        None => {
            if let Some(meta) = &mut node.bongos {
                *field(meta) = None;
            }
        }
    }
    Ok(())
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
        DiagramEdit::RemoveNodeChecked { id, arrows } => {
            if !diagram.nodes.iter().any(|node| node.id == *id) {
                return Err(EditError::NoBox(id.clone()));
            }
            let touches = |edge: &Edge| edge.from_node == *id || edge.to_node == *id;
            if diagram
                .edges
                .iter()
                .any(|edge| touches(edge) && !arrows.contains(&edge.id))
            {
                return Err(EditError::HasOtherArrows(id.clone()));
            }
            diagram.nodes.retain(|node| node.id != *id);
            diagram.edges.retain(|edge| !touches(edge));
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
        DiagramEdit::SetText { id, text } => node(diagram, id)?.text = text.clone(),
        DiagramEdit::SetLabel { id, label } => {
            if let Some(node) = diagram.nodes.iter_mut().find(|node| node.id == *id) {
                node.label = label.clone();
            } else if let Some(edge) = diagram.edges.iter_mut().find(|edge| edge.id == *id) {
                edge.label = label.clone();
            } else {
                return Err(EditError::NoItem(id.clone()));
            }
        }
        DiagramEdit::SetKind { id, kind } => set_field(diagram, id, kind, |meta| &mut meta.kind)?,
        DiagramEdit::SetRole { id, role } => set_field(diagram, id, role, |meta| &mut meta.role)?,
        DiagramEdit::SetParent { id, parent } => {
            set_field(diagram, id, parent, |meta| &mut meta.parent)?
        }
        DiagramEdit::SetBoundBy { id, bound_by } => {
            set_field(diagram, id, bound_by, |meta| &mut meta.bound_by)?
        }
        DiagramEdit::SetEdgeStyle { id, style } => {
            let edge = edge(diagram, id)?;
            match style {
                Some(style) => {
                    edge.bongos.get_or_insert_with(EdgeMeta::default).style = Some(style.clone())
                }
                None => {
                    if let Some(meta) = &mut edge.bongos {
                        meta.style = None;
                    }
                }
            }
        }
        DiagramEdit::ReverseEdge { id } => {
            let edge = edge(diagram, id)?;
            std::mem::swap(&mut edge.from_node, &mut edge.to_node);
            std::mem::swap(&mut edge.from_side, &mut edge.to_side);
            std::mem::swap(&mut edge.from_end, &mut edge.to_end);
        }
        DiagramEdit::SetEdgeEnds { id, from, to } => {
            let edge = edge(diagram, id)?;
            edge.from_end = from.clone();
            edge.to_end = to.clone();
        }
        DiagramEdit::SetDiagramKind { kind } => match kind {
            Some(kind) => {
                diagram.bongos.get_or_insert_with(Default::default).kind = Some(kind.clone())
            }
            None => {
                if let Some(meta) = &mut diagram.bongos {
                    meta.kind = None;
                }
            }
        },
        DiagramEdit::SetPublished(published) => match published {
            Some(published) => {
                diagram
                    .bongos
                    .get_or_insert_with(Default::default)
                    .published = Some(published.clone())
            }
            None => {
                if let Some(meta) = &mut diagram.bongos {
                    meta.published = None;
                }
            }
        },
        DiagramEdit::Restore(restored) => {
            if diagram.nodes.iter().any(|node| node.id == restored.id) {
                return Err(EditError::Taken(restored.id.clone()));
            }
            diagram.nodes.push(restored.clone());
        }
        DiagramEdit::RestoreEdge(restored) => {
            if diagram.edges.iter().any(|edge| edge.id == restored.id) {
                return Err(EditError::Taken(restored.id.clone()));
            }
            for end in [&restored.from_node, &restored.to_node] {
                if !diagram.nodes.iter().any(|node| node.id == *end) {
                    return Err(EditError::NoBox(end.clone()));
                }
            }
            diagram.edges.push(restored.clone());
        }
        DiagramEdit::SetPosition { id, x, y } => {
            let node = node(diagram, id)?;
            node.x = x.clone();
            node.y = y.clone();
        }
        DiagramEdit::SetBounds {
            id,
            x,
            y,
            width,
            height,
        } => {
            let node = node(diagram, id)?;
            node.x = x.clone();
            node.y = y.clone();
            node.width = width.clone();
            node.height = height.clone();
        }
        DiagramEdit::ClearPinned { id } => {
            if let Some(meta) = &mut node(diagram, id)?.bongos {
                meta.pinned = None;
            }
        }
        DiagramEdit::ClearCollapsed { id } => {
            if let Some(meta) = &mut node(diagram, id)?.bongos {
                meta.collapsed = None;
            }
        }
        DiagramEdit::DropEmptyNodeMeta { id } => {
            let node = node(diagram, id)?;
            if node.bongos.as_ref() == Some(&NodeMeta::default()) {
                node.bongos = None;
            }
        }
        DiagramEdit::DropEmptyEdgeMeta { id } => {
            let edge = edge(diagram, id)?;
            if edge.bongos.as_ref() == Some(&EdgeMeta::default()) {
                edge.bongos = None;
            }
        }
        DiagramEdit::DropEmptyDiagramMeta => {
            if diagram.bongos.as_ref() == Some(&DiagramMeta::default()) {
                diagram.bongos = None;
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

fn find_node<'a>(diagram: &'a Diagram, id: &str) -> Option<&'a Node> {
    diagram.nodes.iter().find(|node| node.id == id)
}

fn find_edge<'a>(diagram: &'a Diagram, id: &str) -> Option<&'a Edge> {
    diagram.edges.iter().find(|edge| edge.id == id)
}

/// The inverse of setting one `bongos` field of the box `id` to `value`: set it back to what it was,
/// then drop the `bongos` object when the edit made it.
fn field_inverse<T: Clone>(
    before: &Diagram,
    id: &str,
    value: &Option<T>,
    field: fn(&NodeMeta) -> &Option<T>,
    make: fn(String, Option<T>) -> DiagramEdit,
) -> Vec<DiagramEdit> {
    let Some(node) = find_node(before, id) else {
        return Vec::new();
    };
    let old = node.bongos.as_ref().and_then(|meta| field(meta).clone());
    let mut inverse = vec![make(id.to_string(), old)];
    if value.is_some() && node.bongos.is_none() {
        inverse.push(DiagramEdit::DropEmptyNodeMeta { id: id.to_string() });
    }
    inverse
}

/// The inverse of a flag edit: the flag as it was (`restore`, or `clear` when it was absent), then
/// the `bongos` object dropped when the edit made it.
fn flag_inverse(
    before: &Diagram,
    id: &str,
    old: impl Fn(&NodeMeta) -> Option<DiagramEdit>,
    clear: DiagramEdit,
) -> Vec<DiagramEdit> {
    let Some(node) = find_node(before, id) else {
        return Vec::new();
    };
    let restore = node.bongos.as_ref().and_then(old).unwrap_or(clear);
    let mut inverse = vec![restore];
    if node.bongos.is_none() {
        inverse.push(DiagramEdit::DropEmptyNodeMeta { id: id.to_string() });
    }
    inverse
}

/// The edits that undo `edit`, given `before`, the diagram `edit` is applied to. Applying `edit` and
/// then these gives back the same file byte for byte. Empty when `edit` would not apply to `before`
/// (its target is missing or its id is taken) or changes nothing it could restore.
pub fn invert(edit: &DiagramEdit, before: &Diagram) -> Vec<DiagramEdit> {
    match edit {
        DiagramEdit::Nudge { id, .. } | DiagramEdit::MoveTo { id, .. } => find_node(before, id)
            .map_or_else(Vec::new, |node| {
                vec![DiagramEdit::SetPosition {
                    id: id.clone(),
                    x: node.x.clone(),
                    y: node.y.clone(),
                }]
            }),
        DiagramEdit::Place { id, .. } | DiagramEdit::SetBounds { id, .. } => find_node(before, id)
            .map_or_else(Vec::new, |node| {
                vec![DiagramEdit::SetBounds {
                    id: id.clone(),
                    x: node.x.clone(),
                    y: node.y.clone(),
                    width: node.width.clone(),
                    height: node.height.clone(),
                }]
            }),
        DiagramEdit::SetPosition { id, .. } => {
            find_node(before, id).map_or_else(Vec::new, |node| {
                vec![DiagramEdit::SetPosition {
                    id: id.clone(),
                    x: node.x.clone(),
                    y: node.y.clone(),
                }]
            })
        }
        DiagramEdit::SetCollapsed { id, .. } | DiagramEdit::ClearCollapsed { id } => {
            let name = id.clone();
            flag_inverse(
                before,
                id,
                |meta| {
                    meta.collapsed.map(|collapsed| DiagramEdit::SetCollapsed {
                        id: name.clone(),
                        collapsed,
                    })
                },
                DiagramEdit::ClearCollapsed { id: id.clone() },
            )
        }
        DiagramEdit::SetPinned { id, .. } | DiagramEdit::ClearPinned { id } => {
            let name = id.clone();
            flag_inverse(
                before,
                id,
                |meta| {
                    meta.pinned.map(|pinned| DiagramEdit::SetPinned {
                        id: name.clone(),
                        pinned,
                    })
                },
                DiagramEdit::ClearPinned { id: id.clone() },
            )
        }
        DiagramEdit::SetNote { id, note } => field_inverse(
            before,
            id,
            note,
            |meta| &meta.note,
            |id, note| DiagramEdit::SetNote { id, note },
        ),
        DiagramEdit::Rebind { id, code } => field_inverse(
            before,
            id,
            code,
            |meta| &meta.code,
            |id, code| DiagramEdit::Rebind { id, code },
        ),
        DiagramEdit::SetKind { id, kind } => field_inverse(
            before,
            id,
            kind,
            |meta| &meta.kind,
            |id, kind| DiagramEdit::SetKind { id, kind },
        ),
        DiagramEdit::SetRole { id, role } => field_inverse(
            before,
            id,
            role,
            |meta| &meta.role,
            |id, role| DiagramEdit::SetRole { id, role },
        ),
        DiagramEdit::SetParent { id, parent } => field_inverse(
            before,
            id,
            parent,
            |meta| &meta.parent,
            |id, parent| DiagramEdit::SetParent { id, parent },
        ),
        DiagramEdit::SetBoundBy { id, bound_by } => field_inverse(
            before,
            id,
            bound_by,
            |meta| &meta.bound_by,
            |id, bound_by| DiagramEdit::SetBoundBy { id, bound_by },
        ),
        DiagramEdit::SetText { id, .. } => find_node(before, id).map_or_else(Vec::new, |node| {
            vec![DiagramEdit::SetText {
                id: id.clone(),
                text: node.text.clone(),
            }]
        }),
        DiagramEdit::SetLabel { id, .. } => {
            let old = match (find_node(before, id), find_edge(before, id)) {
                (Some(node), _) => node.label.clone(),
                (None, Some(edge)) => edge.label.clone(),
                (None, None) => return Vec::new(),
            };
            vec![DiagramEdit::SetLabel {
                id: id.clone(),
                label: old,
            }]
        }
        DiagramEdit::SetEdgeStyle { id, style } => {
            let Some(edge) = find_edge(before, id) else {
                return Vec::new();
            };
            let old = edge.bongos.as_ref().and_then(|meta| meta.style.clone());
            let mut inverse = vec![DiagramEdit::SetEdgeStyle {
                id: id.clone(),
                style: old,
            }];
            if style.is_some() && edge.bongos.is_none() {
                inverse.push(DiagramEdit::DropEmptyEdgeMeta { id: id.clone() });
            }
            inverse
        }
        DiagramEdit::ReverseEdge { id } => find_edge(before, id).map_or_else(Vec::new, |_| {
            vec![DiagramEdit::ReverseEdge { id: id.clone() }]
        }),
        DiagramEdit::SetEdgeEnds { id, .. } => {
            find_edge(before, id).map_or_else(Vec::new, |edge| {
                vec![DiagramEdit::SetEdgeEnds {
                    id: id.clone(),
                    from: edge.from_end.clone(),
                    to: edge.to_end.clone(),
                }]
            })
        }
        DiagramEdit::SetDirection { direction } => {
            let old = before
                .bongos
                .as_ref()
                .and_then(|meta| meta.direction.clone());
            diagram_inverse(
                before,
                direction.is_some(),
                DiagramEdit::SetDirection { direction: old },
            )
        }
        DiagramEdit::SetTitle { title } => {
            let old = before.bongos.as_ref().and_then(|meta| meta.title.clone());
            diagram_inverse(
                before,
                title.is_some(),
                DiagramEdit::SetTitle { title: old },
            )
        }
        DiagramEdit::SetDiagramKind { kind } => {
            let old = before.bongos.as_ref().and_then(|meta| meta.kind.clone());
            diagram_inverse(
                before,
                kind.is_some(),
                DiagramEdit::SetDiagramKind { kind: old },
            )
        }
        DiagramEdit::SetPublished(published) => {
            let old = before
                .bongos
                .as_ref()
                .and_then(|meta| meta.published.clone());
            diagram_inverse(before, published.is_some(), DiagramEdit::SetPublished(old))
        }
        DiagramEdit::RenameNote { old, .. } => invert_rename(before, old),
        DiagramEdit::AddNode(added) | DiagramEdit::Restore(added) => {
            if find_node(before, &added.id).is_some() {
                Vec::new()
            } else {
                vec![DiagramEdit::RemoveNodeChecked {
                    id: added.id.clone(),
                    arrows: Vec::new(),
                }]
            }
        }
        DiagramEdit::AddEdge(added) | DiagramEdit::RestoreEdge(added) => {
            if find_edge(before, &added.id).is_some() {
                Vec::new()
            } else {
                vec![DiagramEdit::RemoveEdge {
                    id: added.id.clone(),
                }]
            }
        }
        DiagramEdit::RemoveNode { id } | DiagramEdit::RemoveNodeChecked { id, .. } => {
            let Some(removed) = find_node(before, id) else {
                return Vec::new();
            };
            let mut inverse = vec![DiagramEdit::Restore(removed.clone())];
            inverse.extend(
                before
                    .edges
                    .iter()
                    .filter(|edge| edge.from_node == *id || edge.to_node == *id)
                    .cloned()
                    .map(DiagramEdit::RestoreEdge),
            );
            inverse
        }
        DiagramEdit::RemoveEdge { id } => find_edge(before, id).map_or_else(Vec::new, |edge| {
            vec![DiagramEdit::RestoreEdge(edge.clone())]
        }),
        DiagramEdit::DropEmptyNodeMeta { .. }
        | DiagramEdit::DropEmptyEdgeMeta { .. }
        | DiagramEdit::DropEmptyDiagramMeta => Vec::new(),
    }
}

/// The inverse of an edit of the diagram's `bongos` object: `restore`, then the object dropped when
/// the edit made it.
fn diagram_inverse(before: &Diagram, sets: bool, restore: DiagramEdit) -> Vec<DiagramEdit> {
    let mut inverse = vec![restore];
    if sets && before.bongos.is_none() {
        inverse.push(DiagramEdit::DropEmptyDiagramMeta);
    }
    inverse
}

/// The inverse of renaming the note `old` to `new`: each box that had `old` gets it back. It is
/// not a rename the other way, which would also take `new` from a box that got it from someone else.
fn invert_rename(before: &Diagram, old: &str) -> Vec<DiagramEdit> {
    before
        .nodes
        .iter()
        .filter(|node| {
            node.bongos
                .as_ref()
                .is_some_and(|meta| meta.note.as_deref() == Some(old))
        })
        .map(|node| DiagramEdit::SetNote {
            id: node.id.clone(),
            note: Some(old.to_string()),
        })
        .collect()
}

/// `edits` with every [`RemoveNode`](DiagramEdit::RemoveNode) turned into a
/// [`RemoveNodeChecked`](DiagramEdit::RemoveNodeChecked) naming the arrows the box has at that point
/// (`before` with the edits before it applied). A history records this as the forward edits of a
/// step, so a redo of a delete refuses, instead of deleting, an arrow drawn to the box since. An
/// error when an edit does not apply.
pub fn guard_all(edits: &[DiagramEdit], before: &Diagram) -> Result<Vec<DiagramEdit>, EditError> {
    let mut current = before.clone();
    let mut guarded = Vec::with_capacity(edits.len());
    for edit in edits {
        guarded.push(match edit {
            DiagramEdit::RemoveNode { id } => DiagramEdit::RemoveNodeChecked {
                id: id.clone(),
                arrows: current
                    .edges
                    .iter()
                    .filter(|edge| edge.from_node == *id || edge.to_node == *id)
                    .map(|edge| edge.id.clone())
                    .collect(),
            },
            other => other.clone(),
        });
        apply(&mut current, edit)?;
    }
    Ok(guarded)
}

/// The edits that undo `edits` applied in order to `before`: the inverse of each edit, last edit
/// first. An error when an edit does not apply.
pub fn invert_all(edits: &[DiagramEdit], before: &Diagram) -> Result<Vec<DiagramEdit>, EditError> {
    let mut current = before.clone();
    let mut inverses = Vec::new();
    for edit in edits {
        let inverse = invert(edit, &current);
        apply(&mut current, edit)?;
        inverses.push(inverse);
    }
    Ok(inverses.into_iter().rev().flatten().collect())
}

#[cfg(test)]
#[path = "store_edit_tests.rs"]
mod tests;
