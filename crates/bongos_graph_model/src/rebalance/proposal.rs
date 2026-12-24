//! The rebalancer's proposal (the JSON an agent writes), its check ([`verify`]) and its pure
//! application ([`apply_proposal`], [`plan_split`]), which returns the definition changes to land
//! and writes nothing. A proposal is applied whole or refused whole: every problem is collected
//! first, and the ops are built only when there is none, so a refused proposal returns no op.
//!
//! Entries apply in a fixed order to an in-memory copy of the tree: areas, sizes, edges, splits.
//! A split's new tasks copy the split task's areas and size as the earlier entries left them.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;

use bongos_project_repo_model::checks::dep_graph;
use bongos_project_repo_model::checks::split_goal;
use bongos_project_repo_model::layout::{DOCUMENTS_DIR, TASK_FILE, TASKS_DIR};
use bongos_project_repo_model::moves::child_folder;
use bongos_project_repo_model::{
    ChangeSummary, DefinitionNode, DefinitionOp, DefinitionTree, RelPath, TaskDefinition,
    TaskStateRecord, TodoDefinition, join,
};
use bongos_work_model::commands::{default_unblock, free_slug};
use bongos_work_model::derive::child_order;
use bongos_work_model::rules::{self, Place};
use bongos_work_model::slug::slugify;
use bongos_work_model::store::Task;
use bongos_work_model::{CrossEdge, Edge, EdgeScope, Extra, StackedOn, TaskFile, TaskId};
use serde::{Deserialize, Serialize};

use crate::apply::StartedFacts;
use crate::ops::EdgeKind;

/// The one key of a task's extra fields a split's new tasks copy.
const CHECKS_KEY: &str = "checks";

/// What a proposal may change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bound {
    /// A landing's amendment: `after`, `stacked_on`, `areas` and `size` of unstarted tasks the
    /// author's part adds or redefines, and splits of unstarted leaves it adds into child
    /// folders. No lane rules.
    Amendment,
    /// A rebalance of the whole project: those fields of any unstarted task, splits of
    /// unstarted leaves and groups, and lane rules.
    Full,
}

/// The run a proposal comes from.
pub struct ProposalCtx<'a> {
    pub bound: Bound,
    /// The change the run lands (for an amendment, the author's part).
    pub change: &'a ChangeSummary,
    pub live: &'a dyn StartedFacts,
    /// A new UUID v7 task id, for the tasks a split creates.
    pub new_id: &'a dyn Fn() -> TaskId,
    /// Which tasks an edge may join; follows `work.cross_task_edges`.
    pub edge_scope: EdgeScope,
}

/// What the rebalancer proposes. Tasks are named by id.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<ProposedEdge>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub areas: Vec<ProposedAreas>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sizes: Vec<ProposedSize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub splits: Vec<ProposedSplit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_rules: Option<LaneRules>,
}

/// An edge to add (`add`) or remove, held by `from` and naming its sibling `to`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedEdge {
    pub from: TaskId,
    pub to: TaskId,
    pub kind: EdgeKind,
    pub add: bool,
    pub reason: String,
}

/// The task's own area tags, replaced.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedAreas {
    pub task: TaskId,
    pub areas: Vec<String>,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedSize {
    pub task: TaskId,
    pub size: u32,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedSplit {
    pub task: TaskId,
    pub parts: Vec<SplitPart>,
    pub reason: String,
}

/// One part of a split: todos of a leaf (by todo id), or children of a group (by task id).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SplitPart {
    Todos(TodosPart),
    Children(ChildrenPart),
}

/// A new child of the split leaf holding `todos`. `areas` and `size` default to the leaf's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodosPart {
    pub todos: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub areas: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
}

/// Children of the split group. The first part stays; the second moves to a new sibling group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChildrenPart {
    pub children: Vec<TaskId>,
}

/// Entries for `lanes.toml`'s `[[pin]]` and `[[exempt]]` tables, written by a later step.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaneRules {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pins: Vec<PinRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exempt: Vec<ExemptRule>,
    pub reason: String,
}

/// A `[[pin]]`: the task and a lane or a kind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinRule {
    pub task: TaskId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// An `[[exempt]]`: tags, or tasks, that may run together.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExemptRule {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<TaskId>,
}

/// A split as applied: the split task and the tasks its parts became, in part order. A leaf's
/// parts are new children; a group's are the group itself and the new sibling group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedSplit {
    pub task: TaskId,
    pub parts: Vec<TaskId>,
    pub reason: String,
}

/// What a proposal does. Nothing is written: a later step writes `ops` into the working copy and
/// `lane_rules` into `lanes.toml`.
#[derive(Clone, Debug, PartialEq)]
pub struct ProposalApplied {
    /// Moves first, then writes (sorted by path). Nothing is deleted.
    pub ops: Vec<DefinitionOp>,
    pub lane_rules: Option<LaneRules>,
    pub edges: Vec<ProposedEdge>,
    pub tags: Vec<ProposedAreas>,
    pub sizes: Vec<ProposedSize>,
    pub splits: Vec<AppliedSplit>,
}

