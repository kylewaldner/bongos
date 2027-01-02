//! The environment handler over fake sources and a run log kept by feature 20's runtime with
//! its scripted runner: the free space, the mount table and the hooks are fakes, every place is
//! in a fresh temporary directory, and the clock is pinned and moved by hand. Nothing sleeps and
//! no process starts.

#![cfg_attr(not(test), allow(dead_code, unused_imports))]

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use bongos_engine_host::WriterParticipant as _;
use bongos_lanes::{LaneWaitAction, LaneWaitHandler as _, Problem};
use bongos_lanes_model::{LaneId, WaitReason};
use bongos_pools::hooks::HookOutcome;
use bongos_project_profile::machine_facts::MountEntry;
use bongos_project_profile::{PreflightScope, ProfileDrive, ProfileFloor};
use bongos_project_repo::{Location, StateApplyHooks, StateStore, StateWriter};
use bongos_unattended_model::usage::rfc3339;
use bongos_workflow::runtime::fake::FakeRunner;
use bongos_workflow::runtime::{RunSpec, Runtime};
use bongos_workflow::{EnvironmentProbe as _, NodeGo, Recheck, WaitDue};
use bongos_workflow_model::definition::NodeKind;
use bongos_workflow_model::record::CLEANUP_CANCELLED;
use bongos_workflow_model::{
    EnvWait, Event, Failure, FailureClass, FailureReason, Limits, NodeKey, RunState, WaitAction,
    WaitKey, parse, replay,
};
use chrono::{DateTime, Duration, Utc};
use gpui::{App, AppContext as _, BorrowAppContext as _, Task, TestAppContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::engine_waits::EngineWaits;
use crate::env::{EnvSources, EnvironmentHandler, RunFacts, RunLog};
use crate::lane_waits::{
    EnvironmentWaits, LaneWaitRow, RowPlace, UNATTENDED_NAMESPACE, lane_wait_key,
};
use crate::mounts::{MountCheck, MountTable, expected_present, recorded_device};
use crate::participant::{Asked, ProbeTarget, UnattendedParticipant, WaitProbes as _};
use crate::usage_waits::UsageFacts;

pub const PROJECT: &str = "project-1";
const GB: u64 = 1_000_000_000;
/// The device of every path not on a mount of the fake table.
const ROOT_DEVICE: u64 = 1;

pub(crate) const PROGRAM: &str = r#"
schema = 1
name = "program"
start = "build"

[nodes.build]
kind = "program"
script = "build.py"
language = "python"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

pub(crate) const AGENT: &str = r#"
schema = 1
name = "single"
start = "work"

[nodes.work]
kind = "agent"
prompt = "p"
retries = 0
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

pub(crate) fn base() -> DateTime<Utc> {
    DateTime::from_timestamp(2_000_000_000, 0).unwrap()
}

pub fn run_id(n: u32) -> String {
    format!("01890a5d-ac96-774b-bcce-b302{n:08x}")
}

pub(crate) fn build() -> WaitKey {
    Some(NodeKey::new("build", 1))
}

pub(crate) fn work() -> WaitKey {
    Some(NodeKey::new("work", 1))
}

/// A mount table the test writes, and the devices of paths on its mounts.
#[derive(Default)]
pub(crate) struct FakeMounts {
    entries: RefCell<Vec<MountEntry>>,
    /// Paths whose device is not the device of the mount holding them.
    devices: RefCell<BTreeMap<PathBuf, u64>>,
}

impl FakeMounts {
    fn mount(&self, path: &Path, device: u64, label: Option<&str>) {
        self.entries.borrow_mut().push(MountEntry {
            mount: path.canonicalize().unwrap(),
            device,
            source: "/dev/fake".to_string(),
            label: label.map(str::to_string),
        });
    }

    fn unmount_all(&self) {
        self.entries.borrow_mut().clear();
    }
}

impl MountTable for FakeMounts {
    fn mount_at(&self, mount: &Path) -> io::Result<Option<MountEntry>> {
        Ok(self
            .entries
            .borrow()
            .iter()
            .find(|entry| entry.mount == mount)
            .cloned())
    }

    fn device(&self, path: &Path) -> io::Result<u64> {
        std::fs::metadata(path)?;
        if let Some(device) = self.devices.borrow().get(path) {
            return Ok(*device);
        }
        Ok(self
            .entries
            .borrow()
            .iter()
            .filter(|entry| path.starts_with(&entry.mount))
            .max_by_key(|entry| entry.mount.as_os_str().len())
            .map_or(ROOT_DEVICE, |entry| entry.device))
    }

    fn label_of(&self, entry: &MountEntry) -> Option<String> {
        entry.label.clone()
    }
}

/// What the handler reads, written by the test, and what it asked for, recorded.
pub(crate) struct FakeSources {
    pub(crate) now: Cell<DateTime<Utc>>,
    pub(crate) free: Cell<Option<u64>>,
    /// Free space of one path, ahead of `free`.
    pub(crate) free_at: RefCell<Vec<(PathBuf, u64)>>,
    /// The free space a cleanup leaves, when it frees any.
    pub(crate) free_after_cleanup: Cell<Option<u64>>,
    pub(crate) mounts: FakeMounts,
    pub(crate) drives: RefCell<Vec<ProfileDrive>>,
    pub(crate) floors: RefCell<Vec<ProfileFloor>>,
    pub(crate) lane_locations: RefCell<Vec<(String, PathBuf)>>,
    pub(crate) run_floor: Cell<Option<u64>>,
    pub(crate) preflight: RefCell<Result<(), Vec<Problem>>>,
    pub(crate) preflights: RefCell<Vec<PreflightScope>>,
    pub(crate) writer: RefCell<Option<Arc<StateWriter>>>,
    /// What a cleanup hook answers; `None` for one that never ends.
    pub(crate) cleanup: RefCell<Option<HookOutcome>>,
    pub(crate) cleanups: RefCell<Vec<String>>,
    pub(crate) reevaluated: RefCell<Vec<String>>,
    pub(crate) agent: RefCell<Result<(), String>>,
    pub(crate) network: RefCell<Vec<bool>>,
    pub(crate) network_probes: Cell<u32>,
}

impl FakeSources {
    pub(crate) fn new() -> Rc<Self> {
        Rc::new(Self {
            now: Cell::new(base()),
            free: Cell::new(Some(500 * GB)),
            free_at: RefCell::default(),
            free_after_cleanup: Cell::new(None),
            mounts: FakeMounts::default(),
            drives: RefCell::default(),
            floors: RefCell::default(),
            lane_locations: RefCell::default(),
            run_floor: Cell::new(Some(2 * GB)),
            preflight: RefCell::new(Ok(())),
            preflights: RefCell::default(),
            writer: RefCell::default(),
            cleanup: RefCell::new(Some(HookOutcome::Done)),
            cleanups: RefCell::default(),
            reevaluated: RefCell::default(),
            agent: RefCell::new(Ok(())),
            network: RefCell::default(),
            network_probes: Cell::new(0),
        })
    }

    pub(crate) fn advance(&self, by: Duration) {
        self.now.set(self.now.get() + by);
    }
}

impl EnvSources for FakeSources {
    fn now(&self) -> DateTime<Utc> {
        self.now.get()
    }

    fn free_bytes(&self, path: &Path) -> Option<u64> {
        if let Some((_, bytes)) = self.free_at.borrow().iter().find(|(at, _)| at == path) {
            return Some(*bytes);
        }
        self.free.get()
    }

    fn mounts(&self) -> &dyn MountTable {
        &self.mounts
    }

    fn drives(&self, _project: &str, _cx: &App) -> Vec<ProfileDrive> {
        self.drives.borrow().clone()
    }

    fn floors(&self, _project: &str, _cx: &App) -> Vec<ProfileFloor> {
        self.floors.borrow().clone()
    }

    fn lane_locations(&self, _project: &str, _lane: &LaneId, _cx: &App) -> Vec<(String, PathBuf)> {
        self.lane_locations.borrow().clone()
    }

    fn lane_floor(&self, _project: &str, _lane: &LaneId, _name: &str, _cx: &App) -> Option<u64> {
        None
    }

    fn run_floor(&self, _cx: &App) -> Option<u64> {
        self.run_floor.get()
    }

    fn preflight(
        &self,
        _project: &str,
        scope: PreflightScope,
        _cx: &mut App,
    ) -> Task<Result<(), Vec<Problem>>> {
        self.preflights.borrow_mut().push(scope);
        Task::ready(self.preflight.borrow().clone())
    }

    fn writer(&self, _project: &str, _cx: &App) -> Option<Arc<StateWriter>> {
        self.writer.borrow().clone()
    }

    fn run_cleanup(&self, _project: &str, lane: &LaneId, cx: &mut App) -> Task<HookOutcome> {
        self.cleanups.borrow_mut().push(lane.to_string());
        match self.cleanup.borrow().clone() {
            Some(outcome) => {
                if outcome == HookOutcome::Done
                    && let Some(free) = self.free_after_cleanup.get()
                {
                    self.free.set(Some(free));
                }
                Task::ready(outcome)
            }
            None => cx.background_spawn(futures::future::pending()),
        }
    }

    fn reevaluate(&self, _project: &str, lane: &LaneId, _cx: &mut App) {
        self.reevaluated.borrow_mut().push(lane.to_string());
    }

    fn agent_ready(&self, _cx: &App) -> Result<(), String> {
        self.agent.borrow().clone()
    }

    fn on_path(&self, _program: &str) -> bool {
        false
    }

    fn network_probe(&self, _cx: &mut App) -> Task<bool> {
        self.network_probes.set(self.network_probes.get() + 1);
        Task::ready(self.network.borrow_mut().remove(0))
    }
}

/// The runtime of one writer with environment waits on, as the run log.
pub(crate) struct Bench {
    pub(crate) temp: TempDir,
    pub(crate) runtime: Rc<RefCell<Runtime<FakeRunner>>>,
    /// The lane and places each run has.
    pub(crate) facts: RefCell<RunFacts>,
}

pub(crate) struct BenchLog(pub(crate) Rc<Bench>);

impl RunLog for BenchLog {
    fn facts(&self, run: &str, key: &WaitKey, _cx: &App) -> Option<RunFacts> {
        let runtime = self.0.runtime.borrow();
        let state = runtime.state(run)?;
        let node = key
            .as_ref()
            .and_then(|key| runtime.definition(run)?.node(&key.node).cloned());
        Some(RunFacts {
            cleanups: state.env_cleanups.get(key).copied().unwrap_or(0),
            agent: node
                .as_ref()
                .is_some_and(|node| node.kind.value == NodeKind::Agent),
            language: node.and_then(|node| node.language),
            ..self.0.facts.borrow().clone()
        })
    }

    fn record_cleanup(&self, run: &str, key: &WaitKey, try_n: u32, outcome: String, _cx: &mut App) {
        self.0
            .runtime
            .borrow_mut()
            .record_cleanup(run, key, try_n, outcome)
            .unwrap();
    }

    fn ask(&self, run: &str, key: &WaitKey, text: String, _cx: &mut App) {
        self.0
            .runtime
            .borrow_mut()
            .ask_wait(run, key, text)
            .unwrap();
    }

    fn record_usage_probe(&self, run: &str, ok: bool, cost_usd: f64, _cx: &mut App) {
        self.0
            .runtime
            .borrow_mut()
            .record_usage_probe(run, ok, cost_usd)
            .unwrap();
    }

    fn usage_facts(&self, run: &str, key: &WaitKey, _cx: &App) -> Option<UsageFacts> {
        let state = self.0.runtime.borrow().state(run)?;
        let runner = key
            .as_ref()
            .and_then(|key| state.usage_limits.get(key))
            .map_or("claude".to_string(), |stop| stop.runner.clone());
        Some(UsageFacts {
            waited_before: state.usage_wait_seconds,
            runner,
        })
    }
}

impl Bench {
    pub(crate) fn new() -> Rc<Self> {
        let temp = TempDir::new().unwrap();
        let mut runner = FakeRunner::new();
        runner.auto_finish = true;
        let mut runtime = Runtime::new(Limits::default(), runner);
        runtime.set_env_waits(true);
        let worktree = temp.path().join("runs");
        std::fs::create_dir_all(&worktree).unwrap();
        Rc::new(Self {
            facts: RefCell::new(RunFacts {
                project: PROJECT.to_string(),
                lane: Some(LaneId::new("disk", 1)),
                worktree: Some(worktree),
                ..RunFacts::default()
            }),
            temp,
            runtime: Rc::new(RefCell::new(runtime)),
        })
    }

    pub(crate) fn log(self: &Rc<Self>) -> Rc<BenchLog> {
        Rc::new(BenchLog(self.clone()))
    }

    pub(crate) fn add(&self, n: u32, text: &str) {
        self.runtime
            .borrow_mut()
            .add(RunSpec {
                id: run_id(n),
                definition: parse(text).unwrap(),
                attempt_dir: self.temp.path().join(format!("task/runs/{n}/attempts/1")),
                loop_bound: 5,
            })
            .unwrap();
    }

    /// Ticks the runtime and appends the waits it calls for, as the engine does at a publish.
    pub(crate) fn settle(&self, handler: &EnvironmentHandler, now: DateTime<Utc>) {
        let now = rfc3339(now);
        for _ in 0..4 {
            let mut runtime = self.runtime.borrow_mut();
            runtime.tick();
            runtime.record_env_waits(&|due: &WaitDue<'_>| handler.wait_for(due), &now);
        }
    }

    pub(crate) fn state(&self, n: u32) -> RunState {
        self.runtime.borrow().state(&run_id(n)).unwrap()
    }

    pub(crate) fn wait(&self, n: u32, key: &WaitKey) -> EnvWait {
        self.state(n).env_waits.get(key).cloned().expect("a wait")
    }

    pub(crate) fn events(&self, n: u32) -> Vec<Event> {
        self.runtime.borrow().events(&run_id(n)).unwrap().to_vec()
    }

    pub(crate) fn cleanup_events(&self, n: u32) -> Vec<(u32, String)> {
        self.events(n)
            .into_iter()
            .filter_map(|event| match event {
                Event::EnvCleanupRan { try_n, outcome, .. } => Some((try_n, outcome)),
                _ => None,
            })
            .collect()
    }
}

/// Default settings with unattended runs on, a recheck every 30 seconds and three cleanups.
pub(crate) fn setup(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        crate::UnattendedRunsSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let unattended = content.unattended_runs.get_or_insert_default();
                unattended.enabled = Some(true);
                let wait = unattended.wait.get_or_insert_default();
                wait.recheck_seconds = Some(30);
                wait.cleanup_tries = Some(3);
                wait.usage_retry_minutes = Some(15);
            });
        });
    });
}

