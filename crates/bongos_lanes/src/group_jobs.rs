//! Group jobs: the design, update and finish jobs of branch-owning task groups, run by free lanes
//! through a [`PickExtension`] beside the picker.
//!
//! [`GroupJobs::before_pick`] and [`GroupJobs::after_pick`] build each branch-owning group's
//! facts ([`PickGroup`]) from its declaration ([`GroupDecl`], cached by
//! [`GroupJobs::refresh`]), its run record ([`GroupRecord`]), the pick's graph and the leaves'
//! live landings, and take the first candidate of [`group_candidates`] for their slot. A group job
//! is an [`AssignedWork::Extension`] of kind [`GROUP_JOB_KIND`] on the group's own id, whose tree
//! is a fresh run tree cut from the remote group branch; the job's run id, group and job are kept
//! in the lanes' store ([`JOBS_NAMESPACE`]) from the pick to the job's end.
//!
//! The phases. Under the local authority the pick writes the started phase (`design_started`,
//! `finish_started`, or for an update `update_started`, which takes the request) in the lane's own
//! transaction, so the phase and the job commit together or not at all; a write that fails fails
//! the transaction ([`ExtensionPick::Fail`]). Under a remote authority the group's record is its
//! own remote record, which no transaction of the lanes holds: the dispatcher claims the group's
//! task first (the claim's swap admits one lane of all engines), and the job's
//! [`PickExtension::before_start`] writes the started phase to the remote with a compare and swap
//! before the run is asked for (a refusal or a failed write clears the job as not started). A
//! process that dies between that write and the run's start leaves a `Running` phase no claim or
//! run names, which [`GroupJobs::refresh`] clears.
//!
//! [`GroupJobs::job_changed`] writes the ending phase: a design's `Done` counts the tasks its
//! landed graph edits created, a failed or halted design or finish is `Failed { fix: None }` and
//! halts the lane with its text (the owner's stop), a cancel or a job that never started clears
//! `Running`. A design that created nothing makes the group done: the transaction writes only
//! `design: Done { created: 0 }`, and the next refresh (the job's end starts a pass) writes
//! `status = done` on the group's task file through the work store, as it does for any group left
//! with that pair, so a write lost in between is repaired by the refresh after it.
//!
//! [`GroupJobs::refresh`] also follows a failed phase's fix under a remote authority: the group's
//! task record names the fix item holding it (`held_by` on its note), which the phase records
//! (`failed_held`); once no claim names that item any more the phase is released to `NotRun`
//! (`failed_released`) and the job is a candidate again. A failure no fix item holds yet stays.
//!
//! A project with no branch-owning group is not touched: every call passes at once.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, anyhow};
use bongos_lanes_model::group_jobs::GroupSlot;
use bongos_lanes_model::rank::rank_key;
use bongos_lanes_model::{
    AssignedWork, Assignment, BusyUnit, Chains, GROUP_JOB_KIND, GroupChild, GroupJob,
    GroupWait, GroupWaitReason, GroupWorkflows, JobRecord, LaneId, LaneTable, LanesState,
    PickGraph, PickGroup, PickOptions, RunSubject, TaskId, short_run,
};
use bongos_project_repo::{SharedState, SharedWrites, StateRead, StateTx, StateWriter};
use bongos_project_repo_model::authority::RecordKey;
use bongos_work_engine::group_store::{GroupStore, GroupsExporter};
use bongos_work_model::groups::{
    self, GroupJob as PhaseJob, GroupRecord, GroupRefusal, GroupRunId, Phase, ProjectGroupDefaults,
    Transition, UserGroupDefaults,
};
use bongos_work_model::store::{Task as WorkTask, WorkTree};
use bongos_work_model::{GroupBranch, LandingMode};
use bongos_workflow::{RunTree, StartRequest};
use bongos_workflow_model::record::{EndState, Lifecycle};
use gpui::{App, AppContext as _, Task};
use serde::{Deserialize, Serialize};

use crate::pick_extension::{
    ExtensionPick, Holds, JobChange, LaneAfterJob, PickContext, PickExtension, PickExtensions,
    instance_room, pick_context, pick_holds, run_at_node, run_created, run_failure,
    task_active_run, transaction_project,
};
use crate::remote_claims::TaskClaim;
use crate::store::read_state_in;

/// The `kv` namespace of the lanes' store that keeps each group job from its pick to its end, by
/// run id.
pub const JOBS_NAMESPACE: &str = "group-jobs";

/// The node of a leaf's run that lands its work on the group branch; while one runs, the group's
/// update waits.
pub const LAND_GROUP_NODE: &str = "land-group";

/// The shipped workflow of a group's update.
pub const UPDATE_WORKFLOW: &str = "update-group";

/// Who group jobs write as in the work store.
const AUTHOR: &str = "group jobs";

/// A branch-owning group as its task file declares it, with what the group jobs read of its
/// children.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupDecl {
    pub id: TaskId,
    pub branch: GroupBranch,
    /// The `[task_groups]` table of the group's project.
    pub project: ProjectGroupDefaults,
    /// The group's children in order, each finished or not and when it landed.
    pub children: Vec<GroupChild>,
    /// The group's own task file says done.
    pub done: bool,
}

/// The branch-owning groups of project `project` (its top group's id or slug) in `tree`; none for
/// a project the tree does not have.
pub fn group_decls(tree: &WorkTree, project: &str) -> Vec<GroupDecl> {
    let Some(found) = tree
        .projects
        .iter()
        .find(|candidate| candidate.task.id() == Some(project) || candidate.slug == project)
    else {
        return Vec::new();
    };
    let defaults = match found.file.as_ref().map(groups::project_defaults) {
        Some(Ok(defaults)) => defaults,
        Some(Err(error)) => {
            log::warn!("group jobs: the [task_groups] table of {project}: {error}");
            ProjectGroupDefaults::default()
        }
        None => ProjectGroupDefaults::default(),
    };
    let mut decls = Vec::new();
    for task in found.task.walk() {
        let Some(file) = task.file.as_ref() else {
            continue;
        };
        let Some(branch) = file.group_branch.as_deref() else {
            continue;
        };
        decls.push(GroupDecl {
            id: TaskId::new(file.id.clone()),
            branch: branch.clone(),
            project: defaults,
            children: children_of(task, tree),
            done: file.status == bongos_work_model::Status::Done,
        });
    }
    decls
}

