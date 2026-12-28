//! The picker: which leaf a free lane works next, and the dry run over every lane.
//!
//! [`pick`] is pure and deterministic: it reads only the [`PickGraph`], the [`LanesState`], the
//! [`LaneTable`] and the [`PickOptions`] it is given and writes nothing. Its result depends on the
//! content of its inputs, never on their order. The rules, for lane L of kind K:
//!
//! 1. Stamp: with a recorded stamp ([`PickOptions::stamp`]) that differs from the graph's, every
//!    lane gets nothing and waits with [`WaitReason::StaleGraph`]. Without one the check is off.
//! 2. Own task first: a lane that owns a top-level task picks only under it.
//! 3. Free lane candidates: leaves whose owner is free for L.
//! 4. Eligibility of each candidate.
//! 5. Ahead kinds: a free lane of a kind with `ahead` prepares unowned tasks whose top-level
//!    task's edge targets are all finished, while the ahead cap has room ([`WaitReason::AheadCap`]).
//!    The assignment sets the owner `ahead`. Area rules do not apply to ahead kinds.
//! 6. Areas: see [`area_conflict`] and the "Area rule" section below.
//! 7. Rank: the best rank key wins.
//! 8. Staleness: a first job on a `prepared`, not yet refreshed owner whose rule has
//!    `staleness` carries [`Assignment::refresh_first`].
//!
//! With step pipelining on (the table's `[pipeline]` and [`PickOptions::pipelining`]), a lane
//! that gets nothing from rules 1 to 7 may work a leaf ahead of its parent: see
//! [`crate::work_ahead::judge`]. Normal work always wins over work ahead. With pipelining off
//! nothing of it is read.
//!
//! # Area rule
//!
//! The unit the area rule reasons about is the owner of a leaf (its top-level task, or the leaf
//! itself with `owner = "self"`), with the area tags of the unit and everything under it, as
//! [`parallel`] uses. A unit is in flight when it is owned `active` (on any lane), `stopped` or
//! `halted`, or when it is started past its first job (a leaf under it finished, or two leaves
//! started); a unit whose leaves are all finished, or whose owner is `done`, is not. `ahead` and
//! `prepared` owners alone are not in flight. A unit "on another lane" is one whose owner record
//! names a lane other than L, or no lane.
//!
//! For a lane of a kind with `areas` on and no `ahead`, a candidate unit C:
//! - when C is not in flight (L would start it): waits while a conflicting unit is in flight on
//!   another lane, or has a live job on another lane;
//! - when C is in flight (L owns it, or L would resume or adopt started work): waits while a
//!   conflicting unit in flight on another lane is earlier in order, or has a live job on
//!   another lane. Earlier order wins, so two conflicting in-flight units never wait on each
//!   other.
//!
//! A live job is a holding owner record whose lane record is `running`, or a leaf with an active
//! run; a lane job or run on a parked leaf ([`PickTask::parked`]) is not live. Halted and stopped
//! units stay in flight until adopted, resumed or finished.
//!
//! # Area-order exemption
//!
//! A conflicting unit U's in-flight hold (never its live job) is waived for candidate leaf `l` of
//! unit C when a task X under U, not finished, has an unreached `depends_on` edge to a task T
//! under C and `l` is one of [`PickGraph::prerequisites`] of T in C. U waits on C there, so
//! holding C would hold both forever. The waiver holds while the edge is unreached, whatever X's
//! state and whether U is active, halted or stopped; it is recomputed every pick and recorded on
//! [`Assignment::exemptions`]. Nothing else of C is let in, and nothing is waived against any other
//! unit.

use std::collections::{BTreeMap, BTreeSet};

use bongos_work_model::deps::DepGraph;
use serde::Serialize;

use crate::graph::{PickGraph, PickTask};
use crate::rank::{Chains, RankKey, RankLevel, critical_path, rank_key};
use crate::stamp::{self, StampDiff, StampFile};
use crate::state::{
    Author, LaneId, LaneState, LanesState, OwnerRecord, OwnerState, PinTarget, RunSubject, TaskId,
    WaitReason, short_run,
};
use crate::table::{DispatchRule, LaneKind, LaneTable, OwnerMode};
use crate::work_ahead::{WorkAheadLine, WorkAheadRecord, WorkAheadState};
use bongos_workflow_model::UnattendedChoice;

/// The use of one workflow definition's instances in the project.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstanceUse {
    /// The definition's `instances`; `None` is unlimited.
    pub limit: Option<u32>,
    /// Active runs of the definition.
    pub active_runs: Vec<String>,
    /// Lane jobs holding a reserved run id of the definition with no run started yet.
    pub reserved: u32,
}

impl InstanceUse {
    /// Whether one more instance of `workflow` fits, with `assigned` more taken earlier in the
    /// same transaction: the instance check of rule 4, shared by the picker and by
    /// `bongos_lanes::instance_room`.
    pub fn room(&self, workflow: &str, assigned: u32) -> Result<(), WaitReason> {
        let Some(limit) = self.limit else {
            return Ok(());
        };
        let active = self.active_runs.len() as u32 + self.reserved + assigned;
        if active >= limit {
            return Err(WaitReason::InstanceLimit {
                workflow: workflow.to_string(),
                active,
                limit,
                run: self.active_runs.first().cloned(),
            });
        }
        Ok(())
    }
}

/// A bound the dispatcher was started with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickBound {
    /// Take no new top-level task whose order is after this task's.
    Until(TaskId),
    /// Take only leaves under this group.
    Within(TaskId),
}

/// What the picker reads besides the graph, the run state and the table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PickOptions {
    /// Effective lane counts per kind (the profile's overrides); a kind not listed uses the
    /// table's `count`.
    pub counts: BTreeMap<String, u32>,
    /// Instance use per workflow definition name.
    pub instances: BTreeMap<String, InstanceUse>,
    /// Assignments made earlier in the same transaction, per workflow definition name.
    pub assigned: BTreeMap<String, u32>,
    pub bound: Option<PickBound>,
    /// How many waiting tasks the dry run lists; `None` lists all.
    pub waiting_limit: Option<usize>,
    /// The recorded graph stamp (`stamp.toml`); `None` turns the stamp check (rule 1) off.
    pub stamp: Option<StampFile>,
    /// Owner tasks a claim on the project's remote authority passed over (a lane holds them, or
    /// they cannot be claimed), each with what a lane waiting on it shows ([`WaitReason::Held`]
    /// with who holds it, or why it cannot be claimed): a free lane does not take them. Empty
    /// under a local authority.
    pub claimed_elsewhere: BTreeMap<TaskId, WaitReason>,
    /// The preferences for hosted lanes, judged from one fresh read; `None` changes nothing.
    pub hosted: Option<HostedPick>,
    /// Tasks a queued fix holds, each with what a lane shows. A leaf under a held task (or the
    /// task itself) is not started, whether or not a lane owns it; an already-started leaf is
    /// never paused.
    pub holds: BTreeMap<TaskId, WaitReason>,
    /// The machine's `lanes.pipelining` setting: with it and the table's `[pipeline].enabled`
    /// on, leaves may be worked ahead of their parent. Off, the work-ahead inputs are not read.
    pub pipelining: bool,
    /// Every live work-ahead record, keyed by the worked-ahead leaf, held or free: the caller
    /// leaves out only a free record whose leaf or parent is finished. Being here marks the leaf
    /// as worked ahead (a parent here gets no leaf worked ahead of it, and a leaf here with a
    /// branch is not taken as started by hand). Who holds it is the record's own: a lane here
    /// (`lane`), another engine (`engine`), or nobody (both `None`, its job ended). With
    /// pipelining on, a held leaf is started by no lane but the holding one, whether or not a
    /// lane owns its top-level task ([`WaitReason::WorkedAheadBy`],
    /// [`WorkAheadRecord::held_by_other_than`]); a free one by any lane. A record another engine
    /// holds refuses the leaf to every lane here with pipelining off too.
    pub work_ahead_held: BTreeMap<TaskId, WorkAheadRecord>,
}

