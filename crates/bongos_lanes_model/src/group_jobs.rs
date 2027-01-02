//! Group jobs beside the picker: which design, update and finish jobs of branch-owning task groups
//! a lane could run.
//!
//! [`group_candidates`] is pure: it reads only the [`PickGroup`] facts, the [`LaneTable`], the
//! [`LanesState`] and the [`PickOptions`] it is given. Its result lists every candidate and every
//! wait; it does not choose between them. Each candidate carries its [`GroupSlot`], whether it was
//! requested and its group's rank key, and [`GroupPick::before_pick`] and
//! [`GroupPick::after_pick`] give the two ordered lists the pick extension asks in turn.
//!
//! A group job runs on the group branch's tree ([`ExtensionTree::base`] is the group branch). Its
//! eligibility is a leaf's, taken on the group's own id: the edges of the group and its ancestors
//! reached, no active run on the group, no hold on it, the pins and areas of the group, the
//! workflow's instance limit, and no claim by another engine.

use std::collections::BTreeSet;

use bongos_work_model::Timestamp;
use bongos_work_model::groups::{GroupPolicy, GroupRecord, Phase};
use serde::Serialize;

use crate::graph::PickEdge;
use crate::picker::{AssignedWork, ExtensionTree, PickOptions, area_conflict, lane_in_table};
use crate::rank::RankKey;
use crate::state::{LaneId, LaneState, LanesState, PinTarget, TaskId, WaitReason};
use crate::table::{LaneKind, LaneTable};

/// The extension kind of every group job.
pub const GROUP_JOB_KIND: &str = "task-group";

/// A job of a branch-owning group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupJob {
    /// Creates the children of a childless group.
    Design,
    /// Brings the group branch up to date with its base.
    Update,
    /// Lands the group branch once every child finished.
    Finish,
}

impl GroupJob {
    /// The `job` word of the job's payload.
    pub fn word(self) -> &'static str {
        match self {
            GroupJob::Design => "design",
            GroupJob::Update => "update",
            GroupJob::Finish => "finish",
        }
    }
}

/// How far the group branch is behind its base, as last counted at `at`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BehindFact {
    pub count: u32,
    pub at: Timestamp,
}

/// A child of a group as the finish sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupChild {
    pub id: TaskId,
    /// Done, landed or cancelled. A failed child is not finished.
    pub finished: bool,
    /// When the child's work landed on the group branch, when it did.
    pub landed_at: Option<Timestamp>,
}

/// The workflows a group's jobs run; `None` is a job with no workflow.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupWorkflows {
    pub design: Option<String>,
    pub update: Option<String>,
    pub finish: Option<String>,
}

/// The facts of one branch-owning group the group jobs read.
#[derive(Debug, Clone, PartialEq)]
pub struct PickGroup {
    pub id: TaskId,
    /// The group and its ancestors, from the top-level task down to the group (as
    /// [`crate::PickGraph::path`]); holds and pins on any of them apply.
    pub path: Vec<TaskId>,
    /// The repository of the group branch by name; `None` is the project's only repository.
    pub repo: Option<String>,
    /// The group branch.
    pub branch: String,
    pub policy: GroupPolicy,
    pub record: GroupRecord,
    pub behind: Option<BehindFact>,
    /// A landing onto the group branch is going on.
    pub landing_live: bool,
    /// The group's children in the work tree, in order.
    pub children: Vec<GroupChild>,
    /// The edges of the group and of its ancestors.
    pub edges: Vec<PickEdge>,
    /// Why the group (or an ancestor) is held in the graph, when it is.
    pub held: Option<String>,
    pub areas: BTreeSet<String>,
    /// The run going on for the group, when one is.
    pub active_run: Option<String>,
    pub work_kind: Option<String>,
    pub workflows: GroupWorkflows,
    /// The group's rank key at the group's level; lower is better.
    pub rank: RankKey,
}

