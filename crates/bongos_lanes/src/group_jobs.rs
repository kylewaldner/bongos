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
//! before the run is asked for (a refusal or a failed write clears the job as not started; a
//! write that lands after the job was cleared is cleared again at once). A process that dies
//! between that write and the run's start leaves a `Running` phase no claim, job or run names,
//! which [`GroupJobs::refresh`] clears.
//!
//! Under a remote authority a job's end is owed to the remote: the end's transaction keeps it in
//! the job's entry (`ends`), which outlives the lane's job, and the next refresh writes it to the
//! group's remote record and then drops the entry. While an end is owed the engine keeps the
//! group's claim ([`PickExtension::kept_claims`]), so no engine's refresh sees a `Running` phase
//! no claim names and clears it, and a crash loses nothing: the entry is in the lanes' store.
//! The lane claims nothing new until that claim is released, so its lane ref names the group
//! throughout and a restarted engine recovers the claim (adopting no owner for it) and releases
//! it once the end landed.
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
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use bongos_lanes_model::group_jobs::GroupSlot;
use bongos_lanes_model::rank::rank_key;
use bongos_lanes_model::{
    AssignedWork, Assignment, BehindFact, BusyUnit, Chains, GROUP_JOB_KIND, GroupChild, GroupJob,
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

use crate::group_facts::{self, BehindCache, BranchRepository};
use crate::pick_extension::{
    ExtensionPick, Holds, JobChange, LaneAfterJob, PickContext, PickExtension, PickExtensions,
    instance_room, pick_context, pick_holds, run_at_node, run_created, run_failure,
    task_active_run,
};
use crate::remote_claims::TaskClaim;
use crate::store::read_state_in;

/// The `kv` namespace of the lanes' store that keeps each group job from its pick to its end, by
/// run id.
pub const JOBS_NAMESPACE: &str = "group-jobs";

/// The node of a leaf's run that lands its work on the group branch (the shipped ship PR workflow
/// names it `land`, and it uses the `land-group` program); while one runs, the group's update waits.
pub const LAND_GROUP_NODE: &str = "land";

/// The shipped workflow of a group's update.
pub const UPDATE_WORKFLOW: &str = bongos_workflow::shipped::UPDATE_GROUP;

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
            project: defaults.clone(),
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
    /// The checkout of repository `name` of `project` (`None` is the project's only repository)
    /// that group branches are counted in; `None` when it has none on this machine.
    fn branch_repository(
        &self,
        project: &str,
        name: Option<&str>,
        cx: &App,
    ) -> Option<BranchRepository>;
    /// Seconds between two behind refreshes of one repository.
    fn refresh_interval_seconds(&self, cx: &App) -> u64;
    /// Fetches `repository` from its remote, once for all of its groups.
    fn fetch(&self, repository: &BranchRepository, cx: &App) -> Task<Result<()>>;
    /// How many commits group branch `branch` of `repository` is behind its default branch, as
    /// the last fetch left the remote refs.
    fn behind(&self, repository: &BranchRepository, branch: &str, cx: &App) -> Task<Result<u32>>;
    /// Whether task group branches are on (`task_groups.branches`); while they are off no group
    /// is declared, so the group jobs touch nothing and say nothing.
    fn branches_on(&self, _cx: &App) -> bool {
        true
    }
    /// The run records of all the groups of all projects, by group id, as the last refresh read
    /// them, for the rows that show them. Called when they changed.
    fn publish_records(&self, _records: BTreeMap<String, GroupRecord>, _cx: &mut App) {}
}

/// A group job's entry in [`JOBS_NAMESPACE`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct JobEntry {
    group: String,
    job: String,
    /// The update request an update took at its pick, put back when it never starts.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "request_text"
    )]
    request: Option<groups::UpdateRequest>,
    /// The group's records live on a remote authority, as the pick saw it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    remote: bool,
    /// Under a remote authority, the phase writes the job's run owes the group's remote record,
    /// in order, until each lands.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ends: Vec<PhaseWrite>,
}

/// The update request of a [`JobEntry`] with its time as text: the lanes' store hands a time
/// back as text, which a TOML datetime field refuses to read.
mod request_text {
    use bongos_work_model::groups::UpdateRequest;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Text {
        at: String,
    }