/// The name of the input a review run reads the files forward merges changed from.
pub const WORK_AHEAD_CHANGED_INPUT: &str = "work_ahead.changed";

/// The name of the review todo of a task.
const WORK_AHEAD_REVIEW_TODO: &str = "review";

/// The engine id prefix of a hosted engine.
pub const HOSTED_ENGINE_PREFIX: &str = "hosted-";

/// What the pick prefers for hosted lanes. Both are preferences judged from one fresh read of the
/// remote claims, not guarantees.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostedPick {
    /// Whether two hosted lanes may work under one top-level task. When off, a task under a
    /// top-level task that another `hosted-` engine holds is passed over.
    pub two_lanes: bool,
    /// Whether a hosted kind may run ahead. When off, a hosted kind's `ahead` is treated as
    /// absent.
    pub stacking: bool,
    /// The holder's engine id of each remotely claimed task.
    pub holders: BTreeMap<TaskId, String>,
}

/// A change to an owner record that an assignment implies. The pick stays pure; the
/// dispatcher's transaction applies it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OwnerChange {
    /// The owner: a top-level task (or the leaf itself with `owner = "self"`).
    pub task: TaskId,
    /// The record's state before, `None` when there was no record.
    pub from: Option<OwnerState>,
    pub from_lane: Option<LaneId>,
    pub to: OwnerState,
    pub lane: Option<LaneId>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssignedWork {
    Leaf {
        task: TaskId,
        /// The first open todo, when the leaf has one.
        todo_index: Option<usize>,
    },
    /// Work a registered extension returns; the picker never produces it.
    Extension {
        kind: String,
        task: Option<TaskId>,
        payload: serde_json::Value,
        /// Where the job runs: a group job (a task-group job with the group as its task) runs on
        /// the group branch's tree, a job with no task on the tree given here; `None` runs where
        /// the lane's jobs run.
        #[serde(skip_serializing_if = "Option::is_none")]
        tree: Option<ExtensionTree>,
    },
}

/// The tree of an extension job with no task (a project subject), or of a group job (whose `base`
/// is the group branch): a fresh run worktree of the repository `repo` (by name; `None` is the
/// project's only repository) on a new run branch from `base` (by default the branch its primary
/// checkout has out), merged into `merge_into` at success (`None` merges nothing).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ExtensionTree {
    pub repo: Option<String>,
    pub base: Option<String>,
    pub merge_into: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Assignment {
    pub work: AssignedWork,
    pub workflow: String,
    pub inputs: Vec<(String, String)>,
    pub rank: RankKey,
    /// "started first; chain 11 jobs; order 4".
    pub reason: String,
    pub owner_change: Vec<OwnerChange>,
    /// Run the staleness script first, and the rule's refresh workflow when it says stale
    /// (rule 8).
    pub refresh_first: bool,
    /// The matched rule's staleness script and refresh workflow, set with `refresh_first`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh: Option<Refresh>,
    /// The run id the job's run gets. A pick extension that already wrote it into its own claim
    /// sets it; `None` has the dispatcher reserve a new one. The picker never sets it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// The unattended choice of the job's run, which a pick extension may state (a queue item's
    /// own). An override given to the start still wins; `None` has the dispatcher decide from
    /// the lane kind and the project. The picker never sets it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unattended: Option<UnattendedChoice>,
    /// The area holds the area-order exemption waived for this leaf (see the module
    /// documentation). Empty for every other assignment.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exemptions: Vec<AreaExemption>,
    /// The leaf is worked ahead of this parent, over this edge (an [`EdgeKind`] label):
    /// `(parent, edge)`. `None` for every other assignment.
    ///
    /// [`EdgeKind`]: crate::graph::EdgeKind
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_ahead: Option<(TaskId, String)>,
}

/// A conflicting unit's in-flight hold waived because a task under it waits for the candidate:
/// `dependent` (under `in_flight`) has an unreached `depends_on` edge to `target` (under the
/// candidate's unit), and the candidate leaf is one of `target`'s prerequisites.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AreaExemption {
    pub tag: String,
    pub in_flight: TaskId,
    pub dependent: TaskId,
    pub target: TaskId,
}

impl AreaExemption {
    /// "allowed in area `editor`: Modal minibuffer's step 5 waits for it", naming tasks by their
    /// goal; a dependent that is the in-flight unit itself is named alone.
    pub fn text(&self, graph: &PickGraph) -> String {
        let name = |id: &TaskId| {
            graph
                .task(id)
                .map(|task| task.name.as_str())
                .filter(|name| !name.is_empty())
                .unwrap_or(id.0.as_str())
                .to_string()
        };
        let who = if self.dependent == self.in_flight {
            name(&self.dependent)
        } else {
            format!("{}'s {}", name(&self.in_flight), name(&self.dependent))
        };
        format!("allowed in area `{}`: {who} waits for it", self.tag)
    }
}

/// What a stale prepared task runs first (rule 8): the rule's staleness script decides, and on
/// `stale` the rule's refresh workflow runs on the leaf instead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Refresh {
    /// The staleness script, a project path.
    pub staleness: String,
    /// The refresh workflow.
    pub workflow: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Waiting {
    pub task: TaskId,
    pub reason: WaitReason,
}

/// The lane's own task is halted, so the lane holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LaneHold {
    pub task: TaskId,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PickOutcome {
    Assign(Assignment),
    /// Nothing to do, with the reason of every candidate, best ranked first. `owner_change`
    /// carries the lane's own task becoming done when all its leaves finished.
    Nothing {
        reasons: Vec<Waiting>,
        owner_change: Vec<OwnerChange>,
    },
    Hold(LaneHold),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DryRun {
    pub per_lane: Vec<(LaneId, PickOutcome)>,
    /// Waiting leaves, best ranked first, up to [`PickOptions::waiting_limit`].
    pub waiting: Vec<Waiting>,
    /// Leaves eligible for at least one lane.
    pub ready: usize,
    pub critical_path: u32,
    pub parallel: u32,
    /// With pipelining on, one line per leaf that waits on its parent: worked ahead by a lane,
    /// or why not. Empty with pipelining off.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub work_ahead: Vec<WorkAheadLine>,
}

/// What an eligible leaf would run.
#[derive(Debug, Clone)]
pub(crate) struct Choice {
    pub(crate) workflow: String,
    pub(crate) inputs: Vec<(String, String)>,
    pub(crate) owner_change: Option<OwnerChange>,
    pub(crate) refresh: Option<Refresh>,
    pub(crate) exemptions: Vec<AreaExemption>,
    /// The leaf is worked ahead of this parent over this edge.
    pub(crate) work_ahead: Option<(TaskId, String)>,
}

/// The workflow a dispatch rule (or the open todo) gives a leaf.
pub(crate) struct Matched {
    pub(crate) workflow: String,
    pub(crate) inputs: Vec<(String, String)>,
    /// The matched rule's `staleness` and `refresh`, when it sets them.
    staleness: Option<Refresh>,
}

/// Where a unit is in flight, for the area rule.
#[derive(Debug, Clone)]
struct Flight {
    lane: Option<LaneId>,
    /// "in flight on build-2", "halted on build-2", "stopped", "in flight".
    where_: String,
}

/// An owner unit as the area rule sees it.
#[derive(Debug, Clone)]
struct Unit {
    order: u32,
    areas: BTreeSet<String>,
    flight: Option<Flight>,
    /// A live job: the lane it runs on (`None` for a run on no lane) and where, for messages.
    live: Option<(Option<LaneId>, String)>,
}

/// What every candidate of one lane's evaluation shares.
pub(crate) struct LaneContext<'a> {
    pub(crate) kind: Option<&'a LaneKind>,
    /// The kind runs ahead with this cap.
    ahead_cap: Option<u32>,
    /// The area rule applies.
    pub(crate) areas: bool,
    /// Every unit by id, empty when the area rule does not apply.
    units: BTreeMap<TaskId, Unit>,
    /// Owners prepared and not started plus owners being prepared.
    ahead_count: u32,
}

