//! Branch-owning task groups: a group that declares a `[group_branch]` owns one branch for its
//! children.

use serde::{Deserialize, Serialize};

use crate::error::{Error, ErrorKind, Result};
use crate::store::{Task, WorkTree};
use crate::types::Timestamp;
use crate::{GroupBranch, LandingMode, ProjectFile};

/// Whether the task declares a `[group_branch]`.
pub fn is_branch_group(task: &Task) -> bool {
    task.file
        .as_ref()
        .is_some_and(|file| file.group_branch.is_some())
}

/// The nearest branch-owning group above `task`, or `None` when no ancestor declares one. The
/// task itself is never returned.
pub fn branch_group_of<'a>(task: &Task, tree: &'a WorkTree) -> Option<&'a Task> {
    let mut path = Vec::new();
    for project in &tree.projects {
        if find_path(&project.task, task, &mut path) {
            return nearest(&path);
        }
    }
    for activity in &tree.activities {
        for oneoff in &activity.oneoffs {
            if find_path(oneoff, task, &mut path) {
                return nearest(&path);
            }
        }
    }
    None
}

fn nearest<'a>(ancestors: &[&'a Task]) -> Option<&'a Task> {
    ancestors
        .iter()
        .rev()
        .copied()
        .find(|ancestor| is_branch_group(ancestor))
}

/// Fills `path` with the ancestors of `target` under `root`, outermost first, and returns whether
/// `target` was found.
fn find_path<'a>(root: &'a Task, target: &Task, path: &mut Vec<&'a Task>) -> bool {
    if root.dir == target.dir {
        return true;
    }
    path.push(root);
    for child in &root.children {
        if find_path(child, target, path) {
            return true;
        }
    }
    path.pop();
    false
}

/// The identifier of one run of a group job (a design or finish workflow run).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GroupRunId(pub String);

impl std::fmt::Display for GroupRunId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The jobs of a group that keep a [`Phase`] in its [`GroupRecord`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GroupJob {
    /// The design run, which creates the group's children.
    Design,
    /// The finish run, which lands the group branch.
    Finish,
}

impl GroupJob {
    fn word(self) -> &'static str {
        match self {
            GroupJob::Design => "design",
            GroupJob::Finish => "finish",
        }
    }
}

/// Where one job of a group stands.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum Phase {
    /// The job has not run, or a failed run was released or retaken.
    #[default]
    NotRun,
    /// A run of the job is going on.
    Running { run: GroupRunId },
    /// The job finished; `created` counts what it made (the children a design created).
    Done { created: u32 },
    /// The job failed. `fix` names the fix item holding the failure, when one does.
    Failed {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fix: Option<String>,
    },
}

/// How a run of a design or finish job ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhaseEnd {
    Done { created: u32 },
    Failed { reason: String },
}

/// A pending request to bring the group branch up to date with its base.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateRequest {
    /// When the update was asked for.
    pub at: Timestamp,
}

/// How an update of the group branch ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateOutcome {
    /// The branch already held its base; nothing was merged.
    UpToDate,
    /// The base was merged into the branch.
    Merged,
    /// The merge met conflicts and was not made.
    Conflicted,
    /// The update could not run.
    Failed { reason: String },
}

/// The run record of a branch-owning group. A group with no record reads as the default: every
/// phase [`Phase::NotRun`], nothing requested.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GroupRecord {
    pub finish_requested: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_update_at: Option<Timestamp>,
    pub design: Phase,
    pub finish: Phase,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update: Option<UpdateRequest>,
}

impl GroupRecord {
    /// The phase of `job`.
    pub fn phase(&self, job: GroupJob) -> &Phase {
        match job {
            GroupJob::Design => &self.design,
            GroupJob::Finish => &self.finish,
        }
    }

    fn phase_mut(&mut self, job: GroupJob) -> &mut Phase {
        match job {
            GroupJob::Design => &mut self.design,
            GroupJob::Finish => &mut self.finish,
        }
    }
}