fn children_of(task: &WorkTask, tree: &WorkTree) -> Vec<GroupChild> {
    use bongos_work_model::derive::{self, State};
    derive::child_order(task)
        .into_iter()
        .filter_map(|child| {
            let file = child.file.as_ref()?;
            let landed_at = file
                .result
                .as_ref()
                .and_then(|result| result.landed())
                .map(|landed| landed.at);
            let finished = landed_at.is_some()
                || matches!(
                    derive::state(child, tree),
                    State::Done | State::Cancelled | State::Merged
                );
            Some(GroupChild {
                id: TaskId::new(file.id.clone()),
                finished,
                landed_at,
            })
        })
        .collect()
}

/// Where a project's group run records live.
#[derive(Clone)]
pub enum GroupBacking {
    /// In the project's own state, in the lanes' transactions.
    Local(Arc<StateWriter>),
    /// On a remote authority: each record its own remote record, and the group's task record
    /// (its claim) beside it.
    Remote {
        store: Arc<GroupStore>,
        state: Arc<dyn SharedState>,
    },
}

/// What group jobs read and write outside the lanes' transactions. The app's is
/// [`AppGroupHost`]; tests give their own.
pub trait GroupJobsHost: Send + Sync {
    /// The branch-owning groups of `project` now.
    fn groups(&self, project: &str, cx: &App) -> Vec<GroupDecl>;
    /// The user's group defaults.
    fn user_defaults(&self, cx: &App) -> UserGroupDefaults;
    /// Where `project`'s group records live; `None` when the project is not open here.
    fn backing(&self, project: &str, cx: &App) -> Option<GroupBacking>;
    /// The writer of `project`'s lanes state.
    fn lanes_writer(&self, project: &str, cx: &App) -> Option<Arc<StateWriter>>;
    /// Whether run `run` is active in this process's run engine.
    fn run_active(&self, run: &str, cx: &App) -> bool;
    /// Writes `status = done` on group `group`'s task file of `project`, as a command of the
    /// work store. A file already done is no error.
    fn mark_done(&self, project: &str, group: &TaskId, cx: &mut App) -> Task<Result<()>>;
}

/// A group job's entry in [`JOBS_NAMESPACE`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct JobEntry {
    group: String,
    job: String,
    /// The update request an update took at its pick, put back when it never starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request: Option<groups::UpdateRequest>,
}

impl JobEntry {
    fn job(&self) -> Option<GroupJob> {
        match self.job.as_str() {
            "design" => Some(GroupJob::Design),
            "update" => Some(GroupJob::Update),
            "finish" => Some(GroupJob::Finish),
            _ => None,
        }
    }
}

fn read_entry(read: &StateRead, run: &str) -> Result<Option<JobEntry>> {
    match read.kv(JOBS_NAMESPACE).get(run)? {
        Some(value) => Ok(Some(
            value
                .try_into()
                .context("reading a group job of the lanes state")?,
        )),
        None => Ok(None),
    }
}

fn entries(read: &StateRead) -> Result<Vec<(String, JobEntry)>> {
    read.kv(JOBS_NAMESPACE)
        .scan("")?
        .into_iter()
        .map(|(run, value)| {
            let entry: JobEntry = value
                .try_into()
                .context("reading a group job of the lanes state")?;
            Ok((run, entry))
        })
        .collect()
}

/// The phase job of a group job; `None` for the update, which keeps no phase.
fn phase_job(job: GroupJob) -> Option<PhaseJob> {
    match job {
        GroupJob::Design => Some(PhaseJob::Design),
        GroupJob::Finish => Some(PhaseJob::Finish),
        GroupJob::Update => None,
    }
}

fn set_phase(record: &mut GroupRecord, job: PhaseJob, phase: Phase) {
    match job {
        PhaseJob::Design => record.design = phase,
        PhaseJob::Finish => record.finish = phase,
    }
}

/// The started phase of `job` as run `run`: the design or finish `Running`, the update's request
/// taken.
fn started(record: &GroupRecord, job: GroupJob, run: &str) -> Transition {
    let run = GroupRunId(run.to_string());
    match job {
        GroupJob::Design => groups::design_started(record, run),
        GroupJob::Finish => groups::finish_started(record, run),
        GroupJob::Update => groups::update_started(record),
    }
}

/// How a group job's run ended, for its phase.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PhaseWrite {
    /// The run ended so.
    Ended(groups::PhaseEnd),
    /// The run never ran, or was cancelled before it failed: `Running` goes back to `NotRun`.
    Cleared,
}

/// `record` with `job`'s phase of run `run` written as `write`. A run that is not the one going
/// on writes nothing, but for a failed run that a retry made succeed: its `Failed` becomes the
/// end.
fn written(record: &GroupRecord, job: PhaseJob, run: &str, write: &PhaseWrite) -> Transition {
    let current = record.phase(job);
    let running = matches!(current, Phase::Running { run: running } if running.0 == run);
    let mut next = record.clone();
    match write {
        PhaseWrite::Ended(end) => {
            let retried = matches!(current, Phase::Failed { .. })
                && matches!(end, groups::PhaseEnd::Done { .. });
            if !running && !retried {
                return Err(GroupRefusal::NotRunning { job });
            }
            set_phase(
                &mut next,
                job,
                match end {
                    groups::PhaseEnd::Done { created } => Phase::Done { created: *created },
                    groups::PhaseEnd::Failed { reason } => Phase::Failed {
                        reason: reason.clone(),
                        fix: None,
                    },
                },
            );
        }
        PhaseWrite::Cleared => {
            if !running {
                return Err(GroupRefusal::NotRunning { job });
            }
            set_phase(&mut next, job, Phase::NotRun);
        }
    }
    Ok(next)
}

