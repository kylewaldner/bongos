//! Lane claims on a remote authority.
//!
//! When the project's authority writes shared state with compare-and-swap
//! ([`SharedWrites::Remote`](bongos_project_repo::SharedWrites)), a lane takes a task by
//! swapping two records in one atomic change: the task's ref (`task/<id>`, its owner record,
//! [`TaskClaim`]) and the
//! lane's own ref (`lane/<engine id>/<lane>`, the task it holds). Each write names the version
//! it read (`None` for a record that must still be absent), so of two engines (or two lanes)
//! taking one task exactly one wins; the other reads again and picks again from that read
//! ([`swap_with_retry`]). Only after the swap won does the dispatcher write its own cache (the
//! owner and lane records of the project's state store) in its usual transaction.
//!
//! Everything here is plain async functions over an `Arc<dyn SharedState>`, with the retry
//! policy and the waiter passed in, so tests drive them with a fake state and never sleep:
//!
//! - [`claim`] takes the first candidate it can for a lane. Its [`ClaimOutcome`] says what the
//!   lane does: start the task it now holds, stay idle with a reason (every candidate is held by
//!   someone else, or another engine kept winning), or wait because the remote cannot be
//!   reached (nothing is started and nothing is written).
//! - [`decide`] is the pure choice [`claim`] makes from each fresh read.
//! - [`recover`] repairs a crash between the swap and the cache write: it answers the task the
//!   remote says the lane holds, and [`adopted_owner`] gives the owner record the cache lacks,
//!   unless the task ended ([`task_ended`]).
//! - [`release`] gives up a claim its lanes no longer hold ([`held_claims`]: the task ended, the
//!   lane did not use it, the task was prepared or stopped on a lane that no longer exists), so
//!   a later recovery cannot bring the task back and another lane may take it. It deletes the
//!   lane's ref; the task's ref is deleted too, unless the task is prepared, stopped or halted
//!   ([`KeptState`]): then the ref stays with no owner, keeping the state and prepared commit,
//!   and the lane of any engine that takes the task goes on from that work
//!   ([`ClaimOutcome::Claimed`]'s `taken_over`). The dispatcher keeps the set of claims it holds
//!   and releases, at every pass, those its lanes do not hold, so a missed or failed release is
//!   made at the next pass.
//! - A release also writes, in the same swap, the leaves under the task its owner's jobs
//!   finished (`TaskClaim::finished`), and keeps the record of work released done: no lane of
//!   any engine takes such a task ([`Skip::Done`], "finished, waiting to merge"), and a lane that
//!   takes over partly finished work leaves the finished leaves alone. The marker is ignored once
//!   the task's definition changed in a way that matters: a leaf it names is gone, has other
//!   todos than when its work finished (`TaskClaim::finished_todos`) or was opened again, or,
//!   for done work, another leaf was added. A leaf counts as opened again only when an open
//!   todo of it had started ([`bongos_lanes_model::PickTask::reopened`]). A todo that is
//!   reopened without having started (a later todo such as review or ship, or a skipped one)
//!   leaves the todo names and that signal as they were, and a definition that shows some todos
//!   of a leaf closed and others open is no sign either (a merged leaf whose ship todo is still
//!   open looks the same), so a marker naming such a leaf still holds: it is released only by
//!   the task ending or by a person's take-over. A person who gives the task to a lane at a PC
//!   (`lanes: adopt`) takes it over even when it is released done, keeping its finished leaves.
//!   The done record stays until a person takes it over or the task's todos change; it is not
//!   deleted when the task ends, since an ended task (every todo closed) may not have merged.
//! - A hosted run that gives its task back leaves a note on the released record (its
//!   [`ClaimNotes`] entry, written by [`release`] in the same swap); a hosted lane's take-over
//!   keeps the note in its one swap, a person's (an engine with no runner label) clears it. A
//!   hosted lane never takes over halted work ([`Skip::Halted`]): that is a person's.
//! - Only a released record (one with no owner) is ever taken over. A record that names an
//!   owner stays that owner's, whatever its age, until the owner or a person releases it.
//! - A lane that takes a task deletes, in the same swap, the ref of the task its lane ref still
//!   named ([`ClaimRequest::replaces_previous`]), so no task ref names a lane holding another.
//!
//! - A leaf worked ahead of its parent is claimed by its own work-ahead ref
//!   (`workahead/<leaf id>`, [`WorkAheadClaim`]) swapped with the lane's ref naming the leaf
//!   (`work_ahead = true`), taking no task ref: the top-level task's ref and owner stay as they
//!   are ([`claim_work_ahead`], [`decide_work_ahead`]). A record another lane holds is refused,
//!   whatever its age; one this lane holds is adopted only for its own run. Its release
//!   ([`release_work_ahead`]) rewrites the record with no lane or run and deletes the lane's ref
//!   in one swap; the record stays, free, so the leaf is still known as worked ahead.
//!
//! A task whose owner names a lane whose ref is gone (or no longer names the task) is a
//! retained claim: it is reported ([`Skip::Retained`]) and never taken again by a lane; whether
//! to break it is a person's call.
//!
//! A claim held by a lane is shown with when that lane's engine last wrote its ledger ref
//! (`ledger/<engine id>`, [`SharedState::ledger_writes`]), so a person can judge whether it is
//! still alive and break it by hand. Nothing here writes on a timer, and no claim is ever
//! released for its age.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{BuildHasher as _, Hasher as _};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use bongos_hosted_model::acted::ActedBy;
use bongos_hosted_model::note::{HostedNote, HostedRun, RunEnd};
use bongos_lanes_model::{
    Author, LaneId, LanesState, OwnerRecord, OwnerState, PickGraph, Progress, RunSubject, TaskId,
    WaitReason, WorkAheadRecord, WorkAheadState,
};
use bongos_project_repo::{
    AuthoritySystem, Decision, Fresh, RecordWrite, RetryWaiter, SharedState, SharedWrites,
    StateError, SwapOutcome, swap_with_retry,
};
use bongos_project_repo_model::authority::{
    EngineId, RecordKey, RecordKind, RetryPolicy, UnixSeconds, age_ago,
};
use bongos_work_model::{Landed, ResultKind, ResultState, TaskResult};
use gpui::{BackgroundExecutor, Task};
use serde::{Deserialize, Serialize};

use crate::dispatcher::{NOTHING_READY, held_task};

/// The authority a lanes host hands its dispatcher: the project's system (whose
/// [`AuthoritySystem::shared`] decides how claims are written) and the retry policy of its swaps.
#[derive(Clone)]
pub struct LanesAuthority {
    pub system: Arc<dyn AuthoritySystem>,
    pub retry: RetryPolicy,
}

/// What a store that lives on a project's remote authority needs of it: this engine's id, the
/// shared state it writes with compare-and-swap, and the retry policy of its swaps.
#[derive(Clone)]
pub struct RemoteAuthority {
    pub engine: EngineId,
    pub state: Arc<dyn SharedState>,
    pub retry: RetryPolicy,
}

impl LanesAuthority {
    /// The remote side of this authority; `None` when it writes shared state in the project's
    /// own transaction ([`SharedWrites::InTransaction`]).
    pub fn remote(&self) -> Option<RemoteAuthority> {
        match self.system.shared() {
            SharedWrites::InTransaction => None,
            SharedWrites::Remote(state) => Some(RemoteAuthority {
                engine: self.system.engine_id().clone(),
                state,
                retry: self.retry,
            }),
        }
    }
}

/// The body of a task ref: the task's owner record on the remote. The owner is a lane of an
/// engine (`engine` and `lane`); a lane name alone is not an owner, since two engines may each
/// have a lane of that name. A record with no lane has no owner: its engine released the claim
/// and kept the task's `state` (prepared, stopped or halted), `prepared_commit` and `finished`
/// leaves, so the lane that takes it next goes on from that work instead of doing it again; a
/// record kept done is taken by no lane while it waits to merge.
///
/// Every field may be absent, so a record written before a field existed still reads: one that
/// names a lane but no engine is owned by that lane of an engine that is not known.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskClaim {
    /// The engine whose lane owns the task; `None` with a lane for a record that predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<EngineId>,
    /// The owning lane; `None` when nobody owns the task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<LaneId>,
    /// Where the owning lane's jobs run (its engine id or a runner label).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_on: Option<String>,
    /// The owner's state of the task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<OwnerState>,
    /// The commit the task's prepared work is at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepared_commit: Option<String>,
    /// The leaf tasks under the task that its owners' jobs finished, so the lane that takes the
    /// task next does not do them again. Ignored once the task's definition changed since
    /// ([`marker_holds`]). Kept through every take-over.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub finished: BTreeSet<String>,
    /// The hosted run whose lane took the claim; `None` for a claim taken outside a hosted run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<HostedRun>,
    /// What the hosted runs that gave the task back left for the next run: their tries on the
    /// task's tree and how the last one ended. Kept through a hosted lane's take-over; a person's
    /// take-over or release, or a release with no note to write, clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<HostedNote>,
    /// The todo names each of the `finished` leaves had when its work finished, by leaf, so a
    /// leaf whose todos changed since no longer counts as finished ([`marker_holds`]). A leaf
    /// missing here (a record written before this field) is not checked.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub finished_todos: BTreeMap<String, Vec<String>>,
    /// The task's result as last published ([`publish_result`]), so an engine with no work store
    /// of its own (a hosted dispatcher on a fresh runner) sees the pull request a task waits on.
    /// Kept through every take-over and release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<ClaimResult>,
    /// Who released the task, when, and why, for a release a person or job made; kept through
    /// take-overs, so the hosted row still shows it while a lane works the task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released: Option<ActedBy>,
    /// The fix item whose run works on the task's branch while the task is kept halted and held
    /// by it ([`take_for_heal`]); no lane of any engine takes the task meanwhile
    /// ([`Skip::Healing`]). Cleared by the fix's end ([`end_heal`]) or a person's release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub healer: Option<Healer>,
    /// Where a fix that ended on the task's branch handed the task back to its own run
    /// ([`HealEnd::HandBack`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hand_back: Option<HandBack>,
}

/// The fix run that owns a task's branch: the item (`<queue>#<seq>`), its run, the branch tip it
/// started from and when it took the branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Healer {
    pub item: String,
    pub run: String,
    pub tip: String,
    pub at: UnixSeconds,
}

/// What a fix that ended on a task's branch left for the task's next run: the item, the node the
/// run starts at (`None`: from its start) and whether the base's wait was spent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandBack {
    pub item: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub base_spent: bool,
}

/// How a fix run on a task's branch ended, for [`end_heal`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HealEnd {
    /// The fix pushed: the task is released to its own run, tries kept, with `hand_back`
    /// naming where it goes on.
    HandBack {
        node: Option<String>,
        base_spent: bool,
    },
    /// The fix's result was discarded: the task is released to its own run from its start, tries
    /// kept.
    Release,
    /// The fix failed: the task stays kept halted and held by the item for its next attempt.
    Keep,
}

/// A task's result on its remote record: its kind, address and state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimResult {
    pub kind: ResultKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<ResultState>,
    /// Where the task's work landed on its group's branch, so a group's finish guard on another
    /// machine sees it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed: Option<Landed>,
}

impl ClaimResult {
    /// The part of `result` a remote record carries.
    pub fn of(result: &TaskResult) -> Self {
        Self {
            kind: result.kind,
            url: result.url.clone(),
            state: result.state,
            landed: result.landed(),
        }
    }

    /// The task result this record stands for.
    pub fn task_result(&self) -> TaskResult {
        let mut result = TaskResult {
            kind: self.kind,
            url: self.url.clone(),
            state: self.state,
            urls: Vec::new(),
            extra: Default::default(),
        };
        result.set_landed(self.landed.clone());
        result
    }
}

/// The results the task records of `records` carry, by task id.
pub fn record_results<'a>(
    records: impl IntoIterator<Item = (&'a RecordKey, &'a str)>,
) -> BTreeMap<String, TaskResult> {
    records
        .into_iter()
        .filter_map(|(key, body)| {
            let RecordKey::Task(id) = key else {
                return None;
            };
            let claim = toml::from_str::<TaskClaim>(body).ok()?;
            Some((id.clone(), claim.result?.task_result()))
        })
        .collect()
}

/// The held tasks the task-graph section of the Lanes view marks: each task's name and the owner
/// of its ref, read from the view published for each project
/// ([`crate::github_host::HostedViews`]).
pub struct HeldTasks;

impl HeldTasks {
    /// The tasks held in `project`; empty when its view was never published.
    pub fn get(project: &str, cx: &gpui::App) -> Vec<(String, TaskClaim)> {
        crate::github_host::HostedViews::of(project, cx)
            .map(|view| view.held.clone())
            .unwrap_or_default()
    }

