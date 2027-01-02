use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use bongos_checks::{DoneRecord, OwedMarker, put_done, put_marker};
use bongos_hosted_model::note::{
    EndClass, HostedNote, HostedRun, RUN_ATTEMPT_ENV, RUN_ID_ENV, RUN_URL_ENV, RunEnd, UsageReset,
    after, reached,
};
use bongos_lanes_model::{
    Author, LaneId, LaneState, LanesState, OwnerState, PickGraph, PickTask, Progress,
    ProgressLifecycle, TaskId, WaitReason,
};
use bongos_project_repo::{
    AuthoritySystem, EngineEnvironment, Fresh, HandoffBundle, HandoffSide, LandingRoute,
    LedgerAppend, LocalAuthority, Missing, RecordWrite, RefreshReport, SharedLocks, SharedState,
    SharedWrites, StateError, Swapped, Versioned,
};
use bongos_project_repo_model::authority::{
    AuthorityRecord, EngineId, Provenance, RecordKey, RetryPolicy, UnixSeconds,
};
use bongos_workflow::lifecycle::RefusalKind;
use bongos_workflow::{Refusal, RunStatus};
use futures::channel::oneshot;
use gpui::{BackgroundExecutor, Task, TestAppContext};
use parking_lot::Mutex;

use crate::LaneTarget;
use crate::dispatcher_tests::counts_tests::{profile, set_count};
use crate::dispatcher_tests::{Harness, builds, finish, harness, leaf, start, start_request};
use crate::remote_claims::{
    ClaimClass, ClaimNotes, ClaimOutcome, ClaimOwner, ClaimRequest, Decided, KeptState, LaneClaim,
    LanesAuthority, LeafNow, LeavesNow, ProgressWrite, Skip, TaskClaim, TreeOf, WorkAheadClaim,
    WorkAheadRequest, adopted_owner, claim, claim_work_ahead, decide, decide_work_ahead,
    give_back_earlier, held_claims, lane_holding, lane_key, recover, recover_work_ahead, release,
    release_held, release_work_ahead, task_ended, task_key, work_ahead_key, write_progress,
};
use crate::remote_claims::{
    ClaimResult, halted_unheld, hold_halted, publish_result, record_results, result_changes,
};
use crate::store::put_owner;
use crate::task_trees_tests::owner;
use crate::test_support::InstantWaiter;
use bongos_work_model::{Landed, ResultKind, ResultState, TaskResult};

pub(crate) type Hook = Box<dyn FnOnce(&FakeRemote) + Send>;

/// A remote shared state kept in memory: each record has a version, and a swap applies all of
/// its writes only when every record still has the version the write names.
#[derive(Default)]
pub(crate) struct FakeRemote {
    records: Mutex<HashMap<RecordKey, Versioned>>,
    next_version: Mutex<u64>,
    /// Every swap asked for, in order.
    pub(crate) swaps: Mutex<Vec<Vec<RecordWrite>>>,
    /// Every swap fails as if the remote could not be reached.
    pub(crate) unreachable: Mutex<bool>,
    /// The next swaps are lost to another writer that leaves no trace.
    pub(crate) contend: Mutex<u32>,
    /// Runs once, right before the next swap is checked: another engine's swap landing first.
    pub(crate) before_swap: Mutex<Option<Hook>>,
    /// Every read fails as if the remote could not be reached.
    pub(crate) unreadable: Mutex<bool>,
    /// The next swap lands at once but its answer waits until the gate opens.
    gate: Mutex<Option<(BackgroundExecutor, oneshot::Receiver<()>)>>,
    /// Every swap that writes no lane ref (a release) fails as if the remote could not be
    /// reached.
    refuse_releases: Mutex<bool>,
    /// The engines with a ledger ref and when each last wrote it.
    ledgers: Mutex<Vec<(EngineId, Option<UnixSeconds>)>>,
    /// How many ledger appends were asked for.
    appends: Mutex<usize>,
    /// How many fresh reads were asked for.
    pub(crate) reads: Mutex<usize>,
    /// How many times the ledger writes were read (once by each claim that passed over a task a
    /// lane holds).
    ledger_reads: Mutex<usize>,
    /// The write budget of the minute is spent.
    budget_spent: Mutex<bool>,
}

impl FakeRemote {
    /// Applies `writes` atomically, or none of them on any version mismatch.
    fn apply(&self, writes: &[RecordWrite]) -> Result<Swapped, StateError> {
        let mut records = self.records.lock();
        let matches = writes.iter().all(|write| {
            records.get(&write.key).map(|record| record.version.clone()) == write.expected
        });
        if !matches {
            return Err(StateError::Contention { attempts: 1 });
        }
        let mut versions = Vec::new();
        for write in writes {
            match &write.body {
                Some(body) => {
                    let mut next = self.next_version.lock();
                    *next += 1;
                    let version = format!("v{next}");
                    records.insert(
                        write.key.clone(),
                        Versioned {
                            version: version.clone(),
                            body: body.clone(),
                        },
                    );
                    versions.push((write.key.clone(), Some(version)));
                }
                None => {
                    records.remove(&write.key);
                    versions.push((write.key.clone(), None));
                }
            }
        }
        Ok(Swapped { versions })
    }

    pub(crate) fn put(&self, key: RecordKey, body: String) {
        let version = self
            .records
            .lock()
            .get(&key)
            .map(|record| record.version.clone());
        self.apply(&[RecordWrite {
            key,
            expected: version,
            body: Some(body),
        }])
        .unwrap();
    }

    fn snapshot(&self, keys: &[RecordKey]) -> Fresh {
        let records = self.records.lock();
        Fresh {
            records: keys
                .iter()
                .filter_map(|key| records.get(key).map(|record| (key.clone(), record.clone())))
                .collect(),
        }
    }

    pub(crate) fn body(&self, key: &RecordKey) -> Option<String> {
        self.records
            .lock()
            .get(key)
            .map(|record| record.body.clone())
    }

    fn swap_count(&self) -> usize {
        self.swaps.lock().len()
    }
}

impl SharedState for FakeRemote {
    fn read_fresh(&self, keys: &[RecordKey]) -> Task<Result<Fresh>> {
        *self.reads.lock() += 1;
        if *self.unreadable.lock() {
            return Task::ready(Err(StateError::RemoteUnreachable(
                "the remote did not answer".to_string(),
            )
            .into()));
        }
        Task::ready(Ok(self.snapshot(keys)))
    }

    fn swap(&self, writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>> {
        self.swaps.lock().push(writes.clone());
        let hook = self.before_swap.lock().take();
        if let Some(hook) = hook {
            hook(self);
        }
        if *self.unreachable.lock()
            || (*self.refuse_releases.lock()
                && writes
                    .iter()
                    .all(|write| write.body.is_none() || matches!(write.key, RecordKey::Task(_))))
        {
            return Task::ready(Err(StateError::RemoteUnreachable(
                "the remote did not answer".to_string(),
            )));
        }
        {
            let mut contend = self.contend.lock();
            if *contend > 0 {
                *contend -= 1;
                return Task::ready(Err(StateError::Contention { attempts: 1 }));
            }
        }
        let swapped = self.apply(&writes);
        let gate = self.gate.lock().take();
        match gate {
            Some((executor, gate)) => executor.spawn(async move {
                gate.await.ok();
                swapped
            }),
            None => Task::ready(swapped),
        }
    }

    fn list(
        &self,
        kind: bongos_project_repo_model::authority::RecordKind,
    ) -> Task<Result<Vec<RecordKey>>> {
        let keys = self
            .records
            .lock()
            .keys()
            .filter(|key| kind.includes(key))
            .cloned()
            .collect();
        Task::ready(Ok(keys))
    }

    fn append(&self, _append: LedgerAppend) -> Task<Result<(), StateError>> {
        *self.appends.lock() += 1;
        Task::ready(Ok(()))
    }

    fn ledger_writes(&self) -> Task<Result<Vec<(EngineId, Option<UnixSeconds>)>, StateError>> {
        *self.ledger_reads.lock() += 1;
        Task::ready(Ok(self.ledgers.lock().clone()))
    }

    fn write_budget_spent(&self) -> bool {
        *self.budget_spent.lock()
    }
}

/// An authority system whose shared state is `state`.
struct RemoteSystem {
    engine: EngineId,
    record: AuthorityRecord,
    state: Arc<FakeRemote>,
}

struct NoHandoff;

impl HandoffSide for NoHandoff {
    fn export(&self) -> Task<Result<HandoffBundle>> {
        Task::ready(Ok(HandoffBundle::default()))
    }

    fn import(&self, _bundle: HandoffBundle) -> Task<Result<()>> {
        Task::ready(Ok(()))
    }
}

impl AuthoritySystem for RemoteSystem {
    fn engine_id(&self) -> &EngineId {
        &self.engine
    }

    fn record(&self) -> &AuthorityRecord {
        &self.record
    }

    fn sentence(&self) -> String {
        "a remote in a test".to_string()
    }

    fn shared(&self) -> SharedWrites {
        SharedWrites::Remote(self.state.clone())
    }

    fn landing(&self) -> LandingRoute {
        LandingRoute::LocalQueue
    }

    fn locks(&self) -> Option<Arc<dyn SharedLocks>> {
        None
    }

    fn provenance(&self, _namespace: &str) -> Provenance {
        Provenance::Cache { at: None }
    }

    fn approvals_here(&self) -> bool {
        true
    }

    fn readiness(&self, _env: &EngineEnvironment) -> Task<Vec<Missing>> {
        Task::ready(Vec::new())
    }

    fn refresh(&self) -> Task<Result<RefreshReport>> {
        Task::ready(Ok(RefreshReport::default()))
    }

    fn handoff(&self) -> Arc<dyn HandoffSide> {
        Arc::new(NoHandoff)
    }
}

fn engine() -> EngineId {
    EngineId::new("laptop").unwrap()
}

fn other_engine() -> EngineId {
    EngineId::new("desk").unwrap()
}

fn build(index: u32) -> LaneId {
    LaneId::new("build", index)
}

fn task(id: &str) -> TaskId {
    TaskId::new(id)
}

pub(crate) fn policy() -> RetryPolicy {
    RetryPolicy {
        max: 3,
        base_delay: Duration::from_millis(10),
        max_delay: Duration::from_millis(40),
    }
}

pub(crate) fn request(lane: u32, candidates: &[&str]) -> ClaimRequest {
    ClaimRequest {
        engine: engine(),
        lane: build(lane),
        candidates: candidates.iter().map(|id| task(id)).collect(),
        runs_on: Some("laptop".to_string()),
        replaces_previous: false,
        at: Some(0),
        runner: None,
        run: None,
        leaves: BTreeMap::new(),
        previous_kept: BTreeMap::new(),
        by_person: None,
    }
}

fn tkey(id: &str) -> RecordKey {
    task_key(&task(id)).unwrap()
}

pub(crate) fn task_claim(remote: &FakeRemote, id: &str) -> Option<TaskClaim> {
    remote
        .body(&tkey(id))
        .map(|body| toml::from_str(&body).unwrap())
}

fn lane_claim(remote: &FakeRemote, engine: &EngineId, lane: &LaneId) -> Option<LaneClaim> {
    remote
        .body(&lane_key(engine, lane))
        .map(|body| toml::from_str(&body).unwrap())
}

pub(crate) async fn claim_on(remote: &Arc<FakeRemote>, request: &ClaimRequest) -> ClaimOutcome {
    let waiter = InstantWaiter::default();
    claim(remote.clone(), request, policy(), &waiter).await
}

#[gpui::test]
async fn the_first_claim_creates_the_task_ref_and_the_lane_ref(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());

    let outcome = claim_on(&remote, &request(1, &["t1"])).await;

    assert_eq!(
        outcome,
        ClaimOutcome::Claimed {
            task: task("t1"),
            adopted: false,
            taken_over: None
        }
    );
    let swaps = remote.swaps.lock().clone();
    assert_eq!(swaps.len(), 1, "one atomic change");
    let keys: Vec<RecordKey> = swaps[0].iter().map(|write| write.key.clone()).collect();
    assert_eq!(keys, [tkey("t1"), lane_key(&engine(), &build(1))]);
    assert!(
        swaps[0].iter().all(|write| write.expected.is_none()),
        "both records are expected absent: {swaps:?}"
    );
    let owner = task_claim(&remote, "t1").unwrap();
    assert_eq!(owner.engine, Some(engine()));
    assert_eq!(owner.lane, Some(build(1)));
    assert_eq!(owner.runs_on.as_deref(), Some("laptop"));
    assert_eq!(
        lane_claim(&remote, &engine(), &build(1)).unwrap().task,
        task("t1")
    );
}

#[gpui::test]
async fn an_unreachable_remote_during_the_swap_starts_nothing_and_the_lane_waits(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    *remote.unreachable.lock() = true;

    let outcome = claim_on(&remote, &request(1, &["t1"])).await;

    let ClaimOutcome::Wait { error } = &outcome else {
        panic!("expected a wait, got {outcome:?}");
    };
    assert!(matches!(error, StateError::RemoteUnreachable(_)), "{error}");
    let (state, reason) = outcome.lane_rest().unwrap();
    assert_eq!(state, LaneState::Waiting);
    assert!(
        matches!(&reason, WaitReason::Environment(text) if text.contains("cannot be reached")),
        "{reason:?}"
    );
    assert!(remote.records.lock().is_empty(), "nothing was written");
}

#[gpui::test]
async fn a_won_swap_whose_cache_write_was_lost_is_recovered_and_adopted(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let won = claim_on(&remote, &request(1, &["t1"])).await;
    assert!(matches!(won, ClaimOutcome::Claimed { adopted: false, .. }));
    // The engine crashed here: the store never got the owner record.
    let cache = LanesState::default();

    let held = recover(remote.as_ref(), &engine(), &build(1), None, None)
        .await
        .unwrap();
    assert_eq!(held, Some(task("t1")));
    let owner = adopted_owner(&cache, &one_leaf(), &build(1), &task("t1"), "now").unwrap();
    assert_eq!(owner.lane, Some(build(1)));
    assert_eq!(owner.state, OwnerState::Active);

    // Picking the task again adopts it without another swap.
    let swaps = remote.swap_count();
    let again = claim_on(&remote, &request(1, &["t1"])).await;
    assert_eq!(
        again,
        ClaimOutcome::Claimed {
            task: task("t1"),
            adopted: true,
            taken_over: None
        }
    );
    assert_eq!(remote.swap_count(), swaps);

    // Another lane recovers nothing, and a cache that knows the task is never overwritten.
    assert_eq!(
        recover(remote.as_ref(), &engine(), &build(2), None, None)
            .await
            .unwrap(),
        None
    );
    let mut known = LanesState::default();
    known.owners.insert(task("t1"), owner);
    assert!(adopted_owner(&known, &one_leaf(), &build(1), &task("t1"), "now").is_none());
}

#[gpui::test]
async fn a_retained_claim_is_shown_and_never_retaken(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let retained = TaskClaim::owned(&other_engine(), &build(2));
    let body = toml::to_string(&retained).unwrap();
    // The owner's lane ref is gone.
    remote.put(tkey("t1"), body.clone());

    let outcome = claim_on(&remote, &request(1, &["t1"])).await;

    let ClaimOutcome::Idle { reason, skipped } = &outcome else {
        panic!("expected idle, got {outcome:?}");
    };
    assert_eq!(skipped.len(), 1);
    assert_eq!(
        skipped[0].skip,
        Skip::Retained {
            engine: other_engine(),
            lane: build(2)
        }
    );
    let WaitReason::Held { reason } = reason else {
        panic!("a retained claim is held: {reason:?}");
    };
    assert!(
        reason.contains("t1") && reason.contains("a person's call"),
        "{reason}"
    );
    assert_eq!(remote.swap_count(), 0, "nothing is written");
    assert_eq!(remote.body(&tkey("t1")), Some(body.clone()));

    // With another candidate the lane takes that one, and still leaves the retained one alone.
    let outcome = claim_on(&remote, &request(1, &["t1", "t2"])).await;
    assert_eq!(
        outcome,
        ClaimOutcome::Claimed {
            task: task("t2"),
            adopted: false,
            taken_over: None
        }
    );
    assert_eq!(remote.body(&tkey("t1")), Some(body));
}

#[gpui::test]
async fn of_two_lanes_picking_one_task_one_holds_it_and_the_other_re_picks(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    // Lane 1's swap lands between lane 2's read and lane 2's swap.
    let first = request(1, &["t1", "t2"]);
    let keys = [tkey("t1"), tkey("t2"), lane_key(&engine(), &build(1))];
    *remote.before_swap.lock() = Some(Box::new(move |remote: &FakeRemote| {
        let names = keys.iter().map(RecordKey::ref_name).collect();
        let (decision, decided) = decide(&first, &names, &remote.snapshot(&keys));
        assert_eq!(decided, Decided::Take(task("t1")));
        let bongos_project_repo::Decision::Writes(writes) = decision else {
            panic!("lane 1 writes");
        };
        remote.apply(&writes).unwrap();
    }));

    let waiter = InstantWaiter::default();
    let second = claim(
        remote.clone(),
        &request(2, &["t1", "t2"]),
        policy(),
        &waiter,
    )
    .await;

    assert_eq!(
        second,
        ClaimOutcome::Claimed {
            task: task("t2"),
            adopted: false,
            taken_over: None
        }
    );
    let swaps = remote.swaps.lock().clone();
    assert_eq!(swaps.len(), 2, "lane 2 lost once, then re-picked");
    assert_eq!(swaps[0][0].key, tkey("t1"));
    assert_eq!(swaps[0][0].expected, None);
    assert_eq!(swaps[1][0].key, tkey("t2"));
    assert_eq!(waiter.delays.lock().unwrap().len(), 1);
    assert_eq!(task_claim(&remote, "t1").unwrap().lane, Some(build(1)));
    assert_eq!(task_claim(&remote, "t2").unwrap().lane, Some(build(2)));
    assert_eq!(
        lane_claim(&remote, &engine(), &build(1)).unwrap().task,
        task("t1")
    );
    assert_eq!(
        lane_claim(&remote, &engine(), &build(2)).unwrap().task,
        task("t2")
    );

    // With nothing else to take, a third lane stays idle with who holds the task.
    let third = claim_on(&remote, &request(3, &["t1"])).await;
    let ClaimOutcome::Idle { reason, skipped } = &third else {
        panic!("expected idle, got {third:?}");
    };
    assert_eq!(
        skipped[0].skip,
        Skip::Owned {
            engine: Some(engine()),
            lane: build(1)
        }
    );
    assert!(
        reason.to_string().contains("claimed by build-1"),
        "{reason}"
    );
}

#[gpui::test]
async fn contention_leaves_the_lane_idle_with_the_reason(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    *remote.contend.lock() = u32::MAX;

    let outcome = claim_on(&remote, &request(1, &["t1"])).await;

    let (state, reason) = outcome.lane_rest().unwrap();
    assert_eq!(state, LaneState::Idle);
    assert!(
        matches!(&reason, WaitReason::Other(text) if text.contains("state contention") && text.contains("after 4 tries")),
        "{reason:?}"
    );
    assert!(remote.records.lock().is_empty());
}

// The dispatcher, with the project's authority.

fn one_leaf() -> PickGraph {
    PickGraph::new(vec![task("a")], vec![leaf("a")])
}

fn finished_leaf() -> PickGraph {
    let mut tasks = vec![leaf("a")];
    finish(&mut tasks, "a");
    PickGraph::new(vec![task("a")], tasks)
}

pub(crate) fn remote_harness(remote: &Arc<FakeRemote>) -> Harness {
    remote_harness_with(remote, one_leaf())
}

fn remote_harness_with(remote: &Arc<FakeRemote>, graph: PickGraph) -> Harness {
    remote_harness_of(remote, graph, 1)
}

fn remote_harness_of(remote: &Arc<FakeRemote>, graph: PickGraph, lanes: u32) -> Harness {
    remote_harness_for(remote, harness(&builds(lanes), graph, &[]), engine())
}

/// `harness` with its project's shared state on `remote`, as engine `engine`.
pub(crate) fn remote_harness_for(
    remote: &Arc<FakeRemote>,
    harness: Harness,
    engine: EngineId,
) -> Harness {
    let system = RemoteSystem {
        engine,
        record: AuthorityRecord::default(),
        state: remote.clone(),
    };
    *harness.host.authority.borrow_mut() = Some(LanesAuthority {
        system: Arc::new(system),
        retry: policy(),
    });
    harness
}

#[gpui::test]
async fn the_dispatcher_starts_a_job_only_after_its_claim_won(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let harness = remote_harness(&remote);

    start(&harness, start_request(), cx).await;

    assert_eq!(harness.engine.job_tasks(), ["a"]);
    assert_eq!(task_claim(&remote, "a").unwrap().lane, Some(build(1)));
    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Running);
    assert_eq!(lane.runs_on.as_deref(), Some("laptop"));
    let state = harness.state();
    assert_eq!(state.owners[&task("a")].lane, Some(build(1)));
}

#[gpui::test]
async fn the_dispatcher_starts_nothing_when_the_remote_cannot_be_reached(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    *remote.unreachable.lock() = true;
    let harness = remote_harness(&remote);

    start(&harness, start_request(), cx).await;

    assert!(harness.engine.job_tasks().is_empty());
    let state = harness.state();
    assert!(
        state.owners.is_empty(),
        "no cache write: {:?}",
        state.owners
    );
    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Waiting);
    assert!(lane.job.is_none());
    assert!(
        matches!(&lane.reason, Some(WaitReason::Environment(text)) if text.contains("cannot be reached")),
        "{:?}",
        lane.reason
    );
}

#[gpui::test]
async fn the_dispatcher_adopts_a_claim_whose_cache_write_was_lost(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let won = claim_on(&remote, &request(1, &["a"])).await;
    assert!(matches!(won, ClaimOutcome::Claimed { .. }));
    let swaps = remote.swap_count();
    let harness = remote_harness(&remote);

    start(&harness, start_request(), cx).await;

    assert_eq!(harness.engine.job_tasks(), ["a"]);
    assert_eq!(
        remote.swap_count(),
        swaps,
        "the claim is adopted, not made again"
    );
    assert_eq!(harness.state().owners[&task("a")].lane, Some(build(1)));
}

#[gpui::test]
async fn the_dispatcher_leaves_a_retained_claim_to_a_person(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let retained = TaskClaim::owned(&other_engine(), &build(4));
    remote.put(tkey("a"), toml::to_string(&retained).unwrap());
    let harness = remote_harness(&remote);

    start(&harness, start_request(), cx).await;

    assert!(harness.engine.job_tasks().is_empty());
    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Idle);
    assert!(
        matches!(&lane.reason, Some(WaitReason::Held { reason }) if reason.contains("a person's call")),
        "{:?}",
        lane.reason
    );
    assert_eq!(task_claim(&remote, "a").unwrap(), retained);
}

#[gpui::test]
async fn in_transaction_claims_take_the_old_path_unchanged(cx: &mut TestAppContext) {
    let plain = harness(&builds(1), one_leaf(), &[]);
    start(&plain, start_request(), cx).await;

    let local = harness(&builds(1), one_leaf(), &[]);
    let system = LocalAuthority::new(engine(), AuthorityRecord::default());
    assert!(matches!(system.shared(), SharedWrites::InTransaction));
    *local.host.authority.borrow_mut() = Some(LanesAuthority {
        system: Arc::new(system),
        retry: policy(),
    });
    start(&local, start_request(), cx).await;

    assert_eq!(plain.engine.job_tasks(), ["a"]);
    assert_eq!(local.engine.job_tasks(), ["a"]);
    // The same records, but for the run id each job reserved.
    let normalized = |harness: &Harness| {
        let mut state = harness.state();
        for lane in state.lanes.values_mut() {
            if let Some(job) = lane.job.as_mut() {
                job.run_id = String::new();
            }
        }
        state
    };
    assert_eq!(normalized(&plain), normalized(&local));
    assert_eq!(local.lane("build", 1).runs_on, None);
}

// Releasing claims.

async fn release_on(remote: &FakeRemote, lane: u32, id: &str) -> Result<bool, StateError> {
    let waiter = InstantWaiter::default();
    release(
        remote,
        &engine(),
        &build(lane),
        &task(id),
        None,
        policy(),
        &waiter,
    )
    .await
}

#[gpui::test]
async fn a_release_deletes_both_refs_in_one_swap(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &request(1, &["t1"])).await;
    let versions = remote.snapshot(&[tkey("t1"), lane_key(&engine(), &build(1))]);
    let swaps = remote.swap_count();

    assert_eq!(release_on(&remote, 1, "t1").await, Ok(true));

    let all = remote.swaps.lock().clone();
    assert_eq!(all.len(), swaps + 1, "one atomic change");
    let deletes = &all[swaps];
    assert_eq!(deletes.len(), 2);
    for write in deletes {
        assert_eq!(write.body, None, "{write:?}");
        assert_eq!(write.expected, versions.version(&write.key), "{write:?}");
    }
    assert!(remote.records.lock().is_empty());

    // Nothing left to release writes nothing.
    assert_eq!(release_on(&remote, 1, "t1").await, Ok(false));
    assert_eq!(remote.swap_count(), swaps + 1);
}

