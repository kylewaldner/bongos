//! Merging a regenerated diagram into the one it replaces (D13): the boxes the owner worked on
//! keep their ids, notes, pins and collapsed state, and a note is never dropped.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::format::{CodeBinding, Diagram, DiagramMeta, Node, NodeMeta};

/// The key in the diagram's `bongos.extra` that lists the note paths of boxes that are gone.
const UNATTACHED: &str = "unattached";

/// What a merge could not place.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Orphans {
    /// The note paths of the old boxes that no new box matches.
    pub notes: Vec<String>,
}

fn code_of(node: &Node) -> Option<&CodeBinding> {
    node.bongos.as_ref().and_then(|meta| meta.code.as_ref())
}

fn kind_of(node: &Node) -> Option<&crate::format::Kind> {
    node.bongos.as_ref().and_then(|meta| meta.kind.as_ref())
}

fn overlaps(a: &CodeBinding, b: &CodeBinding) -> bool {
    a.path == b.path && a.start_line <= b.end_line && b.start_line <= a.end_line
}

fn same_range(a: &CodeBinding, b: &CodeBinding) -> bool {
    a.path == b.path && a.start_line == b.start_line && a.end_line == b.end_line
}

/// For each new box, the index of the old box it matches. Three passes: equal ids; equal title and
/// kind with overlapping code; equal kind with the same code range (a renamed box).
fn match_boxes(old: &[Node], new: &[Node]) -> Vec<Option<usize>> {
    let mut matched: Vec<Option<usize>> = vec![None; new.len()];
    let mut used = vec![false; old.len()];
    type Test = dyn Fn(&Node, &Node) -> bool;
    let passes: [&Test; 3] = [
        &|o, n| o.id == n.id,
        &|o, n| {
            o.title() == n.title()
                && kind_of(o) == kind_of(n)
                && matches!((code_of(o), code_of(n)), (Some(a), Some(b)) if overlaps(a, b))
        },
        &|o, n| {
            kind_of(o) == kind_of(n)
                && matches!((code_of(o), code_of(n)), (Some(a), Some(b)) if same_range(a, b))
        },
    ];
    for test in passes {
        for (new_at, new_node) in new.iter().enumerate() {
            let Some(slot) = matched.get_mut(new_at) else {
                continue;
            };
            if slot.is_some() {
                continue;
            }
            let found = old
                .iter()
                .enumerate()
                .find(|(old_at, old_node)| {
                    !used.get(*old_at).copied().unwrap_or(true) && test(old_node, new_node)
                })
                .map(|(old_at, _)| old_at);
            if let Some(old_at) = found {
                *slot = Some(old_at);
                if let Some(flag) = used.get_mut(old_at) {
                    *flag = true;
                }
            }
        }
    }
    matched
}