    /// The tasks held in every project, one project after another.
    pub fn held_all(cx: &gpui::App) -> Vec<(String, TaskClaim)> {
        cx.try_global::<crate::github_host::HostedViews>()
            .map(|views| {
                views
                    .0
                    .values()
                    .flat_map(|view| view.held.clone())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// The last progress each hosted lane published in its lane ref, which gives the Lanes view's
/// phase and branch rows and the Runs panel's branch links, read per project like [`HeldTasks`].
pub struct HostedLaneProgress;

impl HostedLaneProgress {
    /// The progress of `project`'s lanes; empty when its view was never published.
    pub fn get(project: &str, cx: &gpui::App) -> Vec<(LaneId, Progress)> {
        crate::github_host::HostedViews::of(project, cx)
            .map(|view| view.progress.clone())
            .unwrap_or_default()
    }
}

/// Who owns a task on the remote: a lane of an engine. The same lane name on two engines is two
/// owners. `engine` is `None` only for a record written before the engine was recorded.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClaimOwner {
    pub engine: Option<EngineId>,
    pub lane: LaneId,
}

impl TaskClaim {
    /// The record `lane` of `engine` writes to take a task.
    pub fn owned(engine: &EngineId, lane: &LaneId) -> Self {
        Self {
            engine: Some(engine.clone()),
            lane: Some(lane.clone()),
            ..Self::default()
        }
    }

    /// The record of a task released with `kept`: no owner, the state and commit kept.
    pub fn released(kept: &KeptState) -> Self {
        Self {
            state: Some(kept.state),
            prepared_commit: kept.prepared_commit.clone(),
            finished: kept.finished.clone(),
            finished_todos: kept.finished_todos.clone(),
            ..Self::default()
        }
    }

    /// The record a release leaves: no owner, with what is `kept` and the `note`; `None` (the
    /// record is deleted) when there is neither.
    pub fn released_with(kept: Option<&KeptState>, note: Option<&HostedNote>) -> Option<Self> {
        if kept.is_none() && note.is_none() {
            return None;
        }
        Some(Self {
            note: note.cloned(),
            ..kept.map(Self::released).unwrap_or_default()
        })
    }

    /// `released` (`None`: the record is deleted) with the `result` of the record it replaces, so
    /// a release never drops a published result: a record with nothing but the result stays.
    pub fn keeping_result(released: Option<Self>, result: Option<&ClaimResult>) -> Option<Self> {
        let Some(result) = result else {
            return released;
        };
        Some(Self {
            result: Some(result.clone()),
            ..released.unwrap_or_default()
        })
    }

    /// Who owns the task; `None` when the record names no lane.
    pub fn owner(&self) -> Option<ClaimOwner> {
        Some(ClaimOwner {
            engine: self.engine.clone(),
            lane: self.lane.clone()?,
        })
    }

    /// Whether `lane` of `engine` owns the task (never for a record of an unknown engine).
    pub fn owned_by(&self, engine: &EngineId, lane: &LaneId) -> bool {
        self.engine.as_ref() == Some(engine) && self.lane.as_ref() == Some(lane)
    }

    /// The work a lane that takes this ownerless record goes on from: its state when it is
    /// prepared, stopped, halted or done, with the leaves finished. `None` for an owned record or
    /// one with nothing kept.
    pub fn kept(&self) -> Option<KeptState> {
        if self.lane.is_some() {
            return None;
        }
        let state = self.state?;
        KeptState::keeps(state).then(|| KeptState {
            state,
            prepared_commit: self.prepared_commit.clone(),
            finished: self.finished.clone(),
            finished_todos: self.finished_todos.clone(),
        })
    }

    /// [`Self::kept`], read against `current`, the leaves under the task in its definition now
    /// (`None` when they are not known): a marker that no longer holds ([`marker_holds`]) is
    /// ignored, so a record released done is an ordinary released record (nothing kept) and any
    /// other keeps its state without finished leaves.
    pub fn kept_against(&self, current: Option<&LeavesNow>) -> Option<KeptState> {
        let mut kept = self.kept()?;
        if kept.marker_holds(current) {
            return Some(kept);
        }
        if kept.state == OwnerState::Done {
            return None;
        }
        kept.finished.clear();
        kept.finished_todos.clear();
        Some(kept)
    }

    /// Whether the record was released with all its work finished, by a marker that still holds
    /// against `current` (see [`Self::kept_against`]): no lane takes it, it waits to merge.
    pub fn released_done(&self, current: Option<&LeavesNow>) -> bool {
        self.kept_against(current)
            .is_some_and(|kept| kept.state == OwnerState::Done)
    }

    /// The finished leaves of this record (and their todos) while its marker holds against
    /// `current`; none once it no longer holds.
    pub fn finished_against(&self, current: Option<&LeavesNow>) -> FinishedLeaves {
        let state = self.state.unwrap_or(OwnerState::Active);
        if marker_holds(state, &self.finished, &self.finished_todos, current) {
            (self.finished.clone(), self.finished_todos.clone())
        } else {
            (BTreeSet::new(), BTreeMap::new())
        }
    }
}

/// A leaf under a task as the task's definition shows it now, which a marker of finished leaves
/// is read against.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeafNow {
    /// The names of its todos, in order.
    pub todos: Vec<String>,
    /// Opened again after its work was done ([`bongos_lanes_model::PickTask::reopened`]).
    pub reopened: bool,
}

/// The leaves under a task now, by name.
pub type LeavesNow = BTreeMap<String, LeafNow>;

/// Leaves finished under a task, by name, with the todo names each had when its work finished.
pub type FinishedLeaves = (BTreeSet<String>, BTreeMap<String, Vec<String>>);

/// Whether a marker of `finished` leaves (with `todos`, the todo names each had when its work
/// finished) on a record kept `state` still holds against `current`, the leaves under the task
/// in its definition now: every leaf it names is still there, none was opened again, none has
/// other todos than it had, and for work released done, no leaf was added. With `current`
/// unknown (`None`) it holds.
pub fn marker_holds(
    state: OwnerState,
    finished: &BTreeSet<String>,
    todos: &BTreeMap<String, Vec<String>>,
    current: Option<&LeavesNow>,
) -> bool {
    let Some(current) = current else {
        return true;
    };
    // A todo reopened without having started does not show as reopened here (see the module
    // documentation): such a marker holds until the task ends or a person takes the task over.
    let unchanged = |leaf: &String| {
        current
            .get(leaf)
            .is_some_and(|now| !now.reopened && todos.get(leaf).is_none_or(|was| *was == now.todos))
    };
    finished.iter().all(unchanged)
        && (state != OwnerState::Done || current.keys().all(|leaf| finished.contains(leaf)))
}

/// The leaves under `task` in `graph` as it shows them; `None` when the graph does not have the
/// task.
pub fn leaves_now(graph: &PickGraph, task: &TaskId) -> Option<LeavesNow> {
    graph.task(task)?;
    Some(
        graph
            .leaves_under(task)
            .iter()
            .map(|leaf| {
                let now = LeafNow {
                    todos: leaf.todos.clone(),
                    reopened: leaf.reopened(),
                };
                (leaf.id.0.clone(), now)
            })
            .collect(),
    )
}

/// The leaves under `task` that `graph` shows finished, by name, with the todo names of each.
pub fn finished_leaves(graph: Option<&PickGraph>, task: &TaskId) -> FinishedLeaves {
    let mut leaves = BTreeSet::new();
    let mut todos = BTreeMap::new();
    if let Some(graph) = graph {
        for leaf in graph.leaves_under(task) {
            if leaf.is_finished() {
                leaves.insert(leaf.id.0.clone());
                todos.insert(leaf.id.0.clone(), leaf.todos.clone());
            }
        }
    }
    (leaves, todos)
}

/// The task state a released claim leaves on the remote, for the lane that takes the task next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptState {
    pub state: OwnerState,
    pub prepared_commit: Option<String>,
    /// The leaves under the task its owners' jobs finished (every leaf for done work).
    pub finished: BTreeSet<String>,
    /// The todo names each finished leaf had when its work finished, by leaf.
    pub finished_todos: BTreeMap<String, Vec<String>>,
}

impl KeptState {
    /// Whether a released task in `state` keeps its record: prepared, stopped and halted work
    /// is taken over, and done work stays marked until it merges; any other was never started
    /// or is in no state to go on from, and its record is deleted.
    pub fn keeps(state: OwnerState) -> bool {
        matches!(
            state,
            OwnerState::Prepared | OwnerState::Stopped | OwnerState::Halted | OwnerState::Done
        )
    }

    /// What a release of a task whose owner record is `owner` keeps, if anything, with
    /// `finished`, the leaves under the task this engine knows finished, and the todo names
    /// each had.
    pub fn of_owner(
        owner: Option<&OwnerRecord>,
        (finished, finished_todos): FinishedLeaves,
    ) -> Option<Self> {
        let owner = owner?;
        Self::keeps(owner.state).then(|| Self {
            state: owner.state,
            prepared_commit: owner.prepared_commit.clone(),
            finished,
            finished_todos,
        })
    }

    /// What a release of `task`, whose owner record is `owner`, keeps, by the leaves `graph`
    /// shows finished. Done work is marked only when the graph shows every leaf finished
    /// ([`task_ended`]); a done owner the graph does not bear out keeps nothing.
    pub fn at_release(
        owner: Option<&OwnerRecord>,
        graph: Option<&PickGraph>,
        task: &TaskId,
    ) -> Option<Self> {
        if owner.is_some_and(|owner| owner.state == OwnerState::Done)
            && !graph.is_some_and(|graph| task_ended(graph, task))
        {
            return None;
        }
        Self::of_owner(owner, finished_leaves(graph, task))
    }

    /// Whether the marker of finished leaves this keeps still holds against `current`
    /// ([`marker_holds`]).
    pub fn marker_holds(&self, current: Option<&LeavesNow>) -> bool {
        marker_holds(self.state, &self.finished, &self.finished_todos, current)
    }

    /// The owner record this engine's store gets for a task `lane` took over with this state:
    /// prepared work names no lane (the picker gives it to a lane as it does any prepared
    /// task); stopped or halted work goes to `lane`.
    pub fn owner_record(&self, lane: &LaneId, now: &str) -> OwnerRecord {
        OwnerRecord {
            lane: (self.state != OwnerState::Prepared).then(|| lane.clone()),
            state: self.state,
            since: now.to_string(),
            by: Author::Lane(lane.clone()),
            reason: Some(TAKEN_OVER.to_string()),
            prepared_commit: self.prepared_commit.clone(),
            refreshed: false,
        }
    }
}

/// The reason of an owner record taken over from a released claim.
pub const TAKEN_OVER: &str = "taken over from a released claim";

/// The notes this process writes when it releases a claim, by engine and task: what a hosted run
/// that gives its task back leaves for the next run ([`HostedNote`]). Empty unless a hosted run
/// set one, so a release on a developer's machine writes no note and clears any it finds.
/// [`release`] writes the note set for its engine and task and forgets it once written.
pub struct ClaimNotes;

static CLAIM_NOTES: Mutex<BTreeMap<(EngineId, TaskId), HostedNote>> = Mutex::new(BTreeMap::new());

fn claim_notes() -> MutexGuard<'static, BTreeMap<(EngineId, TaskId), HostedNote>> {
    CLAIM_NOTES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Reads the tree a task's work is at once it was pushed ([`ClaimClass::tree`]).
pub type TreeOf =
    Arc<dyn Fn() -> futures::future::BoxFuture<'static, Option<String>> + Send + Sync>;

/// How a hosted run ended for a task it gives back, set before the release that writes the note
/// ([`ClaimNotes::set_class`]): the note is computed at the release, from the note the task's
/// record holds then (in the same compare-and-swap) and the tree the work is at once pushed.
#[derive(Clone)]
pub struct ClaimClass {
    pub end: RunEnd,
    /// The tree of the task's pushed work, read when the release is made (after the push);
    /// `None` keeps the tree the record's note names.
    pub tree: TreeOf,
    /// `timing.max_attempts`: a note that reaches it keeps the task halted.
    pub max_attempts: u32,
    /// `timing.max_limit_ends`: a note with as many progressed time-limit ends keeps the task
    /// halted.
    pub max_limit_ends: u32,
    /// `timing.max_give_backs`: a note with as many workflow give-backs in a row keeps the task
    /// halted.
    pub max_give_backs: u32,
}

impl std::fmt::Debug for ClaimClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaimClass")
            .field("end", &self.end)
            .field("max_attempts", &self.max_attempts)
            .field("max_limit_ends", &self.max_limit_ends)
            .field("max_give_backs", &self.max_give_backs)
            .finish_non_exhaustive()
    }
}

static CLAIM_CLASSES: Mutex<BTreeMap<(EngineId, TaskId), ClaimClass>> = Mutex::new(BTreeMap::new());

fn claim_classes() -> MutexGuard<'static, BTreeMap<(EngineId, TaskId), ClaimClass>> {
    CLAIM_CLASSES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The `usage_ends` of the note each lane's last release with a class wrote, when that class
/// was a usage limit with no reset time ([`ClaimNotes::released_usage_ends`]).
static CLAIM_RELEASED: Mutex<BTreeMap<(EngineId, LaneId), u32>> = Mutex::new(BTreeMap::new());

fn claim_released() -> MutexGuard<'static, BTreeMap<(EngineId, LaneId), u32>> {
    CLAIM_RELEASED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

static CLAIM_HOLDS: Mutex<BTreeMap<(EngineId, TaskId), String>> = Mutex::new(BTreeMap::new());

fn claim_holds() -> MutexGuard<'static, BTreeMap<(EngineId, TaskId), String>> {
    CLAIM_HOLDS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl ClaimNotes {
    /// Sets the fix-queue item that holds `task` once released: with no note or class set, the
    /// next release of `engine`'s claim on it writes the record's own note (read in the same
    /// swap) naming `item` as its holder, with the stop ended as a queued fix.
    pub fn set_held_by(engine: &EngineId, task: &TaskId, item: String) {
        claim_holds().insert((engine.clone(), task.clone()), item);
    }

    /// The item set to hold `engine`'s release of `task`, if any.
    pub fn held_by(engine: &EngineId, task: &TaskId) -> Option<String> {
        claim_holds().get(&(engine.clone(), task.clone())).cloned()
    }

    /// Forgets the item set to hold `engine`'s release of `task`.
    pub fn clear_held_by(engine: &EngineId, task: &TaskId) {
        claim_holds().remove(&(engine.clone(), task.clone()));
    }

    /// Sets how the run ended for `task`: the next release of `engine`'s claim on it writes the
    /// note [`bongos_hosted_model::note::after`] gives from the record's note, `class.end` and the pushed tree.
    pub fn set_class(engine: &EngineId, task: &TaskId, class: ClaimClass) {
        claim_classes().insert((engine.clone(), task.clone()), class);
    }

    /// The class set for `engine`'s release of `task`, if any.
    pub fn class(engine: &EngineId, task: &TaskId) -> Option<ClaimClass> {
        claim_classes()
            .get(&(engine.clone(), task.clone()))
            .cloned()
    }

    /// Forgets the class set for `engine`'s release of `task`.
    pub fn clear_class(engine: &EngineId, task: &TaskId) {
        claim_classes().remove(&(engine.clone(), task.clone()));
    }

    /// Writes `note` when `engine` next releases its claim on `task`.
    pub fn set(engine: &EngineId, task: &TaskId, note: HostedNote) {
        claim_notes().insert((engine.clone(), task.clone()), note);
    }

    /// Forgets the note for `engine`'s release of `task`.
    pub fn clear(engine: &EngineId, task: &TaskId) {
        claim_notes().remove(&(engine.clone(), task.clone()));
    }

    /// The note `engine` writes when it releases `task`, if one was set.
    pub fn note(engine: &EngineId, task: &TaskId) -> Option<HostedNote> {
        claim_notes().get(&(engine.clone(), task.clone())).cloned()
    }

    /// The `usage_ends` of the note `engine`'s `lane` last wrote releasing a claim with a class
    /// set for a usage limit with no reset time (that end counted), when its last release with a
    /// class was one: the job's give-back, which then finds the claim gone, pauses by it.
    pub fn released_usage_ends(engine: &EngineId, lane: &LaneId) -> Option<u32> {
        claim_released()
            .get(&(engine.clone(), lane.clone()))
            .copied()
    }

    /// Forgets the note once it was written, unless another was set meanwhile.
    fn written(engine: &EngineId, task: &TaskId, note: &HostedNote) {
        let mut notes = claim_notes();
        let key = (engine.clone(), task.clone());
        if notes.get(&key) == Some(note) {
            notes.remove(&key);
        }
    }

    /// Holds the notes for one test: tests that set notes take turns, and each starts and ends
    /// with no note set.
    #[cfg(any(test, feature = "test-support"))]
    pub fn scoped() -> ClaimNotesScope {
        static TURN: Mutex<()> = Mutex::new(());
        let turn = TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        claim_notes().clear();
        claim_classes().clear();
        claim_holds().clear();
        claim_released().clear();
        ClaimNotesScope { _turn: turn }
    }
}