/// Why a group job is not a candidate, beyond a leaf's eligibility.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupWait {
    /// The finish waits for this child, the first not finished.
    ChildOpen { child: TaskId },
    /// The finish waits for an update of the group branch after the last landing.
    NotUpdated,
    /// The update waits for the landing going on.
    Landing,
    /// The design already ran, runs or failed.
    DesignDone,
    /// The group's finish already ran, runs or failed.
    FinishStarted,
    /// The job has no workflow, or no lane kind's rules take the group.
    NoWorkflow,
    /// A childless group has no design workflow, so nothing designs it.
    NoDesignWorkflow,
}

/// What holds a group job: a group rule, or a leaf's eligibility rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupWaitReason {
    Group(GroupWait),
    Pick(WaitReason),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GroupWaiting {
    pub group: TaskId,
    pub job: GroupJob,
    pub reason: GroupWaitReason,
}

/// Where a group job sits against the picker's choice of a leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupSlot {
    /// Asked before the picker: it may take the lane ahead of every leaf.
    BeforePick,
    /// Asked after the picker: it only takes a lane the picker left free.
    AfterPick,
}

/// A group job the lane could run.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GroupCandidate {
    pub slot: GroupSlot,
    /// The owner asked for the job (a finish request or an update request).
    pub requested: bool,
    /// The group's rank key; lower is better.
    pub rank: RankKey,
    pub group: TaskId,
    pub job: GroupJob,
    pub workflow: String,
    /// An [`AssignedWork::Extension`] of kind [`GROUP_JOB_KIND`] on the group branch's tree.
    pub work: AssignedWork,
}

/// A unit in flight elsewhere that the area rule weighs a group against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusyUnit {
    pub task: TaskId,
    pub areas: BTreeSet<String>,
    /// The lane it is in flight on, `None` for no lane.
    pub lane: Option<LaneId>,
    /// "in flight on build-2", "run 1a2b is active", for the wait.
    pub where_: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GroupPick {
    pub candidates: Vec<GroupCandidate>,
    pub waits: Vec<GroupWaiting>,
}

impl GroupPick {
    /// The candidates asked before the picker, best first: requested jobs, then the better group
    /// rank, then the job (design, update, finish), then the group id. This is the contract for
    /// the pick extension: the first of these that passes takes the lane before any leaf.
    pub fn before_pick(&self) -> Vec<&GroupCandidate> {
        self.in_slot(GroupSlot::BeforePick)
    }

    /// The candidates asked after the picker, in the same order as [`Self::before_pick`]. This is
    /// the contract for the pick extension: they are asked only when the picker left the lane
    /// free, so a threshold update never takes a lane a leaf could use.
    pub fn after_pick(&self) -> Vec<&GroupCandidate> {
        self.in_slot(GroupSlot::AfterPick)
    }

    fn in_slot(&self, slot: GroupSlot) -> Vec<&GroupCandidate> {
        let mut list: Vec<&GroupCandidate> = self
            .candidates
            .iter()
            .filter(|candidate| candidate.slot == slot)
            .collect();
        list.sort_by(|a, b| {
            b.requested
                .cmp(&a.requested)
                .then_with(|| a.rank.cmp(&b.rank))
                .then_with(|| a.job.cmp(&b.job))
                .then_with(|| a.group.cmp(&b.group))
        });
        list
    }
}

/// A due job of a group: its wait (or `Ok`), its slot and whether it was requested.
struct DueJob {
    job: GroupJob,
    due: Result<(), GroupWaitReason>,
    slot: GroupSlot,
    requested: bool,
}

/// Every group job `lane` could run now, and why each other due job waits.
pub fn group_candidates(
    groups: &[PickGroup],
    table: &LaneTable,
    state: &LanesState,
    lane: &LaneId,
    opts: &PickOptions,
    busy: &[BusyUnit],
) -> GroupPick {
    let checker = Checker {
        table,
        state,
        lane,
        opts,
        busy,
        kind: table.kinds.iter().find(|kind| kind.name == lane.kind),
    };
    let mut pick = GroupPick::default();
    for group in groups {
        for DueJob {
            job,
            due,
            slot,
            requested,
        } in due_jobs(group)
        {
            let outcome = due.and_then(|()| checker.check(group, job));
            match outcome {
                Ok(workflow) => pick.candidates.push(GroupCandidate {
                    slot,
                    requested,
                    rank: group.rank.clone(),
                    group: group.id.clone(),
                    job,
                    work: AssignedWork::Extension {
                        kind: GROUP_JOB_KIND.to_string(),
                        task: Some(group.id.clone()),
                        payload: serde_json::json!({ "job": job.word() }),
                        tree: Some(ExtensionTree {
                            repo: group.repo.clone(),
                            base: Some(group.branch.clone()),
                            merge_into: None,
                        }),
                    },
                    workflow,
                }),
                Err(reason) => pick.waits.push(GroupWaiting {
                    group: group.id.clone(),
                    job,
                    reason,
                }),
            }
        }
    }
    pick
}

