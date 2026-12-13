use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use bongos_checks::{DoneRecord, OwedMarker, put_done, put_marker};
use bongos_lanes_model::{
    LaneId, LaneState, LanesState, OwnerState, PickGraph, TaskId, WaitReason,
};
use bongos_project_repo::{
    AuthoritySystem, EngineEnvironment, Fresh, HandoffBundle, HandoffSide, LandingRoute,
    LedgerAppend, LocalAuthority, Missing, RecordWrite, RefreshReport, RetryWaiter, SharedLocks,
    SharedState, SharedWrites, StateError, Swapped, Versioned,
};
use bongos_project_repo_model::authority::{
    AuthorityRecord, EngineId, Provenance, RecordKey, RetryPolicy,
};
use bongos_workflow::RunStatus;
use futures::channel::oneshot;
use gpui::{BackgroundExecutor, Task, TestAppContext};
use parking_lot::Mutex;

use crate::dispatcher_tests::counts_tests::{profile, set_count};
use crate::dispatcher_tests::{Harness, builds, finish, harness, leaf, start, start_request};
use crate::remote_claims::{
    ClaimOutcome, ClaimRequest, Decided, LaneClaim, LanesAuthority, Skip, TaskClaim, adopted_owner,
    claim, decide, held_claims, lane_key, recover, release, task_ended, task_key,
};
use crate::store::put_owner;
use crate::task_trees_tests::owner;

type Hook = Box<dyn FnOnce(&FakeRemote) + Send>;

/// A remote shared state kept in memory: each record has a version, and a swap applies all of
/// its writes only when every record still has the version the write names.
#[derive(Default)]
pub(crate) struct FakeRemote {
    records: Mutex<HashMap<RecordKey, Versioned>>,
    next_version: Mutex<u64>,
    /// Every swap asked for, in order.
    swaps: Mutex<Vec<Vec<RecordWrite>>>,
    /// Every swap fails as if the remote could not be reached.
    unreachable: Mutex<bool>,
    /// The next swaps are lost to another writer that leaves no trace.
    contend: Mutex<u32>,
    /// Runs once, right before the next swap is checked: another engine's swap landing first.
    before_swap: Mutex<Option<Hook>>,
    /// Every read fails as if the remote could not be reached.
    unreadable: Mutex<bool>,
    /// The next swap lands at once but its answer waits until the gate opens.
    gate: Mutex<Option<(BackgroundExecutor, oneshot::Receiver<()>)>>,
    /// Every swap that only deletes (a release) fails as if the remote could not be reached.
    refuse_releases: Mutex<bool>,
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

