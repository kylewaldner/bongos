//! Whether a step's prerequisite can arrive, has arrived or is still to wait for: pure decisions
//! over the work tree (the verified tree joined with state) and the facts the writer gathers from
//! owner records and the runs of the target.
//!
//! [`resolve`] decides in a fixed order, the first that holds winning: `Unknown`, `OwnTask`,
//! `Cancelled`, `Reached`, `Halted`, `Blocked`, `BehindOwnEdge`, `WaitsOnThis`,
//! `TooManyReports`, else `Wait`. The order matters: the task model counts a cancelled target as
//! reached (and a group its cancelled children), so Cancelled is decided before Reached, and a
//! step is never told a cancelled target "has reached" its point.

use std::collections::BTreeMap;

use bongos_work_model::derive::{self, State};
use bongos_work_model::store::{Task, WorkTree};
use bongos_work_model::{Status, TodoState};
use bongos_workflow_model::{PrereqPoint, PrereqWait};
use serde::{Deserialize, Serialize};

/// Why a prerequisite cannot arrive from the state there is: a closed set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CannotArrive {
    /// No such task, or no such todo in it (also once a landing removed it).
    Unknown { target: String },
    /// The target is the run's own task, one of its ancestors, or (for a lane job) a task under
    /// the job's top-level task, which only the busy lane would pick.
    OwnTask,
    /// The target is cancelled, every leaf under it is, or its todo was skipped or cancelled: it
    /// produces no output.
    Cancelled { target: String },
    /// The top-level task holding the target has a halted owner, or the target's latest run is
    /// halted.
    Halted { target: String, lane: String },
    /// A run of the target (or of a leaf under it) has a step blocked on `item`.
    Blocked { target: String, item: String },
    /// The target is held back by an edge on this run's task (or an ancestor of it).
    BehindOwnEdge { target: String },
    /// A run of the target waits on a prerequisite that is this run's task (or an ancestor).
    WaitsOnThis { target: String },
    /// The node reported a prerequisite `n` times, past `unattended.max_prereq_reports`.
    TooManyReports { n: u32 },
    /// A classifier's reason.
    Other { text: String },
}

/// What [`resolve`] decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    /// Still to wait for: the wait unchanged.
    Wait(PrereqWait),
    /// The target is at its point: the step goes on.
    Reached,
    /// It cannot arrive from the state there is.
    CannotArrive(CannotArrive),
}

/// How a wait's arrival stands, as the waiting list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Arrival {
    WillWait,
    NeedsYou(String),
    CannotArrive(CannotArrive),
}

/// One run of a target task, as the writer read it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TargetRun {
    pub run: String,
    /// The task's latest run.
    pub latest: bool,
    pub halted: bool,
    /// The stop-list item of a blocked step, when one is.
    pub blocked: Option<String>,
    /// The targets (task ids) of its open prerequisite waits.
    pub waits_on: Vec<String>,
}

/// What [`resolve`] reads besides the work tree: owner records, the target's runs and how often
/// the node reported a prerequisite.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArrivalFacts {
    /// The top-level tasks whose owner record is halted, with the lane named there.
    pub halted_owners: BTreeMap<String, String>,
    /// For a lane job, the top-level task its lane holds.
    pub lane_top: Option<String>,
    /// The runs of each task, by task id.
    pub runs: BTreeMap<String, Vec<TargetRun>>,
    /// The node's prerequisite reports, this one included.
    pub reports: u32,
    /// `unattended.max_prereq_reports`.
    pub max_reports: u32,
}

