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
use bongos_workflow_model::{Attention, NodeKey, PrereqPoint, PrereqWait};

/// Why a prerequisite cannot arrive; it lives with the run log's events
/// (`PrereqCannotArrive`).
pub use bongos_workflow_model::CannotArrive;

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
    /// The target can still arrive: the step waits on work.
    WillWait,
    /// A classifier says a person has to act, for the reason given; no run log event.
    NeedsYou(String),
    /// It cannot arrive (`PrereqCannotArrive` in the run log).
    CannotArrive(CannotArrive),
}

impl Arrival {
    /// What the run with `wait` waits on: "Waiting on work: …", "Waiting on you: <text>" or
    /// "Waiting on you: cannot arrive: …".
    pub fn attention(&self, wait: &PrereqWait) -> Attention {
        match self {
            Self::WillWait => Attention::WaitingOnWork(wait.text()),
            Self::NeedsYou(text) => Attention::WaitingOnYou(format!("Waiting on you: {text}")),
            Self::CannotArrive(why) => Attention::WaitingOnYou(wait.cannot_arrive_text(why)),
        }
    }

    /// Whether a person has to act on it.
    pub fn needs_a_person(&self) -> bool {
        !matches!(self, Self::WillWait)
    }
}

/// One parked step, as the waiting list and the classifiers read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrereqWaitInfo {
    pub run: String,
    pub key: NodeKey,
    /// The run's task id; empty for a run with no task.
    pub task: String,
    pub target: String,
    pub todo: Option<String>,
    pub point: PrereqPoint,
    pub needs: String,
    pub why: String,
    /// When the wait started (RFC 3339).
    pub since: String,
    /// The target as a person reads it: its goal, else its id.
    pub goal: String,
    pub arrival: Arrival,
}

impl PrereqWaitInfo {
    /// The info of `run`'s wait at `key`, with `arrival`.
    pub fn new(run: &str, task: &str, key: &NodeKey, wait: &PrereqWait, arrival: Arrival) -> Self {
        Self {
            run: run.to_string(),
            key: key.clone(),
            task: task.to_string(),
            target: wait.target.clone(),
            todo: wait.todo.clone(),
            point: wait.point,
            needs: wait.needs.clone(),
            why: wait.why.clone(),
            since: wait.since.clone(),
            goal: wait.target_name(),
            arrival,
        }
    }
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
