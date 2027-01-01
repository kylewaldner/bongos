//! Check 4, `references`: every edge names a sibling and every todo workflow resolves. Parents
//! exist by construction of a parsed [`DefinitionTree`] (a folder without its parent's
//! `task.toml` does not parse, which check 1 reports). A `depends_on` id names a task of the
//! tree other than the holder, its ancestors and its descendants.

use std::collections::BTreeSet;

use super::no_cycle::dep_graph;
use super::outcome::CheckOutcome;
use crate::definitions::{DefinitionNode, DefinitionTree};
use crate::summary::{ChangeSummary, EdgeKind, edges_of};

/// Check 4 over `tree`. `workflow_resolves` says whether a workflow name resolves in the three
/// layers (the project's `workflows/`, the user's and the built-ins).
pub fn references(tree: &DefinitionTree, workflow_resolves: &dyn Fn(&str) -> bool) -> CheckOutcome {
    references_in(tree, None, workflow_resolves)
}

/// Check 4 over `tree`, the rebased tree of a landing. `change` is master's tree and the change's
/// summary: with it, a `depends_on` target the change removes is named by its path in master.
pub fn references_in(
    tree: &DefinitionTree,
    change: Option<(&DefinitionTree, &ChangeSummary)>,
    workflow_resolves: &dyn Fn(&str) -> bool,
) -> CheckOutcome {
    CheckOutcome::from_refusals(
        references_refusals(tree, change, workflow_resolves)
            .into_iter()
            .map(|refusal| refusal.line)
            .collect(),
    )
}

/// One refusal of check 4.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    /// The refusal as the check's outcome shows it.
    pub line: String,
    /// The workflow the refusal says does not exist, when it does.
    pub unresolved_workflow: Option<String>,
}

/// The refusals of [`references_in`], one per problem.
pub fn references_refusals(
    tree: &DefinitionTree,
    change: Option<(&DefinitionTree, &ChangeSummary)>,
    workflow_resolves: &dyn Fn(&str) -> bool,
) -> Vec<Reference> {
    let plain = |line: String| Reference {
        line,
        unresolved_workflow: None,
    };
    let mut refusals = Vec::new();
    for parent in tree.nodes() {
        let slugs: BTreeSet<&str> = parent
            .children
            .iter()
            .map(|child| child.slug.as_str())
            .collect();
        for child in &parent.children {
            for edge in edges_of(child) {
                if edge.target == child.slug || !slugs.contains(edge.target.as_str()) {
                    let relation = match edge.kind {
                        EdgeKind::After => "after",
                        EdgeKind::StackedOn => "stacked_on",
                        EdgeKind::DependsOn => continue,
                    };
                    refusals.push(plain(format!(
                        "{}: {relation} names {}, which is not a sibling",
                        child.slug, edge.target
                    )));
                }
            }
        }
    }
    refusals.extend(depends_on_refusals(tree, change).into_iter().map(plain));
    for node in tree.nodes() {
        for todo in &node.definition.todos {
            if let Some(workflow) = &todo.workflow
                && !workflow_resolves(workflow)
            {
                refusals.push(Reference {
                    unresolved_workflow: Some(workflow.clone()),
                    line: format!(
                        "{}: todo {} names workflow {workflow}, which does not exist",
                        if node.slug.is_empty() {
                            "the top group"
                        } else {
                            &node.slug
                        },
                        todo.name
                    ),
                });
            }
        }
    }
    refusals
}

/// Whether `ancestor` is a proper ancestor of `node` (the top group, whose folder is empty, is
/// the ancestor of every other task).
fn is_ancestor(ancestor: &DefinitionNode, node: &DefinitionNode) -> bool {
    if ancestor.folder == node.folder {
        return false;
    }
    ancestor.folder.is_empty() || node.folder.starts_with(&format!("{}/", ancestor.folder))
}

fn depends_on_refusals(
    tree: &DefinitionTree,
    change: Option<(&DefinitionTree, &ChangeSummary)>,
) -> Vec<String> {
    let nodes = tree.nodes();
    let graph = dep_graph(tree);
    let master_graph = change.map(|(master, _)| dep_graph(master));
    let mut refusals = Vec::new();
    for holder in &nodes {
        let holder_id = holder.definition.id.as_str();
        for edge in holder.definition.depends_on() {
            let target = nodes
                .iter()
                .find(|node| node.definition.id == edge.id)
                .filter(|target| {
                    target.definition.id != holder_id
                        && !is_ancestor(target, holder)
                        && !is_ancestor(holder, target)
                });
            if target.is_some() {
                continue;
            }
            let removed =
                change.is_some_and(|(_, summary)| summary.tasks_removed.contains(&edge.id));
            if removed {
                let target_path = master_graph
                    .as_ref()
                    .map_or_else(|| edge.id.clone(), |graph| graph.display_path(&edge.id));
                refusals.push(format!(
                    "{target_path} is removed while {} depends on it",
                    graph.display_path(holder_id)
                ));
            } else {
                let name = if holder.slug.is_empty() {
                    holder_id
                } else {
                    holder.slug.as_str()
                };
                refusals.push(format!(
                    "{name}: depends_on names {}, which is not a task of this project",
                    edge.id
                ));
            }
        }
    }
    refusals
}