/// Why a proposal is refused: every problem found, for the agent's revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProposalRefusal {
    pub problems: Vec<String>,
}

impl fmt::Display for ProposalRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.problems.join("\n"))
    }
}

impl std::error::Error for ProposalRefusal {}

/// The problems of `proposal` against `tree` within `ctx.bound`, as text for the agent; empty
/// when it would apply. Every task an entry changes exists and is not started or held; every
/// reason is set; splits preserve todo ids exactly; no edge closes a cycle.
pub fn verify(tree: &DefinitionTree, proposal: &Proposal, ctx: &ProposalCtx) -> Vec<String> {
    match apply_proposal(tree, proposal, ctx) {
        Ok(_) => Vec::new(),
        Err(refusal) => refusal.problems,
    }
}

/// Applies `proposal` to `tree` (the definitions the run lands on) within `ctx.bound`. Pure:
/// it returns the ops to write, or every problem and no op.
pub fn apply_proposal(
    tree: &DefinitionTree,
    proposal: &Proposal,
    ctx: &ProposalCtx,
) -> Result<ProposalApplied, ProposalRefusal> {
    let mut work = Work::new(tree, ctx);
    work.duplicates(proposal);
    for entry in &proposal.areas {
        let what = format!("areas of {}", entry.task);
        work.reason(&what, &entry.reason);
        let result = work.set_areas(entry);
        work.note(&what, result);
    }
    for entry in &proposal.sizes {
        let what = format!("size of {}", entry.task);
        work.reason(&what, &entry.reason);
        let result = work.set_size(entry);
        work.note(&what, result);
    }
    for entry in &proposal.edges {
        let verb = if entry.add { "add" } else { "remove" };
        let what = format!(
            "{verb} {} edge {} -> {}",
            entry.kind.as_str(),
            entry.from,
            entry.to
        );
        work.reason(&what, &entry.reason);
        let result = work.edge(entry);
        work.note(&what, result);
    }
    let mut splits = Vec::new();
    for entry in &proposal.splits {
        let what = format!("split of {}", entry.task);
        work.reason(&what, &entry.reason);
        match work.split(&entry.task, &entry.parts) {
            Ok(parts) => splits.push(AppliedSplit {
                task: entry.task.clone(),
                parts,
                reason: entry.reason.clone(),
            }),
            Err(problem) => work.problems.push(format!("{what}: {problem}")),
        }
    }
    if let Some(rules) = &proposal.lane_rules {
        work.reason("lane rules", &rules.reason);
        let result = work.lane_rules(rules);
        work.note("lane rules", result);
    }
    let ops = work.finish()?;
    Ok(ProposalApplied {
        ops,
        lane_rules: proposal.lane_rules.clone(),
        edges: proposal.edges.clone(),
        tags: proposal.areas.clone(),
        sizes: proposal.sizes.clone(),
        splits,
    })
}

/// The ops that split `task` of `tree` into `parts` within `ctx.bound`, or every problem.
///
/// A leaf splits by todos: each part becomes a new child folder holding the listed todos (ids
/// and text as they are, in the leaf's order), every todo in exactly one part, and the leaf
/// becomes their group. A child's id is new and its goal is its todos' names joined with "; ";
/// it copies `kind`, `work_kind`, `repository`, `repositories`, `merge_is_ship`, `checks`,
/// `schema`, `created`, `areas` and `size` from the leaf, and only `areas` and `size` may differ
/// (by the part's `areas` and `size`). In an amendment only a leaf the change adds splits. A
/// leaf in a stack (stacked on a sibling, or with a sibling stacked on it) is refused, because a
/// group is never stackable. The new children have no edges between them: todos that ran in
/// order in the leaf run in parallel after the split, unless the same proposal adds edges.
///
/// With [`Bound::Full`] a group splits by children into two parts: its head, which stays, and a
/// contiguous tail of its children in child order, which moves into a new sibling group created
/// after it (an `after` edge on the new group naming the original, which keeps its id). The
/// tail's `after` edges to the head are dropped (the new group's edge covers them), and every
/// sibling with an edge to the original gains the same edge to the new group. A tail child
/// stacked on a head child, and an `after` edge the same proposal adds from a tail child to a
/// head child, are refused. The planner never adds or drops a check entry.
pub fn plan_split(
    tree: &DefinitionTree,
    task: &str,
    parts: &[SplitPart],
    ctx: &ProposalCtx,
) -> Result<Vec<DefinitionOp>, ProposalRefusal> {
    let mut work = Work::new(tree, ctx);
    if let Err(problem) = work.split(task, parts) {
        work.problems.push(format!("split of {task}: {problem}"));
    }
    work.finish()
}

/// Where a task file of the original tree sits after the moves so far.
struct IndexEntry {
    id: TaskId,
    folder: String,
}

