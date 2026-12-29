//! Step pipelining types: the `[pipeline]` table of the lane table, the record of a leaf worked
//! ahead of its parent, and why a leaf was or was not taken.
//!
//! Nothing here reads a clock or a store. Ids are plain strings (task, run and commit ids) and
//! the start marker of a pending merge is a value the caller injects.
//!
//! # Eligibility
//!
//! [`judge`] decides which leaf a lane L of kind K may work ahead of its parent. The picker calls
//! it only when pipelining is on (the table's `[pipeline].enabled` and
//! [`PickOptions::pipelining`]) and rules 1 to 7 gave L nothing, so normal work always wins. It
//! looks at every unfinished leaf C that waits on an unreached `after` or `stacked_on` edge, in
//! rank order, under any top-level task T (owned by L, by another lane or by none). C may be
//! worked ahead when all of these hold, else it is refused for the first that fails:
//!
//! 1. Pipelining is on ([`WorkAheadReason::SwitchOff`]); neither C nor a group above it opted
//!    out ([`WorkAheadReason::OptedOut`]).
//! 2. C is in L's bound, every `depends_on` edge on its path is reached, it is not held, has no
//!    active run, has a workflow under K's rules and no pin sends it elsewhere: the picker's own
//!    wait reasons.
//! 3. C's unreached edges are all its own, not a group's above it
//!    ([`WorkAheadReason::EdgeOnGroup`]), to one sibling leaf P ([`WorkAheadReason::TwoParents`];
//!    a group target is [`WorkAheadReason::EdgeOnGroup`]).
//! 4. P is in review and has a branch ([`WorkAheadReason::ParentNotInReview`]).
//! 5. P is not itself worked ahead ([`WorkAheadReason::WorkAheadUsed`]), and every edge target of
//!    P is finished, not merely reached ([`WorkAheadReason::GrandparentNotComplete`]).
//! 6. No other lane or engine holds a work-ahead record of C ([`WorkAheadReason::WorkAheadUsed`]).
//! 7. The area rule, as for a job of T with L treating T as its own ([`WorkAheadReason::Area`]);
//!    then the workflow's instance limit.
//!
//! Eligibility is read from the graph: a stale record only refuses, never permits. In
//! `a -> b -> c`, b may be worked ahead while a is in review, and c only once a is done and b
//! is in review, whether or not b has a record.
//!
//! A leaf whose `stacked_on` edge is reached because its parent is in review (the parent not
//! done or merged) is picked through the same rules, rule 3 skipped with that parent as P,
//! unless it opted out or a person started it by hand (it has a branch and no record).
//!
//! A work-ahead assignment changes no owner record: the lane works C without taking T.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::graph::{EdgeKind, PickGraph, PickTask, Shape, TaskState};
use crate::picker::{
    AssignedWork, Assignment, Choice, LaneContext, PickOptions, Picker, Ranked, Waiting,
};
use crate::state::{LaneId, LanesState, TaskId, WaitReason};
use crate::table::LaneTable;

/// Default for `safe_point_wait_seconds`: how long a worked-ahead run waits at a safe point for
/// its parent before it gives up waiting.
pub const DEFAULT_SAFE_POINT_WAIT_SECONDS: u32 = 120;
/// Default for `remote_poll_seconds`: how often the state of a parent on a remote is polled.
pub const DEFAULT_REMOTE_POLL_SECONDS: u32 = 60;

/// The `[pipeline]` table of `lanes.toml`.
///
/// - `enabled` (bool, default `false`): whether leaves may be worked ahead of their parent.
/// - `safe_point_wait_seconds` (integer, default 120).
/// - `remote_poll_seconds` (integer, default 60).
///
/// An absent table is the default, which is off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipelineSettings {
    /// The line of the `[pipeline]` table; `None` when the table is absent.
    pub line: Option<usize>,
    pub enabled: bool,
    pub safe_point_wait_seconds: u32,
    pub remote_poll_seconds: u32,
}

impl Default for PipelineSettings {
    fn default() -> Self {
        Self {
            line: None,
            enabled: false,
            safe_point_wait_seconds: DEFAULT_SAFE_POINT_WAIT_SECONDS,
            remote_poll_seconds: DEFAULT_REMOTE_POLL_SECONDS,
        }
    }
}

