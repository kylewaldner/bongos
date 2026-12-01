//! What a change leaves for the rebalancer to do ([`analyze`]): the tasks it adds or redefines
//! that miss tags, a size or an edge, the tags and edges that conflict with the rest of the
//! graph, the tasks over the project's size limit, and the numbers the report shows. Everything
//! is computed on demand from the trees it is handed; nothing is stored.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use bongos_lanes_model::{
    Chains, LaneTable, LiveFacts, PickGraph, Shape, TaskId as PickId, TaskState, critical_path,
    from_work_tree, parallel,
};
use bongos_project_repo_model::ChangeSummary;
use bongos_work_model::deps::{DepGraph, effective_areas};
use bongos_work_model::graph::child_order;
use bongos_work_model::mentions::{self, MentionTarget};
use bongos_work_model::store::{Task, WorkTree};
use bongos_work_model::{TaskId, TodoState};
use serde::Serialize;

use super::settings::RebalanceSettings;
use crate::apply::StartedFacts;

/// What one unstarted task the change adds or redefines is missing.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "need", rename_all = "kebab-case")]
pub enum Need {
    /// No area tag of its own or from an ancestor, while a lane kind uses areas.
    Areas { task: TaskId },
    /// A leaf with no size.
    Size { task: TaskId },
    /// A task with siblings and no edge to or from any of them.
    Edges { task: TaskId },
}

impl Need {
    pub fn task(&self) -> &str {
        match self {
            Need::Areas { task } | Need::Size { task } | Need::Edges { task } => task,
        }
    }
}

/// What the change does that disagrees with the rest of the graph.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "conflict", rename_all = "kebab-case")]
pub enum Conflict {
    /// `task` carries `tag`, which no task of master and no lane exemption uses.
    NewTag { tag: String, task: TaskId },
    /// The task `from` has an edge to its Cancelled sibling `to`, or a `depends_on` edge to a
    /// Cancelled task anywhere in the project.
    EdgeToCancelled { from: TaskId, to: TaskId },
    /// `from` depends on `to`, which sits later in the planned order of the top group's children
    /// while both carry the area `tag`. With `mention` set there is no edge: the text of `from`
    /// names `to`. Listed in the analysis and the report; it does not clear
    /// [`Analysis::fast`].
    DependencyBehindArea {
        from: TaskId,
        to: TaskId,
        tag: String,
        mention: bool,
    },
}

impl Conflict {
    /// Whether the conflict keeps a landing from being fast.
    fn blocks_fast(&self) -> bool {
        !matches!(self, Conflict::DependencyBehindArea { .. })
    }
}

/// A task of the change over the project's `max_size`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Oversized {
    pub task: TaskId,
    pub size: u32,
    pub limit: u32,
    /// Whether a landing may split it: a leaf the change adds with at least two open todos.
    pub splittable: bool,
}

/// How many tasks carry a tag, their own or an ancestor's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TagCount {
    pub tag: String,
    pub tasks: u32,
}

/// The shape of the change's graph.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Numbers {
    /// Every task under the top group.
    pub tasks: u32,
    /// The leaves in state Ready.
    pub ready: u32,
    /// The longest remaining chain, in jobs.
    pub critical_path: u32,
    /// How many tasks could be worked at once, uncapped.
    pub parallel: u32,
    /// The lane table's total count of lanes.
    pub lanes: u32,
    /// The most used tags, most first, at most `report_top_tags`.
    pub top_tags: Vec<TagCount>,
}

impl Numbers {
    /// [`Numbers::parallel`] capped by the table's lanes.
    pub fn parallel_capped(&self) -> u32 {
        self.parallel.min(self.lanes)
    }
}

/// What [`analyze`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Analysis {
    pub needs: Vec<Need>,
    pub conflicts: Vec<Conflict>,
    pub oversized: Vec<Oversized>,
    pub numbers: Numbers,
    /// Nothing is needed, conflicts (a [`Conflict::DependencyBehindArea`] does not count) or is
    /// oversized: the landing needs no rebalancing.
    pub fast: bool,
}

