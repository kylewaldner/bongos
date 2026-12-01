//! Dependency edges across levels (`work.cross_task_edges`). An `after` whose target has more than
//! one label is a slug path from the project's top group: it is read against the proposal's own
//! labels from where the path enters the proposal (its root and everything under it), and against
//! the tree on disk elsewhere. Such an edge is stored as a `depends_on` entry naming the target by
//! id. A one-label target keeps its sibling meaning.
//!
//! [`problems`] is the validation of these edges, run by [`crate::validate`] and again by the apply
//! on the tree the writer holds, so a target removed meanwhile refuses the apply.

use std::collections::{HashMap, HashSet};

use bongos_work_model::deps::{DepGraph, DepNode};
use bongos_work_model::derive::{self, State};
use bongos_work_model::rules::{EdgeKind, Place};
use bongos_work_model::store::{Task, WorkTree};
use bongos_work_model::{TaskId, UnblockPoint};

use crate::grammar::{Edge, Node, Parsed, Problem, Severity};

/// One step of a resolved path: a proposal line, or a task on disk the proposal does not mention.
#[derive(Clone, Copy)]
pub(crate) enum Hop<'a> {
    Line(&'a Node),
    Disk(&'a Task),
}

/// Whether an edge line names a task across levels.
pub(crate) fn is_cross(edge: &Edge) -> bool {
    edge.target.len() > 1
}

fn key(node: &Node) -> *const Node {
    node
}

/// The proposal laid over the project tree, for reading slug paths.
pub(crate) struct Paths<'a> {
    tree: &'a WorkTree,
    /// The project's top group on disk.
    top: &'a Task,
    root: &'a Node,
    root_id: &'a str,
    /// The task on disk each proposal line names, by the line.
    disk: HashMap<*const Node, &'a Task>,
    /// The proposal parent of each line but the root.
    parents: HashMap<*const Node, &'a Node>,
    /// Every proposal line, in file order.
    lines: Vec<&'a Node>,
    /// The ids the proposal's lines name.
    mentioned: HashSet<&'a str>,
    /// Every task of the project with its parent on disk, by id.
    disk_parent: HashMap<&'a str, &'a Task>,
}