pub(crate) fn handler(
    sources: &Rc<FakeSources>,
    log: Rc<dyn RunLog>,
    cx: &mut TestAppContext,
) -> EnvironmentHandler {
    let handler = EnvironmentHandler::new(sources.clone(), log);
    cx.update(|cx| handler.refresh(cx));
    handler
}

pub(crate) async fn recheck(
    handler: &EnvironmentHandler,
    bench: &Bench,
    n: u32,
    key: &WaitKey,
    cx: &mut TestAppContext,
) -> Recheck {
    let wait = bench.wait(n, key);
    let checking = cx.update(|cx| handler.recheck(&run_id(n), key, &wait, cx));
    checking.await
}

pub(crate) fn writer(root: &TempDir) -> Arc<StateWriter> {
    let folder = root.path().join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let location = Location {
        id: PROJECT.to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    };
    Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap())
}

fn drive(mount: &Path) -> ProfileDrive {
    ProfileDrive {
        name: "build".to_string(),
        mount: mount.to_path_buf(),
        label: Some("BUILD".to_string()),
        role: "lane directories".to_string(),
        floor_bytes: Some(GB),
        hint: Some("unlock and mount the build drive".to_string()),
    }
}

// A forced low free space (a fake reading) runs the lane's cleanup hook, reads the free space
// again, and asks after the third cleanup left it below its floor. Each cleanup is an
// `EnvCleanupRan` in the run's log, so a restarted writer (a new handler over the replayed log)
// goes on counting from there. A wait handed to a person is still rechecked and clears once the
// disk has room.
#[gpui::test]
async fn low_free_space_runs_the_cleanup_hook_rechecks_and_asks_after_three_tries(
    cx: &mut TestAppContext,
) {
    setup(cx);
    let bench = Bench::new();
    let sources = FakeSources::new();
    sources.free.set(Some(500));
    let first = handler(&sources, bench.log(), cx);
    bench
        .runtime
        .borrow_mut()
        .runner_mut()
        .fail_as("build", 1, FailureReason::DiskBelowFloor);
    bench.add(1, PROGRAM);
    bench.settle(&first, base());
    let wait = bench.wait(1, &build());
    assert_eq!(wait.action, WaitAction::Cleanup { tries: 3 });
    assert_eq!(wait.class, FailureClass::Environment);

    for try_n in 1..=2 {
        let found = recheck(&first, &bench, 1, &build(), cx).await;
        assert!(
            matches!(&found, Recheck::Still(text) if text.contains("disk below floor")),
            "{found:?}"
        );
        assert_eq!(sources.cleanups.borrow().len(), try_n);
    }
    assert_eq!(
        bench.cleanup_events(1),
        vec![(1, "done".to_string()), (2, "done".to_string())]
    );

    // The writer restarts: the tries are in the log.
    assert_eq!(
        replay(&bench.events(1)).env_cleanups.get(&build()),
        Some(&2)
    );
    let restarted = handler(&sources, bench.log(), cx);
    let found = recheck(&restarted, &bench, 1, &build(), cx).await;
    let location = bench.facts.borrow().worktree.clone().unwrap();
    let asked = format!(
        "disk below floor on {}: 500 B free, floor 2 GB; cleanup ran 3 times",
        location.display()
    );
    assert_eq!(found, Recheck::Still(asked.clone()));
    assert_eq!(*sources.cleanups.borrow(), vec!["disk-1"; 3]);
    let wait = bench.wait(1, &build());
    assert_eq!(
        (wait.action, wait.waits_for.as_str()),
        (WaitAction::Ask, asked.as_str())
    );

    // Asked, it runs no more cleanups, but it is still rechecked: room on the disk clears it.
    let found = recheck(&restarted, &bench, 1, &build(), cx).await;
    assert!(matches!(found, Recheck::Still(_)), "{found:?}");
    assert_eq!(sources.cleanups.borrow().len(), 3);
    sources.free.set(Some(500 * GB));
    assert_eq!(
        recheck(&restarted, &bench, 1, &build(), cx).await,
        Recheck::Clear
    );
    assert_eq!(bench.cleanup_events(1).len(), 3);
}