/// One test's hold on [`ClaimNotes`]; dropping it forgets every note.
#[cfg(any(test, feature = "test-support"))]
pub struct ClaimNotesScope {
    _turn: MutexGuard<'static, ()>,
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for ClaimNotesScope {
    fn drop(&mut self) {
        claim_notes().clear();
        claim_classes().clear();
        claim_released().clear();
    }
}

/// Whether an engine with `runner` (its runner label, `None` on a person's PC) and `run` (the
/// hosted run it works in) adopts `claim`, which it owns, as its own: always, but on a hosted
/// engine with a run identity only when that run took it.
fn adopts(runner: Option<&str>, run: Option<&HostedRun>, claim: &TaskClaim) -> bool {
    adopts_run(runner, run, claim.run.as_ref())
}

/// [`adopts`], for a record taken by the hosted run `taken_by` (`None`: outside a hosted run).
fn adopts_run(runner: Option<&str>, run: Option<&HostedRun>, taken_by: Option<&HostedRun>) -> bool {
    match run {
        Some(run) if runner.is_some() => taken_by == Some(run),
        _ => true,
    }
}

/// The body of a lane ref: the task the lane holds, or, with `work_ahead`, the leaf it works
/// ahead of its parent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneClaim {
    pub task: TaskId,
    /// The lane works the leaf `task` ahead of its parent: it holds the leaf's work-ahead record
    /// ([`RecordKey::WorkAhead`]), not a task record. `false` in a record written before it
    /// existed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub work_ahead: bool,
    /// Where the lane's jobs run (its engine id or a runner label).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_on: Option<String>,
    /// How far the lane's run has come, written by the lane's own engine about every
    /// `progress_seconds` while it works; absent in a record written before it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<Progress>,
}

impl LaneClaim {
    /// Whether the ref holds the task record of `task` (a lane working `task` ahead of its
    /// parent holds no task record).
    pub fn holds_task(&self, task: &TaskId) -> bool {
        !self.work_ahead && &self.task == task
    }

    /// Whether the ref holds the work-ahead record of the leaf `child`.
    pub fn holds_work_ahead(&self, child: &TaskId) -> bool {
        self.work_ahead && &self.task == child
    }
}

/// What one lane asks to claim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimRequest {
    /// This machine's engine.
    pub engine: EngineId,
    pub lane: LaneId,
    /// The tasks the lane may take, best first.
    pub candidates: Vec<TaskId>,
    /// Where the lane's jobs run, written into both refs.
    pub runs_on: Option<String>,
    /// The lane holds no task in the store, so a task its lane ref still names (another than
    /// the one taken) is a leftover: the swap that takes a task also deletes that task's ref,
    /// when it still names this lane at the version read.
    pub replaces_previous: bool,
    /// When the claim is asked, so the last ledger write of a holder shows as an age; `None`
    /// when this engine's clock cannot be read, and then no age is shown.
    pub at: Option<UnixSeconds>,
    /// This engine's runner label; `None` on a machine that is not a hosted runner (a person's
    /// PC). A hosted engine leaves halted work to a person, keeps the note of work it takes over,
    /// and adopts a claim it holds only when its own run took it.
    pub runner: Option<String>,
    /// The hosted run this claim is asked from, written into the task's ref.
    pub run: Option<HostedRun>,
    /// The leaves under each candidate in its definition now, by name, which a released
    /// record's finished leaves are read against ([`marker_holds`]); a candidate missing here
    /// has its marker trusted.
    pub leaves: BTreeMap<TaskId, LeavesNow>,
    /// What a release of each task whose owner this engine has as done on the lane would keep:
    /// a leftover previous task among them that the swap replaces keeps its done record instead
    /// of being deleted.
    pub previous_kept: BTreeMap<TaskId, KeptState>,
    /// The task a person gave this lane (`lanes: adopt` wrote its owner record here): a person's
    /// take-over at a PC, which takes the task even when it was released done, keeping its
    /// finished leaves. Ignored on a hosted engine; an automatic pick sets none.
    pub by_person: Option<TaskId>,
}

impl ClaimRequest {
    /// The ref of the requesting lane.
    pub fn lane_key(&self) -> RecordKey {
        lane_key(&self.engine, &self.lane)
    }

    fn owns(&self, claim: &TaskClaim) -> bool {
        claim.owned_by(&self.engine, &self.lane)
    }

    fn hosted(&self) -> bool {
        self.runner.is_some()
    }

    /// Whether a person at a PC gave `task` to this lane ([`Self::by_person`]).
    fn person_takes(&self, task: &TaskId) -> bool {
        !self.hosted() && self.by_person.as_ref() == Some(task)
    }

    /// Whether this lane adopts `claim`, which it owns, as its own: always, but on a hosted
    /// engine with a run identity only when that run took it.
    fn adopts(&self, claim: &TaskClaim) -> bool {
        adopts(self.runner.as_deref(), self.run.as_ref(), claim)
    }

    /// The note a take-over by this lane keeps from `claim`: a hosted lane keeps it, a
    /// person's lane clears it.
    fn kept_note(&self, claim: &TaskClaim) -> Option<HostedNote> {
        self.hosted().then(|| claim.note.clone()).flatten()
    }

    /// What a take-over of `task` by this lane goes on from in `claim`, the marker read against
    /// the candidate's leaves now.
    fn kept_of(&self, task: &TaskId, claim: &TaskClaim) -> Option<KeptState> {
        claim.kept_against(self.leaves.get(task))
    }

    /// The finished leaves (with their todos) a take-over of `task` keeps from `claim`, by any
    /// lane: those of a marker that still holds.
    fn kept_finished(&self, task: &TaskId, claim: &TaskClaim) -> FinishedLeaves {
        claim.finished_against(self.leaves.get(task))
    }

    /// The task the lane's ref names in `fresh`, when the request replaces it.
    fn previous(&self, fresh: &Fresh) -> Option<TaskId> {
        if !self.replaces_previous {
            return None;
        }
        fresh
            .get(&self.lane_key())
            .and_then(|record| toml::from_str::<LaneClaim>(&record.body).ok())
            .filter(|claim| !claim.work_ahead)
            .map(|claim| claim.task)
    }

    /// The leaf the lane's ref names in `fresh` as worked ahead, when the request replaces the
    /// lane's previous claim: the swap that takes a task frees that leaf's work-ahead record.
    fn previous_work_ahead(&self, fresh: &Fresh) -> Option<TaskId> {
        if !self.replaces_previous {
            return None;
        }
        fresh
            .get(&self.lane_key())
            .and_then(|record| toml::from_str::<LaneClaim>(&record.body).ok())
            .filter(|claim| claim.work_ahead)
            .map(|claim| claim.task)
    }
}

/// The claims the lanes of `state` hold, by task and lane, as the picker decides who holds a
/// task: an active or halted owner holds it for its lane, and a stopped or ahead owner for its
/// lane while that lane exists (`lane_exists`; any lane may take it from a lane that does not).
/// A done owner, a prepared one (it names no lane) and a task without an owner hold nothing.
/// A lane whose job a pick extension assigned on a task also holds that task while the job is
/// its own. Under a remote authority the remote claims of this engine are released down to
/// these.
pub fn held_claims(
    state: &LanesState,
    lane_exists: impl Fn(&LaneId) -> bool,
) -> BTreeSet<(TaskId, LaneId)> {
    let owned = state.owners.iter().filter_map(|(task, owner)| {
        let lane = owner.lane.as_ref()?;
        let holds = match owner.state {
            OwnerState::Active | OwnerState::Halted => true,
            OwnerState::Stopped | OwnerState::Ahead => lane_exists(lane),
            OwnerState::Prepared | OwnerState::Done => false,
        };
        holds.then(|| (task.clone(), lane.clone()))
    });
    let extension_jobs = state.lanes.iter().filter_map(|(lane, record)| {
        let job = record.job.as_ref().filter(|job| job.extension.is_some())?;
        match &job.subject {
            RunSubject::Task(task) => Some((task.clone(), lane.clone())),
            RunSubject::Other(_) => None,
        }
    });
    owned.chain(extension_jobs).collect()
}

/// The ref of `lane` on `engine`.
pub fn lane_key(engine: &EngineId, lane: &LaneId) -> RecordKey {
    RecordKey::Lane {
        engine: engine.clone(),
        lane: lane.to_string(),
    }
}

/// The ref of `task`, or why it cannot have one.
pub fn task_key(task: &TaskId) -> Result<RecordKey, String> {
    RecordKey::Task(task.0.clone())
        .validated()
        .map_err(|error| error.to_string())
}

/// Why a candidate was not taken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Skip {
    /// Another lane holds it: the task's owner names that lane and the lane's ref names the task
    /// (or the lane's ref was not read, which counts as held). `engine` is `None` for a record
    /// that names no engine; it is held all the same.
    Owned {
        engine: Option<EngineId>,
        lane: LaneId,
    },
    /// The owner names a lane whose ref is gone or holds another task. Shown, never retaken;
    /// breaking it is a person's call.
    Retained { engine: EngineId, lane: LaneId },
    /// The task was released halted; a hosted engine leaves it for a person to take over at a
    /// PC.
    Halted,
    /// The task was released with all its work finished; it waits to merge and no lane of any
    /// engine takes it again.
    Done,
    /// A fix item's run works on the task's branch ([`TaskClaim::healer`]); no lane of any engine
    /// takes it until the fix ends.
    Healing { item: String },
    /// The task has no ref name, or its ref cannot be read; it is left alone.
    Unreadable(String),
}

/// How a task released with all its work finished is shown.
pub const DONE_TEXT: &str = "finished, waiting to merge";

/// One candidate not taken, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skipped {
    pub task: TaskId,
    pub skip: Skip,
    /// When the holder's engine last wrote its ledger, as a person reads it ("engine desk, wrote
    /// 40m ago"); [`claim`] fills it for a candidate a lane holds.
    pub written: Option<String>,
}

impl Skipped {
    fn new(task: &TaskId, skip: Skip) -> Self {
        Self {
            task: task.clone(),
            skip,
            written: None,
        }
    }

    /// The engine whose lane holds the candidate, when a lane holds it.
    pub fn holder(&self) -> Option<&EngineId> {
        match &self.skip {
            Skip::Owned { engine, .. } => engine.as_ref(),
            Skip::Retained { engine, .. } => Some(engine),
            Skip::Halted | Skip::Done | Skip::Healing { .. } | Skip::Unreadable(_) => None,
        }
    }

    /// What a lane that leaves it waits on: a candidate a lane holds is held; one that cannot be
    /// claimed is not, nobody holding it.
    pub fn wait_reason(&self) -> WaitReason {
        match self.skip {
            Skip::Owned { .. } | Skip::Retained { .. } => WaitReason::Held {
                reason: self.text(),
            },
            Skip::Halted | Skip::Done | Skip::Healing { .. } | Skip::Unreadable(_) => {
                WaitReason::Other(self.text())
            }
        }
    }

    /// The sentence a lane shows for it.
    pub fn text(&self) -> String {
        let written = self
            .written
            .as_ref()
            .map(|written| format!(" ({written})"))
            .unwrap_or_default();
        match &self.skip {
            Skip::Owned {
                engine: Some(engine),
                lane,
            } => {
                format!("{} is claimed by {lane} on {engine}{written}", self.task)
            }
            Skip::Owned { engine: None, lane } => format!(
                "{} is claimed by {lane} on an engine its record does not name{written}",
                self.task
            ),
            Skip::Retained { engine, lane } => format!(
                "{} keeps the claim of {lane} on {engine}{written}, which no longer holds it; breaking it is a person's call",
                self.task
            ),
            Skip::Halted => format!(
                "{} was released halted; a person takes it over at a PC",
                self.task
            ),
            Skip::Done => format!("{} is {DONE_TEXT}", self.task),
            Skip::Healing { item } => {
                format!("{} is being fixed on its branch by {item}", self.task)
            }
            Skip::Unreadable(why) => format!("{} cannot be claimed: {why}", self.task),
        }
    }
}