struct Work<'c, 'a> {
    ctx: &'c ProposalCtx<'a>,
    tree: DefinitionTree,
    original: BTreeMap<TaskId, TaskDefinition>,
    index: Vec<IndexEntry>,
    moves: Vec<(String, String)>,
    /// The tasks the change adds or redefines.
    part: BTreeSet<TaskId>,
    added: BTreeSet<TaskId>,
    /// The tasks a split made.
    created: BTreeSet<TaskId>,
    /// Each edge the proposal adds, by holder id and target slug, for the cycle check.
    new_edges: Vec<(TaskId, String)>,
    problems: Vec<String>,
}

impl<'c, 'a> Work<'c, 'a> {
    fn new(tree: &DefinitionTree, ctx: &'c ProposalCtx<'a>) -> Self {
        let nodes = tree.nodes();
        Self {
            ctx,
            tree: tree.clone(),
            original: nodes
                .iter()
                .map(|node| (node.definition.id.clone(), node.definition.clone()))
                .collect(),
            index: nodes
                .iter()
                .map(|node| IndexEntry {
                    id: node.definition.id.clone(),
                    folder: node.folder.clone(),
                })
                .collect(),
            moves: Vec::new(),
            part: ctx
                .change
                .tasks_added
                .iter()
                .chain(&ctx.change.tasks_redefined)
                .cloned()
                .collect(),
            added: ctx.change.tasks_added.iter().cloned().collect(),
            created: BTreeSet::new(),
            new_edges: Vec::new(),
            problems: Vec::new(),
        }
    }

    fn note(&mut self, what: &str, result: Result<(), String>) {
        if let Err(problem) = result {
            self.problems.push(format!("{what}: {problem}"));
        }
    }

    fn reason(&mut self, what: &str, reason: &str) {
        if reason.trim().is_empty() {
            self.problems.push(format!("{what}: the reason is empty"));
        }
    }

    /// A task named by more than one areas, sizes or splits entry is ambiguous.
    fn duplicates(&mut self, proposal: &Proposal) {
        let lists: [(&str, Vec<&TaskId>); 3] = [
            (
                "areas",
                proposal.areas.iter().map(|entry| &entry.task).collect(),
            ),
            (
                "sizes",
                proposal.sizes.iter().map(|entry| &entry.task).collect(),
            ),
            (
                "splits",
                proposal.splits.iter().map(|entry| &entry.task).collect(),
            ),
        ];
        for (list, tasks) in lists {
            let mut seen = BTreeSet::new();
            for task in tasks {
                if !seen.insert(task) {
                    self.problems
                        .push(format!("{list}: task {task} is named more than once"));
                }
            }
        }
    }

    fn node(&self, id: &str) -> Result<&DefinitionNode, String> {
        self.tree
            .node(id)
            .ok_or_else(|| format!("unknown task {id}"))
    }

    fn node_mut(&mut self, id: &str) -> Result<&mut DefinitionNode, String> {
        self.tree
            .top
            .as_mut()
            .and_then(|top| find_mut(top, id))
            .ok_or_else(|| format!("unknown task {id}"))
    }

    /// Runs the Work model rule `check` on the task `id` and its file, at its place in the tree as
    /// the entries so far left it: its siblings and its ancestors, parent first. The project's
    /// single repository, when project.toml names exactly one in `repositories`, is lent to the
    /// top group when it names no `repository`, so it is inherited last, as the Work model's is.
    fn at_place<R>(
        &self,
        id: &str,
        check: impl FnOnce(&Place, &TaskFile) -> R,
    ) -> Result<R, String> {
        let mut chain = Vec::new();
        let found = self
            .tree
            .top
            .as_ref()
            .is_some_and(|top| path_to(top, id, &mut chain));
        let Some((node, above)) = chain.split_last().filter(|_| found) else {
            return Err(format!("unknown task {id}"));
        };
        let siblings: Vec<Task> = match above.last() {
            Some(parent) => parent.children.iter().map(as_task).collect(),
            None => vec![as_task(node)],
        };
        let ancestors: Vec<Task> = above
            .iter()
            .rev()
            .map(|ancestor| {
                let mut task = as_task(ancestor);
                if ancestor.folder.is_empty()
                    && let Some(file) = task.file.as_mut()
                    && file.repository.is_none()
                    && let Some(project) = self.tree.project.as_ref()
                    && let [only] = project.repositories.as_slice()
                {
                    file.repository = Some(only.clone());
                }
                task
            })
            .collect();
        let task = siblings
            .iter()
            .find(|task| task.id() == Some(id))
            .ok_or_else(|| format!("unknown task {id}"))?;
        let file = task
            .file
            .as_ref()
            .ok_or_else(|| format!("task {id} has no definition"))?;
        let place = Place {
            task,
            siblings: &siblings,
            ancestors: ancestors.iter().collect(),
            project: None,
        };
        Ok(check(&place, file))
    }

    fn parent_id(&self, id: &str) -> Option<TaskId> {
        self.tree
            .nodes()
            .into_iter()
            .find(|node| node.children.iter().any(|child| child.definition.id == id))
            .map(|node| node.definition.id.clone())
    }