// A cleanup that frees enough clears the wait at the same recheck.
#[gpui::test]
async fn a_cleanup_that_frees_enough_clears_the_wait(cx: &mut TestAppContext) {
    setup(cx);
    let bench = Bench::new();
    let sources = FakeSources::new();
    sources.free.set(Some(500));
    sources.free_after_cleanup.set(Some(10 * GB));
    let handler = handler(&sources, bench.log(), cx);
    bench
        .runtime
        .borrow_mut()
        .runner_mut()
        .fail_as("build", 1, FailureReason::DiskBelowFloor);
    bench.add(1, PROGRAM);
    bench.settle(&handler, base());
    assert_eq!(
        recheck(&handler, &bench, 1, &build(), cx).await,
        Recheck::Clear
    );
    assert_eq!(bench.cleanup_events(1), vec![(1, "done".to_string())]);
}

// A run with no lane, or a lane whose binding declares no `cleanup` hook, asks after one recheck.
#[gpui::test]
async fn with_no_lane_or_no_cleanup_hook_the_first_recheck_asks(cx: &mut TestAppContext) {
    setup(cx);
    let bench = Bench::new();
    let sources = FakeSources::new();
    sources.free.set(Some(500));
    let handler = handler(&sources, bench.log(), cx);
    bench
        .runtime
        .borrow_mut()
        .runner_mut()
        .fail_as("build", 2, FailureReason::DiskBelowFloor);

    bench.facts.borrow_mut().lane = None;
    bench.add(1, PROGRAM);
    bench.settle(&handler, base());
    let found = recheck(&handler, &bench, 1, &build(), cx).await;
    assert!(
        matches!(&found, Recheck::Still(text) if text.ends_with("; no cleanup hook to run")),
        "{found:?}"
    );
    assert_eq!(bench.wait(1, &build()).action, WaitAction::Ask);
    assert!(sources.cleanups.borrow().is_empty());

    bench.facts.borrow_mut().lane = Some(LaneId::new("disk", 1));
    *sources.cleanup.borrow_mut() = Some(HookOutcome::NotDeclared);
    bench.add(2, PROGRAM);
    bench.settle(&handler, base());
    let found = recheck(&handler, &bench, 2, &build(), cx).await;
    assert!(
        matches!(&found, Recheck::Still(text) if text.ends_with("; no cleanup hook to run")),
        "{found:?}"
    );
    assert_eq!(bench.wait(2, &build()).action, WaitAction::Ask);
    assert_eq!(sources.cleanups.borrow().len(), 1);
    assert!(bench.cleanup_events(2).is_empty());
}