#[gpui::test]
async fn a_release_leaves_refs_that_name_someone_else(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &request(2, &["t1"])).await;
    // Lane 1 holds t2, not t1.
    claim_on(&remote, &request(1, &["t2"])).await;
    let before = remote.snapshot(&[
        tkey("t1"),
        tkey("t2"),
        lane_key(&engine(), &build(1)),
        lane_key(&engine(), &build(2)),
    ]);

    assert_eq!(release_on(&remote, 1, "t1").await, Ok(false));

    let after = remote.snapshot(&[
        tkey("t1"),
        tkey("t2"),
        lane_key(&engine(), &build(1)),
        lane_key(&engine(), &build(2)),
    ]);
    assert_eq!(before, after);
}

#[gpui::test]
async fn a_failed_release_leaves_both_refs(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &request(1, &["t1"])).await;
    let keys = [tkey("t1"), lane_key(&engine(), &build(1))];
    let before = remote.snapshot(&keys);

    *remote.unreachable.lock() = true;
    let unreachable = release_on(&remote, 1, "t1").await;
    assert!(
        matches!(unreachable, Err(StateError::RemoteUnreachable(_))),
        "{unreachable:?}"
    );
    *remote.unreachable.lock() = false;
    *remote.contend.lock() = u32::MAX;
    let contended = release_on(&remote, 1, "t1").await;
    assert!(
        matches!(contended, Err(StateError::Contention { .. })),
        "{contended:?}"
    );

    assert_eq!(remote.snapshot(&keys), before);
}

#[gpui::test]
async fn a_release_outlasts_the_contention_that_beats_a_claim(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &request(1, &["t1"])).await;
    let lane = lane_key(&engine(), &build(1));

    // Refused once more than the claim's tries allow: a claim would give up here.
    *remote.contend.lock() = policy().max + 1;
    let released = release_on(&remote, 1, "t1").await;

    assert_eq!(released, Ok(true));
    assert!(remote.body(&tkey("t1")).is_none());
    assert!(remote.body(&lane).is_none());
}

#[gpui::test]
async fn an_ended_task_is_never_adopted(_cx: &mut TestAppContext) {
    assert!(task_ended(&finished_leaf(), &task("a")));
    assert!(!task_ended(&one_leaf(), &task("a")));
    assert!(!task_ended(&one_leaf(), &task("missing")));
    let cache = LanesState::default();
    assert!(adopted_owner(&cache, &finished_leaf(), &build(1), &task("a"), "now").is_none());
    assert!(adopted_owner(&cache, &one_leaf(), &build(1), &task("a"), "now").is_some());
}

#[gpui::test]
async fn the_dispatcher_releases_the_claim_of_a_task_that_ended(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let harness = remote_harness(&remote);
    let _started = start(&harness, start_request(), cx).await;
    assert_eq!(harness.engine.job_tasks(), ["a"]);
    assert!(task_claim(&remote, "a").is_some());

    harness.update_graph(|tasks| finish(tasks, "a"));
    let swaps = remote.swap_count();
    harness.set_run("a", RunStatus::Succeeded, cx);

    // The lane's ref is deleted and the task's stays, owned by nobody and marked done, in the
    // one swap of the release.
    assert_eq!(remote.swap_count(), swaps + 1, "one swap");
    assert!(lane_claim(&remote, &engine(), &build(1)).is_none());
    let record = task_claim(&remote, "a").unwrap();
    assert_eq!(record.owner(), None);
    assert_eq!(record.state, Some(OwnerState::Done));
    assert_eq!(record.finished, BTreeSet::from(["a".to_string()]));
    assert!(!harness.state().owners.contains_key(&task("a")));
}

// A clean stop gives every claim up: the lane waited (no job), every lane is stopped, the
// dispatcher's run ends and the task's ref names no lane any more; the lane's ref is gone.
#[gpui::test]
async fn a_clean_stop_releases_the_claims_of_the_lanes(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let harness = remote_harness(&remote);
    *harness.engine.refuse.borrow_mut() = Some(Refusal::new(
        RefusalKind::NoTaskWorktree,
        "This task has no worktree.",
        "Start the task first (task: start).",
    ));
    let started = start(&harness, start_request(), cx).await;
    assert_eq!(harness.lane("build", 1).state, LaneState::Waiting);
    assert_eq!(task_claim(&remote, "a").unwrap().lane, Some(build(1)));

    let dispatcher = started.dispatcher.as_ref().unwrap();
    cx.update(|cx| {
        dispatcher
            .stop(LaneTarget::All, Author::Person("kim".to_string()), cx)
            .unwrap()
    });
    cx.run_until_parked();

    assert_eq!(harness.lane("build", 1).state, LaneState::Stopped);
    assert!(task_claim(&remote, "a").is_none_or(|claim| claim.lane.is_none()));
    assert!(lane_claim(&remote, &engine(), &build(1)).is_none());
}

#[gpui::test]
async fn a_failed_release_keeps_the_refs_and_the_run_goes_on(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let harness = remote_harness(&remote);
    let started = start(&harness, start_request(), cx).await;
    let keys = [tkey("a"), lane_key(&engine(), &build(1))];

    *remote.unreachable.lock() = true;
    harness.update_graph(|tasks| finish(tasks, "a"));
    harness.set_run("a", RunStatus::Succeeded, cx);

    assert_eq!(remote.snapshot(&keys).records.len(), 2, "the refs stay");
    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Idle, "{:?}", lane.reason);
    assert!(lane.job.is_none());

    // The done owner stays while the claim does, so the release tried again at the next pass
    // still marks the work done.
    assert_eq!(harness.state().owners[&task("a")].state, OwnerState::Done);
    *remote.unreachable.lock() = false;
    cx.update(|cx| started.dispatcher.as_ref().unwrap().pick_now(cx));
    cx.run_until_parked();
    assert!(
        lane_claim(&remote, &engine(), &build(1)).is_none(),
        "released on the retry"
    );
    released_done(&remote, "a");
}

#[gpui::test]
async fn a_finished_task_is_not_re_adopted_after_a_crash(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    // The claim outlived its task: the engine crashed before releasing it.
    claim_on(&remote, &request(1, &["a"])).await;
    let harness = remote_harness_with(&remote, finished_leaf());

    start(&harness, start_request(), cx).await;

    assert!(harness.engine.job_tasks().is_empty());
    assert!(
        harness.state().owners.is_empty(),
        "{:?}",
        harness.state().owners
    );
    assert!(
        remote.records.lock().is_empty(),
        "the stale claim is released"
    );
}

/// Gates the next swap's answer; the returned sender opens it.
fn gate_next_swap(remote: &FakeRemote, cx: &TestAppContext) -> oneshot::Sender<()> {
    let (open, gate) = oneshot::channel();
    *remote.gate.lock() = Some((cx.background_executor.clone(), gate));
    open
}

#[gpui::test]
async fn a_won_claim_the_lane_no_longer_picks_is_released_for_the_new_pick(
    cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let graph = PickGraph::new(vec![task("a"), task("b")], vec![leaf("a"), leaf("b")]);
    let harness = remote_harness_with(&remote, graph);
    let open = gate_next_swap(&remote, cx);

    let _started = start(&harness, start_request(), cx).await;
    assert_eq!(
        task_claim(&remote, "a").unwrap().lane,
        Some(build(1)),
        "a is won"
    );
    assert!(harness.engine.job_tasks().is_empty());

    // Between the win and the lane's next evaluation, a finished.
    harness.update_graph(|tasks| finish(tasks, "a"));
    open.send(()).unwrap();
    cx.run_until_parked();

    assert_eq!(harness.engine.job_tasks(), ["b"]);
    assert!(
        task_claim(&remote, "a").is_none(),
        "the unused claim is released"
    );
    assert_eq!(task_claim(&remote, "b").unwrap().lane, Some(build(1)));
    assert_eq!(
        lane_claim(&remote, &engine(), &build(1)).unwrap().task,
        task("b")
    );
}

#[gpui::test]
async fn a_won_claim_the_lane_no_longer_picks_is_released_when_it_picks_nothing(
    cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let harness = remote_harness(&remote);
    let open = gate_next_swap(&remote, cx);

    let _started = start(&harness, start_request(), cx).await;
    assert!(task_claim(&remote, "a").is_some());

    harness.update_graph(|tasks| finish(tasks, "a"));
    open.send(()).unwrap();
    cx.run_until_parked();

    assert!(harness.engine.job_tasks().is_empty());
    assert!(harness.state().owners.is_empty());
    assert!(remote.records.lock().is_empty(), "both refs are released");
}

#[gpui::test]
async fn a_lane_that_lost_to_contention_claims_on_the_next_full_pass(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    *remote.contend.lock() = u32::MAX;
    let harness = remote_harness(&remote);
    let started = start(&harness, start_request(), cx).await;
    let dispatcher = started.dispatcher.as_ref().unwrap();
    assert!(harness.engine.job_tasks().is_empty());
    assert_eq!(harness.lane("build", 1).state, LaneState::Idle);

    *remote.contend.lock() = 0;
    // A pass that is not full leaves the declined task alone.
    cx.update(|cx| dispatcher.evaluate(false, cx));
    cx.run_until_parked();
    assert!(harness.engine.job_tasks().is_empty());

    cx.update(|cx| dispatcher.pick_now(cx));
    cx.run_until_parked();
    assert_eq!(harness.engine.job_tasks(), ["a"]);
    assert_eq!(task_claim(&remote, "a").unwrap().lane, Some(build(1)));
}

#[gpui::test]
async fn a_lane_that_waited_on_an_unreachable_remote_claims_on_the_next_full_pass(
    cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    *remote.unreachable.lock() = true;
    let harness = remote_harness(&remote);
    let started = start(&harness, start_request(), cx).await;
    assert_eq!(harness.lane("build", 1).state, LaneState::Waiting);

    *remote.unreachable.lock() = false;
    cx.update(|cx| started.dispatcher.as_ref().unwrap().pick_now(cx));
    cx.run_until_parked();

    assert_eq!(harness.engine.job_tasks(), ["a"]);
    assert_eq!(harness.lane("build", 1).state, LaneState::Running);
}

#[gpui::test]
async fn a_failed_recovery_read_leaves_the_lane_waiting_and_is_retried(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    *remote.unreadable.lock() = true;
    let harness = remote_harness(&remote);
    let started = start(&harness, start_request(), cx).await;

    assert!(harness.engine.job_tasks().is_empty());
    assert_eq!(remote.swap_count(), 0);
    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Waiting);
    assert!(
        matches!(&lane.reason, Some(WaitReason::Environment(text)) if text.contains("cannot be reached")),
        "{:?}",
        lane.reason
    );

    *remote.unreadable.lock() = false;
    cx.update(|cx| started.dispatcher.as_ref().unwrap().pick_now(cx));
    cx.run_until_parked();

    assert_eq!(harness.engine.job_tasks(), ["a"]);
}

#[gpui::test]
async fn a_claim_won_again_is_not_released_over_a_done_owner_of_its_lane(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let harness = remote_harness(&remote);
    // `a` ended on build-1 and reopened: the first pass releases its claim and clears its owner.
    harness
        .writer
        .transact(|tx| put_owner(tx, &task("a"), &owner(&build(1), OwnerState::Done)))
        .unwrap();
    // The lane claims `a` again once that release landed; the claim's answer waits.
    let open = gate_next_swap(&remote, cx);
    let _started = start(&harness, start_request(), cx).await;
    assert_eq!(
        task_claim(&remote, "a").unwrap().lane,
        Some(build(1)),
        "a is won"
    );
    assert!(harness.engine.job_tasks().is_empty());

    // Meanwhile a done owner of `a` naming build-1 shows up, kept while checks are owed; the
    // next pass sees it as it starts, then clears it once the checks are done.
    harness
        .writer
        .transact(|tx| {
            put_owner(tx, &task("a"), &owner(&build(1), OwnerState::Done))?;
            put_marker(tx, "a", &OwedMarker::default())
        })
        .unwrap();
    cx.run_until_parked();
    *harness.host.on_graph.borrow_mut() = Some(Box::new(|writer| {
        writer
            .transact(|tx| put_done(tx, "a", &done_record()))
            .unwrap();
    }));
    open.send(()).unwrap();
    cx.run_until_parked();

    assert_eq!(harness.engine.job_tasks(), ["a"]);
    assert_eq!(
        task_claim(&remote, "a").and_then(|claim| claim.lane),
        Some(build(1)),
        "the claim the job runs on is not released"
    );
    assert_eq!(
        lane_claim(&remote, &engine(), &build(1)).map(|claim| claim.task),
        Some(task("a"))
    );
}

#[gpui::test]
async fn a_won_claim_is_kept_while_the_store_cannot_be_read(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let harness = remote_harness_with(&remote, PickGraph::new(Vec::new(), Vec::new()));
    let started = start(&harness, start_request(), cx).await;
    let dispatcher = started.dispatcher.as_ref().unwrap();
    claim_on(&remote, &request(1, &["a"])).await;
    let swaps = remote.swap_count();

    cx.update(|cx| {
        dispatcher.settle_won_claim(
            &build(1),
            &task("a"),
            Err(anyhow::anyhow!("the store cannot be read")),
            cx,
        )
    });
    cx.run_until_parked();
    assert_eq!(remote.swap_count(), swaps, "nothing is released");
    assert_eq!(task_claim(&remote, "a").unwrap().lane, Some(build(1)));

    // Read again, the store shows the claim unused: it is released.
    let state = harness.state();
    cx.update(|cx| dispatcher.settle_won_claim(&build(1), &task("a"), Ok(state), cx));
    cx.run_until_parked();
    assert!(remote.records.lock().is_empty(), "both refs are released");
}

#[gpui::test]
async fn a_recovery_without_the_graph_waits_for_the_next_pass(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &request(1, &["a"])).await;
    let swaps = remote.swap_count();
    let harness = remote_harness(&remote);
    harness.host.no_graph.set(true);

    let started = start(&harness, start_request(), cx).await;

    assert!(harness.engine.job_tasks().is_empty());
    assert!(harness.state().owners.is_empty(), "nothing adopted");
    assert_eq!(remote.swap_count(), swaps, "nothing released");
    assert_eq!(task_claim(&remote, "a").unwrap().lane, Some(build(1)));

    // The graph loaded: the next pass recovers the claim and adopts it.
    harness.host.no_graph.set(false);
    cx.update(|cx| started.dispatcher.as_ref().unwrap().pick_now(cx));
    cx.run_until_parked();

    assert_eq!(harness.engine.job_tasks(), ["a"]);
    assert_eq!(
        remote.swap_count(),
        swaps,
        "the claim is adopted, not made again"
    );
    assert_eq!(harness.state().owners[&task("a")].lane, Some(build(1)));
}

#[gpui::test]
async fn a_lane_waits_to_claim_a_task_whose_release_is_in_flight(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    // The claim outlived its task: the recovery releases it, and the release's answer waits.
    claim_on(&remote, &request(1, &["a"])).await;
    let harness = remote_harness_with(&remote, finished_leaf());
    let open = gate_next_swap(&remote, cx);
    let started = start(&harness, start_request(), cx).await;
    let dispatcher = started.dispatcher.as_ref().unwrap();
    let swaps = remote.swap_count();

    // The task reopens while its release is in flight: the lane does not claim it yet.
    harness.update_graph(|tasks| {
        for task in tasks.iter_mut() {
            if task.id.0 == "a" {
                *task = leaf("a");
            }
        }
    });
    cx.update(|cx| dispatcher.pick_now(cx));
    cx.run_until_parked();
    assert!(harness.engine.job_tasks().is_empty());
    assert_eq!(
        remote.swap_count(),
        swaps,
        "no claim while the release is in flight"
    );

    // The release lands: the lane claims the task again and starts it.
    open.send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(harness.engine.job_tasks(), ["a"]);
    assert_eq!(task_claim(&remote, "a").unwrap().lane, Some(build(1)));
}

fn done_record() -> DoneRecord {
    DoneRecord {
        tree_key: "tree".to_string(),
        generation: 1,
        at: crate::test_support::SINCE.to_string(),
        evidence: Vec::new(),
    }
}

// The claims the lanes hold, and the passes that release the others.

#[gpui::test]
async fn the_lanes_hold_what_the_picker_keeps_from_other_lanes(_cx: &mut TestAppContext) {
    let mut state = LanesState::default();
    let named = [
        ("active", OwnerState::Active, 1),
        ("halted", OwnerState::Halted, 1),
        ("stopped", OwnerState::Stopped, 1),
        ("stopped-gone", OwnerState::Stopped, 3),
        ("ahead", OwnerState::Ahead, 2),
        ("ahead-gone", OwnerState::Ahead, 3),
        ("halted-gone", OwnerState::Halted, 3),
        ("done", OwnerState::Done, 1),
    ];
    for (id, owner_state, lane) in named {
        state
            .owners
            .insert(task(id), owner(&build(lane), owner_state));
    }
    let mut prepared = owner(&build(2), OwnerState::Prepared);
    prepared.lane = None;
    state.owners.insert(task("prepared"), prepared);

    let held = held_claims(&state, |lane| lane.index <= 2);

    let expected: BTreeSet<(TaskId, LaneId)> = [
        ("active", 1),
        ("halted", 1),
        ("stopped", 1),
        ("ahead", 2),
        ("halted-gone", 3),
    ]
    .into_iter()
    .map(|(id, lane)| (task(id), build(lane)))
    .collect();
    assert_eq!(held, expected);
}

#[gpui::test]
async fn a_claim_that_replaces_the_lanes_previous_task_deletes_its_ref_in_the_same_swap(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &request(1, &["t1"])).await;
    let t1 = remote.snapshot(&[tkey("t1")]);
    let swaps = remote.swap_count();

    let mut next = request(1, &["t2"]);
    next.replaces_previous = true;
    let outcome = claim_on(&remote, &next).await;

    assert_eq!(
        outcome,
        ClaimOutcome::Claimed {
            task: task("t2"),
            adopted: false,
            taken_over: None
        }
    );
    let all = remote.swaps.lock().clone();
    assert_eq!(all.len(), swaps + 1, "one atomic change");
    let delete = all[swaps]
        .iter()
        .find(|write| write.key == tkey("t1"))
        .expect("the previous task's ref is in the swap");
    assert_eq!(delete.body, None);
    assert_eq!(
        delete.expected,
        t1.version(&tkey("t1")),
        "at the version read"
    );
    assert!(task_claim(&remote, "t1").is_none());
    assert_eq!(task_claim(&remote, "t2").unwrap().lane, Some(build(1)));
    assert_eq!(
        lane_claim(&remote, &engine(), &build(1)).unwrap().task,
        task("t2")
    );

    // Another lane picking t1 now takes it: nothing retains it.
    let other = claim_on(&remote, &request(2, &["t1"])).await;
    assert!(matches!(other, ClaimOutcome::Claimed { .. }), "{other:?}");
}

#[gpui::test]
async fn a_claim_leaves_the_previous_task_alone_unless_it_still_names_the_lane(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &request(1, &["t1"])).await;
    // Another engine's lane took t1 since (a person broke the claim).
    let theirs = TaskClaim::owned(&other_engine(), &build(1));
    remote.put(tkey("t1"), toml::to_string(&theirs).unwrap());

    let mut next = request(1, &["t2"]);
    next.replaces_previous = true;
    claim_on(&remote, &next).await;
    assert_eq!(task_claim(&remote, "t1").unwrap(), theirs);

    // A lane that still holds a task in the store replaces nothing.
    claim_on(&remote, &request(2, &["t3"])).await;
    claim_on(&remote, &request(2, &["t4"])).await;
    assert_eq!(task_claim(&remote, "t3").unwrap().lane, Some(build(2)));
}

#[gpui::test]
async fn a_release_leaves_another_engines_claim_on_the_task(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &request(1, &["t1"])).await;
    let theirs = TaskClaim::owned(&other_engine(), &build(1));
    remote.put(tkey("t1"), toml::to_string(&theirs).unwrap());

    assert_eq!(release_on(&remote, 1, "t1").await, Ok(true));

    assert_eq!(task_claim(&remote, "t1").unwrap(), theirs);
    assert!(lane_claim(&remote, &engine(), &build(1)).is_none());
}

#[gpui::test]
async fn a_won_claim_not_taken_over_a_done_owner_of_its_lane_is_released(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let harness = remote_harness(&remote);
    let open = gate_next_swap(&remote, cx);
    let _started = start(&harness, start_request(), cx).await;
    assert_eq!(
        task_claim(&remote, "a").unwrap().lane,
        Some(build(1)),
        "a is won"
    );

    // Meanwhile a done owner of `a` naming build-1 shows up and stays, as checks are owed.
    harness
        .writer
        .transact(|tx| {
            put_owner(tx, &task("a"), &owner(&build(1), OwnerState::Done))?;
            put_marker(tx, "a", &OwedMarker::default())
        })
        .unwrap();
    open.send(()).unwrap();
    cx.run_until_parked();

    assert!(harness.engine.job_tasks().is_empty());
    assert!(
        remote.records.lock().is_empty(),
        "the claim the lane did not take is released"
    );
}

#[gpui::test]
async fn a_task_that_ends_again_after_reopening_is_released_again(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let harness = remote_harness(&remote);
    let started = start(&harness, start_request(), cx).await;
    harness.update_graph(|tasks| finish(tasks, "a"));
    harness.set_run("a", RunStatus::Succeeded, cx);
    let released = task_claim(&remote, "a").unwrap();
    assert_eq!(released.owner(), None);
    assert_eq!(
        released.state,
        Some(OwnerState::Done),
        "released once, done"
    );

    // `a` reopens: its done marker no longer holds, so the lane claims it again and the job
    // ends before any other pass.
    harness.update_graph(|tasks| {
        for task in tasks.iter_mut() {
            if task.id.0 == "a" {
                *task = reopened(leaf("a"));
            }
        }
    });
    cx.update(|cx| started.dispatcher.as_ref().unwrap().pick_now(cx));
    cx.run_until_parked();
    assert_eq!(harness.engine.job_tasks(), ["a", "a"]);
    assert_eq!(task_claim(&remote, "a").unwrap().lane, Some(build(1)));

    harness.update_graph(|tasks| finish(tasks, "a"));
    harness.set_run("a", RunStatus::Succeeded, cx);

    let released = task_claim(&remote, "a").unwrap();
    assert_eq!(released.owner(), None, "released again");
    assert_eq!(released.state, Some(OwnerState::Done));
    assert_eq!(released.finished, BTreeSet::from(["a".to_string()]));
}

/// `task` opened again after its work was done: a todo that started is open.
fn reopened(mut task: PickTask) -> PickTask {
    task.open_started = true;
    task
}

#[gpui::test]
async fn a_lane_that_moves_to_the_next_task_leaves_no_claim_on_the_last(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let graph = PickGraph::new(vec![task("a"), task("b")], vec![leaf("a"), leaf("b")]);
    let harness = remote_harness_with(&remote, graph);
    let _started = start(&harness, start_request(), cx).await;
    assert_eq!(harness.engine.job_tasks(), ["a"]);

    // Every release fails: only the swap that takes `b` can release `a`'s ref, which keeps the
    // done record of `a` (its done owner stays while the claim is held).
    *remote.refuse_releases.lock() = true;
    harness.update_graph(|tasks| finish(tasks, "a"));
    harness.set_run("a", RunStatus::Succeeded, cx);

    assert_eq!(harness.engine.job_tasks(), ["a", "b"]);
    released_done(&remote, "a");
    assert_eq!(task_claim(&remote, "b").unwrap().lane, Some(build(1)));
    assert_eq!(
        lane_claim(&remote, &engine(), &build(1)).unwrap().task,
        task("b")
    );
}

#[gpui::test]
async fn a_prepared_tasks_claim_is_released_for_the_lane_that_takes_it(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    // build-2 prepared `a` and holds its claim; the prepared owner names no lane.
    claim_on(&remote, &request(2, &["a"])).await;
    let harness = remote_harness_of(&remote, one_leaf(), 2);
    let mut prepared = owner(&build(2), OwnerState::Prepared);
    prepared.lane = None;
    harness
        .writer
        .transact(|tx| put_owner(tx, &task("a"), &prepared))
        .unwrap();

    start(&harness, start_request(), cx).await;

    assert_eq!(harness.engine.job_tasks(), ["a"]);
    let taker = task_claim(&remote, "a").unwrap().lane.unwrap();
    assert_eq!(harness.state().owners[&task("a")].lane, Some(taker.clone()));
    assert_eq!(
        lane_claim(&remote, &engine(), &taker).unwrap().task,
        task("a")
    );
    // The lane that prepared it and did not take it holds no claim on it.
    for lane in [build(1), build(2)] {
        if lane != taker {
            assert!(lane_claim(&remote, &engine(), &lane).is_none());
        }
    }
}

#[gpui::test]
async fn a_stopped_task_of_a_lane_that_no_longer_exists_is_released_and_taken(
    cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    // build-3 held `a` when the count went down to 1: its owner stopped and its record went.
    claim_on(&remote, &request(3, &["a"])).await;
    let harness = remote_harness(&remote);
    harness
        .writer
        .transact(|tx| put_owner(tx, &task("a"), &owner(&build(3), OwnerState::Stopped)))
        .unwrap();

    start(&harness, start_request(), cx).await;

    assert_eq!(harness.engine.job_tasks(), ["a"]);
    assert_eq!(task_claim(&remote, "a").unwrap().lane, Some(build(1)));
    assert!(lane_claim(&remote, &engine(), &build(3)).is_none());
}