/// A write of a remote group record owed by a job's end, kept until it lands.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OwedWrite {
    project: String,
    group: TaskId,
    job: PhaseJob,
    run: String,
    write: PhaseWrite,
}

/// What the group jobs know of one project, as the last refresh read it.
#[derive(Clone, Default)]
struct ProjectFacts {
    groups: Vec<GroupDecl>,
    user: Option<UserGroupDefaults>,
    backing: Option<GroupBacking>,
    /// The remote records as last read; `None` until the first read under a remote authority.
    records: Option<BTreeMap<TaskId, GroupRecord>>,
    /// The last pick's waits, for the dry run.
    lines: Vec<String>,
    /// Why each group's last job was refused right before its start, until its next pick.
    refused: BTreeMap<TaskId, String>,
}

impl ProjectFacts {
    fn remote(&self) -> Option<(&Arc<GroupStore>, &Arc<dyn SharedState>)> {
        match &self.backing {
            Some(GroupBacking::Remote { store, state }) => Some((store, state)),
            _ => None,
        }
    }
}

#[derive(Default)]
struct JobsState {
    projects: BTreeMap<String, ProjectFacts>,
    /// Remote writes owed by job ends, not landed yet.
    owed: Vec<OwedWrite>,
    /// Runs whose started phase this process wrote to a remote and that have not ended.
    starting: BTreeSet<String>,
}

/// The pick extension of group jobs; see the module documentation.
#[derive(Clone)]
pub struct GroupJobs {
    host: Arc<dyn GroupJobsHost>,
    state: Arc<Mutex<JobsState>>,
}

/// The fallback of the user's group defaults, as `default.json` has them.
pub const FALLBACK_DEFAULTS: UserGroupDefaults = UserGroupDefaults {
    landing: LandingMode::Direct,
    retries: 3,
    behind: 50,
};