// A cleanup a handover stops is recorded as a try not counted, and the recheck says so.
#[gpui::test]
async fn a_cleanup_stopped_by_a_drain_is_not_counted(cx: &mut TestAppContext) {
    setup(cx);
    let bench = Bench::new();
    let sources = FakeSources::new();
    sources.free.set(Some(500));
    *sources.cleanup.borrow_mut() = None;
    let handler = handler(&sources, bench.log(), cx);
    let participant = UnattendedParticipant::new(Rc::new(EngineWaits), StdDuration::from_secs(30));
    cx.update(|cx| {
        crate::register_participant(participant.clone(), cx);
        participant.started(PROJECT, cx);
    });
    bench
        .runtime
        .borrow_mut()
        .runner_mut()
        .fail_as("build", 1, FailureReason::DiskBelowFloor);
    bench.add(1, PROGRAM);
    bench.settle(&handler, base());

    let wait = bench.wait(1, &build());
    let checking = cx.update(|cx| handler.recheck(&run_id(1), &build(), &wait, cx));
    cx.run_until_parked();
    assert_eq!(sources.cleanups.borrow().len(), 1);
    let drained = cx.update(|cx| participant.drain(PROJECT, cx));
    drained.await;
    let found = checking.await;
    assert!(
        matches!(&found, Recheck::Still(text) if text.contains("handover")),
        "{found:?}"
    );
    assert_eq!(
        bench.cleanup_events(1),
        vec![(1, CLEANUP_CANCELLED.to_string())]
    );
    assert_eq!(bench.state(1).env_cleanups.get(&build()), None);
    // A drained writer runs no recheck: `probe now` is refused.
    let refused = cx.update(|cx| participant.probe_now(PROJECT, ProbeTarget::Run(run_id(1)), cx));
    assert!(refused.await.is_err());
}

// A cleanup the participant refuses (its timers are not started here) never runs: it resolves to
// `None` and takes its try back through `on_cancel`, once.
#[gpui::test]
async fn a_cleanup_the_participant_refuses_is_not_counted_and_resolves_to_none(
    cx: &mut TestAppContext,
) {
    setup(cx);
    let bench = Bench::new();
    let sources = FakeSources::new();
    let handler = handler(&sources, bench.log(), cx);
    let participant = UnattendedParticipant::new(Rc::new(EngineWaits), StdDuration::from_secs(30));
    cx.update(|cx| crate::register_participant(participant.clone(), cx));
    let cancelled = Rc::new(Cell::new(0));
    let seen = cancelled.clone();
    let lane = LaneId::new("disk", 1);
    let cleaning = cx.update(|cx| {
        handler.cleanup(
            PROJECT,
            &lane,
            Box::new(move |_| seen.set(seen.get() + 1)),
            cx,
        )
    });
    assert_eq!(cleaning.await, None);
    assert_eq!(cancelled.get(), 1);
}

// An unmounted drive whose mount point is an empty directory is missing: the mount table
// decides, never the directory. A listed mount whose path is on another device is missing too;
// the device first seen mounted with the drive's label is recorded, and a later different
// device there is the wrong one.
#[gpui::test]
async fn an_unmounted_location_with_an_empty_directory_is_mount_missing(cx: &mut TestAppContext) {
    setup(cx);
    let root = TempDir::new().unwrap();
    let mount = root.path().join("drive");
    std::fs::create_dir_all(&mount).unwrap();
    let mounts = FakeMounts::default();
    assert_eq!(
        expected_present(&drive(&mount), &mounts, None),
        MountCheck::Missing
    );

    // The run worktree is on the drive: its nodes wait on the missing mount.
    let bench = Bench::new();
    let sources = FakeSources::new();
    let worktree = mount.join("runs");
    std::fs::create_dir_all(&worktree).unwrap();
    bench.facts.borrow_mut().worktree = Some(worktree);
    sources.drives.borrow_mut().push(drive(&mount));
    let state = writer(&root);
    *sources.writer.borrow_mut() = Some(state.clone());
    let handler = handler(&sources, bench.log(), cx);
    bench.add(1, PROGRAM);
    let key = NodeKey::new("build", 1);
    let gate = cx.update(|cx| handler.gate(&run_id(1), &key, cx));
    assert!(
        matches!(&gate, NodeGo::Wait(failure)
            if failure.reason == FailureReason::MountMissing
                && failure.class == FailureClass::Environment
                && failure.detail.contains("not mounted")
                && failure.detail.contains("unlock and mount the build drive")),
        "{gate:?}"
    );
    assert_eq!(recorded_device(&state, "build"), None);

    // Listed, but the path is not on the listed device.
    sources.mounts.mount(&mount, 7, Some("BUILD"));
    sources
        .mounts
        .devices
        .borrow_mut()
        .insert(mount.canonicalize().unwrap(), ROOT_DEVICE);
    assert!(matches!(
        cx.update(|cx| handler.gate(&run_id(1), &key, cx)),
        NodeGo::Wait(failure) if failure.reason == FailureReason::MountMissing
    ));

    // Mounted with its label: the node goes, and the device is recorded.
    sources.mounts.devices.borrow_mut().clear();
    assert_eq!(
        cx.update(|cx| handler.gate(&run_id(1), &key, cx)),
        NodeGo::Go
    );
    assert_eq!(recorded_device(&state, "build"), Some(7));

    // Another device at the same path is the wrong one.
    sources.mounts.unmount_all();
    sources.mounts.mount(&mount, 9, Some("BUILD"));
    assert_eq!(
        expected_present(&drive(&mount), &sources.mounts, Some(7)),
        MountCheck::WrongDevice {
            expected: 7,
            found: 9
        }
    );
    assert!(matches!(
        cx.update(|cx| handler.gate(&run_id(1), &key, cx)),
        NodeGo::Wait(failure) if failure.reason == FailureReason::MountMissing
    ));
}

