//! Lane claims on a remote authority.
//!
//! When the project's authority writes shared state with compare-and-swap
//! ([`SharedWrites::Remote`](bongos_project_repo::SharedWrites)), a lane takes a task by
//! swapping two records in one atomic change: the task's ref (`task/<id>`, its owner) and the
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
//! - [`release`] deletes both refs of a claim its lanes no longer hold ([`held_claims`]: the
//!   task ended, the lane did not use it, the task was prepared or stopped on a lane that no
//!   longer exists), so a later recovery cannot bring the task back and another lane may take
//!   it. The dispatcher keeps the set of claims it holds and releases, at every pass, those its
//!   lanes do not hold, so a missed or failed release is made at the next pass.
//! - A lane that takes a task deletes, in the same swap, the ref of the task its lane ref still
//!   named ([`ClaimRequest::replaces_previous`]), so no task ref names a lane holding another.
//!
//! A task whose owner names a lane whose ref is gone (or no longer names the task) is a
//! retained claim: it is reported ([`Skip::Retained`]) and never taken again by a lane; whether
//! to break it is a person's call.
//!
//! A claim held by a lane is shown with when that lane's engine last wrote its ledger ref
//! (`ledger/<engine id>`, [`SharedState::ledger_writes`]), so a person can judge whether it is
//! still alive and break it by hand. Nothing here writes on a timer, and no claim is ever
//! released for its age.

use std::collections::BTreeSet;
use std::hash::{BuildHasher as _, Hasher as _};
use std::sync::Arc;
use std::time::Duration;

use bongos_lanes_model::{
    Author, LaneId, LanesState, OwnerRecord, OwnerState, PickGraph, RunSubject, TaskId, WaitReason,
};
use bongos_project_repo::{
    AuthoritySystem, Decision, Fresh, RecordWrite, RetryWaiter, SharedState, SharedWrites,
    StateError, SwapOutcome, swap_with_retry,
};
use bongos_project_repo_model::authority::{
    EngineId, RecordKey, RetryPolicy, UnixSeconds, age_ago,
};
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

/// The body of a task ref: the lane that owns the task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskClaim {
    /// The engine whose lane owns the task.
    pub engine: EngineId,
    pub lane: LaneId,
    /// Where the owning lane's jobs run (its engine id or a runner label).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_on: Option<String>,
}

/// The body of a lane ref: the task the lane holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneClaim {
    pub task: TaskId,
    /// Where the lane's jobs run (its engine id or a runner label).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_on: Option<String>,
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
}

impl ClaimRequest {
    /// The ref of the requesting lane.
    pub fn lane_key(&self) -> RecordKey {
        lane_key(&self.engine, &self.lane)
    }

    fn owns(&self, claim: &TaskClaim) -> bool {
        claim.engine == self.engine && claim.lane == self.lane
    }

