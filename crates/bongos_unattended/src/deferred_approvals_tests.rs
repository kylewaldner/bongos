//! Deferred approvals with a fake authority system that answers whether approvals are given here,
//! a fake engine that records halts and resumes, a fake shared state with versioned records, and
//! a fixed clock. Every run directory is its own temporary folder.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use bongos_project_repo::{
    AuthoritySystem, EngineEnvironment, Fresh, HandoffSide, LandingRoute, LedgerAppend,
    LocalAuthority, Missing, RecordWrite, RefreshReport, SharedLocks, SharedState, SharedWrites,
    StateError, Swapped, Versioned,
};
use bongos_project_repo_model::authority::{AuthorityRecord, EngineId, Provenance, RecordKey};
use bongos_unattended_model::decisions::{Decision, DecisionStatus};
use bongos_workflow_model::{Attention, NodeKey, RunState, StopItem};
use chrono::{DateTime, Utc};
use futures::channel::oneshot;
use gpui::{BackgroundExecutor, Task, TestAppContext};
use tempfile::TempDir;

use crate::deferred_approvals::{
    APPROVALS_DEFERRED, DeferredLog, LogEntry, NOT_HALTED, RELEASED_ELSEWHERE, RunHalts, TaskRef,
    attention, defer_run, release, restore,
};

/// The local system, except for whether approvals are given here.
struct FakeSystem {
    local: LocalAuthority,
    approvals_here: bool,
}

impl FakeSystem {
    fn new(approvals_here: bool) -> Self {
        Self {
            local: LocalAuthority::new(
                EngineId::new("laptop").unwrap(),
                AuthorityRecord::default(),
            ),
            approvals_here,
        }
    }

    /// A project switched to github: approvals are given in a verified window elsewhere.
    fn github() -> Self {
        Self::new(false)
    }

    /// A verified window, where approvals are given.
    fn verified_window() -> Self {
        Self::new(true)
    }
}

impl AuthoritySystem for FakeSystem {
    fn engine_id(&self) -> &EngineId {
        self.local.engine_id()
    }

    fn record(&self) -> &AuthorityRecord {
        self.local.record()
    }

    fn sentence(&self) -> String {
        "a system in a test".to_string()
    }

    fn shared(&self) -> SharedWrites {
        self.local.shared()
    }

    fn landing(&self) -> LandingRoute {
        self.local.landing()
    }

    fn locks(&self) -> Option<Arc<dyn SharedLocks>> {
        None
    }

    fn provenance(&self, namespace: &str) -> Provenance {
        self.local.provenance(namespace)
    }

    fn approvals_here(&self) -> bool {
        self.approvals_here
    }

    fn readiness(&self, env: &EngineEnvironment) -> Task<Vec<Missing>> {
        self.local.readiness(env)
    }

    fn refresh(&self) -> Task<Result<RefreshReport>> {
        self.local.refresh()
    }

    fn handoff(&self) -> Arc<dyn HandoffSide> {
        self.local.handoff()
    }
}

/// An engine that records which runs it halted and resumed; with `crash` set, a halt fails as a
/// process dying after the log's write would.
#[derive(Default)]
struct FakeHalts {
    halted: BTreeSet<String>,
    halts: Vec<String>,
    resumes: Vec<String>,
    crash: bool,
}

impl RunHalts for FakeHalts {
    fn is_halted(&self, run: &str) -> bool {
        self.halted.contains(run)
    }

    fn halt(&mut self, run: &str) -> Result<()> {
        if self.crash {
            anyhow::bail!("the process died before the engine halted {run}");
        }
        self.halts.push(run.to_string());
        self.halted.insert(run.to_string());
        Ok(())
    }

    fn resume(&mut self, run: &str) -> Result<()> {
        self.resumes.push(run.to_string());
        self.halted.remove(run);
        Ok(())
    }
}

fn at() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-01T09:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn blocked_state() -> RunState {
    let mut state = RunState::default();
    state.blocked.insert(
        NodeKey::new("work", 1),
        StopItem {
            id: "secret".to_string(),
            text: String::new(),
            detail: "DEPLOY_TOKEN is not set".to_string(),
        },
    );
    state
}

fn pending_decision(run: &str) -> Decision {
    Decision {
        id: "d1".to_string(),
        question: "Which parser?".to_string(),
        options: vec!["nom".to_string(), "pest".to_string()],
        default: "pest".to_string(),
        run: run.to_string(),
        node: "work#1".to_string(),
        task: "t2".to_string(),
        at: "2026-12-01T08:00:00Z".to_string(),
        status: DecisionStatus::Pending,
        ..Decision::default()
    }
}

fn needs_you(attention: Option<Attention>) -> String {
    match attention {
        Some(Attention::WaitingOnYou(text)) => text,
        other => panic!("expected the run to need a person, got {other:?}"),
    }
}

/// A halted run `run` in its own folder, as `defer_run` leaves it under github.
fn halted_run(dir: &TempDir, run: &str, halts: &mut FakeHalts) -> DeferredLog {
    let log = DeferredLog::of_run_dir(dir.path());
    defer_run(
        &FakeSystem::github(),
        run,
        &log,
        &blocked_state(),
        &[],
        halts,
        at(),
    )
    .unwrap();
    assert!(halts.is_halted(run));
    log
}