#[gpui::test]
async fn a_restart_releases_a_claim_whose_done_owner_was_cleared(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    // The engine stopped after `a` ended and its done owner was cleared, before the release.
    claim_on(&remote, &request(1, &["a"])).await;
    let mut tasks = vec![leaf("a"), leaf("b")];
    finish(&mut tasks, "a");
    let harness = remote_harness_with(&remote, PickGraph::new(vec![task("a"), task("b")], tasks));

    start(&harness, start_request(), cx).await;

    assert_eq!(harness.engine.job_tasks(), ["b"]);
    assert!(task_claim(&remote, "a").is_none());
    assert_eq!(task_claim(&remote, "b").unwrap().lane, Some(build(1)));
}

#[gpui::test]
async fn a_finished_task_turns_done_even_when_the_next_claim_cannot_be_made(
    cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let graph = PickGraph::new(vec![task("a"), task("b")], vec![leaf("a"), leaf("b")]);
    let harness = remote_harness_with(&remote, graph);
    let started = start(&harness, start_request(), cx).await;
    assert_eq!(harness.engine.job_tasks(), ["a"]);

    // The job ends while the graph cannot be read, so its owner stays active; the lane turns it
    // done at its next pick, whose claim on `b` cannot reach the remote.
    harness.host.no_graph.set(true);
    harness.set_run("a", RunStatus::Succeeded, cx);
    assert_eq!(harness.state().owners[&task("a")].state, OwnerState::Active);
    harness.update_graph(|tasks| finish(tasks, "a"));
    harness.host.no_graph.set(false);
    *remote.unreachable.lock() = true;
    *remote.unreadable.lock() = true;
    let dispatcher = started.dispatcher.as_ref().unwrap();
    cx.update(|cx| dispatcher.pick_now(cx));
    cx.run_until_parked();

    assert_eq!(harness.engine.job_tasks(), ["a"]);
    assert!(
        harness
            .state()
            .owners
            .get(&task("a"))
            .is_none_or(|owner| owner.state == OwnerState::Done),
        "{:?}",
        harness.state().owners
    );
    assert!(task_claim(&remote, "a").is_some(), "kept while unreachable");

    // Reachable again: the next pass releases `a`, still marked done, and the lane claims `b`.
    *remote.unreachable.lock() = false;
    *remote.unreadable.lock() = false;
    cx.update(|cx| dispatcher.pick_now(cx));
    cx.run_until_parked();
    assert_eq!(harness.engine.job_tasks(), ["a", "b"]);
    released_done(&remote, "a");
}

#[gpui::test]
async fn a_lane_that_resumes_its_released_stopped_task_claims_it_before_its_job(
    cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let graph = PickGraph::new(vec![task("a"), task("b")], vec![leaf("a"), leaf("b")]);
    let harness = remote_harness_of(&remote, graph, 2);
    let profile = profile(&[("build", 2)], cx);
    let _started = start(&harness, start_request(), cx).await;
    let lane_of = |id: &str| harness.state().owners[&task(id)].lane.clone().unwrap();
    assert_eq!(lane_of("b"), build(2));

    // The count goes down to 1: build-2 stops after its job, its task stopped with it, and the
    // claim of b is released.
    set_count(&profile, "build", 1, cx);
    harness.set_run("b", RunStatus::Succeeded, cx);
    assert_eq!(
        harness.state().owners[&task("b")].state,
        OwnerState::Stopped
    );
    // Released: no owner, the stopped state kept for whoever takes it.
    let released = task_claim(&remote, "b").unwrap();
    assert_eq!(released.owner(), None, "released");
    assert_eq!(released.state, Some(OwnerState::Stopped));
    assert!(lane_claim(&remote, &engine(), &build(2)).is_none());

    // Raised again, build-2 resumes b: its claim is swapped before the job starts.
    let open = gate_next_swap(&remote, cx);
    set_count(&profile, "build", 2, cx);
    assert_eq!(task_claim(&remote, "b").unwrap().lane, Some(build(2)));
    assert_eq!(
        harness.engine.job_tasks(),
        ["a", "b"],
        "no job before the win"
    );

    open.send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(harness.engine.job_tasks(), ["a", "b", "b"]);
    assert_eq!(lane_of("b"), build(2));
}

// Losing a task to another engine, and the claims shown to a person.

/// `SINCE` in Unix seconds, the time the test host answers.
fn since() -> UnixSeconds {
    chrono::DateTime::parse_from_rfc3339(crate::test_support::SINCE)
        .unwrap()
        .timestamp() as u64
}

/// Puts on `remote` the claim of `lane` on `engine` on `id`: both its refs, as that engine's
/// swap would have.
fn held_by(remote: &FakeRemote, engine: &EngineId, lane: &LaneId, id: &str) {
    let claim = TaskClaim::owned(engine, lane);
    remote.put(tkey(id), toml::to_string(&claim).unwrap());
    let held = LaneClaim {
        task: task(id),
        work_ahead: false,
        runs_on: None,
        progress: None,
    };
    remote.put(lane_key(engine, lane), toml::to_string(&held).unwrap());
}

fn two_leaves() -> PickGraph {
    PickGraph::new(vec![task("a"), task("b")], vec![leaf("a"), leaf("b")])
}

/// The text of a lane's reason, held or not.
fn reason_text(reason: &Option<WaitReason>) -> String {
    match reason {
        Some(WaitReason::Held { reason } | WaitReason::Other(reason)) => reason.clone(),
        other => panic!("expected a reason with text, got {other:?}"),
    }
}

#[gpui::test]
async fn a_lane_whose_first_candidate_another_engine_holds_starts_the_next(
    cx: &mut TestAppContext,
) {
    // Without a remote, the lane's first pick is `a`.
    let plain = harness(&builds(1), two_leaves(), &[]);
    start(&plain, start_request(), cx).await;
    assert_eq!(plain.engine.job_tasks(), ["a"]);

    let remote = Arc::new(FakeRemote::default());
    held_by(&remote, &other_engine(), &build(1), "a");
    let harness = remote_harness_with(&remote, two_leaves());

    let started = start(&harness, start_request(), cx).await;

    assert_eq!(harness.engine.job_tasks(), ["b"]);
    let swaps = remote.swaps.lock().clone();
    assert_eq!(swaps.len(), 1, "one claim, of b: {swaps:?}");
    assert_eq!(swaps[0][0].key, tkey("b"));
    assert_eq!(task_claim(&remote, "b").unwrap().engine, Some(engine()));
    assert_eq!(
        task_claim(&remote, "a").unwrap().engine,
        Some(other_engine())
    );
    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Running);
    assert_eq!(harness.state().owners[&task("b")].lane, Some(build(1)));
    assert!(!harness.state().owners.contains_key(&task("a")));

    // A later pass does not ask for `a` again.
    cx.update(|cx| started.dispatcher.as_ref().unwrap().evaluate(false, cx));
    cx.run_until_parked();
    assert_eq!(remote.swap_count(), 1);
    assert_eq!(harness.engine.job_tasks(), ["b"]);
}

#[gpui::test]
async fn a_lane_with_every_candidate_held_stays_idle_with_the_reason(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    held_by(&remote, &other_engine(), &build(1), "a");
    held_by(&remote, &other_engine(), &build(2), "b");
    *remote.ledgers.lock() = vec![(other_engine(), Some(since() - 40 * 60))];
    let harness = remote_harness_with(&remote, two_leaves());

    let started = start(&harness, start_request(), cx).await;

    assert!(harness.engine.job_tasks().is_empty());
    assert_eq!(remote.swap_count(), 0, "nothing is written");
    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Idle);
    assert!(lane.job.is_none());
    let text = reason_text(&lane.reason);
    assert!(
        text.starts_with(crate::remote_claims::EVERY_CANDIDATE_HELD),
        "{text}"
    );
    assert!(
        text.contains("a is claimed by build-1 on desk (engine desk, wrote 40m ago)"),
        "{text}"
    );
    assert!(
        text.contains("b is claimed by build-2 on desk (engine desk, wrote 40m ago)"),
        "{text}"
    );

    // Evaluated again, the lane still takes nothing and names the holder.
    let dispatcher = started.dispatcher.as_ref().unwrap();
    cx.update(|cx| dispatcher.evaluate(false, cx));
    cx.run_until_parked();
    assert!(harness.engine.job_tasks().is_empty());
    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Idle);
    assert!(
        reason_text(&lane.reason).contains("on desk"),
        "{:?}",
        lane.reason
    );

    // Once the holder released `b`, the next full pass takes it.
    remote.records.lock().remove(&tkey("b"));
    cx.update(|cx| dispatcher.pick_now(cx));
    cx.run_until_parked();
    assert_eq!(harness.engine.job_tasks(), ["b"]);
}

#[gpui::test]
async fn a_lane_that_passed_over_its_own_engines_retained_claim_settles_on_the_next(
    cx: &mut TestAppContext,
) {
    // A lane of this engine that no longer exists keeps the claim of `a`, the first pick.
    let remote = Arc::new(FakeRemote::default());
    let retained = TaskClaim::owned(&engine(), &build(4));
    remote.put(tkey("a"), toml::to_string(&retained).unwrap());
    let harness = remote_harness_with(&remote, two_leaves());

    let started = start(&harness, start_request(), cx).await;

    assert_eq!(harness.engine.job_tasks(), ["b"]);
    assert_eq!(remote.swap_count(), 1, "one claim, of b");
    assert_eq!(*remote.ledger_reads.lock(), 1, "one claim passed over a");
    assert_eq!(task_claim(&remote, "a").unwrap(), retained);
    assert_eq!(task_claim(&remote, "b").unwrap().lane, Some(build(1)));
    assert_eq!(harness.lane("build", 1).state, LaneState::Running);

    // A later pass that is not full claims nothing more.
    let reads = *remote.reads.lock();
    cx.update(|cx| started.dispatcher.as_ref().unwrap().evaluate(false, cx));
    cx.run_until_parked();
    assert_eq!(remote.swap_count(), 1);
    assert_eq!(*remote.ledger_reads.lock(), 1);
    assert_eq!(*remote.reads.lock(), reads);
    assert_eq!(harness.engine.job_tasks(), ["b"]);
}

#[gpui::test]
async fn a_lane_whose_full_batch_of_candidates_is_held_tries_the_next_batch_then_stops(
    cx: &mut TestAppContext,
) {
    // Twenty tasks, every one held by another engine: a first claim of sixteen, then one of the
    // last four, and no more.
    let ids: Vec<String> = (0..20).map(|index| format!("t{index:02}")).collect();
    let graph = PickGraph::new(
        ids.iter().map(|id| task(id)).collect(),
        ids.iter().map(|id| leaf(id)),
    );
    let remote = Arc::new(FakeRemote::default());
    for (index, id) in ids.iter().enumerate() {
        held_by(&remote, &other_engine(), &build(index as u32 + 1), id);
    }
    let harness = remote_harness_with(&remote, graph);

    let started = start(&harness, start_request(), cx).await;

    assert!(harness.engine.job_tasks().is_empty());
    assert_eq!(remote.swap_count(), 0, "nothing is written");
    assert_eq!(
        *remote.ledger_reads.lock(),
        2,
        "two claims, the batch and the rest"
    );
    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Idle);
    let text = reason_text(&lane.reason);
    assert!(
        text.starts_with(crate::remote_claims::EVERY_CANDIDATE_HELD),
        "{text}"
    );
    for id in &ids {
        assert!(
            text.contains(&format!("{id} is claimed by")),
            "{id}: {text}"
        );
    }

    // A later pass that is not full claims nothing more.
    let reads = *remote.reads.lock();
    cx.update(|cx| started.dispatcher.as_ref().unwrap().evaluate(false, cx));
    cx.run_until_parked();
    assert_eq!(*remote.ledger_reads.lock(), 2);
    assert_eq!(*remote.reads.lock(), reads);
    assert!(harness.engine.job_tasks().is_empty());
}

#[gpui::test]
async fn a_candidate_that_cannot_be_claimed_is_not_shown_as_held(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    remote.put(tkey("a"), "not a claim".to_string());
    let harness = remote_harness(&remote);

    let started = start(&harness, start_request(), cx).await;

    assert!(harness.engine.job_tasks().is_empty());
    // The lane's next pick leaves `a` without saying anybody holds it.
    cx.update(|cx| started.dispatcher.as_ref().unwrap().evaluate(false, cx));
    cx.run_until_parked();
    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Idle);
    assert!(
        matches!(&lane.reason, Some(WaitReason::Other(text)) if text.contains("a cannot be claimed")),
        "{:?}",
        lane.reason
    );
}

/// A pick extension that assigns `build-1` a job on task `a` whenever it is free, writing its
/// own record of the job in the same transaction.
#[derive(Default)]
struct TaskExtension {
    asked: Mutex<usize>,
}

/// The namespace the task extension keeps its records in.
const TASK_EXTENSION: &str = "task-extension";

impl crate::pick_extension::PickExtension for TaskExtension {
    fn before_pick(
        &self,
        tx: &mut bongos_project_repo::StateTx,
        lane: &LaneId,
    ) -> crate::pick_extension::ExtensionPick {
        *self.asked.lock() += 1;
        if lane != &build(1) {
            return crate::pick_extension::ExtensionPick::Pass;
        }
        tx.kv(TASK_EXTENSION)
            .put(&lane.to_string(), toml::Value::String("a".to_string()))
            .unwrap();
        crate::pick_extension::ExtensionPick::Assign(bongos_lanes_model::Assignment {
            work: bongos_lanes_model::AssignedWork::Extension {
                kind: "queue".to_string(),
                task: Some(task("a")),
                payload: Default::default(),
                tree: None,
            },
            workflow: "w".to_string(),
            inputs: Vec::new(),
            rank: bongos_lanes_model::RankKey { levels: Vec::new() },
            reason: "queue item".to_string(),
            owner_change: Vec::new(),
            refresh_first: false,
            refresh: None,
            run_id: None,
            unattended: None,
            exemptions: Vec::new(),
            work_ahead: None,
        })
    }
}

fn extension_record(harness: &Harness) -> Option<toml::Value> {
    harness
        .writer
        .read(|read| read.kv(TASK_EXTENSION).get("build-1"))
        .unwrap()
}

#[gpui::test]
async fn a_pick_extension_assignment_claims_before_it_starts(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let harness = remote_harness(&remote);
    let extension = Arc::new(TaskExtension::default());
    cx.update(|cx| crate::pick_extension::PickExtensions::register(extension.clone(), cx));
    let open = gate_next_swap(&remote, cx);

    let started = start(&harness, start_request(), cx).await;

    // The claim landed but its answer waits: no job, and the extension's write was rolled back.
    assert_eq!(task_claim(&remote, "a").unwrap().lane, Some(build(1)));
    assert!(
        harness.engine.job_tasks().is_empty(),
        "no job before the win"
    );
    assert!(harness.lane("build", 1).job.is_none());
    assert_eq!(extension_record(&harness), None);

    open.send(()).unwrap();
    cx.run_until_parked();

    assert_eq!(harness.engine.job_tasks(), ["a"]);
    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Running);
    assert_eq!(lane.runs_on.as_deref(), Some("laptop"));
    assert_eq!(lane.job.unwrap().extension.as_deref(), Some("queue"));
    assert_eq!(
        extension_record(&harness),
        Some(toml::Value::String("a".to_string()))
    );
    assert_eq!(remote.swap_count(), 1);

    // The claim is kept while the job runs.
    cx.update(|cx| started.dispatcher.as_ref().unwrap().pick_now(cx));
    cx.run_until_parked();
    assert_eq!(task_claim(&remote, "a").unwrap().lane, Some(build(1)));
    assert_eq!(
        lane_claim(&remote, &engine(), &build(1)).unwrap().task,
        task("a")
    );
    assert_eq!(remote.swap_count(), 1);
}

#[gpui::test]
async fn a_pick_extension_assignment_on_a_task_another_engine_holds_starts_nothing(
    cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    held_by(&remote, &other_engine(), &build(1), "a");
    let harness = remote_harness(&remote);
    let extension = Arc::new(TaskExtension::default());
    cx.update(|cx| crate::pick_extension::PickExtensions::register(extension.clone(), cx));

    start(&harness, start_request(), cx).await;

    assert!(harness.engine.job_tasks().is_empty());
    assert_eq!(remote.swap_count(), 0);
    assert_eq!(extension_record(&harness), None);
    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Idle);
    assert!(
        reason_text(&lane.reason).contains("a is claimed by build-1 on desk"),
        "{:?}",
        lane.reason
    );
}

#[gpui::test]
async fn a_claim_shows_its_engines_last_ledger_write_and_is_never_released_by_age(
    cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    held_by(&remote, &other_engine(), &build(1), "a");
    *remote.ledgers.lock() = vec![
        (other_engine(), Some(since() - 40 * 60)),
        (engine(), Some(since() - 2 * 60)),
    ];
    let harness = remote_harness_of(&remote, PickGraph::new(vec![task("a")], vec![leaf("a")]), 1);

    let started = start(&harness, start_request(), cx).await;

    let lane = harness.lane("build", 1);
    assert_eq!(lane.state, LaneState::Idle);
    assert!(
        reason_text(&lane.reason)
            .contains("a is claimed by build-1 on desk (engine desk, wrote 40m ago)"),
        "{:?}",
        lane.reason
    );
    // A claim of this machine's engine says so.
    let mine = crate::remote_claims::holder_written(
        &engine(),
        &engine(),
        &Ok(remote.ledgers.lock().clone()),
        Some(since()),
    );
    assert_eq!(mine, "this PC, wrote 2m ago");
    // With no time now, no age is made up.
    let unknown = crate::remote_claims::holder_written(
        &other_engine(),
        &engine(),
        &Ok(remote.ledgers.lock().clone()),
        None,
    );
    assert_eq!(unknown, "engine desk, last write unknown");

    // Thirty days on, with full passes between, the claim is still held and nothing was written.
    let swaps = remote.swap_count();
    let later = chrono::DateTime::parse_from_rfc3339(crate::test_support::SINCE).unwrap()
        + chrono::Duration::days(30);
    *harness.host.now.borrow_mut() = Some(later.to_rfc3339());
    let dispatcher = started.dispatcher.as_ref().unwrap();
    for _ in 0..3 {
        cx.update(|cx| dispatcher.pick_now(cx));
        cx.run_until_parked();
    }

    assert_eq!(
        remote.swap_count(),
        swaps,
        "no claim is released or written"
    );
    assert_eq!(*remote.appends.lock(), 0, "no ledger write");
    assert_eq!(
        task_claim(&remote, "a").unwrap().engine,
        Some(other_engine())
    );
    assert_eq!(
        lane_claim(&remote, &other_engine(), &build(1))
            .unwrap()
            .task,
        task("a")
    );
    assert!(harness.engine.job_tasks().is_empty());
    let lane = harness.lane("build", 1);
    assert!(
        reason_text(&lane.reason).contains("(engine desk, wrote 30d ago)"),
        "{:?}",
        lane.reason
    );
}

// Opening the project's authority for its lanes.

/// A project repository in `root` whose project file has the `[authority]` table `table`, read
/// from its store; nothing runs git.
fn repo_with_authority(
    root: &tempfile::TempDir,
    table: Option<toml::Table>,
) -> bongos_project_repo::ProjectRepo {
    let folder = root.path().join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let location = bongos_project_repo::Location {
        id: "project-1".to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    };
    let writer = Arc::new(
        bongos_project_repo::StateStore::open_writer_with_hooks(
            &location,
            &bongos_project_repo::StateApplyHooks::new(),
        )
        .unwrap(),
    );
    let mut project = bongos_work_model::ProjectFile::new("Invoicing");
    if let Some(table) = table {
        project.extra.insert(
            bongos_project_repo::AUTHORITY_NAMESPACE.to_string(),
            toml::Value::Table(table),
        );
    }
    writer.set_definitions(Arc::new(bongos_project_repo_model::DefinitionTree {
        project: Some(project),
        ..Default::default()
    }));
    let git = bongos_project_repo::Git::at(std::path::PathBuf::from("git"));
    bongos_project_repo::ProjectRepo::new(location, git)
        .with_state(bongos_project_repo::StateHandle::Writer(writer))
}

fn authority_settings() -> bongos_project_repo::AuthoritySettings {
    bongos_project_repo::AuthoritySettings {
        enabled: true,
        retry_default: policy(),
        fresh_seconds: 10,
        refresh_interval_seconds: 60,
        max_writes_per_minute: 6,
    }
}

#[gpui::test]
async fn the_lanes_host_opens_a_remote_authority_of_its_project(_cx: &mut TestAppContext) {
    use crate::dispatcher::LanesHost as _;

    let root = tempfile::TempDir::new().unwrap();
    let repo = repo_with_authority(&root, Some(toml::toml! { system = "remote" }));
    let systems = bongos_project_repo::AuthoritySystems::new();
    let state = Arc::new(FakeRemote::default());
    systems.register(
        "remote",
        Arc::new(
            move |open: bongos_project_repo::AuthorityOpen| -> Result<Arc<dyn AuthoritySystem>> {
                Ok(Arc::new(RemoteSystem {
                    engine: open.engine,
                    record: open.record,
                    state: state.clone(),
                }))
            },
        ),
    );
    let mut host = crate::host::ProjectLanesHost::new(repo);
    assert!(host.authority().is_none());

    host.open_project_authority(&authority_settings(), &systems, || Ok(engine()))
        .unwrap();

    let authority = host.authority().expect("the remote authority is open");
    assert_eq!(authority.system.engine_id(), &engine());
    assert!(matches!(authority.system.shared(), SharedWrites::Remote(_)));
}

#[gpui::test]
async fn the_lanes_host_of_a_local_project_opens_nothing(_cx: &mut TestAppContext) {
    use crate::dispatcher::LanesHost as _;

    for table in [None, Some(toml::toml! { system = "local" })] {
        let root = tempfile::TempDir::new().unwrap();
        let repo = repo_with_authority(&root, table);
        let mut host = crate::host::ProjectLanesHost::new(repo.clone());

        host.open_project_authority(
            &authority_settings(),
            &bongos_project_repo::AuthoritySystems::new(),
            || panic!("a local project asks for no engine id"),
        )
        .unwrap();

        assert!(host.authority().is_none());
        assert!(repo.opened_authority().is_none());
    }
}

#[gpui::test]
async fn the_lanes_refuse_a_shared_authority_that_cannot_be_opened(_cx: &mut TestAppContext) {
    use crate::dispatcher::LanesHost as _;

    let root = tempfile::TempDir::new().unwrap();
    let repo = repo_with_authority(&root, Some(toml::toml! { system = "remote" }));
    let failing = bongos_project_repo::AuthoritySystems::new();
    failing.register(
        "remote",
        Arc::new(
            |_: bongos_project_repo::AuthorityOpen| -> Result<Arc<dyn AuthoritySystem>> {
                anyhow::bail!("the remote cannot be reached")
            },
        ),
    );

    // A failing open, an unknown system, no engine id and no settings all refuse the lanes.
    let refusals = [
        crate::host::lanes_host_with_authority(
            repo.clone(),
            Some(&authority_settings()),
            &failing,
            || Ok(engine()),
        ),
        crate::host::lanes_host_with_authority(
            repo.clone(),
            Some(&authority_settings()),
            &bongos_project_repo::AuthoritySystems::new(),
            || Ok(engine()),
        ),
        crate::host::lanes_host_with_authority(
            repo.clone(),
            Some(&authority_settings()),
            &failing,
            || anyhow::bail!("no engine id"),
        ),
        crate::host::lanes_host_with_authority(repo.clone(), None, &failing, || Ok(engine())),
    ];
    for refused in refusals {
        let error = refused.err().expect("the lanes are refused");
        assert!(
            format!("{error:#}").contains("never fall back to local claims"),
            "{error:#}"
        );
    }
    assert!(repo.opened_authority().is_none());

    // With project authority off the lanes keep their claims locally, as the stores do.
    let off = bongos_project_repo::AuthoritySettings {
        enabled: false,
        ..authority_settings()
    };
    let host = crate::host::lanes_host_with_authority(repo, Some(&off), &failing, || {
        panic!("off reads no id")
    })
    .unwrap();
    assert!(host.authority().is_none());
}

#[gpui::test]
async fn the_stores_refuse_a_shared_authority_that_cannot_be_opened(_cx: &mut TestAppContext) {
    let root = tempfile::TempDir::new().unwrap();
    let repo = repo_with_authority(&root, Some(toml::toml! { system = "remote" }));
    let failing = bongos_project_repo::AuthoritySystems::new();
    failing.register(
        "remote",
        Arc::new(
            |_: bongos_project_repo::AuthorityOpen| -> Result<Arc<dyn AuthoritySystem>> {
                anyhow::bail!("the remote cannot be reached")
            },
        ),
    );

    // A failing open, an unknown system, no engine id and no settings refuse the stores, which
    // never run on local marks under a shared authority.
    let refusals = [
        crate::host::project_authority_from(&repo, Some(&authority_settings()), &failing, || {
            Ok(engine())
        }),
        crate::host::project_authority_from(
            &repo,
            Some(&authority_settings()),
            &bongos_project_repo::AuthoritySystems::new(),
            || Ok(engine()),
        ),
        crate::host::project_authority_from(&repo, Some(&authority_settings()), &failing, || {
            anyhow::bail!("no engine id")
        }),
        crate::host::project_authority_from(&repo, None, &failing, || Ok(engine())),
    ];
    for refused in refusals {
        let error = refused.err().expect("the stores are refused");
        assert!(
            format!("{error:#}").contains("never fall back to local marks"),
            "{error:#}"
        );
    }
    assert!(repo.opened_authority().is_none());

    // A local project without settings opens nothing, and is not refused.
    let local_root = tempfile::TempDir::new().unwrap();
    let local = repo_with_authority(&local_root, Some(toml::toml! { system = "local" }));
    assert!(
        crate::host::project_authority_from(&local, None, &failing, || {
            panic!("a local project asks for no engine id")
        })
        .unwrap()
        .is_none()
    );
}