impl GroupJobs {
    pub fn new(host: Arc<dyn GroupJobsHost>) -> Self {
        Self {
            host,
            state: Arc::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, JobsState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn facts(&self, project: &str) -> Option<ProjectFacts> {
        self.lock().projects.get(project).cloned()
    }

    fn note(&self, project: &str, group: &TaskId, line: String) {
        let mut state = self.lock();
        let facts = state.projects.entry(project.to_string()).or_default();
        facts.refused.insert(group.clone(), line);
    }

    fn pick(&self, tx: &mut StateTx, lane: &LaneId, slot: GroupSlot) -> ExtensionPick {
        let Some(context) = pick_context() else {
            return ExtensionPick::Pass;
        };
        let Some(facts) = self.facts(&context.project) else {
            return ExtensionPick::Pass;
        };
        if facts.groups.is_empty() {
            return ExtensionPick::Pass;
        }
        match self.try_pick(tx, lane, slot, &context, &facts) {
            Ok(pick) => pick,
            Err(error) => {
                log::error!(
                    "group jobs: {lane} of {} takes no group job: {error:#}",
                    context.project
                );
                ExtensionPick::Pass
            }
        }
    }

    fn try_pick(
        &self,
        tx: &mut StateTx,
        lane: &LaneId,
        slot: GroupSlot,
        context: &PickContext,
        facts: &ProjectFacts,
    ) -> Result<ExtensionPick> {
        let remote = facts.remote().is_some();
        // Under a remote authority nothing is picked before the records were first read.
        if remote && facts.records.is_none() {
            return Ok(ExtensionPick::Pass);
        }
        let holds = match pick_holds(&tx.as_read()) {
            Holds::Ready(holds) => holds,
            Holds::NotReady(_) => return Ok(ExtensionPick::Pass),
        };
        let state = read_state_in(tx)?;
        let jobs = entries(&tx.as_read())?;
        let facts_of = self.pick_groups(tx, context, facts, &jobs)?;
        let options = PickOptions {
            holds,
            ..PickOptions::default()
        };
        let busy = busy_units(&state, &context.graph);
        let found = bongos_lanes_model::group_candidates(
            &facts_of,
            &context.table,
            &state,
            lane,
            &options,
            &busy,
        );
        let mut lines: Vec<String> = found
            .waits
            .iter()
            .map(|waiting| {
                format!(
                    "group {} {}: {}",
                    waiting.group,
                    waiting.job.word(),
                    reason_text(&waiting.reason)
                )
            })
            .collect();
        let candidates = match slot {
            GroupSlot::BeforePick => found.before_pick(),
            GroupSlot::AfterPick => found.after_pick(),
        };
        let mut pick = ExtensionPick::Pass;
        for candidate in candidates {
            if let Err(reason) = instance_room(tx, &candidate.workflow) {
                lines.push(format!(
                    "group {} {}: {reason}",
                    candidate.group,
                    candidate.job.word()
                ));
                continue;
            }
            let run = bongos_work_model::new_id();
            let record = facts_of
                .iter()
                .find(|group| group.id == candidate.group)
                .map(|group| group.record.clone())
                .unwrap_or_default();
            // Re-checked on the record as this transaction holds it.
            let next = match started(&record, candidate.job, &run) {
                Ok(next) => next,
                Err(refusal) => {
                    lines.push(format!(
                        "group {} {}: {refusal}",
                        candidate.group,
                        candidate.job.word()
                    ));
                    continue;
                }
            };
            let entry = JobEntry {
                group: candidate.group.0.clone(),
                job: candidate.job.word().to_string(),
                request: match candidate.job {
                    GroupJob::Update => record.update.clone(),
                    GroupJob::Design | GroupJob::Finish => None,
                },
            };
            let written = toml::Value::try_from(&entry)
                .context("writing a group job")
                .and_then(|value| tx.kv(JOBS_NAMESPACE).put(&run, value))
                .and_then(|()| {
                    // Under a remote authority the phase is written before the start.
                    if remote {
                        Ok(())
                    } else {
                        GroupStore::put_in(tx, &candidate.group.0, &next)
                    }
                });
            if let Err(error) = written {
                return Ok(ExtensionPick::Fail(format!(
                    "writing the {} of group {}: {error:#}",
                    candidate.job.word(),
                    candidate.group
                )));
            }
            pick = ExtensionPick::Assign(Assignment {
                work: candidate.work.clone(),
                workflow: candidate.workflow.clone(),
                inputs: Vec::new(),
                rank: candidate.rank.clone(),
                reason: format!("the {} of group {}", candidate.job.word(), candidate.group),
                owner_change: Vec::new(),
                refresh_first: false,
                refresh: None,
                run_id: Some(run),
                unattended: None,
                exemptions: Vec::new(),
            });
            break;
        }
        let mut state = self.lock();
        if let Some(facts) = state.projects.get_mut(&context.project) {
            facts.lines = lines;
            if let ExtensionPick::Assign(assignment) = &pick
                && let AssignedWork::Extension {
                    task: Some(group), ..
                } = &assignment.work
            {
                facts.refused.remove(group);
            }
        }
        Ok(pick)
    }

    /// The facts of every declared group the pick's graph has.
    fn pick_groups(
        &self,
        tx: &StateTx,
        context: &PickContext,
        facts: &ProjectFacts,
        jobs: &[(String, JobEntry)],
    ) -> Result<Vec<PickGroup>> {
        let graph = &context.graph;
        let chains = Chains::compute(graph);
        let user = facts.user.unwrap_or(FALLBACK_DEFAULTS);
        let mut found = Vec::new();
        for decl in &facts.groups {
            let Some(task) = graph.task(&decl.id) else {
                continue;
            };
            let record = match &facts.records {
                Some(records) => records.get(&decl.id).cloned().unwrap_or_default(),
                None => GroupStore::read_in(tx, &decl.id.0)?,
            };
            let path = graph.path(&decl.id);
            let mut edges = Vec::new();
            let mut held = None;
            for step in &path {
                if let Some(step) = graph.task(step) {
                    edges.extend(step.edges.iter().cloned());
                    edges.extend(step.depends_on.iter().cloned());
                    held = held.or_else(|| step.held.clone());
                }
            }
            // A group job picked and not ended yet keeps the group as an active run would.
            let active_run = task_active_run(&decl.id.0)
                .or_else(|| task.active_run.clone())
                .or_else(|| {
                    jobs.iter()
                        .find(|(_, entry)| entry.group == decl.id.0)
                        .map(|(run, _)| run.clone())
                });
            let landing_live = graph.leaves_under(&decl.id).iter().any(|leaf| {
                task_active_run(&leaf.id.0)
                    .or_else(|| leaf.active_run.clone())
                    .is_some_and(|run| run_at_node(&run, LAND_GROUP_NODE))
            });
            found.push(PickGroup {
                id: decl.id.clone(),
                path,
                repo: decl.branch.repository.clone(),
                branch: decl.branch.name.trim().to_string(),
                policy: groups::policy(&decl.branch, &decl.project, &user),
                record,
                // The behind count is not read yet: no threshold update is offered.
                behind: None,
                landing_live,
                children: decl.children.clone(),
                edges,
                held,
                areas: graph.areas(&decl.id),
                active_run,
                work_kind: task.work_kind.clone(),
                workflows: GroupWorkflows {
                    design: decl.branch.design_workflow.clone(),
                    update: Some(UPDATE_WORKFLOW.to_string()),
                    finish: decl.branch.finish_workflow.clone(),
                },
                rank: rank_key(graph, &chains, &decl.id, &|step: &TaskId, _| {
                    graph.has_started_leaf(step)
                }),
            });
        }
        Ok(found)
    }

    /// Settles a change of a group job's run; see the module documentation.
    fn settle(
        &self,
        tx: &mut StateTx,
        job: &JobRecord,
        change: &JobChange,
    ) -> Result<LaneAfterJob> {
        let run = job.run_id.as_str();
        let entry = read_entry(&tx.as_read(), run)?;
        let group = match (&entry, &job.subject) {
            (Some(entry), _) => TaskId::new(entry.group.clone()),
            (None, RunSubject::Task(task)) => task.clone(),
            (None, RunSubject::Other(_)) => return Ok(LaneAfterJob::Idle),
        };
        let kind = entry.as_ref().and_then(JobEntry::job);
        let project = transaction_project();
        let facts = project.as_deref().and_then(|project| self.facts(project));
        let remote = facts.as_ref().is_some_and(|facts| facts.remote().is_some());
        let short = short_run(run);
        let (write, after, done) = match change {
            JobChange::Lifecycle(Lifecycle::Ended(EndState::Succeeded)) => {
                let created = match kind {
                    Some(GroupJob::Design) => run_created(run).unwrap_or(0),
                    _ => 0,
                };
                let end = groups::PhaseEnd::Done { created };
                (Some(PhaseWrite::Ended(end)), LaneAfterJob::Idle, true)
            }
            JobChange::Lifecycle(Lifecycle::Ended(EndState::Failed) | Lifecycle::Halted) => {
                let what = match change {
                    JobChange::Lifecycle(Lifecycle::Halted) => "halted",
                    _ => "failed",
                };
                let reason = run_failure(run).unwrap_or_else(|| format!("run {short} {what}"));
                match kind {
                    Some(GroupJob::Update) | None => (
                        None,
                        LaneAfterJob::CloseRun(format!(
                            "closed by group jobs: the update of group {group} {what}"
                        )),
                        false,
                    ),
                    Some(job) => (
                        Some(PhaseWrite::Ended(groups::PhaseEnd::Failed {
                            reason: reason.clone(),
                        })),
                        LaneAfterJob::Halt(format!(
                            "the {} of group {group} {what}: {reason}",
                            job.word()
                        )),
                        false,
                    ),
                }
            }
            JobChange::Lifecycle(Lifecycle::Cancelled) => {
                (Some(PhaseWrite::Cleared), LaneAfterJob::Idle, true)
            }
            JobChange::Lifecycle(_) => return Ok(LaneAfterJob::KeepRunning),
            JobChange::Refused { .. } | JobChange::NotStarted { .. } => {
                if let (Some(GroupJob::Update), Some(request)) =
                    (kind, entry.as_ref().and_then(|entry| entry.request.clone()))
                    && !remote
                {
                    let record = GroupStore::read_in(tx, &group.0)?;
                    let next = groups::update_requested(&record, request)
                        .map_err(|refusal| anyhow!("{refusal}"))?;
                    GroupStore::put_in(tx, &group.0, &next)?;
                }
                (Some(PhaseWrite::Cleared), LaneAfterJob::Idle, true)
            }
        };
        if let (Some(write), Some(job)) = (write, kind.and_then(phase_job)) {
            if remote {
                if let Some(project) = &project {
                    let mut state = self.lock();
                    state.owed.push(OwedWrite {
                        project: project.clone(),
                        group: group.clone(),
                        job,
                        run: run.to_string(),
                        write,
                    });
                }
            } else {
                let record = GroupStore::read_in(tx, &group.0)?;
                match written(&record, job, run, &write) {
                    Ok(next) => GroupStore::put_in(tx, &group.0, &next)?,
                    Err(refusal) => {
                        log::info!("group jobs: run {short} of group {group}: {refusal}");
                    }
                }
            }
        }
        if done {
            tx.kv(JOBS_NAMESPACE).delete(run)?;
            self.lock().starting.remove(run);
        }
        Ok(after)
    }

    /// The re-check of a group job on fresh state right before its run starts, and under a
    /// remote authority its started phase written to the remote.
    fn start_check(
        &self,
        project: &str,
        job: &JobRecord,
        cx: &mut App,
    ) -> Option<Task<Result<(), String>>> {
        let writer = self.host.lanes_writer(project, cx)?;
        let run = job.run_id.clone();
        let entry = match writer.read(|read| read_entry(read, &run)) {
            Ok(Some(entry)) => entry,
            Ok(None) => return None,
            Err(error) => {
                return Some(Task::ready(Err(format!(
                    "reading the group job of run {run}: {error:#}"
                ))));
            }
        };
        let Some(kind) = entry.job() else {
            return Some(Task::ready(Err(format!(
                "run {run} is no known group job ({})",
                entry.job
            ))));
        };
        let group = TaskId::new(entry.group.clone());
        let decls = self.host.groups(project, cx);
        if let Err(refusal) = recheck(&decls, &group, kind) {
            self.note(
                project,
                &group,
                format!("group {group} {}: refused at its start: {refusal}", kind.word()),
            );
            return Some(Task::ready(Err(refusal)));
        }
        match self.host.backing(project, cx) {
            Some(GroupBacking::Remote { store, .. }) => {
                let jobs = self.clone();
                Some(cx.foreground_executor().spawn(async move {
                    let applied = store
                        .apply(&group.0, |record| started(record, kind, &run))
                        .await;
                    match applied {
                        Ok(Ok(next)) => {
                            let mut state = jobs.lock();
                            state.starting.insert(run.clone());
                            if let Some(records) = state
                                .projects
                                .values_mut()
                                .filter_map(|facts| facts.records.as_mut())
                                .find(|records| records.contains_key(&group))
                            {
                                records.insert(group.clone(), next);
                            }
                            Ok(())
                        }
                        Ok(Err(refusal)) => Err(format!("group {group}: {refusal}")),
                        Err(error) => Err(format!(
                            "writing the {} of group {group} to the remote: {error:#}",
                            kind.word()
                        )),
                    }
                }))
            }
            Some(GroupBacking::Local(_)) | None => {
                let record = match writer.read(|read| {
                    groups_record(read, &group.0)
                }) {
                    Ok(record) => record,
                    Err(error) => {
                        return Some(Task::ready(Err(format!(
                            "reading the record of group {group}: {error:#}"
                        ))));
                    }
                };
                let ours = match phase_job(kind) {
                    Some(job) => matches!(
                        record.phase(job),
                        Phase::Running { run: running } if running.0 == run
                    ),
                    None => true,
                };
                Some(Task::ready(if ours {
                    Ok(())
                } else {
                    Err(format!(
                        "the {} of group {group} is no longer run {}",
                        kind.word(),
                        short_run(&run)
                    ))
                }))
            }
        }
    }

    /// The refresh of `project`; see the module documentation.
    fn refresh_project(&self, project: &str, cx: &App) -> Task<bool> {
        let groups = self.host.groups(project, cx);
        let user = self.host.user_defaults(cx);
        let backing = self.host.backing(project, cx);
        let changed = {
            let mut state = self.lock();
            let facts = state.projects.entry(project.to_string()).or_default();
            let changed = facts.groups != groups || facts.user != Some(user);
            facts.groups = groups.clone();
            facts.user = Some(user);
            let remote = matches!(backing, Some(GroupBacking::Remote { .. }));
            if !remote {
                facts.records = None;
            }
            facts.backing = backing.clone();
            changed
        };
        if groups.is_empty() {
            return Task::ready(changed);
        }
        let jobs = self.clone();
        let host = self.host.clone();
        let project = project.to_string();
        // The local records are read and repaired at once, in one transaction of the store.
        let local = match &backing {
            Some(GroupBacking::Local(writer)) => {
                match self.refresh_local(&groups, writer, |run| host.run_active(run, cx)) {
                    Ok(found) => Some(found),
                    Err(error) => {
                        log::error!("group jobs: reading the groups of {project}: {error:#}");
                        return Task::ready(changed);
                    }
                }
            }
            Some(GroupBacking::Remote { .. }) => None,
            None => return Task::ready(changed),
        };
        cx.spawn(async move |cx| {
            let mut changed = changed;
            let records = match (local, &backing) {
                (Some((records, cleared)), _) => {
                    changed |= cleared;
                    records
                }
                (None, Some(GroupBacking::Remote { store, state })) => {
                    match jobs.refresh_remote(&project, &groups, store, state).await {
                        Ok((records, wrote)) => {
                            changed |= wrote;
                            records
                        }
                        Err(error) => {
                            log::error!("group jobs: reading the groups of {project}: {error:#}");
                            return changed;
                        }
                    }
                }
                (None, _) => return changed,
            };
            // A design that created nothing makes its group done: written after the design's
            // end committed (the job's end starts a pass, and so this refresh), and again by any
            // later refresh that finds the pair.
            for decl in &groups {
                let empty = matches!(
                    records.get(&decl.id).map(|record| &record.design),
                    Some(Phase::Done { created: 0 })
                );
                if !empty || decl.done || !decl.children.is_empty() {
                    continue;
                }
                let write = cx.update(|cx| host.mark_done(&project, &decl.id, cx));
                match write.await {
                    Ok(()) => changed = true,
                    Err(error) => log::error!(
                        "group jobs: writing that group {} of {project} is done: {error:#}",
                        decl.id
                    ),
                }
            }
            changed
        })
    }

    /// Under a remote authority: the owed end writes, then each group's record read fresh with its
    /// task record, the fix that holds a failed phase recorded or released, and a `Running` phase
    /// no claim or run names cleared. Answers the records and whether a write landed.
    async fn refresh_remote(
        &self,
        project: &str,
        groups: &[GroupDecl],
        store: &GroupStore,
        state: &Arc<dyn SharedState>,
    ) -> Result<(BTreeMap<TaskId, GroupRecord>, bool)> {
        let mut wrote = false;
        let owed: Vec<OwedWrite> = self
            .lock()
            .owed
            .iter()
            .filter(|owed| owed.project == project)
            .cloned()
            .collect();
        for write in owed {
            let applied = store
                .apply(&write.group.0, |record| {
                    written(record, write.job, &write.run, &write.write)
                })
                .await;
            match applied {
                Err(error) => {
                    log::error!(
                        "group jobs: writing the end of run {} of group {}: {error:#}",
                        short_run(&write.run),
                        write.group
                    );
                    continue;
                }
                Ok(Ok(_)) => wrote = true,
                Ok(Err(refusal)) => log::info!(
                    "group jobs: the end of run {} of group {}: {refusal}",
                    short_run(&write.run),
                    write.group
                ),
            }
            let mut jobs = self.lock();
            jobs.owed.retain(|owed| *owed != write);
            jobs.starting.remove(&write.run);
        }
        let ids: Vec<String> = groups.iter().map(|decl| decl.id.0.clone()).collect();
        let mut records: BTreeMap<TaskId, GroupRecord> = store
            .read_all(&ids)
            .await?
            .into_iter()
            .map(|(id, record)| (TaskId::new(id), record))
            .collect();
        let keys: Vec<RecordKey> = ids
            .iter()
            .filter_map(|id| RecordKey::Task(id.clone()).validated().ok())
            .collect();
        let claims = state.read_fresh(&keys).await?;
        for (id, record) in records.clone() {
            let claim = RecordKey::Task(id.0.clone())
                .validated()
                .ok()
                .and_then(|key| claims.get(&key).cloned())
                .and_then(|found| toml::from_str::<TaskClaim>(&found.body).ok());
            let held_by = claim
                .as_ref()
                .and_then(|claim| claim.note.as_ref())
                .and_then(|note| note.held_by.clone());
            let claimed = claim.as_ref().is_some_and(|claim| claim.lane.is_some());
            let (starting, owes) = {
                let jobs = self.lock();
                (
                    jobs.starting.clone(),
                    jobs.owed.iter().any(|owed| owed.group == id),
                )
            };
            for job in [PhaseJob::Design, PhaseJob::Finish] {
                let transition: Option<Box<dyn Fn(&GroupRecord) -> Transition>> =
                    match record.phase(job) {
                        Phase::Failed { fix: None, .. } => held_by.clone().map(|item| {
                            Box::new(move |record: &GroupRecord| {
                                groups::failed_held(record, job, &item)
                            }) as Box<dyn Fn(&GroupRecord) -> Transition>
                        }),
                        Phase::Failed {
                            fix: Some(item), ..
                        } if held_by.as_deref() != Some(item.as_str()) => {
                            let item = item.clone();
                            Some(Box::new(move |record: &GroupRecord| {
                                groups::failed_released(record, job, &item)
                            }))
                        }
                        Phase::Running { run }
                            if !claimed && !owes && !starting.contains(&run.0) =>
                        {
                            let run = run.0.clone();
                            Some(Box::new(move |record: &GroupRecord| {
                                written(record, job, &run, &PhaseWrite::Cleared)
                            }))
                        }
                        _ => None,
                    };
                let Some(transition) = transition else {
                    continue;
                };
                match store.apply(&id.0, |record| transition(record)).await {
                    Ok(Ok(next)) => {
                        wrote = true;
                        records.insert(id.clone(), next);
                    }
                    Ok(Err(refusal)) => {
                        log::info!("group jobs: group {id} of {project}: {refusal}")
                    }
                    Err(error) => {
                        log::error!("group jobs: writing group {id} of {project}: {error:#}")
                    }
                }
            }
        }
        let mut jobs = self.lock();
        if let Some(facts) = jobs.projects.get_mut(project) {
            if facts.records.as_ref() != Some(&records) {
                wrote = true;
            }
            facts.records = Some(records.clone());
        }
        Ok((records, wrote))
    }

    /// Under the local authority: each group's record, a `Running` phase that no lane job and no
    /// active run names cleared in one transaction. Answers the records and whether one was
    /// cleared.
    fn refresh_local(
        &self,
        groups: &[GroupDecl],
        writer: &StateWriter,
        active: impl Fn(&str) -> bool,
    ) -> Result<(BTreeMap<TaskId, GroupRecord>, bool)> {
        let stale = |records: &BTreeMap<TaskId, GroupRecord>, live: &BTreeSet<String>| {
            let mut stale = Vec::new();
            for (id, record) in records {
                for job in [PhaseJob::Design, PhaseJob::Finish] {
                    if let Phase::Running { run } = record.phase(job)
                        && !live.contains(&run.0)
                        && !active(&run.0)
                    {
                        stale.push((id.clone(), job, run.0.clone()));
                    }
                }
            }
            stale
        };
        let read_all = |read: &StateRead| -> Result<(BTreeMap<TaskId, GroupRecord>, BTreeSet<String>)> {
            let state = crate::store::read_state(read)?;
            let live = state
                .lanes
                .values()
                .filter_map(|lane| lane.job.as_ref().map(|job| job.run_id.clone()))
                .collect();
            let mut records = BTreeMap::new();
            for decl in groups {
                records.insert(decl.id.clone(), groups_record(read, &decl.id.0)?);
            }
            Ok((records, live))
        };
        let (records, live) = writer.read(read_all)?;
        if stale(&records, &live).is_empty() {
            return Ok((records, false));
        }
        // Cleared in one transaction, on the records and lane jobs it reads.
        writer.transact(|tx| {
            let (mut records, live) = read_all(&tx.as_read())?;
            let found = stale(&records, &live);
            for (id, job, run) in &found {
                let Some(record) = records.get_mut(id) else {
                    continue;
                };
                if let Ok(next) = written(record, *job, run, &PhaseWrite::Cleared) {
                    log::info!(
                        "group jobs: the {} of group {id} names run {}, which no lane or run \
                         holds; it is not run",
                        phase_word(*job),
                        short_run(run)
                    );
                    *record = next;
                    GroupStore::put_in(tx, &id.0, record)?;
                }
            }
            Ok((records, !found.is_empty()))
        })
    }
}

fn phase_word(job: PhaseJob) -> &'static str {
    match job {
        PhaseJob::Design => "design",
        PhaseJob::Finish => "finish",
    }
}

/// The record of group `group` in `read`.
fn groups_record(read: &StateRead, group: &str) -> Result<GroupRecord> {
    match read
        .kv(bongos_work_engine::group_store::KV_NAMESPACE)
        .get(&bongos_work_engine::group_store::group_key(group))?
    {
        Some(toml::Value::String(body)) => bongos_work_engine::group_store::parse_record(&body),
        Some(_) => Err(anyhow!("a group run record is not a TOML body")),
        None => Ok(GroupRecord::default()),
    }
}

/// Why group job `job` of `group` may no longer start on the fresh declarations `decls`.
fn recheck(decls: &[GroupDecl], group: &TaskId, job: GroupJob) -> Result<(), String> {
    let Some(decl) = decls.iter().find(|decl| decl.id == *group) else {
        return Err(format!("{group} no longer owns a group branch"));
    };
    match job {
        GroupJob::Design if !decl.children.is_empty() => {
            Err(format!("{group} has children; its design does not run"))
        }
        GroupJob::Finish => match decl.children.iter().find(|child| !child.finished) {
            Some(child) => Err(format!("{} is open", child.id)),
            None if decl.children.is_empty() => Err(format!("{group} has no children to finish")),
            None => Ok(()),
        },
        GroupJob::Design | GroupJob::Update => Ok(()),
    }
}

/// The units in flight on the lanes, which the area rule weighs a group against.
fn busy_units(state: &LanesState, graph: &PickGraph) -> Vec<BusyUnit> {
    state
        .lanes
        .iter()
        .filter_map(|(lane, record)| {
            let job = record.job.as_ref()?;
            let RunSubject::Task(task) = &job.subject else {
                return None;
            };
            Some(BusyUnit {
                task: task.clone(),
                areas: graph.areas(task),
                lane: Some(lane.clone()),
                where_: format!("in flight on {lane}"),
            })
        })
        .collect()
}

/// The text of a group job's wait.
pub fn reason_text(reason: &GroupWaitReason) -> String {
    match reason {
        GroupWaitReason::Pick(reason) => reason.to_string(),
        GroupWaitReason::Group(wait) => match wait {
            GroupWait::ChildOpen { child } => format!("waits for {child}"),
            GroupWait::NotUpdated => "waits for an update after the last landing".to_string(),
            GroupWait::Landing => "waits for the landing going on".to_string(),
            GroupWait::DesignDone => "the design already ran, runs or failed".to_string(),
            GroupWait::FinishStarted => "the finish already ran, runs or failed".to_string(),
            GroupWait::NoWorkflow => "no workflow, or no lane kind takes the group".to_string(),
        },
    }
}

impl PickExtension for GroupJobs {
    fn before_pick(&self, tx: &mut StateTx, lane: &LaneId) -> ExtensionPick {
        self.pick(tx, lane, GroupSlot::BeforePick)
    }

