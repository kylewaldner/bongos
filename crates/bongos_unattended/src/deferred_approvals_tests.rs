//! Deferred approvals with a fake authority system that answers whether approvals are given here,
//! a fake engine that records halts and resumes, a fake shared state with versioned records, and
//! a fixed clock. Every run directory is its own temporary folder.

use std::collections::{BTreeSet, HashMap};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use bongos_project_repo::{
    AuthoritySystem, ClientKind, EngineEnvironment, Fresh, HandoffSide, LandingRoute, LedgerAppend,
    LocalAuthority, Missing, RecordWrite, RefreshReport, SharedLocks, SharedState, SharedWrites,
    StateError, Swapped, Versioned, peer_identity,
};
use bongos_project_repo_model::authority::{AuthorityRecord, EngineId, Provenance, RecordKey};
use bongos_unattended_model::decisions::{Decision, DecisionStatus};
use bongos_work_model::PersonAtKeyboard;
use bongos_workflow::DeferredApprovalHook;
use bongos_workflow_model::{Attention, NodeKey, RunState, StopItem};
use chrono::{DateTime, Utc};
use futures::channel::oneshot;
use gpui::{BackgroundExecutor, Task, TestAppContext};
use tempfile::TempDir;

use crate::deferred_approvals::{
    APPROVALS_DEFERRED, DeferredLog, LogEntry, NOT_HALTED, RELEASE_NEEDS_A_PERSON,
    RELEASE_NOT_IN_ATTACHABLE_APP, RELEASED_ELSEWHERE, RELEASES_KEY, Releaser, Restored, RunHalts,
    TASK_REF_MISSING, TaskRef, attention, defer_run, deferred, halted_for_approval, on_change,
    peer_releaser, refusal, release, restore, window_release_refusal,
};

/// The local system, except for whether approvals are given here.
pub(crate) struct FakeSystem {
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
    pub(crate) fn github() -> Self {
        Self::new(false)
    }