#[gpui::test]
async fn the_stores_get_the_remote_side_of_a_remote_authority(_cx: &mut TestAppContext) {
    let root = tempfile::TempDir::new().unwrap();
    let repo = repo_with_authority(&root, Some(toml::toml! { system = "remote" }));
    let systems = bongos_project_repo::AuthoritySystems::new();
    let state = Arc::new(FakeRemote::default());
    let opened = state.clone();
    systems.register(
        "remote",
        Arc::new(
            move |open: bongos_project_repo::AuthorityOpen| -> Result<Arc<dyn AuthoritySystem>> {
                Ok(Arc::new(RemoteSystem {
                    engine: open.engine,
                    record: open.record,
                    state: opened.clone(),
                }))
            },
        ),
    );

    let remote =
        crate::host::remote_authority_with(&repo, &authority_settings(), &systems, || Ok(engine()))
            .unwrap()
            .expect("the remote side of the authority");
    assert_eq!(remote.engine, engine());
    assert_eq!(remote.retry, policy());
    let expected: Arc<dyn SharedState> = state;
    assert!(std::ptr::addr_eq(
        Arc::as_ptr(&remote.state),
        Arc::as_ptr(&expected)
    ));

    // The system the project opened is used again, without reading the engine id.
    let again = crate::host::remote_authority_with(&repo, &authority_settings(), &systems, || {
        panic!("the opened system is used again")
    })
    .unwrap()
    .expect("the remote side again");
    assert!(std::ptr::addr_eq(
        Arc::as_ptr(&again.state),
        Arc::as_ptr(&expected)
    ));

    // With project authority off, the stores stay local.
    let off = bongos_project_repo::AuthoritySettings {
        enabled: false,
        ..authority_settings()
    };
    assert!(
        crate::host::remote_authority_with(&repo, &off, &systems, || panic!("off reads no id"))
            .unwrap()
            .is_none()
    );
}

#[gpui::test]
async fn the_stores_of_a_local_project_stay_local(_cx: &mut TestAppContext) {
    for table in [None, Some(toml::toml! { system = "local" })] {
        let root = tempfile::TempDir::new().unwrap();
        let repo = repo_with_authority(&root, table);
        let remote = crate::host::remote_authority_with(
            &repo,
            &authority_settings(),
            &bongos_project_repo::AuthoritySystems::new(),
            || panic!("a local project asks for no engine id"),
        )
        .unwrap();
        assert!(remote.is_none());
        assert!(repo.opened_authority().is_none());
    }
}

// Taking over the work a released claim left on the remote.

/// The claim of `lane` on `engine` for `candidates`.
fn request_of(engine: &EngineId, lane: u32, candidates: &[&str]) -> ClaimRequest {
    ClaimRequest {
        engine: engine.clone(),
        runs_on: Some(engine.to_string()),
        ..request(lane, candidates)
    }
}

async fn release_from(
    remote: &FakeRemote,
    engine: &EngineId,
    lane: u32,
    id: &str,
    kept: Option<&KeptState>,
) -> Result<bool, StateError> {
    let waiter = InstantWaiter::default();
    release(
        remote,
        engine,
        &build(lane),
        &task(id),
        kept,
        policy(),
        &waiter,
    )
    .await
}

fn kept(state: OwnerState, commit: Option<&str>) -> KeptState {
    KeptState {
        state,
        prepared_commit: commit.map(str::to_string),
        finished: BTreeSet::new(),
        finished_todos: BTreeMap::new(),
    }
}

#[gpui::test]
async fn a_local_authority_has_no_remote_side(_cx: &mut TestAppContext) {
    let authority = LanesAuthority {
        system: Arc::new(LocalAuthority::new(engine(), AuthorityRecord::default())),
        retry: policy(),
    };
    assert!(authority.remote().is_none());
}

#[gpui::test]
async fn an_engine_takes_over_the_work_another_engine_prepared_and_released(
    cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    // build-1 of desk claimed `a`, prepared it at c9 and released the claim.
    let desk = request_of(&other_engine(), 1, &["a"]);
    assert!(matches!(
        claim_on(&remote, &desk).await,
        ClaimOutcome::Claimed { .. }
    ));
    let prepared = kept(OwnerState::Prepared, Some("c9"));
    assert_eq!(
        release_from(&remote, &other_engine(), 1, "a", Some(&prepared)).await,
        Ok(true)
    );
    let record = task_claim(&remote, "a").unwrap();
    assert_eq!(record.owner(), None, "the claim is given up");
    assert_eq!(record.state, Some(OwnerState::Prepared));
    assert_eq!(record.prepared_commit.as_deref(), Some("c9"));
    assert!(lane_claim(&remote, &other_engine(), &build(1)).is_none());

    // This engine's lane takes it over and goes on from the prepared commit.
    let harness = remote_harness(&remote);
    start(&harness, start_request(), cx).await;

    assert_eq!(harness.engine.job_tasks(), ["a"]);
    let owner = harness.state().owners[&task("a")].clone();
    assert_eq!(owner.lane, Some(build(1)));
    assert_eq!(owner.state, OwnerState::Active);
    assert_eq!(owner.prepared_commit.as_deref(), Some("c9"));
    let record = task_claim(&remote, "a").unwrap();
    assert!(record.owned_by(&engine(), &build(1)), "{record:?}");
    assert_eq!(record.prepared_commit.as_deref(), Some("c9"));
}

#[gpui::test]
async fn a_stopped_task_released_by_its_engine_stays_takeable_and_keeps_its_state(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &request_of(&other_engine(), 2, &["t1"])).await;
    let stopped = kept(OwnerState::Stopped, Some("c4"));
    assert_eq!(
        release_from(&remote, &other_engine(), 2, "t1", Some(&stopped)).await,
        Ok(true)
    );

    // Released again, or read by a lane that takes something else, it keeps its state.
    assert_eq!(
        release_from(&remote, &other_engine(), 2, "t1", Some(&stopped)).await,
        Ok(false)
    );
    let record = task_claim(&remote, "t1").unwrap();
    assert_eq!(record.owner(), None);
    assert_eq!(record.kept(), Some(stopped.clone()));

    let outcome = claim_on(&remote, &request(1, &["t1"])).await;

    assert_eq!(
        outcome,
        ClaimOutcome::Claimed {
            task: task("t1"),
            adopted: false,
            taken_over: Some(stopped.clone()),
        }
    );
    let record = task_claim(&remote, "t1").unwrap();
    assert!(record.owned_by(&engine(), &build(1)), "{record:?}");
    assert_eq!(record.prepared_commit.as_deref(), Some("c4"));
    // The store gets the stopped work on the lane that took it.
    let owner = stopped.owner_record(&build(1), "now");
    assert_eq!(owner.lane, Some(build(1)));
    assert_eq!(owner.state, OwnerState::Stopped);
    assert_eq!(owner.prepared_commit.as_deref(), Some("c4"));
}

#[gpui::test]
async fn a_task_whose_record_names_an_owner_is_not_taken_over(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    // Prepared work whose owner still holds it, and prepared work whose owner's lane ref is gone.
    let owned = |lane: u32| TaskClaim {
        state: Some(OwnerState::Prepared),
        prepared_commit: Some("c9".to_string()),
        ..TaskClaim::owned(&other_engine(), &build(lane))
    };
    held_by(&remote, &other_engine(), &build(1), "t1");
    remote.put(tkey("t1"), toml::to_string(&owned(1)).unwrap());
    remote.put(tkey("t2"), toml::to_string(&owned(2)).unwrap());
    let before = remote.snapshot(&[tkey("t1"), tkey("t2")]);

    let outcome = claim_on(&remote, &request(1, &["t1", "t2"])).await;

    let ClaimOutcome::Idle { skipped, .. } = &outcome else {
        panic!("expected idle, got {outcome:?}");
    };
    let skips: Vec<Skip> = skipped.iter().map(|skipped| skipped.skip.clone()).collect();
    assert_eq!(
        skips,
        [
            Skip::Owned {
                engine: Some(other_engine()),
                lane: build(1)
            },
            Skip::Retained {
                engine: other_engine(),
                lane: build(2)
            },
        ]
    );
    assert_eq!(
        owned(1).kept(),
        None,
        "an owned record keeps nothing to take"
    );
    assert_eq!(remote.swap_count(), 0, "nothing is written");
    assert_eq!(remote.snapshot(&[tkey("t1"), tkey("t2")]), before);
}

#[gpui::test]
async fn the_same_lane_name_on_two_engines_is_two_lanes(_cx: &mut TestAppContext) {
    let laptop = ClaimOwner {
        engine: Some(engine()),
        lane: build(1),
    };
    let desk = ClaimOwner {
        engine: Some(other_engine()),
        lane: build(1),
    };
    assert_ne!(laptop, desk);

    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &request(1, &["t1"])).await;
    // build-1 of desk does not take what build-1 of laptop holds, and takes the next task.
    let theirs = claim_on(&remote, &request_of(&other_engine(), 1, &["t1", "t2"])).await;
    assert!(
        matches!(&theirs, ClaimOutcome::Claimed { task: taken, adopted: false, .. } if taken == &task("t2")),
        "{theirs:?}"
    );
    let t1 = task_claim(&remote, "t1").unwrap();
    let t2 = task_claim(&remote, "t2").unwrap();
    assert_eq!(t1.owner(), Some(laptop));
    assert_eq!(t2.owner(), Some(desk));
    assert!(!t1.owned_by(&other_engine(), &build(1)));
    assert!(!t2.owned_by(&engine(), &build(1)));
    assert_eq!(
        lane_claim(&remote, &engine(), &build(1)).unwrap().task,
        task("t1")
    );
    assert_eq!(
        lane_claim(&remote, &other_engine(), &build(1))
            .unwrap()
            .task,
        task("t2")
    );
    assert_eq!(
        recover(remote.as_ref(), &engine(), &build(1), None, None).await,
        Ok(Some(task("t1")))
    );
    assert_eq!(
        recover(remote.as_ref(), &other_engine(), &build(1), None, None).await,
        Ok(Some(task("t2")))
    );

    // Neither engine's build-1 releases the other's claim.
    let swaps = remote.swap_count();
    let prepared = kept(OwnerState::Prepared, Some("c1"));
    assert_eq!(
        release_from(&remote, &other_engine(), 1, "t1", Some(&prepared)).await,
        Ok(false)
    );
    assert_eq!(
        release_from(&remote, &engine(), 1, "t2", None).await,
        Ok(false)
    );
    assert_eq!(remote.swap_count(), swaps, "nothing is written");
    assert_eq!(task_claim(&remote, "t1").unwrap(), t1);
    assert_eq!(task_claim(&remote, "t2").unwrap(), t2);
}

#[gpui::test]
async fn a_task_ref_written_without_the_new_fields_still_reads(_cx: &mut TestAppContext) {
    // Only the lane: owned by that lane of an engine the record does not name.
    let lane_only = "lane = \"build-1\"\n";
    let read: TaskClaim = toml::from_str(lane_only).unwrap();
    assert_eq!(
        read.owner(),
        Some(ClaimOwner {
            engine: None,
            lane: build(1)
        })
    );
    assert_eq!((read.state, read.prepared_commit.clone()), (None, None));
    assert!(!read.owned_by(&engine(), &build(1)));

    // The engine and lane of an earlier claim.
    let earlier = "engine = \"desk\"\nlane = \"build-2\"\nruns_on = \"desk\"\n";
    let read: TaskClaim = toml::from_str(earlier).unwrap();
    assert!(read.owned_by(&other_engine(), &build(2)));
    assert_eq!(read.kept(), None);

    // A lane-only record still holds its task.
    let remote = Arc::new(FakeRemote::default());
    remote.put(tkey("t1"), lane_only.to_string());
    let outcome = claim_on(&remote, &request(1, &["t1"])).await;
    let ClaimOutcome::Idle { skipped, .. } = &outcome else {
        panic!("expected idle, got {outcome:?}");
    };
    assert_eq!(
        skipped[0].skip,
        Skip::Owned {
            engine: None,
            lane: build(1)
        }
    );
    assert!(
        skipped[0].text().contains("t1 is claimed by build-1"),
        "{}",
        skipped[0].text()
    );
    assert_eq!(release_on(&remote, 1, "t1").await, Ok(false));
    assert_eq!(remote.body(&tkey("t1")).as_deref(), Some(lane_only));

    // An owner record with no lane (prepared work) is a released claim, taken over.
    let prepared = "state = \"prepared\"\nsince = \"2026-01-01T00:00:00Z\"\nby = \"system\"\nprepared_commit = \"c3\"\n";
    remote.put(tkey("t2"), prepared.to_string());
    let outcome = claim_on(&remote, &request(1, &["t2"])).await;
    assert_eq!(
        outcome,
        ClaimOutcome::Claimed {
            task: task("t2"),
            adopted: false,
            taken_over: Some(kept(OwnerState::Prepared, Some("c3"))),
        }
    );
}

// The run and the note of hosted lanes. Every test here holds `ClaimNotes::scoped()`, and its
// hosted engine is one no other test uses, so no test sees another's notes.

/// A hosted engine's id.
fn runner_engine() -> EngineId {
    EngineId::new("runner-one").unwrap()
}

fn hosted_run(id: &str) -> HostedRun {
    HostedRun {
        run_id: id.to_string(),
        attempt: 1,
        url: format!("https://example.invalid/runs/{id}"),
    }
}

/// The claim of `lane` of the hosted engine for `candidates`, from the run `run`.
fn hosted(lane: u32, candidates: &[&str], run: &str) -> ClaimRequest {
    ClaimRequest {
        engine: runner_engine(),
        runs_on: Some("hosted-linux".to_string()),
        runner: Some("hosted-linux".to_string()),
        run: Some(hosted_run(run)),
        ..request(lane, candidates)
    }
}

fn hosted_note(attempts: u32, tree: &str) -> HostedNote {
    HostedNote {
        attempts,
        class: EndClass::JobTimeLimit,
        tree: tree.to_string(),
        cancels: 0,
        held_by: None,
        ending: None,
        limit_ends: 0,
        usage_ends: 0,
        give_backs: 0,
    }
}

fn timed_out() -> RunEnd {
    RunEnd {
        class: EndClass::JobTimeLimit,
        usage_limit: false,
        cancel_recorded: false,
        reset: UsageReset::Named,
    }
}

/// Puts on `remote` the record of `id` released with `kept` and `note`.
fn released(remote: &FakeRemote, id: &str, kept: Option<&KeptState>, note: Option<&HostedNote>) {
    let record = TaskClaim::released_with(kept, note).unwrap();
    remote.put(tkey(id), toml::to_string(&record).unwrap());
}

/// The task record `swap` writes for `id`.
fn written_claim(swap: &[RecordWrite], id: &str) -> Option<TaskClaim> {
    let write = swap.iter().find(|write| write.key == tkey(id))?;
    write
        .body
        .as_ref()
        .map(|body| toml::from_str(body).unwrap())
}

#[gpui::test]
async fn an_old_claim_body_reads_without_a_run_or_note_and_a_pc_writes_neither(
    _cx: &mut TestAppContext,
) {
    let _notes = ClaimNotes::scoped();
    let old =
        "engine = \"desk\"\nlane = \"build-2\"\nruns_on = \"desk\"\nprepared_commit = \"c1\"\n";
    let read: TaskClaim = toml::from_str(old).unwrap();
    assert_eq!((read.run.clone(), read.note.clone()), (None, None));
    assert!(read.owned_by(&other_engine(), &build(2)));
    assert_eq!(
        toml::to_string(&read).unwrap(),
        old,
        "it writes back as it was"
    );

    // A claim from a PC writes the fields it always did, and no run or note.
    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &request(1, &["t1"])).await;
    let body: toml::Table = toml::from_str(&remote.body(&tkey("t1")).unwrap()).unwrap();
    let keys: Vec<&str> = body.keys().map(String::as_str).collect();
    assert_eq!(keys, ["engine", "lane", "runs_on", "state"]);

    // A body with both reads back the same.
    let full = TaskClaim {
        run: Some(hosted_run("7")),
        note: Some(hosted_note(2, "tree-a")),
        ..TaskClaim::owned(&runner_engine(), &build(1))
    };
    let text = toml::to_string(&full).unwrap();
    assert_eq!(toml::from_str::<TaskClaim>(&text).unwrap(), full);
}

#[gpui::test]
async fn a_claim_taken_with_the_three_variables_carries_the_run(_cx: &mut TestAppContext) {
    let _notes = ClaimNotes::scoped();
    let vars = [
        (RUN_ID_ENV, "9001"),
        (RUN_ATTEMPT_ENV, "3"),
        (RUN_URL_ENV, "https://example.invalid/runs/9001"),
    ];
    let run = HostedRun::from_vars(|name| {
        vars.iter()
            .find(|(set, _)| *set == name)
            .map(|(_, value)| value.to_string())
    })
    .unwrap();
    assert_eq!((run.run_id.as_str(), run.attempt), ("9001", 3));
    let remote = Arc::new(FakeRemote::default());

    let outcome = claim_on(
        &remote,
        &ClaimRequest {
            run: Some(run.clone()),
            ..hosted(1, &["t1"], "unused")
        },
    )
    .await;

    assert!(
        matches!(outcome, ClaimOutcome::Claimed { .. }),
        "{outcome:?}"
    );
    assert_eq!(task_claim(&remote, "t1").unwrap().run, Some(run));
}

#[gpui::test]
async fn a_hosted_runs_claim_leaves_its_marker_after_the_release(_cx: &mut TestAppContext) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    let marker = RecordKey::Hosted("claimed-r1".to_string());

    let outcome = claim_on(&remote, &hosted(1, &["t1"], "r1")).await;
    assert!(
        matches!(outcome, ClaimOutcome::Claimed { .. }),
        "{outcome:?}"
    );
    assert_eq!(remote.body(&marker).as_deref(), Some("task = \"t1\"\n"));

    assert_eq!(
        release_from(&remote, &runner_engine(), 1, "t1", None).await,
        Ok(true)
    );
    assert_eq!(remote.body(&marker).as_deref(), Some("task = \"t1\"\n"));

    // The same run's next claim rewrites its marker at the version read.
    let outcome = claim_on(&remote, &hosted(1, &["t2"], "r1")).await;
    assert!(
        matches!(outcome, ClaimOutcome::Claimed { .. }),
        "{outcome:?}"
    );
    assert_eq!(remote.body(&marker).as_deref(), Some("task = \"t2\"\n"));
}

#[gpui::test]
async fn a_release_writes_the_seams_note_in_one_swap_and_a_success_clears_it(
    _cx: &mut TestAppContext,
) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &hosted(1, &["t1"], "r1")).await;
    let note = hosted_note(1, "tree-a");
    ClaimNotes::set(&runner_engine(), &task("t1"), note.clone());
    let swaps = remote.swap_count();

    // Nothing is kept, yet the note keeps the record, released.
    assert_eq!(
        release_from(&remote, &runner_engine(), 1, "t1", None).await,
        Ok(true)
    );

    let all = remote.swaps.lock().clone();
    assert_eq!(all.len(), swaps + 1, "one swap");
    assert_eq!(
        written_claim(&all[swaps], "t1").and_then(|claim| claim.note),
        Some(note.clone()),
        "the note is in the release's swap"
    );
    let record = task_claim(&remote, "t1").unwrap();
    assert_eq!(record.note, Some(note.clone()));
    // The note holds no claim: no owner, no lane ref, nothing kept, and any lane may take it.
    assert_eq!(record.owner(), None);
    assert_eq!(record.kept(), None);
    assert!(lane_claim(&remote, &runner_engine(), &build(1)).is_none());
    assert_eq!(
        recover(remote.as_ref(), &runner_engine(), &build(1), None, None).await,
        Ok(None)
    );
    assert_eq!(
        ClaimNotes::note(&runner_engine(), &task("t1")),
        None,
        "a written note is forgotten"
    );

    // The next run takes it over with the note, then ends in success: the note is gone.
    claim_on(&remote, &hosted(1, &["t1"], "r2")).await;
    assert_eq!(task_claim(&remote, "t1").unwrap().note, Some(note.clone()));
    assert_eq!(
        release_from(&remote, &runner_engine(), 1, "t1", None).await,
        Ok(true)
    );
    assert!(task_claim(&remote, "t1").is_none(), "deleted, note and all");

    // A success that keeps prepared work keeps the record and clears the note.
    released(&remote, "t2", None, Some(&note));
    claim_on(&remote, &hosted(1, &["t2"], "r3")).await;
    let prepared = kept(OwnerState::Prepared, Some("c5"));
    assert_eq!(
        release_from(&remote, &runner_engine(), 1, "t2", Some(&prepared)).await,
        Ok(true)
    );
    let record = task_claim(&remote, "t2").unwrap();
    assert_eq!((record.kept(), record.note), (Some(prepared), None));
}

#[gpui::test]
async fn a_hold_shadowed_by_a_note_set_after_it_is_forgotten_with_the_release(
    _cx: &mut TestAppContext,
) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &hosted(1, &["t1"], "r1")).await;
    ClaimNotes::set_held_by(&runner_engine(), &task("t1"), "fixes#9".to_string());
    let note = hosted_note(1, "tree-a");
    ClaimNotes::set(&runner_engine(), &task("t1"), note.clone());

    assert_eq!(
        release_from(&remote, &runner_engine(), 1, "t1", None).await,
        Ok(true)
    );
    assert_eq!(task_claim(&remote, "t1").unwrap().note, Some(note));
    assert_eq!(
        ClaimNotes::held_by(&runner_engine(), &task("t1")),
        None,
        "the shadowed hold does not reach a later release"
    );
}

#[gpui::test]
async fn a_release_that_writes_no_task_ref_forgets_the_note(_cx: &mut TestAppContext) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    let note = hosted_note(1, "tree-a");

    // No record at all: the release gives up, and the note goes with it.
    ClaimNotes::set(&runner_engine(), &task("t1"), note.clone());
    assert_eq!(
        release_from(&remote, &runner_engine(), 1, "t1", None).await,
        Ok(false)
    );
    assert_eq!(ClaimNotes::note(&runner_engine(), &task("t1")), None);

    // The record names another engine: it is left alone, and the note is forgotten.
    claim_on(&remote, &request_of(&other_engine(), 1, &["t2"])).await;
    ClaimNotes::set(&runner_engine(), &task("t2"), note.clone());
    assert_eq!(
        release_from(&remote, &runner_engine(), 1, "t2", None).await,
        Ok(false)
    );
    assert_eq!(ClaimNotes::note(&runner_engine(), &task("t2")), None);
    let record = task_claim(&remote, "t2").unwrap();
    assert_eq!(record.note, None);
    assert!(record.owned_by(&other_engine(), &build(1)));
}

#[gpui::test]
async fn a_hosted_engine_recovers_only_the_claim_its_own_run_took(_cx: &mut TestAppContext) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &hosted(1, &["t1"], "r1")).await;
    let label = Some("hosted-linux");

    // Another run of the same engine and lane leaves the claim to the run that took it.
    assert_eq!(
        recover(
            remote.as_ref(),
            &runner_engine(),
            &build(1),
            label,
            Some(&hosted_run("r2"))
        )
        .await,
        Ok(None)
    );
    // The run that took it recovers it.
    assert_eq!(
        recover(
            remote.as_ref(),
            &runner_engine(),
            &build(1),
            label,
            Some(&hosted_run("r1"))
        )
        .await,
        Ok(Some(task("t1")))
    );
    // A hosted engine with no run identity recovers it, as it adopts it.
    assert_eq!(
        recover(remote.as_ref(), &runner_engine(), &build(1), label, None).await,
        Ok(Some(task("t1")))
    );

    // A PC (no runner label) recovers its own claim whatever run it names.
    claim_on(&remote, &request(2, &["t2"])).await;
    assert_eq!(
        recover(
            remote.as_ref(),
            &engine(),
            &build(2),
            None,
            Some(&hosted_run("r2"))
        )
        .await,
        Ok(Some(task("t2")))
    );
    assert_eq!(
        recover(remote.as_ref(), &engine(), &build(2), None, None).await,
        Ok(Some(task("t2")))
    );
}

async fn give_back_from(
    remote: &FakeRemote,
    engine: &EngineId,
    lane: u32,
    runner: Option<&str>,
    run: Option<&str>,
) -> Result<Option<TaskId>, StateError> {
    let waiter = InstantWaiter::default();
    let run = run.map(hosted_run);
    give_back_earlier(
        remote,
        engine,
        &build(lane),
        runner,
        run.as_ref(),
        policy(),
        &waiter,
    )
    .await
}