fn previous_unattached(meta: Option<&DiagramMeta>) -> Vec<String> {
    meta.and_then(|meta| meta.extra.get(UNATTACHED))
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// The note paths of `diagram` whose boxes are gone (`bongos.unattached`), in the order kept.
pub fn unattached_notes(diagram: &Diagram) -> Vec<String> {
    previous_unattached(diagram.bongos.as_ref())
}

/// Keeps the old diagram's publish record (`bongos.published`, also one the model cannot read,
/// kept as written) in `result` when the new one has none, so a regenerated diagram is still
/// the same published page.
fn carry_published(old: &Diagram, result: &mut Diagram) {
    let Some(old_meta) = old.bongos.as_ref() else {
        return;
    };
    let raw_key = format!("{}published", crate::format::RAW_MARK);
    let meta = result.bongos.get_or_insert_with(DiagramMeta::default);
    if meta.published.is_none() && !meta.extra.contains_key(&raw_key) {
        meta.published.clone_from(&old_meta.published);
        if let Some(raw) = old_meta.extra.get(&raw_key) {
            meta.extra.insert(raw_key, raw.clone());
        }
    }
}

/// The new diagram with the old one's work carried over. A new box that matches an old one takes
/// its id (edges and parents follow), note path, pinned and collapsed values, and, when pinned, its
/// place and size. The note of an old box with no match is returned and kept in the diagram's
/// `unattached` list (`bongos.unattached`); no note path is dropped.
pub fn merge(old: &Diagram, new: &Diagram) -> (Diagram, Orphans) {
    let matched = match_boxes(&old.nodes, &new.nodes);
    let mut result = new.clone();
    carry_published(old, &mut result);

    // The final id of each new box: the old id when matched (the first box to claim it), else its
    // own unless a matched box takes it, then the first free `-2`, `-3`, ...
    let mut claimed: HashSet<String> = HashSet::new();
    let mut finals: Vec<Option<String>> = Vec::with_capacity(new.nodes.len());
    for old_at in &matched {
        let id = old_at
            .and_then(|at| old.nodes.get(at))
            .map(|old_node| old_node.id.clone())
            .filter(|id| claimed.insert(id.clone()));
        finals.push(id);
    }
    let mut reserved: HashSet<String> = new.nodes.iter().map(|node| node.id.clone()).collect();
    reserved.extend(claimed.iter().cloned());
    let mut renames: HashMap<String, String> = HashMap::new();
    let mut resolved: Vec<String> = Vec::with_capacity(new.nodes.len());
    for (node, id) in new.nodes.iter().zip(finals) {
        let id = id.unwrap_or_else(|| {
            if !claimed.contains(&node.id) {
                claimed.insert(node.id.clone());
                return node.id.clone();
            }
            (2..)
                .map(|n| format!("{}-{n}", node.id))
                .find(|candidate| !reserved.contains(candidate) && !claimed.contains(candidate))
                .inspect(|candidate| {
                    claimed.insert(candidate.clone());
                })
                .unwrap_or_else(|| node.id.clone())
        });
        renames.entry(node.id.clone()).or_insert_with(|| id.clone());
        resolved.push(id);
    }
    let finals = resolved;

    let mut displaced: Vec<String> = Vec::new();
    for ((node, old_at), id) in result.nodes.iter_mut().zip(&matched).zip(finals) {
        node.id = id;
        if let Some(parent) = node.bongos.as_mut().and_then(|meta| meta.parent.as_mut()) {
            if let Some(renamed) = renames.get(parent.as_str()) {
                parent.clone_from(renamed);
            }
        }
        let Some(old_node) = old_at.and_then(|at| old.nodes.get(at)) else {
            continue;
        };
        let Some(old_meta) = &old_node.bongos else {
            continue;
        };
        let carry_place = old_meta.is_pinned();
        if old_meta.note.is_some() || old_meta.pinned.is_some() || old_meta.collapsed.is_some() {
            let meta = node.bongos.get_or_insert_with(NodeMeta::default);
            if old_meta.note.is_some() {
                if let Some(replaced) = meta
                    .note
                    .as_ref()
                    .filter(|n| Some(*n) != old_meta.note.as_ref())
                {
                    displaced.push(replaced.clone());
                }
                meta.note.clone_from(&old_meta.note);
            }
            if old_meta.pinned.is_some() {
                meta.pinned = old_meta.pinned;
            }
            if old_meta.collapsed.is_some() {
                meta.collapsed = old_meta.collapsed;
            }
        }
        if carry_place {
            node.x = old_node.x.clone();
            node.y = old_node.y.clone();
            node.width = old_node.width.clone();
            node.height = old_node.height.clone();
        }
    }
    for edge in &mut result.edges {
        if let Some(renamed) = renames.get(&edge.from_node) {
            edge.from_node.clone_from(renamed);
        }
        if let Some(renamed) = renames.get(&edge.to_node) {
            edge.to_node.clone_from(renamed);
        }
    }

    let mut orphans = Orphans::default();
    for (old_at, old_node) in old.nodes.iter().enumerate() {
        if matched.contains(&Some(old_at)) {
            continue;
        }
        if let Some(note) = old_node.bongos.as_ref().and_then(|meta| meta.note.clone()) {
            orphans.notes.push(note);
        }
    }

    let kept: HashSet<String> = result
        .nodes
        .iter()
        .filter_map(|node| node.bongos.as_ref().and_then(|meta| meta.note.clone()))
        .collect();
    orphans.notes.retain(|path| !kept.contains(path));
    let mut unattached = previous_unattached(old.bongos.as_ref());
    unattached.extend(previous_unattached(new.bongos.as_ref()));
    unattached.extend(orphans.notes.iter().cloned());
    unattached.extend(displaced);
    let mut seen = HashSet::new();
    unattached.retain(|path| !kept.contains(path) && seen.insert(path.clone()));
    if unattached.is_empty() {
        if let Some(meta) = result.bongos.as_mut() {
            meta.extra.remove(UNATTACHED);
        }
    } else {
        let list = unattached.into_iter().map(Value::String).collect();
        result
            .bongos
            .get_or_insert_with(DiagramMeta::default)
            .extra
            .insert(UNATTACHED.to_string(), Value::Array(list));
    }
    (result, orphans)
}

#[cfg(test)]
#[path = "merge_tests.rs"]
mod tests;