/// Decides whether `wait`'s target, as `tree` and `facts` have it, can arrive, has arrived or is
/// still to wait for, for a step of a run of task `own` (see the module documentation for the
/// order).
pub fn resolve(wait: &PrereqWait, tree: &WorkTree, own: &str, facts: &ArrivalFacts) -> Resolved {
    let cannot = Resolved::CannotArrive;
    let Some(task) = tree.task_by_id(&wait.target) else {
        return cannot(CannotArrive::Unknown {
            target: wait.target_ref(),
        });
    };
    let todo = match &wait.todo {
        Some(id) => match task.file.as_ref().and_then(|file| {
            file.todos
                .iter()
                .find(|todo| todo.id.as_deref() == Some(id))
        }) {
            Some(todo) => Some(todo),
            None => {
                return cannot(CannotArrive::Unknown {
                    target: wait.target_ref(),
                });
            }
        },
        None => None,
    };
    let is_own = |id: &str| id == own || tree.is_ancestor(id, own);
    if is_own(&wait.target)
        || facts
            .lane_top
            .as_deref()
            .is_some_and(|top| tree.is_ancestor(top, &wait.target))
    {
        return cannot(CannotArrive::OwnTask);
    }
    let leaves = live_leaves(task, tree);
    let cancelled = match todo {
        Some(todo) => {
            matches!(todo.state, TodoState::Skipped | TodoState::Cancelled)
                || derive::state(task, tree) == State::Cancelled
        }
        None => derive::state(task, tree) == State::Cancelled || leaves.is_empty(),
    };
    if cancelled {
        return cannot(CannotArrive::Cancelled {
            target: wait.target_ref(),
        });
    }
    let reached = match (todo, wait.point) {
        (Some(todo), _) => todo.state == TodoState::Done,
        (None, PrereqPoint::Task(point)) => leaves.iter().all(|leaf| derive::reached(leaf, point)),
        (None, PrereqPoint::TodoDone) => false,
    };
    if reached {
        return Resolved::Reached;
    }
    // The target and every live leaf under it, whose runs and owners are read.
    let mut subjects: Vec<&Task> = vec![task];
    subjects.extend(leaves.iter().copied().filter(|leaf| leaf.dir != task.dir));
    let subject_ids: Vec<&str> = subjects.iter().filter_map(|task| task.id()).collect();
    let runs_of = |id: &str| facts.runs.get(id).into_iter().flatten();
    if let Some(lane) = ancestors(tree, &wait.target)
        .iter()
        .find_map(|id| facts.halted_owners.get(id))
    {
        return cannot(CannotArrive::Halted {
            target: wait.target_ref(),
            lane: lane.clone(),
        });
    }
    if subject_ids
        .iter()
        .any(|id| runs_of(id).any(|run| run.latest && run.halted))
    {
        return cannot(CannotArrive::Halted {
            target: wait.target_ref(),
            lane: String::new(),
        });
    }
    if let Some(item) = subject_ids
        .iter()
        .find_map(|id| runs_of(id).find_map(|run| run.blocked.clone()))
    {
        return cannot(CannotArrive::Blocked {
            target: wait.target_ref(),
            item,
        });
    }
    if derive::blocking_targets(task, tree)
        .iter()
        .any(|blocking| blocking.id().is_some_and(is_own))
    {
        return cannot(CannotArrive::BehindOwnEdge {
            target: wait.target_ref(),
        });
    }
    if subject_ids
        .iter()
        .any(|id| runs_of(id).any(|run| run.waits_on.iter().any(|waits_on| is_own(waits_on))))
    {
        return cannot(CannotArrive::WaitsOnThis {
            target: wait.target_ref(),
        });
    }
    if facts.reports > facts.max_reports {
        return cannot(CannotArrive::TooManyReports { n: facts.reports });
    }
    Resolved::Wait(wait.clone())
}

/// The leaves under `task` (the task itself when it is one) that are not cancelled, nor under a
/// cancelled group.
fn live_leaves<'a>(task: &'a Task, tree: &WorkTree) -> Vec<&'a Task> {
    fn walk<'a>(task: &'a Task, tree: &WorkTree, out: &mut Vec<&'a Task>) {
        let cancelled = task
            .file
            .as_ref()
            .is_some_and(|file| file.status == Status::Cancelled);
        if cancelled {
            return;
        }
        if task.children.is_empty() {
            if derive::state(task, tree) != State::Cancelled {
                out.push(task);
            }
            return;
        }
        for child in &task.children {
            walk(child, tree, out);
        }
    }
    let mut out = Vec::new();
    walk(task, tree, &mut out);
    out
}

/// The ids of `id` and every task above it, nearest first.
fn ancestors(tree: &WorkTree, id: &str) -> Vec<String> {
    let mut ids = vec![id.to_string()];
    let mut current = id.to_string();
    while let Some(parent) = tree.parent_of(&current).and_then(Task::id) {
        ids.push(parent.to_string());
        current = parent.to_string();
    }
    ids
}

/// The target of a prerequisite as a person reads it: the task's goal, or for a todo
/// "<task goal>: <todo name>"; empty when the tree has no such task.
pub fn target_goal(tree: &WorkTree, target: &str, todo: Option<&str>) -> String {
    let Some(task) = tree.task_by_id(target) else {
        return String::new();
    };
    let goal = task.named_goal();
    let todo_name = todo.and_then(|id| {
        task.file
            .as_ref()?
            .todos
            .iter()
            .find(|todo| todo.id.as_deref() == Some(id))
            .map(|todo| todo.name.clone())
    });
    match todo_name {
        Some(name) => format!("{goal}: {name}"),
        None => goal,
    }
}

/// The text a step whose prerequisite arrived resumes with: "The prerequisite <goal> has reached
/// <point>; its result is <result>. Continue.", the result being the target's when it has one.
pub fn arrival_text(wait: &PrereqWait, tree: &WorkTree) -> String {
    let goal = match target_goal(tree, &wait.target, wait.todo.as_deref()) {
        goal if goal.is_empty() => wait.target_name(),
        goal => goal,
    };
    let result = tree
        .task_by_id(&wait.target)
        .and_then(|task| task.file.as_ref()?.result.as_ref())
        .and_then(|result| {
            let mut urls: Vec<&str> = result.url.iter().map(String::as_str).collect();
            urls.extend(result.urls.iter().map(String::as_str));
            urls.dedup();
            (!urls.is_empty()).then(|| urls.join(", "))
        });
    bongos_workflow_model::prereq::reached_text(&goal, &wait.point, result.as_deref())
}