#[gpui::test]
async fn a_hosted_run_gives_back_only_an_earlier_runs_claim_of_its_lane(_cx: &mut TestAppContext) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    let label = Some("hosted-linux");

    // No claim: nothing to give back.
    assert_eq!(
        give_back_from(&remote, &runner_engine(), 1, label, Some("r2")).await,
        Ok(None)
    );

    // The run's own claim is left to it (it adopts it), and so is any claim of a run with no
    // run identity.
    claim_on(&remote, &hosted(1, &["t1"], "r1")).await;
    assert_eq!(
        give_back_from(&remote, &runner_engine(), 1, label, Some("r1")).await,
        Ok(None)
    );
    assert_eq!(
        give_back_from(&remote, &runner_engine(), 1, label, None).await,
        Ok(None)
    );
    assert!(
        task_claim(&remote, "t1")
            .unwrap()
            .owned_by(&runner_engine(), &build(1))
    );
    assert!(lane_claim(&remote, &runner_engine(), &build(1)).is_some());

    // Another lane of the same engine holds nothing to give back.
    assert_eq!(
        give_back_from(&remote, &runner_engine(), 2, label, Some("r2")).await,
        Ok(None)
    );

    // A later run of the same engine and lane gives the earlier run's claim back.
    assert_eq!(
        give_back_from(&remote, &runner_engine(), 1, label, Some("r2")).await,
        Ok(Some(task("t1")))
    );
    assert!(lane_claim(&remote, &runner_engine(), &build(1)).is_none());
    assert!(
        task_claim(&remote, "t1").is_none_or(|record| record.owner().is_none()),
        "the task is free"
    );
    // Once given back, there is nothing left to give.
    assert_eq!(
        give_back_from(&remote, &runner_engine(), 1, label, Some("r2")).await,
        Ok(None)
    );

    // A PC (no runner label) adopts its own claim whatever run it names: nothing given back.
    claim_on(&remote, &request(3, &["t3"])).await;
    assert_eq!(
        give_back_from(&remote, &engine(), 3, None, Some("r9")).await,
        Ok(None)
    );
    assert!(
        task_claim(&remote, "t3")
            .unwrap()
            .owned_by(&engine(), &build(3))
    );
}

#[gpui::test]
async fn three_give_backs_with_an_unchanged_tree_reach_three_attempts(_cx: &mut TestAppContext) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    let mut last: Option<HostedNote> = None;
    for (index, tree) in ["tree-a", "tree-a", "tree-a", "tree-b"].iter().enumerate() {
        let swaps = remote.swap_count();
        let outcome = claim_on(&remote, &hosted(1, &["t1"], &format!("r{index}"))).await;
        assert!(
            matches!(outcome, ClaimOutcome::Claimed { adopted: false, .. }),
            "{outcome:?}"
        );
        let all = remote.swaps.lock().clone();
        assert_eq!(all.len(), swaps + 1, "the take-over is one swap");
        assert_eq!(
            written_claim(&all[swaps], "t1").unwrap().note,
            last,
            "the take-over keeps the note in its swap"
        );

        let note = after(last.as_ref(), timed_out(), tree);
        ClaimNotes::set(&runner_engine(), &task("t1"), note.clone());
        assert_eq!(
            release_from(&remote, &runner_engine(), 1, "t1", None).await,
            Ok(true)
        );
        assert_eq!(task_claim(&remote, "t1").unwrap().note, Some(note.clone()));
        last = Some(note);
        if index == 2 {
            let note = last.as_ref().unwrap();
            assert_eq!(note.attempts, 3);
            assert!(reached(note, 3, 6, 3));
        }
    }
    // The tree changed on the fourth run, and a time-limit end that made progress is no try: the
    // count restarts at 0 and one limit end is recorded.
    let last = last.unwrap();
    assert_eq!((last.attempts, last.limit_ends), (0, 1));
}

#[gpui::test]
async fn a_usage_limit_and_the_first_cancel_given_back_do_not_count(_cx: &mut TestAppContext) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    let ends = [
        (timed_out(), 1),
        (
            RunEnd {
                class: EndClass::UsageLimit,
                usage_limit: true,
                cancel_recorded: false,
                reset: UsageReset::Named,
            },
            1,
        ),
        (
            RunEnd {
                class: EndClass::Cancelled,
                usage_limit: false,
                cancel_recorded: true,
                reset: UsageReset::Named,
            },
            1,
        ),
        (
            RunEnd {
                class: EndClass::Cancelled,
                usage_limit: false,
                cancel_recorded: true,
                reset: UsageReset::Named,
            },
            2,
        ),
    ];
    for (index, (end, attempts)) in ends.into_iter().enumerate() {
        claim_on(&remote, &hosted(1, &["t1"], &format!("r{index}"))).await;
        let prev = task_claim(&remote, "t1").unwrap().note;
        ClaimNotes::set(
            &runner_engine(),
            &task("t1"),
            after(prev.as_ref(), end, "tree-a"),
        );
        release_from(&remote, &runner_engine(), 1, "t1", None)
            .await
            .unwrap();
        let note = task_claim(&remote, "t1").unwrap().note.unwrap();
        assert_eq!(note.attempts, attempts, "after {end:?}");
        assert_eq!(note.class, end.class);
    }
}

#[gpui::test]
async fn a_persons_take_over_clears_the_note(_cx: &mut TestAppContext) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    let stopped = kept(OwnerState::Stopped, Some("c2"));
    let note = hosted_note(2, "tree-a");
    released(&remote, "t1", Some(&stopped), Some(&note));
    released(&remote, "t2", Some(&stopped), Some(&note));

    // A PC's lane takes over the work and clears the note in the same swap.
    let swaps = remote.swap_count();
    let outcome = claim_on(&remote, &request(1, &["t1"])).await;
    assert_eq!(
        outcome,
        ClaimOutcome::Claimed {
            task: task("t1"),
            adopted: false,
            taken_over: Some(stopped.clone()),
        }
    );
    let all = remote.swaps.lock().clone();
    assert_eq!(all.len(), swaps + 1);
    let record = task_claim(&remote, "t1").unwrap();
    assert!(record.owned_by(&engine(), &build(1)));
    assert_eq!((record.note, record.run), (None, None));
    // Its release writes no note either.
    assert_eq!(
        release_from(&remote, &engine(), 1, "t1", Some(&stopped)).await,
        Ok(true)
    );
    assert_eq!(task_claim(&remote, "t1").unwrap().note, None);

    // A hosted lane's take-over of the same work keeps it.
    claim_on(&remote, &hosted(1, &["t2"], "r1")).await;
    let record = task_claim(&remote, "t2").unwrap();
    assert!(record.owned_by(&runner_engine(), &build(1)));
    assert_eq!(record.note, Some(note));
    assert_eq!(record.run, Some(hosted_run("r1")));
}

#[gpui::test]
async fn a_hosted_engine_skips_a_released_halted_task_and_a_pc_takes_it_over(
    _cx: &mut TestAppContext,
) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    let halted = kept(OwnerState::Halted, Some("c8"));
    released(&remote, "t1", Some(&halted), None);

    let outcome = claim_on(&remote, &hosted(1, &["t1"], "r1")).await;

    let ClaimOutcome::Idle { skipped, reason } = &outcome else {
        panic!("expected idle, got {outcome:?}");
    };
    assert_eq!(skipped[0].skip, Skip::Halted);
    assert_eq!(skipped[0].holder(), None);
    assert!(reason.to_string().contains("released halted"), "{reason}");
    assert_eq!(remote.swap_count(), 0, "nothing is written");

    let outcome = claim_on(&remote, &request(1, &["t1"])).await;
    assert_eq!(
        outcome,
        ClaimOutcome::Claimed {
            task: task("t1"),
            adopted: false,
            taken_over: Some(halted),
        }
    );
}

#[gpui::test]
async fn a_hosted_lane_adopts_its_claim_only_from_the_run_that_took_it(_cx: &mut TestAppContext) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &hosted(1, &["t1"], "r1")).await;
    let swaps = remote.swap_count();

    let same = claim_on(&remote, &hosted(1, &["t1"], "r1")).await;
    assert!(
        matches!(same, ClaimOutcome::Claimed { adopted: true, .. }),
        "{same:?}"
    );

    let other = claim_on(&remote, &hosted(1, &["t1"], "r2")).await;
    let ClaimOutcome::Idle { skipped, .. } = &other else {
        panic!("expected idle, got {other:?}");
    };
    assert_eq!(
        skipped[0].skip,
        Skip::Owned {
            engine: Some(runner_engine()),
            lane: build(1)
        }
    );
    assert_eq!(remote.swap_count(), swaps, "nothing is written");
    assert_eq!(
        task_claim(&remote, "t1").unwrap().run,
        Some(hosted_run("r1"))
    );
}

#[gpui::test]
async fn a_hosted_lane_replacing_its_previous_task_keeps_that_tasks_note_released(
    _cx: &mut TestAppContext,
) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    let note = hosted_note(1, "tree-a");
    released(&remote, "t1", None, Some(&note));
    claim_on(&remote, &hosted(1, &["t1"], "r1")).await;
    let t1 = remote.snapshot(&[tkey("t1")]);
    let swaps = remote.swap_count();

    let mut next = hosted(1, &["t2"], "r1");
    next.replaces_previous = true;
    let outcome = claim_on(&remote, &next).await;

    assert!(
        matches!(outcome, ClaimOutcome::Claimed { .. }),
        "{outcome:?}"
    );
    let all = remote.swaps.lock().clone();
    assert_eq!(all.len(), swaps + 1, "one atomic change");
    let rewrite = all[swaps]
        .iter()
        .find(|write| write.key == tkey("t1"))
        .unwrap();
    assert_eq!(rewrite.expected, t1.version(&tkey("t1")));
    let record = task_claim(&remote, "t1").unwrap();
    assert_eq!((record.owner(), record.note), (None, Some(note.clone())));

    // A PC lane's previous task is deleted, note and all.
    let pc_note = TaskClaim {
        note: Some(note),
        ..TaskClaim::owned(&engine(), &build(2))
    };
    held_by(&remote, &engine(), &build(2), "t3");
    remote.put(tkey("t3"), toml::to_string(&pc_note).unwrap());
    let mut pc = request(2, &["t4"]);
    pc.replaces_previous = true;
    claim_on(&remote, &pc).await;
    assert!(task_claim(&remote, "t3").is_none());
}

#[gpui::test]
async fn an_unreachable_remote_writes_no_note_and_keeps_it_for_the_next_release(
    _cx: &mut TestAppContext,
) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &hosted(1, &["t1"], "r1")).await;
    let note = hosted_note(1, "tree-a");
    ClaimNotes::set(&runner_engine(), &task("t1"), note.clone());
    let before = remote.snapshot(&[tkey("t1"), lane_key(&runner_engine(), &build(1))]);
    *remote.unreachable.lock() = true;

    let released = release_from(&remote, &runner_engine(), 1, "t1", None).await;

    assert!(
        matches!(released, Err(StateError::RemoteUnreachable(_))),
        "{released:?}"
    );
    assert_eq!(
        remote.snapshot(&[tkey("t1"), lane_key(&runner_engine(), &build(1))]),
        before,
        "nothing is written"
    );
    assert_eq!(ClaimNotes::note(&runner_engine(), &task("t1")), Some(note));

    // A claim of a released task with a note, from a remote that cannot be read, writes
    // nothing either.
    *remote.unreachable.lock() = false;
    *remote.unreadable.lock() = true;
    let swaps = remote.swap_count();
    let outcome = claim_on(&remote, &hosted(2, &["t2"], "r2")).await;
    assert!(
        matches!(
            &outcome,
            ClaimOutcome::Wait {
                error: StateError::RemoteUnreachable(_)
            }
        ),
        "{outcome:?}"
    );
    assert_eq!(remote.swap_count(), swaps);
}

#[gpui::test]
async fn concurrent_hosted_take_overs_name_the_version_read_and_the_loser_reads_again(
    _cx: &mut TestAppContext,
) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    let first_note = hosted_note(1, "tree-a");
    let second_note = hosted_note(2, "tree-b");
    released(&remote, "t1", None, Some(&first_note));
    released(&remote, "t2", None, Some(&second_note));
    let read = remote.snapshot(&[tkey("t1"), tkey("t2")]);
    // Lane 1's take-over lands between lane 2's read and lane 2's swap.
    let first = hosted(1, &["t1", "t2"], "r1");
    let keys = [
        tkey("t1"),
        tkey("t2"),
        lane_key(&runner_engine(), &build(1)),
    ];
    *remote.before_swap.lock() = Some(Box::new(move |remote: &FakeRemote| {
        let names = keys.iter().map(RecordKey::ref_name).collect();
        let (decision, decided) = decide(&first, &names, &remote.snapshot(&keys));
        assert_eq!(decided, Decided::Take(task("t1")));
        let bongos_project_repo::Decision::Writes(writes) = decision else {
            panic!("lane 1 writes");
        };
        remote.apply(&writes).unwrap();
    }));

    let second = claim_on(&remote, &hosted(2, &["t1", "t2"], "r2")).await;

    assert!(
        matches!(&second, ClaimOutcome::Claimed { task: taken, .. } if taken == &task("t2")),
        "{second:?}"
    );
    let swaps = remote.swaps.lock().clone();
    assert_eq!(swaps.len(), 2, "lane 2 lost once, then read again");
    assert_eq!(swaps[0][0].key, tkey("t1"));
    assert_eq!(swaps[0][0].expected, read.version(&tkey("t1")));
    assert_eq!(swaps[1][0].key, tkey("t2"));
    assert_eq!(swaps[1][0].expected, read.version(&tkey("t2")));
    let t1 = task_claim(&remote, "t1").unwrap();
    let t2 = task_claim(&remote, "t2").unwrap();
    assert!(t1.owned_by(&runner_engine(), &build(1)));
    assert!(t2.owned_by(&runner_engine(), &build(2)));
    assert_eq!((t1.note, t2.note), (Some(first_note), Some(second_note)));
}

/// A class for the release, whose pushed work is at `tree` (`None`: it cannot be read).
fn class_at(end: RunEnd, tree: Option<&str>, max_attempts: u32) -> ClaimClass {
    let tree = tree.map(str::to_string);
    let tree: TreeOf = Arc::new(move || {
        let tree = tree.clone();
        Box::pin(async move { tree })
    });
    ClaimClass {
        end,
        tree,
        max_attempts,
        max_limit_ends: 6,
        max_give_backs: 3,
    }
}

// Finished work stays marked on the remote.

fn names(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| name.to_string()).collect()
}

/// The leaves `names` under a task now, with no todos and none opened again.
fn now(names: &[&str]) -> LeavesNow {
    names
        .iter()
        .map(|name| (name.to_string(), LeafNow::default()))
        .collect()
}

/// What a release of work in `state` keeps, with the leaves `finished`.
fn kept_finished(state: OwnerState, finished: &[&str]) -> KeptState {
    KeptState {
        finished: names(finished),
        ..kept(state, None)
    }
}

/// A group `g` of the leaves `a` and `b`.
fn group_of_two() -> PickGraph {
    PickGraph::new(
        vec![task("g")],
        vec![PickTask::group("g", &["a", "b"]), leaf("a"), leaf("b")],
    )
}

#[gpui::test]
async fn an_old_claim_body_without_finished_leaves_reads_and_writes_back_the_same(
    _cx: &mut TestAppContext,
) {
    let old = "state = \"stopped\"\nprepared_commit = \"c1\"\n";
    let read: TaskClaim = toml::from_str(old).unwrap();
    assert!(read.finished.is_empty());
    assert_eq!(read.kept(), Some(kept(OwnerState::Stopped, Some("c1"))));
    assert_eq!(
        toml::to_string(&read).unwrap(),
        old,
        "it writes back as it was"
    );

    let marked = TaskClaim::released(&kept_finished(OwnerState::Done, &["a", "b"]));
    let text = toml::to_string(&marked).unwrap();
    assert_eq!(toml::from_str::<TaskClaim>(&text).unwrap(), marked);
}

#[gpui::test]
async fn a_release_marks_done_work_done_only_when_the_graph_shows_it_ended(
    _cx: &mut TestAppContext,
) {
    let ended = finished_leaf();
    let open = one_leaf();
    let done = owner(&build(1), OwnerState::Done);
    let marked = |kept: Option<KeptState>| kept.map(|kept| (kept.state, kept.finished));
    assert_eq!(
        marked(KeptState::at_release(Some(&done), Some(&ended), &task("a"))),
        Some((OwnerState::Done, names(&["a"])))
    );
    // A done owner the graph does not bear out, or no owner, keeps nothing.
    assert_eq!(
        KeptState::at_release(Some(&done), Some(&open), &task("a")),
        None
    );
    assert_eq!(KeptState::at_release(Some(&done), None, &task("a")), None);
    assert_eq!(KeptState::at_release(None, Some(&ended), &task("a")), None);
    // Other kept work keeps its own state.
    let stopped = owner(&build(1), OwnerState::Stopped);
    assert_eq!(
        marked(KeptState::at_release(
            Some(&stopped),
            Some(&open),
            &task("a")
        )),
        Some((OwnerState::Stopped, names(&[])))
    );
}

#[gpui::test]
async fn a_release_of_finished_work_keeps_a_done_record_in_its_one_swap(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &request(1, &["t1"])).await;
    let read = remote.snapshot(&[tkey("t1"), lane_key(&engine(), &build(1))]);
    let swaps = remote.swap_count();

    let done = kept_finished(OwnerState::Done, &["t1"]);
    assert_eq!(
        release_from(&remote, &engine(), 1, "t1", Some(&done)).await,
        Ok(true)
    );

    let all = remote.swaps.lock().clone();
    assert_eq!(all.len(), swaps + 1, "one swap");
    let swap = &all[swaps];
    assert_eq!(swap.len(), 2);
    for write in swap {
        assert_eq!(write.expected, read.version(&write.key), "{write:?}");
    }
    let marked = written_claim(swap, "t1").expect("the task's record is kept");
    assert_eq!(marked.owner(), None);
    assert_eq!(marked.state, Some(OwnerState::Done));
    assert_eq!(marked.finished, names(&["t1"]));
    assert_eq!(task_claim(&remote, "t1").unwrap(), marked);
    assert!(lane_claim(&remote, &engine(), &build(1)).is_none());
}

#[gpui::test]
async fn an_unreachable_remote_on_a_done_release_writes_nothing(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &request(1, &["t1"])).await;
    let keys = [tkey("t1"), lane_key(&engine(), &build(1))];
    let before = remote.snapshot(&keys);

    *remote.unreachable.lock() = true;
    let done = kept_finished(OwnerState::Done, &["t1"]);
    let released = release_from(&remote, &engine(), 1, "t1", Some(&done)).await;

    assert!(
        matches!(released, Err(StateError::RemoteUnreachable(_))),
        "{released:?}"
    );
    assert_eq!(remote.snapshot(&keys), before);
}

#[gpui::test]
async fn every_engine_skips_a_task_released_done(_cx: &mut TestAppContext) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    released(
        &remote,
        "t1",
        Some(&kept_finished(OwnerState::Done, &["t1"])),
        None,
    );
    let before = remote.snapshot(&[tkey("t1")]);
    let leaves = BTreeMap::from([(task("t1"), now(&["t1"]))]);

    // A PC's lane and a hosted lane alike.
    for asked in [request(1, &["t1"]), hosted(1, &["t1"], "r1")] {
        let asked = ClaimRequest {
            leaves: leaves.clone(),
            ..asked
        };
        let outcome = claim_on(&remote, &asked).await;
        let ClaimOutcome::Idle { skipped, reason } = &outcome else {
            panic!("expected idle, got {outcome:?}");
        };
        assert_eq!(skipped[0].skip, Skip::Done);
        assert_eq!(skipped[0].holder(), None);
        assert!(
            reason
                .to_string()
                .contains("t1 is finished, waiting to merge"),
            "{reason}"
        );
    }
    assert_eq!(remote.swap_count(), 0, "nothing is written");
    assert_eq!(remote.snapshot(&[tkey("t1")]), before);
}

#[gpui::test]
async fn a_marker_naming_a_leaf_the_definition_no_longer_has_is_ignored(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    // Done naming a leaf that is gone, done before a leaf was added, and stopped work naming a
    // leaf that is gone.
    released(
        &remote,
        "t1",
        Some(&kept_finished(OwnerState::Done, &["gone"])),
        None,
    );
    released(
        &remote,
        "t2",
        Some(&kept_finished(OwnerState::Done, &["a"])),
        None,
    );
    released(
        &remote,
        "t3",
        Some(&kept_finished(OwnerState::Stopped, &["gone", "a"])),
        None,
    );
    let leaves = BTreeMap::from([
        (task("t1"), now(&["a"])),
        (task("t2"), now(&["a", "b"])),
        (task("t3"), now(&["a", "b"])),
    ]);
    let ask = |lane: u32, id: &str| ClaimRequest {
        leaves: leaves.clone(),
        ..request(lane, &[id])
    };

    // Ignored, a done record is an ordinary released record: taken, nothing kept.
    for (lane, id) in [(1, "t1"), (2, "t2")] {
        assert_eq!(
            claim_on(&remote, &ask(lane, id)).await,
            ClaimOutcome::Claimed {
                task: task(id),
                adopted: false,
                taken_over: None,
            }
        );
        assert!(task_claim(&remote, id).unwrap().finished.is_empty(), "{id}");
    }
    // Stopped work keeps its state without the finished leaves.
    assert_eq!(
        claim_on(&remote, &ask(3, "t3")).await,
        ClaimOutcome::Claimed {
            task: task("t3"),
            adopted: false,
            taken_over: Some(kept(OwnerState::Stopped, None)),
        }
    );
    assert!(task_claim(&remote, "t3").unwrap().finished.is_empty());
}

#[gpui::test]
async fn a_persons_take_over_keeps_the_finished_leaves(_cx: &mut TestAppContext) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    let stopped = kept_finished(OwnerState::Stopped, &["a"]);
    released(
        &remote,
        "g",
        Some(&stopped),
        Some(&hosted_note(1, "tree-a")),
    );
    let asked = ClaimRequest {
        leaves: BTreeMap::from([(task("g"), now(&["a", "b"]))]),
        ..request(1, &["g"])
    };

    let outcome = claim_on(&remote, &asked).await;

    assert_eq!(
        outcome,
        ClaimOutcome::Claimed {
            task: task("g"),
            adopted: false,
            taken_over: Some(stopped),
        }
    );
    let record = task_claim(&remote, "g").unwrap();
    assert!(record.owned_by(&engine(), &build(1)), "{record:?}");
    assert_eq!(record.note, None, "a person's take-over clears the note");
    assert_eq!(
        record.finished,
        names(&["a"]),
        "and keeps the finished leaves"
    );
    // Adopted again by the same lane, nothing is written and the leaves stay.
    let swaps = remote.swap_count();
    assert!(matches!(
        claim_on(&remote, &asked).await,
        ClaimOutcome::Claimed { adopted: true, .. }
    ));
    assert_eq!(remote.swap_count(), swaps);
    assert_eq!(task_claim(&remote, "g").unwrap().finished, names(&["a"]));
}

#[gpui::test]
async fn a_fresh_engine_does_not_pick_a_task_an_earlier_job_finished_and_released(
    cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    // An earlier job finished `a`, and its engine released the claim.
    let earlier = remote_harness(&remote);
    let _earlier = start(&earlier, start_request(), cx).await;
    earlier.update_graph(|tasks| finish(tasks, "a"));
    earlier.set_run("a", RunStatus::Succeeded, cx);
    assert_eq!(
        task_claim(&remote, "a").unwrap().state,
        Some(OwnerState::Done)
    );
    let swaps = remote.swap_count();

    // A fresh engine (a PC's) with empty local state, whose definition of `a` does not show it
    // finished until it merges.
    let fresh = remote_harness(&remote);
    let _fresh = start(&fresh, start_request(), cx).await;

    assert!(fresh.engine.job_tasks().is_empty());
    assert!(
        fresh.state().owners.is_empty(),
        "{:?}",
        fresh.state().owners
    );
    let lane = fresh.lane("build", 1);
    assert_eq!(lane.state, LaneState::Idle);
    assert!(
        reason_text(&lane.reason).contains("finished, waiting to merge"),
        "{:?}",
        lane.reason
    );
    assert_eq!(remote.swap_count(), swaps, "nothing is written");
    assert_eq!(task_claim(&remote, "a").unwrap().owner(), None);
}

#[gpui::test]
async fn an_engine_taking_over_an_owner_with_one_leaf_finished_runs_only_the_other(
    cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    // Another engine's lane finished `a` under `g`, stopped and released it.
    released(
        &remote,
        "g",
        Some(&kept_finished(OwnerState::Stopped, &["a"])),
        None,
    );
    let harness = remote_harness_with(&remote, group_of_two());

    let _started = start(&harness, start_request(), cx).await;

    assert_eq!(harness.engine.job_tasks(), ["b"]);
    let record = task_claim(&remote, "g").unwrap();
    assert!(record.owned_by(&engine(), &build(1)), "{record:?}");
    assert_eq!(record.finished, names(&["a"]));

    // `b` finishes: the owner turns done without running `a`, and the release marks both.
    harness.update_graph(|tasks| finish(tasks, "b"));
    harness.set_run("b", RunStatus::Succeeded, cx);

    assert_eq!(harness.engine.job_tasks(), ["b"], "a is never run");
    let record = task_claim(&remote, "g").unwrap();
    assert_eq!(record.owner(), None);
    assert_eq!(record.state, Some(OwnerState::Done));
    assert_eq!(record.finished, names(&["a", "b"]));
}

fn todos(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}