// With no active profile there is no expected drive, and the floor of the run worktree is
// `workflows.min_free_disk_mb`.
#[gpui::test]
async fn with_no_profile_nothing_is_mounted_and_the_run_floor_applies(cx: &mut TestAppContext) {
    setup(cx);
    let bench = Bench::new();
    let sources = FakeSources::new();
    let handler = handler(&sources, bench.log(), cx);
    bench.add(1, PROGRAM);
    let key = NodeKey::new("build", 1);
    assert_eq!(
        cx.update(|cx| handler.gate(&run_id(1), &key, cx)),
        NodeGo::Go
    );
    sources.free.set(Some(GB));
    let gate = cx.update(|cx| handler.gate(&run_id(1), &key, cx));
    assert!(
        matches!(&gate, NodeGo::Wait(failure)
            if failure.reason == FailureReason::DiskBelowFloor
                && failure.detail.contains("1 GB free, floor 2 GB")),
        "{gate:?}"
    );
}

// The start gate also reads the floors of the lane's locations: a node waits when the lane's
// target is below its floor while the run worktree is fine.
#[gpui::test]
async fn a_node_start_waits_when_the_lane_target_is_below_its_floor(cx: &mut TestAppContext) {
    setup(cx);
    let root = TempDir::new().unwrap();
    let target = root.path().join("target");
    std::fs::create_dir_all(&target).unwrap();
    let bench = Bench::new();
    let sources = FakeSources::new();
    {
        let mut facts = bench.facts.borrow_mut();
        facts.lane = Some(LaneId::new("disk", 1));
        facts.lane_dirs.insert("target".to_string(), target.clone());
    }
    sources.floors.borrow_mut().push(ProfileFloor {
        name: "disk-1:target".to_string(),
        path: target.clone(),
        floor_bytes: GB,
        from: "project profile Desk: lane disk-1 target".to_string(),
    });
    let handler = handler(&sources, bench.log(), cx);
    bench.add(1, PROGRAM);
    let key = NodeKey::new("build", 1);
    assert_eq!(
        cx.update(|cx| handler.gate(&run_id(1), &key, cx)),
        NodeGo::Go
    );
    sources.free_at.borrow_mut().push((target, 500));
    let gate = cx.update(|cx| handler.gate(&run_id(1), &key, cx));
    assert!(
        matches!(&gate, NodeGo::Wait(failure)
            if failure.reason == FailureReason::DiskBelowFloor
                && failure.detail.contains("500 B free, floor 1 GB")),
        "{gate:?}"
    );
}

// A start the profile's verify refused and a logged-out runner are environment failures: the
// run waits (it does not fail, so nothing heals it) and a person is asked. A refused recheck
// keeps the problem; a passing one clears the wait.
#[gpui::test]
async fn a_verify_failure_and_a_logged_out_runner_wait_on_the_environment(cx: &mut TestAppContext) {
    setup(cx);
    let bench = Bench::new();
    let sources = FakeSources::new();
    let handler = handler(&sources, bench.log(), cx);

    let refused = Failure::new(
        FailureReason::ProfileVerifyFailed,
        None,
        "drive fast not mounted",
    );
    assert_eq!(refused.class, FailureClass::Environment);
    assert_eq!(handler.action_for(&refused), WaitAction::Ask);
    bench.add(1, PROGRAM);
    let wait = EnvWait::for_failure(&refused, WaitAction::Ask, rfc3339(base()));
    *sources.preflight.borrow_mut() = Err(vec![Problem {
        requirement: "drive fast".to_string(),
        message: "drive 'fast' is not mounted at /mnt/fast".to_string(),
        hint: Some("unlock it".to_string()),
    }]);
    let checking = cx.update(|cx| handler.recheck(&run_id(1), &None, &wait, cx));
    assert_eq!(
        checking.await,
        Recheck::Still("drive 'fast' is not mounted at /mnt/fast (unlock it)".to_string())
    );
    *sources.preflight.borrow_mut() = Ok(());
    let checking = cx.update(|cx| handler.recheck(&run_id(1), &None, &wait, cx));
    assert_eq!(checking.await, Recheck::Clear);
    assert_eq!(
        *sources.preflights.borrow(),
        vec![PreflightScope::Run, PreflightScope::Run]
    );

    bench.runtime.borrow_mut().runner_mut().fail_as(
        "work",
        1,
        FailureReason::AgentNotInstalledOrLoggedOut,
    );
    bench.add(2, AGENT);
    bench.settle(&handler, base());
    let wait = bench.wait(2, &work());
    assert_eq!(
        (wait.class, wait.action),
        (FailureClass::Environment, WaitAction::Ask)
    );
    let state = bench.state(2);
    assert!(state.ended.is_none(), "{state:?}");
    *sources.agent.borrow_mut() = Err("Claude Code is not logged in".to_string());
    assert_eq!(
        recheck(&handler, &bench, 2, &work(), cx).await,
        Recheck::Still("Claude Code is not logged in".to_string())
    );
    *sources.agent.borrow_mut() = Ok(());
    assert_eq!(
        recheck(&handler, &bench, 2, &work(), cx).await,
        Recheck::Clear
    );
}