    pub fn serialize<S: Serializer>(
        request: &Option<UpdateRequest>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        request
            .as_ref()
            .map(|request| Text {
                at: request.at.to_string(),
            })
            .serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<UpdateRequest>, D::Error> {
        Option::<Text>::deserialize(deserializer)?
            .map(|text| {
                text.at
                    .parse()
                    .map(|at| UpdateRequest { at })
                    .map_err(serde::de::Error::custom)
            })
            .transpose()
    }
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

fn put_entry(tx: &mut StateTx, run: &str, entry: &JobEntry) -> Result<()> {
    let value = toml::Value::try_from(entry).context("writing a group job")?;
    tx.kv(JOBS_NAMESPACE).put(run, value)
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "write", rename_all = "snake_case")]
enum PhaseWrite {
    /// The run succeeded, its graph edits having created `created` tasks.
    Done { created: u32 },
    /// The run failed or halted so.
    Failed { reason: String },
    /// The run never ran, or was cancelled before it failed: `Running` goes back to `NotRun`.
    Cleared,
}

/// `record` with `job`'s phase of run `run` written as `write`. A run that is not the one going
/// on writes nothing, but for a failed run that a retry made succeed: its `Failed` becomes the
/// end.
fn written(record: &GroupRecord, job: PhaseJob, run: &str, write: &PhaseWrite) -> Transition {
    let current = record.phase(job);
    let running = matches!(current, Phase::Running { run: running } if running.0 == run);
    let (phase, retried) = match write {
        PhaseWrite::Done { created } => (
            Phase::Done { created: *created },
            matches!(current, Phase::Failed { .. }),
        ),
        PhaseWrite::Failed { reason } => (
            Phase::Failed {
                reason: reason.clone(),
                fix: None,
            },
            false,
        ),
        PhaseWrite::Cleared => (Phase::NotRun, false),
    };
    if !running && !retried {
        return Err(GroupRefusal::NotRunning { job });
    }
    let mut next = record.clone();
    set_phase(&mut next, job, phase);
    Ok(next)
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
    /// The checkout of each repository of the groups (by name, `None` the only one), as the last
    /// refresh resolved it, where the pick reads the behind counts.
    repositories: BTreeMap<Option<String>, PathBuf>,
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
    /// The last error of each group's `status = done` write that failed, by project and group,
    /// so a write failing the same way at every refresh is logged once.
    done_failed: BTreeMap<(String, TaskId), String>,
    /// How far each group branch is behind, by repository checkout.
    behind: BehindCache,
    /// The projects whose behind counts changed since their last refresh resolved: a behind
    /// refresh runs on its own, and the next refresh of the project says the change.
    behind_changed: BTreeSet<String>,
    /// The records last published ([`GroupJobsHost::publish_records`]), by project.
    published: BTreeMap<String, BTreeMap<String, GroupRecord>>,
    /// The tests make every local phase write of a pick fail.
    #[cfg(test)]
    fail_phase_writes: bool,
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

    /// The cached behind count of branch `branch` in the checkout `path`.
    #[cfg(test)]
    pub(crate) fn behind_fact(&self, path: &PathBuf, branch: &str) -> Option<BehindFact> {
        self.lock().behind.fact(path, branch)
    }

    /// Whether the behind counts of `project` changed since this was last asked.
    pub(crate) fn take_behind_changed(&self, project: &str) -> bool {
        self.lock().behind_changed.remove(project)
    }

    /// Clears the behind fact of group `group`'s branch, after one of its update jobs ended.
    fn forget_behind(&self, group: &TaskId) {
        let mut state = self.lock();
        let found: Vec<(PathBuf, String)> = state
            .projects
            .values()
            .flat_map(|facts| {
                facts
                    .groups
                    .iter()
                    .filter(|decl| decl.id == *group)
                    .filter_map(|decl| {
                        let path = facts.repositories.get(&decl.branch.repository)?;
                        Some((path.clone(), decl.branch.name.trim().to_string()))
                    })
            })
            .collect();
        for (path, branch) in found {
            state.behind.clear(&path, &branch);
        }
    }

    /// Notes `records` as the records of `project`'s groups; the records of every project when
    /// they differ from the ones last published.
    fn publish(
        &self,
        project: &str,
        records: BTreeMap<String, GroupRecord>,
    ) -> Option<BTreeMap<String, GroupRecord>> {
        let mut state = self.lock();
        let known = state.published.get(project);
        if known == Some(&records) || (known.is_none() && records.is_empty()) {
            return None;
        }
        state.published.insert(project.to_string(), records);
        Some(
            state
                .published
                .values()
                .flatten()
                .map(|(id, record)| (id.clone(), record.clone()))
                .collect(),
        )
    }

    fn facts(&self, project: &str) -> Option<ProjectFacts> {
        self.lock().projects.get(project).cloned()
    }

    fn note(&self, project: &str, group: &TaskId, line: String) {
        let mut state = self.lock();
        let facts = state.projects.entry(project.to_string()).or_default();
        facts.refused.insert(group.clone(), line);
    }

    /// Writes group `group`'s record locally in `tx`, for a pick.
    fn put_phase(&self, tx: &mut StateTx, group: &str, record: &GroupRecord) -> Result<()> {
        #[cfg(test)]
        if self.lock().fail_phase_writes {
            return Err(anyhow!("the tests fail the phase write"));
        }
        GroupStore::put_in(tx, group, record)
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
            .map(|waiting| wait_line(&waiting.group, waiting.job, &waiting.reason))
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
                    GroupJob::Update => record.update,
                    GroupJob::Design | GroupJob::Finish => None,
                },
                remote,
                ends: Vec::new(),
            };
            let written = put_entry(tx, &run, &entry).and_then(|()| {
                // Under a remote authority the phase is written before the start.
                if remote {
                    Ok(())
                } else {
                    self.put_phase(tx, &candidate.group.0, &next)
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
                work_ahead: None,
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
                // Read from the cache only: a pick never fetches.
                behind: facts
                    .repositories
                    .get(&decl.branch.repository)
                    .and_then(|path| self.lock().behind.fact(path, decl.branch.name.trim())),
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
        // Where the records live as the pick saw it; with no entry no phase is written.
        let remote = entry.as_ref().is_some_and(|entry| entry.remote);
        let short = short_run(run);
        // The count from before the update is stale once it ends: the next comes from a fetch.
        if matches!(kind, Some(GroupJob::Update))
            && matches!(
                change,
                JobChange::Lifecycle(Lifecycle::Ended(_) | Lifecycle::Cancelled)
            )
        {
            self.forget_behind(&group);
        }
        let (write, after, done) = match change {
            JobChange::Lifecycle(Lifecycle::Ended(EndState::Succeeded)) => {
                let created = match kind {
                    Some(GroupJob::Design) => run_created(run).unwrap_or(0),
                    _ => 0,
                };
                (Some(PhaseWrite::Done { created }), LaneAfterJob::Idle, true)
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
                        Some(PhaseWrite::Failed {
                            reason: reason.clone(),
                        }),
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
        let mut owed = false;
        if let (Some(write), Some(job)) = (write, kind.and_then(phase_job)) {
            match entry {
                // Owed to the remote: kept in the entry, past the lane's job, until it lands.
                Some(mut entry) if remote => {
                    entry.ends.push(write);
                    put_entry(tx, run, &entry)?;
                    owed = true;
                }
                _ => {
                    let record = GroupStore::read_in(tx, &group.0)?;
                    match written(&record, job, run, &write) {
                        Ok(next) => GroupStore::put_in(tx, &group.0, &next)?,
                        Err(refusal) => {
                            log::info!("group jobs: run {short} of group {group}: {refusal}");
                        }
                    }
                }
            }
        }
        if done && !owed {
            tx.kv(JOBS_NAMESPACE).delete(run)?;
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
        // Where the records live as the pick saw it, as the job's end is settled.
        let remote = entry.remote;
        let group = TaskId::new(entry.group);
        let decls = self.host.groups(project, cx);
        if let Err(refusal) = recheck(&decls, &group, kind) {
            self.note(
                project,
                &group,
                format!(
                    "group {group} {}: refused at its start: {refusal}",
                    kind.word()
                ),
            );
            return Some(Task::ready(Err(refusal)));
        }
        match (remote, self.host.backing(project, cx)) {
            (true, Some(GroupBacking::Remote { store, .. })) => {
                let jobs = self.clone();
                Some(cx.foreground_executor().spawn(async move {
                    let applied = store
                        .apply(&group.0, |record| started(record, kind, &run))
                        .await;
                    match applied {
                        Ok(Ok(next)) => {
                            // The job may have been cleared while the write was in flight: its
                            // entry is gone, or names an end, and its clear may have come first.
                            let live = writer.read(|read| read_entry(read, &run));
                            if !matches!(&live, Ok(Some(entry)) if entry.ends.is_empty()) {
                                jobs.clear_late_start(&store, &group, kind, &run).await;
                                return Err(format!(
                                    "the {} of group {group} was cleared before its start",
                                    kind.word()
                                ));
                            }
                            let mut state = jobs.lock();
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
            // Picked under a remote authority the project no longer has: nothing can write the
            // started phase where the end goes.
            (true, _) => Some(Task::ready(Err(format!(
                "the records of group {group} are no longer on the remote they were picked on"
            )))),
            (false, _) => {
                let record = match writer.read(|read| groups_record(read, &group.0)) {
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

    /// Clears the started phase of run `run` that landed on the remote after its job was
    /// cleared, so no `Running` phase outlives the job in this process. A write that fails is
    /// logged; the refresh clears the phase once no claim names it.
    async fn clear_late_start(
        &self,
        store: &GroupStore,
        group: &TaskId,
        kind: GroupJob,
        run: &str,
    ) {
        let Some(job) = phase_job(kind) else {
            return;
        };
        let cleared = store
            .apply(&group.0, |record| {
                written(record, job, run, &PhaseWrite::Cleared)
            })
            .await;
        match cleared {
            Ok(Ok(next)) => {
                log::info!(
                    "group jobs: the {} of group {group} by run {} landed after its job was \
                     cleared; it is not run",
                    kind.word(),
                    short_run(run)
                );
                let mut state = self.lock();
                for records in state
                    .projects
                    .values_mut()
                    .filter_map(|facts| facts.records.as_mut())
                    .filter(|records| records.contains_key(group))
                {
                    records.insert(group.clone(), next.clone());
                }
            }
            Ok(Err(_)) => {}
            Err(error) => log::error!(
                "group jobs: clearing the {} of group {group} by run {}: {error:#}",
                kind.word(),
                short_run(run)
            ),
        }
    }

    /// The refresh of `project`: its records (see the module documentation), and the behind
    /// counts of its group branches (see [`crate::group_facts`]) started on their own, so a fetch
    /// never holds the records back. It resolves `true` when the records changed or when behind
    /// counts landed since the last refresh resolved; the dispatcher passes again either way.
    fn refresh_project(&self, project: &str, cx: &App) -> Task<bool> {
        let records = self.refresh_records(project, cx);
        self.refresh_behind(project, cx);
        let jobs = self.clone();
        let project = project.to_string();
        cx.background_spawn(async move {
            let records = records.await;
            let behind = jobs.take_behind_changed(&project);
            records || behind
        })
    }

    /// Starts counting how far each group branch of `project` is behind, in each repository whose
    /// interval passed and that has no refresh in flight: one fetch per repository, then one count
    /// per group branch in it, each repository on its own detached task. A count that changed
    /// marks the project for its next refresh.
    fn refresh_behind(&self, project: &str, cx: &App) {
        let groups = self
            .facts(project)
            .map(|facts| facts.groups)
            .unwrap_or_default();
        let mut repositories: BTreeMap<Option<String>, BranchRepository> = BTreeMap::new();
        for decl in &groups {
            let name = decl.branch.repository.clone();
            if repositories.contains_key(&name) {
                continue;
            }
            if let Some(found) = self.host.branch_repository(project, name.as_deref(), cx) {
                repositories.insert(name, found);
            }
        }
        let interval = Duration::from_secs(self.host.refresh_interval_seconds(cx).max(1));
        let now = cx.background_executor().now();
        let mut due: BTreeMap<PathBuf, (BranchRepository, u64, BTreeSet<String>)> = BTreeMap::new();
        {
            let mut state = self.lock();
            if let Some(facts) = state.projects.get_mut(project) {
                facts.repositories = repositories
                    .iter()
                    .map(|(name, found)| (name.clone(), found.path.clone()))
                    .collect();
            }
            // The facts of a branch no group of any project declares any more are dropped.
            let mut declared: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
            for facts in state.projects.values() {
                for decl in &facts.groups {
                    if let Some(path) = facts.repositories.get(&decl.branch.repository) {
                        declared
                            .entry(path.clone())
                            .or_default()
                            .insert(decl.branch.name.trim().to_string());
                    }
                }
            }
            state.behind.retain(&declared);
            for decl in &groups {
                let Some(found) = repositories.get(&decl.branch.repository) else {
                    continue;
                };
                let branch = decl.branch.name.trim().to_string();
                if let Some((_, _, branches)) = due.get_mut(&found.path) {
                    branches.insert(branch);
                } else if let Some(ticket) = state.behind.take_due(&found.path, now, interval) {
                    due.insert(
                        found.path.clone(),
                        (found.clone(), ticket, BTreeSet::from([branch])),
                    );
                }
            }
        }
        for (path, (found, ticket, branches)) in due {
            let jobs = self.clone();
            let host = self.host.clone();
            let project = project.to_string();
            cx.spawn(async move |cx| {
                let executor = cx.background_executor().clone();
                let mut changed = false;
                let fetch = cx.update(|cx| host.fetch(&found, cx));
                match group_facts::bounded(fetch, &executor, "git fetch").await {
                    Err(error) => log::warn!(
                        "group jobs: fetching {} for the groups of {project}: {error:#}",
                        path.display()
                    ),
                    Ok(()) => {
                        for branch in branches {
                            let count = cx.update(|cx| host.behind(&found, &branch, cx));
                            match group_facts::bounded(count, &executor, "git rev-list").await {
                                Ok(count) => {
                                    let fact = BehindFact {
                                        count,
                                        at: bongos_work_model::now(),
                                    };
                                    changed |=
                                        jobs.lock().behind.record(&path, &branch, ticket, fact);
                                }
                                Err(error) => log::warn!(
                                    "group jobs: counting how far {branch} of {} is behind: \
                                     {error:#}",
                                    path.display()
                                ),
                            }
                        }
                    }
                }
                let mut state = jobs.lock();
                state.behind.finish(&path);
                if changed {
                    state.behind_changed.insert(project);
                }
            })
            .detach();
        }
    }

    /// The refresh of `project`'s group records; see the module documentation.
    fn refresh_records(&self, project: &str, cx: &App) -> Task<bool> {
        let groups = if self.host.branches_on(cx) {
            self.host.groups(project, cx)
        } else {
            Vec::new()
        };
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
        let jobs = self.clone();
        let host = self.host.clone();
        let project = project.to_string();
        if groups.is_empty() {
            // No group shows a record any more.
            return match self.publish(&project, BTreeMap::new()) {
                None => Task::ready(changed),
                Some(all) => cx.spawn(async move |cx| {
                    cx.update(|cx| host.publish_records(all, cx));
                    changed
                }),
            };
        }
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
        let lanes = self.host.lanes_writer(&project, cx);
        cx.spawn(async move |cx| {
            let mut changed = changed;
            let records = match (local, &backing, lanes) {
                (Some((records, cleared)), _, _) => {
                    changed |= cleared;
                    records
                }
                (None, Some(GroupBacking::Remote { store, state }), Some(lanes)) => {
                    match jobs
                        .refresh_remote(&project, &groups, store, state, &lanes)
                        .await
                    {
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
                (None, _, _) => return changed,
            };
            let shown = records
                .iter()
                .map(|(id, record)| (id.0.clone(), record.clone()))
                .collect();
            if let Some(all) = jobs.publish(&project, shown) {
                cx.update(|cx| host.publish_records(all, cx));
            }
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
                let written = write.await;
                jobs.note_done_write(&project, &decl.id, &written);
                if written.is_ok() {
                    changed = true;
                }
            }
            changed
        })
    }

    /// Logs the `status = done` write of group `group` of `project` that failed, once for each
    /// new error: a refresh that tries again and fails the same way logs nothing more.
    fn note_done_write(&self, project: &str, group: &TaskId, written: &Result<()>) {
        let key = (project.to_string(), group.clone());
        let mut state = self.lock();
        match written {
            Ok(()) => {
                state.done_failed.remove(&key);
            }
            Err(error) => {
                let text = format!("{error:#}");
                if state.done_failed.get(&key) != Some(&text) {
                    log::error!(
                        "group jobs: writing that group {group} of {project} is done: {text}"
                    );
                    state.done_failed.insert(key, text);
                }
            }
        }
    }

    /// Under a remote authority: the owed end writes, then each group's record read fresh with its
    /// task record, the fix that holds a failed phase recorded or released, and a `Running` phase
    /// no claim, job or run names cleared. Answers the records and whether a write landed.
    async fn refresh_remote(
        &self,
        project: &str,
        groups: &[GroupDecl],
        store: &GroupStore,
        state: &Arc<dyn SharedState>,
        lanes: &StateWriter,
    ) -> Result<(BTreeMap<TaskId, GroupRecord>, bool)> {
        let mut wrote = false;
        let owed: Vec<(String, JobEntry)> = lanes
            .read(entries)?
            .into_iter()
            .filter(|(_, entry)| !entry.ends.is_empty())
            .collect();
        for (run, entry) in owed {
            let group = TaskId::new(entry.group.clone());
            let Some(job) = entry.job().and_then(phase_job) else {
                continue;
            };
            let mut landed = 0;
            for write in &entry.ends {
                let applied = store
                    .apply(&group.0, |record| written(record, job, &run, write))
                    .await;
                match applied {
                    Err(error) => {
                        log::error!(
                            "group jobs: writing the end of run {} of group {group}: {error:#}",
                            short_run(&run)
                        );
                        break;
                    }
                    Ok(Ok(_)) => wrote = true,
                    Ok(Err(refusal)) => log::info!(
                        "group jobs: the end of run {} of group {group}: {refusal}",
                        short_run(&run)
                    ),
                }
                landed += 1;
            }
            if landed > 0 {
                lanes.transact(|tx| drop_landed(tx, &run, &entry.ends[..landed]))?;
            }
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
        // Read after the claims: a job picked since holds its claim already.
        let live = drop_stale_entries(lanes)?;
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
            for job in [PhaseJob::Design, PhaseJob::Finish] {
                let transition: Option<Box<dyn Fn(&GroupRecord) -> Transition>> = match record
                    .phase(job)
                {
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
                    // A job of this engine names its run from its pick until its end landed.
                    Phase::Running { run } if !claimed && !live.contains(&run.0) => {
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

    /// Under the local authority: each group's record, a `Running` phase that no lane job, group
    /// job and active run names cleared in one transaction. Answers the records and whether one
    /// was cleared.
    fn refresh_local(
        &self,
        groups: &[GroupDecl],
        writer: &StateWriter,
        active: impl Fn(&str) -> bool,
    ) -> Result<(BTreeMap<TaskId, GroupRecord>, bool)> {
        drop_stale_entries(writer)?;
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
        let read_all =
            |read: &StateRead| -> Result<(BTreeMap<TaskId, GroupRecord>, BTreeSet<String>)> {
                let mut live = lane_runs(read)?;
                live.extend(entries(read)?.into_iter().map(|(run, _)| run));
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

/// The runs of the lanes' jobs in `read`.
fn lane_runs(read: &StateRead) -> Result<BTreeSet<String>> {
    let state = crate::store::read_state(read)?;
    Ok(state
        .lanes
        .values()
        .filter_map(|lane| lane.job.as_ref().map(|job| job.run_id.clone()))
        .collect())
}

/// Drops from run `run`'s entry the end writes `landed` that reached the remote, and the entry
/// itself once it owes nothing and no lane's job names the run (a halted job stays its lane's).
fn drop_landed(tx: &mut StateTx, run: &str, landed: &[PhaseWrite]) -> Result<()> {
    let Some(mut entry) = read_entry(&tx.as_read(), run)? else {
        return Ok(());
    };
    if !entry.ends.starts_with(landed) {
        return Ok(());
    }
    entry.ends.drain(..landed.len());
    if entry.ends.is_empty() && !lane_runs(&tx.as_read())?.contains(run) {
        tx.kv(JOBS_NAMESPACE).delete(run)
    } else {
        put_entry(tx, run, &entry)
    }
}

/// Deletes, in one transaction, each group job entry that owes nothing and that no lane's job
/// names (a job whose settle failed); a pick writes an entry with its lane's job, and an end
/// deletes it with the job unless it owes the remote. Answers the runs the entries left name.
fn drop_stale_entries(writer: &StateWriter) -> Result<BTreeSet<String>> {
    let split = |read: &StateRead| -> Result<(BTreeSet<String>, Vec<String>)> {
        let lanes = lane_runs(read)?;
        let mut live = BTreeSet::new();
        let mut stale = Vec::new();
        for (run, entry) in entries(read)? {
            if entry.ends.is_empty() && !lanes.contains(&run) {
                stale.push(run);
            } else {
                live.insert(run);
            }
        }
        Ok((live, stale))
    };
    let (live, stale) = writer.read(split)?;
    if stale.is_empty() {
        return Ok(live);
    }
    writer.transact(|tx| {
        let (live, stale) = split(&tx.as_read())?;
        for run in &stale {
            log::info!(
                "group jobs: run {} is no lane's job and owes nothing; its entry is dropped",
                short_run(run)
            );
            tx.kv(JOBS_NAMESPACE).delete(run)?;
        }
        Ok(live)
    })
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

/// The request that starts the finish run of group `group` directly (see [`group_job_request`]),
/// read from `tree`; `None` when the group declares no finish workflow. An error says why the
/// finish cannot start: the group is gone, a child is open, or its repository is not checked out.
pub(crate) fn finish_request(
    tree: &WorkTree,
    group: &str,
    cx: &App,
) -> Result<Option<StartRequest>> {
    for project in &tree.projects {
        let key = project
            .task
            .id()
            .map(str::to_string)
            .unwrap_or_else(|| project.slug.clone());
        let decls = group_decls(tree, &key);
        let Some(decl) = decls.iter().find(|decl| decl.id.0 == group) else {
            continue;
        };
        recheck(&decls, &decl.id, GroupJob::Finish).map_err(|reason| anyhow!(reason))?;
        let Some(workflow) = decl.branch.finish_workflow.clone() else {
            return Ok(None);
        };
        let repository = AppGroupHost
            .branch_repository(&key, decl.branch.repository.as_deref(), cx)
            .ok_or_else(|| anyhow!("the code repository of {group} is not checked out"))?;
        return Ok(Some(group_job_request(
            &decl.id,
            &workflow,
            repository.path,
            decl.branch.name.trim(),
        )));
    }
    Err(anyhow!("{group} is gone"))
}

/// Whether `task: ship group` may start the finish of group `group` itself: no dispatcher runs
/// in this process (one would take the request) and the group's records are in its project's own
/// state, which no lane elsewhere reads. Otherwise the request is left for the lanes.
pub(crate) fn finish_is_direct(tree: &WorkTree, group: &str, cx: &App) -> bool {
    if crate::host::any_dispatcher_here(cx) {
        return false;
    }
    tree.projects.iter().any(|project| {
        let key = project
            .task
            .id()
            .map(str::to_string)
            .unwrap_or_else(|| project.slug.clone());
        group_decls(tree, &key)
            .iter()
            .any(|decl| decl.id.0 == group)
            && matches!(AppGroupHost.backing(&key, cx), Some(GroupBacking::Local(_)))
    })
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
            GroupWait::ChildOpen { child } => format!("waits: {child} is not done"),
            GroupWait::NotUpdated => {
                "waits: the group branch has not been updated since the last landing".to_string()
            }
            GroupWait::Landing => "waits: a leaf is landing".to_string(),
            GroupWait::DesignDone => "design already done".to_string(),
            GroupWait::FinishStarted => "finish already started".to_string(),
            GroupWait::NoWorkflow => "no workflow declared for this job".to_string(),
            GroupWait::NoDesignWorkflow => {
                "waits: no design workflow declared and the group has no children".to_string()
            }
        },
    }
}

/// The dry-run line of a group job's wait: "group g design: waits: c1 is not done".
pub fn wait_line(group: &TaskId, job: GroupJob, reason: &GroupWaitReason) -> String {
    format!("group {group} {}: {}", job.word(), reason_text(reason))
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
                    JobChange::Lifecycle(
                        Lifecycle::Ended(EndState::Failed) | Lifecycle::Halted,
                    ) => LaneAfterJob::Halt(format!(
                        "the group job of run {} failed",
                        short_run(&job.run_id)
                    )),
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

    /// The groups whose job ended and whose end is still owed to the remote.
    fn kept_claims(&self, read: &StateRead, _project: &str) -> Result<BTreeSet<TaskId>> {
        Ok(entries(read)?
            .into_iter()
            .filter(|(_, entry)| entry.remote && !entry.ends.is_empty())
            .map(|(_, entry)| TaskId::new(entry.group))
            .collect())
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

    fn branches_on(&self, cx: &App) -> bool {
        use settings::Settings as _;
        bongos_work_engine::group_settings::TaskGroupsSettings::try_get(cx)
            .is_some_and(|groups| groups.branches)
    }

    fn publish_records(&self, records: BTreeMap<String, GroupRecord>, cx: &mut App) {
        if let Some(sink) = cx.try_global::<GroupRecordsSink>().cloned() {
            (sink.0)(records, cx);
        }
    }

    fn user_defaults(&self, cx: &App) -> UserGroupDefaults {
        use settings::Settings as _;
        bongos_work_engine::group_settings::TaskGroupsSettings::try_get(cx)
            .map(UserGroupDefaults::from)
            .unwrap_or(FALLBACK_DEFAULTS)
    }

    fn backing(&self, project: &str, cx: &App) -> Option<GroupBacking> {
        let repo = Self::repo(project, cx)?;
        let Some(system) = repo.opened_authority() else {
            // A project under the local authority opens no authority system: its group records
            // are in its own state store.
            return repo
                .authority_record()
                .is_ok_and(|record| record.system == bongos_project_repo_model::authority::LOCAL)
                .then(|| repo.state().and_then(|state| state.writer()).cloned())
                .flatten()
                .map(GroupBacking::Local);
        };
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
        // Set when the tree the write ran on had the file done already, which is no error.
        let already = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = already.clone();
        let write = store.update(cx, |store, cx| {
            store.write(ctx, move |tree, ctx| close_group(tree, ctx, &id, &seen), cx)
        });
        cx.background_spawn(async move {
            done_written(
                write.await,
                already.load(std::sync::atomic::Ordering::SeqCst),
            )
        })
    }

    fn branch_repository(
        &self,
        project: &str,
        name: Option<&str>,
        cx: &App,
    ) -> Option<BranchRepository> {
        let inputs = crate::locations::LocationInputs::from_app(project, cx).ok()?;
        let place = match name {
            Some(name) => inputs
                .repositories
                .iter()
                .find(|place| place.name == name)?,
            None => match inputs.repositories.as_slice() {
                [only] => only,
                _ => return None,
            },
        };
        let declared = bongos_work_engine::repositories_engine::RepositorySource::checked_out(cx)
            .into_iter()
            .find(|repository| repository.name == place.name)
            .and_then(|repository| repository.default_branch);
        Some(BranchRepository {
            path: place.path.clone(),
            default_ref: crate::group_facts::default_ref(declared.as_deref()),
        })
    }

    fn refresh_interval_seconds(&self, cx: &App) -> u64 {
        use settings::Settings as _;
        bongos_work_engine::group_settings::TaskGroupsSettings::try_get(cx)
            .map(|settings| u64::from(settings.refresh_interval_seconds))
            .unwrap_or(crate::group_facts::DEFAULT_REFRESH_INTERVAL_SECONDS)
    }

    fn fetch(&self, repository: &BranchRepository, cx: &App) -> Task<Result<()>> {
        crate::group_facts::app_fetch(repository, cx)
    }

    fn behind(&self, repository: &BranchRepository, branch: &str, cx: &App) -> Task<Result<u32>> {
        crate::group_facts::app_behind(repository, branch, cx)
    }
}

/// The `status = done` write of group `id` on `tree`: the close command, with `done_already` set
/// when the file was done already (the command's refusal then is no error, see
/// [`done_written`]).
fn close_group(
    tree: &WorkTree,
    ctx: &bongos_work_model::commands::Context,
    id: &str,
    done_already: &std::sync::atomic::AtomicBool,
) -> bongos_work_model::commands::Outcome {
    let done = tree
        .task_by_id(id)
        .and_then(|task| task.file.as_ref())
        .is_some_and(|file| file.status == bongos_work_model::Status::Done);
    if done {
        done_already.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    bongos_work_model::commands::close(tree, ctx, id)
}

/// What a `status = done` write came to: a refusal of a file done already is no error.
fn done_written<T, E: std::fmt::Display>(
    written: std::result::Result<T, E>,
    done_already: bool,
) -> Result<()> {
    match written {
        Ok(_) => Ok(()),
        Err(_) if done_already => Ok(()),
        Err(error) => Err(anyhow!("{error}")),
    }
}

/// Where the app takes the group records the rows show ([`set_records_sink`]).
#[derive(Clone)]
struct GroupRecordsSink(Arc<dyn Fn(BTreeMap<String, GroupRecord>, &mut App) + Send + Sync>);

impl gpui::Global for GroupRecordsSink {}

/// Hands every change of the group records to `sink`, with the records of all projects by group
/// id (a project with no group, or with group branches off, has none). The app's sink keeps them
/// where the work panel reads them and redraws it.
pub fn set_records_sink(
    sink: impl Fn(BTreeMap<String, GroupRecord>, &mut App) + Send + Sync + 'static,
    cx: &mut App,
) {
    cx.set_global(GroupRecordsSink(Arc::new(sink)));
}

/// Registers the group run records' state exporter, and [`GroupJobs`] after every other pick
/// extension (a queue pull keeps first claim on a free lane; a group job takes a lane the others
/// passed on).
pub fn init(cx: &mut App) {
    GroupsExporter::register(&bongos_project_repo::project_hooks_or_install(cx));
    let jobs = GroupJobs::new(Arc::new(AppGroupHost));
    PickExtensions::register_last(Arc::new(jobs), cx);
}

#[cfg(test)]
#[path = "group_jobs_tests.rs"]
pub(crate) mod tests;