impl PipelineSettings {
    /// Whether the table is written in the file.
    pub fn is_present(&self) -> bool {
        self.line.is_some()
    }
}

/// How the parent of a worked-ahead leaf changed after the leaf started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParentChange {
    /// The parent's owner or its run halted.
    Halted,
    /// The parent was cancelled.
    Cancelled,
    /// The parent was split: it gained subtasks.
    Split,
    /// The parent's branch was rewritten: its tip no longer holds what the leaf merged.
    Rewritten,
}

impl fmt::Display for ParentChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ParentChange::Halted => "halted",
            ParentChange::Cancelled => "was cancelled",
            ParentChange::Split => "was split",
            ParentChange::Rewritten => "was rewritten",
        })
    }
}

/// Where a worked-ahead leaf stands.
///
/// `Active` is stored as the string `"active"`; the other two are tables (`{ parent_changed = {
/// why, since } }`), so a record written before they carried their fields, which only ever held
/// `"active"`, still reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkAheadState {
    Active,
    /// The parent changed after the leaf started: no forward merge runs and no new job of the
    /// leaf starts until a person resolves it. `since` is an RFC 3339 time the caller passes in.
    ParentChanged {
        why: ParentChange,
        since: String,
    },
    /// A person parked the leaf after its parent changed: it waits until a person resumes it.
    Parked {
        by: String,
        since: String,
    },
}

impl WorkAheadState {
    pub fn is_active(&self) -> bool {
        matches!(self, WorkAheadState::Active)
    }

    /// Why a leaf in this state waits, worked ahead of `parent`; `None` while it is active.
    pub fn wait_reason(&self, parent: &TaskId) -> Option<WaitReason> {
        match self {
            WorkAheadState::Active => None,
            WorkAheadState::ParentChanged { why, .. } => Some(WaitReason::ParentChanged {
                parent: parent.clone(),
                why: Some(*why),
            }),
            WorkAheadState::Parked { by, .. } => Some(WaitReason::Parked {
                parent: parent.clone(),
                by: by.clone(),
            }),
        }
    }
}

/// A merge of the parent's commit into the child that has started and not finished. It is kept
/// in the record, so it survives a restart and the next job on the child applies it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingMerge {
    /// The parent commit being merged.
    pub parent_sha: String,
    /// When the merge started: a marker the caller passes in, never read from a clock here.
    pub started_at: String,
    /// The paths the merge conflicted on; empty when it waits for another reason (a dirty tree,
    /// a merge a running node makes at its next stop).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<String>,
    /// Whether the conflict was left in the child's run worktree for its run to resolve; `false`
    /// when nothing was written (a merge with no checkout).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_tree: bool,
    /// The record directory of the node try the merge was handed to (its `merge-pending` marker
    /// is there), while that try's hook has not made it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub try_dir: Option<std::path::PathBuf>,
}

/// A leaf being worked ahead of its parent.
///
/// A record is held while a job works the leaf: by a lane of this engine (`lane` and `run_id`
/// set), or by another engine (`engine` set). A record with neither is free: its last job
/// ended, and the record stays so the leaf is still known as worked ahead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkAheadRecord {
    pub child: TaskId,
    pub parent: TaskId,
    /// The dependency edge that was worked ahead of, as the graph names it.
    pub edge: String,
    pub state: WorkAheadState,
    /// The lane of this engine whose job works the leaf now; `None` when no local job does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<LaneId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_merge: Option<PendingMerge>,
    /// The last parent commit the child's branch was seen to hold. The branch itself is the
    /// truth: this catches up with it at the next evaluation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_tip: Option<String>,
    /// The files forward merges changed since the child's review last ran: what a review run
    /// reads as `work_ahead.changed`. Added to by each merge that changed the tree.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<String>,
    /// The other engine that holds the record, by engine id; `None` for a record of this
    /// engine. A record another engine holds refuses the leaf to every lane here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    /// A change of the parent a person chose to continue through: the watcher does not raise it
    /// again while it lasts, and forgets it once the parent no longer shows it (a halted parent
    /// that resumed), so a second halt is raised again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted: Option<ParentChange>,
}