/// `task` with the todos `names`.
fn with_todos(mut task: PickTask, names: &[&str]) -> PickTask {
    task.todos = todos(names);
    task
}

#[gpui::test]
async fn a_done_marker_is_ignored_once_a_leaf_got_another_todo_or_was_opened_again(
    _cx: &mut TestAppContext,
) {
    let _notes = ClaimNotes::scoped();
    let done = KeptState {
        finished_todos: BTreeMap::from([("t1".to_string(), todos(&["implement"]))]),
        ..kept_finished(OwnerState::Done, &["t1"])
    };
    let leaf_now = |names: &[&str], reopened: bool| {
        BTreeMap::from([(
            "t1".to_string(),
            LeafNow {
                todos: todos(names),
                reopened,
            },
        )])
    };
    // The same definition keeps the marker; a record from before the todos were kept too.
    assert!(done.marker_holds(Some(&leaf_now(&["implement"], false))));
    let old = kept_finished(OwnerState::Done, &["t1"]);
    assert!(old.marker_holds(Some(&leaf_now(&["implement", "fix"], false))));
    // Another todo, or the leaf opened again: the marker no longer holds.
    assert!(!done.marker_holds(Some(&leaf_now(&["implement", "fix"], false))));
    assert!(!done.marker_holds(Some(&leaf_now(&["implement"], true))));
    assert!(!old.marker_holds(Some(&leaf_now(&[], true))));

    let remote = Arc::new(FakeRemote::default());
    released(&remote, "t1", Some(&done), None);
    let text = remote.records.lock()[&tkey("t1")].body.clone();
    assert_eq!(
        toml::from_str::<TaskClaim>(&text).unwrap(),
        TaskClaim::released(&done)
    );
    let ask = |lane: u32, now: LeavesNow| ClaimRequest {
        leaves: BTreeMap::from([(task("t1"), now)]),
        ..request(lane, &["t1"])
    };
    // Unchanged: skipped as finished, waiting to merge.
    let outcome = claim_on(&remote, &ask(1, leaf_now(&["implement"], false))).await;
    assert!(
        matches!(&outcome, ClaimOutcome::Idle { skipped, .. } if skipped[0].skip == Skip::Done),
        "{outcome:?}"
    );
    assert_eq!(remote.swap_count(), 0);
    // A new todo: taken as an ordinary released record, with nothing kept.
    assert_eq!(
        claim_on(&remote, &ask(1, leaf_now(&["implement", "fix"], false))).await,
        ClaimOutcome::Claimed {
            task: task("t1"),
            adopted: false,
            taken_over: None,
        }
    );
    let record = task_claim(&remote, "t1").unwrap();
    assert!(record.owned_by(&engine(), &build(1)), "{record:?}");
    assert!(record.finished.is_empty() && record.finished_todos.is_empty());
}

#[gpui::test]
async fn a_fresh_engine_takes_a_task_released_done_whose_leaf_got_another_todo(
    cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let earlier = remote_harness_with(
        &remote,
        PickGraph::new(vec![task("a")], vec![with_todos(leaf("a"), &["implement"])]),
    );
    let _earlier = start(&earlier, start_request(), cx).await;
    earlier.update_graph(|tasks| finish(tasks, "a"));
    earlier.set_run("a", RunStatus::Succeeded, cx);
    let marked = task_claim(&remote, "a").unwrap();
    assert_eq!(marked.state, Some(OwnerState::Done));
    assert_eq!(
        marked.finished_todos,
        BTreeMap::from([("a".to_string(), todos(&["implement"]))])
    );

    // A person added a todo to `a`: the fresh engine's definition has it, so `a` runs again.
    let fresh = remote_harness_with(
        &remote,
        PickGraph::new(
            vec![task("a")],
            vec![with_todos(leaf("a"), &["implement", "fix"])],
        ),
    );
    let _fresh = start(&fresh, start_request(), cx).await;

    assert_eq!(fresh.engine.job_tasks(), ["a"]);
    let record = task_claim(&remote, "a").unwrap();
    assert!(record.owned_by(&engine(), &build(1)), "{record:?}");
    assert!(record.finished.is_empty());
}

#[gpui::test]
async fn a_restarted_engine_keeps_the_leaves_its_lane_took_over_finished(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    // Another engine's lane finished `a` under `g`, stopped and released it; this engine's lane
    // took it over and runs `b`.
    released(
        &remote,
        "g",
        Some(&kept_finished(OwnerState::Stopped, &["a"])),
        None,
    );
    let first = remote_harness_with(&remote, group_of_two());
    let _first = start(&first, start_request(), cx).await;
    assert_eq!(first.engine.job_tasks(), ["b"]);

    // The PC restarts: a new dispatcher of the same engine, its store keeping the owner, over
    // the same remote. It adopts its claim and still counts `a` finished.
    let second = remote_harness_with(&remote, group_of_two());
    second
        .writer
        .transact(|tx| put_owner(tx, &task("g"), &owner(&build(1), OwnerState::Active)))
        .unwrap();
    let _second = start(&second, start_request(), cx).await;

    assert_eq!(second.engine.job_tasks(), ["b"], "a is not run again");
    assert_eq!(task_claim(&remote, "g").unwrap().finished, names(&["a"]));

    // `b` finishes: the release marks both done.
    second.update_graph(|tasks| finish(tasks, "b"));
    second.set_run("b", RunStatus::Succeeded, cx);

    assert_eq!(second.engine.job_tasks(), ["b"]);
    let record = task_claim(&remote, "g").unwrap();
    assert_eq!(record.owner(), None);
    assert_eq!(record.state, Some(OwnerState::Done));
    assert_eq!(record.finished, names(&["a", "b"]));
}

#[gpui::test]
async fn a_claim_replacing_a_previous_task_done_there_keeps_its_done_record(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &request(1, &["t0"])).await;
    let swaps = remote.swap_count();
    let done = kept_finished(OwnerState::Done, &["t0"]);
    let asked = ClaimRequest {
        replaces_previous: true,
        previous_kept: BTreeMap::from([(task("t0"), done.clone())]),
        ..request(1, &["t1"])
    };

    assert!(matches!(
        claim_on(&remote, &asked).await,
        ClaimOutcome::Claimed { adopted: false, .. }
    ));

    assert_eq!(remote.swap_count(), swaps + 1, "one swap");
    assert_eq!(
        task_claim(&remote, "t0").unwrap(),
        TaskClaim::released(&done)
    );
    assert_eq!(
        lane_claim(&remote, &engine(), &build(1)).unwrap().task,
        task("t1")
    );
}

// A done record stays, and a person can take it over.

/// A record of `id` released done with `id` its finished leaf.
fn released_done(remote: &FakeRemote, id: &str) {
    released(
        remote,
        id,
        Some(&kept_finished(OwnerState::Done, &[id])),
        None,
    );
}

/// The dispatcher of a hosted engine (runner label `gh-1`, only the `ci` kind) over `remote`.
fn hosted_remote_harness(
    remote: &Arc<FakeRemote>,
    graph: PickGraph,
    cx: &mut TestAppContext,
) -> Harness {
    let table = "[[kind]]\nname = \"ci\"\nrunner = \"gh-1\"\n";
    let harness = harness(table, graph, &[]);
    let system = RemoteSystem {
        engine: runner_engine(),
        record: AuthorityRecord::default(),
        state: remote.clone(),
    };
    *harness.host.authority.borrow_mut() = Some(LanesAuthority {
        system: Arc::new(system),
        retry: policy(),
    });
    cx.update(|cx| {
        crate::EngineScope {
            runner: Some("gh-1".to_string()),
            only_kind: Some("ci".to_string()),
        }
        .set(cx)
    });
    harness
}

fn hosted_start() -> crate::StartLanes {
    crate::StartLanes {
        only_kind: Some("ci".to_string()),
        ..start_request()
    }
}

#[gpui::test]
async fn a_class_release_counts_from_the_records_note_in_one_swap(_cx: &mut TestAppContext) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    // An earlier run left a note on tree-a; this run took the task over with it.
    released(&remote, "t1", None, Some(&hosted_note(1, "tree-a")));
    claim_on(&remote, &hosted(1, &["t1"], "r2")).await;
    ClaimNotes::set_class(
        &runner_engine(),
        &task("t1"),
        class_at(timed_out(), Some("tree-a"), 3),
    );
    let swaps = remote.swap_count();

    assert_eq!(
        release_from(&remote, &runner_engine(), 1, "t1", None).await,
        Ok(true)
    );

    assert_eq!(remote.swap_count(), swaps + 1, "one compare-and-swap");
    let record = task_claim(&remote, "t1").unwrap();
    let want = after(Some(&hosted_note(1, "tree-a")), timed_out(), "tree-a");
    assert_eq!(record.note, Some(want));
    assert_eq!(record.note.as_ref().map(|note| note.attempts), Some(2));
    assert_eq!(record.owner(), None);
    assert_eq!(record.kept(), None, "not halted below max_attempts");
    assert!(lane_claim(&remote, &runner_engine(), &build(1)).is_none());
    assert!(
        ClaimNotes::class(&runner_engine(), &task("t1")).is_none(),
        "a class is forgotten once its release ended"
    );
}

#[gpui::test]
async fn a_class_release_of_a_usage_limit_with_no_reset_time_counts_once_and_keeps_the_count(
    _cx: &mut TestAppContext,
) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    let limited = RunEnd {
        class: EndClass::UsageLimit,
        usage_limit: true,
        cancel_recorded: false,
        reset: UsageReset::NotNamed,
    };
    let lane = build(1);
    for end in 1..=3 {
        claim_on(&remote, &hosted(1, &["t1"], "r2")).await;
        ClaimNotes::set_class(&runner_engine(), &task("t1"), class_at(limited, None, 3));
        assert_eq!(
            release_from(&remote, &runner_engine(), 1, "t1", None).await,
            Ok(true)
        );
        // A second release of the same claim (the job's give-back) finds it gone: no count.
        ClaimNotes::set_class(&runner_engine(), &task("t1"), class_at(limited, None, 3));
        assert_eq!(
            release_from(&remote, &runner_engine(), 1, "t1", None).await,
            Ok(false)
        );
        let note = task_claim(&remote, "t1").unwrap().note.unwrap();
        assert_eq!(
            (note.attempts, note.usage_ends),
            (0, end),
            "after end {end}"
        );
        assert_eq!(
            ClaimNotes::released_usage_ends(&runner_engine(), &lane),
            Some(end)
        );
        if end == 3 {
            assert_eq!(
                task_claim(&remote, "t1")
                    .unwrap()
                    .kept()
                    .map(|kept| kept.state),
                Some(OwnerState::Halted),
                "the third end keeps the task halted"
            );
        }
    }
    // Any other class written forgets the count.
    released(&remote, "t1", None, Some(&hosted_note(0, "tree-a")));
    claim_on(&remote, &hosted(1, &["t1"], "r3")).await;
    ClaimNotes::set_class(
        &runner_engine(),
        &task("t1"),
        class_at(timed_out(), None, 3),
    );
    release_from(&remote, &runner_engine(), 1, "t1", None)
        .await
        .unwrap();
    assert_eq!(
        ClaimNotes::released_usage_ends(&runner_engine(), &lane),
        None
    );
}

#[gpui::test]
async fn a_class_release_that_reaches_max_attempts_keeps_the_task_halted(_cx: &mut TestAppContext) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    released(&remote, "t1", None, Some(&hosted_note(2, "tree-a")));
    claim_on(&remote, &hosted(1, &["t1"], "r3")).await;
    // The tree cannot be read: the record's own tree is kept, so the try counts on it.
    ClaimNotes::set_class(
        &runner_engine(),
        &task("t1"),
        class_at(timed_out(), None, 3),
    );

    release_from(&remote, &runner_engine(), 1, "t1", None)
        .await
        .unwrap();

    let record = task_claim(&remote, "t1").unwrap();
    let note = record.note.clone().unwrap();
    assert_eq!(note.attempts, 3);
    assert!(reached(&note, 3, 6, 3));
    assert_eq!(
        record.kept().map(|kept| kept.state),
        Some(OwnerState::Halted)
    );
}

#[gpui::test]
async fn a_class_release_that_reaches_max_attempts_keeps_done_work_done(_cx: &mut TestAppContext) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    released(&remote, "t1", None, Some(&hosted_note(2, "tree-a")));
    claim_on(&remote, &hosted(1, &["t1"], "r3")).await;
    ClaimNotes::set_class(
        &runner_engine(),
        &task("t1"),
        class_at(timed_out(), None, 3),
    );
    let done = kept_finished(OwnerState::Done, &["t1"]);

    release_from(&remote, &runner_engine(), 1, "t1", Some(&done))
        .await
        .unwrap();

    let record = task_claim(&remote, "t1").unwrap();
    let note = record.note.clone().unwrap();
    assert_eq!(note.attempts, 3);
    assert!(reached(&note, 3, 6, 3));
    assert_eq!(record.kept().map(|kept| kept.state), Some(OwnerState::Done));
}

#[gpui::test]
async fn a_class_release_for_a_usage_limit_does_not_count_and_a_new_tree_restarts(
    _cx: &mut TestAppContext,
) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    released(&remote, "t1", None, Some(&hosted_note(2, "tree-a")));
    claim_on(&remote, &hosted(1, &["t1"], "r3")).await;
    let limited = RunEnd {
        class: EndClass::UsageLimit,
        usage_limit: true,
        cancel_recorded: false,
        reset: UsageReset::Named,
    };
    ClaimNotes::set_class(
        &runner_engine(),
        &task("t1"),
        class_at(limited, Some("tree-a"), 3),
    );
    release_from(&remote, &runner_engine(), 1, "t1", None)
        .await
        .unwrap();
    let note = task_claim(&remote, "t1").unwrap().note.unwrap();
    assert_eq!((note.attempts, note.class), (2, EndClass::UsageLimit));

    // Work that changed the tree starts the count again.
    claim_on(&remote, &hosted(1, &["t1"], "r4")).await;
    ClaimNotes::set_class(
        &runner_engine(),
        &task("t1"),
        class_at(timed_out(), Some("tree-b"), 3),
    );
    release_from(&remote, &runner_engine(), 1, "t1", None)
        .await
        .unwrap();
    let note = task_claim(&remote, "t1").unwrap().note.unwrap();
    assert_eq!(
        (note.attempts, note.limit_ends, note.tree.as_str()),
        (0, 1, "tree-b")
    );
}

#[gpui::test]
async fn a_class_release_the_remote_refuses_leaves_the_claim_and_keeps_the_class(
    _cx: &mut TestAppContext,
) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &hosted(1, &["t1"], "r1")).await;
    ClaimNotes::set_class(
        &runner_engine(),
        &task("t1"),
        class_at(timed_out(), Some("tree-a"), 3),
    );
    *remote.unreachable.lock() = true;

    assert!(
        release_from(&remote, &runner_engine(), 1, "t1", None)
            .await
            .is_err()
    );

    *remote.unreachable.lock() = false;
    let record = task_claim(&remote, "t1").unwrap();
    assert!(
        record.owned_by(&runner_engine(), &build(1)),
        "the claim stays"
    );
    assert!(
        ClaimNotes::class(&runner_engine(), &task("t1")).is_some(),
        "kept for the release tried again"
    );
    // The release tried again writes the note.
    release_from(&remote, &runner_engine(), 1, "t1", None)
        .await
        .unwrap();
    assert_eq!(
        task_claim(&remote, "t1")
            .unwrap()
            .note
            .map(|note| note.attempts),
        Some(1)
    );
}

#[gpui::test]
async fn the_lane_holding_answers_the_claim_of_any_run_of_the_lane(_cx: &mut TestAppContext) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    assert_eq!(
        lane_holding(remote.as_ref(), &runner_engine(), &build(1)).await,
        Ok(None),
        "nothing held"
    );
    claim_on(&remote, &hosted(1, &["t1"], "r1")).await;
    let (held, claim) = lane_holding(remote.as_ref(), &runner_engine(), &build(1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(held, task("t1"));
    assert_eq!(claim.run, Some(hosted_run("r1")));
    assert_eq!(
        lane_holding(remote.as_ref(), &runner_engine(), &build(2)).await,
        Ok(None)
    );
}

#[gpui::test]
async fn a_done_record_stays_when_every_todo_of_its_task_is_closed(cx: &mut TestAppContext) {
    // Closed todos do not show the work merged, so no pass deletes the record, on a PC or a
    // hosted engine.
    let remote = Arc::new(FakeRemote::default());
    released_done(&remote, "a");
    let before = remote.snapshot(&[tkey("a")]);
    let harness = remote_harness_with(&remote, finished_leaf());
    let started = start(&harness, start_request(), cx).await;
    cx.update(|cx| started.dispatcher.as_ref().unwrap().pick_now(cx));
    cx.run_until_parked();
    assert_eq!(remote.swap_count(), 0);
    assert_eq!(remote.snapshot(&[tkey("a")]), before);
    drop(started);
    drop(harness);

    let harness = hosted_remote_harness(&remote, finished_leaf(), cx);
    let started = start(&harness, hosted_start(), cx).await;
    cx.update(|cx| started.dispatcher.as_ref().unwrap().pick_now(cx));
    cx.run_until_parked();
    assert_eq!(remote.swap_count(), 0);
    assert_eq!(remote.snapshot(&[tkey("a")]), before);
}

#[gpui::test]
async fn a_done_record_stays_while_its_task_is_open_and_after_its_own_engine_ended_it(
    cx: &mut TestAppContext,
) {
    // Open on a PC: the record stays and the lane skips it.
    let remote = Arc::new(FakeRemote::default());
    released_done(&remote, "a");
    let before = remote.snapshot(&[tkey("a")]);
    let harness = remote_harness(&remote);
    let started = start(&harness, start_request(), cx).await;
    cx.update(|cx| started.dispatcher.as_ref().unwrap().pick_now(cx));
    cx.run_until_parked();
    assert!(harness.engine.job_tasks().is_empty());
    assert_eq!(remote.swap_count(), 0);
    assert_eq!(remote.snapshot(&[tkey("a")]), before);
    drop(started);
    drop(harness);

    // The engine that released it done shows it ended before it merges: it keeps the record
    // through its later passes.
    let remote = Arc::new(FakeRemote::default());
    let harness = remote_harness(&remote);
    let started = start(&harness, start_request(), cx).await;
    harness.update_graph(|tasks| finish(tasks, "a"));
    harness.set_run("a", RunStatus::Succeeded, cx);
    cx.update(|cx| started.dispatcher.as_ref().unwrap().pick_now(cx));
    cx.run_until_parked();
    let record = task_claim(&remote, "a").expect("the done record stays");
    assert_eq!(record.state, Some(OwnerState::Done));
}

#[gpui::test]
async fn a_hosted_engine_keeps_the_done_record_of_a_task_that_is_open(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    released_done(&remote, "a");
    let before = remote.snapshot(&[tkey("a")]);
    let harness = hosted_remote_harness(&remote, one_leaf(), cx);

    let started = start(&harness, hosted_start(), cx).await;
    cx.update(|cx| started.dispatcher.as_ref().unwrap().pick_now(cx));
    cx.run_until_parked();

    assert!(harness.engine.job_tasks().is_empty());
    assert_eq!(remote.swap_count(), 0);
    assert_eq!(remote.snapshot(&[tkey("a")]), before);
}

#[gpui::test]
async fn a_persons_take_over_at_a_pc_takes_a_done_record_and_keeps_its_finished_leaves(
    _cx: &mut TestAppContext,
) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    let done = KeptState {
        finished_todos: BTreeMap::from([("t1".to_string(), todos(&["implement", "review"]))]),
        ..kept_finished(OwnerState::Done, &["t1"])
    };
    released(&remote, "t1", Some(&done), None);
    // A person reopened `review`, which never started: the names are the same and the leaf does
    // not show as opened again, so the marker still holds.
    let leaves = BTreeMap::from([(
        task("t1"),
        BTreeMap::from([(
            "t1".to_string(),
            LeafNow {
                todos: todos(&["implement", "review"]),
                reopened: false,
            },
        )]),
    )]);
    let ask = |asked: ClaimRequest, person: bool| ClaimRequest {
        leaves: leaves.clone(),
        by_person: person.then(|| task("t1")),
        ..asked
    };

    // A lane's own pick skips it, at a PC and on a hosted engine, and a hosted engine skips it
    // even when its store names a person.
    for asked in [
        ask(request(1, &["t1"]), false),
        ask(hosted(1, &["t1"], "r1"), false),
        ask(hosted(1, &["t1"], "r1"), true),
    ] {
        let outcome = claim_on(&remote, &asked).await;
        assert!(
            matches!(&outcome, ClaimOutcome::Idle { skipped, .. } if skipped[0].skip == Skip::Done),
            "{outcome:?}"
        );
    }
    assert_eq!(remote.swap_count(), 0);

    // A person's take-over at a PC proceeds and keeps the finished leaves.
    let outcome = claim_on(&remote, &ask(request(1, &["t1"]), true)).await;
    assert_eq!(
        outcome,
        ClaimOutcome::Claimed {
            task: task("t1"),
            adopted: false,
            taken_over: Some(done.clone()),
        }
    );
    let record = task_claim(&remote, "t1").unwrap();
    assert!(record.owned_by(&engine(), &build(1)), "{record:?}");
    assert_eq!(record.finished, names(&["t1"]));
    assert_eq!(record.finished_todos, done.finished_todos);
}

#[gpui::test]
async fn a_lane_a_person_gave_a_task_released_done_takes_it_over_and_others_skip_it(
    cx: &mut TestAppContext,
) {
    for person in [false, true] {
        let remote = Arc::new(FakeRemote::default());
        released_done(&remote, "a");
        let harness = remote_harness(&remote);
        let mut stopped = owner(&build(1), OwnerState::Stopped);
        if person {
            stopped.by = Author::Person("a person".to_string());
        }
        harness
            .writer
            .transact(|tx| put_owner(tx, &task("a"), &stopped))
            .unwrap();

        let _started = start(&harness, start_request(), cx).await;
        cx.run_until_parked();

        let took = remote.swaps.lock().iter().any(|swap| {
            written_claim(swap, "a").is_some_and(|claim| claim.owned_by(&engine(), &build(1)))
        });
        assert_eq!(took, person, "person {person}");
        assert!(harness.engine.job_tasks().is_empty(), "a is not run again");
        let record = task_claim(&remote, "a").unwrap();
        assert_eq!(
            record.finished,
            names(&["a"]),
            "person {person}: {record:?}"
        );
    }
}

// The progress of a hosted lane, in its own lane ref.

fn some_progress(phase: &str) -> Progress {
    Progress {
        lifecycle: ProgressLifecycle::Running,
        phase: phase.to_string(),
        ..Progress::default()
    }
}

fn lane_progress(remote: &FakeRemote, engine: &EngineId, lane: &LaneId) -> Option<Progress> {
    let body = remote.body(&lane_key(engine, lane))?;
    toml::from_str::<LaneClaim>(&body).unwrap().progress
}

#[test]
fn a_lane_claim_written_before_progress_existed_reads() {
    let old = toml::from_str::<LaneClaim>("task = \"a\"\nruns_on = \"laptop\"\n").unwrap();
    assert_eq!(old.task, task("a"));
    assert_eq!(old.progress, None);
    // A claim with no progress does not write the key.
    assert!(!toml::to_string(&old).unwrap().contains("progress"));
}

#[test]
fn progress_round_trips_in_a_lane_claim() {
    let claim = LaneClaim {
        task: task("a"),
        work_ahead: false,
        runs_on: Some("laptop".to_string()),
        progress: Some(some_progress("working")),
    };
    let text = toml::to_string(&claim).unwrap();
    assert_eq!(toml::from_str::<LaneClaim>(&text).unwrap(), claim);
}

#[test]
fn progress_is_one_swap_of_the_engines_own_lane_ref() {
    let remote = FakeRemote::default();
    held_by(&remote, &engine(), &build(1), "a");
    held_by(&remote, &other_engine(), &build(1), "b");
    let task_before = remote.body(&task_key(&task("a")).unwrap());
    let other_before = remote.body(&lane_key(&other_engine(), &build(1)));
    let swaps_before = remote.swap_count();

    let outcome = futures::executor::block_on(write_progress(
        &remote,
        &engine(),
        &build(1),
        &some_progress("working"),
    ));

    assert_eq!(outcome, Ok(ProgressWrite::Written));
    assert_eq!(remote.swap_count(), swaps_before + 1);
    let swaps = remote.swaps.lock();
    let swap = swaps.last().unwrap();
    assert_eq!(swap.len(), 1);
    assert_eq!(swap[0].key, lane_key(&engine(), &build(1)));
    drop(swaps);
    assert_eq!(
        lane_progress(&remote, &engine(), &build(1)),
        Some(some_progress("working"))
    );
    // The task's ref and the other engine's lane are not touched.
    assert_eq!(remote.body(&task_key(&task("a")).unwrap()), task_before);
    assert_eq!(
        remote.body(&lane_key(&other_engine(), &build(1))),
        other_before
    );
}