    fn after_pick(&self, tx: &mut StateTx, lane: &LaneId) -> ExtensionPick {
        self.pick(tx, lane, GroupSlot::AfterPick)
    }

    fn job_changed(
        &self,
        tx: &mut StateTx,
        lane: &LaneId,
        job: &JobRecord,
        change: JobChange,
    ) -> Option<LaneAfterJob> {
        if job.extension.as_deref() != Some(GROUP_JOB_KIND) {
            return None;
        }
        match self.settle(tx, job, &change) {
            Ok(after) => Some(after),
            Err(error) => {
                log::error!(
                    "group jobs: settling run {} of {lane} ({change:?}): {error:#}",
                    short_run(&job.run_id)
                );
                Some(match change {
                    JobChange::Lifecycle(Lifecycle::Ended(EndState::Failed) | Lifecycle::Halted) => {
                        LaneAfterJob::Halt(format!(
                            "the group job of run {} failed",
                            short_run(&job.run_id)
                        ))
                    }
                    JobChange::Lifecycle(
                        Lifecycle::Ended(EndState::Succeeded) | Lifecycle::Cancelled,
                    )
                    | JobChange::Refused { .. }
                    | JobChange::NotStarted { .. } => LaneAfterJob::Idle,
                    JobChange::Lifecycle(_) => LaneAfterJob::KeepRunning,
                })
            }
        }
    }