impl WorkAheadRecord {
    /// Whether a job works the leaf now: on a lane here, or on another engine.
    pub fn is_held(&self) -> bool {
        self.lane.is_some() || self.engine.is_some()
    }

    /// Whether the record is held by another engine or by a lane here other than `lane`, so
    /// `lane` may not start the leaf.
    pub fn held_by_other_than(&self, lane: &LaneId) -> bool {
        self.engine.is_some() || self.lane.as_ref().is_some_and(|holder| holder != lane)
    }
}

/// Why a leaf is not worked ahead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkAheadReason {
    /// Pipelining is off (the table or the user setting).
    SwitchOff,
    /// The leaf or a group above it opted out with `pipeline = false`.
    OptedOut,
    /// The edge is on a group, not a leaf.
    EdgeOnGroup,
    /// The leaf waits on more than one parent.
    TwoParents,
    /// The parent is not in review yet.
    ParentNotInReview,
    /// The parent's own parent is not complete.
    GrandparentNotComplete,
    /// The parent already has a leaf worked ahead of it.
    WorkAheadUsed,
    /// No lane is free for it.
    NoFreeLane,
    /// The leaf shares an area with a running task.
    Area,
}

impl fmt::Display for WorkAheadReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            WorkAheadReason::SwitchOff => "pipelining is off",
            WorkAheadReason::OptedOut => "opted out of pipelining",
            WorkAheadReason::EdgeOnGroup => "the dependency is on a group",
            WorkAheadReason::TwoParents => "waits on two parents",
            WorkAheadReason::ParentNotInReview => "the parent is not in review",
            WorkAheadReason::GrandparentNotComplete => "the parent's own parent is not complete",
            WorkAheadReason::WorkAheadUsed => "the parent already has work ahead of it",
            WorkAheadReason::NoFreeLane => "no free lane to work ahead on",
            WorkAheadReason::Area => "shares an area with a running task",
        })
    }
}

/// What was decided for a leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkAheadVerdict {
    Taken,
    Refused(WorkAheadReason),
}

/// One leaf and what was decided for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkAheadLine {
    pub leaf: TaskId,
    pub verdict: WorkAheadVerdict,
}

impl WorkAheadLine {
    pub fn taken(leaf: TaskId) -> Self {
        Self {
            leaf,
            verdict: WorkAheadVerdict::Taken,
        }
    }

    pub fn refused(leaf: TaskId, reason: WorkAheadReason) -> Self {
        Self {
            leaf,
            verdict: WorkAheadVerdict::Refused(reason),
        }
    }
}

impl WorkAheadLine {
    /// Whether the leaf may be worked ahead.
    pub fn possible(&self) -> bool {
        matches!(self.verdict, WorkAheadVerdict::Taken)
    }

    /// Why the leaf may not be worked ahead; `None` when it may.
    pub fn reason(&self) -> Option<WorkAheadReason> {
        match self.verdict {
            WorkAheadVerdict::Taken => None,
            WorkAheadVerdict::Refused(reason) => Some(reason),
        }
    }
}

impl WorkAheadReason {
    /// The reason's name as counters and records key it.
    pub fn key(self) -> &'static str {
        match self {
            WorkAheadReason::SwitchOff => "switch_off",
            WorkAheadReason::OptedOut => "opted_out",
            WorkAheadReason::EdgeOnGroup => "edge_on_group",
            WorkAheadReason::TwoParents => "two_parents",
            WorkAheadReason::ParentNotInReview => "parent_not_in_review",
            WorkAheadReason::GrandparentNotComplete => "grandparent_not_complete",
            WorkAheadReason::WorkAheadUsed => "work_ahead_used",
            WorkAheadReason::NoFreeLane => "no_free_lane",
            WorkAheadReason::Area => "area",
        }
    }
}

/// Counts of what pipelining did.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Counters {
    /// Children whose judgement changed to "may be worked ahead".
    pub possible: u64,
    pub taken: u64,
    pub parked: u64,
    pub parent_changed: u64,
    pub merged: u64,
    /// Children whose judgement changed to "may not", by [`WorkAheadReason::key`].
    pub not_possible: std::collections::BTreeMap<String, u64>,
}