pub(crate) struct Ranked<T> {
    pub(crate) rank: RankKey,
    pub(crate) task: TaskId,
    pub(crate) value: T,
}

struct Evaluation {
    eligible: Vec<Ranked<Choice>>,
    waiting: Vec<Ranked<WaitReason>>,
    /// The lane's own task, done now that its leaves all finished.
    released: Vec<OwnerChange>,
}

pub(crate) struct Picker<'a> {
    pub(crate) graph: &'a PickGraph,
    pub(crate) table: &'a LaneTable,
    pub(crate) opts: &'a PickOptions,
    chains: Chains,
    /// How the graph differs from the recorded stamp, when it does (rule 1).
    pub(crate) stale: Option<StampDiff>,
    /// Step pipelining is on: the table's `[pipeline].enabled` and the machine switch.
    pub(crate) pipelining: bool,
    /// The dependency graph, built only when some `depends_on` edge is unreached (the area-order
    /// exemption).
    deps: Option<DepGraph>,
}

/// Picks the work of `lane` (rules 1 to 8).
pub fn pick(
    graph: &PickGraph,
    state: &LanesState,
    table: &LaneTable,
    lane: &LaneId,
    opts: &PickOptions,
) -> PickOutcome {
    pick_planned(graph, state, table, lane, opts, None)
}

/// [`pick`] for a hosted job planned for the unit `planned` (a task id, of a leaf or its owner):
/// when `lane` could take that unit now, it is the pick, ahead of a higher ranked one. A unit that
/// is not takeable (done, held, taken by another lane) leaves the pick as [`pick`] makes it.
pub fn pick_planned(
    graph: &PickGraph,
    state: &LanesState,
    table: &LaneTable,
    lane: &LaneId,
    opts: &PickOptions,
    planned: Option<&str>,
) -> PickOutcome {
    let picker = Picker::new(graph, table, opts);
    picker.pick(state, lane, planned)
}

/// The owner tasks `lane` could take now, best ranked first, each once: the tasks the eligible
/// leaves of [`pick`] give the lane (rules 1 to 7). A lane under a remote authority asks to claim
/// them in this order, so a task another engine holds gives way to the next one.
///
/// `planned` is the unit a hosted job was planned for (a task id): the candidate it names, or the
/// one whose owner it is a leaf of, goes first ([`prefer_first`]); a unit that is not a candidate
/// leaves the order as it is.
pub fn claim_candidates(
    graph: &PickGraph,
    state: &LanesState,
    table: &LaneTable,
    lane: &LaneId,
    opts: &PickOptions,
    planned: Option<&str>,
) -> Vec<TaskId> {
    let Ok(evaluation) = Picker::new(graph, table, opts).evaluate(state, lane) else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    let mut preferred = None;
    let ordered: Vec<TaskId> = evaluation
        .eligible
        .into_iter()
        .filter(|ranked| takes_owner(ranked, lane))
        .filter_map(|ranked| {
            if preferred.is_none() && names_unit(&ranked, planned) {
                preferred = ranked.value.owner_change.as_ref().map(|c| c.task.clone());
            }
            let change = ranked.value.owner_change?;
            seen.insert(change.task.clone()).then_some(change.task)
        })
        .collect();
    prefer_first(ordered, preferred.as_ref())
}

/// Whether `ranked` has `lane` take (or resume) an owner task.
fn takes_owner(ranked: &Ranked<Choice>, lane: &LaneId) -> bool {
    ranked
        .value
        .owner_change
        .as_ref()
        .is_some_and(|change| change.lane.as_ref() == Some(lane) && change.to != OwnerState::Done)
}

/// Whether the unit a hosted job was planned for (`planned`) is `ranked`'s leaf or its owner.
fn names_unit(ranked: &Ranked<Choice>, planned: Option<&str>) -> bool {
    planned.is_some_and(|id| {
        ranked.task.0 == id
            || ranked
                .value
                .owner_change
                .as_ref()
                .is_some_and(|change| change.task.0 == id)
    })
}

/// `candidates` with `id` first when it is one of them, the others in their order; the same order
/// when `id` is absent or not among them.
pub fn prefer_first<T: PartialEq>(mut candidates: Vec<T>, id: Option<&T>) -> Vec<T> {
    if let Some(at) = id.and_then(|id| candidates.iter().position(|candidate| candidate == id)) {
        let picked = candidates.remove(at);
        candidates.insert(0, picked);
    }
    candidates
}

/// The dry run: [`pick`] for every lane in index order against a scratch copy of the state, so
/// a later lane sees an earlier lane's hypothetical claim. A paused, stopped or halted lane's
/// outcome is listed but its claim is not applied. Writes nothing.
pub fn explain(
    graph: &PickGraph,
    state: &LanesState,
    table: &LaneTable,
    opts: &PickOptions,
) -> DryRun {
    let lanes = table_lanes(table, opts);
    let picker = Picker::new(graph, table, opts);

    let mut ready = BTreeSet::new();
    for lane in &lanes {
        if let Ok(evaluation) = picker.evaluate(state, lane) {
            ready.extend(evaluation.eligible.into_iter().map(|ranked| ranked.task));
        }
    }

    let mut scratch = state.clone();
    let mut scratch_opts = opts.clone();
    let mut per_lane = Vec::new();
    let mut assigned = BTreeSet::new();
    let mut taken = Vec::new();
    for lane in &lanes {
        let outcome = Picker::new(graph, table, &scratch_opts).pick(&scratch, lane, None);
        // A paused, stopped or halted lane takes nothing in the real pass, so its hypothetical
        // claim is shown but not applied for the lanes after it.
        if !lane_live(&scratch, lane) {
            per_lane.push((lane.clone(), outcome));
            continue;
        }
        match &outcome {
            PickOutcome::Assign(assignment) => {
                apply_changes(&mut scratch, &assignment.owner_change, lane);
                *scratch_opts
                    .assigned
                    .entry(assignment.workflow.clone())
                    .or_insert(0) += 1;
                if let AssignedWork::Leaf { task, .. } = &assignment.work {
                    assigned.insert(task.clone());
                    // The lanes after this one see the hypothetical work-ahead record.
                    if let Some((parent, edge)) = &assignment.work_ahead {
                        scratch_opts.work_ahead_held.insert(
                            task.clone(),
                            WorkAheadRecord {
                                child: task.clone(),
                                parent: parent.clone(),
                                edge: edge.clone(),
                                state: WorkAheadState::Active,
                                lane: Some(lane.clone()),
                                run_id: None,
                                pending_merge: None,
                                merged_tip: None,
                                changed: Vec::new(),
                                engine: None,
                                accepted: None,
                            },
                        );
                        taken.push(WorkAheadLine::taken(task.clone()));
                    }
                }
            }
            PickOutcome::Nothing { owner_change, .. } => {
                apply_changes(&mut scratch, owner_change, lane);
            }
            PickOutcome::Hold(_) => {}
        }
        per_lane.push((lane.clone(), outcome));
    }

    let after = Picker::new(graph, table, &scratch_opts);
    let mut still_ready = BTreeSet::new();
    let mut waiting: BTreeMap<TaskId, Ranked<WaitReason>> = BTreeMap::new();
    for lane in &lanes {
        let Ok(evaluation) = after.evaluate(&scratch, lane) else {
            continue;
        };
        still_ready.extend(evaluation.eligible.into_iter().map(|ranked| ranked.task));
        for ranked in evaluation.waiting {
            waiting.entry(ranked.task.clone()).or_insert(ranked);
        }
    }
    let mut waiting: Vec<Ranked<WaitReason>> = waiting
        .into_values()
        .filter(|ranked| !assigned.contains(&ranked.task) && !still_ready.contains(&ranked.task))
        .collect();
    waiting.sort_by(|a, b| a.rank.cmp(&b.rank));
    if let Some(limit) = opts.waiting_limit {
        waiting.truncate(limit);
    }

    let work_ahead = if after.pipelining {
        taken.extend(after.work_ahead_lines(&scratch, &lanes, &assigned));
        taken
    } else {
        Vec::new()
    };

    let live = lanes.iter().filter(|lane| lane_live(state, lane)).count() as u32;
    let started = |task: &TaskId| top_started(graph, state, task);
    DryRun {
        per_lane,
        waiting: waiting
            .into_iter()
            .map(|ranked| Waiting {
                task: ranked.task,
                reason: ranked.value,
            })
            .collect(),
        ready: ready.len(),
        critical_path: critical_path(graph),
        parallel: parallel_with(graph, table, Some(live), &started),
        work_ahead,
    }
}