    /// A project whose approvals are given on this engine.
    pub(crate) fn approvals_given_here() -> Self {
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
pub(crate) struct FakeHalts {
    pub(crate) halted: BTreeSet<String>,
    pub(crate) halts: Vec<String>,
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
        if self.crash {
            anyhow::bail!("the process died before the engine resumed {run}");
        }
        self.resumes.push(run.to_string());
        self.halted.remove(run);
        Ok(())
    }
}

/// A person at a window of this process.
fn window(name: &str) -> Releaser {
    Releaser::Window {
        person: PersonAtKeyboard::for_test(),
        name: name.to_string(),
    }
}

/// A peer of a socket that says it is `client`, as the host reads it at accept. Both ends are
/// this test process, so the peer runs this executable.
fn peer(client: ClientKind, name: &str) -> Releaser {
    let (host, _client) = UnixStream::pair().unwrap();
    Releaser::Peer {
        identity: peer_identity(&host, client).unwrap(),
        name: name.to_string(),
    }
}

fn count(log: &DeferredLog, wanted: impl Fn(&LogEntry) -> bool) -> usize {
    log.entries()
        .unwrap()
        .iter()
        .filter(|entry| wanted(entry))
        .count()
}

pub(crate) fn at() -> DateTime<Utc> {
    // An instant counted from the epoch: no calendar date, no wall clock.
    DateTime::<Utc>::UNIX_EPOCH + chrono::Duration::hours(9)
}

pub(crate) fn blocked_state() -> RunState {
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
        at: (at() - chrono::Duration::hours(1)).to_rfc3339(),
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
    let local = FakeSystem::approvals_given_here();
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
    assert_eq!(
        restore(&reopened, "r1", &mut engine, at()).unwrap(),
        Restored::Halted
    );
    assert_eq!(engine.halts, ["r1"]);
    assert_eq!(
        restore(&reopened, "r1", &mut engine, at()).unwrap(),
        Restored::Nothing
    );
    assert_eq!(engine.halts, ["r1"]);
}

// Crash between two writes of a release: the release reaches the run's log, then the process dies
// before the engine resumes the run. After the restart the run no longer needs a person, and
// restoring it resumes it once and logs the resume; a run the engine already runs is not resumed
// again.
#[test]
fn a_release_cut_short_by_a_crash_is_resumed_from_the_runs_log() {
    let dir = TempDir::new().unwrap();
    let mut halts = FakeHalts::default();
    let log = halted_run(&dir, "r1", &mut halts);
    halts.crash = true;
    let error =
        futures::executor::block_on(release(window("ana"), None, &log, "r1", at(), |run| {
            halts.resume(run)
        }))
        .unwrap_err();
    assert!(format!("{error:#}").contains("died"), "{error:#}");
    assert!(halts.is_halted("r1"));
    assert!(matches!(
        log.entries().unwrap().last(),
        Some(LogEntry::Released { .. })
    ));

    // The restart.
    halts.crash = false;
    let reopened = DeferredLog::of_run_dir(dir.path());
    assert_eq!(attention(&reopened, &RunState::default()).unwrap(), None);
    assert_eq!(
        restore(&reopened, "r1", &mut halts, at()).unwrap(),
        Restored::Resumed
    );
    assert_eq!(halts.resumes, ["r1"]);
    assert!(!halts.is_halted("r1"));
    assert!(matches!(
        reopened.entries().unwrap().last(),
        Some(LogEntry::Resumed { .. })
    ));
    assert_eq!(
        restore(&reopened, "r1", &mut halts, at()).unwrap(),
        Restored::Nothing
    );
    assert_eq!(halts.resumes, ["r1"]);
    assert_eq!(halts.halts, ["r1"]);

    // The crash came after the engine resumed but before the resume was logged: restoring only
    // logs it.
    let dir = TempDir::new().unwrap();
    let mut engine = FakeHalts::default();
    let log = halted_run(&dir, "r2", &mut engine);
    futures::executor::block_on(release(window("ana"), None, &log, "r2", at(), |run| {
        engine.resume(run)
    }))
    .unwrap();
    let mut entries = log.entries().unwrap();
    assert!(matches!(entries.pop(), Some(LogEntry::Resumed { .. })));
    let dir = TempDir::new().unwrap();
    let cut = DeferredLog::of_run_dir(dir.path());
    let text: String = entries
        .iter()
        .map(|entry| format!("{}\n", serde_json::to_string(entry).unwrap()))
        .collect();
    std::fs::write(cut.path(), text).unwrap();
    assert_eq!(
        restore(&cut, "r2", &mut engine, at()).unwrap(),
        Restored::Nothing
    );
    assert_eq!(engine.resumes, ["r2"]);
    assert!(matches!(
        cut.entries().unwrap().last(),
        Some(LogEntry::Resumed { .. })
    ));
}

// Releasing under github, where this engine never gives approvals: a caller that is not a
// verified window (the headless host, the command line on the socket, a window with no person's
// name) is refused with the deferred message and the task stays halted; a person at a verified
// window releases it, the release and the resume are logged, the run resumes and no longer needs
// a person. A second release, from a window the host verified on the socket, finds nothing to
// release.
#[test]
fn a_halted_task_is_released_from_a_verified_window_only() {
    let github = FakeSystem::github();
    assert!(deferred(&github));
    let dir = TempDir::new().unwrap();
    let mut halts = FakeHalts::default();
    let log = halted_run(&dir, "r1", &mut halts);

    for releaser in [
        Releaser::Headless,
        peer(ClientKind::Cli, "ana"),
        window(" "),
    ] {
        let refused =
            futures::executor::block_on(release(releaser, None, &log, "r1", at(), |run| {
                halts.resume(run)
            }))
            .unwrap_err();
        assert_eq!(refused.to_string(), APPROVALS_DEFERRED);
        assert!(halts.is_halted("r1"));
        assert!(log.open_halt().unwrap().is_some());
    }
    assert!(halts.resumes.is_empty());

    futures::executor::block_on(release(window("ana"), None, &log, "r1", at(), |run| {
        halts.resume(run)
    }))
    .unwrap();
    assert_eq!(halts.resumes, ["r1"]);
    assert!(!halts.is_halted("r1"));
    assert_eq!(log.open_halt().unwrap(), None);
    let entries = log.entries().unwrap();
    assert!(matches!(
        &entries[entries.len() - 2..],
        [LogEntry::Released { by, .. }, LogEntry::Resumed { .. }] if by == "ana"
    ));
    assert_eq!(attention(&log, &RunState::default()).unwrap(), None);

    let again = futures::executor::block_on(release(
        peer(ClientKind::Window, "ben"),
        None,
        &log,
        "r1",
        at(),
        |run| halts.resume(run),
    ))
    .unwrap_err();
    assert_eq!(again.to_string(), NOT_HALTED);
    assert_eq!(halts.resumes, ["r1"]);
}

// A window the host verified on the project's socket releases a halted task like a window of
// this process.
#[test]
fn a_verified_peer_window_releases_a_halted_task() {
    let dir = TempDir::new().unwrap();
    let mut halts = FakeHalts::default();
    let log = halted_run(&dir, "r1", &mut halts);
    futures::executor::block_on(release(
        peer(ClientKind::Window, "ben"),
        None,
        &log,
        "r1",
        at(),
        |run| halts.resume(run),
    ))
    .unwrap();
    assert_eq!(halts.resumes, ["r1"]);
    assert_eq!(
        count(
            &log,
            |entry| matches!(entry, LogEntry::Released { by, .. } if by == "ben")
        ),
        1
    );
}

/// The identity the host reads at accept for a peer that says it is `client`. Both ends are this
/// test process, so the peer runs this executable.
fn identity(client: ClientKind) -> bongos_project_repo::PeerIdentity {
    let (host, _client) = UnixStream::pair().unwrap();
    peer_identity(&host, client).unwrap()
}

// The host's `wait` `ReleaseDeferred` builds its releaser from the peer it accepted: a verified
// window naming a person releases the halted task as that person; the command line, or a window
// naming nobody, is refused and the run stays halted.
#[test]
fn a_release_sent_by_a_peer_window_releases_through_the_hosts_releaser() {
    let dir = TempDir::new().unwrap();
    let mut halts = FakeHalts::default();
    let log = halted_run(&dir, "r1", &mut halts);

    for (client, person) in [
        (ClientKind::Cli, Some("ana")),
        (ClientKind::Window, None),
        (ClientKind::Window, Some("  ")),
    ] {
        let (releaser, _) = peer_releaser(&identity(client), person);
        let refused =
            futures::executor::block_on(release(releaser, None, &log, "r1", at(), |run| {
                halts.resume(run)
            }))
            .unwrap_err();
        assert_eq!(refused.to_string(), APPROVALS_DEFERRED);
        assert!(halts.is_halted("r1"));
    }

    let (releaser, name) = peer_releaser(&identity(ClientKind::Window), Some(" ben "));
    assert!(matches!(releaser, Releaser::Peer { .. }));
    assert_eq!(name, "ben");
    futures::executor::block_on(release(releaser, None, &log, "r1", at(), |run| {
        halts.resume(run)
    }))
    .unwrap();
    assert_eq!(halts.resumes, ["r1"]);
    assert_eq!(
        count(
            &log,
            |entry| matches!(entry, LogEntry::Released { by, .. } if by == "ben")
        ),
        1
    );
}

// A client window's release travels to the writer as `wait` `ReleaseDeferred` with the person.
#[test]
fn a_release_deferred_command_carries_the_run_and_the_person() {
    let command = crate::wait_engine::WaitCommand::ReleaseDeferred {
        run: "r1".to_string(),
        person: Some("ben".to_string()),
    };
    let payload = command.payload();
    assert_eq!(
        payload,
        serde_json::json!({ "verb": "release_deferred", "run": "r1", "person": "ben" })
    );
    assert_eq!(
        serde_json::from_value::<crate::wait_engine::WaitCommand>(payload).unwrap(),
        command
    );
}

/// A shared state whose reads all wait until `readers` of them were asked, so concurrent
/// releases read the same version before either swaps. Like a store of git refs, a write of the
/// body a record already holds keeps its version.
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
        if self.body(&key).as_deref() == Some(body) {
            return;
        }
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