/// Analyzes `change` (the work tree of the change's definitions) against `master` (master's),
/// with `summary` the change's summary. `table` is the project's lane table; `None` (a project
/// with no `lanes.toml`) reads as [`LaneTable::implicit`]. The first project of each tree is the
/// one analyzed. Pure: it reads only what it is handed.
pub fn analyze(
    change: &WorkTree,
    master: &WorkTree,
    summary: &ChangeSummary,
    table: Option<&LaneTable>,
    settings: &RebalanceSettings,
    live: &dyn StartedFacts,
) -> Analysis {
    let implicit;
    let table = match table {
        Some(table) => table,
        None => {
            implicit = LaneTable::implicit();
            &implicit
        }
    };
    let Some(graph) = graph_of(change) else {
        return Analysis {
            fast: true,
            ..Analysis::default()
        };
    };
    let tasks = tasks_by_id(change);
    let part: BTreeSet<&str> = summary
        .tasks_added
        .iter()
        .chain(&summary.tasks_redefined)
        .map(String::as_str)
        .collect();
    let added: BTreeSet<&str> = summary.tasks_added.iter().map(String::as_str).collect();
    let unstarted = |id: &str| {
        !live.started(id)
            && graph
                .task(&PickId::new(id))
                .is_some_and(|task| !task.started && !task.is_finished())
    };
    let areas_on = table.kinds.iter().any(|kind| kind.areas);
    // A group's size is the sum over its unfinished children.
    let chains = Chains::compute(&graph);

    let mut needs = Vec::new();
    let mut oversized = Vec::new();
    for id in part.iter().copied().filter(|id| unstarted(id)) {
        let key = PickId::new(id);
        let Some(task) = graph.task(&key) else {
            continue;
        };
        if areas_on && graph.areas(&key).is_empty() {
            needs.push(Need::Areas {
                task: id.to_string(),
            });
        }
        if task.shape == Shape::Leaf && task.size.is_none() {
            needs.push(Need::Size {
                task: id.to_string(),
            });
        }
        let has_sibling = graph.siblings(&key).iter().any(|sibling| sibling != &key);
        let depended_on = graph
            .walk()
            .any(|other| other.depends_on.iter().any(|edge| edge.target == key));
        if has_sibling
            && task.edges.is_empty()
            && task.depends_on.is_empty()
            && !depended_on
            && graph.dependents(&key).is_empty()
        {
            needs.push(Need::Edges {
                task: id.to_string(),
            });
        }
        let size = match task.shape {
            Shape::Leaf => task.size,
            Shape::Group => Some(chains.remaining(&key)),
        };
        if let (Some(limit), Some(size)) = (settings.max_size, size)
            && size > limit
        {
            let open_todos = tasks.get(id).map_or(0, |task| open_todos(task));
            oversized.push(Oversized {
                task: id.to_string(),
                size,
                limit,
                splittable: task.shape == Shape::Leaf && added.contains(id) && open_todos >= 2,
            });
        }
    }

    let exempt: BTreeSet<&str> = table
        .exemptions
        .iter()
        .flat_map(|exemption| exemption.tags.iter().map(|tag| tag.value.as_str()))
        .collect();
    let known: BTreeSet<String> = graph_of(master)
        .map(|master| {
            master
                .walk()
                .flat_map(|task| task.areas.iter().cloned())
                .collect()
        })
        .unwrap_or_default();
    // The project's own tree, top group included: the planned order is the top group's children.
    let (deps, top_order, area_tags) = match change.projects.first() {
        Some(project) => (
            DepGraph::from_project(&project.task),
            child_order(&project.task)
                .into_iter()
                .filter_map(|task| task.id().map(str::to_string))
                .collect(),
            effective_areas(&project.task),
        ),
        None => (DepGraph::from_nodes([]), Vec::new(), HashMap::new()),
    };
    let areas_of = |id: &str| -> Vec<String> { area_tags.get(id).cloned().unwrap_or_default() };
    let mut conflicts = BTreeSet::new();
    for id in &part {
        let Some(task) = graph.task(&PickId::new(*id)) else {
            continue;
        };
        for tag in &task.areas {
            if !known.contains(tag) && !exempt.contains(tag.as_str()) {
                conflicts.insert(Conflict::NewTag {
                    tag: tag.clone(),
                    task: id.to_string(),
                });
            }
        }
        for edge in &task.depends_on {
            let to = edge.target.0.as_str();
            if graph
                .task(&edge.target)
                .is_some_and(|target| target.state == TaskState::Cancelled)
            {
                conflicts.insert(Conflict::EdgeToCancelled {
                    from: id.to_string(),
                    to: to.to_string(),
                });
            }
            if let Some(tag) = deps.against_order(&top_order, id, to, areas_of) {
                conflicts.insert(Conflict::DependencyBehindArea {
                    from: id.to_string(),
                    to: to.to_string(),
                    tag,
                    mention: false,
                });
            }
        }
        for edge in &task.edges {
            if graph
                .task(&edge.target)
                .is_some_and(|target| target.state == TaskState::Cancelled)
            {
                conflicts.insert(Conflict::EdgeToCancelled {
                    from: id.to_string(),
                    to: edge.target.0.clone(),
                });
            }
        }
    }

    for id in &part {
        let Some(task) = tasks.get(id) else {
            continue;
        };
        mention_conflicts(
            id,
            task,
            &graph,
            &deps,
            &top_order,
            &areas_of,
            &mut conflicts,
        );
    }

    let numbers = numbers(&graph, table, settings);
    let conflicts: Vec<Conflict> = conflicts.into_iter().collect();
    let fast =
        needs.is_empty() && !conflicts.iter().any(Conflict::blocks_fast) && oversized.is_empty();
    Analysis {
        needs,
        conflicts,
        oversized,
        numbers,
        fast,
    }
}