// An agent's network wait is probed with the runner's probe at most every
// `wait.usage_retry_minutes`; a program's reruns the failing node.
#[gpui::test]
async fn the_network_probe_runs_at_most_every_retry_interval(cx: &mut TestAppContext) {
    setup(cx);
    let bench = Bench::new();
    let sources = FakeSources::new();
    *sources.network.borrow_mut() = vec![false, true];
    let handler = handler(&sources, bench.log(), cx);
    bench
        .runtime
        .borrow_mut()
        .runner_mut()
        .fail_as("work", 1, FailureReason::NetworkUnavailable);
    bench.add(1, AGENT);
    bench.settle(&handler, base());
    assert_eq!(bench.wait(1, &work()).action, WaitAction::Wait);
    assert!(matches!(
        recheck(&handler, &bench, 1, &work(), cx).await,
        Recheck::Still(_)
    ));
    assert_eq!(sources.network_probes.get(), 1);
    sources.advance(Duration::minutes(14));
    let found = recheck(&handler, &bench, 1, &work(), cx).await;
    assert!(
        matches!(&found, Recheck::Still(text) if text.starts_with("next probe at")),
        "{found:?}"
    );
    assert_eq!(sources.network_probes.get(), 1);
    sources.advance(Duration::minutes(1));
    assert_eq!(
        recheck(&handler, &bench, 1, &work(), cx).await,
        Recheck::Clear
    );
    assert_eq!(sources.network_probes.get(), 2);

    bench
        .runtime
        .borrow_mut()
        .runner_mut()
        .fail_as("build", 1, FailureReason::NetworkUnavailable);
    bench.add(2, PROGRAM);
    bench.settle(&handler, base());
    assert_eq!(
        recheck(&handler, &bench, 2, &build(), cx).await,
        Recheck::Clear
    );
    assert_eq!(sources.network_probes.get(), 2);
}

pub(crate) fn lane_row(writer: &StateWriter, lane: &LaneId) -> Option<LaneWaitRow> {
    writer
        .read(|read| read.kv(UNATTENDED_NAMESPACE).get(&lane_wait_key(lane)))
        .unwrap()
        .map(|value| value.try_into().unwrap())
}

fn put_lane_row(writer: &StateWriter, lane: &LaneId, reason: &str) {
    let row = LaneWaitRow {
        reason: reason.to_string(),
        since: "t0".to_string(),
        tries: 1,
        reading: None,
        ask: None,
        next_check: None,
    };
    writer
        .transact(|tx| {
            tx.kv(UNATTENDED_NAMESPACE)
                .put(&lane_wait_key(lane), toml::Value::try_from(&row).unwrap())
        })
        .unwrap();
}

// `wait probe --lane <id>` (the `wait` command's lane target) with the lane's drive mounted makes
// the lanes evaluate the lane again; with it missing it only notes what it found and the next
// check on the lane's row.
#[gpui::test]
async fn a_lane_probe_reevaluates_the_lane_only_once_its_drive_is_mounted(cx: &mut TestAppContext) {
    setup(cx);
    let root = TempDir::new().unwrap();
    let mount = root.path().join("drive");
    std::fs::create_dir_all(mount.join("mount-1")).unwrap();
    let state = writer(&root);
    let lane = LaneId::new("mount", 1);
    put_lane_row(&state, &lane, "drive 'build' is not mounted");
    let sources = FakeSources::new();
    sources.drives.borrow_mut().push(drive(&mount));
    sources
        .lane_locations
        .borrow_mut()
        .push(("target".to_string(), mount.join("mount-1")));
    *sources.writer.borrow_mut() = Some(state.clone());
    let bench = Bench::new();
    let handler = handler(&sources, bench.log(), cx);
    cx.update(|cx| crate::env::install(handler.clone(), cx));

    let target = ProbeTarget::Lane(lane.to_string());
    let probing = cx.update(|cx| EngineWaits.recheck(PROJECT, &target, Asked::Command, cx));
    probing.unwrap().await;
    assert!(sources.reevaluated.borrow().is_empty());
    let row = lane_row(&state, &lane).unwrap();
    assert!(
        row.reading
            .as_deref()
            .is_some_and(|text| text.contains("drive build not mounted")),
        "{row:?}"
    );
    assert_eq!(
        row.next_check,
        Some(rfc3339(base() + Duration::seconds(30)))
    );
    assert_eq!(row.tries, 1);
    assert_eq!(
        *sources.preflights.borrow(),
        vec![PreflightScope::Lane(lane.clone())]
    );
    let status = cx.update(|cx| EngineWaits.status(PROJECT, &target, cx));
    assert!(
        status.starts_with("Lane mount-1 still waits on the environment: "),
        "{status}"
    );

    sources.mounts.mount(&mount, 7, Some("BUILD"));
    let probing = cx.update(|cx| EngineWaits.recheck(PROJECT, &target, Asked::Command, cx));
    probing.unwrap().await;
    assert_eq!(*sources.reevaluated.borrow(), vec!["mount-1".to_string()]);
    let status = cx.update(|cx| EngineWaits.status(PROJECT, &target, cx));
    assert_eq!(
        status,
        "Lane mount-1 passed its probe; the lanes evaluate it again."
    );

    // The profile's lane preflight still refusing keeps the lane waiting.
    *sources.preflight.borrow_mut() = Err(vec![Problem {
        requirement: "free".to_string(),
        message: "drive 'build' has 0 GB free; floor is 1 GB".to_string(),
        hint: None,
    }]);
    let probing = cx.update(|cx| EngineWaits.recheck(PROJECT, &target, Asked::Command, cx));
    probing.unwrap().await;
    assert_eq!(sources.reevaluated.borrow().len(), 1);
}

/// Records `lane` in the lanes' state as waiting with `reason`.
pub(crate) fn waiting(writer: &StateWriter, lane: &LaneId, reason: &WaitReason) {
    let mut record =
        bongos_lanes_model::LaneRecord::new(lane, bongos_lanes_model::LaneState::Waiting);
    record.reason = Some(reason.clone());
    writer
        .transact(|tx| bongos_lanes::put_lane(tx, &record))
        .unwrap();
}

/// The lanes' wait handler over `state`, whose clock gives `t1`, `t2`, ...
pub(crate) fn lane_waits(state: &Arc<StateWriter>) -> EnvironmentWaits {
    let writer = state.clone();
    let ticks = Rc::new(Cell::new(0));
    EnvironmentWaits::new(Box::new(move |_| {
        ticks.set(ticks.get() + 1);
        Some(RowPlace {
            writer: writer.clone(),
            now: format!("t{}", ticks.get()),
            project: PROJECT.to_string(),
        })
    }))
}