    /// The group jobs the lanes run, and each due group job's wait as the last pick saw it.
    fn explain(&self, project: &str, state: &LanesState, _table: &LaneTable) -> Vec<String> {
        let mut lines: Vec<String> = state
            .lanes
            .iter()
            .filter_map(|(lane, record)| {
                let job = record.job.as_ref()?;
                if job.extension.as_deref() != Some(GROUP_JOB_KIND) {
                    return None;
                }
                let RunSubject::Task(group) = &job.subject else {
                    return None;
                };
                Some(format!(
                    "{lane} runs {} for group {group} (run {})",
                    job.workflow,
                    short_run(&job.run_id)
                ))
            })
            .collect();
        if let Some(facts) = self.facts(project) {
            lines.extend(facts.lines);
            lines.extend(facts.refused.into_values());
        }
        lines
    }

    fn refresh(&self, project: &str, cx: &App) -> Task<bool> {
        self.refresh_project(project, cx)
    }

    fn before_start(
        &self,
        project: &str,
        _lane: &LaneId,
        job: &JobRecord,
        cx: &mut App,
    ) -> Option<Task<Result<(), String>>> {
        if job.extension.as_deref() != Some(GROUP_JOB_KIND) {
            return None;
        }
        self.start_check(project, job, cx)
    }
}

/// The start request of group job `job` of group `group` (its workflow `workflow`) on group
/// branch `branch` of the repository checkout `repo`: a task run with no todo, in a fresh run
/// tree cut from the remote group branch. The dispatcher's start of a group job has this
/// subject, workflow and tree; `task: ship group` starts a finish with it when no dispatcher
/// runs.
pub fn group_job_request(
    group: &TaskId,
    workflow: &str,
    repo: PathBuf,
    branch: &str,
) -> StartRequest {
    let mut request = StartRequest::new(group.0.clone());
    request.workflow = Some(workflow.to_string());
    request.tree = RunTree::Fresh {
        repo: Some(repo),
        base: Some(branch.to_string()),
        merge_into: None,
    };
    request
}

/// The app's [`GroupJobsHost`]: the open project repositories, the work store and the run
/// engine.
pub struct AppGroupHost;

impl AppGroupHost {
    fn repo(project: &str, cx: &App) -> Option<bongos_project_repo::ProjectRepo> {
        bongos_work_engine::project_repos::OpenProjectRepos::listed(cx)
            .into_iter()
            .map(|loaded| loaded.repo().clone())
            .find(|repo| repo.location().id == project)
    }
}

impl GroupJobsHost for AppGroupHost {
    fn groups(&self, project: &str, cx: &App) -> Vec<GroupDecl> {
        bongos_work_engine::WorkStore::global(cx)
            .and_then(|store| store.read(cx).snapshot())
            .map(|tree| group_decls(&tree, project))
            .unwrap_or_default()
    }