/// When `holder` last wrote its ledger ref by `writes` (what [`SharedState::ledger_writes`]
/// answered), told at `at`: "this PC, wrote 2m ago" for the engine `this`, "engine desk, wrote
/// 40m ago" for another; with no time now (`at` is `None`), "last write unknown".
pub fn holder_written(
    holder: &EngineId,
    this: &EngineId,
    writes: &Result<Vec<(EngineId, Option<UnixSeconds>)>, StateError>,
    at: Option<UnixSeconds>,
) -> String {
    let who = if holder == this {
        "this PC".to_string()
    } else {
        format!("engine {holder}")
    };
    let found = writes
        .as_ref()
        .map(|writes| writes.iter().find(|(engine, _)| engine == holder));
    match (found, at) {
        (Ok(Some((_, Some(then)))), Some(at)) => format!("{who}, wrote {}", age_ago(at, *then)),
        (Ok(None), _) => format!("{who}, no ledger write seen"),
        (Ok(Some(_)) | Err(_), _) => format!("{who}, last write unknown"),
    }
}

/// What [`decide`] chose from one fresh read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decided {
    /// Swap the task's ref and the lane's ref to take `task`.
    Take(TaskId),
    /// The remote already says the lane holds `task` (a swap that won before its cache write
    /// was lost); nothing to write.
    Adopt(TaskId),
    /// No candidate can be taken.
    Nothing(Vec<Skipped>),
}

/// What a claim came to, and so what the lane does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClaimOutcome {
    /// The lane holds `task` on the remote: the swap won (`adopted` false) or the remote already
    /// named the lane (`adopted` true). The dispatcher writes its cache and starts the job.
    /// `taken_over` is the state a released claim left on the task (prepared, stopped or
    /// halted, with its prepared commit), which the lane goes on from.
    Claimed {
        task: TaskId,
        adopted: bool,
        taken_over: Option<KeptState>,
    },
    /// Nothing was taken; the lane stays idle with `reason`. `skipped` lists every candidate
    /// passed over, from the last read.
    Idle {
        reason: WaitReason,
        skipped: Vec<Skipped>,
    },
    /// The remote could not be reached or refused the change: nothing was started and the lane
    /// waits until the next full pass.
    Wait { error: StateError },
}

impl ClaimOutcome {
    /// The state and reason of a lane that took nothing; `None` for a claim that holds a task.
    pub fn lane_rest(&self) -> Option<(bongos_lanes_model::LaneState, WaitReason)> {
        use bongos_lanes_model::LaneState;
        match self {
            ClaimOutcome::Claimed { .. } => None,
            ClaimOutcome::Idle { reason, .. } => Some((LaneState::Idle, reason.clone())),
            ClaimOutcome::Wait { error } => Some((
                LaneState::Waiting,
                WaitReason::Environment(error.to_string()),
            )),
        }
    }
}

/// Chooses from `fresh` (a read of `keys`) what `request`'s lane writes: the first candidate
/// whose ref is absent (expected version `None`), names no owner (a released claim, taken over
/// at the version read) or already names this lane, together with the lane's own ref at the
/// version read. A candidate another lane holds, or one held by a retained claim, is skipped.
pub fn decide(
    request: &ClaimRequest,
    keys: &BTreeSet<String>,
    fresh: &Fresh,
) -> (Decision, Decided) {
    let (decision, decided, _) = decide_passing(request, keys, fresh);
    (decision, decided)
}

/// [`decide`], with the candidates passed over before the one taken or adopted (every one when
/// nothing is taken).
fn decide_passing(
    request: &ClaimRequest,
    keys: &BTreeSet<String>,
    fresh: &Fresh,
) -> (Decision, Decided, Vec<Skipped>) {
    let own = request.lane_key();
    let own_holds = |task: &TaskId| {
        fresh
            .get(&own)
            .and_then(|record| toml::from_str::<LaneClaim>(&record.body).ok())
            .is_some_and(|claim| claim.holds_task(task))
    };
    let mut skipped = Vec::new();
    for task in &request.candidates {
        let key = match task_key(task) {
            Ok(key) => key,
            Err(why) => {
                skipped.push(Skipped::new(task, Skip::Unreadable(why)));
                continue;
            }
        };
        // A claim whose records cannot be written as TOML is skipped, never written empty.
        let take = |skipped: &mut Vec<Skipped>| match claim_writes(request, task, &key, keys, fresh)
        {
            Ok(writes) => Some((Decision::Writes(writes), Decided::Take(task.clone()))),
            Err(why) => {
                skipped.push(Skipped::new(task, Skip::Unreadable(why)));
                None
            }
        };
        // A leaf another lane works ahead of its parent is that lane's: the task is not taken
        // beside it, whatever its own record says.
        if let Some(owner) = worked_ahead_by_other(request, task, keys, fresh) {
            skipped.push(Skipped::new(
                task,
                Skip::Owned {
                    engine: owner.engine,
                    lane: owner.lane,
                },
            ));
            continue;
        }
        let Some(record) = fresh.get(&key) else {
            match take(&mut skipped) {
                Some((decision, decided)) => return (decision, decided, skipped),
                None => continue,
            }
        };
        let claim = match toml::from_str::<TaskClaim>(&record.body) {
            Ok(claim) => claim,
            Err(error) => {
                skipped.push(Skipped::new(
                    task,
                    Skip::Unreadable(format!("its owner record cannot be read: {error}")),
                ));
                continue;
            }
        };
        // A fix run owns the task's branch: no lane of any engine starts the task beside it.
        if let Some(healer) = &claim.healer {
            skipped.push(Skipped::new(
                task,
                Skip::Healing {
                    item: healer.item.clone(),
                },
            ));
            continue;
        }
        // A record with no owner was released: the lane takes it over, unless its work was all
        // finished (it waits to merge, for every lane but one a person gave the task at a PC),
        // or it was halted and the lane is hosted (halted work is a person's to take over).
        let Some(owner) = claim.owner() else {
            let kept = request.kept_of(task, &claim).map(|kept| kept.state);
            if kept == Some(OwnerState::Done) && !request.person_takes(task) {
                skipped.push(Skipped::new(task, Skip::Done));
                continue;
            }
            if request.hosted() && kept == Some(OwnerState::Halted) {
                skipped.push(Skipped::new(task, Skip::Halted));
                continue;
            }
            match take(&mut skipped) {
                Some((decision, decided)) => return (decision, decided, skipped),
                None => continue,
            }
        };
        if request.owns(&claim) {
            // A hosted lane holding the claim of another run of itself leaves it to that run.
            if !request.adopts(&claim) {
                skipped.push(Skipped::new(
                    task,
                    Skip::Owned {
                        engine: Some(request.engine.clone()),
                        lane: owner.lane,
                    },
                ));
                continue;
            }
            if own_holds(task) {
                return (Decision::GiveUp, Decided::Adopt(task.clone()), skipped);
            }
            // The task names this lane but the lane's ref does not: write both again.
            match take(&mut skipped) {
                Some((decision, decided)) => return (decision, decided, skipped),
                None => continue,
            }
        }
        // An owner whose engine is not named has no lane ref to look at: it holds the task.
        let Some(engine) = owner.engine else {
            skipped.push(Skipped::new(
                task,
                Skip::Owned {
                    engine: None,
                    lane: owner.lane,
                },
            ));
            continue;
        };
        let owner_key = lane_key(&engine, &owner.lane);
        let owner_holds = fresh
            .get(&owner_key)
            .and_then(|record| toml::from_str::<LaneClaim>(&record.body).ok())
            .is_some_and(|lane| lane.holds_task(task));
        let skip = if owner_holds || !keys.contains(&owner_key.ref_name()) {
            Skip::Owned {
                engine: Some(engine),
                lane: owner.lane,
            }
        } else {
            Skip::Retained {
                engine,
                lane: owner.lane,
            }
        };
        skipped.push(Skipped::new(task, skip));
    }
    let passed = skipped.clone();
    (Decision::GiveUp, Decided::Nothing(skipped), passed)
}

/// The lane of another engine or lane that holds the work-ahead record of the leaf `task` in
/// `fresh` (when its ref was read, `keys`); `None` when the record is absent, free or this lane's
/// own.
fn worked_ahead_by_other(
    request: &ClaimRequest,
    task: &TaskId,
    keys: &BTreeSet<String>,
    fresh: &Fresh,
) -> Option<ClaimOwner> {
    let key = work_ahead_key(task).ok()?;
    if !keys.contains(&key.ref_name()) {
        return None;
    }
    let claim = toml::from_str::<WorkAheadClaim>(&fresh.get(&key)?.body).ok()?;
    let owner = claim.owner()?;
    (!claim.owned_by(&request.engine, &request.lane)).then_some(owner)
}

/// The key of the claim marker `hosted/claimed-<run id>` of the request's hosted run; `None` for
/// a claim asked outside a hosted run.
fn claimed_marker_key(request: &ClaimRequest) -> Option<RecordKey> {
    let run = request.run.as_ref()?;
    Some(RecordKey::Hosted(bongos_hosted_model::note::claimed_name(
        &run.run_id,
    )))
}

/// The two writes that give `task` (at `key`) to the request's lane, each at the version read,
/// and, when the request replaces the lane's previous task, the delete of that task's ref while
/// it still names this lane (read in `fresh`, whose keys are `keys`), so no ref is left naming a
/// lane that holds another task.
fn claim_writes(
    request: &ClaimRequest,
    task: &TaskId,
    key: &RecordKey,
    keys: &BTreeSet<String>,
    fresh: &Fresh,
) -> Result<Vec<RecordWrite>, String> {
    let mut writes = take_writes(request, task, key, fresh)?;
    // A hosted run's claim leaves its marker, kept after the claim is given back, so the
    // dispatcher counts the run as one that claimed work even when no pass saw the claim held.
    if let Some(marker) = claimed_marker_key(request) {
        writes.push(RecordWrite {
            expected: fresh.version(&marker),
            key: marker,
            body: Some(format!("task = {}\n", toml::Value::String(task.0.clone()))),
        });
    }
    if let Some(previous) = request.previous(fresh)
        && &previous != task
        && let Ok(previous_key) = task_key(&previous)
        && keys.contains(&previous_key.ref_name())
        && let Some(record) = fresh.get(&previous_key)
        && let Ok(claim) = toml::from_str::<TaskClaim>(&record.body)
        && request.owns(&claim)
    {
        // A note the previous task holds stays on it, released, for a hosted lane, and so does
        // the record of work this engine has done there; otherwise the ref is deleted.
        let kept = request.previous_kept.get(&previous);
        let released = TaskClaim::released_with(kept, request.kept_note(&claim).as_ref());
        let body = TaskClaim::keeping_result(released, claim.result.as_ref())
            .map(|released| toml::to_string(&released))
            .transpose()
            .map_err(|error| format!("its previous task's record cannot be written: {error}"))?;
        writes.push(RecordWrite {
            key: previous_key,
            expected: Some(record.version.clone()),
            body,
        });
    }
    // A leaf the lane's ref still names as worked ahead is freed in the same swap, so no
    // work-ahead record names a lane that holds a task.
    if let Some(child) = request.previous_work_ahead(fresh)
        && let Ok(key) = work_ahead_key(&child)
        && keys.contains(&key.ref_name())
        && let Some(record) = fresh.get(&key)
        && let Ok(claim) = toml::from_str::<WorkAheadClaim>(&record.body)
        && claim.owned_by(&request.engine, &request.lane)
    {
        let body = toml::to_string(&claim.released()).map_err(|error| {
            format!("its previous work-ahead record cannot be written: {error}")
        })?;
        writes.push(RecordWrite {
            key,
            expected: Some(record.version.clone()),
            body: Some(body),
        });
    }
    Ok(writes)
}

/// The writes of the task's ref and the lane's ref, or why a body cannot be written.
fn take_writes(
    request: &ClaimRequest,
    task: &TaskId,
    key: &RecordKey,
    fresh: &Fresh,
) -> Result<Vec<RecordWrite>, String> {
    let own = request.lane_key();
    // The prepared commit of work taken over stays on the record while the lane goes on, and so
    // does the note of a hosted lane, in this same swap.
    let previous = fresh
        .get(key)
        .and_then(|record| toml::from_str::<TaskClaim>(&record.body).ok());
    let note = previous.as_ref().and_then(|claim| request.kept_note(claim));
    // The finished leaves stay too, for any lane, while the marker holds.
    let (finished, finished_todos) = previous
        .as_ref()
        .map(|claim| request.kept_finished(task, claim))
        .unwrap_or_default();
    let result = previous.as_ref().and_then(|claim| claim.result.clone());
    let released = previous.as_ref().and_then(|claim| claim.released.clone());
    let prepared_commit = previous.and_then(|claim| claim.prepared_commit);
    let task_body = TaskClaim {
        runs_on: request.runs_on.clone(),
        state: Some(OwnerState::Active),
        prepared_commit,
        finished,
        finished_todos,
        run: request.run.clone(),
        note,
        result,
        released,
        ..TaskClaim::owned(&request.engine, &request.lane)
    };
    let lane_body = LaneClaim {
        task: task.clone(),
        work_ahead: false,
        runs_on: request.runs_on.clone(),
        progress: None,
    };
    let written =
        |what: &str, error: toml::ser::Error| format!("its {what} cannot be written: {error}");
    let task_text = toml::to_string(&task_body).map_err(|error| written("owner record", error))?;
    let lane_text = toml::to_string(&lane_body).map_err(|error| written("lane record", error))?;
    Ok(vec![
        RecordWrite {
            key: key.clone(),
            expected: fresh.version(key),
            body: Some(task_text),
        },
        RecordWrite {
            key: own.clone(),
            expected: fresh.version(&own),
            body: Some(lane_text),
        },
    ])
}

/// Claims the first candidate of `request` it can on `state`.
///
/// It reads the lane's ref and the candidates' refs, then also the refs of the lanes those
/// candidates' owners name, and swaps through [`swap_with_retry`]: a swap lost to another writer
/// reads again and [`decide`]s again from that read. `StateError::Contention` (another writer
/// kept winning past `policy`) leaves the lane idle with the error as its reason; any other
/// error (the remote cannot be reached, say) starts nothing and the lane waits.
pub async fn claim(
    state: Arc<dyn SharedState>,
    request: &ClaimRequest,
    policy: RetryPolicy,
    waiter: &dyn RetryWaiter,
) -> ClaimOutcome {
    claim_passing(state, request, policy, waiter).await.0
}