// First use: a project switched to github with an unattended run blocked on the stop list and
// another whose decision a person has not accepted shows each as "needs you", halted with its
// reason. The same runs where approvals are given here are left as they were.
#[test]
fn a_project_switched_to_github_shows_each_pending_approval_as_needs_you() {
    let (blocked_dir, decided_dir) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let decisions = [pending_decision("r2")];
    let blocked = DeferredLog::of_run_dir(blocked_dir.path());
    let decided = DeferredLog::of_run_dir(decided_dir.path());

    let mut here = FakeHalts::default();
    let local = FakeSystem::verified_window();
    for (run, log, state) in [
        ("r1", &blocked, blocked_state()),
        ("r2", &decided, RunState::default()),
    ] {
        let shown = defer_run(&local, run, log, &state, &decisions, &mut here, at()).unwrap();
        assert_eq!(shown, None);
        assert!(log.entries().unwrap().is_empty());
    }
    assert!(here.halts.is_empty());

    let mut halts = FakeHalts::default();
    let github = FakeSystem::github();
    let first = defer_run(
        &github,
        "r1",
        &blocked,
        &blocked_state(),
        &decisions,
        &mut halts,
        at(),
    )
    .unwrap();
    let first = needs_you(first);
    assert!(
        first.contains("stop list, secret: DEPLOY_TOKEN is not set"),
        "{first}"
    );
    assert!(first.contains(APPROVALS_DEFERRED), "{first}");

    let second = defer_run(
        &github,
        "r2",
        &decided,
        &RunState::default(),
        &decisions,
        &mut halts,
        at(),
    )
    .unwrap();
    let second = needs_you(second);
    assert!(
        second.contains("decision d1: Which parser? (took pest)"),
        "{second}"
    );
    assert_eq!(halts.halts, ["r1", "r2"]);

    // Asked again, each keeps its one halt.
    defer_run(
        &github,
        "r1",
        &blocked,
        &blocked_state(),
        &decisions,
        &mut halts,
        at(),
    )
    .unwrap();
    assert_eq!(blocked.entries().unwrap().len(), 1);
    assert_eq!(halts.halts, ["r1", "r2"]);
}

// Crash between two writes: the halt reaches the run's log, then the process dies before the
// engine halts the run. The log reopened after the restart still shows the run as "needs you",
// and restoring it halts the run in the engine once.
#[test]
fn a_halt_cut_short_by_a_crash_is_shown_and_restored_from_the_runs_log() {
    let dir = TempDir::new().unwrap();
    let mut dying = FakeHalts {
        crash: true,
        ..FakeHalts::default()
    };
    let log = DeferredLog::of_run_dir(dir.path());
    let error = defer_run(
        &FakeSystem::github(),
        "r1",
        &log,
        &blocked_state(),
        &[],
        &mut dying,
        at(),
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("died"), "{error:#}");
    assert!(!dying.is_halted("r1"));

    // The restart: a new process reads the run's folder.
    let reopened = DeferredLog::of_run_dir(dir.path());
    let shown = needs_you(attention(&reopened, &RunState::default()).unwrap());
    assert!(shown.contains("stop list, secret"), "{shown}");
    let mut engine = FakeHalts::default();
    assert!(restore(&reopened, "r1", &mut engine).unwrap());
    assert_eq!(engine.halts, ["r1"]);
    assert!(!restore(&reopened, "r1", &mut engine).unwrap());
    assert_eq!(engine.halts, ["r1"]);
}

// Releasing: this engine, where approvals are deferred, refuses with the deferred message and the
// task stays halted; a verified window releases it, the release is logged, the run resumes and
// no longer needs a person. A second release finds nothing to release.
#[test]
fn a_halted_task_is_released_from_a_verified_window_only() {
    let dir = TempDir::new().unwrap();
    let mut halts = FakeHalts::default();
    let log = halted_run(&dir, "r1", &mut halts);

    let refused = futures::executor::block_on(release(
        &FakeSystem::github(),
        None,
        &log,
        "r1",
        "ana",
        at(),
        |run| halts.resume(run),
    ))
    .unwrap_err();
    assert_eq!(refused.to_string(), APPROVALS_DEFERRED);
    assert!(halts.is_halted("r1"));
    assert!(log.open_halt().unwrap().is_some());

    futures::executor::block_on(release(
        &FakeSystem::verified_window(),
        None,
        &log,
        "r1",
        "ana",
        at(),
        |run| halts.resume(run),
    ))
    .unwrap();
    assert_eq!(halts.resumes, ["r1"]);
    assert!(!halts.is_halted("r1"));
    assert_eq!(log.open_halt().unwrap(), None);
    assert!(matches!(
        log.entries().unwrap().last(),
        Some(LogEntry::Released { by, .. }) if by == "ana"
    ));
    assert_eq!(attention(&log, &RunState::default()).unwrap(), None);

    let again = futures::executor::block_on(release(
        &FakeSystem::verified_window(),
        None,
        &log,
        "r1",
        "ana",
        at(),
        |run| halts.resume(run),
    ))
    .unwrap_err();
    assert_eq!(again.to_string(), NOT_HALTED);
    assert_eq!(halts.resumes, ["r1"]);
}

