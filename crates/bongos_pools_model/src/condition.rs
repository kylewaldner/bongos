//! On-completion conditions (`all_done`, `task_done`) over the joined state of the matching tasks,
//! and the edge that decides whether a change fires a trigger. Pure: the caller reads the tasks
//! and the stored value.

use crate::decl::{AllDone, On};

/// What the condition needs to know about one task, read by the caller through its transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskFacts {
    pub id: String,
    pub work_kind: Option<String>,
    /// The task's ancestors, so a descendant of `under` has it in the list.
    pub ancestors: Vec<String>,
    /// The joined state of the task is Done (leaf or group).
    pub state_done: bool,
    /// The task has a `checks.owed` marker.
    pub checks_owed: bool,
    /// The task has a valid `checks.done` record.
    pub checks_done: bool,
}

impl TaskFacts {
    /// Done, with the hold rule applied: a task with a `checks.owed` marker and no valid
    /// `checks.done` record is held, so not Done.
    pub fn is_done(&self) -> bool {
        self.state_done && !(self.checks_owed && !self.checks_done)
    }
}

/// The tasks a condition looks at.
pub trait ConditionView {
    fn tasks(&self) -> &[TaskFacts];
}

impl ConditionView for [TaskFacts] {
    fn tasks(&self) -> &[TaskFacts] {
        self
    }
}

impl ConditionView for Vec<TaskFacts> {
    fn tasks(&self) -> &[TaskFacts] {
        self
    }
}

/// Whether a task matches an `all_done` condition.
pub fn matches(all_done: &AllDone, task: &TaskFacts) -> bool {
    match all_done {
        AllDone::WorkKind(kind) => task.work_kind.as_deref() == Some(kind.as_str()),
        AllDone::Under(under) => task.ancestors.iter().any(|ancestor| ancestor == under),
    }
}

/// The value of a condition now. `all_done` is true when at least one task matches and every
/// matching task is Done; an empty set is false. `task_done` is that task's Done. Any other kind
/// of trigger is not a condition and is false.
pub fn evaluate(condition: &On, view: &(impl ConditionView + ?Sized)) -> bool {
    let tasks = view.tasks();
    match condition {
        On::AllDone(all_done) => {
            let mut matching = tasks.iter().filter(|task| matches(all_done, task));
            let Some(first) = matching.next() else {
                return false;
            };
            first.is_done() && matching.all(TaskFacts::is_done)
        }
        On::TaskDone(id) => tasks.iter().any(|task| task.id == *id && task.is_done()),
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Fire,
    NoFire,
}

/// Fires when the stored value is `false` and either image is `true`: a condition that turned
/// true and false again inside one change is not lost, because the before-image still shows true.
pub fn edge(stored: bool, before: bool, after: bool) -> Edge {
    if !stored && (before || after) {
        Edge::Fire
    } else {
        Edge::NoFire
    }
}

/// The result of looking at a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Observation {
    pub edge: Edge,
    /// The value to store: always the after-image.
    pub store: bool,
}

/// `edge` with the first evaluation: with no stored value (a newly declared trigger) the value is
/// stored without firing.
pub fn observe(stored: Option<bool>, before: bool, after: bool) -> Observation {
    let edge = match stored {
        Some(stored) => edge(stored, before, after),
        None => Edge::NoFire,
    };
    Observation {
        edge,
        store: after,
    }
}