/// [`claim`], with the candidates its last read passed over (another lane holds them, or they
/// cannot be claimed), each with its holder's last ledger write: those before the task claimed,
/// or every one when nothing was claimed. A lane that took a later candidate leaves these to
/// their holders.
pub async fn claim_passing(
    state: Arc<dyn SharedState>,
    request: &ClaimRequest,
    policy: RetryPolicy,
    waiter: &dyn RetryWaiter,
) -> (ClaimOutcome, Vec<Skipped>) {
    if request.candidates.is_empty() {
        let idle = ClaimOutcome::Idle {
            reason: WaitReason::Other(NOTHING_READY.to_string()),
            skipped: Vec::new(),
        };
        return (idle, Vec::new());
    }
    let mut keys = vec![request.lane_key()];
    keys.extend(
        request
            .candidates
            .iter()
            .filter_map(|task| task_key(task).ok()),
    );
    let first = match state.read_fresh(&keys).await {
        Ok(first) => first,
        Err(error) => {
            let error = state_error(error);
            return (ClaimOutcome::Wait { error }, Vec::new());
        }
    };
    // The owners' lanes, so a retained claim can be told from a held one.
    let owners: Vec<RecordKey> = keys
        .iter()
        .filter_map(|key| first.get(key))
        .filter_map(|record| toml::from_str::<TaskClaim>(&record.body).ok())
        .filter_map(|claim| Some(lane_key(claim.engine.as_ref()?, claim.lane.as_ref()?)))
        .collect();
    // The task the lane's ref names, so the swap can delete a leftover claim of this lane.
    let previous = request
        .previous(&first)
        .and_then(|previous| task_key(&previous).ok());
    let previous_ahead = request
        .previous_work_ahead(&first)
        .and_then(|child| work_ahead_key(&child).ok());
    // The claim marker of a hosted run, so the swap writes it at the version read.
    let marker = claimed_marker_key(request);
    for key in owners
        .into_iter()
        .chain(previous)
        .chain(previous_ahead)
        .chain(marker)
    {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    // The work-ahead record of each candidate, in the same read as its task record, so a leaf
    // another lane already works ahead is passed over at the swap, not only at a later listing.
    for key in request
        .candidates
        .iter()
        .filter_map(|task| work_ahead_key(task).ok())
    {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    let names: BTreeSet<String> = keys.iter().map(RecordKey::ref_name).collect();

    let mut last = None;
    let mut taken_over = None;
    let mut passed = Vec::new();
    let swapped = swap_with_retry(
        state.as_ref(),
        &keys,
        |fresh| {
            let (decision, decided, skipped) = decide_passing(request, &names, fresh);
            // What a released claim left on the task taken, from the read the swap names.
            taken_over = match &decided {
                Decided::Take(task) => task_key(task)
                    .ok()
                    .and_then(|key| fresh.get(&key))
                    .and_then(|record| toml::from_str::<TaskClaim>(&record.body).ok())
                    .and_then(|claim| request.kept_of(task, &claim)),
                Decided::Adopt(_) | Decided::Nothing(_) => None,
            };
            last = Some(decided);
            passed = skipped;
            decision
        },
        policy,
        waiter,
    )
    .await;
    let passed = match &swapped {
        Ok(_) | Err(StateError::Contention { .. }) => {
            with_written(state.as_ref(), request, passed).await
        }
        Err(_) => Vec::new(),
    };
    let outcome = match (swapped, last) {
        (Ok(SwapOutcome::Written(_)), Some(Decided::Take(task))) => ClaimOutcome::Claimed {
            task,
            adopted: false,
            taken_over,
        },
        (Ok(_), Some(Decided::Adopt(task))) => ClaimOutcome::Claimed {
            task,
            adopted: true,
            taken_over: None,
        },
        (Ok(_), Some(Decided::Nothing(_))) => ClaimOutcome::Idle {
            reason: idle_reason(&passed),
            skipped: passed.clone(),
        },
        (Ok(_), _) => ClaimOutcome::Idle {
            reason: WaitReason::Other(NOTHING_READY.to_string()),
            skipped: Vec::new(),
        },
        (Err(error @ StateError::Contention { .. }), last) => ClaimOutcome::Idle {
            reason: WaitReason::Other(error.to_string()),
            skipped: match last {
                Some(Decided::Nothing(_)) => passed.clone(),
                _ => Vec::new(),
            },
        },
        (Err(error), _) => ClaimOutcome::Wait { error },
    };
    (outcome, passed)
}

/// `skipped` with when each holder's engine last wrote its ledger ref, read once from `state`
/// when a lane holds some candidate. A ledger that cannot be read is said so; it never keeps the
/// lane from going on.
async fn with_written(
    state: &dyn SharedState,
    request: &ClaimRequest,
    mut skipped: Vec<Skipped>,
) -> Vec<Skipped> {
    if skipped.iter().all(|skipped| skipped.holder().is_none()) {
        return skipped;
    }
    let writes = state.ledger_writes().await;
    for skipped in &mut skipped {
        if let Some(holder) = skipped.holder() {
            let written = holder_written(holder, &request.engine, &writes, request.at);
            skipped.written = Some(written);
        }
    }
    skipped
}

/// How the reason of a lane begins when each of several candidates was passed over.
pub const EVERY_CANDIDATE_HELD: &str = "every candidate is claimed elsewhere:";

/// The reason of a lane that took nothing: a retained claim first (a person must act), then the
/// one candidate passed over, or each of them when there were several.
fn idle_reason(skipped: &[Skipped]) -> WaitReason {
    if let Some(retained) = skipped
        .iter()
        .find(|skipped| matches!(skipped.skip, Skip::Retained { .. }))
    {
        return WaitReason::Held {
            reason: retained.text(),
        };
    }
    match skipped {
        [] => WaitReason::Other(NOTHING_READY.to_string()),
        [skipped] => WaitReason::Other(skipped.text()),
        several => {
            let texts: Vec<String> = several.iter().map(Skipped::text).collect();
            every_candidate_held(&texts)
        }
    }
}

/// The reason of a lane each of whose several candidates was passed over, `texts` saying why.
pub fn every_candidate_held(texts: &[String]) -> WaitReason {
    WaitReason::Other(format!("{EVERY_CANDIDATE_HELD} {}", texts.join("; ")))
}

/// The task the remote says `lane` of `engine` holds: its lane ref names the task and the
/// task's ref names the lane. `None` when the lane holds nothing (or the two disagree, which
/// is not this lane's to repair). A hosted engine (`runner` set) with a `run` identity recovers
/// only a claim its own run took, as [`claim`] adopts one: another run's claim is that run's.
pub async fn recover(
    state: &dyn SharedState,
    engine: &EngineId,
    lane: &LaneId,
    runner: Option<&str>,
    run: Option<&HostedRun>,
) -> Result<Option<TaskId>, StateError> {
    Ok(recover_record(state, engine, lane, runner, run)
        .await?
        .map(|(task, _)| task))
}

/// [`recover`], with the task's record as read, so the lane goes on from what it says (the
/// leaves its owners finished).
pub async fn recover_record(
    state: &dyn SharedState,
    engine: &EngineId,
    lane: &LaneId,
    runner: Option<&str>,
    run: Option<&HostedRun>,
) -> Result<Option<(TaskId, TaskClaim)>, StateError> {
    let own = lane_key(engine, lane);
    let read = state
        .read_fresh(std::slice::from_ref(&own))
        .await
        .map_err(state_error)?;
    let Some(held) = read
        .get(&own)
        .and_then(|record| toml::from_str::<LaneClaim>(&record.body).ok())
        .filter(|held| !held.work_ahead)
    else {
        return Ok(None);
    };
    let Ok(key) = task_key(&held.task) else {
        return Ok(None);
    };
    let read = state
        .read_fresh(std::slice::from_ref(&key))
        .await
        .map_err(state_error)?;
    let owner = read
        .get(&key)
        .and_then(|record| toml::from_str::<TaskClaim>(&record.body).ok());
    Ok(owner
        .filter(|owner| owner.owned_by(engine, lane) && adopts(runner, run, owner))
        .map(|owner| (held.task, owner)))
}

/// Releases the claim `lane` of `engine` holds from an earlier hosted run: the lane's ref names a
/// task whose ref names the lane, but the claim is not this run's to adopt ([`recover`] would
/// not return it). Nothing is kept on the task's record; the note [`ClaimNotes`] holds is
/// written as [`release`] does. Answers the task it gave back, `None` when there was nothing to
/// give back: no claim, or one this run adopts (always so on an engine with no runner label or
/// no run identity).
pub async fn give_back_earlier(
    state: &dyn SharedState,
    engine: &EngineId,
    lane: &LaneId,
    runner: Option<&str>,
    run: Option<&HostedRun>,
    policy: RetryPolicy,
    waiter: &dyn RetryWaiter,
) -> Result<Option<TaskId>, StateError> {
    // Any other run's claim of this engine and lane counts as earlier, and is not checked for
    // being live: the generated lane workflow puts every job of one slot (one engine id) in the
    // concurrency group `bongos-lane-<kind>-<slot>` with no cancel in progress, so while this
    // run's job runs no other run of the engine does, and the earlier one has ended.
    let Some((task, claim)) = lane_holding(state, engine, lane).await? else {
        return Ok(None);
    };
    if adopts(runner, run, &claim) {
        return Ok(None);
    }
    release(state, engine, lane, &task, None, policy, waiter).await?;
    Ok(Some(task))
}

/// The claim `lane` of `engine` holds on the remote, whichever run took it: its lane ref names a
/// task whose ref names the lane. `None` when it holds nothing (or the two refs disagree).
pub async fn lane_holding(
    state: &dyn SharedState,
    engine: &EngineId,
    lane: &LaneId,
) -> Result<Option<(TaskId, TaskClaim)>, StateError> {
    let own = lane_key(engine, lane);
    let read = state
        .read_fresh(std::slice::from_ref(&own))
        .await
        .map_err(state_error)?;
    let Some(held) = read
        .get(&own)
        .and_then(|record| toml::from_str::<LaneClaim>(&record.body).ok())
        .filter(|held| !held.work_ahead)
    else {
        return Ok(None);
    };
    let Ok(key) = task_key(&held.task) else {
        return Ok(None);
    };
    let read = state
        .read_fresh(std::slice::from_ref(&key))
        .await
        .map_err(state_error)?;
    Ok(read
        .get(&key)
        .and_then(|record| toml::from_str::<TaskClaim>(&record.body).ok())
        .filter(|claim| claim.owned_by(engine, lane))
        .map(|claim| (held.task, claim)))
}

/// What [`write_progress`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressWrite {
    /// The lane's record was rewritten with the progress.
    Written,
    /// The write budget is spent: nothing was written and nothing is queued.
    BudgetSpent,
    /// The engine's lane holds no claim on the remote: nothing to write into.
    NoClaim,
}

/// Writes `progress` into the lane ref of `lane` of `engine`: one swap of that ref alone, at the
/// version read, so a crash leaves the old record or the new one. Only the engine's own lane ref
/// is ever named (the pass reads it and never writes it). Skipped, never queued, when the write
/// budget is spent. A swap that loses to another writer or cannot reach the remote answers its
/// error and is not tried again: the next write carries the newer progress.
pub async fn write_progress(
    state: &dyn SharedState,
    engine: &EngineId,
    lane: &LaneId,
    progress: &Progress,
) -> Result<ProgressWrite, StateError> {
    if state.write_budget_spent() {
        return Ok(ProgressWrite::BudgetSpent);
    }
    let own = lane_key(engine, lane);
    let read = state
        .read_fresh(std::slice::from_ref(&own))
        .await
        .map_err(state_error)?;
    let Some(record) = read.get(&own) else {
        return Ok(ProgressWrite::NoClaim);
    };
    let Ok(mut claim) = toml::from_str::<LaneClaim>(&record.body) else {
        return Ok(ProgressWrite::NoClaim);
    };
    claim.progress = Some(progress.clone());
    let body = toml::to_string(&claim).map_err(|error| {
        StateError::Denied(format!("the lane record cannot be written: {error}"))
    })?;
    state
        .swap(vec![RecordWrite {
            key: own,
            expected: Some(record.version.clone()),
            body: Some(body),
        }])
        .await?;
    Ok(ProgressWrite::Written)
}

/// Writes `result` (`None` clears it) onto the task's remote record, keeping everything else the
/// record holds; a task with no record gets one that holds the result alone, and a record left
/// with nothing is deleted. One swap at the version read ([`swap_with_retry`]). Answers whether
/// the record changed: an unchanged result, or a record that cannot be read, writes nothing.
pub async fn publish_result(
    state: &dyn SharedState,
    task: &TaskId,
    result: Option<&ClaimResult>,
    policy: RetryPolicy,
    waiter: &dyn RetryWaiter,
) -> Result<bool, StateError> {
    let key = task_key(task).map_err(StateError::Denied)?;
    let outcome = swap_with_retry(
        state,
        std::slice::from_ref(&key),
        |fresh| {
            let record = fresh.get(&key);
            let current = match record {
                Some(record) => match toml::from_str::<TaskClaim>(&record.body) {
                    Ok(claim) => claim,
                    Err(_) => return Decision::GiveUp,
                },
                None => TaskClaim::default(),
            };
            if current.result.as_ref() == result {
                return Decision::GiveUp;
            }
            let next = TaskClaim {
                result: result.cloned(),
                ..current
            };
            let body = if next == TaskClaim::default() {
                None
            } else {
                match toml::to_string(&next) {
                    Ok(body) => Some(body),
                    Err(_) => return Decision::GiveUp,
                }
            };
            if body.is_none() && record.is_none() {
                return Decision::GiveUp;
            }
            Decision::Writes(vec![RecordWrite {
                key: key.clone(),
                expected: record.map(|record| record.version.clone()),
                body,
            }])
        },
        policy,
        waiter,
    )
    .await?;
    Ok(matches!(outcome, SwapOutcome::Written(_)))
}

/// Whether `task` ended by `graph`: the graph has it and every leaf under it finished (as the
/// picker decides a task is done). A task the graph lacks, or one with no leaves, has not.
pub fn task_ended(graph: &PickGraph, task: &TaskId) -> bool {
    if graph.task(task).is_none() {
        return false;
    }
    let leaves = graph.leaves_under(task);
    !leaves.is_empty() && leaves.iter().all(|leaf| leaf.is_finished())
}

/// The owner record the cache lacks for `task`, which the remote says `lane` holds: active on
/// the lane. `None` when the cache already has an owner for the task, the lane already holds
/// another task there, or the task ended by `graph`, so a recovered claim never overwrites what
/// the cache knows and never brings back a task that is over.
pub fn adopted_owner(
    state: &LanesState,
    graph: &PickGraph,
    lane: &LaneId,
    task: &TaskId,
    now: &str,
) -> Option<OwnerRecord> {
    if state.owners.contains_key(task)
        || held_task(state, lane).is_some()
        || task_ended(graph, task)
    {
        return None;
    }
    Some(OwnerRecord {
        lane: Some(lane.clone()),
        state: OwnerState::Active,
        since: now.to_string(),
        by: Author::Lane(lane.clone()),
        reason: None,
        prepared_commit: None,
        refreshed: false,
    })
}

/// Releases the claim of `lane` on `engine` on `task`, once the task ended, the lane did not use
/// it, or its work was prepared or stopped: one atomic swap, each write at the version read,
/// changes the task's ref when it still names the lane and deletes the lane's ref when it still
/// names the task. With `kept` (the task is prepared, stopped, halted or done) the task's ref
/// stays, its owner cleared and its state, prepared commit and finished leaves written, so
/// another engine takes the work over (or, for done work, leaves it to merge); without, it is
/// deleted. The note [`ClaimNotes`] holds for `engine` and `task` is written
/// on the released record in the same swap (which then stays even with nothing kept) and
/// forgotten once the release ends, written or not (an error keeps it). With no note but a class
/// set ([`ClaimNotes::set_class`]), the note written is the one the class makes from the note of
/// the record read in the swap; one that reaches `max_attempts` keeps the task halted. With
/// neither but an item set to hold the task ([`ClaimNotes::set_held_by`]), the record's note is
/// kept naming the item as its holder; with none of them, any note the record held is cleared.
/// A ref that
/// names someone else is left alone. A lost swap reads again ([`swap_with_retry`]). Answers
/// whether a ref was written; an error (the remote cannot be reached, or contention) leaves both
/// refs as they were.
pub async fn release(
    state: &dyn SharedState,
    engine: &EngineId,
    lane: &LaneId,
    task: &TaskId,
    kept: Option<&KeptState>,
    policy: RetryPolicy,
    waiter: &dyn RetryWaiter,
) -> Result<bool, StateError> {
    // Losing a release leaves the claim behind, so it retries longer than a claim does.
    let policy = policy.for_release();
    let note = ClaimNotes::note(engine, task);
    // A class set for this release makes the note from the record's own note, read fresh in the
    // same swap; a note set outright wins over it. The tree is read once, after the push.
    let class = match note {
        Some(_) => None,
        None => ClaimNotes::class(engine, task),
    };
    let tree = match &class {
        Some(class) => (class.tree)().await,
        None => None,
    };
    // With neither, an item set to hold the task names itself on the record's own note.
    let held_by = match (&note, &class) {
        (None, None) => ClaimNotes::held_by(engine, task),
        _ => None,
    };
    // The note a class made in the swap's last try, for the lane's released usage ends.
    let class_note: Mutex<Option<HostedNote>> = Mutex::new(None);
    let lock_class_note = || {
        class_note
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    };
    // The task's ref after the release; `None` deletes it. A record that cannot be written as
    // TOML (never for these fields) is deleted rather than left naming the lane.
    let released_body = |record: Option<&TaskClaim>| {
        let written = match (&note, &class) {
            (Some(note), _) => Some(note.clone()),
            (None, Some(class)) => {
                let prev = record.and_then(|record| record.note.as_ref());
                let tree = tree
                    .clone()
                    .or_else(|| prev.map(|prev| prev.tree.clone()))
                    .unwrap_or_default();
                Some(bongos_hosted_model::note::after(prev, class.end, &tree))
            }
            (None, None) => held_by.as_ref().map(|item| {
                let prev = record.and_then(|record| record.note.as_ref());
                HostedNote {
                    held_by: Some(item.clone()),
                    ending: Some(bongos_hosted_model::healing::Ending::FixQueued {
                        item: item.clone(),
                    }),
                    ..prev.cloned().unwrap_or(HostedNote {
                        attempts: 0,
                        class: bongos_hosted_model::note::EndClass::RunnerLost,
                        tree: String::new(),
                        cancels: 0,
                        held_by: None,
                        ending: None,
                        limit_ends: 0,
                        usage_ends: 0,
                        give_backs: 0,
                    })
                }
            }),
        };
        if class.is_some() {
            *lock_class_note() = written.clone();
        }
        // A note that reached `max_attempts` keeps the task halted, for a person.
        let reached = match (&written, &class) {
            (Some(written), Some(class)) => bongos_hosted_model::note::reached(
                written,
                class.max_attempts,
                class.max_limit_ends,
                class.max_give_backs,
            ),
            _ => false,
        };
        // Done work stays marked done: it is left to merge, not to a person.
        let kept = match kept {
            Some(kept) if reached && kept.state != OwnerState::Done => Some(KeptState {
                state: OwnerState::Halted,
                ..kept.clone()
            }),
            None if reached => Some(KeptState {
                state: OwnerState::Halted,
                prepared_commit: None,
                finished: BTreeSet::new(),
                finished_todos: BTreeMap::new(),
            }),
            kept => kept.cloned(),
        };
        let released = TaskClaim::released_with(kept.as_ref(), written.as_ref());
        let result = record.and_then(|record| record.result.as_ref());
        TaskClaim::keeping_result(released, result).and_then(|released| {
            toml::to_string(&released)
                .inspect_err(|error| {
                    log::error!(
                        "lanes: writing the released record of {task}, deleted instead: {error}"
                    )
                })
                .ok()
        })
    };
    let Ok(task_ref) = task_key(task) else {
        return Ok(false);
    };
    let own = lane_key(engine, lane);
    let keys = [task_ref.clone(), own.clone()];
    let outcome = swap_with_retry(
        state,
        &keys,
        |fresh| {
            *lock_class_note() = None;
            let mut writes = Vec::new();
            let names_lane = |body: &str| {
                toml::from_str::<TaskClaim>(body).is_ok_and(|claim| claim.owned_by(engine, lane))
            };
            let names_task = |body: &str| {
                toml::from_str::<LaneClaim>(body).is_ok_and(|claim| claim.holds_task(task))
            };
            if let Some(record) = fresh.get(&task_ref)
                && names_lane(&record.body)
            {
                let claim = toml::from_str::<TaskClaim>(&record.body).ok();
                writes.push(RecordWrite {
                    key: task_ref.clone(),
                    expected: Some(record.version.clone()),
                    body: released_body(claim.as_ref()),
                });
            }
            if let Some(record) = fresh.get(&own)
                && names_task(&record.body)
            {
                writes.push(RecordWrite {
                    key: own.clone(),
                    expected: Some(record.version.clone()),
                    body: None,
                });
            }
            if writes.is_empty() {
                Decision::GiveUp
            } else {
                Decision::Writes(writes)
            }
        },
        policy,
        waiter,
    )
    .await?;
    // A release that ended is the note's last chance: it was written, or the task's ref no
    // longer names the lane (another owns it, or it is gone) and no later release of this claim
    // writes it. Either way it is forgotten; an error keeps it for the release tried again.
    if let Some(note) = &note {
        ClaimNotes::written(engine, task, note);
    }
    if let Some(class) = &class {
        ClaimNotes::clear_class(engine, task);
        // A usage limit with no reset time written on the task's record leaves its count for the
        // job's give-back, which then finds the claim gone; any other class written forgets it,
        // and a release that wrote no task record (the claim was gone) leaves it as it was.
        let written = lock_class_note()
            .take()
            .filter(|_| matches!(outcome, SwapOutcome::Written(_)));
        if let Some(note) = written {
            let key = (engine.clone(), lane.clone());
            if class.end.class == bongos_hosted_model::note::EndClass::UsageLimit
                && class.end.reset == bongos_hosted_model::note::UsageReset::NotNamed
            {
                claim_released().insert(key, note.usage_ends);
            } else {
                claim_released().remove(&key);
            }
        }
    }
    // A hold set for this release is forgotten with it, read or not: one shadowed by a note or a
    // class set after it never reaches a later release.
    ClaimNotes::clear_held_by(engine, task);
    Ok(matches!(outcome, SwapOutcome::Written(_)))
}

/// Releases `task`, kept halted while the fix item `item` (named `<queue>#<seq>`) worked on it,
/// once that item settled: one swap of the task's ref at the version read turns a record that
/// nobody owns, is kept halted and whose note is held by `item` into an ordinary released
/// record, with no kept state, its note no longer held and its tries counted from 0 again, and
/// everything else it holds (its published result, finished leaves) kept. A lane then takes the
/// task by the ordinary claim path. A record that is absent, owned, not halted or held by
/// another item is left alone. A lost swap reads again ([`swap_with_retry`]). Answers whether
/// the record was written.
pub async fn release_held(
    state: &dyn SharedState,
    task: &TaskId,
    item: &str,
    policy: RetryPolicy,
    waiter: &dyn RetryWaiter,
) -> Result<bool, StateError> {
    let key = task_key(task).map_err(StateError::Denied)?;
    let outcome = swap_with_retry(
        state,
        std::slice::from_ref(&key),
        |fresh| {
            let Some(record) = fresh.get(&key) else {
                return Decision::GiveUp;
            };
            let Ok(current) = toml::from_str::<TaskClaim>(&record.body) else {
                return Decision::GiveUp;
            };
            let halted = current
                .kept()
                .is_some_and(|kept| kept.state == OwnerState::Halted);
            let Some(note) = current.note.as_ref() else {
                return Decision::GiveUp;
            };
            if !halted || note.held_by.as_deref() != Some(item) {
                return Decision::GiveUp;
            }
            let note = HostedNote {
                attempts: 0,
                limit_ends: 0,
                usage_ends: 0,
                give_backs: 0,
                held_by: None,
                ..note.clone()
            };
            let next = TaskClaim {
                state: None,
                note: Some(note),
                healer: None,
                ..current
            };
            match toml::to_string(&next) {
                Ok(body) => Decision::Writes(vec![RecordWrite {
                    key: key.clone(),
                    expected: Some(record.version.clone()),
                    body: Some(body),
                }]),
                Err(_) => Decision::GiveUp,
            }
        },
        policy,
        waiter,
    )
    .await?;
    let written = matches!(outcome, SwapOutcome::Written(_));
    if written {
        log::info!("lanes: released {task}, held by fix {item} until it settled");
    }
    Ok(written)
}

/// Whether the task record `body` is kept halted with its note held by the fix item `item`: the
/// record [`release_held`] would write. A body that does not parse is not.
pub fn halted_held_by(body: &str, item: &str) -> bool {
    toml::from_str::<TaskClaim>(body).is_ok_and(|claim| halted_held(&claim, item))
}

/// Whether `task`'s record is one nobody owns, kept halted and held by no fix item: what a lane
/// that halted and was stopped leaves when it released its claim before the job's give-back read
/// it (a fresh read).
pub async fn halted_unheld(state: &dyn SharedState, task: &TaskId) -> Result<bool, StateError> {
    let key = task_key(task).map_err(StateError::Denied)?;
    let read = state
        .read_fresh(std::slice::from_ref(&key))
        .await
        .map_err(state_error)?;
    Ok(read
        .get(&key)
        .and_then(|record| toml::from_str::<TaskClaim>(&record.body).ok())
        .is_some_and(|claim| halted_without_holder(&claim)))
}

fn halted_without_holder(claim: &TaskClaim) -> bool {
    let halted = claim
        .kept()
        .is_some_and(|kept| kept.state == OwnerState::Halted);
    halted
        && claim
            .note
            .as_ref()
            .is_none_or(|note| note.held_by.is_none())
}

/// Holds `task`, already released kept halted, by the fix item `item` its stop was filed as: one
/// swap of the task's ref at the version read writes the record's note naming `item` as its
/// holder (and the stop's ending as a queued fix), everything else kept, so [`release_held`]
/// frees it once `item` settles. A record that is absent, owned, not halted or held already is
/// left alone. A lost swap reads again ([`swap_with_retry`]). Answers whether it was written.
pub async fn hold_halted(
    state: &dyn SharedState,
    task: &TaskId,
    item: &str,
    policy: RetryPolicy,
    waiter: &dyn RetryWaiter,
) -> Result<bool, StateError> {
    let key = task_key(task).map_err(StateError::Denied)?;
    let outcome = swap_with_retry(
        state,
        std::slice::from_ref(&key),
        |fresh| {
            let Some(record) = fresh.get(&key) else {
                return Decision::GiveUp;
            };
            let Ok(current) = toml::from_str::<TaskClaim>(&record.body) else {
                return Decision::GiveUp;
            };
            if !halted_without_holder(&current) {
                return Decision::GiveUp;
            }
            let note = HostedNote {
                held_by: Some(item.to_string()),
                ending: Some(bongos_hosted_model::healing::Ending::FixQueued {
                    item: item.to_string(),
                }),
                ..current.note.clone().unwrap_or(HostedNote {
                    attempts: 0,
                    class: bongos_hosted_model::note::EndClass::RunnerLost,
                    tree: String::new(),
                    cancels: 0,
                    held_by: None,
                    ending: None,
                    limit_ends: 0,
                    usage_ends: 0,
                    give_backs: 0,
                })
            };
            let next = TaskClaim {
                note: Some(note),
                ..current
            };
            match toml::to_string(&next) {
                Ok(body) => Decision::Writes(vec![RecordWrite {
                    key: key.clone(),
                    expected: Some(record.version.clone()),
                    body: Some(body),
                }]),
                Err(_) => Decision::GiveUp,
            }
        },
        policy,
        waiter,
    )
    .await?;
    let written = matches!(outcome, SwapOutcome::Written(_));
    if written {
        log::info!("lanes: {task} kept halted is held by fix {item}");
    }
    Ok(written)
}

/// Whether `claim` is kept halted with its note held by `item`.
fn halted_held(claim: &TaskClaim, item: &str) -> bool {
    claim
        .kept()
        .is_some_and(|kept| kept.state == OwnerState::Halted)
        && claim
            .note
            .as_ref()
            .is_some_and(|note| note.held_by.as_deref() == Some(item))
}

/// One swap of `key` at the version read, writing what `next` makes of its record; gives up on
/// an absent or unreadable record and whenever `next` answers `None`.
async fn swap_task_record(
    state: &dyn SharedState,
    key: &RecordKey,
    next: impl Fn(TaskClaim) -> Option<TaskClaim>,
    policy: RetryPolicy,
    waiter: &dyn RetryWaiter,
) -> Result<bool, StateError> {
    let outcome = swap_with_retry(
        state,
        std::slice::from_ref(key),
        |fresh| {
            let Some(record) = fresh.get(key) else {
                return Decision::GiveUp;
            };
            let Ok(current) = toml::from_str::<TaskClaim>(&record.body) else {
                return Decision::GiveUp;
            };
            let Some(next) = next(current) else {
                return Decision::GiveUp;
            };
            match toml::to_string(&next) {
                Ok(body) => Decision::Writes(vec![RecordWrite {
                    key: key.clone(),
                    expected: Some(record.version.clone()),
                    body: Some(body),
                }]),
                Err(_) => Decision::GiveUp,
            }
        },
        policy,
        waiter,
    )
    .await?;
    Ok(matches!(outcome, SwapOutcome::Written(_)))
}

/// Takes the branch of `task`, kept halted and held by the fix item `item`, for `item`'s run
/// `run` starting from the branch tip `tip` at `at`: one swap of the task's ref at the version
/// read writes [`TaskClaim::healer`], so no lane of any engine starts the task meanwhile. A
/// record that is absent, owned, not halted, held by another item or healed by another item is
/// left alone (`Ok(false)`); one healed by `item` already (a lost run's retake) names the new
/// run. A lost swap reads again ([`swap_with_retry`]); a failed one takes nothing.
#[allow(clippy::too_many_arguments)]
pub async fn take_for_heal(
    state: &dyn SharedState,
    task: &TaskId,
    item: &str,
    run: &str,
    tip: &str,
    at: UnixSeconds,
    policy: RetryPolicy,
    waiter: &dyn RetryWaiter,
) -> Result<bool, StateError> {
    let key = task_key(task).map_err(StateError::Denied)?;
    let healer = Healer {
        item: item.to_string(),
        run: run.to_string(),
        tip: tip.to_string(),
        at,
    };
    let taken = swap_task_record(
        state,
        &key,
        |current| {
            let free = current
                .healer
                .as_ref()
                .is_none_or(|healer| healer.item == item);
            (halted_held(&current, item) && free).then(|| TaskClaim {
                healer: Some(healer.clone()),
                ..current
            })
        },
        policy,
        waiter,
    )
    .await?;
    if taken {
        log::info!("lanes: the branch of {task} is held by fix {item} (run {run})");
    }
    Ok(taken)
}

/// Ends the fix run `run` of `item` on `task`'s branch with `outcome`: one swap of the task's ref
/// at the version read clears [`TaskClaim::healer`] when it names `item` and `run`, and
/// - [`HealEnd::HandBack`] writes the record released as [`release_held`] does, but with its
///   tries kept, and `hand_back` naming the node;
/// - [`HealEnd::Release`] writes it released the same way, with no `hand_back`;
/// - [`HealEnd::Keep`] leaves it kept halted and held by `item` for its next attempt.
///
/// A record whose healer is gone (a person released it) or names another run is left alone
/// (`Ok(false)`). A lost swap reads again ([`swap_with_retry`]).
pub async fn end_heal(
    state: &dyn SharedState,
    task: &TaskId,
    item: &str,
    run: &str,
    outcome: HealEnd,
    policy: RetryPolicy,
    waiter: &dyn RetryWaiter,
) -> Result<bool, StateError> {
    let key = task_key(task).map_err(StateError::Denied)?;
    let ended = swap_task_record(
        state,
        &key,
        |current| {
            let ours = current
                .healer
                .as_ref()
                .is_some_and(|healer| healer.item == item && healer.run == run);
            if !ours {
                return None;
            }
            let kept = TaskClaim {
                healer: None,
                ..current
            };
            let hand_back = match &outcome {
                HealEnd::Keep => return Some(kept),
                HealEnd::Release => None,
                HealEnd::HandBack { node, base_spent } => Some(HandBack {
                    item: item.to_string(),
                    node: node.clone(),
                    base_spent: *base_spent,
                }),
            };
            let note = kept.note.clone().map(|note| HostedNote {
                limit_ends: 0,
                usage_ends: 0,
                give_backs: 0,
                held_by: None,
                ..note
            });
            Some(TaskClaim {
                state: None,
                note,
                hand_back,
                ..kept
            })
        },
        policy,
        waiter,
    )
    .await?;
    if ended {
        log::info!("lanes: fix {item} (run {run}) ended on the branch of {task}: {outcome:?}");
    }
    Ok(ended)
}

/// What a person's release of a task kept halted did: it was written, or it was refused and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HaltedRelease {
    Released,
    Refused(String),
}