/// Why a transition of a [`GroupRecord`] was refused; the record is left as it was.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "refusal", rename_all = "kebab-case")]
pub enum GroupRefusal {
    #[error("the group's {} is already running (run {run})", .job.word())]
    AlreadyRunning { job: GroupJob, run: GroupRunId },
    #[error("the group's {} is already done", .job.word())]
    AlreadyDone { job: GroupJob },
    #[error("the group's {} failed; release or retake it first", .job.word())]
    StillFailed { job: GroupJob },
    #[error("the group's {} has no run going on", .job.word())]
    NotRunning { job: GroupJob },
    #[error("the group's {} is running as run {running}, not run {ended}", .job.word())]
    OtherRun {
        job: GroupJob,
        running: GroupRunId,
        ended: GroupRunId,
    },
    #[error("the group's {} has not failed", .job.word())]
    NotFailed { job: GroupJob },
    #[error("the group's failed {} is held by fix {held}", .job.word())]
    HeldByOther { job: GroupJob, held: String },
    #[error("the group's {} is not a failure held by fix {item}", .job.word())]
    NotHeldBy { job: GroupJob, item: String },
    #[error("the update request time {at:?} is not a timestamp")]
    BadTimestamp { at: String },
}

/// The result of a transition: the new record, or why it was refused.
pub type Transition = Result<GroupRecord, GroupRefusal>;

fn started(record: &GroupRecord, job: GroupJob, run: GroupRunId) -> Transition {
    match record.phase(job) {
        Phase::NotRun => {}
        Phase::Running { run } => {
            return Err(GroupRefusal::AlreadyRunning {
                job,
                run: run.clone(),
            });
        }
        Phase::Done { .. } => return Err(GroupRefusal::AlreadyDone { job }),
        Phase::Failed { .. } => return Err(GroupRefusal::StillFailed { job }),
    }
    let mut next = record.clone();
    *next.phase_mut(job) = Phase::Running { run };
    Ok(next)
}

fn ended(record: &GroupRecord, job: GroupJob, run: &GroupRunId, end: PhaseEnd) -> Transition {
    match record.phase(job) {
        Phase::Running { run: running } if running == run => {}
        Phase::Running { run: running } => {
            return Err(GroupRefusal::OtherRun {
                job,
                running: running.clone(),
                ended: run.clone(),
            });
        }
        _ => return Err(GroupRefusal::NotRunning { job }),
    }
    let mut next = record.clone();
    *next.phase_mut(job) = match end {
        PhaseEnd::Done { created } => Phase::Done { created },
        PhaseEnd::Failed { reason } => Phase::Failed { reason, fix: None },
    };
    Ok(next)
}

/// Starts the design run `run`. Refused unless the design has not run.
pub fn design_started(record: &GroupRecord, run: GroupRunId) -> Transition {
    started(record, GroupJob::Design, run)
}

/// Ends the design run `run`. Refused unless that run is the one going on.
pub fn design_ended(record: &GroupRecord, run: &GroupRunId, end: PhaseEnd) -> Transition {
    ended(record, GroupJob::Design, run, end)
}

/// Starts the finish run `run` and clears `finish_requested`. Refused unless the finish has not
/// run. It does not check the design phase: the caller decides when a finish is due.
pub fn finish_started(record: &GroupRecord, run: GroupRunId) -> Transition {
    let mut next = started(record, GroupJob::Finish, run)?;
    next.finish_requested = false;
    Ok(next)
}

/// Ends the finish run `run`. Refused unless that run is the one going on.
pub fn finish_ended(record: &GroupRecord, run: &GroupRunId, end: PhaseEnd) -> Transition {
    ended(record, GroupJob::Finish, run, end)
}

