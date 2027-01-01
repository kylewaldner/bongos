//! Check 3, `no-cycle`: no sibling group's `after` and `stacked_on` edges close a cycle. Runs
//! the work model's own [`cycle`] over every sibling group, then the work model's [`DepGraph`]
//! over the whole tree for the cycles that cross levels through a `depends_on` edge.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use bongos_work_model::deps::{Chain, DepGraph, DepNode, Link};
use bongos_work_model::rules::{Place, cycle};
use bongos_work_model::store::Task;

use super::outcome::CheckOutcome;
use crate::definitions::{DefinitionNode, DefinitionTree};
use crate::split::{TaskStateRecord, join};
use crate::summary::{ChangeSummary, EdgeChange, EdgeKind, edges_of};

/// Check 3 over `tree`. Each cycle is reported once, named by the edge that closes it: an edge
/// the change adds (from `summary`) when one does, such as "cycle: tests after deploy closes build
/// -> deploy -> tests" (each arrow pointing from a task to one that comes after it).
pub fn no_cycle(tree: &DefinitionTree, summary: &ChangeSummary) -> CheckOutcome {
    CheckOutcome::from_refusals(no_cycle_refusals(tree, summary))
}

/// The refusals of [`no_cycle`], one per cycle.
pub fn no_cycle_refusals(tree: &DefinitionTree, summary: &ChangeSummary) -> Vec<String> {
    let added: BTreeSet<&EdgeChange> = summary.edges_added.iter().collect();
    let mut refusals = Vec::new();
    for node in tree.nodes() {
        if node.children.is_empty() {
            continue;
        }
        let siblings: Vec<Task> = node.children.iter().map(task_of).collect();
        let by_id: BTreeMap<&str, &DefinitionNode> = node
            .children
            .iter()
            .map(|child| (child.definition.id.as_str(), child))
            .collect();
        let mut edges: Vec<(usize, EdgeChange)> = node
            .children
            .iter()
            .enumerate()
            .flat_map(|(index, child)| {
                edges_of(child)
                    .into_iter()
                    .filter(|edge| edge.kind != EdgeKind::DependsOn)
                    .map(move |e| (index, e))
            })
            .collect();
        // Added edges first, so a cycle is named by the edge the change brings.
        edges.sort_by_key(|(_, edge)| !added.contains(edge));
        let mut reported: BTreeSet<BTreeSet<String>> = BTreeSet::new();
        for (index, edge) in edges {
            let task = &siblings[index];
            let Some(file) = task.file.as_ref() else {
                continue;
            };
            let place = Place {
                task,
                siblings: &siblings,
                ancestors: Vec::new(),
                project: None,
            };
            let Some(mut chain) = cycle(&place, file, &edge.target) else {
                continue;
            };
            if !reported.insert(chain.iter().cloned().collect()) {
                continue;
            }
            // `chain` runs from the task along its edges back to itself; shown in the order the
            // work flows, without the repeated task.
            chain.pop();
            chain.reverse();
            let from = by_id
                .get(edge.task.as_str())
                .map_or(edge.task.as_str(), |node| node.slug.as_str());
            let relation = edge.kind.display();
            refusals.push(format!(
                "cycle: {from} {relation} {} closes {}",
                edge.target,
                chain.join(" -> ")
            ));
        }
    }
    refusals.extend(cross_level_cycles(tree, &added));
    refusals
}

/// The dependency graph of a definition tree, as the work model builds it from a project.
pub fn dep_graph(tree: &DefinitionTree) -> DepGraph {
    let mut nodes = Vec::new();
    for node in tree.nodes() {
        let parent = tree.nodes().into_iter().find(|candidate| {
            candidate
                .children
                .iter()
                .any(|child| child.folder == node.folder)
        });
        let siblings_after = parent
            .iter()
            .flat_map(|parent| parent.children.iter())
            .filter(|sibling| {
                let definition = &node.definition;
                definition
                    .after
                    .iter()
                    .any(|edge| edge.task == sibling.slug)
                    || definition
                        .stacked_on
                        .iter()
                        .any(|edge| edge.task == sibling.slug)
            })
            .map(|sibling| sibling.definition.id.clone())
            .collect();
        nodes.push(DepNode {
            id: node.definition.id.clone(),
            parent: parent.map(|parent| parent.definition.id.clone()),
            slug: node.slug.clone(),
            goal: node.definition.goal.clone(),
            children: node
                .children
                .iter()
                .map(|child| child.definition.id.clone())
                .collect(),
            siblings_after,
            depends_on: node
                .definition
                .depends_on()
                .into_iter()
                .map(|edge| edge.id)
                .collect(),
        });
    }
    DepGraph::from_nodes(nodes)
}

/// The cycles of the whole tree that hold a `depends_on` link (a cycle of sibling edges alone is
/// the group check's), each as the chain text of the dependency graph, starting at an added edge
/// when the change adds one to the cycle.
fn cross_level_cycles(tree: &DefinitionTree, added: &BTreeSet<&EdgeChange>) -> Vec<String> {
    let graph = dep_graph(tree);
    graph
        .cycles()
        .into_iter()
        .filter(|chain| chain.steps.iter().any(|(_, link)| *link == Link::DependsOn))
        .map(|chain| start_at_added(chain, added).text(&graph))
        .collect()
}

/// `chain` turned to start at a `depends_on` step the change adds, if it has one.
fn start_at_added(chain: Chain, added: &BTreeSet<&EdgeChange>) -> Chain {
    let count = chain.steps.len();
    let first = (0..count).find(|&index| {
        let (task, link) = &chain.steps[index];
        *link == Link::DependsOn
            && added.iter().any(|edge| {
                edge.kind == EdgeKind::DependsOn
                    && edge.task == *task
                    && edge.target == chain.steps[(index + 1) % count].0
            })
    });
    match first {
        Some(index) if index > 0 => {
            let mut steps = chain.steps;
            steps.rotate_left(index);
            Chain { steps }
        }
        _ => chain,
    }
}

/// The work-model task of a definition node, with no state, for the edge walk.
fn task_of(node: &DefinitionNode) -> Task {
    Task {
        slug: node.slug.clone(),
        dir: PathBuf::from(&node.folder),
        definition: Some(PathBuf::from(&node.folder)),
        pending: None,
        needs_conversion: false,
        done_hold: None,
        file: Some(join(node.definition.clone(), TaskStateRecord::default())),
        artifacts: None,
        errors: Vec::new(),
        broken_edges: Vec::new(),
        files: BTreeMap::new(),
        hashes: BTreeMap::new(),
        children: Vec::new(),
    }
}