/// Releases `task`, kept halted for a person, from a PC under GitHub authority: one swap of the
/// task's ref at the version read writes it released with no kept state and its note cleared,
/// as a person's take-over leaves it, everything else it holds (its published result, finished
/// leaves) kept, so a lane takes it by the ordinary claim path. The same write records `acted`,
/// who released it, when and why, replacing any earlier release. It takes no lock and writes no
/// marker: a crash leaves the record written or not.
///
/// A record a fix item holds, one a lane holds, one not kept halted and an absent one are
/// refused, saying why. A swap lost to a write that came first (a take or a release) reads
/// again once and refuses with what it found then; it is never retried.
pub async fn release_halted(
    state: &dyn SharedState,
    task: &TaskId,
    acted: ActedBy,
) -> Result<HaltedRelease, StateError> {
    let key = task_key(task).map_err(StateError::Denied)?;
    let read = state
        .read_fresh(std::slice::from_ref(&key))
        .await
        .map_err(state_error)?;
    let write = match halted_release_write(task, &key, &read, &acted) {
        Ok(write) => write,
        Err(refusal) => return Ok(HaltedRelease::Refused(refusal)),
    };
    match state.swap(vec![write]).await {
        Ok(_) => {
            log::info!("lanes: {task} kept halted was released {}", acted.line());
            Ok(HaltedRelease::Released)
        }
        Err(StateError::Contention { .. }) => {
            let again = state
                .read_fresh(std::slice::from_ref(&key))
                .await
                .map_err(state_error)?;
            let found = match halted_release_write(task, &key, &again, &acted) {
                Err(refusal) => refusal,
                Ok(_) => format!("task {task} is still halted"),
            };
            Ok(HaltedRelease::Refused(format!(
                "task {task} changed on the remote before the release was written, so nothing \
                 was written: {found}"
            )))
        }
        Err(error) => Err(error),
    }
}