// A lane whose disk is below its floor runs its `cleanup` hook at each check before the lanes
// check it again; after three it is marked for a person and runs none, though it is still
// rechecked. The tries are the row's, so a restarted writer goes on counting.
#[gpui::test]
async fn a_lane_below_its_floor_runs_its_cleanup_hook_then_asks(cx: &mut TestAppContext) {
    setup(cx);
    let root = TempDir::new().unwrap();
    let place = root.path().join("disk-1");
    std::fs::create_dir_all(&place).unwrap();
    let state = writer(&root);
    let lane = LaneId::new("disk", 1);
    let sources = FakeSources::new();
    sources.free.set(Some(500));
    sources
        .lane_locations
        .borrow_mut()
        .push(("target".to_string(), place.clone()));
    sources.floors.borrow_mut().push(ProfileFloor {
        name: "disk-1:target".to_string(),
        path: place.clone(),
        floor_bytes: GB,
        from: "project profile Desk: lane disk-1 target".to_string(),
    });
    *sources.writer.borrow_mut() = Some(state.clone());
    let bench = Bench::new();
    let handler = handler(&sources, bench.log(), cx);
    cx.update(|cx| crate::env::install(handler.clone(), cx));
    let reason = WaitReason::Environment("lane disk-1 target has 0 GB free; floor is 1 GB".into());
    let recheck = LaneWaitAction::RecheckAfter(StdDuration::from_secs(30));
    waiting(&state, &lane, &reason);

    let first = lane_waits(&state);
    for tries in 1..=2 {
        let answer = cx.update(|cx| first.on_wait(&lane, &reason, cx));
        assert_eq!(answer.await, recheck);
        assert_eq!(sources.cleanups.borrow().len(), tries);
        let row = lane_row(&state, &lane).unwrap();
        assert_eq!((row.tries, row.ask.as_ref()), (tries as u32, None));
        cx.executor().advance_clock(StdDuration::from_secs(30));
    }

    // The writer restarts: the row has the tries.
    let restarted = lane_waits(&state);
    let answer = cx.update(|cx| restarted.on_wait(&lane, &reason, cx));
    assert_eq!(answer.await, recheck);
    assert_eq!(sources.cleanups.borrow().len(), 3);
    let row = lane_row(&state, &lane).unwrap();
    let asked = format!(
        "disk below floor on {}: 500 B free, floor 1 GB; cleanup ran 3 times",
        place.display()
    );
    assert_eq!((row.tries, row.ask.as_deref()), (3, Some(asked.as_str())));

    cx.executor().advance_clock(StdDuration::from_secs(30));
    let answer = cx.update(|cx| restarted.on_wait(&lane, &reason, cx));
    assert_eq!(answer.await, recheck);
    assert_eq!(sources.cleanups.borrow().len(), 3);
    assert_eq!(
        lane_row(&state, &lane).unwrap().ask.as_deref(),
        Some(asked.as_str())
    );
}

// A lane whose binding has no `cleanup` hook is marked for a person after its first check.
#[gpui::test]
async fn a_lane_with_no_cleanup_hook_asks_after_one_check(cx: &mut TestAppContext) {
    setup(cx);
    let root = TempDir::new().unwrap();
    let place = root.path().join("mount-1");
    std::fs::create_dir_all(&place).unwrap();
    let state = writer(&root);
    let lane = LaneId::new("mount", 1);
    let sources = FakeSources::new();
    sources.free.set(Some(500));
    *sources.cleanup.borrow_mut() = Some(HookOutcome::NotDeclared);
    sources
        .lane_locations
        .borrow_mut()
        .push(("target".to_string(), place.clone()));
    sources.floors.borrow_mut().push(ProfileFloor {
        name: "mount-1:target".to_string(),
        path: place.clone(),
        floor_bytes: GB,
        from: "project profile Desk: lane mount-1 target".to_string(),
    });
    *sources.writer.borrow_mut() = Some(state.clone());
    let bench = Bench::new();
    let handler = handler(&sources, bench.log(), cx);
    cx.update(|cx| crate::env::install(handler.clone(), cx));
    let waits = lane_waits(&state);
    let reason = WaitReason::Environment("lane mount-1 target is below its floor".into());
    waiting(&state, &lane, &reason);
    let answer = cx.update(|cx| waits.on_wait(&lane, &reason, cx));
    assert_eq!(
        answer.await,
        LaneWaitAction::RecheckAfter(StdDuration::from_secs(30))
    );
    let row = lane_row(&state, &lane).unwrap();
    assert!(
        row.ask
            .as_deref()
            .is_some_and(|text| text.ends_with("; no cleanup hook to run")),
        "{row:?}"
    );
}

// A recheck of a usage wait that probed, through the engine's probe (`UsageWaits::recheck`),
// records the probe (`UsageProbe`) in the run's log and clears the wait; the probe's call is one
// turn of JSON on the runner's model with the CLI's extra arguments.
#[gpui::test]
async fn a_usage_recheck_that_probed_records_the_probe(cx: &mut TestAppContext) {
    use crate::usage_waits::{
        LimitFiles, ProbeResult, UsageCoordinator, UsageProber, UsageWaits, probe_args,
    };
    struct PassingProber(Cell<u32>);
    impl UsageProber for PassingProber {
        fn probe(&self, _runner: &str, _cx: &mut App) -> Task<ProbeResult> {
            self.0.set(self.0.get() + 1);
            Task::ready(ProbeResult {
                ok: true,
                cost_usd: 0.02,
            })
        }
    }
    setup(cx);
    let bench = Bench::new();
    let clock = Rc::new(Cell::new(base()));
    let now = clock.clone();
    let prober = Rc::new(PassingProber(Cell::new(0)));
    let coordinator = UsageCoordinator::new(
        LimitFiles::new(bench.temp.path().join("data/unattended")),
        prober.clone(),
        Rc::new(move || now.get()),
    );
    let reset = base() + Duration::minutes(20);
    bench
        .runtime
        .borrow_mut()
        .runner_mut()
        .limit("work", 1, Some(&rfc3339(reset)));
    bench.add(1, AGENT);
    for _ in 0..4 {
        let mut runtime = bench.runtime.borrow_mut();
        runtime.tick();
        runtime.record_env_waits(
            &|due: &WaitDue<'_>| coordinator.wait_for(due),
            &rfc3339(base()),
        );
    }
    let wait = bench.wait(1, &work());
    assert_eq!(wait.reason, FailureReason::UsageLimit);

    let waits = UsageWaits::with_log(coordinator.clone(), bench.log());
    clock.set(base() + Duration::hours(1));
    let checking = cx.update(|cx| waits.recheck(&run_id(1), &work(), &wait, cx));
    assert_eq!(checking.await, Recheck::Clear);
    assert_eq!(prober.0.get(), 1);
    assert!(bench.events(1).iter().any(|event| matches!(
        event,
        Event::UsageProbe { ok: true, cost_usd } if (*cost_usd - 0.02).abs() < f64::EPSILON
    )));
    assert_eq!(
        probe_args("claude-sonnet-5-5", &["--verbose".to_string()]),
        [
            "-p",
            "--max-turns",
            "1",
            "--output-format",
            "json",
            "--model",
            "claude-sonnet-5-5",
            "--tools",
            "",
            "--verbose",
            "Reply with ok"
        ]
    );
}

