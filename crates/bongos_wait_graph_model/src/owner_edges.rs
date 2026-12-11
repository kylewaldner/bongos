//! The owner edges the pools' deadlock check adds to its own graph: owner `from` cannot progress
//! until owner `to` does, through waits that are not pools.
//!
//! A pool owner is a run that appears in a pool table: the owner of a [`ItemRef::PoolPath`] item,
//! or a run with an edge to a [`ItemRef::PoolRequest`]. From each pool owner's `Run` item a
//! breadth-first search follows every edge that is not `Pool` or `Holder` (the pools' own graph
//! has those), does not step into pool paths or requests, and stops at the first run on each
//! branch that is itself a pool owner; so run -> task -> run gives one edge between the two runs.
//! `through` is the path's sentence (as [`crate::Chain::text`] words it, without the start), and
//! `project` the project of the start's pool paths, else of the end's, else empty (the writer
//! knows the project of the facts it classified). Sorted, one edge per pair of owners.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use bongos_pools_model::OwnerKey;

use crate::classify::{Graph, To};
use crate::text::to_item;
use crate::{EdgeKind, ItemRef, OwnerEdge};

pub(crate) fn owner_edges(graph: &Graph) -> Vec<OwnerEdge> {
    let mut owners: BTreeSet<&str> = BTreeSet::new();
    let mut projects: BTreeMap<&str, &str> = BTreeMap::new();
    for item in &graph.items {
        if let ItemRef::PoolPath { project, path } = item {
            owners.insert(&path.owner.0);
            projects.entry(&path.owner.0).or_insert(project);
        }
    }
    for edge in &graph.edges {
        if let (ItemRef::Run(run), To::Item(to)) = (graph.items[edge.from], edge.to)
            && matches!(graph.items[to], ItemRef::PoolRequest { .. })
        {
            owners.insert(run);
        }
    }
    let pool_owner = |item: usize| match graph.items[item] {
        ItemRef::Run(run) => owners.contains(run.as_str()),
        _ => false,
    };

    let mut found = Vec::new();
    for start in 0..graph.items.len() {
        let ItemRef::Run(from) = graph.items[start] else {
            continue;
        };
        if !pool_owner(start) {
            continue;
        }
        let mut parent: BTreeMap<usize, usize> = BTreeMap::new();
        let mut queue = VecDeque::from([start]);
        while let Some(item) = queue.pop_front() {
            for &id in &graph.out[item] {
                let edge = &graph.edges[id];
                let To::Item(to) = edge.to else { continue };
                if matches!(edge.kind, EdgeKind::Pool | EdgeKind::Holder)
                    || to == start
                    || parent.contains_key(&to)
                {
                    continue;
                }
                parent.insert(to, id);
                if pool_owner(to) {
                    let ItemRef::Run(to_run) = graph.items[to] else {
                        continue;
                    };
                    let project = projects
                        .get(from.as_str())
                        .or_else(|| projects.get(to_run.as_str()))
                        .copied()
                        .unwrap_or_default();
                    found.push(OwnerEdge {
                        project: project.to_string(),
                        from: OwnerKey(from.clone()),
                        to: OwnerKey(to_run.clone()),
                        through: through(graph, &parent, to),
                    });
                } else if !matches!(
                    graph.items[to],
                    ItemRef::PoolPath { .. } | ItemRef::PoolRequest { .. }
                ) {
                    queue.push_back(to);
                }
            }
        }
    }
    found.sort_by(|a, b| {
        (&a.project, &a.from, &a.to, &a.through).cmp(&(&b.project, &b.from, &b.to, &b.through))
    });
    found.dedup_by(|a, b| a.from == b.from && a.to == b.to);
    found
}

/// The sentence from the start's first edge to `end`: "waits for prerequisite T, which waits for
/// its owner R".
fn through(graph: &Graph, parent: &BTreeMap<usize, usize>, end: usize) -> String {
    let mut steps = Vec::new();
    let mut at = end;
    while let Some(&id) = parent.get(&at) {
        steps.push(id);
        at = graph.edges[id].from;
    }
    steps.reverse();
    steps
        .iter()
        .map(|&id| {
            let edge = &graph.edges[id];
            let To::Item(to) = edge.to else {
                return String::new();
            };
            to_item(&graph.link(edge.from, Some(id)), &graph.labels[to])
        })
        .collect::<Vec<_>>()
        .join(", which ")
}