/// The one write that releases `task` kept halted in `fresh` as `acted`, or why it is refused.
fn halted_release_write(
    task: &TaskId,
    key: &RecordKey,
    fresh: &Fresh,
    acted: &ActedBy,
) -> Result<RecordWrite, String> {
    let not_halted = || format!("task {task} is not halted");
    let record = fresh.get(key).ok_or_else(not_halted)?;
    let current = toml::from_str::<TaskClaim>(&record.body)
        .map_err(|error| format!("the record of task {task} cannot be read: {error}"))?;
    if let Some(owner) = current.owner() {
        let engine = owner.engine.as_ref().map_or_else(
            || "an unknown engine".to_string(),
            |engine| format!("engine {engine}"),
        );
        return Err(format!(
            "task {task} is claimed by lane {} of {engine}",
            owner.lane
        ));
    }
    if let Some(item) = current.note.as_ref().and_then(|note| note.held_by.as_ref()) {
        return Err(format!(
            "task {task} is held by {item}; close it with bongos queue close {item} --reason <reason>"
        ));
    }
    let halted = current
        .kept()
        .is_some_and(|kept| kept.state == OwnerState::Halted);
    if !halted {
        return Err(not_halted());
    }
    let next = TaskClaim {
        state: None,
        note: None,
        run: None,
        released: Some(acted.clone()),
        healer: None,
        ..current
    };
    let body = toml::to_string(&next)
        .map_err(|error| format!("the record of task {task} cannot be written: {error}"))?;
    Ok(RecordWrite {
        key: key.clone(),
        expected: Some(record.version.clone()),
        body: Some(body),
    })
}

/// The results of `tree`'s tasks as their remote records carry them, by task id.
pub fn tree_results(tree: &bongos_work_model::store::WorkTree) -> BTreeMap<String, ClaimResult> {
    tree.tasks()
        .into_iter()
        .filter_map(|task| {
            let file = task.file.as_ref()?;
            Some((file.id.clone(), ClaimResult::of(file.result.as_ref()?)))
        })
        .collect()
}

/// The results that changed from `before` to `after`, each with its new value (`None`: cleared).
pub fn result_changes(
    before: &BTreeMap<String, ClaimResult>,
    after: &BTreeMap<String, ClaimResult>,
) -> Vec<(String, Option<ClaimResult>)> {
    let set = after
        .iter()
        .filter(|(task, result)| before.get(*task) != Some(*result))
        .map(|(task, result)| (task.clone(), Some(result.clone())));
    let cleared = before
        .keys()
        .filter(|task| !after.contains_key(*task))
        .map(|task| (task.clone(), None));
    set.chain(cleared).collect()
}

/// Follows the work store and publishes each task result set or cleared in it from now on onto
/// the task's remote record ([`publish_result`]), so a result set by any engine reaches the
/// others. A write that fails is logged; the next change of that result writes it again.
pub fn follow_results(remote: RemoteAuthority, cx: &mut gpui::App) {
    let Some(store) = bongos_work_engine::WorkStore::global(cx) else {
        return;
    };
    let published = Arc::new(Mutex::new(
        store
            .read(cx)
            .snapshot()
            .map(|tree| tree_results(&tree))
            .unwrap_or_default(),
    ));
    cx.observe(&store, move |store, cx| {
        let Some(tree) = store.read(cx).snapshot() else {
            return;
        };
        let now = tree_results(&tree);
        let changes = {
            let mut published = published.lock().unwrap_or_else(|e| e.into_inner());
            let changes = result_changes(&published, &now);
            *published = now;
            changes
        };
        if changes.is_empty() {
            return;
        }
        let remote = remote.clone();
        let waiter = ExecutorWaiter::new(cx.background_executor().clone());
        cx.background_executor()
            .spawn(async move {
                for (task, result) in changes {
                    let id = TaskId::new(task.clone());
                    let written = publish_result(
                        remote.state.as_ref(),
                        &id,
                        result.as_ref(),
                        remote.retry,
                        &waiter,
                    )
                    .await;
                    if let Err(error) = written {
                        log::warn!("lanes: publishing the result of {task}: {error}");
                    }
                }
            })
            .detach();
    })
    .detach();
}

/// The body of a work-ahead ref (`workahead/<leaf id>`, [`RecordKey::WorkAhead`]): the record
/// of a leaf worked ahead of its parent. A lane takes it in place of the leaf's task record, in
/// one swap with its own lane ref naming the leaf (`work_ahead = true`); the top-level task's
/// record and owner are never touched. Owned by a lane of an engine (`engine` and `lane`); with
/// no lane it is free, kept so the leaf is still known as worked ahead, and any lane may take it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkAheadClaim {
    /// The parent the leaf is worked ahead of.
    pub parent: TaskId,
    /// The dependency edge worked ahead of, as the graph names it.
    #[serde(default)]
    pub edge: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<EngineId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<LaneId>,
    /// Where the owning lane's jobs run (its engine id or a runner label).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_on: Option<String>,
    /// The hosted run whose lane took the record; `None` outside a hosted run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<HostedRun>,
}

impl WorkAheadClaim {
    /// Who holds the record; `None` when it names no lane.
    pub fn owner(&self) -> Option<ClaimOwner> {
        Some(ClaimOwner {
            engine: self.engine.clone(),
            lane: self.lane.clone()?,
        })
    }

    /// Whether `lane` of `engine` holds the record.
    pub fn owned_by(&self, engine: &EngineId, lane: &LaneId) -> bool {
        self.engine.as_ref() == Some(engine) && self.lane.as_ref() == Some(lane)
    }

    /// The record its release leaves: the same leaf, parent and edge, with no lane, run or
    /// engine, so any lane may take the leaf again.
    pub fn released(&self) -> Self {
        Self {
            engine: None,
            lane: None,
            runs_on: None,
            run: None,
            ..self.clone()
        }
    }

    /// The local record a picker of another engine reads for this one, held by `engine`.
    pub fn held_elsewhere(&self, child: &TaskId, engine: &EngineId) -> WorkAheadRecord {
        WorkAheadRecord {
            child: child.clone(),
            parent: self.parent.clone(),
            edge: self.edge.clone(),
            state: WorkAheadState::Active,
            lane: None,
            run_id: None,
            pending_merge: None,
            merged_tip: None,
            changed: Vec::new(),
            engine: Some(engine.to_string()),
            accepted: None,
        }
    }
}

/// The work-ahead ref of the leaf `child`, or why it cannot have one.
pub fn work_ahead_key(child: &TaskId) -> Result<RecordKey, String> {
    RecordKey::WorkAhead(child.0.clone())
        .validated()
        .map_err(|error| error.to_string())
}