#[test]
fn progress_is_skipped_while_the_budget_is_spent_and_written_by_the_next_try() {
    let remote = FakeRemote::default();
    held_by(&remote, &engine(), &build(1), "a");
    let swaps_before = remote.swap_count();
    *remote.budget_spent.lock() = true;

    let skipped = futures::executor::block_on(write_progress(
        &remote,
        &engine(),
        &build(1),
        &some_progress("old"),
    ));
    assert_eq!(skipped, Ok(ProgressWrite::BudgetSpent));
    assert_eq!(remote.swap_count(), swaps_before);
    assert_eq!(lane_progress(&remote, &engine(), &build(1)), None);

    *remote.budget_spent.lock() = false;
    let written = futures::executor::block_on(write_progress(
        &remote,
        &engine(),
        &build(1),
        &some_progress("newer"),
    ));
    assert_eq!(written, Ok(ProgressWrite::Written));
    assert_eq!(
        lane_progress(&remote, &engine(), &build(1)),
        Some(some_progress("newer"))
    );
}

#[test]
fn a_lane_with_no_claim_gets_no_progress_write() {
    let remote = FakeRemote::default();
    let outcome = futures::executor::block_on(write_progress(
        &remote,
        &engine(),
        &build(1),
        &some_progress("working"),
    ));
    assert_eq!(outcome, Ok(ProgressWrite::NoClaim));
    assert_eq!(remote.swap_count(), 0);
}

#[test]
fn a_failed_progress_write_is_not_tried_again_and_leaves_the_record() {
    let remote = FakeRemote::default();
    held_by(&remote, &engine(), &build(1), "a");
    let before = remote.body(&lane_key(&engine(), &build(1)));
    *remote.unreachable.lock() = true;
    let swaps_before = remote.swap_count();

    let failed = futures::executor::block_on(write_progress(
        &remote,
        &engine(),
        &build(1),
        &some_progress("lost"),
    ));

    assert!(
        matches!(failed, Err(StateError::RemoteUnreachable(_))),
        "{failed:?}"
    );
    assert_eq!(remote.swap_count(), swaps_before + 1, "no second try");
    assert_eq!(remote.body(&lane_key(&engine(), &build(1))), before);
}

fn open_pr(url: &str) -> ClaimResult {
    ClaimResult {
        kind: ResultKind::Pr,
        url: Some(url.to_string()),
        state: Some(ResultState::Open),
        landed: None,
    }
}

#[test]
fn a_landed_result_survives_the_remote_record_and_its_reading() {
    let mut result = TaskResult {
        kind: ResultKind::Pr,
        url: Some("https://github.com/acme/widgets/pull/3".to_string()),
        state: Some(ResultState::Merged),
        urls: Vec::new(),
        extra: Default::default(),
    };
    let landed = Landed {
        into: "group/feature".to_string(),
        commit: "0123456789abcdef0123456789abcdef01234567".to_string(),
        at: "2026-01-01T10:00:00Z".parse().unwrap(),
    };
    result.set_landed(Some(landed.clone()));
    let record = ClaimResult::of(&result);
    assert_eq!(record.landed, Some(landed.clone()));
    let claim = TaskClaim {
        result: Some(record),
        ..TaskClaim::owned(&engine(), &build(1))
    };
    let text = toml::to_string(&claim).unwrap();
    let key = task_key(&TaskId::new("t1".to_string())).unwrap();
    let read = record_results([(&key, text.as_str())]);
    assert_eq!(read["t1"].landed(), Some(landed));
    assert_eq!(read["t1"], result);
}

#[test]
fn a_task_claim_round_trips_with_a_result_and_one_written_before_it_reads() {
    let claim = TaskClaim {
        result: Some(open_pr("https://github.com/acme/widgets/pull/1")),
        ..TaskClaim::owned(&engine(), &build(1))
    };
    let text = toml::to_string(&claim).unwrap();
    assert!(text.contains("[result]"), "{text}");
    assert!(text.contains("state = \"open\""), "{text}");
    assert_eq!(toml::from_str::<TaskClaim>(&text).unwrap(), claim);

    let old = "engine = \"engine-1\"\nlane = \"build-1\"\nstate = \"active\"\n";
    let read = toml::from_str::<TaskClaim>(old).unwrap();
    assert_eq!(read.result, None);
    assert!(!toml::to_string(&read).unwrap().contains("result"));
}

#[gpui::test]
async fn a_published_result_lands_on_the_record_and_outlives_the_release(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let waiter = InstantWaiter::default();
    let pr = open_pr("https://github.com/acme/widgets/pull/2");

    // A task with no record gets one holding the result alone.
    let published = publish_result(&*remote, &task("t1"), Some(&pr), policy(), &waiter).await;
    assert_eq!(published, Ok(true));
    assert_eq!(task_claim(&remote, "t1").unwrap().result, Some(pr.clone()));
    // The same result again writes nothing.
    let swaps = remote.swap_count();
    let again = publish_result(&*remote, &task("t1"), Some(&pr), policy(), &waiter).await;
    assert_eq!(again, Ok(false));
    assert_eq!(remote.swap_count(), swaps);

    // A lane takes the task and releases it: the result stays through both.
    claim_on(&remote, &request(1, &["t1"])).await;
    let held = task_claim(&remote, "t1").unwrap();
    assert!(held.owned_by(&engine(), &build(1)));
    assert_eq!(held.result, Some(pr.clone()));
    assert_eq!(release_on(&remote, 1, "t1").await, Ok(true));
    let left = task_claim(&remote, "t1").unwrap();
    assert_eq!(left.lane, None);
    assert_eq!(left.result, Some(pr));

    // Clearing the result deletes a record left with nothing.
    let cleared = publish_result(&*remote, &task("t1"), None, policy(), &waiter).await;
    assert_eq!(cleared, Ok(true));
    assert_eq!(task_claim(&remote, "t1"), None);
}

#[test]
fn result_changes_name_each_result_set_changed_or_cleared() {
    let a = open_pr("https://github.com/acme/widgets/pull/1");
    let merged = ClaimResult {
        state: Some(ResultState::Merged),
        ..a.clone()
    };
    let before = BTreeMap::from([("a".to_string(), a.clone()), ("b".to_string(), a.clone())]);
    let after = BTreeMap::from([
        ("a".to_string(), merged.clone()),
        ("c".to_string(), a.clone()),
    ]);
    assert_eq!(
        result_changes(&before, &after),
        vec![
            ("a".to_string(), Some(merged)),
            ("c".to_string(), Some(a)),
            ("b".to_string(), None),
        ]
    );
    assert!(result_changes(&after, &after).is_empty());
}

/// Puts on `remote` the record of `id` kept halted with its note held by `item` (none with
/// `None`) after two tries, carrying a published result.
pub(crate) fn held_halted(remote: &FakeRemote, id: &str, item: Option<&str>) -> TaskClaim {
    let note = HostedNote {
        held_by: item.map(str::to_string),
        ending: Some(bongos_hosted_model::healing::Ending::FixQueued {
            item: item.unwrap_or("fixes#9").to_string(),
        }),
        ..hosted_note(2, "tree-a")
    };
    let record = TaskClaim {
        result: Some(open_pr("https://github.com/acme/widgets/pull/7")),
        ..TaskClaim::released_with(Some(&kept(OwnerState::Halted, Some("c8"))), Some(&note))
            .unwrap()
    };
    remote.put(tkey(id), toml::to_string(&record).unwrap());
    record
}

async fn release_held_on(remote: &FakeRemote, id: &str, item: &str) -> Result<bool, StateError> {
    let waiter = InstantWaiter::default();
    release_held(remote, &task(id), item, policy(), &waiter).await
}

#[gpui::test]
async fn a_settled_fix_releases_its_halted_task_and_a_hosted_lane_takes_it(
    _cx: &mut TestAppContext,
) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    let before = held_halted(&remote, "t1", Some("fixes#1"));
    // While held, a hosted lane skips it.
    let outcome = claim_on(&remote, &hosted(1, &["t1"], "r1")).await;
    assert!(matches!(outcome, ClaimOutcome::Idle { .. }), "{outcome:?}");

    assert_eq!(release_held_on(&remote, "t1", "fixes#1").await, Ok(true));

    let released = task_claim(&remote, "t1").unwrap();
    assert_eq!(released.state, None, "no kept halted state");
    assert_eq!(released.lane, None);
    let note = released.note.clone().unwrap();
    assert_eq!((note.held_by, note.attempts), (None, 0));
    assert_eq!(note.ending, before.note.unwrap().ending);
    assert_eq!(released.result, before.result, "the result is kept");

    let outcome = claim_on(&remote, &hosted(1, &["t1"], "r2")).await;
    assert!(
        matches!(&outcome, ClaimOutcome::Claimed { task: taken, .. } if taken == &task("t1")),
        "{outcome:?}"
    );
    assert!(
        task_claim(&remote, "t1")
            .unwrap()
            .owned_by(&runner_engine(), &build(1))
    );
}

#[gpui::test]
async fn a_task_the_lane_kept_halted_is_held_by_its_fix_and_released_when_it_settles(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let before = held_halted(&remote, "t1", None);
    assert_eq!(halted_unheld(&*remote, &task("t1")).await, Ok(true));
    // Before the hold, the settling of the fix finds nothing to release.
    assert_eq!(release_held_on(&remote, "t1", "fixes#1").await, Ok(false));

    let waiter = InstantWaiter::default();
    let held = hold_halted(&*remote, &task("t1"), "fixes#1", policy(), &waiter).await;
    assert_eq!(held, Ok(true));
    let record = task_claim(&remote, "t1").unwrap();
    let note = record.note.clone().unwrap();
    assert_eq!(note.held_by.as_deref(), Some("fixes#1"));
    assert_eq!(record.result, before.result, "the result is kept");
    assert_eq!(halted_unheld(&*remote, &task("t1")).await, Ok(false));
    // Held already: a second hold writes nothing.
    let again = hold_halted(&*remote, &task("t1"), "fixes#2", policy(), &waiter).await;
    assert_eq!(again, Ok(false));

    assert_eq!(release_held_on(&remote, "t1", "fixes#1").await, Ok(true));
    let outcome = claim_on(&remote, &hosted(1, &["t1"], "r2")).await;
    assert!(
        matches!(&outcome, ClaimOutcome::Claimed { task: taken, .. } if taken == &task("t1")),
        "{outcome:?}"
    );
}

#[gpui::test]
async fn two_engines_releasing_one_held_task_at_once_write_it_once(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    held_halted(&remote, "t1", Some("fixes#1"));
    let other = Arc::new(Mutex::new(None));
    let other_answer = other.clone();
    // The other engine's release lands between this one's read and its swap.
    *remote.before_swap.lock() = Some(Box::new(move |remote: &FakeRemote| {
        let answer = futures::executor::block_on(release_held_on(remote, "t1", "fixes#1"));
        *other_answer.lock() = Some(answer);
    }));

    let this = release_held_on(&remote, "t1", "fixes#1").await;

    assert_eq!(*other.lock(), Some(Ok(true)));
    assert_eq!(
        this,
        Ok(false),
        "the loser reads again and finds it released"
    );
    let swaps = remote.swaps.lock().clone();
    assert_eq!(
        swaps.len(),
        2,
        "the other's one swap and this one's lost swap"
    );
    let note = task_claim(&remote, "t1").unwrap().note.unwrap();
    assert_eq!((note.held_by, note.attempts), (None, 0));
}

#[gpui::test]
async fn a_lost_release_swap_is_retried_at_the_version_read_again(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    held_halted(&remote, "t1", Some("fixes#1"));
    let read = remote.snapshot(&[tkey("t1")]);
    *remote.contend.lock() = 1;

    assert_eq!(release_held_on(&remote, "t1", "fixes#1").await, Ok(true));

    let swaps = remote.swaps.lock().clone();
    assert_eq!(swaps.len(), 2, "one lost swap, then one that landed");
    for swap in &swaps {
        assert_eq!(swap.len(), 1, "only the task's ref is written");
        assert_eq!(swap[0].key, tkey("t1"));
        assert_eq!(swap[0].expected, read.version(&tkey("t1")));
    }
    assert_eq!(task_claim(&remote, "t1").unwrap().state, None);
}

#[gpui::test]
async fn a_record_held_by_another_fix_or_no_longer_halted_is_left_alone(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    // Held by another item.
    let other = held_halted(&remote, "t1", Some("fixes#2"));
    // Halted but held by nobody.
    let unheld = held_halted(&remote, "t2", None);
    // Held, but no longer halted: a person took it over.
    held_halted(&remote, "t3", Some("fixes#1"));
    let owned = TaskClaim {
        note: task_claim(&remote, "t3").unwrap().note,
        ..TaskClaim::owned(&engine(), &build(1))
    };
    remote.put(tkey("t3"), toml::to_string(&owned).unwrap());
    // Held, but released stopped rather than halted.
    let mut stopped = held_halted(&remote, "t4", Some("fixes#1"));
    stopped.state = Some(OwnerState::Stopped);
    remote.put(tkey("t4"), toml::to_string(&stopped).unwrap());
    let swaps = remote.swap_count();

    for id in ["t1", "t2", "t3", "t4", "t5"] {
        assert_eq!(
            release_held_on(&remote, id, "fixes#1").await,
            Ok(false),
            "{id}"
        );
    }

    assert_eq!(remote.swap_count(), swaps, "nothing is written");
    assert_eq!(task_claim(&remote, "t1"), Some(other));
    assert_eq!(task_claim(&remote, "t2"), Some(unheld));
    assert_eq!(task_claim(&remote, "t3"), Some(owned));
    assert_eq!(task_claim(&remote, "t4"), Some(stopped));
    assert_eq!(
        task_claim(&remote, "t5"),
        None,
        "an absent record stays absent"
    );
}

#[gpui::test]
async fn two_free_lanes_never_both_take_a_released_task(_cx: &mut TestAppContext) {
    let _notes = ClaimNotes::scoped();
    let remote = Arc::new(FakeRemote::default());
    held_halted(&remote, "t1", Some("fixes#1"));
    assert_eq!(release_held_on(&remote, "t1", "fixes#1").await, Ok(true));
    // Lane 1's take lands between lane 2's read and lane 2's swap.
    let first = hosted(1, &["t1"], "r1");
    let keys = [tkey("t1"), lane_key(&runner_engine(), &build(1))];
    *remote.before_swap.lock() = Some(Box::new(move |remote: &FakeRemote| {
        let names = keys.iter().map(RecordKey::ref_name).collect();
        let (decision, decided) = decide(&first, &names, &remote.snapshot(&keys));
        assert_eq!(decided, Decided::Take(task("t1")));
        let bongos_project_repo::Decision::Writes(writes) = decision else {
            panic!("lane 1 writes");
        };
        remote.apply(&writes).unwrap();
    }));

    let second = claim_on(&remote, &hosted(2, &["t1"], "r2")).await;

    assert!(
        !matches!(&second, ClaimOutcome::Claimed { .. }),
        "lane 2 takes nothing: {second:?}"
    );
    let claim = task_claim(&remote, "t1").unwrap();
    assert!(claim.owned_by(&runner_engine(), &build(1)));
    assert_eq!(lane_claim(&remote, &runner_engine(), &build(2)), None);
}

mod person_releases {
    use super::*;
    use crate::remote_claims::{HaltedRelease, release_halted};
    use bongos_hosted_model::acted::{ActedBy, Actor};

    /// The injected time of every release.
    const AT: u64 = 1_800_000_000;

    fn acted(run: &str, reason: &str) -> ActedBy {
        ActedBy {
            actor: Actor::Job {
                run: run.to_string(),
            },
            at: AT,
            reason: reason.to_string(),
        }
    }

    async fn release_on(remote: &FakeRemote, id: &str) -> Result<HaltedRelease, StateError> {
        release_halted(remote, &task(id), acted("run-9", "the fix landed")).await
    }

    #[gpui::test]
    async fn a_halted_task_no_item_holds_is_released_with_its_note_cleared(
        _cx: &mut TestAppContext,
    ) {
        let remote = Arc::new(FakeRemote::default());
        let before = held_halted(&remote, "t1", None);
        let read = remote.snapshot(&[tkey("t1")]);

        assert_eq!(release_on(&remote, "t1").await, Ok(HaltedRelease::Released));

        let swaps = remote.swaps.lock().clone();
        assert_eq!(swaps.len(), 1, "exactly one write");
        assert_eq!(swaps[0].len(), 1, "only the task's ref is written");
        assert_eq!(swaps[0][0].key, tkey("t1"));
        assert_eq!(swaps[0][0].expected, read.version(&tkey("t1")));
        let released = task_claim(&remote, "t1").unwrap();
        assert_eq!(released.state, None, "no kept state");
        assert_eq!(released.lane, None);
        assert_eq!(released.note, None, "the note is cleared");
        assert_eq!(released.result, before.result, "the result is kept");
        assert_eq!(
            released.released,
            Some(acted("run-9", "the fix landed")),
            "who released it, when and why"
        );
        assert_eq!(*remote.reads.lock(), 1);
    }

    #[gpui::test]
    async fn a_release_replaces_an_earlier_release_record(_cx: &mut TestAppContext) {
        let remote = Arc::new(FakeRemote::default());
        let mut before = held_halted(&remote, "t1", None);
        before.released = Some(acted("run-1", "an earlier release"));
        remote.put(tkey("t1"), toml::to_string(&before).unwrap());

        assert_eq!(release_on(&remote, "t1").await, Ok(HaltedRelease::Released));

        let released = task_claim(&remote, "t1").unwrap();
        assert_eq!(released.released, Some(acted("run-9", "the fix landed")));
        assert_eq!(released.result, before.result);
    }

    #[gpui::test]
    async fn a_take_over_keeps_the_release_record(_cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let remote = Arc::new(FakeRemote::default());
        held_halted(&remote, "t1", None);
        assert_eq!(release_on(&remote, "t1").await, Ok(HaltedRelease::Released));

        let outcome = claim_on(&remote, &request(1, &["t1"])).await;

        assert!(
            matches!(outcome, ClaimOutcome::Claimed { .. }),
            "{outcome:?}"
        );
        let record = task_claim(&remote, "t1").unwrap();
        assert!(record.owned_by(&engine(), &build(1)));
        assert_eq!(record.released, Some(acted("run-9", "the fix landed")));
    }

    #[gpui::test]
    async fn two_releases_never_both_write(_cx: &mut TestAppContext) {
        let remote = Arc::new(FakeRemote::default());
        held_halted(&remote, "t1", None);
        // Another release lands between this read and this swap.
        *remote.before_swap.lock() = Some(Box::new(|remote: &FakeRemote| {
            let current = task_claim(remote, "t1").unwrap();
            let other = TaskClaim {
                state: None,
                note: None,
                run: None,
                released: Some(acted("run-1", "released first")),
                ..current
            };
            remote.put(tkey("t1"), toml::to_string(&other).unwrap());
        }));

        assert_eq!(
            release_on(&remote, "t1").await,
            Ok(HaltedRelease::Refused(
                "task t1 changed on the remote before the release was written, so nothing was \
                 written: task t1 is not halted"
                    .to_string()
            ))
        );
        assert_eq!(remote.swap_count(), 1, "the lost swap is never tried again");
        assert_eq!(
            task_claim(&remote, "t1").unwrap().released,
            Some(acted("run-1", "released first")),
            "only the first release is written"
        );
    }

    #[gpui::test]
    async fn a_halted_task_an_item_holds_is_refused_naming_the_item_and_its_command(
        _cx: &mut TestAppContext,
    ) {
        let remote = Arc::new(FakeRemote::default());
        let before = held_halted(&remote, "t1", Some("fixes#3"));

        assert_eq!(
            release_on(&remote, "t1").await,
            Ok(HaltedRelease::Refused(
                "task t1 is held by fixes#3; close it with bongos queue close fixes#3 --reason <reason>"
                    .to_string()
            ))
        );
        assert_eq!(remote.swap_count(), 0, "nothing is written");
        assert_eq!(task_claim(&remote, "t1"), Some(before));
    }

    #[gpui::test]
    async fn a_task_not_halted_or_with_no_record_is_refused_as_not_halted(
        _cx: &mut TestAppContext,
    ) {
        let remote = Arc::new(FakeRemote::default());
        let mut stopped = held_halted(&remote, "t1", None);
        stopped.state = Some(OwnerState::Stopped);
        remote.put(tkey("t1"), toml::to_string(&stopped).unwrap());

        for id in ["t1", "absent"] {
            assert_eq!(
                release_on(&remote, id).await,
                Ok(HaltedRelease::Refused(format!("task {id} is not halted"))),
                "{id}"
            );
        }
        assert_eq!(remote.swap_count(), 0, "nothing is written");
        assert_eq!(task_claim(&remote, "t1"), Some(stopped));
        assert_eq!(task_claim(&remote, "absent"), None);
    }

    #[gpui::test]
    async fn a_task_a_lane_holds_is_refused(_cx: &mut TestAppContext) {
        let remote = Arc::new(FakeRemote::default());
        let owned = TaskClaim {
            state: Some(OwnerState::Halted),
            ..TaskClaim::owned(&engine(), &build(1))
        };
        remote.put(tkey("t1"), toml::to_string(&owned).unwrap());

        let HaltedRelease::Refused(why) = release_on(&remote, "t1").await.unwrap() else {
            panic!("released a claimed task");
        };
        assert_eq!(
            why,
            format!(
                "task t1 is claimed by lane {} of engine {}",
                build(1),
                engine()
            )
        );
        assert_eq!(remote.swap_count(), 0, "nothing is written");
        assert_eq!(task_claim(&remote, "t1"), Some(owned));
    }

    #[gpui::test]
    async fn a_swap_lost_to_a_take_reads_again_once_and_refuses_with_what_it_found(
        _cx: &mut TestAppContext,
    ) {
        let remote = Arc::new(FakeRemote::default());
        held_halted(&remote, "t1", None);
        let taken = TaskClaim::owned(&engine(), &build(1));
        let body = toml::to_string(&taken).unwrap();
        // A person's take on another PC lands between this read and this swap.
        *remote.before_swap.lock() = Some(Box::new(move |remote: &FakeRemote| {
            remote.put(tkey("t1"), body);
        }));

        let HaltedRelease::Refused(why) = release_on(&remote, "t1").await.unwrap() else {
            panic!("the lost swap released it");
        };
        assert!(why.contains("nothing was written"), "{why}");
        assert!(why.contains("task t1 is claimed by lane"), "{why}");
        assert_eq!(remote.swap_count(), 1, "the lost swap is never tried again");
        assert_eq!(*remote.reads.lock(), 2, "one read, then one read again");
        assert_eq!(task_claim(&remote, "t1"), Some(taken));
    }

    #[gpui::test]
    async fn a_swap_lost_to_a_hold_refuses_naming_the_item(_cx: &mut TestAppContext) {
        let remote = Arc::new(FakeRemote::default());
        held_halted(&remote, "t1", None);
        *remote.before_swap.lock() = Some(Box::new(|remote: &FakeRemote| {
            held_halted(remote, "t1", Some("fixes#4"));
        }));

        let HaltedRelease::Refused(why) = release_on(&remote, "t1").await.unwrap() else {
            panic!("the lost swap released it");
        };
        assert!(why.contains("task t1 is held by fixes#4"), "{why}");
        assert_eq!(remote.swap_count(), 1);
        assert_eq!(*remote.reads.lock(), 2);
    }

    #[gpui::test]
    async fn a_release_the_remote_does_not_answer_writes_nothing(_cx: &mut TestAppContext) {
        let remote = Arc::new(FakeRemote::default());
        let before = held_halted(&remote, "t1", None);
        *remote.unreachable.lock() = true;

        assert!(matches!(
            release_on(&remote, "t1").await,
            Err(StateError::RemoteUnreachable(_))
        ));
        assert_eq!(task_claim(&remote, "t1"), Some(before));
    }
}

mod heal_owner {
    use super::*;
    use crate::remote_claims::{
        HaltedRelease, HandBack, HealEnd, Healer, end_heal, release_halted, take_for_heal,
    };
    use bongos_hosted_model::acted::{ActedBy, Actor};

    /// The injected time of every take.
    const AT: UnixSeconds = 1_800_000_000;

    async fn take_on(
        remote: &FakeRemote,
        id: &str,
        item: &str,
        run: &str,
    ) -> Result<bool, StateError> {
        let waiter = InstantWaiter::default();
        take_for_heal(remote, &task(id), item, run, "tip-1", AT, policy(), &waiter).await
    }

    async fn end_on(
        remote: &FakeRemote,
        id: &str,
        item: &str,
        run: &str,
        outcome: HealEnd,
    ) -> Result<bool, StateError> {
        let waiter = InstantWaiter::default();
        end_heal(remote, &task(id), item, run, outcome, policy(), &waiter).await
    }

    fn healer(item: &str, run: &str) -> Option<Healer> {
        Some(Healer {
            item: item.to_string(),
            run: run.to_string(),
            tip: "tip-1".to_string(),
            at: AT,
        })
    }