    fn user_defaults(&self, cx: &App) -> UserGroupDefaults {
        use settings::Settings as _;
        bongos_work_engine::group_settings::TaskGroupsSettings::try_get(cx)
            .map(UserGroupDefaults::from)
            .unwrap_or(FALLBACK_DEFAULTS)
    }

    fn backing(&self, project: &str, cx: &App) -> Option<GroupBacking> {
        let repo = Self::repo(project, cx)?;
        let system = repo.opened_authority()?;
        match system.shared() {
            SharedWrites::Remote(state) => {
                let store = GroupStore::for_project(&repo, cx.background_executor().clone())
                    .map_err(|error| log::error!("group jobs: the groups of {project}: {error:#}"))
                    .ok()?;
                Some(GroupBacking::Remote {
                    store: Arc::new(store),
                    state,
                })
            }
            SharedWrites::InTransaction => repo
                .state()
                .and_then(|state| state.writer())
                .cloned()
                .map(GroupBacking::Local),
        }
    }

    fn lanes_writer(&self, project: &str, cx: &App) -> Option<Arc<StateWriter>> {
        Self::repo(project, cx)?
            .state()
            .and_then(|state| state.writer())
            .cloned()
    }

    fn run_active(&self, run: &str, cx: &App) -> bool {
        cx.try_global::<bongos_workflow::WorkflowEngine>()
            .is_some_and(|engine| {
                engine
                    .lifecycle()
                    .status(run)
                    .is_some_and(bongos_workflow::RunStatus::is_active)
            })
    }