/// What one lane asks to work a leaf ahead of its parent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkAheadRequest {
    /// This machine's engine.
    pub engine: EngineId,
    pub lane: LaneId,
    /// The leaf worked ahead.
    pub child: TaskId,
    /// The parent it is worked ahead of, and the edge, as the graph names it.
    pub parent: TaskId,
    pub edge: String,
    /// Where the lane's jobs run, written into both refs.
    pub runs_on: Option<String>,
    /// This engine's runner label; `None` on a person's PC. A hosted engine adopts a record it
    /// holds only when its own run took it, as for a task claim.
    pub runner: Option<String>,
    /// The hosted run this claim is asked from, written into the record.
    pub run: Option<HostedRun>,
}

impl WorkAheadRequest {
    /// The ref of the requesting lane.
    pub fn lane_key(&self) -> RecordKey {
        lane_key(&self.engine, &self.lane)
    }
}

/// Chooses from `fresh` (a read of the leaf's work-ahead ref and the lane's ref) what
/// `request`'s lane writes. A record that is absent or free is taken: the record and the lane's
/// ref, each at the version read, in one swap. A record this lane holds is adopted only for its
/// own run (as a task claim is): when the lane's ref names the leaf too nothing is written, else
/// both are written again. A record another lane holds (of another engine, or another lane of
/// this one) is refused, however old: no record is ever taken for its age. A lane whose ref
/// still holds another claim takes nothing until that claim is released.
pub fn decide_work_ahead(request: &WorkAheadRequest, fresh: &Fresh) -> (Decision, Decided) {
    let child = &request.child;
    let nothing = |skip: Skip| {
        (
            Decision::GiveUp,
            Decided::Nothing(vec![Skipped::new(child, skip)]),
        )
    };
    let key = match work_ahead_key(child) {
        Ok(key) => key,
        Err(why) => return nothing(Skip::Unreadable(why)),
    };
    let own = request.lane_key();
    let own_claim = fresh
        .get(&own)
        .and_then(|record| toml::from_str::<LaneClaim>(&record.body).ok());
    if let Some(held) = &own_claim
        && !held.holds_work_ahead(child)
    {
        return nothing(Skip::Unreadable(format!(
            "{} still holds the claim on {}",
            request.lane, held.task
        )));
    }
    let take = || match work_ahead_writes(request, &key, fresh) {
        Ok(writes) => (Decision::Writes(writes), Decided::Take(child.clone())),
        Err(why) => nothing(Skip::Unreadable(why)),
    };
    let Some(record) = fresh.get(&key) else {
        return take();
    };
    let claim = match toml::from_str::<WorkAheadClaim>(&record.body) {
        Ok(claim) => claim,
        Err(error) => {
            return nothing(Skip::Unreadable(format!(
                "its work-ahead record cannot be read: {error}"
            )));
        }
    };
    let Some(owner) = claim.owner() else {
        return take();
    };
    if claim.owned_by(&request.engine, &request.lane) {
        if !adopts_run(
            request.runner.as_deref(),
            request.run.as_ref(),
            claim.run.as_ref(),
        ) {
            return nothing(Skip::Owned {
                engine: Some(request.engine.clone()),
                lane: owner.lane,
            });
        }
        if own_claim.is_some_and(|held| held.holds_work_ahead(child)) {
            return (Decision::GiveUp, Decided::Adopt(child.clone()));
        }
        return take();
    }
    nothing(Skip::Owned {
        engine: owner.engine,
        lane: owner.lane,
    })
}

/// The two writes that give the leaf's work-ahead record (at `key`) to the request's lane, each
/// at the version read.
fn work_ahead_writes(
    request: &WorkAheadRequest,
    key: &RecordKey,
    fresh: &Fresh,
) -> Result<Vec<RecordWrite>, String> {
    let own = request.lane_key();
    let record = WorkAheadClaim {
        parent: request.parent.clone(),
        edge: request.edge.clone(),
        engine: Some(request.engine.clone()),
        lane: Some(request.lane.clone()),
        runs_on: request.runs_on.clone(),
        run: request.run.clone(),
    };
    let lane_body = LaneClaim {
        task: request.child.clone(),
        work_ahead: true,
        runs_on: request.runs_on.clone(),
        progress: None,
    };
    let written =
        |what: &str, error: toml::ser::Error| format!("its {what} cannot be written: {error}");
    let record_text =
        toml::to_string(&record).map_err(|error| written("work-ahead record", error))?;
    let lane_text = toml::to_string(&lane_body).map_err(|error| written("lane record", error))?;
    Ok(vec![
        RecordWrite {
            key: key.clone(),
            expected: fresh.version(key),
            body: Some(record_text),
        },
        RecordWrite {
            key: own.clone(),
            expected: fresh.version(&own),
            body: Some(lane_text),
        },
    ])
}

/// Claims the leaf of `request` to work it ahead of its parent on `state`: reads the leaf's
/// work-ahead ref and the lane's ref and swaps both through [`swap_with_retry`] by
/// [`decide_work_ahead`]; a swap lost to another writer reads again and decides again. No task
/// ref is read or written. A failed swap claims nothing: contention leaves the lane idle with
/// the error as its reason, and any other error (the remote cannot be reached) makes it wait.
/// A record another lane holds leaves it idle, saying who holds it and when that engine last
/// wrote its ledger.
pub async fn claim_work_ahead(
    state: &dyn SharedState,
    request: &WorkAheadRequest,
    policy: RetryPolicy,
    waiter: &dyn RetryWaiter,
    at: Option<UnixSeconds>,
) -> ClaimOutcome {
    let key = match work_ahead_key(&request.child) {
        Ok(key) => key,
        Err(why) => {
            let skipped = vec![Skipped::new(&request.child, Skip::Unreadable(why))];
            return ClaimOutcome::Idle {
                reason: idle_reason(&skipped),
                skipped,
            };
        }
    };
    let keys = [key, request.lane_key()];
    let mut last = None;
    let swapped = swap_with_retry(
        state,
        &keys,
        |fresh| {
            let (decision, decided) = decide_work_ahead(request, fresh);
            last = Some(decided);
            decision
        },
        policy,
        waiter,
    )
    .await;
    match (swapped, last) {
        (Ok(SwapOutcome::Written(_)), Some(Decided::Take(child))) => ClaimOutcome::Claimed {
            task: child,
            adopted: false,
            taken_over: None,
        },
        (Ok(_), Some(Decided::Adopt(child))) => ClaimOutcome::Claimed {
            task: child,
            adopted: true,
            taken_over: None,
        },
        (Ok(_), Some(Decided::Nothing(mut skipped))) => {
            if skipped.iter().any(|skipped| skipped.holder().is_some()) {
                let writes = state.ledger_writes().await;
                for skipped in &mut skipped {
                    if let Some(holder) = skipped.holder() {
                        let written = holder_written(holder, &request.engine, &writes, at);
                        skipped.written = Some(written);
                    }
                }
            }
            ClaimOutcome::Idle {
                reason: idle_reason(&skipped),
                skipped,
            }
        }
        (Ok(_), _) => ClaimOutcome::Idle {
            reason: WaitReason::Other(NOTHING_READY.to_string()),
            skipped: Vec::new(),
        },
        (Err(error @ StateError::Contention { .. }), _) => ClaimOutcome::Idle {
            reason: WaitReason::Other(error.to_string()),
            skipped: Vec::new(),
        },
        (Err(error), _) => ClaimOutcome::Wait { error },
    }
}

/// Releases the work-ahead record `lane` of `engine` holds on the leaf `child`, once its job
/// ended (or the lane did not use it): one swap, each write at the version read, rewrites the
/// record with no lane, run or engine when it still names the lane ([`WorkAheadClaim::released`])
/// and deletes the lane's ref when it still names the leaf as worked ahead. A ref that names
/// someone else is left alone; no task ref is touched. A lost swap reads again
/// ([`swap_with_retry`]). Answers whether a ref was written; an error leaves both as they were.
pub async fn release_work_ahead(
    state: &dyn SharedState,
    engine: &EngineId,
    lane: &LaneId,
    child: &TaskId,
    policy: RetryPolicy,
    waiter: &dyn RetryWaiter,
) -> Result<bool, StateError> {
    let Ok(key) = work_ahead_key(child) else {
        return Ok(false);
    };
    let own = lane_key(engine, lane);
    let keys = [key.clone(), own.clone()];
    let outcome = swap_with_retry(
        state,
        &keys,
        |fresh| {
            let mut writes = Vec::new();
            if let Some(record) = fresh.get(&key)
                && let Ok(claim) = toml::from_str::<WorkAheadClaim>(&record.body)
                && claim.owned_by(engine, lane)
            {
                // Never written empty: a record that cannot be written stays for the next try.
                let Ok(body) = toml::to_string(&claim.released()) else {
                    return Decision::GiveUp;
                };
                writes.push(RecordWrite {
                    key: key.clone(),
                    expected: Some(record.version.clone()),
                    body: Some(body),
                });
            }
            if let Some(record) = fresh.get(&own)
                && toml::from_str::<LaneClaim>(&record.body)
                    .is_ok_and(|held| held.holds_work_ahead(child))
            {
                writes.push(RecordWrite {
                    key: own.clone(),
                    expected: Some(record.version.clone()),
                    body: None,
                });
            }
            if writes.is_empty() {
                Decision::GiveUp
            } else {
                Decision::Writes(writes)
            }
        },
        policy,
        waiter,
    )
    .await?;
    Ok(matches!(outcome, SwapOutcome::Written(_)))
}

/// The leaf the remote says `lane` of `engine` works ahead of its parent: its lane ref names the
/// leaf as worked ahead and the leaf's work-ahead record names the lane. `None` when it holds no
/// such record (or the two disagree). A hosted engine with a run identity recovers only a record
/// its own run took.
pub async fn recover_work_ahead(
    state: &dyn SharedState,
    engine: &EngineId,
    lane: &LaneId,
    runner: Option<&str>,
    run: Option<&HostedRun>,
) -> Result<Option<TaskId>, StateError> {
    let own = lane_key(engine, lane);
    let read = state
        .read_fresh(std::slice::from_ref(&own))
        .await
        .map_err(state_error)?;
    let Some(held) = read
        .get(&own)
        .and_then(|record| toml::from_str::<LaneClaim>(&record.body).ok())
        .filter(|held| held.work_ahead)
    else {
        return Ok(None);
    };
    let Ok(key) = work_ahead_key(&held.task) else {
        return Ok(None);
    };
    let read = state
        .read_fresh(std::slice::from_ref(&key))
        .await
        .map_err(state_error)?;
    Ok(read
        .get(&key)
        .and_then(|record| toml::from_str::<WorkAheadClaim>(&record.body).ok())
        .filter(|claim| claim.owned_by(engine, lane) && adopts_run(runner, run, claim.run.as_ref()))
        .map(|_| held.task))
}

/// The leaf `lane` of `engine` works ahead of its parent, whichever run took it, with its record:
/// its lane ref names the leaf as worked ahead and the leaf's work-ahead record names the lane.
/// `None` when it holds no such record (or the two disagree).
pub async fn lane_holding_ahead(
    state: &dyn SharedState,
    engine: &EngineId,
    lane: &LaneId,
) -> Result<Option<(TaskId, WorkAheadClaim)>, StateError> {
    let own = lane_key(engine, lane);
    let read = state
        .read_fresh(std::slice::from_ref(&own))
        .await
        .map_err(state_error)?;
    let Some(held) = read
        .get(&own)
        .and_then(|record| toml::from_str::<LaneClaim>(&record.body).ok())
        .filter(|held| held.work_ahead)
    else {
        return Ok(None);
    };
    let Ok(key) = work_ahead_key(&held.task) else {
        return Ok(None);
    };
    let read = state
        .read_fresh(std::slice::from_ref(&key))
        .await
        .map_err(state_error)?;
    Ok(read
        .get(&key)
        .and_then(|record| toml::from_str::<WorkAheadClaim>(&record.body).ok())
        .filter(|claim| claim.owned_by(engine, lane))
        .map(|claim| (held.task, claim)))
}

/// The work-ahead records of `state` another engine holds, by leaf, as the picker of `engine`
/// reads them ([`bongos_lanes_model::PickOptions::work_ahead_held`]): every record the last
/// fetch listed, read fresh, whose owner is a lane of an engine other than `engine`. A free
/// record, or one of this engine (its own store has those), is left out.
pub async fn work_ahead_elsewhere(
    state: &dyn SharedState,
    engine: &EngineId,
) -> Result<BTreeMap<TaskId, WorkAheadRecord>, StateError> {
    let keys = state
        .list(RecordKind::WorkAhead)
        .await
        .map_err(state_error)?;
    if keys.is_empty() {
        return Ok(BTreeMap::new());
    }
    let read = state.read_fresh(&keys).await.map_err(state_error)?;
    Ok(keys
        .iter()
        .filter_map(|key| {
            let RecordKey::WorkAhead(child) = key else {
                return None;
            };
            let claim = toml::from_str::<WorkAheadClaim>(&read.get(key)?.body).ok()?;
            claim.lane.as_ref()?;
            let holder = claim.engine.as_ref().filter(|holder| *holder != engine)?;
            let child = TaskId::new(child.clone());
            let record = claim.held_elsewhere(&child, holder);
            Some((child, record))
        })
        .collect())
}

/// A read error as a [`StateError`]; any error that is not one is an unreachable remote.
fn state_error(error: anyhow::Error) -> StateError {
    match error.downcast::<StateError>() {
        Ok(error) => error,
        Err(error) => StateError::RemoteUnreachable(format!("{error:#}")),
    }
}

/// Waits between swap tries on an executor's timer, with full jitter.
pub struct ExecutorWaiter {
    executor: BackgroundExecutor,
}

impl ExecutorWaiter {
    pub fn new(executor: BackgroundExecutor) -> Self {
        Self { executor }
    }
}

impl RetryWaiter for ExecutorWaiter {
    fn jitter(&self) -> f64 {
        // A random number from the standard library's per-process random hasher keys.
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u8(0);
        (hasher.finish() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn wait(&self, delay: Duration) -> Task<()> {
        self.executor.timer(delay)
    }
}