    /// A task an entry changes: it exists, is not the top group, held or started, and in an
    /// amendment the change adds or redefines it.
    fn changeable(&self, id: &str) -> Result<(), String> {
        if self.node(id)?.folder.is_empty() {
            return Err("the top group cannot be changed".to_string());
        }
        if let Some(reason) = self.ctx.live.held(id) {
            return Err(format!("task {id} is held: {reason}"));
        }
        if self.ctx.live.started(id) {
            return Err(format!("task {id} is started"));
        }
        if self.ctx.bound == Bound::Amendment && !self.part.contains(id) {
            return Err(format!(
                "task {id} is outside the amendment: the change does not add or redefine it"
            ));
        }
        Ok(())
    }

    fn set_areas(&mut self, entry: &ProposedAreas) -> Result<(), String> {
        self.changeable(&entry.task)?;
        check_tags(&entry.areas)?;
        let mut subtree = Vec::new();
        collect_ids(self.node(&entry.task)?, &mut subtree);
        if let Some(started) = subtree.iter().find(|task| self.ctx.live.started(task)) {
            return Err(format!(
                "task {} has the started descendant {started}, so its areas cannot change",
                entry.task
            ));
        }
        self.node_mut(&entry.task)?.definition.areas = entry.areas.clone();
        Ok(())
    }

    fn set_size(&mut self, entry: &ProposedSize) -> Result<(), String> {
        self.changeable(&entry.task)?;
        if entry.size == 0 {
            return Err("a size is at least 1".to_string());
        }
        self.node_mut(&entry.task)?.definition.size = Some(entry.size);
        Ok(())
    }

    fn edge(&mut self, entry: &ProposedEdge) -> Result<(), String> {
        let (from, to) = (entry.from.as_str(), entry.to.as_str());
        self.changeable(from)?;
        let target = self.node(to)?.slug.clone();
        if from == to {
            return Err(format!("{from} cannot have an edge to itself"));
        }
        let kind = entry.kind;
        let siblings = self.parent_id(from).is_some() && self.parent_id(from) == self.parent_id(to);
        if !siblings {
            if self.parent_id(from).is_none() || self.ctx.edge_scope == EdgeScope::Siblings {
                return Err(format!("edges join siblings only: {from} and {to}"));
            }
            if kind == EdgeKind::StackedOn {
                return Err("stacked on joins siblings only".to_string());
            }
            return self.cross_edge(entry);
        }
        if entry.add && self.ctx.edge_scope == EdgeScope::Project {
            self.check_dependency_cycle(from, to)?;
        }
        if entry.add {
            let current = &self.node(from)?.definition;
            if holds_edge_to(current, &target) {
                return Err(format!("{from} already has an edge to {to}"));
            }
            if let EdgeKind::StackedOn = kind {
                if current.stacked_on.is_some() {
                    return Err(format!(
                        "{from} is already stacked on a sibling; a task has at most one"
                    ));
                }
                // Both ends stackable and in one repository, by the Work model's rules.
                self.at_place(from, |place, file| {
                    let sibling = place
                        .sibling(&target)
                        .ok_or_else(|| format!("unknown task {to}"))?;
                    rules::check_edge(place, file, sibling, kind.to_rules())
                })??;
            }
        }
        let definition = &mut self.node_mut(from)?.definition;
        if entry.add {
            let unblock = default_unblock(kind.to_rules());
            match kind {
                EdgeKind::After => definition.after.push(Edge {
                    task: target.clone(),
                    unblock,
                    extra: Extra::new(),
                }),
                EdgeKind::StackedOn => {
                    definition.stacked_on = Some(StackedOn {
                        task: target.clone(),
                        unblock,
                        extra: Extra::new(),
                    });
                }
            }
            self.new_edges.push((from.to_string(), target));
        } else {
            let removed = match kind {
                EdgeKind::After => {
                    let before = definition.after.len();
                    definition.after.retain(|edge| edge.task != target);
                    definition.after.len() != before
                }
                EdgeKind::StackedOn => {
                    let names = definition
                        .stacked_on
                        .as_ref()
                        .is_some_and(|edge| edge.task == target);
                    if names {
                        definition.stacked_on = None;
                    }
                    names
                }
            };
            if !removed {
                return Err(format!("{from} has no {} edge to {to}", kind.as_str()));
            }
        }
        Ok(())
    }

    /// An `after` edge between tasks that are not siblings: a `depends_on` entry on `from`.
    fn cross_edge(&mut self, entry: &ProposedEdge) -> Result<(), String> {
        let (from, to) = (entry.from.as_str(), entry.to.as_str());
        let mut edges = self.node(from)?.definition.depends_on();
        if entry.add {
            if edges.iter().any(|edge| edge.id == to) {
                return Err(format!("{from} already has an edge to {to}"));
            }
            self.check_dependency_cycle(from, to)?;
            edges.push(CrossEdge {
                id: to.to_string(),
                unblock: default_unblock(entry.kind.to_rules()),
                extra: Extra::new(),
            });
        } else {
            let before = edges.len();
            edges.retain(|edge| edge.id != to);
            if edges.len() == before {
                return Err(format!(
                    "{from} has no {} edge to {to}",
                    entry.kind.as_str()
                ));
            }
        }
        self.node_mut(from)?.definition.set_depends_on(&edges);
        Ok(())
    }