/// A shared state whose reads all wait until `readers` of them were asked, so concurrent
/// releases read the same version before either swaps.
struct FakeRemote {
    executor: BackgroundExecutor,
    records: Mutex<HashMap<RecordKey, Versioned>>,
    next_version: Mutex<u32>,
    readers: usize,
    waiting: Mutex<Vec<(Fresh, oneshot::Sender<Fresh>)>>,
    swaps: Mutex<u32>,
}

impl FakeRemote {
    fn new(executor: BackgroundExecutor, readers: usize) -> Self {
        Self {
            executor,
            records: Mutex::new(HashMap::new()),
            next_version: Mutex::new(0),
            readers,
            waiting: Mutex::new(Vec::new()),
            swaps: Mutex::new(0),
        }
    }

    fn put(&self, key: RecordKey, body: &str) {
        let mut next = self.next_version.lock().unwrap();
        *next += 1;
        self.records.lock().unwrap().insert(
            key,
            Versioned {
                version: format!("v{next}"),
                body: body.to_string(),
            },
        );
    }

    fn version(&self, key: &RecordKey) -> Option<String> {
        self.records
            .lock()
            .unwrap()
            .get(key)
            .map(|record| record.version.clone())
    }
}

impl SharedState for FakeRemote {
    fn read_fresh(&self, keys: &[RecordKey]) -> Task<Result<Fresh>> {
        let records = self.records.lock().unwrap();
        let fresh = Fresh {
            records: keys
                .iter()
                .filter_map(|key| records.get(key).map(|record| (key.clone(), record.clone())))
                .collect(),
        };
        let (sender, receiver) = oneshot::channel();
        let mut waiting = self.waiting.lock().unwrap();
        waiting.push((fresh, sender));
        if waiting.len() >= self.readers {
            for (fresh, sender) in waiting.drain(..) {
                sender.send(fresh).ok();
            }
        }
        self.executor
            .spawn(async move { receiver.await.map_err(anyhow::Error::from) })
    }

    fn swap(&self, writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>> {
        *self.swaps.lock().unwrap() += 1;
        let matches = writes.iter().all(|write| {
            self.records
                .lock()
                .unwrap()
                .get(&write.key)
                .map(|record| record.version.clone())
                == write.expected
        });
        if !matches {
            return Task::ready(Err(StateError::Contention { attempts: 1 }));
        }
        let mut versions = Vec::new();
        for write in writes {
            if let Some(body) = &write.body {
                self.put(write.key.clone(), body);
            }
            versions.push((write.key.clone(), self.version(&write.key)));
        }
        Task::ready(Ok(Swapped { versions }))
    }

    fn append(&self, _append: LedgerAppend) -> Task<Result<(), StateError>> {
        Task::ready(Ok(()))
    }
}

// Concurrent callers: two verified windows release one halted task at once. Both read the task's
// ref at the same version; the swap lets exactly one through, the other is refused and writes
// nothing, and the run is resumed once.
#[gpui::test]
async fn two_releases_of_one_halted_task_let_exactly_one_through(cx: &mut TestAppContext) {
    let dir = TempDir::new().unwrap();
    let mut halts = FakeHalts::default();
    let log = halted_run(&dir, "r1", &mut halts);
    let remote = FakeRemote::new(cx.executor(), 2);
    let key = RecordKey::Task("t1".to_string());
    remote.put(key.clone(), "engine = \"laptop\"\nlane = \"build-1\"\n");
    let system = FakeSystem::verified_window();
    let resumes = Mutex::new(Vec::new());

    let release_as = |by: &'static str| {
        release(
            &system,
            Some(TaskRef {
                state: &remote,
                task: "t1",
            }),
            &log,
            "r1",
            by,
            at(),
            |run: &str| {
                resumes.lock().unwrap().push(run.to_string());
                Ok(())
            },
        )
    };
    let (first, second) = futures::join!(release_as("ana"), release_as("ben"));

    let outcomes = [&first, &second];
    let through = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
    assert_eq!(through, 1, "{first:?} {second:?}");
    let refused = outcomes
        .iter()
        .find_map(|outcome| outcome.as_ref().err())
        .unwrap();
    assert_eq!(refused.to_string(), RELEASED_ELSEWHERE);
    assert_eq!(*remote.swaps.lock().unwrap(), 2);
    assert_eq!(remote.version(&key).as_deref(), Some("v2"));
    assert_eq!(*resumes.lock().unwrap(), ["r1"]);
    let released = log
        .entries()
        .unwrap()
        .into_iter()
        .filter(|entry| matches!(entry, LogEntry::Released { .. }))
        .count();
    assert_eq!(released, 1);
    assert_eq!(log.open_halt().unwrap(), None);
}