    fn body(&self, key: &RecordKey) -> Option<String> {
        self.records
            .lock()
            .unwrap()
            .get(key)
            .map(|record| record.body.clone())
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
// ref at the same version; the swap, which counts the release in the ref's body so the stored
// body changes even on a store that keeps an identical write as it was, lets exactly one
// through; the other is refused and writes nothing, and the run is resumed once.
#[gpui::test]
async fn two_releases_of_one_halted_task_let_exactly_one_through(cx: &mut TestAppContext) {
    let dir = TempDir::new().unwrap();
    let mut halts = FakeHalts::default();
    let log = halted_run(&dir, "r1", &mut halts);
    let remote = FakeRemote::new(cx.executor(), 2);
    let key = RecordKey::Task("t1".to_string());
    remote.put(key.clone(), "engine = \"laptop\"\nlane = \"build-1\"\n");
    let resumes = Mutex::new(Vec::new());

    let release_as = |by: &'static str| {
        release(
            window(by),
            Some(TaskRef {
                state: &remote,
                task: "t1",
            }),
            &log,
            "r1",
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
    let body: toml::Table = toml::from_str(&remote.body(&key).unwrap()).unwrap();
    assert_eq!(body.get(RELEASES_KEY), Some(&toml::Value::Integer(1)));
    assert_eq!(
        body.get("lane"),
        Some(&toml::Value::String("build-1".to_string()))
    );
    assert_eq!(*resumes.lock().unwrap(), ["r1"]);
    assert_eq!(
        count(&log, |entry| matches!(entry, LogEntry::Released { .. })),
        1
    );
    assert_eq!(
        count(&log, |entry| matches!(entry, LogEntry::Resumed { .. })),
        1
    );
    assert_eq!(log.open_halt().unwrap(), None);
}

// A release that names a task with no ref on the shared state is refused rather than taken on
// this process's word alone: nothing is swapped or logged and the run stays halted.
#[gpui::test]
async fn a_release_of_a_task_with_no_ref_is_refused(cx: &mut TestAppContext) {
    let dir = TempDir::new().unwrap();
    let mut halts = FakeHalts::default();
    let log = halted_run(&dir, "r1", &mut halts);
    let remote = FakeRemote::new(cx.executor(), 1);
    let entries = log.entries().unwrap();

    let refused = release(
        window("ana"),
        Some(TaskRef {
            state: &remote,
            task: "t1",
        }),
        &log,
        "r1",
        at(),
        |run| halts.resume(run),
    )
    .await
    .unwrap_err();
    assert_eq!(refused.to_string(), TASK_REF_MISSING);
    assert_eq!(*remote.swaps.lock().unwrap(), 0);
    assert_eq!(remote.version(&RecordKey::Task("t1".to_string())), None);
    assert_eq!(log.entries().unwrap(), entries);
    assert!(halts.is_halted("r1"));
    assert!(halts.resumes.is_empty());
}

fn gate_state() -> RunState {
    let mut state = RunState::default();
    state
        .open_gates
        .insert(NodeKey::new("review", 1), "Ship it?".to_string());
    state
}

// A gate opens or a step hits the stop list while the project's authority gives approvals in a
// verified window elsewhere: the run is halted with its reason and shows as "needs you", the
// engine's own approval paths are refused with the deferred message, and a later change of the
// halted run keeps its one halt.
#[test]
fn a_gate_or_stop_list_hit_under_deferred_approvals_halts_the_run_and_shows_needs_you() {
    let github = FakeSystem::github();
    let (gate_dir, stop_dir) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let gate = DeferredLog::of_run_dir(gate_dir.path());
    let stop = DeferredLog::of_run_dir(stop_dir.path());
    let mut halts = FakeHalts::default();

    let shown =
        needs_you(on_change(&github, "r1", &gate, &gate_state(), &[], &mut halts, at()).unwrap());
    assert!(shown.contains("gate at review: Ship it?"), "{shown}");
    assert!(shown.contains(APPROVALS_DEFERRED), "{shown}");
    let shown = needs_you(
        on_change(
            &github,
            "r2",
            &stop,
            &blocked_state(),
            &[],
            &mut halts,
            at(),
        )
        .unwrap(),
    );
    assert!(shown.contains("stop list, secret"), "{shown}");
    assert_eq!(halts.halts, ["r1", "r2"]);

    for (run, log) in [("r1", &gate), ("r2", &stop)] {
        assert!(halted_for_approval(&github, log));
        assert_eq!(
            refusal(&github, log, run, at()).as_deref(),
            Some(APPROVALS_DEFERRED)
        );
    }

    on_change(&github, "r1", &gate, &gate_state(), &[], &mut halts, at()).unwrap();
    assert_eq!(halts.halts, ["r1", "r2"]);
    assert_eq!(gate.entries().unwrap().len(), 1);

    // After a restart the engine has lost the halt: the run's next change halts it again.
    let mut restarted = FakeHalts::default();
    let shown = needs_you(
        on_change(
            &github,
            "r1",
            &gate,
            &gate_state(),
            &[],
            &mut restarted,
            at(),
        )
        .unwrap(),
    );
    assert!(shown.contains("gate at review"), "{shown}");
    assert_eq!(restarted.halts, ["r1"]);
    assert_eq!(gate.entries().unwrap().len(), 1);
}

// A headless release of a run halted at a gate is refused and it stays halted; a person at a
// verified window releases it, the run resumes past its gate, and the change that follows does
// not halt it again.
#[test]
fn a_release_from_a_verified_window_lets_the_halted_run_go_on() {
    let github = FakeSystem::github();
    let dir = TempDir::new().unwrap();
    let log = DeferredLog::of_run_dir(dir.path());
    let mut halts = FakeHalts::default();
    let mut state = gate_state();
    on_change(&github, "r1", &log, &state, &[], &mut halts, at()).unwrap();
    assert!(halts.is_halted("r1"));

    let refused =
        futures::executor::block_on(release(Releaser::Headless, None, &log, "r1", at(), |run| {
            halts.resume(run)
        }))
        .unwrap_err();
    assert_eq!(refused.to_string(), APPROVALS_DEFERRED);
    assert!(halts.is_halted("r1"));

    futures::executor::block_on(release(window("ana"), None, &log, "r1", at(), |run| {
        halts.resume(run)?;
        state.open_gates.clear();
        Ok(())
    }))
    .unwrap();
    assert_eq!(halts.resumes, ["r1"]);
    assert!(!halts.is_halted("r1"));
    assert!(!halted_for_approval(&github, &log));
    assert_eq!(refusal(&github, &log, "r1", at()), None);

    let shown = on_change(&github, "r1", &log, &state, &[], &mut halts, at()).unwrap();
    assert_eq!(shown, None);
    assert_eq!(halts.halts, ["r1"]);
    assert_eq!(halts.resumes, ["r1"]);
}

// Where approvals are given here, a gate or a stop-list hit halts nothing and writes nothing, and
// nothing is refused, even for a run whose log still holds a halt from before.
#[test]
fn under_local_approvals_a_gate_or_stop_list_hit_changes_nothing() {
    let local = FakeSystem::approvals_given_here();
    let dir = TempDir::new().unwrap();
    let log = DeferredLog::of_run_dir(dir.path());
    let mut halts = FakeHalts::default();
    for state in [gate_state(), blocked_state()] {
        assert_eq!(
            on_change(&local, "r1", &log, &state, &[], &mut halts, at()).unwrap(),
            None
        );
    }
    assert!(log.entries().unwrap().is_empty());
    assert!(halts.halts.is_empty());

    let earlier = TempDir::new().unwrap();
    let halted = halted_run(&earlier, "r2", &mut FakeHalts::default());
    let mut here = FakeHalts::default();
    assert_eq!(
        on_change(&local, "r2", &halted, &gate_state(), &[], &mut here, at()).unwrap(),
        None
    );
    assert!(here.halts.is_empty());
    assert!(!halted_for_approval(&local, &halted));
    assert_eq!(refusal(&local, &halted, "r2", at()), None);
}

// The engine's hook refuses only what it is told to, and with none set (or the run's directory
// holding no log) every approval goes through as before.
#[gpui::test]
fn the_engine_hook_refuses_only_a_run_halted_for_a_deferred_approval(cx: &mut TestAppContext) {
    let dir = TempDir::new().unwrap();
    cx.update(|cx| {
        assert!(DeferredApprovalHook::refuse("r1", Some(dir.path()), cx).is_ok());
        crate::deferred_approvals::register(cx);
        assert!(DeferredApprovalHook::refuse("r1", Some(dir.path()), cx).is_ok());
        assert!(
            DeferredApprovalHook::release(&"r1".to_string(), PersonAtKeyboard::for_test(), cx)
                .is_none()
        );

        DeferredApprovalHook::set(
            |run, _, _| (run == "r1").then(|| APPROVALS_DEFERRED.to_string()),
            |_, _, _| None,
            cx,
        );
        let refused = DeferredApprovalHook::refuse("r1", Some(dir.path()), cx).unwrap_err();
        assert!(
            refused.to_string().contains(APPROVALS_DEFERRED),
            "{refused}"
        );
        assert!(DeferredApprovalHook::refuse("r2", Some(dir.path()), cx).is_ok());
        assert!(DeferredApprovalHook::refuse("r1", None, cx).is_ok());
    });
}

// An app started attachable never releases a deferred approval, here or at a peer, even for the
// person at its keyboard; an agent's marker is refused in any app; a person at a window started
// normally may release.
#[test]
fn an_attachable_app_or_an_agent_never_releases_a_deferred_approval() {
    assert_eq!(
        window_release_refusal(true, &PersonAtKeyboard::for_test()),
        Some(RELEASE_NOT_IN_ATTACHABLE_APP)
    );
    assert_eq!(
        window_release_refusal(true, &PersonAtKeyboard::for_test_refused()),
        Some(RELEASE_NOT_IN_ATTACHABLE_APP)
    );
    assert_eq!(
        window_release_refusal(false, &PersonAtKeyboard::for_test_refused()),
        Some(RELEASE_NEEDS_A_PERSON)
    );
    assert_eq!(
        window_release_refusal(false, &PersonAtKeyboard::for_test()),
        None
    );
}

// The hook in an attachable app lets an approval of a run that is not halted for a deferred
// approval go on as before: the refusal is only about releases.
#[gpui::test]
fn the_hook_in_an_attachable_app_leaves_other_approvals_alone(cx: &mut TestAppContext) {
    cx.update(|cx| {
        bongos_approvals::window::init_attached(cx);
        crate::deferred_approvals::register(cx);
        assert!(
            DeferredApprovalHook::release(&"r1".to_string(), PersonAtKeyboard::for_test(), cx)
                .is_none()
        );
    });
}

// Under a project whose approvals are given elsewhere, a gate a project rule closed in the same
// write it opened replays as closed and does not halt the run; a gate left open halts it as
// before.
#[test]
fn a_gate_closed_by_project_policy_does_not_halt_and_an_open_one_does() {
    let github = FakeSystem::github();
    let review = NodeKey::new("review", 1);
    let opened = bongos_workflow_model::Event::GateOpened {
        key: review.clone(),
        question: "Ship it?".to_string(),
        person_only: false,
    };
    let closed = bongos_workflow_model::Event::GateClosed {
        key: review,
        by: bongos_workflow::gate_policy::BY_POLICY.to_string(),
        edit: None,
        comment: Some("[[gates]] workflow = ship".to_string()),
    };
    let created = bongos_workflow_model::Event::Created;

    let matched_dir = TempDir::new().unwrap();
    let matched = DeferredLog::of_run_dir(matched_dir.path());
    let mut halts = FakeHalts::default();
    let state = bongos_workflow_model::replay(&[created.clone(), opened.clone(), closed]);
    assert!(state.open_gates.is_empty());
    let shown = on_change(&github, "r1", &matched, &state, &[], &mut halts, at()).unwrap();
    assert!(shown.is_none(), "{shown:?}");
    assert!(halts.halts.is_empty());
    assert!(matched.entries().unwrap().is_empty());

    let asked_dir = TempDir::new().unwrap();
    let asked = DeferredLog::of_run_dir(asked_dir.path());
    let state = bongos_workflow_model::replay(&[created, opened]);
    let shown = needs_you(on_change(&github, "r2", &asked, &state, &[], &mut halts, at()).unwrap());
    assert!(shown.contains("gate at review: Ship it?"), "{shown}");
    assert_eq!(halts.halts, ["r2"]);
}