/// Whether the group was updated after the last landing on its branch: its `last_update_at` is
/// later than every child's landing. With no landing it is (there is nothing to update for).
pub fn updated_since_landing(group: &PickGroup) -> bool {
    let Some(last_landing) = group
        .children
        .iter()
        .filter_map(|child| child.landed_at)
        .max()
    else {
        return true;
    };
    group
        .record
        .last_update_at
        .is_some_and(|update| update > last_landing)
}

/// The jobs of `group` that are due, each `Ok` or with the group rule that holds it. A job that is
/// not due at all (a design for a group with children, an update nothing asks for) is left out.
fn due_jobs(group: &PickGroup) -> Vec<DueJob> {
    let wait = |wait: GroupWait| Err(GroupWaitReason::Group(wait));
    let finish_started = group.record.finish != Phase::NotRun;
    let mut jobs = Vec::new();

    if group.workflows.design.is_some() && group.children.is_empty() {
        let due = if finish_started {
            wait(GroupWait::FinishStarted)
        } else if group.record.design != Phase::NotRun {
            wait(GroupWait::DesignDone)
        } else {
            Ok(())
        };
        jobs.push(DueJob {
            job: GroupJob::Design,
            due,
            slot: GroupSlot::BeforePick,
            requested: false,
        });
    } else if group.children.is_empty() && !finish_started {
        jobs.push(DueJob {
            job: GroupJob::Design,
            due: wait(GroupWait::NoDesignWorkflow),
            slot: GroupSlot::BeforePick,
            requested: false,
        });
    }

    let open_child = group.children.iter().find(|child| !child.finished);
    let updated = updated_since_landing(group);
    let finish_due =
        !finish_started && !group.children.is_empty() && open_child.is_none() && !updated;
    let behind = group.policy.behind > 0
        && group
            .behind
            .as_ref()
            .is_some_and(|behind| behind.count >= group.policy.behind);
    let update_requested = group.record.update.is_some();
    if update_requested || behind || finish_due {
        let due = if finish_started {
            wait(GroupWait::FinishStarted)
        } else if group.landing_live {
            wait(GroupWait::Landing)
        } else {
            Ok(())
        };
        jobs.push(DueJob {
            job: GroupJob::Update,
            due,
            slot: if update_requested || finish_due {
                GroupSlot::BeforePick
            } else {
                GroupSlot::AfterPick
            },
            requested: update_requested,
        });
    }

    if !group.children.is_empty() {
        let due = if finish_started {
            wait(GroupWait::FinishStarted)
        } else if let Some(child) = open_child {
            wait(GroupWait::ChildOpen {
                child: child.id.clone(),
            })
        } else if !updated {
            wait(GroupWait::NotUpdated)
        } else {
            Ok(())
        };
        jobs.push(DueJob {
            job: GroupJob::Finish,
            due,
            slot: GroupSlot::BeforePick,
            requested: group.record.finish_requested,
        });
    }
    jobs
}

struct Checker<'a> {
    table: &'a LaneTable,
    state: &'a LanesState,
    lane: &'a LaneId,
    opts: &'a PickOptions,
    busy: &'a [BusyUnit],
    kind: Option<&'a LaneKind>,
}