/// Asks for the finish run of the group: sets `finish_requested`. Refused while the finish is
/// running, done or failed (a failed finish is taken back with [`retake`], which requests it).
pub fn finish_requested(record: &GroupRecord) -> Transition {
    match record.phase(GroupJob::Finish) {
        Phase::NotRun => {}
        Phase::Running { run } => {
            return Err(GroupRefusal::AlreadyRunning {
                job: GroupJob::Finish,
                run: run.clone(),
            });
        }
        Phase::Done { .. } => {
            return Err(GroupRefusal::AlreadyDone {
                job: GroupJob::Finish,
            });
        }
        Phase::Failed { .. } => {
            return Err(GroupRefusal::StillFailed {
                job: GroupJob::Finish,
            });
        }
    }
    let mut next = record.clone();
    next.finish_requested = true;
    Ok(next)
}

/// Asks for an update of the group branch. A request already pending is kept (it is the older).
pub fn update_requested(record: &GroupRecord, request: UpdateRequest) -> Transition {
    let mut next = record.clone();
    next.update.get_or_insert(request);
    Ok(next)
}

/// Starts an update of the group branch, which takes the pending request: a request made while
/// it runs stays pending for the next one.
pub fn update_started(record: &GroupRecord) -> Transition {
    let mut next = record.clone();
    next.update = None;
    Ok(next)
}

/// Ends an update of the group branch at `at`. An update that left the branch current (up to
/// date or merged) sets `last_update_at`.
pub fn update_ended(record: &GroupRecord, outcome: &UpdateOutcome, at: Timestamp) -> Transition {
    let mut next = record.clone();
    if matches!(outcome, UpdateOutcome::UpToDate | UpdateOutcome::Merged) {
        next.last_update_at = Some(at);
    }
    Ok(next)
}

/// Marks the failed `job` as held by the fix `item`. Refused unless the job failed and no other
/// fix holds it.
pub fn failed_held(record: &GroupRecord, job: GroupJob, item: &str) -> Transition {
    let mut next = record.clone();
    match next.phase_mut(job) {
        Phase::Failed {
            fix: Some(held), ..
        } if held != item => Err(GroupRefusal::HeldByOther {
            job,
            held: held.clone(),
        }),
        Phase::Failed { fix, .. } => {
            *fix = Some(item.to_string());
            Ok(next)
        }
        _ => Err(GroupRefusal::NotFailed { job }),
    }
}

/// Releases the failed `job` held by the fix `item` back to [`Phase::NotRun`]. Only a failure
/// held by that same item is released, never an unheld one or one another item holds.
pub fn failed_released(record: &GroupRecord, job: GroupJob, item: &str) -> Transition {
    match record.phase(job) {
        Phase::Failed {
            fix: Some(held), ..
        } if held == item => {
            let mut next = record.clone();
            *next.phase_mut(job) = Phase::NotRun;
            Ok(next)
        }
        _ => Err(GroupRefusal::NotHeldBy {
            job,
            item: item.to_string(),
        }),
    }
}

/// Takes the failed `job` back to [`Phase::NotRun`], held by a fix or not; a retaken finish is
/// also requested again (`finish_requested`).
pub fn retake(record: &GroupRecord, job: GroupJob) -> Transition {
    if !matches!(record.phase(job), Phase::Failed { .. }) {
        return Err(GroupRefusal::NotFailed { job });
    }
    let mut next = record.clone();
    *next.phase_mut(job) = Phase::NotRun;
    if job == GroupJob::Finish {
        next.finish_requested = true;
    }
    Ok(next)
}

/// A change of a group's run record a command asks for, as a value that can cross to the process
/// that writes the records. The writer decides it on the record it finds ([`GroupOp::decide`]),
/// so a decision that depends on the record is never made on a stale copy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum GroupOp {
    /// Asks for an update of the group branch, made at `at` (a TOML datetime).
    UpdateRequested { at: String },
    /// Takes the failed `job` back.
    Retake { job: GroupJob },
    /// Retakes a failed finish, else requests the finish.
    RetakeOrFinish,
    /// Clears `finish_requested`, for a finish run that started outside the record.
    WithdrawFinish,
}

impl GroupOp {
    /// An update request made now.
    pub fn update_requested_now() -> Self {
        GroupOp::UpdateRequested {
            at: crate::types::now().to_string(),
        }
    }