/// How many tasks could be worked at once: a greedy count over the ready set in rank order of
/// owner tasks pairwise free of area conflicts, capped by `cap`. Reads no run state: "started"
/// means a task with a started leaf, and nothing is in flight.
pub fn parallel(graph: &PickGraph, table: &LaneTable, cap: Option<u32>) -> u32 {
    let started = |task: &TaskId| graph.has_started_leaf(task);
    parallel_with(graph, table, cap, &started)
}

fn parallel_with(
    graph: &PickGraph,
    table: &LaneTable,
    cap: Option<u32>,
    started: &dyn Fn(&TaskId) -> bool,
) -> u32 {
    let chains = Chains::compute(graph);
    let owners: BTreeSet<TaskId> = graph
        .leaves()
        .filter(|leaf| plainly_ready(graph, leaf))
        .map(|leaf| owner_key(graph, table, &leaf.id))
        .collect();
    let mut owners: Vec<RankLevel> = owners
        .into_iter()
        .map(|task| RankLevel {
            started: started(&task),
            chain: chains.chain(&task),
            order: graph.order(&task),
            task,
        })
        .collect();
    owners.sort();
    let cap = cap.unwrap_or(u32::MAX);
    let mut taken: Vec<(TaskId, BTreeSet<String>)> = Vec::new();
    for owner in owners {
        if taken.len() as u32 >= cap {
            break;
        }
        let areas = graph.subtree_areas(&owner.task);
        let free = taken.iter().all(|(other, other_areas)| {
            area_conflict(table, &owner.task, &areas, other, other_areas).is_none()
        });
        if free {
            taken.push((owner.task, areas));
        }
    }
    taken.len() as u32
}

/// A leaf that is not finished, has every edge on its path reached, no active run and no hold.
fn plainly_ready(graph: &PickGraph, leaf: &PickTask) -> bool {
    !leaf.is_finished()
        && leaf.active_run.is_none()
        && graph.path(&leaf.id).iter().all(|step| {
            graph.task(step).is_some_and(|task| {
                task.held.is_none()
                    && task.edges.iter().all(|e| e.reached)
                    && task.depends_on.iter().all(|e| e.reached)
            })
        })
}

/// The first tag (in sorted order) two tasks share that no exemption allows, unless the two tasks
/// are an exempted pair.
///
/// Exemptions: an `[[exempt]] tasks` entry exempts every pair of distinct tasks it lists. An
/// `[[exempt]] tags` entry exempts every pair of the tags it lists, a tag with itself included,
/// so "a task tagged x and a task tagged y may run together" for any x and y in the entry.
/// Because two tasks conflict only through a tag they both carry, that means a tag listed in any
/// tags entry never conflicts: `tags = ["editor", "billing"]` lets two `editor` tasks run
/// together, as well as two `billing` tasks. A one-tag entry exempts just that tag.
pub fn area_conflict(
    table: &LaneTable,
    a: &TaskId,
    a_areas: &BTreeSet<String>,
    b: &TaskId,
    b_areas: &BTreeSet<String>,
) -> Option<String> {
    let pair_exempt = a != b
        && table.exemptions.iter().any(|exemption| {
            let listed = |id: &TaskId| exemption.tasks.iter().any(|task| task.value == id.0);
            listed(a) && listed(b)
        });
    if pair_exempt {
        return None;
    }
    a_areas
        .intersection(b_areas)
        .find(|tag| {
            !table
                .exemptions
                .iter()
                .any(|exemption| exemption.tags.iter().any(|t| &t.value == *tag))
        })
        .cloned()
}

/// Every lane the table declares with the effective counts, sorted by kind and index.
pub fn table_lanes(table: &LaneTable, opts: &PickOptions) -> Vec<LaneId> {
    let lanes: BTreeSet<LaneId> = table
        .kinds
        .iter()
        .flat_map(|kind| {
            let count = effective_count(table, opts, &kind.name).unwrap_or(0);
            (1..=count).map(|index| LaneId::new(kind.name.clone(), index))
        })
        .collect();
    lanes.into_iter().collect()
}

fn effective_count(table: &LaneTable, opts: &PickOptions, kind: &str) -> Option<u32> {
    count_of(table, &opts.counts, kind)
}

fn count_of(table: &LaneTable, counts: &BTreeMap<String, u32>, kind: &str) -> Option<u32> {
    if !table.kinds.iter().any(|declared| declared.name == kind) {
        return None;
    }
    counts.get(kind).copied().or_else(|| {
        table
            .kinds
            .iter()
            .filter(|declared| declared.name == kind)
            .map(|declared| declared.count)
            .max()
    })
}

/// Whether the lane still exists: its kind is declared and its index is within the count.
fn lane_exists(table: &LaneTable, opts: &PickOptions, lane: &LaneId) -> bool {
    lane_in_table(table, &opts.counts, lane)
}

/// Whether `lane` exists by `table` and the effective `counts` (a kind not listed uses the
/// table's count), as the picker decides it: a stopped or ahead owner naming a lane that does
/// not exist may be taken by any lane.
pub fn lane_in_table(table: &LaneTable, counts: &BTreeMap<String, u32>, lane: &LaneId) -> bool {
    count_of(table, counts, &lane.kind).is_some_and(|count| lane.index <= count)
}

/// Whether the lane can take work: it has no record yet, or its record is not paused, stopped or
/// halted.
fn lane_live(state: &LanesState, lane: &LaneId) -> bool {
    state.lanes.get(lane).is_none_or(|record| {
        !matches!(
            record.state,
            LaneState::Paused | LaneState::Stopped | LaneState::Halted
        )
    })
}

/// The owner of a leaf: its top-level task, or itself with `owner = "self"`.
fn owner_key(graph: &PickGraph, table: &LaneTable, leaf: &TaskId) -> TaskId {
    match table.owner {
        OwnerMode::Top => graph.top_level_of(leaf),
        OwnerMode::SelfOwned => leaf.clone(),
    }
}

fn holds(state: OwnerState) -> bool {
    matches!(
        state,
        OwnerState::Active | OwnerState::Stopped | OwnerState::Halted
    )
}

/// A top-level task is started when an owner record on it (or on a leaf under it) is active,
/// stopped or halted, or when a leaf under it started or finished.
fn top_started(graph: &PickGraph, state: &LanesState, task: &TaskId) -> bool {
    let owned = |id: &TaskId| state.owners.get(id).is_some_and(|owner| holds(owner.state));
    owned(task)
        || graph.has_started_leaf(task)
        || graph.leaves_under(task).iter().any(|leaf| owned(&leaf.id))
}

fn apply_changes(state: &mut LanesState, changes: &[OwnerChange], by: &LaneId) {
    for change in changes {
        let record = state
            .owners
            .entry(change.task.clone())
            .or_insert_with(|| OwnerRecord {
                lane: None,
                state: change.to,
                since: String::new(),
                by: Author::Lane(by.clone()),
                reason: None,
                prepared_commit: None,
                refreshed: false,
            });
        record.state = change.to;
        record.lane = change.lane.clone();
        record.by = Author::Lane(by.clone());
    }
}