/// The unlinked mentions in the text of `task` (goal and todo names) of another task that would
/// be against the planned order. The task's ancestors and descendants are left out, and so is a
/// mention the dependency graph already joins.
fn mention_conflicts(
    id: &str,
    task: &Task,
    graph: &PickGraph,
    deps: &DepGraph,
    top_order: &[String],
    areas_of: &dyn Fn(&str) -> Vec<String>,
    conflicts: &mut BTreeSet<Conflict>,
) {
    let Some(file) = &task.file else {
        return;
    };
    let key = PickId::new(id);
    let targets: Vec<MentionTarget> = graph
        .walk()
        .filter(|other| other.id != key)
        .filter(|other| !graph.is_under(&other.id, &key) && !graph.is_under(&key, &other.id))
        .map(|other| {
            let other_id = other.id.0.as_str();
            MentionTarget::new(
                other_id,
                Some(&deps.display_path(other_id)),
                Some(&deps.slug_path(other_id)),
                Some(&other.name),
            )
        })
        .collect();
    let task_marks = file.not_a_dependency();
    let texts = std::iter::once((Vec::new(), file.goal.as_str())).chain(
        file.todos
            .iter()
            .map(|todo| (todo.not_a_dependency(), todo.name.as_str())),
    );
    for (marks, text) in texts {
        for mention in mentions::find(text, &targets) {
            let to = mention.target.as_str();
            if marks.iter().chain(&task_marks).any(|mark| mark == to)
                || deps.waits_for(id, to)
                || deps.waits_for(to, id)
            {
                continue;
            }
            if let Some(tag) = deps.against_order(top_order, id, to, areas_of) {
                conflicts.insert(Conflict::DependencyBehindArea {
                    from: id.to_string(),
                    to: to.to_string(),
                    tag,
                    mention: true,
                });
            }
        }
    }
}

fn graph_of(tree: &WorkTree) -> Option<PickGraph> {
    let project = tree.projects.first()?;
    let id = project.task.id()?;
    from_work_tree(tree, id, &LiveFacts::default())
}

fn tasks_by_id(tree: &WorkTree) -> BTreeMap<&str, &Task> {
    fn walk<'a>(task: &'a Task, out: &mut BTreeMap<&'a str, &'a Task>) {
        if let Some(id) = task.id() {
            out.insert(id, task);
        }
        for child in &task.children {
            walk(child, out);
        }
    }
    let mut out = BTreeMap::new();
    if let Some(project) = tree.projects.first() {
        walk(&project.task, &mut out);
    }
    out
}

fn open_todos(task: &Task) -> usize {
    task.file.as_ref().map_or(0, |file| {
        file.todos
            .iter()
            .filter(|todo| todo.state == TodoState::Open)
            .count()
    })
}

fn numbers(graph: &PickGraph, table: &LaneTable, settings: &RebalanceSettings) -> Numbers {
    let tasks: Vec<_> = graph.walk().collect();
    let mut counts: BTreeMap<String, u32> = BTreeMap::new();
    for task in &tasks {
        for tag in graph.areas(&task.id) {
            *counts.entry(tag).or_default() += 1;
        }
    }
    let mut top_tags: Vec<TagCount> = counts
        .into_iter()
        .map(|(tag, tasks)| TagCount { tag, tasks })
        .collect();
    top_tags.sort_by(|a, b| b.tasks.cmp(&a.tasks).then_with(|| a.tag.cmp(&b.tag)));
    top_tags.truncate(usize::try_from(settings.report_top_tags).unwrap_or(usize::MAX));
    Numbers {
        tasks: count(tasks.len()),
        ready: count(
            graph
                .leaves()
                .filter(|leaf| leaf.state == TaskState::Ready)
                .count(),
        ),
        critical_path: critical_path(graph),
        parallel: parallel(graph, table, None),
        lanes: table
            .kinds
            .iter()
            .fold(0, |lanes: u32, kind| lanes.saturating_add(kind.count)),
        top_tags,
    }
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}
