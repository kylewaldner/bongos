//! Cross-task dependency cycles. A project's tasks become two graph nodes each, `start(t)` and
//! `done(t)`, and an arc means "waits for". Pure: the graph is built from neutral [`DepNode`]s
//! (or from a project tree) and never touches files.
//!
//! Arcs:
//! - `start(t) -> done(x)` for every sibling `after`/`stacked_on` target and every `depends_on`
//!   target `x` of `t` ([`Link::After`], [`Link::DependsOn`]);
//! - `start(c) -> start(p)` for a child `c` of `p` ([`Link::Under`]);
//! - `done(p) -> done(c)` for every child `c` of `p` ([`Link::Contains`]);
//! - `done(l) -> start(l)` for a leaf `l` (a task with no children); this arc has no link and is
//!   left out of a [`Chain`].
//!
//! A cycle is a set of tasks that can never start. Edges naming unknown ids are ignored. Every
//! operation is linear in tasks plus edges (`cycle_with` and `waits_for` are one search).

use std::collections::{HashMap, VecDeque};

use crate::store::Task;
use crate::types::TaskId;

/// One task as the dependency graph sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DepNode {
    pub id: TaskId,
    pub parent: Option<TaskId>,
    pub slug: String,
    pub goal: String,
    pub children: Vec<TaskId>,
    /// Earlier siblings this task is `after` or `stacked_on`.
    pub siblings_after: Vec<TaskId>,
    /// Tasks anywhere in the project this task depends on.
    pub depends_on: Vec<TaskId>,
}

/// How a task in a [`Chain`] relates to the next one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    /// The task is after its next (sibling edge): start(t) -> done(x).
    After,
    /// The task depends on its next: start(t) -> done(x).
    DependsOn,
    /// The task is under its next (its parent): start(c) -> start(p).
    Under,
    /// The task contains its next (a child): done(p) -> done(c).
    Contains,
}

/// A cycle: each entry is a task and its link to the next entry's task; the last entry links back
/// to the first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chain {
    pub steps: Vec<(TaskId, Link)>,
}

impl Chain {
    /// The cycle as one sentence, task names being [`DepGraph::display_path`]. The first link
    /// reads "needs" (for `DependsOn` and `After`), later ones "which is under X", "which is
    /// after X", "which contains X", "which needs X"; the last names the first task again:
    /// `cycle: A / 5 needs B / 1, which is under B, which is after A, which contains A / 5`.
    pub fn text(&self, graph: &DepGraph) -> String {
        let name = |index: usize| {
            let id = self
                .steps
                .get(index % self.steps.len())
                .map_or("", |(id, _)| id.as_str());
            graph.display_path(id)
        };
        let mut text = String::from("cycle: ");
        for (index, (_, link)) in self.steps.iter().enumerate() {
            let target = name(index + 1);
            if index == 0 {
                text.push_str(&format!("{} needs {target}", name(0)));
                continue;
            }
            let phrase = match link {
                Link::Under => "is under",
                Link::After => "is after",
                Link::Contains => "contains",
                Link::DependsOn => "needs",
            };
            text.push_str(&format!(", which {phrase} {target}"));
        }
        text
    }
}

/// The two-node-per-task graph. Node `2 * i` is start of task `i`, `2 * i + 1` its done.
#[derive(Clone, Debug)]
pub struct DepGraph {
    nodes: Vec<DepNode>,
    index: HashMap<TaskId, usize>,
    arcs: Vec<Vec<(usize, Option<Link>)>>,
}

fn start(task: usize) -> usize {
    2 * task
}

fn done(task: usize) -> usize {
    2 * task + 1
}

impl DepGraph {
    /// Builds the graph; a repeated id keeps its first node.
    pub fn from_nodes(nodes: impl IntoIterator<Item = DepNode>) -> Self {
        let mut kept: Vec<DepNode> = Vec::new();
        let mut index: HashMap<TaskId, usize> = HashMap::new();
        for node in nodes {
            if !index.contains_key(&node.id) {
                index.insert(node.id.clone(), kept.len());
                kept.push(node);
            }
        }
        let mut arcs: Vec<Vec<(usize, Option<Link>)>> = vec![Vec::new(); kept.len() * 2];
        for (i, node) in kept.iter().enumerate() {
            let known = |id: &TaskId| index.get(id).copied();
            for x in node.siblings_after.iter().filter_map(known) {
                arcs[start(i)].push((done(x), Some(Link::After)));
            }
            for x in node.depends_on.iter().filter_map(known) {
                arcs[start(i)].push((done(x), Some(Link::DependsOn)));
            }
            if let Some(p) = node.parent.as_ref().and_then(known) {
                arcs[start(i)].push((start(p), Some(Link::Under)));
            }
            for c in node.children.iter().filter_map(known) {
                arcs[done(i)].push((done(c), Some(Link::Contains)));
            }
            if node.children.is_empty() {
                arcs[done(i)].push((start(i), None));
            }
        }
        Self {
            nodes: kept,
            index,
            arcs,
        }
    }