/// [`PickOutcome::Nothing`] with every waiting candidate's reason, best ranked first.
fn nothing(waiting: Vec<Ranked<WaitReason>>, released: Vec<OwnerChange>) -> PickOutcome {
    PickOutcome::Nothing {
        reasons: waiting
            .into_iter()
            .map(|ranked| Waiting {
                task: ranked.task,
                reason: ranked.value,
            })
            .collect(),
        owner_change: released,
    }
}

impl<'a> Picker<'a> {
    pub(crate) fn new(graph: &'a PickGraph, table: &'a LaneTable, opts: &'a PickOptions) -> Self {
        let stale = opts.stamp.as_ref().and_then(|recorded| {
            let current = stamp::compute(graph, table);
            (!current.matches(recorded)).then(|| stamp::diff(recorded, &current))
        });
        Self {
            graph,
            table,
            opts,
            chains: Chains::compute(graph),
            stale,
            pipelining: table.pipeline.enabled && opts.pipelining,
            deps: graph.has_unreached_depends_on().then(|| graph.dep_graph()),
        }
    }

    fn pick(&self, state: &LanesState, lane: &LaneId, planned: Option<&str>) -> PickOutcome {
        let evaluation = match self.evaluate(state, lane) {
            Ok(evaluation) => evaluation,
            Err(hold) => return PickOutcome::Hold(hold),
        };
        let Evaluation {
            mut eligible,
            waiting,
            released,
        } = evaluation;
        // The unit a hosted job was planned for goes first when this lane could take it.
        if let Some(at) = eligible
            .iter()
            .position(|ranked| takes_owner(ranked, lane) && names_unit(ranked, planned))
        {
            let ranked = eligible.remove(at);
            eligible.insert(0, ranked);
        }
        match eligible.into_iter().next() {
            Some(best) => {
                let leaf = self.graph.task(&best.task);
                let mut owner_change = released;
                owner_change.extend(best.value.owner_change);
                let mut inputs = best.value.inputs;
                inputs.extend(self.work_ahead_changed_input(&best.task, leaf));
                PickOutcome::Assign(Assignment {
                    work: AssignedWork::Leaf {
                        todo_index: leaf.and_then(|leaf| leaf.open_todo.as_ref().map(|t| t.index)),
                        task: best.task,
                    },
                    workflow: best.value.workflow,
                    inputs,
                    reason: best.rank.reason(),
                    rank: best.rank,
                    owner_change,
                    refresh_first: best.value.refresh.is_some(),
                    refresh: best.value.refresh,
                    run_id: None,
                    unattended: None,
                    exemptions: best.value.exemptions,
                    work_ahead: best.value.work_ahead,
                })
            }
            // Normal work first: only a lane with nothing else to do works ahead.
            None if self.pipelining => {
                let mut view = None;
                if !released.is_empty() {
                    let mut next = state.clone();
                    apply_changes(&mut next, &released, lane);
                    view = Some(next);
                }
                self.pick_ahead(view.as_ref().unwrap_or(state), lane, waiting, released)
            }
            None => nothing(waiting, released),
        }
    }

    /// The work-ahead pick of a lane that got nothing else; nothing when no leaf may be worked
    /// ahead.
    fn pick_ahead(
        &self,
        state: &LanesState,
        lane: &LaneId,
        waiting: Vec<Ranked<WaitReason>>,
        released: Vec<OwnerChange>,
    ) -> PickOutcome {
        match self.judge(state, lane).assignment {
            Some(mut assignment) => {
                let mut owner_change = released;
                owner_change.append(&mut assignment.owner_change);
                assignment.owner_change = owner_change;
                PickOutcome::Assign(assignment)
            }
            None => nothing(waiting, released),
        }
    }

    /// Every candidate of `lane`, eligible or waiting, each list best ranked first.
    fn evaluate(&self, state: &LanesState, lane: &LaneId) -> Result<Evaluation, LaneHold> {
        // Rule 1: a stale graph stops every pick; running jobs are not this function's business.
        if let Some(diff) = &self.stale {
            let task = diff
                .first_task()
                .or_else(|| self.graph.top().first())
                .cloned()
                .unwrap_or_else(|| TaskId::new(""));
            return Ok(Evaluation {
                eligible: Vec::new(),
                waiting: vec![Ranked {
                    rank: RankKey { levels: Vec::new() },
                    task,
                    value: WaitReason::StaleGraph { diff: diff.clone() },
                }],
                released: Vec::new(),
            });
        }
        let mut released = Vec::new();
        let mut view: Option<LanesState> = None;
        // Rule 2: own task first.
        if let Some(task) = state.task_of(lane) {
            let owner = &state.owners[task];
            if owner.state == OwnerState::Halted {
                return Err(LaneHold {
                    task: task.clone(),
                    reason: owner.reason.clone().unwrap_or_else(|| "halted".to_string()),
                });
            }
            // A task missing from the graph is not finished: hold the lane's claim and wait.
            if self.graph.task(task).is_none() {
                return Ok(Evaluation {
                    eligible: Vec::new(),
                    waiting: vec![Ranked {
                        rank: RankKey { levels: Vec::new() },
                        task: task.clone(),
                        value: WaitReason::Other("task is missing from the graph".to_string()),
                    }],
                    released: Vec::new(),
                });
            }
            let leaves = self.graph.leaves_under(task);
            // No leaves at all would be vacuously finished: wait instead of freeing the lane.
            if leaves.is_empty() {
                return Ok(Evaluation {
                    eligible: Vec::new(),
                    waiting: vec![Ranked {
                        rank: RankKey { levels: Vec::new() },
                        task: task.clone(),
                        value: WaitReason::Other("task has no leaves in the graph".to_string()),
                    }],
                    released: Vec::new(),
                });
            }
            if leaves.iter().all(|leaf| leaf.is_finished()) {
                let change = OwnerChange {
                    task: task.clone(),
                    from: Some(owner.state),
                    from_lane: owner.lane.clone(),
                    to: OwnerState::Done,
                    lane: owner.lane.clone(),
                };
                let mut next = state.clone();
                apply_changes(&mut next, std::slice::from_ref(&change), lane);
                released.push(change);
                view = Some(next);
            } else {
                let resume = (owner.state == OwnerState::Stopped).then(|| OwnerChange {
                    task: task.clone(),
                    from: Some(OwnerState::Stopped),
                    from_lane: owner.lane.clone(),
                    to: OwnerState::Active,
                    lane: Some(lane.clone()),
                });
                let mut evaluation = self.rank_candidates(state, lane, &leaves, true);
                for ranked in &mut evaluation.eligible {
                    ranked.value.owner_change = resume.clone();
                }
                return Ok(evaluation);
            }
        }
        // Rule 3: a free lane considers every leaf.
        let state = view.as_ref().unwrap_or(state);
        // Rule 5: a lane resumes its own unfinished preparation before anything else.
        let preparing = state.owners.iter().find(|(_, owner)| {
            owner.state == OwnerState::Ahead && owner.lane.as_ref() == Some(lane)
        });
        if let Some((task, _)) = preparing {
            let leaves = self.graph.leaves_under(task);
            if leaves.iter().any(|leaf| !leaf.is_finished()) {
                let mut evaluation = self.rank_candidates(state, lane, &leaves, false);
                evaluation.released = released;
                return Ok(evaluation);
            }
        }
        let leaves: Vec<&PickTask> = self.graph.leaves().collect();
        let mut evaluation = self.rank_candidates(state, lane, &leaves, false);
        evaluation.released = released;
        Ok(evaluation)
    }