    /// Refuses an edge from `from` to `to` that closes a dependency cycle, naming the chain.
    fn check_dependency_cycle(&self, from: &str, to: &str) -> Result<(), String> {
        let graph = dep_graph(&self.tree);
        match graph.cycle_with(from, to) {
            Some(chain) => Err(chain.text(&graph)),
            None => Ok(()),
        }
    }

    fn split(&mut self, task: &str, parts: &[SplitPart]) -> Result<Vec<TaskId>, String> {
        let todos: Vec<&TodosPart> = parts
            .iter()
            .filter_map(|part| match part {
                SplitPart::Todos(part) => Some(part),
                SplitPart::Children(_) => None,
            })
            .collect();
        let children: Vec<&ChildrenPart> = parts
            .iter()
            .filter_map(|part| match part {
                SplitPart::Children(part) => Some(part),
                SplitPart::Todos(_) => None,
            })
            .collect();
        if self.created.contains(task) {
            return Err(format!("task {task} is not a task of the tree"));
        }
        match (todos.is_empty(), children.is_empty()) {
            (false, true) => self.split_leaf(task, &todos),
            (true, false) => self.split_group(task, &children),
            (true, true) => Err("a split needs at least two parts".to_string()),
            (false, false) => Err("the parts mix todos and children".to_string()),
        }
    }

    fn split_leaf(&mut self, id: &str, parts: &[&TodosPart]) -> Result<Vec<TaskId>, String> {
        self.changeable(id)?;
        let node = self.node(id)?.clone();
        if !node.children.is_empty() {
            return Err(format!("task {id} is a group; a group splits by children"));
        }
        // The leaf becomes a group, and a group is never stackable.
        self.at_place(id, rules::check_not_stacked)??;
        if self.ctx.bound == Bound::Amendment && !self.added.contains(id) {
            return Err(format!(
                "an amendment splits only a leaf the change adds, and the change does not add {id}"
            ));
        }
        if parts.len() < 2 {
            return Err("a split needs at least two parts".to_string());
        }
        let mut todos: BTreeMap<&str, &TodoDefinition> = BTreeMap::new();
        for todo in &node.definition.todos {
            let todo_id = todo
                .id
                .as_deref()
                .ok_or_else(|| format!("todo `{}` has no id, so it cannot be split", todo.name))?;
            todos.insert(todo_id, todo);
        }
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for (number, part) in parts.iter().enumerate() {
            let number = number + 1;
            if part.todos.is_empty() {
                return Err(format!("part {number} holds no todo"));
            }
            for todo in &part.todos {
                if !todos.contains_key(todo.as_str()) {
                    return Err(format!("part {number}: {todo} is not a todo of {id}"));
                }
                if !seen.insert(todo) {
                    return Err(format!("todo {todo} is in more than one part"));
                }
            }
            if part.size == Some(0) {
                return Err(format!("part {number}: a size is at least 1"));
            }
            if let Some(areas) = &part.areas {
                check_tags(areas).map_err(|problem| format!("part {number}: {problem}"))?;
            }
        }
        if let Some(missing) = todos.keys().find(|todo| !seen.contains(*todo)) {
            return Err(format!("todo {missing} is in no part"));
        }

        let source = &node.definition;
        let mut taken = self.taken_slugs(&node);
        let mut made: Vec<DefinitionNode> = Vec::new();
        for part in parts {
            let held: Vec<TodoDefinition> = source
                .todos
                .iter()
                .filter(|todo| {
                    todo.id
                        .as_ref()
                        .is_some_and(|todo_id| part.todos.contains(todo_id))
                })
                .cloned()
                .collect();
            let goal = split_goal(held.iter().map(|todo| todo.name.as_str()));
            let new = self.new_task_id(&made)?;
            let slug = take_slug(&goal, &mut taken);
            let mut definition = product(source, new, goal, held);
            if let Some(areas) = &part.areas {
                definition.areas = areas.clone();
            }
            if let Some(size) = part.size {
                definition.size = Some(size);
            }
            made.push(DefinitionNode {
                folder: child_folder(&node.folder, &slug),
                slug,
                definition,
                children: Vec::new(),
            });
        }
        let ids: Vec<TaskId> = made.iter().map(|node| node.definition.id.clone()).collect();
        made.sort_by(|a, b| a.slug.cmp(&b.slug));
        let leaf = self.node_mut(id)?;
        leaf.definition.todos.clear();
        leaf.children = made;
        self.created.extend(ids.iter().cloned());
        Ok(ids)
    }