    fn mark_done(&self, _project: &str, group: &TaskId, cx: &mut App) -> Task<Result<()>> {
        let Some(store) = bongos_work_engine::WorkStore::global(cx) else {
            return Task::ready(Err(anyhow!("no work store is open")));
        };
        let id = group.0.clone();
        let ctx = bongos_work_model::commands::Context::new(AUTHOR, bongos_work_model::now());
        let write = store.update(cx, |store, cx| {
            store.write(
                ctx,
                move |tree, ctx| bongos_work_model::commands::close(tree, ctx, &id),
                cx,
            )
        });
        cx.background_spawn(async move {
            match write.await {
                Ok(_) => Ok(()),
                Err(error) if error.to_string().contains("already done") => Ok(()),
                Err(error) => Err(anyhow!("{error}")),
            }
        })
    }
}

/// Registers the group run records' state exporter, and [`GroupJobs`] after every other pick
/// extension (a queue pull keeps first claim on a free lane; a group job takes a lane the others
/// passed on).
pub fn init(cx: &mut App) {
    GroupsExporter::register();
    let jobs = GroupJobs::new(Arc::new(AppGroupHost));
    PickExtensions::register_last(Arc::new(jobs), cx);
}

#[cfg(test)]
#[path = "group_jobs_tests.rs"]
mod tests;