    fn rank_candidates(
        &self,
        state: &LanesState,
        lane: &LaneId,
        leaves: &[&PickTask],
        owned: bool,
    ) -> Evaluation {
        let ctx = self.lane_context(state, lane);
        let mut eligible = Vec::new();
        let mut waiting = Vec::new();
        for leaf in leaves {
            if leaf.is_finished() {
                continue;
            }
            let rank = self.rank(state, leaf);
            match self.check(&ctx, state, lane, leaf, owned) {
                Ok(choice) => eligible.push(Ranked {
                    rank,
                    task: leaf.id.clone(),
                    value: choice,
                }),
                Err(reason) => waiting.push(Ranked {
                    rank,
                    task: leaf.id.clone(),
                    value: reason,
                }),
            }
        }
        // Rule 7: rank.
        eligible.sort_by(|a, b| a.rank.cmp(&b.rank));
        waiting.sort_by(|a, b| a.rank.cmp(&b.rank));
        Evaluation {
            eligible,
            waiting,
            released: Vec::new(),
        }
    }

    /// The rank key of `leaf` (rule 7).
    pub(crate) fn rank(&self, state: &LanesState, leaf: &PickTask) -> RankKey {
        let started = |task: &TaskId, depth: usize| {
            if depth == 0 {
                top_started(self.graph, state, task)
            } else {
                self.graph.has_started_leaf(task)
            }
        };
        rank_key(self.graph, &self.chains, &leaf.id, &started)
    }

