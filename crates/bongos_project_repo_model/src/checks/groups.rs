//! The `group-branches` check: a change keeps the rules of branch-owning groups (tasks with a
//! `[group_branch]`), in the words the work-model commands use. Over the new tree: branch groups
//! do not nest, have no todos, and nothing under one is stacked on a sibling. Against master and
//! the live facts: a `group_branch` is not added (nor its name or repository changed) while a
//! child is started, and no child is added under a group whose finish has started. Removing a
//! started child is the `started-unchanged` check's to refuse. The check writes nothing.

use std::collections::BTreeSet;

use bongos_work_model::rules::{GROUP_BRANCH_STACKED_ON, group_branch_nested, group_branch_todos};

use super::live::LiveFacts;
use super::outcome::{CheckOutcome, CheckPhase};
use crate::definitions::{DefinitionNode, DefinitionTree};

/// When the `group-branches` check runs: before the queue, beside `started-unchanged`.
pub const GROUP_BRANCHES_PHASE: CheckPhase = CheckPhase::BeforeQueue;

/// What the `group-branches` check reads.
pub struct GroupsInput<'a> {
    pub master: &'a DefinitionTree,
    pub new: &'a DefinitionTree,
    pub live: &'a LiveFacts,
}

/// The refusal when a `group_branch` is added or retargeted while `child` of `group` is started.
pub fn group_started_child(group: &str, child: &str) -> String {
    format!("{group} has a started child {child}")
}

/// The refusal when a child is added under `group` after its finish started.
pub fn group_finish_has_started(group: &str) -> String {
    format!("the finish of {group} has started; stop it first")
}

/// The `group-branches` check.
pub fn group_branches(input: &GroupsInput) -> CheckOutcome {
    let mut refusals = Vec::new();
    if let Some(top) = &input.new.top {
        visit(top, None, input, &mut refusals);
    }
    let mut seen = BTreeSet::new();
    refusals.retain(|refusal| seen.insert(refusal.clone()));
    CheckOutcome::from_refusals(refusals)
}

fn visit(
    node: &DefinitionNode,
    above: Option<&DefinitionNode>,
    input: &GroupsInput,
    refusals: &mut Vec<String>,
) {
    let name = task_name(node);
    let definition = &node.definition;
    if let Some(group) = above {
        if definition.group_branch.is_some() || !node.children.is_empty() {
            refusals.push(group_branch_nested(&name, &task_name(group)));
        }
        if definition.stacked_on.is_some() {
            refusals.push(GROUP_BRANCH_STACKED_ON.to_string());
        }
    }
    let mut inner_above = above;
    if definition.group_branch.is_some() {
        if !definition.todos.is_empty() {
            refusals.push(group_branch_todos(&name));
        }
        refusals.extend(live_refusals(node, &name, input));
        if inner_above.is_none() {
            inner_above = Some(node);
        }
    }
    for child in &node.children {
        visit(child, inner_above, input, refusals);
    }
}

/// The refusals of the branch group `group` that read master and the live facts.
fn live_refusals(group: &DefinitionNode, name: &str, input: &GroupsInput) -> Vec<String> {
    let id = group.definition.id.as_str();
    let before = input.master.node(id);
    let descendants = descendants_of(group);
    let mut refusals = Vec::new();
    let branch_changed = match (
        before.and_then(|node| node.definition.group_branch.as_deref()),
        group.definition.group_branch.as_deref(),
    ) {
        (Some(old), Some(new)) => old.name != new.name || old.repository != new.repository,
        _ => true,
    };
    if branch_changed {
        for child in &descendants {
            if input.live.started(&child.definition.id) {
                refusals.push(group_started_child(name, &task_name(child)));
            }
        }
    }
    if input.live.group_finish_started(id) {
        let had: BTreeSet<&str> = before
            .map(descendants_of)
            .unwrap_or_default()
            .into_iter()
            .map(|node| node.definition.id.as_str())
            .collect();
        if descendants
            .iter()
            .any(|child| !had.contains(child.definition.id.as_str()))
        {
            refusals.push(group_finish_has_started(name));
        }
    }
    refusals
}

/// Every task below `node`, depth first, without `node` itself.
fn descendants_of(node: &DefinitionNode) -> Vec<&DefinitionNode> {
    let mut nodes = Vec::new();
    let mut stack: Vec<&DefinitionNode> = node.children.iter().rev().collect();
    while let Some(next) = stack.pop() {
        nodes.push(next);
        stack.extend(next.children.iter().rev());
    }
    nodes
}

fn task_name(node: &DefinitionNode) -> String {
    if node.slug.is_empty() {
        format!("the top group ({})", node.definition.id)
    } else {
        node.slug.clone()
    }
}