    fn split_group(&mut self, id: &str, parts: &[&ChildrenPart]) -> Result<Vec<TaskId>, String> {
        if self.ctx.bound == Bound::Amendment {
            return Err("splitting a group is outside an amendment".to_string());
        }
        self.changeable(id)?;
        let node = self.node(id)?.clone();
        if node.children.is_empty() {
            return Err(format!("task {id} is a leaf; a leaf splits by todos"));
        }
        let [head, tail] = parts else {
            return Err(
                "a group splits into two parts: a head that stays and a tail of its children"
                    .to_string(),
            );
        };
        let order = order_of(&node);
        let cut = head.children.len();
        let as_set = |ids: &[TaskId]| ids.iter().cloned().collect::<BTreeSet<TaskId>>();
        let fits = cut >= 1
            && cut < order.len()
            && head.children.len() + tail.children.len() == order.len()
            && as_set(&head.children) == as_set(&order[..cut])
            && as_set(&tail.children) == as_set(&order[cut..])
            && as_set(&head.children).len() == head.children.len()
            && as_set(&tail.children).len() == tail.children.len();
        if !fits {
            return Err(format!(
                "the parts must cut the children of {id} in child order ({}) into a non-empty \
                 head and tail",
                order.join(", ")
            ));
        }
        let tail_ids = &order[cut..];
        let head_ids = &order[..cut];
        let slug_of = |child: &TaskId| {
            node.children
                .iter()
                .find(|kid| &kid.definition.id == child)
                .map(|kid| kid.slug.clone())
                .unwrap_or_default()
        };
        let head_slugs: BTreeSet<String> = head_ids.iter().map(slug_of).collect();
        let tail_slugs: BTreeSet<String> = tail_ids.iter().map(slug_of).collect();
        for child in tail_ids {
            let mut subtree = Vec::new();
            collect_ids(self.node(child)?, &mut subtree);
            for task in subtree {
                if let Some(reason) = self.ctx.live.held(&task) {
                    return Err(format!("task {task} is held: {reason}"));
                }
                if self.ctx.live.started(&task) {
                    return Err(format!("task {task} is started, so it cannot move"));
                }
            }
        }
        for child in &node.children {
            if head_ids.contains(&child.definition.id)
                && let Some(target) = tail_slugs
                    .iter()
                    .find(|slug| holds_edge_to(&child.definition, slug))
            {
                return Err(format!(
                    "{} has an edge to {target}, which would move to the new group",
                    child.definition.id
                ));
            }
            if !tail_ids.contains(&child.definition.id) {
                continue;
            }
            let child_id = &child.definition.id;
            if let Some(edge) = child
                .definition
                .stacked_on
                .as_ref()
                .filter(|edge| head_slugs.contains(&edge.task))
            {
                return Err(format!(
                    "{child_id} is stacked on {}, which stays in {id} while {child_id} would \
                     move to the new group; remove that edge first",
                    edge.task
                ));
            }
            for edge in &child.definition.after {
                let proposed = self
                    .new_edges
                    .iter()
                    .any(|(holder, target)| holder == child_id && target == &edge.task);
                if head_slugs.contains(&edge.task) && proposed {
                    return Err(format!(
                        "the proposal adds an edge {child_id} -> {}, which the split would drop \
                         as {child_id} moves to the new group",
                        edge.task
                    ));
                }
            }
        }
        let parent = self
            .parent_id(id)
            .ok_or_else(|| "the top group cannot be changed".to_string())?;
        let parent_node = self.node(&parent)?.clone();
        let mut dependents = Vec::new();
        for sibling in &parent_node.children {
            let unblock = sibling
                .definition
                .after
                .iter()
                .find(|edge| edge.task == node.slug)
                .map(|edge| edge.unblock)
                .or_else(|| {
                    sibling
                        .definition
                        .stacked_on
                        .as_ref()
                        .filter(|edge| edge.task == node.slug)
                        .map(|edge| edge.unblock)
                });
            if let Some(unblock) = unblock {
                let sibling_id = &sibling.definition.id;
                self.changeable(sibling_id).map_err(|problem| {
                    format!("{sibling_id} has an edge to {id} and would gain one to the new group, but {problem}")
                })?;
                dependents.push((sibling_id.clone(), unblock));
            }
        }

        let goal = split_goal(tail_ids.iter().map(|child| {
            node.children
                .iter()
                .find(|kid| &kid.definition.id == child)
                .map_or("", |kid| kid.definition.goal.as_str())
        }));
        let new = self.new_task_id(&[])?;
        let mut taken = self.taken_slugs(&parent_node);
        let slug = take_slug(&goal, &mut taken);
        let folder = child_folder(&parent_node.folder, &slug);
        let mut definition = product(&node.definition, new.clone(), goal, Vec::new());
        definition.after.push(Edge {
            task: node.slug.clone(),
            unblock: default_unblock(EdgeKind::After.to_rules()),
            extra: Extra::new(),
        });
        let mut moved = Vec::new();
        for child in tail_ids {
            let mut kid = self
                .tree
                .top
                .as_mut()
                .and_then(|top| detach(top, child))
                .ok_or_else(|| format!("unknown task {child}"))?;
            kid.definition
                .after
                .retain(|edge| !head_slugs.contains(&edge.task));
            let from = kid.folder.clone();
            let to = child_folder(&folder, &kid.slug);
            refolder(&mut kid, to.clone());
            self.record_move(&from, &to);
            moved.push(kid);
        }
        moved.sort_by(|a, b| a.slug.cmp(&b.slug));
        let group = DefinitionNode {
            folder,
            slug: slug.clone(),
            definition,
            children: moved,
        };
        let parent_mut = self.node_mut(&parent)?;
        parent_mut.children.push(group);
        parent_mut.children.sort_by(|a, b| a.slug.cmp(&b.slug));
        for (dependent, unblock) in dependents {
            self.node_mut(&dependent)?.definition.after.push(Edge {
                task: slug.clone(),
                unblock,
                extra: Extra::new(),
            });
            self.new_edges.push((dependent, slug.clone()));
        }
        self.new_edges.push((new.clone(), node.slug.clone()));
        self.created.insert(new.clone());
        Ok(vec![id.to_string(), new])
    }