    /// The graph of a project's top task and all its descendants, in depth-first order. Sibling
    /// edges are the `after` and `stacked_on` slugs resolved among the siblings; dependency edges
    /// come from [`crate::TaskFile::depends_on`]. A task without an id is left out.
    pub fn from_project(top: &Task) -> Self {
        let mut nodes = Vec::new();
        collect(top, None, &[], &mut nodes);
        Self::from_nodes(nodes)
    }

    fn task(&self, id: &str) -> Option<usize> {
        self.index.get(id).copied()
    }

    /// The node ids in insertion order.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.nodes.iter().map(|node| node.id.as_str())
    }

    fn path_names(&self, id: &str, name: impl Fn(&DepNode) -> &str, sep: &str) -> String {
        let mut names = Vec::new();
        let mut current = self.task(id);
        while let Some(i) = current {
            let node = &self.nodes[i];
            let parent = node.parent.as_deref().and_then(|p| self.task(p));
            // The project's top group is not part of a path unless it is the task asked for.
            if parent.is_none() && !names.is_empty() {
                break;
            }
            let text = name(node);
            names.push(if text.is_empty() {
                node.slug.as_str()
            } else {
                text
            });
            current = parent;
        }
        names.reverse();
        names.join(sep)
    }

    /// Goals from the top-level task (a child of the project's top group) down, joined " / ".
    /// The top group itself, or an unknown id's own goal, stands alone; empty goals show the slug.
    pub fn display_path(&self, id: &str) -> String {
        self.path_names(id, |node| node.goal.as_str(), " / ")
    }

    /// Slugs from the top-level task down, joined "/".
    pub fn slug_path(&self, id: &str) -> String {
        self.path_names(id, |node| node.slug.as_str(), "/")
    }

    /// Shortest arc path from `from` to `to` (empty when equal), staying inside `scope`.
    fn path(
        &self,
        from: usize,
        to: usize,
        scope: impl Fn(usize) -> bool,
    ) -> Option<Vec<(usize, Option<Link>)>> {
        // For each reached node: the node before it and the arc taken.
        let mut before: HashMap<usize, (usize, Option<Link>)> = HashMap::new();
        let mut queue = VecDeque::from([from]);
        let mut seen = vec![false; self.arcs.len()];
        seen[from] = true;
        while let Some(node) = queue.pop_front() {
            if node == to {
                let mut steps = Vec::new();
                let mut at = to;
                while at != from {
                    let (prev, link) = before[&at];
                    steps.push((prev, link));
                    at = prev;
                }
                steps.reverse();
                return Some(steps);
            }
            for &(next, link) in &self.arcs[node] {
                if !seen[next] && scope(next) {
                    seen[next] = true;
                    before.insert(next, (node, link));
                    queue.push_back(next);
                }
            }
        }
        None
    }

    fn chain(&self, steps: &[(usize, Option<Link>)]) -> Chain {
        Chain {
            steps: steps
                .iter()
                .filter_map(|&(node, link)| {
                    link.map(|link| (self.nodes[node / 2].id.clone(), link))
                })
                .collect(),
        }
    }

    /// The cycle a new `depends_on` edge from `from` to `to` would close: start(from) ->
    /// done(to), then the shortest way back to start(from). The chain starts at `from`. `None`
    /// when no cycle would form or an id is unknown. The graph is not changed.
    pub fn cycle_with(&self, from: &str, to: &str) -> Option<Chain> {
        let (from, to) = (self.task(from)?, self.task(to)?);
        let mut steps = vec![(start(from), Some(Link::DependsOn))];
        steps.extend(self.path(done(to), start(from), |_| true)?);
        Some(self.chain(&steps))
    }

    /// One cycle for every strongly connected component that has one, ordered by the lowest
    /// insertion index of a task in it; each chain starts at that task.
    pub fn cycles(&self) -> Vec<Chain> {
        let component = self.components();
        let mut first: HashMap<usize, usize> = HashMap::new();
        for node in (0..self.arcs.len()).step_by(2) {
            first.entry(component[node]).or_insert(node);
        }
        let mut starts: Vec<usize> = first.into_values().collect();
        starts.sort_unstable();
        let mut cycles = Vec::new();
        for s in starts {
            let scope = |node: usize| component[node] == component[s];
            for &(next, link) in &self.arcs[s] {
                if !scope(next) {
                    continue;
                }
                if let Some(back) = self.path(next, s, scope) {
                    let mut steps = vec![(s, link)];
                    steps.extend(back);
                    cycles.push(self.chain(&steps));
                    break;
                }
            }
        }
        cycles
    }

    /// Strongly connected components (iterative Tarjan): the component number of every node.
    fn components(&self) -> Vec<usize> {
        let count = self.arcs.len();
        let mut order = vec![usize::MAX; count];
        let mut low = vec![0; count];
        let mut on_stack = vec![false; count];
        let mut component = vec![usize::MAX; count];
        let (mut next_order, mut next_component) = (0, 0);
        let mut stack = Vec::new();
        for root in 0..count {
            if order[root] != usize::MAX {
                continue;
            }
            let mut work = vec![(root, 0usize)];
            while let Some(&mut (node, ref mut edge)) = work.last_mut() {
                if *edge == 0 {
                    order[node] = next_order;
                    low[node] = next_order;
                    next_order += 1;
                    stack.push(node);
                    on_stack[node] = true;
                }
                if let Some(&(next, _)) = self.arcs[node].get(*edge) {
                    *edge += 1;
                    if order[next] == usize::MAX {
                        work.push((next, 0));
                    } else if on_stack[next] {
                        low[node] = low[node].min(order[next]);
                    }
                    continue;
                }
                work.pop();
                if let Some(&(parent, _)) = work.last() {
                    low[parent] = low[parent].min(low[node]);
                }
                if low[node] == order[node] {
                    while let Some(member) = stack.pop() {
                        on_stack[member] = false;
                        component[member] = next_component;
                        if member == node {
                            break;
                        }
                    }
                    next_component += 1;
                }
            }
        }
        component
    }

    /// Whether `a` (transitively) waits for `b`: done(b) is reachable from start(a). A task waits
    /// for what it is after or depends on, for its descendants' work through a parent, and so on;
    /// it does not wait for itself unless it is in a cycle. Unknown ids are false.
    pub fn waits_for(&self, a: &str, b: &str) -> bool {
        match (self.task(a), self.task(b)) {
            (Some(a), Some(b)) => self.path(start(a), done(b), |_| true).is_some(),
            _ => false,
        }
    }

    /// The area tag `dependent` and `target` share when `target`'s top-level task comes LATER in
    /// `top_order` (the child order of the project's top group) than `dependent`'s, so the edge
    /// runs against the planned order. `areas` gives a task's effective tags (own plus its
    /// ancestors'). Tasks with the same parent (sibling edges) never qualify, nor do ids outside
    /// the graph or `top_order`.
    pub fn against_order(
        &self,
        top_order: &[TaskId],
        dependent: &str,
        target: &str,
        areas: impl Fn(&str) -> Vec<String>,
    ) -> Option<String> {
        let (d, t) = (self.task(dependent)?, self.task(target)?);
        if self.nodes[d].parent == self.nodes[t].parent {
            return None;
        }
        let position = |task: usize| {
            let mut at = task;
            loop {
                let parent = self.nodes[at]
                    .parent
                    .as_deref()
                    .and_then(|p| self.task(p))?;
                if self.nodes[parent].parent.is_none() {
                    let id = &self.nodes[at].id;
                    return top_order.iter().position(|other| other == id);
                }
                at = parent;
            }
        };
        if position(t)? <= position(d)? {
            return None;
        }
        let target_areas = areas(target);
        areas(dependent)
            .into_iter()
            .find(|tag| target_areas.contains(tag))
    }
}

