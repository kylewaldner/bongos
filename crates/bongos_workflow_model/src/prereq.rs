//! A step that needs the output of another task that is not there yet: the report a node's result
//! carries (`bongos_prerequisite`), the wait the run parks in until the target arrives, and the
//! text the step is resumed with once it has. Only while unattended runs are on.

use bongos_work_model::UnblockPoint;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The engine-owned result field of a prerequisite report.
pub const PREREQUISITE_FIELD: &str = "bongos_prerequisite";

/// The engine-owned fields that each report what a step cannot go on without. A result carries at
/// most one of them together with a prerequisite.
pub const REPORT_FIELDS: [&str; 3] = [PREREQUISITE_FIELD, "bongos_stop", "bongos_question"];

/// The detail of the definition failure of a result with a prerequisite report and another one.
pub const MORE_THAN_ONE_REPORT: &str = "more than one engine-owned report";

/// The header the reached text is appended under when the step starts a new session.
pub const REACHED_HEADER: &str = "Prerequisite reached:";

/// Where the target has to get: a task's unblock point, or "done" for a todo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrereqPoint {
    Task(UnblockPoint),
    TodoDone,
}

impl PrereqPoint {
    /// The point as a person reads it: `implemented`, `review`, `merged` or `done`.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Task(UnblockPoint::Implemented) => "implemented",
            Self::Task(UnblockPoint::Review) => "review",
            Self::Task(UnblockPoint::Merged) => "merged",
            Self::TodoDone => "done",
        }
    }
}

/// A prerequisite report as a result carries it: `target` is a task id or `<task id>/<todo id>`,
/// `point` the task's unblock point (`merged` when absent; ignored for a todo).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrereqReport {
    pub target: String,
    pub todo: Option<String>,
    pub point: PrereqPoint,
    pub needs: String,
    pub why: String,
}

#[derive(Deserialize)]
struct ReportValue {
    target: String,
    #[serde(default)]
    point: Option<UnblockPoint>,
    #[serde(default)]
    needs: String,
    #[serde(default)]
    why: String,
}

impl PrereqReport {
    /// The report in `result`'s `bongos_prerequisite`; `None` when it is absent, null, not an
    /// object of the report's shape, or names no target.
    pub fn from_result(result: &Value) -> Option<Self> {
        let value = result.get(PREREQUISITE_FIELD)?;
        let report = serde_json::from_value::<ReportValue>(value.clone()).ok()?;
        let target = report.target.trim();
        let (task, todo) = match target.split_once('/') {
            Some((task, todo)) => (task.trim(), Some(todo.trim().to_string())),
            None => (target, None),
        };
        if task.is_empty() || todo.as_deref().is_some_and(str::is_empty) {
            return None;
        }
        let point = if todo.is_some() {
            PrereqPoint::TodoDone
        } else {
            PrereqPoint::Task(report.point.unwrap_or(UnblockPoint::Merged))
        };
        Some(Self {
            target: task.to_string(),
            todo,
            point,
            needs: report.needs.trim().to_string(),
            why: report.why.trim().to_string(),
        })
    }
}

/// Whether `result` carries a prerequisite report together with another engine-owned report
/// (`bongos_stop` or `bongos_question`): a definition failure, "node output invalid: more than
/// one engine-owned report".
pub fn more_than_one_report(result: &Value) -> bool {
    let present = |field: &str| result.get(field).is_some_and(|value| !value.is_null());
    present(PREREQUISITE_FIELD) && REPORT_FIELDS.iter().filter(|field| present(field)).count() > 1
}

/// What a parked step waits for: the target task (and todo), the point it has to reach, what the
/// step needs of it and why, since when (RFC 3339), and the target's goal when the wait started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrereqWait {
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub todo: Option<String>,
    pub point: PrereqPoint,
    #[serde(default)]
    pub needs: String,
    #[serde(default)]
    pub why: String,
    pub since: String,
    /// The target's goal (and the todo's name) as the work tree named it when the wait started;
    /// empty when the target was not found.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub goal: String,
}

impl PrereqWait {
    /// The wait for `report`, since `since`, naming the target `goal`.
    pub fn from_report(report: &PrereqReport, since: impl Into<String>, goal: String) -> Self {
        Self {
            target: report.target.clone(),
            todo: report.todo.clone(),
            point: report.point,
            needs: report.needs.clone(),
            why: report.why.clone(),
            since: since.into(),
            goal,
        }
    }

    /// The target as `bongos_prerequisite` names it: the task id, or `<task id>/<todo id>`.
    pub fn target_ref(&self) -> String {
        match &self.todo {
            Some(todo) => format!("{}/{todo}", self.target),
            None => self.target.clone(),
        }
    }

    /// The target as a person reads it: its goal, else its id.
    pub fn target_name(&self) -> String {
        if self.goal.is_empty() {
            self.target_ref()
        } else {
            self.goal.clone()
        }
    }

    /// "Waiting on work: <target goal> (<point>), for <needs>".
    pub fn text(&self) -> String {
        let mut text = format!(
            "Waiting on work: {} ({})",
            self.target_name(),
            self.point.label()
        );
        if !self.needs.is_empty() {
            text.push_str(&format!(", for {}", self.needs));
        }
        text
    }
}

/// Why a prerequisite cannot arrive from the state there is: a closed set, and a classifier's
/// reason (`Other`).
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

impl CannotArrive {
    /// Why, as a person reads it, the target named `name`: "<name> is halted on build-2".
    pub fn reason(&self, name: &str) -> String {
        match self {
            Self::Unknown { .. } => format!("{name} is not in the work tree"),
            Self::OwnTask => format!("{name} is this job's own work"),
            Self::Cancelled { .. } => format!("{name} is cancelled"),
            Self::Halted { lane, .. } if lane.is_empty() => format!("{name} is halted"),
            Self::Halted { lane, .. } => format!("{name} is halted on {lane}"),
            Self::Blocked { item, .. } => format!("{name} is blocked on {item}"),
            Self::BehindOwnEdge { .. } => format!("{name} waits for this step's task to finish"),
            Self::WaitsOnThis { .. } => format!("{name} waits on this step's task"),
            Self::TooManyReports { n } => {
                format!("this step reported a prerequisite {n} times, the last {name}")
            }
            Self::Other { text } => format!("{name}: {text}"),
        }
    }
}

impl PrereqWait {
    /// "Waiting on you: cannot arrive: <target goal> is halted on build-2; this step needs
    /// <needs>".
    pub fn cannot_arrive_text(&self, why: &CannotArrive) -> String {
        let mut text = format!(
            "Waiting on you: cannot arrive: {}",
            why.reason(&self.target_name())
        );
        if !self.needs.is_empty() {
            text.push_str(&format!("; this step needs {}", self.needs));
        }
        text
    }
}

/// What cleared a prerequisite wait.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrereqCleared {
    /// The target reached its point.
    Reached,
    /// A person answered the wait (`wait` `Unblock`): the step resumes told `answer`.
    Person { by: String, answer: String },
}

/// What a step whose prerequisite arrived is told: "The prerequisite <goal> has reached <point>;
/// its result is <result>. Continue.", without the result part when the target has none.
pub fn reached_text(goal: &str, point: &PrereqPoint, result: Option<&str>) -> String {
    match result.map(str::trim).filter(|result| !result.is_empty()) {
        Some(result) => format!(
            "The prerequisite {goal} has reached {}; its result is {result}. Continue.",
            point.label()
        ),
        None => format!(
            "The prerequisite {goal} has reached {}. Continue.",
            point.label()
        ),
    }
}