    /// What every candidate of `lane` shares: its kind, whether it runs ahead, the units the area
    /// rule reads and the ahead count.
    pub(crate) fn lane_context(&self, state: &LanesState, lane: &LaneId) -> LaneContext<'a> {
        let kind = self.table.kinds.iter().find(|kind| kind.name == lane.kind);
        let no_stacking = self
            .opts
            .hosted
            .as_ref()
            .is_some_and(|hosted| !hosted.stacking)
            && kind.is_some_and(LaneKind::is_hosted);
        let ahead_cap = kind
            .and_then(|kind| kind.ahead.as_ref())
            .filter(|_| !no_stacking)
            .map(|ahead| ahead.cap);
        let areas = kind.is_some_and(|kind| kind.areas) && ahead_cap.is_none();
        let units = if areas {
            self.units(state)
        } else {
            BTreeMap::new()
        };
        let ahead_count = if ahead_cap.is_some() {
            self.ahead_count(state)
        } else {
            0
        };
        LaneContext {
            kind,
            ahead_cap,
            areas,
            units,
            ahead_count,
        }
    }

    /// Owners prepared with no leaf started (and still in the graph), plus owners being prepared.
    fn ahead_count(&self, state: &LanesState) -> u32 {
        state
            .owners
            .iter()
            .filter(|(task, owner)| match owner.state {
                OwnerState::Ahead => true,
                OwnerState::Prepared => {
                    self.graph.task(task).is_some() && !self.graph.has_started_leaf(task)
                }
                _ => false,
            })
            .count() as u32
    }

    /// Every owner unit of a walked leaf, with its areas, whether it is in flight and its live
    /// job.
    fn units(&self, state: &LanesState) -> BTreeMap<TaskId, Unit> {
        let keys: BTreeSet<TaskId> = self
            .graph
            .leaves()
            .map(|leaf| owner_key(self.graph, self.table, &leaf.id))
            .collect();
        keys.into_iter()
            .map(|key| {
                let unit = Unit {
                    order: self.graph.order(&key),
                    areas: self.graph.subtree_areas(&key),
                    flight: self.flight(state, &key),
                    live: self.live(state, &key),
                };
                (key, unit)
            })
            .collect()
    }

    fn flight(&self, state: &LanesState, unit: &TaskId) -> Option<Flight> {
        let leaves = self.graph.leaves_under(unit);
        if !leaves.is_empty() && leaves.iter().all(|leaf| leaf.is_finished()) {
            return None;
        }
        let at = |what: &str, lane: &Option<LaneId>| Flight {
            lane: lane.clone(),
            where_: match lane {
                Some(lane) => format!("{what} on {lane}"),
                None => what.to_string(),
            },
        };
        match state
            .owners
            .get(unit)
            .map(|owner| (owner.state, &owner.lane))
        {
            Some((OwnerState::Active, lane)) => Some(at("in flight", lane)),
            Some((OwnerState::Halted, lane)) => Some(at("halted", lane)),
            Some((OwnerState::Stopped, lane)) => Some(at("stopped", lane)),
            Some((OwnerState::Done, _)) => None,
            Some((OwnerState::Ahead | OwnerState::Prepared, _)) | None => {
                let finished = leaves.iter().any(|leaf| leaf.is_finished());
                let started = leaves.iter().filter(|leaf| leaf.started).count();
                (finished || started >= 2).then(|| at("in flight", &None))
            }
        }
    }

    fn live(&self, state: &LanesState, unit: &TaskId) -> Option<(Option<LaneId>, String)> {
        let parked = |task: &TaskId| self.graph.task(task).is_some_and(|task| task.parked);
        let on_running_lane = state
            .owners
            .get(unit)
            .filter(|owner| holds(owner.state))
            .and_then(|owner| owner.lane.as_ref())
            .filter(|lane| {
                state.lanes.get(*lane).is_some_and(|record| {
                    record.state == LaneState::Running
                        && !record.job.as_ref().is_some_and(
                            |job| matches!(&job.subject, RunSubject::Task(task) if parked(task)),
                        )
                })
            });
        if let Some(lane) = on_running_lane {
            return Some((Some(lane.clone()), format!("live job on {lane}")));
        }
        self.graph
            .leaves_under(unit)
            .iter()
            .filter(|leaf| !leaf.parked)
            .find_map(|leaf| leaf.active_run.as_ref())
            .map(|run| (None, format!("run {} is active", short_run(run))))
    }

    /// The input a review run reads as `work_ahead.changed`: the files forward merges changed in
    /// the leaf's tree since its review last ran, one per line. Nothing for any other todo, or
    /// when no merge changed a file.
    pub(crate) fn work_ahead_changed_input(
        &self,
        task: &crate::state::TaskId,
        leaf: Option<&PickTask>,
    ) -> Option<(String, String)> {
        let is_review = leaf?
            .open_todo
            .as_ref()
            .is_some_and(|todo| todo.name.eq_ignore_ascii_case(WORK_AHEAD_REVIEW_TODO));
        let record = self.opts.work_ahead_held.get(task).filter(|_| is_review)?;
        (!record.changed.is_empty()).then(|| {
            (
                WORK_AHEAD_CHANGED_INPUT.to_string(),
                record.changed.join("\n"),
            )
        })
    }

    /// A worked-ahead leaf whose parent changed (or that a person parked since) waits until a
    /// person resolves it; one whose next todo is its ships todo waits while its parent is not
    /// Done.
    pub(crate) fn waits_for_parent(&self, leaf: &PickTask) -> Option<WaitReason> {
        let record = self.opts.work_ahead_held.get(&leaf.id)?;
        if let Some(reason) = record.state.wait_reason(&record.parent) {
            return Some(reason);
        }
        if !leaf.ships_next {
            return None;
        }
        let parent = self.graph.task(&record.parent)?;
        (parent.state != crate::TaskState::Done).then(|| WaitReason::WaitsForParent {
            parent: record.parent.clone(),
        })
    }

    /// Rule 4, with rule 3's owner check first for a free lane, rule 5 for an ahead kind, rule 6
    /// and rule 8.
    fn check(
        &self,
        ctx: &LaneContext<'_>,
        state: &LanesState,
        lane: &LaneId,
        leaf: &PickTask,
        owned: bool,
    ) -> Result<Choice, WaitReason> {
        // A leaf stacked on a parent in review is worked ahead of it, under the work-ahead rules.
        if self.pipelining
            && let Some(parent) = self.routed_parent(leaf)
        {
            return self.judge_leaf(ctx, state, lane, leaf, Some(parent));
        }
        let ahead = !owned && ctx.ahead_cap.is_some();
        let owner_change = if owned {
            None
        } else if ahead {
            Some(self.claim_ahead(state, lane, leaf)?)
        } else {
            Some(self.claim(state, lane, leaf)?)
        };
        // A claim on the remote passed the task over: a free lane leaves it.
        if !owned
            && let Some(reason) = self
                .opts
                .claimed_elsewhere
                .get(&owner_key(self.graph, self.table, &leaf.id))
        {
            return Err(reason.clone());
        }
        if !owned && let Some(reason) = self.hosted_holder(leaf) {
            return Err(reason);
        }
        self.check_bound(leaf, owned)?;
        let path = self.graph.path(&leaf.id);
        for step in path.iter().rev() {
            let Some(task) = self.graph.task(step) else {
                continue;
            };
            if let Some(edge) = task
                .edges
                .iter()
                .chain(&task.depends_on)
                .find(|edge| !edge.reached)
            {
                return Err(WaitReason::Dependency {
                    on: edge.target.clone(),
                    progress: edge.progress.clone(),
                });
            }
        }
        if leaf.active_run.is_none() {
            for step in &path {
                if let Some(reason) = self.opts.holds.get(step) {
                    return Err(reason.clone());
                }
            }
            // Another lane (or engine) works the leaf ahead of its parent. Another engine's
            // record holds the leaf whatever this machine's switch says: the switch only
            // restricts what lanes here work ahead.
            if self
                .opts
                .work_ahead_held
                .get(&leaf.id)
                .is_some_and(|record| {
                    record.engine.is_some() || (self.pipelining && record.held_by_other_than(lane))
                })
            {
                return Err(WaitReason::WorkedAheadBy {
                    child: leaf.id.clone(),
                });
            }
        }
        if ahead {
            self.check_strict(leaf)?;
        }
        if let Some(run) = &leaf.active_run {
            return Err(WaitReason::ActiveRun { run: run.clone() });
        }
        if let Some(reason) = self.waits_for_parent(leaf) {
            return Err(reason);
        }
        for step in path.iter().rev() {
            if let Some(reason) = self.graph.task(step).and_then(|task| task.held.clone()) {
                return Err(WaitReason::Held { reason });
            }
        }
        let Some(matched) = ctx.kind.and_then(|kind| self.workflow_for(kind, leaf)) else {
            return Err(self.no_workflow(lane, leaf));
        };
        self.check_pins(state, lane, &path)?;
        let exemptions = if ctx.areas {
            self.check_areas(ctx, lane, leaf, owned)?
        } else {
            Vec::new()
        };
        self.check_instances(&matched.workflow)?;
        if ahead && let Some(cap) = ctx.ahead_cap {
            let resumes = owner_change
                .as_ref()
                .is_some_and(|change| change.from == Some(OwnerState::Ahead));
            if !resumes && ctx.ahead_count >= cap {
                return Err(WaitReason::AheadCap {
                    n: ctx.ahead_count,
                    cap,
                });
            }
        }
        // Rule 8: the first job on a prepared owner that was never refreshed.
        let refresh_first = owner_change.as_ref().is_some_and(|change| {
            change.from == Some(OwnerState::Prepared)
                && state
                    .owners
                    .get(&change.task)
                    .is_some_and(|owner| !owner.refreshed)
        });
        Ok(Choice {
            workflow: matched.workflow,
            inputs: matched.inputs,
            owner_change,
            refresh: matched.staleness.filter(|_| refresh_first),
            exemptions,
            work_ahead: None,
        })
    }

    /// With `two_lanes` off, why a free lane passes over `leaf`: another hosted engine holds its
    /// top-level task.
    fn hosted_holder(&self, leaf: &PickTask) -> Option<WaitReason> {
        let hosted = self
            .opts
            .hosted
            .as_ref()
            .filter(|hosted| !hosted.two_lanes)?;
        let top = self.graph.top_level_of(&leaf.id);
        let holder = hosted.holders.get(&top)?;
        holder
            .starts_with(HOSTED_ENGINE_PREFIX)
            .then(|| WaitReason::Held {
                reason: format!("{top} is held by hosted engine {holder}"),
            })
    }

    /// Rule 5's strict rule: every edge target of the leaf's top-level task is finished, not
    /// merely reached. A target missing from the graph is not finished.
    fn check_strict(&self, leaf: &PickTask) -> Result<(), WaitReason> {
        let top = self.graph.top_level_of(&leaf.id);
        let Some(task) = self.graph.task(&top) else {
            return Ok(());
        };
        let unfinished = task.edges.iter().find(|edge| {
            !self
                .graph
                .task(&edge.target)
                .is_some_and(|target| target.is_finished())
        });
        match unfinished {
            None => Ok(()),
            Some(edge) => Err(WaitReason::Dependency {
                on: edge.target.clone(),
                progress: if edge.reached {
                    format!(
                        "{} reached; an ahead lane waits until it is finished",
                        edge.unblock
                    )
                } else {
                    edge.progress.clone()
                },
            }),
        }
    }

    /// Rule 6 (see the module documentation), with the area-order exemptions it applied.
    pub(crate) fn check_areas(
        &self,
        ctx: &LaneContext<'_>,
        lane: &LaneId,
        leaf: &PickTask,
        owned: bool,
    ) -> Result<Vec<AreaExemption>, WaitReason> {
        let key = owner_key(self.graph, self.table, &leaf.id);
        let Some(candidate) = ctx.units.get(&key) else {
            return Ok(Vec::new());
        };
        let mut exemptions = Vec::new();
        let continuing = owned || candidate.flight.is_some();
        let mut others: Vec<(&TaskId, &Unit)> = ctx
            .units
            .iter()
            .filter(|(other, _)| **other != key)
            .collect();
        others.sort_by_key(|(other, unit)| (unit.order, *other));
        for (other, unit) in others {
            let in_flight = unit
                .flight
                .as_ref()
                .filter(|flight| flight.lane.as_ref() != Some(lane))
                .filter(|_| !continuing || unit.order < candidate.order)
                .map(|flight| flight.where_.clone());
            let live = unit
                .live
                .as_ref()
                .filter(|(on, _)| on.as_ref() != Some(lane))
                .map(|(_, where_)| where_.clone());
            if in_flight.is_none() && live.is_none() {
                continue;
            }
            let Some(tag) = area_conflict(self.table, &key, &candidate.areas, other, &unit.areas)
            else {
                continue;
            };
            let waived = in_flight
                .as_ref()
                .and_then(|_| self.order_exemption(other, &key, &leaf.id));
            let where_ = match (in_flight, waived) {
                (Some(_), Some((dependent, target))) => {
                    if live.is_none() {
                        exemptions.push(AreaExemption {
                            tag: tag.clone(),
                            in_flight: other.clone(),
                            dependent,
                            target,
                        });
                    }
                    live
                }
                (in_flight, _) => in_flight.or(live),
            };
            if let Some(where_) = where_ {
                return Err(WaitReason::Area {
                    tag,
                    with: other.clone(),
                    where_,
                });
            }
        }
        Ok(exemptions)
    }

    /// The area-order exemption of `leaf` (under unit `candidate`) against unit `in_flight`: the
    /// first task X under `in_flight`, in walk order, not finished, with an unreached
    /// `depends_on` edge to a task T under `candidate` whose prerequisites include `leaf`, as
    /// `(X, T)`.
    fn order_exemption(
        &self,
        in_flight: &TaskId,
        candidate: &TaskId,
        leaf: &TaskId,
    ) -> Option<(TaskId, TaskId)> {
        let deps = self.deps.as_ref()?;
        self.graph
            .walk()
            .filter(|task| !task.is_finished() && self.graph.is_under(&task.id, in_flight))
            .find_map(|task| {
                task.depends_on
                    .iter()
                    .filter(|edge| !edge.reached && self.graph.is_under(&edge.target, candidate))
                    .find(|edge| {
                        self.graph
                            .prerequisites(deps, &edge.target, candidate)
                            .contains(leaf)
                    })
                    .map(|edge| (task.id.clone(), edge.target.clone()))
            })
    }

    /// Rule 5's claim: an unowned owner, or one this lane (or a lane that no longer exists) was
    /// preparing, becomes `ahead` on `lane`.
    fn claim_ahead(
        &self,
        state: &LanesState,
        lane: &LaneId,
        leaf: &PickTask,
    ) -> Result<OwnerChange, WaitReason> {
        let key = owner_key(self.graph, self.table, &leaf.id);
        let claim = |from: Option<&OwnerRecord>| OwnerChange {
            task: key.clone(),
            from: from.map(|owner| owner.state),
            from_lane: from.and_then(|owner| owner.lane.clone()),
            to: OwnerState::Ahead,
            lane: Some(lane.clone()),
        };
        let Some(owner) = state.owners.get(&key) else {
            return Ok(claim(None));
        };
        match (owner.state, &owner.lane) {
            (OwnerState::Ahead, None) => Ok(claim(Some(owner))),
            (OwnerState::Ahead, Some(other))
                if other == lane || !lane_exists(self.table, self.opts, other) =>
            {
                Ok(claim(Some(owner)))
            }
            (OwnerState::Done, _) => Err(WaitReason::Finished),
            (OwnerState::Prepared, _) => Err(WaitReason::Other("already prepared".to_string())),
            (state, Some(other)) => Err(WaitReason::Owner {
                lane: other.clone(),
                state,
            }),
            (state, None) => Err(WaitReason::Other(format!("owner is {state} with no lane"))),
        }
    }

    /// Rule 3: whether the leaf's owner is free for `lane`, and the claim that takes it.
    fn claim(
        &self,
        state: &LanesState,
        lane: &LaneId,
        leaf: &PickTask,
    ) -> Result<OwnerChange, WaitReason> {
        let key = owner_key(self.graph, self.table, &leaf.id);
        let claim = |from: Option<&OwnerRecord>| OwnerChange {
            task: key.clone(),
            from: from.map(|owner| owner.state),
            from_lane: from.and_then(|owner| owner.lane.clone()),
            to: OwnerState::Active,
            lane: Some(lane.clone()),
        };
        let Some(owner) = state.owners.get(&key) else {
            return Ok(claim(None));
        };
        match (owner.state, &owner.lane) {
            (OwnerState::Prepared, _) => Ok(claim(Some(owner))),
            (OwnerState::Stopped, None) => Ok(claim(Some(owner))),
            (OwnerState::Stopped, Some(other))
                if other == lane || !lane_exists(self.table, self.opts, other) =>
            {
                Ok(claim(Some(owner)))
            }
            (OwnerState::Done, _) => Err(WaitReason::Finished),
            (state, Some(other)) => Err(WaitReason::Owner {
                lane: other.clone(),
                state,
            }),
            (state, None) => Err(WaitReason::Other(format!("owner is {state} with no lane"))),
        }
    }

    pub(crate) fn check_bound(&self, leaf: &PickTask, owned: bool) -> Result<(), WaitReason> {
        match &self.opts.bound {
            None => Ok(()),
            Some(PickBound::Within(group)) => {
                if self.graph.path(&leaf.id).contains(group) {
                    Ok(())
                } else {
                    Err(WaitReason::Bound)
                }
            }
            Some(PickBound::Until(last)) => {
                if owned || self.graph.task(last).is_none() {
                    return Ok(());
                }
                let top = self.graph.top_level_of(&leaf.id);
                let last_top = self.graph.top_level_of(last);
                if self.graph.order(&top) > self.graph.order(&last_top) {
                    Err(WaitReason::Bound)
                } else {
                    Ok(())
                }
            }
        }
    }

    /// The first matching rule of the kind's list gives the workflow; with an empty list, or a
    /// matching rule that says `use_todo_workflow`, the open todo's workflow does.
    pub(crate) fn workflow_for(&self, kind: &LaneKind, leaf: &PickTask) -> Option<Matched> {
        let todo_workflow = || {
            leaf.open_todo
                .as_ref()
                .and_then(|todo| todo.workflow.clone())
        };
        if kind.rules.is_empty() {
            return todo_workflow().map(|workflow| Matched {
                workflow,
                inputs: Vec::new(),
                staleness: None,
            });
        }
        let rule = kind
            .rules
            .iter()
            .filter_map(|name| self.table.rules.iter().find(|rule| rule.name == name.value))
            .find(|rule| rule_matches(rule, leaf))?;
        let inputs = rule
            .inputs
            .iter()
            .map(|(name, value)| (name.clone(), value.value.clone()))
            .collect();
        let workflow = match &rule.workflow {
            Some(workflow) => Some(workflow.value.clone()),
            None if rule.use_todo_workflow => todo_workflow(),
            None => None,
        }?;
        Some(Matched {
            workflow,
            inputs,
            // A rule with staleness and no refresh is refused when the table is checked.
            staleness: rule.staleness.as_ref().zip(rule.refresh.as_ref()).map(
                |(staleness, refresh)| Refresh {
                    staleness: staleness.value.clone(),
                    workflow: refresh.value.clone(),
                },
            ),
        })
    }

    /// `LaneKind` when another kind's rules would give the leaf a workflow, else `NoWorkflow`.
    pub(crate) fn no_workflow(&self, lane: &LaneId, leaf: &PickTask) -> WaitReason {
        let mut others: Vec<&LaneKind> = self
            .table
            .kinds
            .iter()
            .filter(|kind| kind.name != lane.kind)
            .collect();
        others.sort_by(|a, b| a.name.cmp(&b.name));
        others
            .into_iter()
            .find(|kind| self.workflow_for(kind, leaf).is_some())
            .map_or(WaitReason::NoWorkflow, |kind| WaitReason::LaneKind {
                kind: kind.name.clone(),
            })
    }

    /// No pin on the leaf or an ancestor sends it to another lane or kind; a pin to a lane that
    /// is not running waits.
    pub(crate) fn check_pins(
        &self,
        state: &LanesState,
        lane: &LaneId,
        path: &[TaskId],
    ) -> Result<(), WaitReason> {
        let mut pins: Vec<(String, PinTarget)> = self
            .table
            .pins
            .iter()
            .filter_map(|pin| {
                let task = &pin.task.as_ref()?.value;
                path.iter()
                    .any(|step| &step.0 == task)
                    .then(|| (task.clone(), PinTarget::from(pin)))
            })
            .collect();
        pins.sort_by(|a, b| (&a.0, &a.1.lane, &a.1.kind).cmp(&(&b.0, &b.1.lane, &b.1.kind)));
        for (_, target) in pins {
            if target.allows(lane) {
                continue;
            }
            if let Some(to) = &target.lane {
                let running = LaneId::parse(to).is_some_and(|pinned| {
                    lane_exists(self.table, self.opts, &pinned) && lane_live(state, &pinned)
                });
                return Err(if running {
                    WaitReason::Pin { to: to.clone() }
                } else {
                    WaitReason::PinNotRunning { to: to.clone() }
                });
            }
            return Err(WaitReason::Pin {
                to: target.kind.unwrap_or_default(),
            });
        }
        Ok(())
    }

    pub(crate) fn check_instances(&self, workflow: &str) -> Result<(), WaitReason> {
        let Some(usage) = self.opts.instances.get(workflow) else {
            return Ok(());
        };
        usage.room(
            workflow,
            self.opts.assigned.get(workflow).copied().unwrap_or(0),
        )
    }
}

/// A rule matches on the work kind, the derived state and the open todo's name, each only when
/// the rule sets it.
fn rule_matches(rule: &DispatchRule, leaf: &PickTask) -> bool {
    rule.work_kind
        .as_ref()
        .is_none_or(|kind| leaf.work_kind.as_ref() == Some(kind))
        && (rule.state.is_empty() || rule.state.iter().any(|state| state == leaf.state.label()))
        && rule.todo.as_ref().is_none_or(|todo| {
            leaf.open_todo
                .as_ref()
                .is_some_and(|open| &open.name == todo)
        })
}