// The mount table's lines read as their mount point (escapes decoded), device and label.
#[gpui::test]
fn mountinfo_lines_read_as_their_mount_device_and_label(_cx: &mut TestAppContext) {
    use bongos_project_profile::machine_facts::{device_number, parse_mountinfo};
    let text = "36 1 8:17 / /mnt/build\\040drive rw,relatime shared:1 - ext4 /dev/sdb1 rw,label=BUILD\n\
                37 1 0:52 / /run/user rw - tmpfs tmpfs rw\n\
                not a mount line\n";
    let entries = parse_mountinfo(text);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].mount, PathBuf::from("/mnt/build drive"));
    assert_eq!(entries[0].device, device_number(8, 17));
    assert_eq!(entries[0].source, "/dev/sdb1");
    assert_eq!(entries[0].label.as_deref(), Some("BUILD"));
    assert_eq!(entries[1].label, None);
    assert_eq!(device_number(8, 17), 8 * 256 + 17);
}

// A process whose participant does not run the project's timers (not its writer, or drained)
// runs no cleanup: a run's recheck says so and records no try, and a lane's check takes its try
// back and never says a cleanup ran.
#[gpui::test]
async fn no_cleanup_runs_where_the_timers_of_the_project_do_not(cx: &mut TestAppContext) {
    setup(cx);
    let root = TempDir::new().unwrap();
    let place = root.path().join("disk-1");
    std::fs::create_dir_all(&place).unwrap();
    let state = writer(&root);
    let bench = Bench::new();
    let sources = FakeSources::new();
    sources.free.set(Some(500));
    sources
        .lane_locations
        .borrow_mut()
        .push(("target".to_string(), place.clone()));
    sources.floors.borrow_mut().push(ProfileFloor {
        name: "disk-1:target".to_string(),
        path: place,
        floor_bytes: GB,
        from: "project profile Desk: lane disk-1 target".to_string(),
    });
    *sources.writer.borrow_mut() = Some(state.clone());
    let handler = handler(&sources, bench.log(), cx);
    cx.update(|cx| crate::env::install(handler.clone(), cx));
    // Registered, but this process never started the project's timers.
    let participant = UnattendedParticipant::new(Rc::new(EngineWaits), StdDuration::from_secs(30));
    cx.update(|cx| crate::register_participant(participant.clone(), cx));

    bench
        .runtime
        .borrow_mut()
        .runner_mut()
        .fail_as("build", 1, FailureReason::DiskBelowFloor);
    bench.add(1, PROGRAM);
    bench.settle(&handler, base());
    let found = recheck(&handler, &bench, 1, &build(), cx).await;
    assert!(
        matches!(&found, Recheck::Still(text) if text.contains("no cleanup ran")),
        "{found:?}"
    );
    assert!(sources.cleanups.borrow().is_empty());
    assert!(bench.cleanup_events(1).is_empty());

    let lane = LaneId::new("disk", 1);
    let reason = WaitReason::Environment("lane disk-1 target is below its floor".into());
    waiting(&state, &lane, &reason);
    let waits = lane_waits(&state);
    for _ in 0..4 {
        let answer = cx.update(|cx| waits.on_wait(&lane, &reason, cx));
        answer.await;
        let row = lane_row(&state, &lane).unwrap();
        assert_eq!((row.tries, row.ask.as_ref()), (0, None), "{row:?}");
        assert!(
            row.reading
                .as_deref()
                .is_some_and(|text| text.contains("no cleanup ran")),
            "{row:?}"
        );
        cx.executor().advance_clock(StdDuration::from_secs(30));
    }
    assert!(sources.cleanups.borrow().is_empty());
}

// An environment alert about a location reads its mounts and floor now; one about a lane or a
// run is rechecked through the participant, as `wait: probe now` is, and with none running here
// it is refused.
#[gpui::test]
async fn an_environment_alert_reads_a_location_and_rechecks_a_lane_or_run(cx: &mut TestAppContext) {
    use crate::env::{AlertTarget, EnvAlert};
    setup(cx);
    let root = TempDir::new().unwrap();
    let place = root.path().join("cache");
    std::fs::create_dir_all(&place).unwrap();
    let state = writer(&root);
    let sources = FakeSources::new();
    sources.floors.borrow_mut().push(ProfileFloor {
        name: "cache".to_string(),
        path: place.clone(),
        floor_bytes: GB,
        from: "project profile Desk: cache".to_string(),
    });
    *sources.writer.borrow_mut() = Some(state.clone());
    let bench = Bench::new();
    let handler = handler(&sources, bench.log(), cx);
    let alert = |target: AlertTarget| EnvAlert {
        target,
        reason: FailureReason::DiskBelowFloor,
    };

    let fine =
        cx.update(|cx| handler.alert(PROJECT, alert(AlertTarget::Location(place.clone())), cx));
    assert_eq!(
        fine.await.unwrap(),
        format!("{} is fine (disk below floor)", place.display())
    );
    sources.free.set(Some(500));
    let low =
        cx.update(|cx| handler.alert(PROJECT, alert(AlertTarget::Location(place.clone())), cx));
    assert_eq!(
        low.await.unwrap(),
        format!(
            "disk below floor on {}: 500 B free, floor 1 GB",
            place.display()
        )
    );

    let refused = cx.update(|cx| handler.alert(PROJECT, alert(AlertTarget::Run(run_id(1))), cx));
    assert!(refused.await.is_err(), "no participant runs here");

    cx.update(|cx| crate::env::install(handler.clone(), cx));
    let participant = UnattendedParticipant::new(Rc::new(EngineWaits), StdDuration::from_secs(30));
    cx.update(|cx| {
        crate::register_participant(participant.clone(), cx);
        participant.started(PROJECT, cx);
    });
    let lane = LaneId::new("disk", 1);
    let probed =
        cx.update(|cx| handler.alert(PROJECT, alert(AlertTarget::Lane(lane.to_string())), cx));
    assert_eq!(
        probed.await.unwrap(),
        "Lane disk-1 passed its probe; the lanes evaluate it again."
    );
    assert_eq!(*sources.reevaluated.borrow(), vec!["disk-1".to_string()]);
    assert_eq!(
        *sources.preflights.borrow(),
        vec![PreflightScope::Lane(lane)]
    );
}