impl Checker<'_> {
    /// A leaf's eligibility on the group's id, in the picker's order; the job's workflow when it
    /// passes.
    fn check(&self, group: &PickGroup, job: GroupJob) -> Result<String, GroupWaitReason> {
        let pick = GroupWaitReason::Pick;
        if let Some(reason) = self.opts.claimed_elsewhere.get(&group.id) {
            return Err(pick(reason.clone()));
        }
        if let Some(edge) = group.edges.iter().find(|edge| !edge.reached) {
            return Err(pick(WaitReason::Dependency {
                on: edge.target.clone(),
                progress: edge.progress.clone(),
            }));
        }
        if group.active_run.is_none()
            && let Some(reason) = group.path.iter().find_map(|step| self.opts.holds.get(step))
        {
            return Err(pick(reason.clone()));
        }
        if let Some(run) = &group.active_run {
            return Err(pick(WaitReason::ActiveRun { run: run.clone() }));
        }
        if let Some(reason) = &group.held {
            return Err(pick(WaitReason::Held {
                reason: reason.clone(),
            }));
        }
        let workflow = match job {
            GroupJob::Design => &group.workflows.design,
            GroupJob::Update => &group.workflows.update,
            GroupJob::Finish => &group.workflows.finish,
        };
        let Some(workflow) = workflow.clone() else {
            return Err(GroupWaitReason::Group(GroupWait::NoWorkflow));
        };
        if !self.kind.is_some_and(|kind| self.kind_takes(kind, group)) {
            let mut others: Vec<&LaneKind> = self
                .table
                .kinds
                .iter()
                .filter(|kind| kind.name != self.lane.kind && self.kind_takes(kind, group))
                .collect();
            others.sort_by(|a, b| a.name.cmp(&b.name));
            return Err(match others.first() {
                Some(kind) => pick(WaitReason::LaneKind {
                    kind: kind.name.clone(),
                }),
                None => GroupWaitReason::Group(GroupWait::NoWorkflow),
            });
        }
        self.check_pins(&group.path).map_err(pick)?;
        if self
            .kind
            .is_some_and(|kind| kind.areas && kind.ahead.is_none())
        {
            self.check_areas(group).map_err(pick)?;
        }
        if let Some(usage) = self.opts.instances.get(&workflow) {
            usage
                .room(
                    &workflow,
                    self.opts.assigned.get(&workflow).copied().unwrap_or(0),
                )
                .map_err(pick)?;
        }
        Ok(workflow)
    }

    /// A kind takes a group job when its rules are empty or one of them matches the group's work
    /// kind, as a leaf with `use_todo_workflow` is matched.
    fn kind_takes(&self, kind: &LaneKind, group: &PickGroup) -> bool {
        kind.rules.is_empty()
            || kind
                .rules
                .iter()
                .filter_map(|name| self.table.rules.iter().find(|rule| rule.name == name.value))
                .any(|rule| {
                    rule.work_kind
                        .as_ref()
                        .is_none_or(|kind| group.work_kind.as_ref() == Some(kind))
                })
    }

    /// The picker's pin rule on the group's path: a pin elsewhere waits, a pin to a lane that is
    /// not running waits for it.
    fn check_pins(&self, path: &[TaskId]) -> Result<(), WaitReason> {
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
            if target.allows(self.lane) {
                continue;
            }
            if let Some(to) = &target.lane {
                let running = LaneId::parse(to).is_some_and(|pinned| {
                    lane_in_table(self.table, &self.opts.counts, &pinned)
                        && self.state.lanes.get(&pinned).is_none_or(|record| {
                            !matches!(
                                record.state,
                                LaneState::Paused | LaneState::Stopped | LaneState::Halted
                            )
                        })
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

    /// The area rule on the group: a busy unit on another lane sharing an area holds it. A unit on
    /// the group's own path (the group or an ancestor) never does.
    fn check_areas(&self, group: &PickGroup) -> Result<(), WaitReason> {
        for unit in self.busy {
            if unit.lane.as_ref() == Some(self.lane) || group.path.contains(&unit.task) {
                continue;
            }
            if let Some(tag) =
                area_conflict(self.table, &group.id, &group.areas, &unit.task, &unit.areas)
            {
                return Err(WaitReason::Area {
                    tag,
                    with: unit.task.clone(),
                    where_: unit.where_.clone(),
                });
            }
        }
        Ok(())
    }
}