    fn lane_rules(&mut self, rules: &LaneRules) -> Result<(), String> {
        if self.ctx.bound == Bound::Amendment {
            return Err("lane rules are outside an amendment".to_string());
        }
        for pin in &rules.pins {
            self.node(&pin.task)?;
            if pin.lane.is_some() == pin.kind.is_some() {
                return Err(format!(
                    "the pin of {} names a lane or a kind, not both or neither",
                    pin.task
                ));
            }
        }
        for exempt in &rules.exempt {
            if exempt.tags.is_empty() == exempt.tasks.is_empty() {
                return Err("an exemption lists tags or tasks, not both or neither".to_string());
            }
            check_tags(&exempt.tags)?;
            for task in &exempt.tasks {
                self.node(task)?;
            }
        }
        Ok(())
    }

    /// A new id that is no task of the tree and none of `made`.
    fn new_task_id(&self, made: &[DefinitionNode]) -> Result<TaskId, String> {
        let id = (self.ctx.new_id)();
        let used = self.tree.node(&id).is_some()
            || made.iter().any(|node| node.definition.id == id)
            || self.original.contains_key(&id);
        if used {
            Err(format!("the new task id {id} is already a task"))
        } else {
            Ok(id)
        }
    }

    /// The slugs a new child of `parent` may not take: its children's, the folders under it that
    /// still hold a task file of the original tree, and the reserved names.
    fn taken_slugs(&self, parent: &DefinitionNode) -> Vec<String> {
        let mut taken: Vec<String> = parent
            .children
            .iter()
            .map(|child| child.slug.clone())
            .collect();
        for entry in &self.index {
            let (entry_parent, slug) = split_folder(&entry.folder);
            if !entry.folder.is_empty() && entry_parent == parent.folder {
                taken.push(slug.to_string());
            }
        }
        taken.push(DOCUMENTS_DIR.to_string());
        taken
    }

    /// Records the move of a folder, when it holds a task file of the original tree.
    fn record_move(&mut self, from: &str, to: &str) {
        let prefix = format!("{from}/");
        let mut moved = false;
        for entry in &mut self.index {
            if entry.folder == from || entry.folder.starts_with(&prefix) {
                entry.folder = format!("{to}{}", &entry.folder[from.len()..]);
                moved = true;
            }
        }
        if moved {
            self.moves.push((from.to_string(), to.to_string()));
        }
    }

    fn cycles(&mut self) {
        let edges = std::mem::take(&mut self.new_edges);
        for (holder, target) in edges {
            let Some(parent) = self.parent_id(&holder).and_then(|id| self.tree.node(&id)) else {
                continue;
            };
            if let Some(path) = sibling_cycle(parent, &holder, &target) {
                self.problems
                    .push(format!("the edges close a cycle: {}", path.join(" -> ")));
            }
        }
    }

    fn finish(mut self) -> Result<Vec<DefinitionOp>, ProposalRefusal> {
        self.cycles();
        if !self.problems.is_empty() {
            let mut problems = self.problems;
            problems.dedup();
            return Err(ProposalRefusal { problems });
        }
        let refuse = |problem: String| ProposalRefusal {
            problems: vec![problem],
        };
        let mut ops: Vec<DefinitionOp> = self
            .moves
            .iter()
            .map(|(from, to)| DefinitionOp::Move {
                from: from.clone(),
                to: to.clone(),
            })
            .collect();
        let index_folder: BTreeMap<&str, &str> = self
            .index
            .iter()
            .map(|entry| (entry.id.as_str(), entry.folder.as_str()))
            .collect();
        let mut writes = Vec::new();
        for node in self.tree.nodes() {
            let id = node.definition.id.as_str();
            let unchanged = self.original.get(id) == Some(&node.definition)
                && index_folder.get(id) == Some(&node.folder.as_str());
            if unchanged {
                continue;
            }
            let path = if node.folder.is_empty() {
                TASK_FILE.to_string()
            } else {
                format!("{}/{TASK_FILE}", node.folder)
            };
            let path = RelPath::new(path.clone())
                .ok_or_else(|| refuse(format!("{path} is not a definitions path")))?;
            let bytes = toml::to_string(&node.definition)
                .map_err(|error| refuse(format!("writing the definition of {id}: {error}")))?;
            writes.push((path, bytes.into_bytes()));
        }
        writes.sort_by(|a, b| a.0.cmp(&b.0));
        ops.extend(
            writes
                .into_iter()
                .map(|(path, bytes)| DefinitionOp::Write { path, bytes }),
        );
        Ok(ops)
    }
}