/// Every task's effective area tags (its own plus its ancestors'), by id, for a project tree.
pub fn effective_areas(top: &Task) -> HashMap<TaskId, Vec<String>> {
    fn visit(task: &Task, inherited: &[String], out: &mut HashMap<TaskId, Vec<String>>) {
        let mut tags = inherited.to_vec();
        if let Some(file) = &task.file {
            for tag in &file.areas {
                if !tags.contains(tag) {
                    tags.push(tag.clone());
                }
            }
        }
        if let Some(id) = task.id() {
            out.insert(id.to_string(), tags.clone());
        }
        for child in &task.children {
            visit(child, &tags, out);
        }
    }
    let mut out = HashMap::new();
    visit(top, &[], &mut out);
    out
}

fn collect(task: &Task, parent: Option<&str>, siblings: &[Task], nodes: &mut Vec<DepNode>) {
    let Some(file) = &task.file else {
        return;
    };
    let after = file.after.iter().map(|edge| edge.task.as_str());
    let stacked = file.stacked_on.iter().map(|edge| edge.task.as_str());
    let siblings_after = after
        .chain(stacked)
        .filter_map(|slug| siblings.iter().find(|other| other.slug == slug))
        .filter_map(|other| other.id().map(str::to_string))
        .collect();
    nodes.push(DepNode {
        id: file.id.clone(),
        parent: parent.map(str::to_string),
        slug: task.slug.clone(),
        goal: file.goal.clone(),
        children: task
            .children
            .iter()
            .filter_map(|child| child.id().map(str::to_string))
            .collect(),
        siblings_after,
        depends_on: file.depends_on().into_iter().map(|edge| edge.id).collect(),
    });
    for child in &task.children {
        collect(child, Some(&file.id), &task.children, nodes);
    }
}