impl Counters {
    /// Counts one child's judgement that changed to `refused` (`None`: it may be worked ahead).
    pub fn note_judgement(&mut self, refused: Option<WorkAheadReason>) {
        match refused {
            None => self.possible += 1,
            Some(reason) => {
                *self
                    .not_possible
                    .entry(reason.key().to_string())
                    .or_insert(0) += 1
            }
        }
    }
}

/// What [`judge`] decided for one lane.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorkAheadJudgement {
    /// The best ranked leaf the lane may work ahead, with [`Assignment::work_ahead`] set; `None`
    /// when none may be.
    pub assignment: Option<Assignment>,
    /// One line per leaf judged on the work-ahead rules, best ranked first: the one taken, the
    /// others that could be ([`WorkAheadReason::NoFreeLane`]: the lane takes one), and the
    /// refused.
    pub lines: Vec<WorkAheadLine>,
    /// The leaves the picker's own rules refuse (rule 2), best ranked first.
    pub waiting: Vec<Waiting>,
}

/// Which leaf `lane` may work ahead of its parent (see the module documentation). Pure: reads
/// the graph, the run state, the table and the options and writes nothing. With pipelining off
/// every leaf is refused with [`WorkAheadReason::SwitchOff`]; with a stale graph nothing is
/// judged.
pub fn judge(
    graph: &PickGraph,
    state: &LanesState,
    table: &LaneTable,
    lane: &LaneId,
    opts: &PickOptions,
) -> WorkAheadJudgement {
    Picker::new(graph, table, opts).judge(state, lane)
}