    fn put(&self, key: RecordKey, body: String) {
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

    fn body(&self, key: &RecordKey) -> Option<String> {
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
            || (*self.refuse_releases.lock() && writes.iter().all(|write| write.body.is_none()))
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

    fn append(&self, _append: LedgerAppend) -> Task<Result<(), StateError>> {
        Task::ready(Ok(()))
    }
}

/// Never sleeps; records each delay.
#[derive(Default)]
pub(crate) struct InstantWaiter {
    delays: Mutex<Vec<Duration>>,
}

impl RetryWaiter for InstantWaiter {
    fn jitter(&self) -> f64 {
        1.0
    }

    fn wait(&self, delay: Duration) -> Task<()> {
        self.delays.lock().push(delay);
        Task::ready(())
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

fn policy() -> RetryPolicy {
    RetryPolicy {
        max: 3,
        base_delay: Duration::from_millis(10),
        max_delay: Duration::from_millis(40),
    }
}

fn request(lane: u32, candidates: &[&str]) -> ClaimRequest {
    ClaimRequest {
        engine: engine(),
        lane: build(lane),
        candidates: candidates.iter().map(|id| task(id)).collect(),
        runs_on: Some("laptop".to_string()),
        replaces_previous: false,
    }
}

fn tkey(id: &str) -> RecordKey {
    task_key(&task(id)).unwrap()
}

fn task_claim(remote: &FakeRemote, id: &str) -> Option<TaskClaim> {
    remote
        .body(&tkey(id))
        .map(|body| toml::from_str(&body).unwrap())
}

fn lane_claim(remote: &FakeRemote, engine: &EngineId, lane: &LaneId) -> Option<LaneClaim> {
    remote
        .body(&lane_key(engine, lane))
        .map(|body| toml::from_str(&body).unwrap())
}

async fn claim_on(remote: &Arc<FakeRemote>, request: &ClaimRequest) -> ClaimOutcome {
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
            adopted: false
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
    assert_eq!(owner.engine, engine());
    assert_eq!(owner.lane, build(1));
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

    let held = recover(remote.as_ref(), &engine(), &build(1))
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
            adopted: true
        }
    );
    assert_eq!(remote.swap_count(), swaps);

    // Another lane recovers nothing, and a cache that knows the task is never overwritten.
    assert_eq!(
        recover(remote.as_ref(), &engine(), &build(2))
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
    let retained = TaskClaim {
        engine: other_engine(),
        lane: build(2),
        runs_on: None,
    };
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
            adopted: false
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
            adopted: false
        }
    );
    let swaps = remote.swaps.lock().clone();
    assert_eq!(swaps.len(), 2, "lane 2 lost once, then re-picked");
    assert_eq!(swaps[0][0].key, tkey("t1"));
    assert_eq!(swaps[0][0].expected, None);
    assert_eq!(swaps[1][0].key, tkey("t2"));
    assert_eq!(waiter.delays.lock().len(), 1);
    assert_eq!(task_claim(&remote, "t1").unwrap().lane, build(1));
    assert_eq!(task_claim(&remote, "t2").unwrap().lane, build(2));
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
            engine: engine(),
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

fn remote_harness(remote: &Arc<FakeRemote>) -> Harness {
    remote_harness_with(remote, one_leaf())
}

fn remote_harness_with(remote: &Arc<FakeRemote>, graph: PickGraph) -> Harness {
    remote_harness_of(remote, graph, 1)
}

fn remote_harness_of(remote: &Arc<FakeRemote>, graph: PickGraph, lanes: u32) -> Harness {
    let harness = harness(&builds(lanes), graph, &[]);
    let system = RemoteSystem {
        engine: engine(),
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
    assert_eq!(task_claim(&remote, "a").unwrap().lane, build(1));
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
    let retained = TaskClaim {
        engine: other_engine(),
        lane: build(4),
        runs_on: None,
    };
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
    harness.set_run("a", RunStatus::Succeeded, cx);

    assert!(remote.records.lock().is_empty(), "both refs are released");
    assert!(!harness.state().owners.contains_key(&task("a")));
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

    // The release is tried again at the next pass.
    *remote.unreachable.lock() = false;
    cx.update(|cx| started.dispatcher.as_ref().unwrap().pick_now(cx));
    cx.run_until_parked();
    assert!(remote.records.lock().is_empty(), "released on the retry");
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
    assert_eq!(task_claim(&remote, "a").unwrap().lane, build(1), "a is won");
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
    assert_eq!(task_claim(&remote, "b").unwrap().lane, build(1));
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
    assert_eq!(task_claim(&remote, "a").unwrap().lane, build(1));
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
    assert_eq!(task_claim(&remote, "a").unwrap().lane, build(1), "a is won");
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
        task_claim(&remote, "a").map(|claim| claim.lane),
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
    assert_eq!(task_claim(&remote, "a").unwrap().lane, build(1));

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
    assert_eq!(task_claim(&remote, "a").unwrap().lane, build(1));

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
    assert_eq!(task_claim(&remote, "a").unwrap().lane, build(1));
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
            adopted: false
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
    assert_eq!(task_claim(&remote, "t2").unwrap().lane, build(1));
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
    let theirs = TaskClaim {
        engine: other_engine(),
        lane: build(1),
        runs_on: None,
    };
    remote.put(tkey("t1"), toml::to_string(&theirs).unwrap());

    let mut next = request(1, &["t2"]);
    next.replaces_previous = true;
    claim_on(&remote, &next).await;
    assert_eq!(task_claim(&remote, "t1").unwrap(), theirs);

    // A lane that still holds a task in the store replaces nothing.
    claim_on(&remote, &request(2, &["t3"])).await;
    claim_on(&remote, &request(2, &["t4"])).await;
    assert_eq!(task_claim(&remote, "t3").unwrap().lane, build(2));
}

#[gpui::test]
async fn a_release_leaves_another_engines_claim_on_the_task(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    claim_on(&remote, &request(1, &["t1"])).await;
    let theirs = TaskClaim {
        engine: other_engine(),
        lane: build(1),
        runs_on: None,
    };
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
    assert_eq!(task_claim(&remote, "a").unwrap().lane, build(1), "a is won");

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
    assert!(remote.records.lock().is_empty(), "released once");

    // `a` reopens: the lane claims it again and the job ends before any other pass.
    harness.update_graph(|tasks| {
        for task in tasks.iter_mut() {
            if task.id.0 == "a" {
                *task = leaf("a");
            }
        }
    });
    cx.update(|cx| started.dispatcher.as_ref().unwrap().pick_now(cx));
    cx.run_until_parked();
    assert_eq!(harness.engine.job_tasks(), ["a", "a"]);
    assert_eq!(task_claim(&remote, "a").unwrap().lane, build(1));

    harness.update_graph(|tasks| finish(tasks, "a"));
    harness.set_run("a", RunStatus::Succeeded, cx);

    assert!(remote.records.lock().is_empty(), "released again");
}

#[gpui::test]
async fn a_lane_that_moves_to_the_next_task_leaves_no_claim_on_the_last(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let graph = PickGraph::new(vec![task("a"), task("b")], vec![leaf("a"), leaf("b")]);
    let harness = remote_harness_with(&remote, graph);
    let _started = start(&harness, start_request(), cx).await;
    assert_eq!(harness.engine.job_tasks(), ["a"]);

    // Every release fails: only the swap that takes `b` can delete `a`'s ref.
    *remote.refuse_releases.lock() = true;
    harness.update_graph(|tasks| finish(tasks, "a"));
    harness.set_run("a", RunStatus::Succeeded, cx);

    assert_eq!(harness.engine.job_tasks(), ["a", "b"]);
    assert!(
        task_claim(&remote, "a").is_none(),
        "deleted by the claim of b"
    );
    assert_eq!(task_claim(&remote, "b").unwrap().lane, build(1));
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
    let taker = task_claim(&remote, "a").unwrap().lane;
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
    assert_eq!(task_claim(&remote, "a").unwrap().lane, build(1));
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
    assert_eq!(task_claim(&remote, "b").unwrap().lane, build(1));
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

    // Reachable again: the next pass releases `a` and the lane claims `b`.
    *remote.unreachable.lock() = false;
    *remote.unreadable.lock() = false;
    cx.update(|cx| dispatcher.pick_now(cx));
    cx.run_until_parked();
    assert_eq!(harness.engine.job_tasks(), ["a", "b"]);
    assert!(task_claim(&remote, "a").is_none());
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
    assert!(task_claim(&remote, "b").is_none(), "released");

    // Raised again, build-2 resumes b: its claim is swapped before the job starts.
    let open = gate_next_swap(&remote, cx);
    set_count(&profile, "build", 2, cx);
    assert_eq!(task_claim(&remote, "b").unwrap().lane, build(2));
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