impl<'a> Paths<'a> {
    /// `None` when the root has no id, names no task, or its task is not in a project.
    pub(crate) fn new(tree: &'a WorkTree, root: &'a Node) -> Option<Self> {
        let root_id = root.attributes.id.as_deref()?;
        let place = Place::locate(tree, root_id).ok()?;
        let top = &place.project?.task;
        let root_task = place.task;
        let mut under_root: HashMap<&'a str, &'a Task> = HashMap::new();
        for task in root_task.walk() {
            if let Some(id) = task.id() {
                under_root.insert(id, task);
            }
        }
        let mut paths = Self {
            tree,
            top,
            root,
            root_id,
            disk: HashMap::new(),
            parents: HashMap::new(),
            lines: Vec::new(),
            mentioned: HashSet::new(),
            disk_parent: HashMap::new(),
        };
        fn flatten<'a>(
            node: &'a Node,
            under_root: &HashMap<&'a str, &'a Task>,
            paths: &mut Paths<'a>,
        ) {
            paths.lines.push(node);
            if let Some(task) = node
                .attributes
                .id
                .as_deref()
                .and_then(|id| under_root.get(id))
            {
                paths.disk.insert(key(node), task);
                if let Some(id) = task.id() {
                    paths.mentioned.insert(id);
                }
            }
            for child in &node.children {
                paths.parents.insert(key(child), node);
                flatten(child, under_root, paths);
            }
        }
        flatten(root, &under_root, &mut paths);
        fn parents<'a>(task: &'a Task, out: &mut HashMap<&'a str, &'a Task>) {
            for child in &task.children {
                if let Some(id) = child.id() {
                    out.insert(id, task);
                }
                parents(child, out);
            }
        }
        parents(top, &mut paths.disk_parent);
        Some(paths)
    }

    /// Every proposal line, in file order.
    pub(crate) fn lines(&self) -> &[&'a Node] {
        &self.lines
    }

    /// The task on disk a proposal line names.
    pub(crate) fn disk_of(&self, node: &Node) -> Option<&'a Task> {
        self.disk.get(&key(node)).copied()
    }

    pub(crate) fn parent_of(&self, node: &Node) -> Option<&'a Node> {
        self.parents.get(&key(node)).copied()
    }

    fn unmentioned(&self, task: &Task) -> bool {
        task.id().is_some_and(|id| !self.mentioned.contains(id))
    }

    /// The hops from the top group's child down to the task `path` names, or why it names none.
    pub(crate) fn resolve(&self, path: &[String]) -> Result<Vec<Hop<'a>>, String> {
        let unknown = || format!("unknown task '{}'", path.join("/"));
        let mut at = if self.top.id() == Some(self.root_id) {
            Hop::Line(self.root)
        } else {
            Hop::Disk(self.top)
        };
        let mut route = Vec::new();
        for label in path {
            let next = match at {
                Hop::Line(node) => node
                    .children
                    .iter()
                    .find(|child| child.label == *label)
                    .map(Hop::Line)
                    .or_else(|| {
                        self.disk_of(node)?
                            .children
                            .iter()
                            .find(|child| child.slug == *label && self.unmentioned(child))
                            .map(Hop::Disk)
                    }),
                Hop::Disk(task) => task
                    .children
                    .iter()
                    .find(|child| child.slug == *label)
                    .and_then(|child| {
                        if child.id() == Some(self.root_id) {
                            Some(Hop::Line(self.root))
                        } else if self.unmentioned(child) {
                            Some(Hop::Disk(child))
                        } else {
                            None
                        }
                    }),
            };
            at = next.ok_or_else(unknown)?;
            route.push(at);
        }
        if route.is_empty() {
            return Err(unknown());
        }
        Ok(route)
    }

    /// The id a proposal line has in the dependency graph: its task's, or one made up from its
    /// line for a task the proposal creates.
    pub(crate) fn line_id(&self, node: &Node) -> TaskId {
        self.disk_of(node)
            .and_then(Task::id)
            .map_or_else(|| new_id(node.line), str::to_string)
    }

    fn hop_id(&self, hop: Hop<'a>) -> TaskId {
        match hop {
            Hop::Line(node) => self.line_id(node),
            Hop::Disk(task) => task.id().unwrap_or_default().to_string(),
        }
    }

    fn closed(&self, task: &Task) -> bool {
        matches!(
            derive::state(task, self.tree),
            State::Done | State::Cancelled
        )
    }

    /// The task a hop names is cancelled, or this proposal drops it.
    fn cancelled(&self, hop: Hop<'a>) -> bool {
        let task = match hop {
            Hop::Line(node) if node.attributes.drop => return true,
            Hop::Line(node) => self.disk_of(node),
            Hop::Disk(task) => Some(task),
        };
        task.is_some_and(|task| derive::state(task, self.tree) == State::Cancelled)
    }

    /// The siblings an edge set on disk names, by id: `after` and `stacked on` slugs among the
    /// task's siblings on disk.
    fn disk_siblings_after(&self, task: &Task) -> Vec<TaskId> {
        let Some(file) = &task.file else {
            return Vec::new();
        };
        let siblings = task
            .id()
            .and_then(|id| self.disk_parent.get(id))
            .map_or(&[][..], |parent| parent.children.as_slice());
        file.after
            .iter()
            .map(|edge| edge.task.as_str())
            .chain(file.stacked_on.iter().map(|edge| edge.task.as_str()))
            .filter_map(|slug| siblings.iter().find(|other| other.slug == slug))
            .filter_map(|other| other.id().map(str::to_string))
            .collect()
    }

    /// The dependency graph of the project as it is after the proposal: every proposal line with
    /// its proposed parent, children and sibling edges and the cross edges `accepted` so far (by
    /// line id), then every task on disk the proposal does not mention. A done or cancelled line,
    /// and the root, keep their edges as on disk.
    fn graph(&self, accepted: &HashMap<TaskId, Vec<TaskId>>) -> DepGraph {
        let mut nodes = Vec::new();
        for &node in &self.lines {
            let disk = self.disk_of(node);
            let id = self.line_id(node);
            let parent = match self.parent_of(node) {
                Some(parent) => Some(self.line_id(parent)),
                None => disk
                    .and_then(Task::id)
                    .and_then(|id| self.disk_parent.get(id))
                    .and_then(|parent| parent.id())
                    .map(str::to_string),
            };
            let mut children: Vec<TaskId> = node
                .children
                .iter()
                .map(|child| self.line_id(child))
                .collect();
            if let Some(task) = disk {
                children.extend(
                    task.children
                        .iter()
                        .filter(|child| self.unmentioned(child))
                        .filter_map(|child| child.id().map(str::to_string)),
                );
            }
            let as_on_disk = std::ptr::eq(node, self.root) || disk.is_some_and(|t| self.closed(t));
            let (siblings_after, depends_on) = match disk {
                Some(task) if as_on_disk => (
                    self.disk_siblings_after(task),
                    task.file
                        .as_ref()
                        .map(|file| file.depends_on().into_iter().map(|e| e.id).collect())
                        .unwrap_or_default(),
                ),
                _ => (
                    self.proposed_siblings_after(node),
                    accepted.get(&id).cloned().unwrap_or_default(),
                ),
            };
            nodes.push(DepNode {
                id,
                parent,
                slug: disk.map_or_else(|| node.label.clone(), |task| task.slug.clone()),
                goal: node.goal.clone(),
                children,
                siblings_after,
                depends_on,
            });
        }
        self.disk_nodes(self.top, None, &mut nodes);
        DepGraph::from_nodes(nodes)
    }

    /// The one-label edges of a line, resolved among its proposal siblings, then the tasks on disk
    /// under its parent that the proposal does not mention.
    fn proposed_siblings_after(&self, node: &Node) -> Vec<TaskId> {
        let Some(parent) = self.parent_of(node) else {
            return Vec::new();
        };
        node.edges
            .iter()
            .filter(|edge| !is_cross(edge))
            .filter_map(|edge| edge.target.first())
            .filter_map(|label| {
                if let Some(sibling) = parent.children.iter().find(|c| c.label == *label) {
                    return (!std::ptr::eq(sibling, node)).then(|| self.line_id(sibling));
                }
                self.disk_of(parent)?
                    .children
                    .iter()
                    .find(|child| child.slug == *label && self.unmentioned(child))
                    .and_then(|child| child.id().map(str::to_string))
            })
            .collect()
    }

    fn disk_nodes(&self, task: &'a Task, parent: Option<&str>, nodes: &mut Vec<DepNode>) {
        let Some(file) = &task.file else {
            return;
        };
        nodes.push(DepNode {
            id: file.id.clone(),
            parent: parent.map(str::to_string),
            slug: task.slug.clone(),
            goal: file.goal.clone(),
            children: task
                .children
                .iter()
                .filter(|child| self.unmentioned(child) || child.id() == Some(self.root_id))
                .filter_map(|child| child.id().map(str::to_string))
                .collect(),
            siblings_after: self.disk_siblings_after(task),
            depends_on: file.depends_on().into_iter().map(|edge| edge.id).collect(),
        });
        for child in &task.children {
            self.disk_nodes(child, Some(&file.id), nodes);
        }
    }

    /// Whether `ancestor` is a proposal line above `node`.
    fn line_above(&self, ancestor: &Node, node: &Node) -> bool {
        let mut at = self.parent_of(node);
        while let Some(parent) = at {
            if std::ptr::eq(parent, ancestor) {
                return true;
            }
            at = self.parent_of(parent);
        }
        false
    }

    /// Whether the task on disk `task` is above the proposal's root.
    fn disk_above_root(&self, task: &Task) -> bool {
        let mut at = self.disk_parent.get(self.root_id).copied();
        while let Some(parent) = at {
            if parent.dir == task.dir {
                return true;
            }
            at = parent.id().and_then(|id| self.disk_parent.get(id)).copied();
        }
        false
    }
}