    /// The transition of `record` this op asks for.
    pub fn decide(&self, record: &GroupRecord) -> Transition {
        match self {
            GroupOp::UpdateRequested { at } => {
                let Ok(at) = at.parse() else {
                    return Err(GroupRefusal::BadTimestamp { at: at.clone() });
                };
                update_requested(record, UpdateRequest { at })
            }
            GroupOp::Retake { job } => retake(record, *job),
            GroupOp::RetakeOrFinish => {
                if matches!(record.finish, Phase::Failed { .. }) {
                    retake(record, GroupJob::Finish)
                } else {
                    finish_requested(record)
                }
            }
            GroupOp::WithdrawFinish => {
                let mut next = record.clone();
                next.finish_requested = false;
                Ok(next)
            }
        }
    }
}

/// The group defaults a project's `[task_groups]` table declares; every field is optional.
/// `design_workflow` and `finish_workflow` name the workflows a new group branch starts with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectGroupDefaults {
    pub landing: Option<LandingMode>,
    pub landing_retries: Option<u32>,
    pub update_when_behind: Option<u32>,
    pub design_workflow: Option<String>,
    pub finish_workflow: Option<String>,
}

/// The group defaults of the user's settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserGroupDefaults {
    pub landing: LandingMode,
    pub retries: u32,
    pub behind: u32,
}

/// What a group branch follows: how it lands, how often landing is retried and how far behind
/// its base it may fall before it is updated (0 never updates it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupPolicy {
    pub landing: LandingMode,
    pub retries: u32,
    pub behind: u32,
}

/// Reads the optional `[task_groups]` table of `project.toml`. A value of the wrong type or an
/// unknown `landing` is an error to report, never a panic.
pub fn project_defaults(project: &ProjectFile) -> Result<ProjectGroupDefaults> {
    let Some(table) = project.extra.get("task_groups") else {
        return Ok(ProjectGroupDefaults::default());
    };
    let table = table
        .as_table()
        .ok_or_else(|| invalid("`task_groups` must be a table"))?;
    let landing = match table.get("landing") {
        None => None,
        Some(value) => match value.as_str() {
            Some("direct") => Some(LandingMode::Direct),
            Some("pull-request") => Some(LandingMode::PullRequest),
            _ => {
                return Err(invalid(
                    "`task_groups.landing` must be \"direct\" or \"pull-request\"",
                ));
            }
        },
    };
    Ok(ProjectGroupDefaults {
        landing,
        landing_retries: count(table, "landing_retries")?,
        update_when_behind: count(table, "update_when_behind")?,
        design_workflow: workflow_name(table, "design_workflow")?,
        finish_workflow: workflow_name(table, "finish_workflow")?,
    })
}

fn workflow_name(table: &toml::Table, key: &str) -> Result<Option<String>> {
    match table.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_str()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(|name| Some(name.to_string()))
            .ok_or_else(|| invalid(&format!("`task_groups.{key}` must be a workflow name"))),
    }
}

fn count(table: &toml::Table, key: &str) -> Result<Option<u32>> {
    match table.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_integer()
            .and_then(|number| u32::try_from(number).ok())
            .map(Some)
            .ok_or_else(|| invalid(&format!("`task_groups.{key}` must be a whole number"))),
    }
}

fn invalid(message: &str) -> Error {
    Error::new(ErrorKind::Syntax(message.to_string()))
}

/// Resolves a group's policy: the group's own value, else the project's, else the user's. A
/// group's `update_when_behind = false` turns updating off (0); `true` follows the project and
/// user threshold.
pub fn policy(
    group: &GroupBranch,
    project: &ProjectGroupDefaults,
    user: &UserGroupDefaults,
) -> GroupPolicy {
    let threshold = project.update_when_behind.unwrap_or(user.behind);
    GroupPolicy {
        landing: group.landing.or(project.landing).unwrap_or(user.landing),
        retries: group
            .landing_retries
            .or(project.landing_retries)
            .unwrap_or(user.retries),
        behind: match group.update_when_behind {
            Some(false) => 0,
            _ => threshold,
        },
    }
}