/// Tags are non-empty, trimmed and listed once.
fn check_tags(tags: &[String]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for tag in tags {
        if tag.trim().is_empty() || tag.trim() != tag {
            return Err(format!("`{tag}` is not a tag"));
        }
        if !seen.insert(tag) {
            return Err(format!("tag `{tag}` is listed twice"));
        }
    }
    Ok(())
}

/// A slug for a new task with `goal` that is not in `taken`, which then holds it.
fn take_slug(goal: &str, taken: &mut Vec<String>) -> String {
    let base = slugify(goal);
    let base = if base.is_empty() {
        "part".to_string()
    } else {
        base
    };
    let names: Vec<&str> = taken.iter().map(String::as_str).collect();
    let slug = free_slug(&base, &names);
    taken.push(slug.clone());
    slug
}

/// A new task of a split of `source`: the inherited fields and `schema`, `created`, `areas` and
/// `size` copied, its own id, goal and todos, and nothing else.
fn product(
    source: &TaskDefinition,
    id: TaskId,
    goal: String,
    todos: Vec<TodoDefinition>,
) -> TaskDefinition {
    let mut extra = Extra::new();
    if let Some(checks) = source.extra.get(CHECKS_KEY) {
        extra.insert(CHECKS_KEY.to_string(), checks.clone());
    }
    TaskDefinition {
        schema: source.schema,
        id,
        goal,
        kind: source.kind,
        created: source.created,
        repository: source.repository.clone(),
        work_kind: source.work_kind.clone(),
        areas: source.areas.clone(),
        size: source.size,
        repositories: source.repositories.clone(),
        merge_is_ship: source.merge_is_ship,
        activity: None,
        after: Vec::new(),
        stacked_on: None,
        group_branch: source.group_branch.clone(),
        todos,
        planned_result: None,
        extra,
    }
}

/// The ids of the children of `group` in the Work model's child order.
fn order_of(group: &DefinitionNode) -> Vec<TaskId> {
    let task = Task {
        children: group.children.iter().map(as_task).collect(),
        ..as_task(group)
    };
    child_order(&task)
        .into_iter()
        .filter_map(|child| child.id().map(str::to_string))
        .collect()
}

/// The task of a node as the Work model's rules read it, without its children.
fn as_task(node: &DefinitionNode) -> Task {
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

/// The chain the edge from the child `from` of `parent` to its sibling `target` (a slug) closes,
/// by `rules::cycle` over the sibling group.
fn sibling_cycle(parent: &DefinitionNode, from: &str, target: &str) -> Option<Vec<String>> {
    let siblings: Vec<Task> = parent.children.iter().map(as_task).collect();
    let task = siblings.iter().find(|task| task.id() == Some(from))?;
    let place = Place {
        task,
        siblings: &siblings,
        ancestors: Vec::new(),
        project: None,
    };
    let file = task.file.as_ref()?;
    rules::cycle(&place, file, target)
}

fn find_mut<'n>(node: &'n mut DefinitionNode, id: &str) -> Option<&'n mut DefinitionNode> {
    if node.definition.id == id {
        return Some(node);
    }
    node.children
        .iter_mut()
        .find_map(|child| find_mut(child, id))
}

/// Pushes the nodes from `node` down to the task `id` onto `chain`; whether it found `id`.
fn path_to<'n>(node: &'n DefinitionNode, id: &str, chain: &mut Vec<&'n DefinitionNode>) -> bool {
    chain.push(node);
    if node.definition.id == id || node.children.iter().any(|child| path_to(child, id, chain)) {
        return true;
    }
    chain.pop();
    false
}

fn detach(node: &mut DefinitionNode, id: &str) -> Option<DefinitionNode> {
    if let Some(position) = node
        .children
        .iter()
        .position(|child| child.definition.id == id)
    {
        return Some(node.children.remove(position));
    }
    node.children.iter_mut().find_map(|child| detach(child, id))
}

fn refolder(node: &mut DefinitionNode, folder: String) {
    node.slug = split_folder(&folder).1.to_string();
    for child in &mut node.children {
        let child_folder = child_folder(&folder, &child.slug);
        refolder(child, child_folder);
    }
    node.folder = folder;
}

fn collect_ids(node: &DefinitionNode, ids: &mut Vec<TaskId>) {
    ids.push(node.definition.id.clone());
    for child in &node.children {
        collect_ids(child, ids);
    }
}

/// The parent folder and slug of a task folder; `("", "")` for the top group.
fn split_folder(folder: &str) -> (&str, &str) {
    let (rest, slug) = folder.rsplit_once('/').unwrap_or(("", folder));
    let parent = rest
        .strip_suffix(TASKS_DIR)
        .unwrap_or(rest)
        .trim_end_matches('/');
    (parent, slug)
}

fn holds_edge_to(definition: &TaskDefinition, slug: &str) -> bool {
    definition.after.iter().any(|edge| edge.task == slug)
        || definition
            .stacked_on
            .as_ref()
            .is_some_and(|edge| edge.task == slug)
}