/// The made-up id of a task the proposal creates on `line`.
fn new_id(line: usize) -> TaskId {
    format!("new task on line {line}")
}

fn edge_text(node: &Node, edge: &Edge) -> String {
    let word = match edge.kind {
        EdgeKind::After => "after",
        EdgeKind::StackedOn => "stacked on",
    };
    format!("{} {word} {}", node.label, edge.target.join("/"))
}

fn error(line: usize, message: String) -> Problem {
    Problem::error(line, message)
}

/// The problems of every cross-level edge of `parsed` against `tree`. The root's edges and those
/// of a done or cancelled task are never changed, so they are not checked.
pub(crate) fn problems(parsed: &Parsed, tree: &WorkTree) -> Vec<Problem> {
    let root = &parsed.root;
    if root.line == 0 {
        return Vec::new();
    }
    let Some(paths) = Paths::new(tree, root) else {
        let mut problems = Vec::new();
        visit_cross(root, &mut |node, edge| {
            problems.push(error(
                edge.line,
                format!(
                    "'{}': a path names a task of the root's project, and the root is in none",
                    edge_text(node, edge)
                ),
            ));
        });
        return problems;
    };
    let mut problems = Vec::new();
    let mut accepted: HashMap<TaskId, Vec<TaskId>> = HashMap::new();
    for &node in paths.lines() {
        if std::ptr::eq(node, root) || paths.disk_of(node).is_some_and(|t| paths.closed(t)) {
            continue;
        }
        let from_id = paths.line_id(node);
        let mut targets: HashSet<TaskId> = HashSet::new();
        for edge in node.edges.iter().filter(|edge| is_cross(edge)) {
            let text = edge_text(node, edge);
            let path = edge.target.join("/");
            if edge.kind == EdgeKind::StackedOn {
                problems.push(error(
                    edge.line,
                    format!("'{text}': stacked on joins siblings only"),
                ));
                continue;
            }
            let route = match paths.resolve(&edge.target) {
                Ok(route) => route,
                Err(reason) => {
                    problems.push(error(edge.line, format!("{reason} in '{text}'")));
                    continue;
                }
            };
            let Some(&target) = route.last() else {
                continue;
            };
            let label = &node.label;
            if let Hop::Line(line) = target
                && std::ptr::eq(line, node)
            {
                problems.push(error(
                    edge.line,
                    format!("'{text}': {label} cannot have an edge to itself"),
                ));
                continue;
            }
            let through = route[..route.len() - 1]
                .iter()
                .any(|hop| matches!(hop, Hop::Line(line) if std::ptr::eq(*line, node)));
            let above = match target {
                Hop::Line(line) => paths.line_above(line, node),
                Hop::Disk(task) => paths.disk_above_root(task),
            };
            if through || above {
                problems.push(error(
                    edge.line,
                    format!(
                        "'{text}': {label} and {path} are nested; an edge cannot join a task and \
                         its ancestor or descendant"
                    ),
                ));
                continue;
            }
            let sibling = paths.parent_of(node).is_some_and(|parent| {
                matches!(route[route.len() - 2], Hop::Line(line) if std::ptr::eq(line, parent))
            });
            if sibling {
                let last = edge.target.last().map_or("", String::as_str);
                problems.push(error(
                    edge.line,
                    format!("'{text}': {last} is a sibling; write 'after {last}'"),
                ));
                continue;
            }
            let target_id = paths.hop_id(target);
            if targets.contains(&target_id) {
                problems.push(error(
                    edge.line,
                    format!("'{text}': {label} already has an edge to {path}"),
                ));
                continue;
            }
            let graph = paths.graph(&accepted);
            if let Some(chain) = graph.cycle_with(&from_id, &target_id) {
                problems.push(error(
                    edge.line,
                    format!("'{text}': {}", chain.text(&graph)),
                ));
                continue;
            }
            if paths.cancelled(target) {
                problems.push(Problem {
                    line: edge.line,
                    severity: Severity::Warning,
                    message: format!("after {path}: target is cancelled (EdgeToCancelled)"),
                });
            }
            targets.insert(target_id.clone());
            accepted.entry(from_id.clone()).or_default().push(target_id);
        }
    }
    problems
}

fn visit_cross(node: &Node, f: &mut impl FnMut(&Node, &Edge)) {
    for child in &node.children {
        for edge in child.edges.iter().filter(|edge| is_cross(edge)) {
            f(child, edge);
        }
        visit_cross(child, f);
    }
}

/// The default unblock point of a cross-level edge.
pub(crate) const DEFAULT_UNBLOCK: UnblockPoint = UnblockPoint::Merged;