    /// The task the lane's ref names in `fresh`, when the request replaces it.
    fn previous(&self, fresh: &Fresh) -> Option<TaskId> {
        if !self.replaces_previous {
            return None;
        }
        fresh
            .get(&self.lane_key())
            .and_then(|record| toml::from_str::<LaneClaim>(&record.body).ok())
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
    /// (or the lane's ref was not read, which counts as held).
    Owned { engine: EngineId, lane: LaneId },
    /// The owner names a lane whose ref is gone or holds another task. Shown, never retaken;
    /// breaking it is a person's call.
    Retained { engine: EngineId, lane: LaneId },
    /// The task has no ref name, or its ref cannot be read; it is left alone.
    Unreadable(String),
}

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
            Skip::Owned { engine, .. } | Skip::Retained { engine, .. } => Some(engine),
            Skip::Unreadable(_) => None,
        }
    }

    /// What a lane that leaves it waits on: a candidate a lane holds is held; one that cannot be
    /// claimed is not, nobody holding it.
    pub fn wait_reason(&self) -> WaitReason {
        match self.skip {
            Skip::Owned { .. } | Skip::Retained { .. } => WaitReason::Held {
                reason: self.text(),
            },
            Skip::Unreadable(_) => WaitReason::Other(self.text()),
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
            Skip::Owned { engine, lane } => {
                format!("{} is claimed by {lane} on {engine}{written}", self.task)
            }
            Skip::Retained { engine, lane } => format!(
                "{} keeps the claim of {lane} on {engine}{written}, which no longer holds it; breaking it is a person's call",
                self.task
            ),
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
    Claimed { task: TaskId, adopted: bool },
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
/// whose ref is absent (expected version `None`) or already names this lane, together with the
/// lane's own ref at the version read. A candidate another lane holds, or one held by a retained
/// claim, is skipped.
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
            .is_some_and(|claim| &claim.task == task)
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
        if request.owns(&claim) {
            if own_holds(task) {
                return (Decision::GiveUp, Decided::Adopt(task.clone()), skipped);
            }
            // The task names this lane but the lane's ref does not: write both again.
            match take(&mut skipped) {
                Some((decision, decided)) => return (decision, decided, skipped),
                None => continue,
            }
        }
        let owner_key = lane_key(&claim.engine, &claim.lane);
        let owner_holds = fresh
            .get(&owner_key)
            .and_then(|record| toml::from_str::<LaneClaim>(&record.body).ok())
            .is_some_and(|lane| &lane.task == task);
        let skip = if owner_holds || !keys.contains(&owner_key.ref_name()) {
            Skip::Owned {
                engine: claim.engine,
                lane: claim.lane,
            }
        } else {
            Skip::Retained {
                engine: claim.engine,
                lane: claim.lane,
            }
        };
        skipped.push(Skipped::new(task, skip));
    }
    let passed = skipped.clone();
    (Decision::GiveUp, Decided::Nothing(skipped), passed)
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
    if let Some(previous) = request.previous(fresh)
        && &previous != task
        && let Ok(previous_key) = task_key(&previous)
        && keys.contains(&previous_key.ref_name())
        && let Some(record) = fresh.get(&previous_key)
        && toml::from_str::<TaskClaim>(&record.body).is_ok_and(|claim| request.owns(&claim))
    {
        writes.push(RecordWrite {
            key: previous_key,
            expected: Some(record.version.clone()),
            body: None,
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
    let task_body = TaskClaim {
        engine: request.engine.clone(),
        lane: request.lane.clone(),
        runs_on: request.runs_on.clone(),
    };
    let lane_body = LaneClaim {
        task: task.clone(),
        runs_on: request.runs_on.clone(),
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
        .map(|claim| lane_key(&claim.engine, &claim.lane))
        .collect();
    // The task the lane's ref names, so the swap can delete a leftover claim of this lane.
    let previous = request
        .previous(&first)
        .and_then(|previous| task_key(&previous).ok());
    for key in owners.into_iter().chain(previous) {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    let names: BTreeSet<String> = keys.iter().map(RecordKey::ref_name).collect();

    let mut last = None;
    let mut passed = Vec::new();
    let swapped = swap_with_retry(
        state.as_ref(),
        &keys,
        |fresh| {
            let (decision, decided, skipped) = decide_passing(request, &names, fresh);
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
        },
        (Ok(_), Some(Decided::Adopt(task))) => ClaimOutcome::Claimed {
            task,
            adopted: true,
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
/// is not this lane's to repair).
pub async fn recover(
    state: &dyn SharedState,
    engine: &EngineId,
    lane: &LaneId,
) -> Result<Option<TaskId>, StateError> {
    let own = lane_key(engine, lane);
    let read = state
        .read_fresh(std::slice::from_ref(&own))
        .await
        .map_err(state_error)?;
    let Some(held) = read
        .get(&own)
        .and_then(|record| toml::from_str::<LaneClaim>(&record.body).ok())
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
        .is_some_and(|owner| &owner.engine == engine && &owner.lane == lane)
        .then_some(held.task))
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

/// Releases the claim of `lane` on `engine` on `task`, once the task ended or the lane did not
/// use it: one atomic swap deletes, each at the version read, the task's ref when it still names
/// the lane and the lane's ref when it still names the task. A ref that names someone else is
/// left alone. A lost swap reads again ([`swap_with_retry`]). Answers whether a ref was deleted;
/// an error (the remote cannot be reached, or contention) leaves both refs as they were.
pub async fn release(
    state: &dyn SharedState,
    engine: &EngineId,
    lane: &LaneId,
    task: &TaskId,
    policy: RetryPolicy,
    waiter: &dyn RetryWaiter,
) -> Result<bool, StateError> {
    let Ok(task_ref) = task_key(task) else {
        return Ok(false);
    };
    let own = lane_key(engine, lane);
    let keys = [task_ref.clone(), own.clone()];
    let outcome = swap_with_retry(
        state,
        &keys,
        |fresh| {
            let mut writes = Vec::new();
            let names_lane = |body: &str| {
                toml::from_str::<TaskClaim>(body)
                    .is_ok_and(|claim| &claim.engine == engine && &claim.lane == lane)
            };
            let names_task = |body: &str| {
                toml::from_str::<LaneClaim>(body).is_ok_and(|claim| &claim.task == task)
            };
            if let Some(record) = fresh.get(&task_ref)
                && names_lane(&record.body)
            {
                writes.push(RecordWrite {
                    key: task_ref.clone(),
                    expected: Some(record.version.clone()),
                    body: None,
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
    Ok(matches!(outcome, SwapOutcome::Written(_)))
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
