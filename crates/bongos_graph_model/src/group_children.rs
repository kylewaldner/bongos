//! The children of a group, planned in one go: a [`ChildrenRequest`] names each child by a ref
//! and orders them with `after` edges between refs. [`batch`] turns it into one
//! [`GraphEditBatch`] (the creates under the group, then the edges) or the reason it cannot be
//! one. Pure: it checks only the request itself; the tree's rules are [`crate::apply`]'s.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use bongos_work_model::UnblockPoint;
use serde::{Deserialize, Serialize};

use crate::ops::{EdgeKind, GraphEditBatch, GraphOp, NewTodo, TaskRef};

/// One child to create.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChildSpec {
    /// The name the request's edges use for the child; unique in the request.
    #[serde(rename = "ref")]
    pub reference: String,
    pub goal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plans: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub areas: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub todos: Vec<NewTodo>,
}

/// `from` goes after `to`; both are refs of the request's children.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChildEdge {
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unblock: Option<UnblockPoint>,
}

/// The children of a group and the order between them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChildrenRequest {
    pub children: Vec<ChildSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<ChildEdge>,
}

/// Why a request cannot become a batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChildrenRefusal {
    NothingToCreate,
    /// A child with an empty ref (or one starting with `@`), by its 1-based position.
    EmptyRef(usize),
    DuplicateRef(String),
    EmptyGoal(String),
    /// An edge naming a ref that is not one of the children: it would leave the group.
    UnknownRef {
        from: String,
        to: String,
        unknown: String,
    },
    /// The refs of the chain the edges close, `[a, b, a]`.
    Cycle(Vec<String>),
}

impl fmt::Display for ChildrenRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChildrenRefusal::NothingToCreate => f.write_str("nothing to create"),
            ChildrenRefusal::EmptyRef(position) => write!(f, "child {position} has no ref"),
            ChildrenRefusal::DuplicateRef(name) => write!(f, "duplicate ref `{name}`"),
            ChildrenRefusal::EmptyGoal(name) => write!(f, "child `{name}` needs a goal"),
            ChildrenRefusal::UnknownRef { from, to, unknown } => write!(
                f,
                "edge {from} -> {to} names `{unknown}`, which is not a child of the group"
            ),
            ChildrenRefusal::Cycle(chain) => write!(f, "cycle: {}", chain.join(" -> ")),
        }
    }
}

impl std::error::Error for ChildrenRefusal {}

/// The batch that creates `request`'s children under `group` (each with its ref) and then adds
/// its edges as `after` edges between the refs.
pub fn batch(group: TaskRef, request: ChildrenRequest) -> Result<GraphEditBatch, ChildrenRefusal> {
    if request.children.is_empty() {
        return Err(ChildrenRefusal::NothingToCreate);
    }
    let mut refs: BTreeSet<&str> = BTreeSet::new();
    for (index, child) in request.children.iter().enumerate() {
        let name = child.reference.as_str();
        if name.trim().is_empty() || name.starts_with('@') {
            return Err(ChildrenRefusal::EmptyRef(index + 1));
        }
        if !refs.insert(name) {
            return Err(ChildrenRefusal::DuplicateRef(name.to_string()));
        }
        if child.goal.trim().is_empty() {
            return Err(ChildrenRefusal::EmptyGoal(name.to_string()));
        }
    }
    for edge in &request.edges {
        for end in [&edge.from, &edge.to] {
            if !refs.contains(end.as_str()) {
                return Err(ChildrenRefusal::UnknownRef {
                    from: edge.from.clone(),
                    to: edge.to.clone(),
                    unknown: end.clone(),
                });
            }
        }
    }
    let order: Vec<&str> = request
        .children
        .iter()
        .map(|child| child.reference.as_str())
        .collect();
    if let Some(chain) = cycle(&order, &request.edges) {
        return Err(ChildrenRefusal::Cycle(chain));
    }
    let mut ops: Vec<GraphOp> = request
        .children
        .into_iter()
        .map(|child| GraphOp::Create {
            reference: Some(child.reference),
            parent: group.clone(),
            goal: child.goal,
            work_kind: child.work_kind,
            areas: child.areas,
            size: child.size,
            repositories: Vec::new(),
            todos: child.todos,
            body: child.body,
            plans: child.plans,
        })
        .collect();
    ops.extend(request.edges.into_iter().map(|edge| GraphOp::AddEdge {
        from: TaskRef::Ref(edge.from),
        to: TaskRef::Ref(edge.to),
        kind: EdgeKind::After,
        unblock: edge.unblock,
    }));
    Ok(GraphEditBatch { project: None, ops })
}

/// The first cycle of the edges, following each `from` to its `to`s from the refs in `order`:
/// the refs of the chain with the first repeated at the end.
fn cycle(order: &[&str], edges: &[ChildEdge]) -> Option<Vec<String>> {
    let mut next: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for edge in edges {
        next.entry(edge.from.as_str())
            .or_default()
            .push(edge.to.as_str());
    }
    let mut done: BTreeSet<&str> = BTreeSet::new();
    for start in order {
        let mut path: Vec<&str> = Vec::new();
        if let Some(chain) = visit(start, &next, &mut path, &mut done) {
            return Some(chain);
        }
    }
    None
}

fn visit<'a>(
    at: &'a str,
    next: &BTreeMap<&'a str, Vec<&'a str>>,
    path: &mut Vec<&'a str>,
    done: &mut BTreeSet<&'a str>,
) -> Option<Vec<String>> {
    if let Some(position) = path.iter().position(|step| *step == at) {
        let mut chain: Vec<String> = path[position..].iter().map(|s| s.to_string()).collect();
        chain.push(at.to_string());
        return Some(chain);
    }
    if done.contains(at) {
        return None;
    }
    path.push(at);
    for to in next.get(at).into_iter().flatten() {
        if let Some(chain) = visit(to, next, path, done) {
            return Some(chain);
        }
    }
    path.pop();
    done.insert(at);
    None
}