    #[gpui::test]
    async fn heal_take_needs_halted_held_record(_cx: &mut TestAppContext) {
        let remote = Arc::new(FakeRemote::default());
        let held = held_halted(&remote, "t1", Some("fixes#1"));
        let unheld = held_halted(&remote, "t2", None);
        let other = held_halted(&remote, "t3", Some("fixes#2"));
        let mut stopped = held_halted(&remote, "t4", Some("fixes#1"));
        stopped.state = Some(OwnerState::Stopped);
        remote.put(tkey("t4"), toml::to_string(&stopped).unwrap());
        let owned = TaskClaim {
            state: Some(OwnerState::Halted),
            note: held.note.clone(),
            ..TaskClaim::owned(&engine(), &build(1))
        };
        remote.put(tkey("t5"), toml::to_string(&owned).unwrap());
        let swaps = remote.swap_count();

        for id in ["t2", "t3", "t4", "t5", "absent"] {
            assert_eq!(
                take_on(&remote, id, "fixes#1", "r1").await,
                Ok(false),
                "{id}"
            );
        }
        assert_eq!(remote.swap_count(), swaps, "a refused take writes nothing");
        assert_eq!(task_claim(&remote, "t2"), Some(unheld));
        assert_eq!(task_claim(&remote, "t3"), Some(other));
        assert_eq!(task_claim(&remote, "t4"), Some(stopped));
        assert_eq!(task_claim(&remote, "t5"), Some(owned));
        assert_eq!(task_claim(&remote, "absent"), None);

        let read = remote.snapshot(&[tkey("t1")]);
        assert_eq!(take_on(&remote, "t1", "fixes#1", "r1").await, Ok(true));
        let swapped = remote.swaps.lock().last().cloned().unwrap();
        assert_eq!(swapped.len(), 1, "only the task's ref is written");
        assert_eq!(swapped[0].expected, read.version(&tkey("t1")));
        let taken = task_claim(&remote, "t1").unwrap();
        assert_eq!(
            taken,
            TaskClaim {
                healer: healer("fixes#1", "r1"),
                ..held
            },
            "only the healer is added"
        );
    }

    #[gpui::test]
    async fn second_heal_take_is_refused(_cx: &mut TestAppContext) {
        let remote = Arc::new(FakeRemote::default());
        held_halted(&remote, "t1", Some("fixes#1"));
        assert_eq!(take_on(&remote, "t1", "fixes#1", "r1").await, Ok(true));
        let first = task_claim(&remote, "t1").unwrap();

        // Another item's take is refused, even once the hold names it, while fixes#1 heals.
        assert_eq!(take_on(&remote, "t1", "fixes#2", "r9").await, Ok(false));
        let moved = TaskClaim {
            note: first.note.clone().map(|note| HostedNote {
                held_by: Some("fixes#2".to_string()),
                ..note
            }),
            ..first.clone()
        };
        remote.put(tkey("t1"), toml::to_string(&moved).unwrap());
        assert_eq!(take_on(&remote, "t1", "fixes#2", "r9").await, Ok(false));
        assert_eq!(
            task_claim(&remote, "t1").unwrap().healer,
            healer("fixes#1", "r1")
        );
        remote.put(tkey("t1"), toml::to_string(&first).unwrap());

        // The same item's retake (its first run was lost) names the new run.
        assert_eq!(take_on(&remote, "t1", "fixes#1", "r2").await, Ok(true));
        assert_eq!(
            task_claim(&remote, "t1").unwrap().healer,
            healer("fixes#1", "r2")
        );
        assert_eq!(
            end_on(&remote, "t1", "fixes#1", "r1", HealEnd::Keep).await,
            Ok(false),
            "the lost run's end no longer applies"
        );
    }

    #[gpui::test]
    async fn own_claim_skips_a_healed_task(_cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let remote = Arc::new(FakeRemote::default());
        held_halted(&remote, "t1", Some("fixes#1"));
        // With no healer, a halted task is skipped by a hosted lane only, as before.
        let halted = held_halted(&remote, "t2", None);
        assert_eq!(halted.healer, None);
        assert_eq!(take_on(&remote, "t1", "fixes#1", "r1").await, Ok(true));
        let before = task_claim(&remote, "t1");
        let swaps = remote.swap_count();

        for request in [request(1, &["t1"]), hosted(1, &["t1"], "r1")] {
            let outcome = claim_on(&remote, &request).await;
            let ClaimOutcome::Idle { skipped, reason } = &outcome else {
                panic!("a healed task was claimed: {outcome:?}");
            };
            assert_eq!(
                skipped[0].skip,
                Skip::Healing {
                    item: "fixes#1".to_string()
                }
            );
            assert_eq!(skipped[0].holder(), None);
            assert!(reason.to_string().contains("fixes#1"), "{reason}");
        }
        assert_eq!(remote.swap_count(), swaps, "nothing is written");
        assert_eq!(task_claim(&remote, "t1"), before);

        let outcome = claim_on(&remote, &request(2, &["t2"])).await;
        assert!(
            matches!(&outcome, ClaimOutcome::Claimed { task: taken, .. } if taken == &task("t2")),
            "a record with no healer claims as today: {outcome:?}"
        );
    }

    #[gpui::test]
    async fn hand_back_keeps_attempts(_cx: &mut TestAppContext) {
        let remote = Arc::new(FakeRemote::default());
        for id in ["t1", "t2", "t3"] {
            held_halted(&remote, id, Some("fixes#1"));
            assert_eq!(take_on(&remote, id, "fixes#1", "r1").await, Ok(true));
        }
        let before = task_claim(&remote, "t1").unwrap();
        let hand_back = HealEnd::HandBack {
            node: Some("review".to_string()),
            base_spent: false,
        };

        assert_eq!(
            end_on(&remote, "t1", "fixes#1", "r2", hand_back.clone()).await,
            Ok(false),
            "another run's end is refused"
        );
        assert_eq!(
            end_on(&remote, "t1", "fixes#1", "r1", hand_back.clone()).await,
            Ok(true)
        );
        let handed = task_claim(&remote, "t1").unwrap();
        assert_eq!(
            (handed.state, handed.lane.clone()),
            (None, None),
            "released"
        );
        assert_eq!(handed.healer, None);
        let note = handed.note.clone().unwrap();
        assert_eq!((note.held_by, note.attempts), (None, 2), "tries kept");
        assert_eq!(
            handed.hand_back,
            Some(HandBack {
                item: "fixes#1".to_string(),
                node: Some("review".to_string()),
                base_spent: false,
            })
        );
        assert_eq!(handed.result, before.result, "the result is kept");
        assert_eq!(
            end_on(&remote, "t1", "fixes#1", "r1", hand_back).await,
            Ok(false),
            "a second end finds the healer gone"
        );

        assert_eq!(
            end_on(&remote, "t2", "fixes#1", "r1", HealEnd::Release).await,
            Ok(true)
        );
        let released = task_claim(&remote, "t2").unwrap();
        assert_eq!(
            (released.state, released.healer, released.hand_back),
            (None, None, None)
        );
        let note = released.note.unwrap();
        assert_eq!((note.held_by, note.attempts), (None, 2), "tries kept");

        assert_eq!(
            end_on(&remote, "t3", "fixes#1", "r1", HealEnd::Keep).await,
            Ok(true)
        );
        let kept_record = task_claim(&remote, "t3").unwrap();
        assert_eq!(
            kept_record,
            TaskClaim {
                healer: None,
                ..before
            },
            "kept halted and held for the item's next attempt"
        );
        assert_eq!(take_on(&remote, "t3", "fixes#1", "r2").await, Ok(true));
    }

    #[gpui::test]
    async fn person_release_clears_healer(_cx: &mut TestAppContext) {
        let remote = Arc::new(FakeRemote::default());
        // Closing the item releases the held task (the settled path) and clears the healer.
        held_halted(&remote, "t1", Some("fixes#1"));
        assert_eq!(take_on(&remote, "t1", "fixes#1", "r1").await, Ok(true));
        assert_eq!(release_held_on(&remote, "t1", "fixes#1").await, Ok(true));
        assert_eq!(task_claim(&remote, "t1").unwrap().healer, None);
        assert_eq!(
            end_on(&remote, "t1", "fixes#1", "r1", HealEnd::Release).await,
            Ok(false),
            "the fix's end finds the healer gone"
        );

        // A person's release of a halted task with a healer left behind clears it.
        let left = TaskClaim {
            healer: healer("fixes#1", "r1"),
            ..held_halted(&remote, "t2", None)
        };
        remote.put(tkey("t2"), toml::to_string(&left).unwrap());
        let acted = ActedBy {
            actor: Actor::Job {
                run: "run-9".to_string(),
            },
            at: AT,
            reason: "done by hand".to_string(),
        };
        assert_eq!(
            release_halted(&*remote, &task("t2"), acted).await,
            Ok(HaltedRelease::Released)
        );
        let released = task_claim(&remote, "t2").unwrap();
        assert_eq!((released.state, released.healer), (None, None));
        assert_eq!(
            end_on(&remote, "t2", "fixes#1", "r1", HealEnd::Keep).await,
            Ok(false)
        );
    }

    #[gpui::test]
    async fn lost_swap_takes_once(_cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let remote = Arc::new(FakeRemote::default());
        let before = held_halted(&remote, "t1", Some("fixes#1"));

        // A swap the remote does not answer takes nothing.
        *remote.unreachable.lock() = true;
        assert!(matches!(
            take_on(&remote, "t1", "fixes#1", "r1").await,
            Err(StateError::RemoteUnreachable(_))
        ));
        assert_eq!(task_claim(&remote, "t1"), Some(before.clone()));
        *remote.unreachable.lock() = false;

        // A swap lost to contention reads again and writes the healer once.
        let read = remote.snapshot(&[tkey("t1")]);
        let swaps = remote.swap_count();
        *remote.contend.lock() = 1;
        assert_eq!(take_on(&remote, "t1", "fixes#1", "r1").await, Ok(true));
        let tries = remote.swaps.lock()[swaps..].to_vec();
        assert_eq!(tries.len(), 2, "one lost swap, then one that landed");
        for swap in &tries {
            assert_eq!(swap.len(), 1);
            assert_eq!(swap[0].expected, read.version(&tkey("t1")));
        }
        assert_eq!(
            task_claim(&remote, "t1").unwrap().healer,
            healer("fixes#1", "r1")
        );

        // The fix's take lands between a lane's read and its swap: the lane reads again and
        // skips the task, so only the fix holds it.
        let released = TaskClaim {
            healer: None,
            ..before
        };
        remote.put(tkey("t1"), toml::to_string(&released).unwrap());
        *remote.before_swap.lock() = Some(Box::new(|remote: &FakeRemote| {
            let taken = futures::executor::block_on(take_on(remote, "t1", "fixes#1", "r2"));
            assert_eq!(taken, Ok(true));
        }));
        let outcome = claim_on(&remote, &request(1, &["t1"])).await;
        let ClaimOutcome::Idle { skipped, .. } = &outcome else {
            panic!("the lane took a task the fix holds: {outcome:?}");
        };
        assert!(matches!(skipped[0].skip, Skip::Healing { .. }));
        let record = task_claim(&remote, "t1").unwrap();
        assert_eq!(record.lane, None);
        assert_eq!(record.healer, healer("fixes#1", "r2"));
        assert_eq!(lane_claim(&remote, &engine(), &build(1)), None);
    }
}

// Work-ahead records: a leaf worked ahead of its parent is claimed by its own record, with the
// lane's ref, and never by a task ref.

fn ahead_request(engine: EngineId, lane: u32, child: &str) -> WorkAheadRequest {
    WorkAheadRequest {
        runs_on: Some(engine.to_string()),
        engine,
        lane: build(lane),
        child: task(child),
        parent: task("t1"),
        edge: "after".to_string(),
        runner: None,
        run: None,
    }
}

fn wkey(child: &str) -> RecordKey {
    work_ahead_key(&task(child)).unwrap()
}

fn ahead_record(remote: &FakeRemote, child: &str) -> Option<WorkAheadClaim> {
    remote
        .body(&wkey(child))
        .map(|body| toml::from_str(&body).unwrap())
}

async fn claim_ahead_on(remote: &FakeRemote, request: &WorkAheadRequest) -> ClaimOutcome {
    let waiter = InstantWaiter::default();
    claim_work_ahead(remote, request, policy(), &waiter, Some(0)).await
}

fn no_task_ref_written(remote: &FakeRemote) {
    let swaps = remote.swaps.lock().clone();
    assert!(
        swaps
            .iter()
            .flatten()
            .all(|write| !matches!(write.key, RecordKey::Task(_))),
        "a work-ahead claim takes no task ref: {swaps:?}"
    );
}

#[gpui::test]
async fn of_two_engines_racing_for_one_work_ahead_record_exactly_one_wins(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    // The first engine's swap lands between the second engine's read and its swap.
    let first = ahead_request(engine(), 1, "c1");
    let keys = [wkey("c1"), first.lane_key()];
    *remote.before_swap.lock() = Some(Box::new(move |remote: &FakeRemote| {
        let (decision, decided) = decide_work_ahead(&first, &remote.snapshot(&keys));
        assert_eq!(decided, Decided::Take(task("c1")));
        let bongos_project_repo::Decision::Writes(writes) = decision else {
            panic!("the first engine writes");
        };
        assert!(writes.iter().all(|write| write.expected.is_none()));
        remote.apply(&writes).unwrap();
    }));

    let second = claim_ahead_on(&remote, &ahead_request(other_engine(), 1, "c1")).await;

    let ClaimOutcome::Idle { reason, skipped } = &second else {
        panic!("the second engine loses: {second:?}");
    };
    assert_eq!(
        skipped[0].skip,
        Skip::Owned {
            engine: Some(engine()),
            lane: build(1)
        }
    );
    assert!(
        reason.to_string().contains("claimed by build-1"),
        "{reason}"
    );
    assert_eq!(
        remote.swaps.lock().len(),
        1,
        "the lost swap is not tried again"
    );
    let record = ahead_record(&remote, "c1").unwrap();
    assert!(record.owned_by(&engine(), &build(1)));
    assert_eq!(record.parent, task("t1"));
    let held = lane_claim(&remote, &engine(), &build(1)).unwrap();
    assert!(held.holds_work_ahead(&task("c1")));
    assert_eq!(lane_claim(&remote, &other_engine(), &build(1)), None);
    assert_eq!(remote.body(&tkey("c1")), None);
    assert_eq!(remote.body(&tkey("t1")), None);
    no_task_ref_written(&remote);

    // The winner asking again adopts its record without another swap.
    let swaps = remote.swap_count();
    let again = claim_ahead_on(&remote, &ahead_request(engine(), 1, "c1")).await;
    assert!(
        matches!(again, ClaimOutcome::Claimed { adopted: true, .. }),
        "{again:?}"
    );
    assert_eq!(remote.swap_count(), swaps);
}

#[gpui::test]
async fn a_released_work_ahead_record_leaves_the_leaf_free(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let won = claim_ahead_on(&remote, &ahead_request(engine(), 1, "c1")).await;
    assert!(
        matches!(won, ClaimOutcome::Claimed { adopted: false, .. }),
        "{won:?}"
    );
    let waiter = InstantWaiter::default();
    let swaps = remote.swap_count();

    let released = release_work_ahead(
        remote.as_ref(),
        &engine(),
        &build(1),
        &task("c1"),
        policy(),
        &waiter,
    )
    .await;

    assert_eq!(released, Ok(true));
    let release = remote.swaps.lock()[swaps].clone();
    let keys: Vec<RecordKey> = release.iter().map(|write| write.key.clone()).collect();
    assert_eq!(
        keys,
        [wkey("c1"), lane_key(&engine(), &build(1))],
        "one swap"
    );
    assert!(release.iter().all(|write| write.expected.is_some()));
    let record = ahead_record(&remote, "c1").unwrap();
    assert_eq!((record.engine.clone(), record.lane.clone()), (None, None));
    assert_eq!((record.run.clone(), record.runs_on.clone()), (None, None));
    assert_eq!(record.parent, task("t1"), "the record stays, free");
    assert_eq!(lane_claim(&remote, &engine(), &build(1)), None);
    // Nothing left to release.
    let again = release_work_ahead(
        remote.as_ref(),
        &engine(),
        &build(1),
        &task("c1"),
        policy(),
        &waiter,
    )
    .await;
    assert_eq!(again, Ok(false));

    // Another engine takes the free leaf, at the version read.
    let taken = claim_ahead_on(&remote, &ahead_request(other_engine(), 2, "c1")).await;
    assert!(
        matches!(taken, ClaimOutcome::Claimed { adopted: false, .. }),
        "{taken:?}"
    );
    let take = remote.swaps.lock().last().unwrap().clone();
    assert!(
        take[0].expected.is_some(),
        "the free record is taken over: {take:?}"
    );
    assert!(
        ahead_record(&remote, "c1")
            .unwrap()
            .owned_by(&other_engine(), &build(2))
    );
    no_task_ref_written(&remote);
}

#[gpui::test]
async fn an_old_engines_work_ahead_record_is_not_taken_without_the_age_rule(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    // Another engine's lane took the leaf long ago; its lane ref is gone and its ledger is old.
    let old = WorkAheadClaim {
        parent: task("t1"),
        edge: "after".to_string(),
        engine: Some(other_engine()),
        lane: Some(build(2)),
        runs_on: None,
        run: None,
    };
    let body = toml::to_string(&old).unwrap();
    remote.put(wkey("c1"), body.clone());
    let at = 30 * 24 * 60 * 60;
    *remote.ledgers.lock() = vec![(other_engine(), Some(0))];
    let waiter = InstantWaiter::default();

    let outcome = claim_work_ahead(
        remote.as_ref(),
        &ahead_request(engine(), 1, "c1"),
        policy(),
        &waiter,
        Some(at),
    )
    .await;

    let ClaimOutcome::Idle { skipped, .. } = &outcome else {
        panic!("an old record is not taken: {outcome:?}");
    };
    assert_eq!(
        skipped[0].skip,
        Skip::Owned {
            engine: Some(other_engine()),
            lane: build(2)
        }
    );
    assert!(
        skipped[0].written.is_some(),
        "its holder's last write is shown"
    );
    assert_eq!(remote.swap_count(), 0, "nothing is written");
    assert_eq!(remote.body(&wkey("c1")), Some(body));
    assert_eq!(lane_claim(&remote, &engine(), &build(1)), None);
}

#[gpui::test]
async fn a_task_claim_passes_over_a_leaf_whose_work_ahead_record_another_lane_holds(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    // Another engine's lane holds the work-ahead record of c1; no listing has shown it here.
    let won = claim_ahead_on(&remote, &ahead_request(other_engine(), 1, "c1")).await;
    assert!(matches!(won, ClaimOutcome::Claimed { .. }), "{won:?}");
    let swaps = remote.swap_count();

    let outcome = claim_on(&remote, &request_of(&engine(), 1, &["c1"])).await;

    let ClaimOutcome::Idle { skipped, .. } = &outcome else {
        panic!("the leaf is worked ahead elsewhere: {outcome:?}");
    };
    assert_eq!(
        skipped[0].skip,
        Skip::Owned {
            engine: Some(other_engine()),
            lane: build(1)
        }
    );
    assert_eq!(remote.swap_count(), swaps, "nothing is written");
    assert_eq!(remote.body(&tkey("c1")), None);
    assert_eq!(lane_claim(&remote, &engine(), &build(1)), None);

    // A free record (released) does not stop the claim.
    release_work_ahead(
        remote.as_ref(),
        &other_engine(),
        &build(1),
        &task("c1"),
        policy(),
        &InstantWaiter::default(),
    )
    .await
    .unwrap();
    let outcome = claim_on(&remote, &request_of(&engine(), 1, &["c1"])).await;
    assert!(
        matches!(outcome, ClaimOutcome::Claimed { .. }),
        "{outcome:?}"
    );
}

#[gpui::test]
async fn a_failed_work_ahead_swap_claims_nothing_and_leaves_the_store(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    // A free record from an earlier job, so the swap would take it over.
    let free = WorkAheadClaim {
        parent: task("t1"),
        edge: "after".to_string(),
        engine: None,
        lane: None,
        runs_on: None,
        run: None,
    };
    let body = toml::to_string(&free).unwrap();
    remote.put(wkey("c1"), body.clone());
    let request = ahead_request(engine(), 1, "c1");
    let keys = [wkey("c1"), request.lane_key()];
    let before = keys.clone().map(|key| remote.body(&key));

    // The remote cannot be reached: the lane waits.
    *remote.unreachable.lock() = true;
    let unreachable = claim_ahead_on(&remote, &request).await;
    assert!(
        matches!(unreachable, ClaimOutcome::Wait { .. }),
        "{unreachable:?}"
    );
    assert_eq!(keys.clone().map(|key| remote.body(&key)), before);
    assert_eq!(remote.body(&wkey("c1")), Some(body.clone()));
    assert_eq!(lane_claim(&remote, &engine(), &build(1)), None);
    *remote.unreachable.lock() = false;

    // Every try lost to contention: the lane stays idle with the error.
    *remote.contend.lock() = u32::MAX;
    let contended = claim_ahead_on(&remote, &request).await;
    assert!(
        matches!(&contended, ClaimOutcome::Idle { reason: WaitReason::Other(text), skipped }
            if text.contains("state contention") && skipped.is_empty()),
        "{contended:?}"
    );
    assert_eq!(keys.map(|key| remote.body(&key)), before);
    assert_eq!(lane_claim(&remote, &engine(), &build(1)), None);
    no_task_ref_written(&remote);
}

#[gpui::test]
async fn a_lane_whose_ref_holds_another_claim_takes_no_work_ahead_record(_cx: &mut TestAppContext) {
    let request = ahead_request(engine(), 1, "c1");
    for (held, work_ahead) in [("t9", false), ("c2", true)] {
        let remote = Arc::new(FakeRemote::default());
        let claim = LaneClaim {
            task: task(held),
            work_ahead,
            runs_on: None,
            progress: None,
        };
        let lane_body = toml::to_string(&claim).unwrap();
        remote.put(request.lane_key(), lane_body.clone());

        let (decision, decided) = decide_work_ahead(
            &request,
            &remote.snapshot(&[wkey("c1"), request.lane_key()]),
        );
        assert!(
            matches!(decision, bongos_project_repo::Decision::GiveUp),
            "{held}: nothing is written"
        );
        let Decided::Nothing(skipped) = decided else {
            panic!("{held}: the lane is refused: {decided:?}");
        };
        assert!(
            matches!(&skipped[0].skip, Skip::Unreadable(why)
                if why.contains(&format!("still holds the claim on {held}"))),
            "{held}: {:?}",
            skipped[0].skip
        );

        let outcome = claim_ahead_on(&remote, &request).await;
        assert!(
            matches!(outcome, ClaimOutcome::Idle { .. }),
            "{held}: {outcome:?}"
        );
        assert_eq!(remote.swap_count(), 0, "{held}: nothing is swapped");
        assert_eq!(remote.body(&wkey("c1")), None);
        assert_eq!(remote.body(&request.lane_key()), Some(lane_body));
    }
}

#[gpui::test]
async fn a_hosted_engine_adopts_its_work_ahead_record_only_for_its_own_run(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let run = |id: &str| HostedRun {
        run_id: id.to_string(),
        attempt: 1,
        url: format!("https://example.invalid/runs/{id}"),
    };
    let hosted = |id: &str| WorkAheadRequest {
        runner: Some("bongos-smoke".to_string()),
        run: Some(run(id)),
        ..ahead_request(engine(), 1, "c1")
    };
    let won = claim_ahead_on(&remote, &hosted("100")).await;
    assert!(
        matches!(won, ClaimOutcome::Claimed { adopted: false, .. }),
        "{won:?}"
    );

    // A later run of the same engine and lane leaves the earlier run's record alone.
    let later = claim_ahead_on(&remote, &hosted("200")).await;
    let ClaimOutcome::Idle { skipped, .. } = &later else {
        panic!("another run's record is that run's: {later:?}");
    };
    assert_eq!(
        skipped[0].skip,
        Skip::Owned {
            engine: Some(engine()),
            lane: build(1)
        }
    );
    assert_eq!(
        recover_work_ahead(
            remote.as_ref(),
            &engine(),
            &build(1),
            Some("bongos-smoke"),
            Some(&run("200"))
        )
        .await,
        Ok(None)
    );
    // The run that took it adopts and recovers it.
    let again = claim_ahead_on(&remote, &hosted("100")).await;
    assert!(
        matches!(again, ClaimOutcome::Claimed { adopted: true, .. }),
        "{again:?}"
    );
    assert_eq!(
        recover_work_ahead(
            remote.as_ref(),
            &engine(),
            &build(1),
            Some("bongos-smoke"),
            Some(&run("100"))
        )
        .await,
        Ok(Some(task("c1")))
    );
    // A task claim's recovery finds no task in a work-ahead lane ref.
    assert_eq!(
        recover(remote.as_ref(), &engine(), &build(1), None, None).await,
        Ok(None)
    );
}

#[test]
fn an_old_task_record_parses_with_no_released() {
    let claim: TaskClaim = toml::from_str("lane = \"build-1\"\nstate = \"halted\"\n").unwrap();
    assert_eq!(claim.released, None);
    assert!(!toml::to_string(&claim).unwrap().contains("released"));
}

#[test]
fn a_record_with_released_round_trips_and_keeps_every_other_field() {
    use bongos_hosted_model::acted::{ActedBy, Actor};
    let plain = TaskClaim {
        run: Some(hosted_run("7")),
        note: Some(hosted_note(2, "tree-a")),
        prepared_commit: Some("abc123".to_string()),
        ..TaskClaim::default()
    };
    let released = TaskClaim {
        released: Some(ActedBy {
            actor: Actor::Job {
                run: "run-7".to_string(),
            },
            at: 1_700_000_000,
            reason: "the runner was lost".to_string(),
        }),
        ..plain.clone()
    };
    let text = toml::to_string(&released).unwrap();
    let back = toml::from_str::<TaskClaim>(&text).unwrap();
    assert_eq!(back, released);
    assert_eq!(
        TaskClaim {
            released: None,
            ..back
        },
        plain
    );
}