impl Picker<'_> {
    /// [`judge`] on this picker.
    pub(crate) fn judge(&self, state: &LanesState, lane: &LaneId) -> WorkAheadJudgement {
        let mut judgement = WorkAheadJudgement {
            assignment: None,
            lines: Vec::new(),
            waiting: Vec::new(),
        };
        for ranked in self.judge_all(state, lane) {
            match ranked.value {
                Ok(choice) if judgement.assignment.is_none() => {
                    judgement
                        .lines
                        .push(WorkAheadLine::taken(ranked.task.clone()));
                    let leaf = self.graph.task(&ranked.task);
                    let todo_index =
                        leaf.and_then(|leaf| leaf.open_todo.as_ref().map(|todo| todo.index));
                    let mut inputs = choice.inputs;
                    inputs.extend(self.work_ahead_changed_input(&ranked.task, leaf));
                    judgement.assignment = Some(Assignment {
                        work: AssignedWork::Leaf {
                            task: ranked.task,
                            todo_index,
                        },
                        workflow: choice.workflow,
                        inputs,
                        reason: ranked.rank.reason(),
                        rank: ranked.rank,
                        owner_change: choice.owner_change.into_iter().collect(),
                        refresh_first: false,
                        refresh: None,
                        run_id: None,
                        unattended: None,
                        exemptions: choice.exemptions,
                        work_ahead: choice.work_ahead,
                    });
                }
                Ok(_) => judgement.lines.push(WorkAheadLine::refused(
                    ranked.task,
                    WorkAheadReason::NoFreeLane,
                )),
                Err(WaitReason::WorkAhead(reason)) => judgement
                    .lines
                    .push(WorkAheadLine::refused(ranked.task, reason)),
                Err(reason) => judgement.waiting.push(Waiting {
                    task: ranked.task,
                    reason,
                }),
            }
        }
        judgement
    }

    /// Every leaf judged for `lane` on the work-ahead rules, best ranked first.
    fn judge_all(
        &self,
        state: &LanesState,
        lane: &LaneId,
    ) -> Vec<Ranked<Result<Choice, WaitReason>>> {
        if self.stale.is_some() {
            return Vec::new();
        }
        let ctx = self.lane_context(state, lane);
        let mut judged: Vec<Ranked<Result<Choice, WaitReason>>> = self
            .graph
            .leaves()
            .filter(|leaf| !leaf.is_finished())
            .filter_map(|leaf| {
                let routed = if self.waits_on_sibling(leaf) {
                    None
                } else {
                    Some(self.routed_parent(leaf).filter(|_| self.pipelining)?)
                };
                Some(Ranked {
                    rank: self.rank(state, leaf),
                    task: leaf.id.clone(),
                    value: self.judge_leaf(&ctx, state, lane, leaf, routed),
                })
            })
            .collect();
        judged.sort_by(|a, b| a.rank.cmp(&b.rank));
        judged
    }

    /// Whether an `after` or `stacked_on` edge of `leaf` or of a group above it is unreached.
    fn waits_on_sibling(&self, leaf: &PickTask) -> bool {
        self.graph.path(&leaf.id).iter().any(|step| {
            self.graph
                .task(step)
                .is_some_and(|task| task.edges.iter().any(|edge| !edge.reached))
        })
    }

    /// The parent a leaf is stacked on when its `stacked_on` edge (unblocked at review) is reached
    /// with the parent not done or merged, and the leaf neither opted out nor was started by
    /// hand: such a leaf is picked through the work-ahead rules.
    pub(crate) fn routed_parent(&self, leaf: &PickTask) -> Option<(TaskId, String)> {
        if self.opted_out(leaf) || self.waits_on_sibling(leaf) {
            return None;
        }
        if leaf.branch && !self.opts.work_ahead_held.contains_key(&leaf.id) {
            return None;
        }
        leaf.edges
            .iter()
            .find(|edge| {
                edge.kind == EdgeKind::StackedOn
                    && edge.unblock == "review"
                    && edge.reached
                    && self.graph.task(&edge.target).is_some_and(|target| {
                        !target.is_finished() && target.state != TaskState::Merged
                    })
            })
            .map(|edge| (edge.target.clone(), edge.kind.label().to_string()))
    }

    fn opted_out(&self, leaf: &PickTask) -> bool {
        self.graph
            .path(&leaf.id)
            .iter()
            .any(|step| self.graph.task(step).is_some_and(|task| task.opted_out))
    }

    /// The work-ahead rules for one leaf; `routed` is the parent of a reached `stacked_on` edge,
    /// which skips rule 3.
    pub(crate) fn judge_leaf(
        &self,
        ctx: &LaneContext<'_>,
        state: &LanesState,
        lane: &LaneId,
        leaf: &PickTask,
        routed: Option<(TaskId, String)>,
    ) -> Result<Choice, WaitReason> {
        let refuse = |reason| Err(WaitReason::WorkAhead(reason));
        // Rule 1.
        if !self.pipelining {
            return refuse(WorkAheadReason::SwitchOff);
        }
        if self.opted_out(leaf) {
            return refuse(WorkAheadReason::OptedOut);
        }
        // Rule 2: the picker's own reasons.
        let top = self.graph.top_level_of(&leaf.id);
        self.check_bound(leaf, state.task_of(lane) == Some(&top))?;
        let path = self.graph.path(&leaf.id);
        for step in path.iter().rev() {
            if let Some(edge) = self
                .graph
                .task(step)
                .and_then(|task| task.depends_on.iter().find(|edge| !edge.reached))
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
        let Some(matched) = ctx.kind.and_then(|kind| {
            self.workflow_for(kind, leaf).or_else(|| {
                // A leaf that waits on its parent is Blocked, so a rule that names `ready` or
                // `in-progress` would never match it: its rules see it as it will be once its
                // parent is done.
                (leaf.state == TaskState::Blocked).then(|| {
                    let mut unblocked = leaf.clone();
                    unblocked.state = if leaf.branch {
                        TaskState::InProgress
                    } else {
                        TaskState::Ready
                    };
                    self.workflow_for(kind, &unblocked)
                })?
            })
        }) else {
            return Err(self.no_workflow(lane, leaf));
        };
        self.check_pins(state, lane, &path)?;
        // Rule 3: one parent, a sibling leaf, over an edge of the leaf itself.
        let (parent, edge) = match routed {
            Some(routed) => routed,
            None => self.single_parent(leaf, &path)?,
        };
        // Rule 4: the parent is in review with a branch.
        let Some(parent_task) = self
            .graph
            .task(&parent)
            .filter(|task| task.state == TaskState::Review && task.branch)
        else {
            return refuse(WorkAheadReason::ParentNotInReview);
        };
        // Rule 5: the parent is not worked ahead itself, and its own parents are finished.
        if self.opts.work_ahead_held.contains_key(&parent) {
            return refuse(WorkAheadReason::WorkAheadUsed);
        }
        let unfinished = parent_task
            .edges
            .iter()
            .chain(&parent_task.depends_on)
            .any(|edge| {
                !self
                    .graph
                    .task(&edge.target)
                    .is_some_and(|target| target.is_finished())
            });
        if unfinished {
            return refuse(WorkAheadReason::GrandparentNotComplete);
        }
        // Rule 6: no other lane or engine works this leaf ahead.
        if self
            .opts
            .work_ahead_held
            .get(&leaf.id)
            .is_some_and(|record| record.held_by_other_than(lane))
        {
            return refuse(WorkAheadReason::WorkAheadUsed);
        }
        // Rule 7: the area rule, as for a job of the leaf's own top-level task.
        let exemptions = if ctx.areas {
            match self.check_areas(ctx, lane, leaf, true) {
                Ok(exemptions) => exemptions,
                Err(_) => return refuse(WorkAheadReason::Area),
            }
        } else {
            Vec::new()
        };
        self.check_instances(&matched.workflow)?;
        Ok(Choice {
            workflow: matched.workflow,
            inputs: matched.inputs,
            owner_change: None,
            refresh: None,
            exemptions,
            work_ahead: Some((parent, edge)),
        })
    }

    /// Rule 3: the one sibling leaf `leaf`'s unreached edges point to, with the first such edge's
    /// kind.
    fn single_parent(
        &self,
        leaf: &PickTask,
        path: &[TaskId],
    ) -> Result<(TaskId, String), WaitReason> {
        let refuse = |reason| Err(WaitReason::WorkAhead(reason));
        let on_group = path.iter().filter(|step| **step != leaf.id).any(|step| {
            self.graph
                .task(step)
                .is_some_and(|task| task.edges.iter().any(|edge| !edge.reached))
        });
        if on_group {
            return refuse(WorkAheadReason::EdgeOnGroup);
        }
        let mut unreached = leaf.edges.iter().filter(|edge| !edge.reached);
        let Some(first) = unreached.next() else {
            return refuse(WorkAheadReason::EdgeOnGroup);
        };
        if unreached.any(|edge| edge.target != first.target) {
            return refuse(WorkAheadReason::TwoParents);
        }
        if self
            .graph
            .task(&first.target)
            .is_some_and(|target| target.shape == Shape::Group)
        {
            return refuse(WorkAheadReason::EdgeOnGroup);
        }
        Ok((first.target.clone(), first.kind.label().to_string()))
    }

    /// The dry run's line for every leaf judged on the work-ahead rules and not `assigned`, best
    /// ranked first: [`WorkAheadReason::NoFreeLane`] when some lane could work it ahead, else the
    /// first lane's (in `lanes` order) work-ahead reason. A leaf only the picker's own rules
    /// refuse has no line.
    pub(crate) fn work_ahead_lines(
        &self,
        state: &LanesState,
        lanes: &[LaneId],
        assigned: &std::collections::BTreeSet<TaskId>,
    ) -> Vec<WorkAheadLine> {
        let mut found: BTreeMap<TaskId, (crate::rank::RankKey, Option<WorkAheadReason>)> =
            BTreeMap::new();
        for lane in lanes {
            for ranked in self.judge_all(state, lane) {
                if assigned.contains(&ranked.task) {
                    continue;
                }
                let verdict = match ranked.value {
                    Ok(_) => Some(WorkAheadReason::NoFreeLane),
                    Err(WaitReason::WorkAhead(reason)) => Some(reason),
                    Err(_) => None,
                };
                let entry = found.entry(ranked.task).or_insert((ranked.rank, None));
                match (entry.1, verdict) {
                    (_, Some(WorkAheadReason::NoFreeLane)) => entry.1 = verdict,
                    (None, Some(_)) => entry.1 = verdict,
                    _ => {}
                }
            }
        }
        let mut lines: Vec<(crate::rank::RankKey, WorkAheadLine)> = found
            .into_iter()
            .filter_map(|(task, (rank, reason))| {
                Some((rank, WorkAheadLine::refused(task, reason?)))
            })
            .collect();
        lines.sort_by(|a, b| a.0.cmp(&b.0));
        lines.into_iter().map(|(_, line)| line).collect()
    }
}
