//! The snapshot writer and the supervision participant, with the real watcher host passing over
//! what the writer leaves, and a fake spawner, fake processes and an injected clock.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bongos_engine_host::{HOST_FILE, HostInfo, HostMode, Moving};
use bongos_supervision_model::alert::AlertLine;
use bongos_supervision_model::host_exit::{self, Decision};
use bongos_supervision_model::pass::{Inputs, Thresholds};
use bongos_supervision_model::snapshot::{
    Lane, LaneState, Lifecycle, Node, Snapshot, Timestamp, UncountedWait, Writer,
};
use bongos_supervision_model::watchers::{Target, To};
use bongos_workflow_model::record::{LaneRef, RUN_SCHEMA, RunSubject, RunToml, StartedBy};
use gpui::{App, BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::SupervisionSettings;
use crate::watch::snapshot_writer::{
    HostAction, HostSpawner, Liveness, Observed, ObservedRun, RESTART_LIMIT_KEY, RESTARTED_KEY,
    SnapshotWriter, WriterConfig, WriterIdentity, WriterSeams,
};
use crate::watch::supervision_participant::{SnapshotSource, SupervisionParticipant};
use crate::watch::watcher_host::{
    DefinitionReader, HostConfig, HostPaths, HostRecord, Probe, Seams, WatcherHost,
};
use crate::watch::watcher_scripts::{ScriptJob, ScriptRunner};

/// A fixed point in time; nothing here reads a clock of its own.
const T0: Timestamp = 1_800_000_000_000;
const MINUTE: Timestamp = 60_000;
const HOST_PID: u32 = 4242;
const HOST_START: u64 = 7;
const NEXT_WRITER_PID: u32 = 200;
const NEXT_WRITER_START: u64 = 9;

type Alive = Arc<Mutex<BTreeSet<(u32, Option<u64>)>>>;
type Spawns = Arc<Mutex<Vec<String>>>;

struct FakeSpawner(Spawns);

impl HostSpawner for FakeSpawner {
    fn spawn(&self, project_id: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(project_id.to_string());
        Ok(())
    }
}

struct FakeLiveness(Alive);

impl Liveness for FakeLiveness {
    fn alive(&self, pid: u32, start_time: Option<u64>) -> bool {
        self.0.lock().unwrap().contains(&(pid, start_time))
    }
}

struct NoDefinitions;

impl DefinitionReader for NoDefinitions {
    fn watcher_files(&mut self) -> Result<BTreeMap<String, String>, String> {
        Ok(BTreeMap::new())
    }
}

struct FakeProbe(Rc<Cell<bool>>);

impl Probe for FakeProbe {
    fn writer_alive(&self, _writer: &Writer) -> bool {
        self.0.get()
    }

    fn inputs(&self, _snapshot: &Snapshot) -> Inputs {
        Inputs::default()
    }
}

struct NoScripts;

impl ScriptRunner for NoScripts {
    fn run(&mut self, _job: &ScriptJob) -> Result<serde_json::Value, String> {
        Err("no script runs in this test".to_string())
    }
}

struct Fixture {
    _dir: TempDir,
    state: PathBuf,
    paths: HostPaths,
    alive: Alive,
    spawns: Spawns,
    /// What the watcher host's probe says of the snapshot's writer.
    writer_alive: Rc<Cell<bool>>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let state = dir.path().join("state");
        Self {
            paths: HostPaths::new(&state),
            state,
            _dir: dir,
            alive: Alive::default(),
            spawns: Spawns::default(),
            writer_alive: Rc::new(Cell::new(true)),
        }
    }

    fn seams(&self) -> WriterSeams {
        WriterSeams {
            spawner: Box::new(FakeSpawner(self.spawns.clone())),
            liveness: Box::new(FakeLiveness(self.alive.clone())),
        }
    }

    fn writer_as(&self, pid: u32, start_time: i64, mode: &str) -> SnapshotWriter {
        SnapshotWriter::new(
            &self.state,
            WriterConfig {
                project_id: "project-1".to_string(),
                identity: WriterIdentity {
                    pid,
                    start_time,
                    mode: mode.to_string(),
                },
                host_restarts_per_hour: 3,
                start_grace_ms: MINUTE,
            },
            self.seams(),
        )
    }

    fn window_writer(&self) -> SnapshotWriter {
        self.writer_as(100, 5, "window")
    }

    fn spawn_count(&self) -> usize {
        self.spawns.lock().unwrap().len()
    }

    fn set_alive(&self, pid: u32, start_time: Option<u64>, alive: bool) {
        let mut set = self.alive.lock().unwrap();
        if alive {
            set.insert((pid, start_time));
        } else {
            set.remove(&(pid, start_time));
        }
    }

    /// The watcher host process the fake spawner stood for, now running.
    fn start_host(&self) -> WatcherHost {
        let host = WatcherHost::start(
            self.paths.clone(),
            HostConfig {
                thresholds: Thresholds::default(),
                script_timeout: Duration::from_secs(20),
                pid: HOST_PID,
                start_time: HOST_START,
                bongos_version: "0.0.0-test".to_string(),
            },
            Seams {
                reader: Box::new(NoDefinitions),
                probe: Box::new(FakeProbe(self.writer_alive.clone())),
                scripts: Box::new(NoScripts),
                notify: Box::new(|_, _| {}),
            },
        )
        .expect("the watcher host starts");
        self.set_alive(HOST_PID, Some(HOST_START), true);
        host
    }

    /// `host.json` of a watcher host, written as a running host writes it.
    fn record_host(&self, last_pass: Timestamp) {
        std::fs::create_dir_all(&self.paths.dir).unwrap();
        let record = HostRecord {
            pid: HOST_PID,
            start_time: HOST_START,
            last_pass: Some(last_pass),
            bongos_version: "0.0.0-test".to_string(),
        };
        std::fs::write(
            self.paths.host_json(),
            serde_json::to_string(&record).unwrap(),
        )
        .unwrap();
    }

    /// The project's `state/host.json` with the writer moving to the next writer.
    fn record_moving(&self) {
        let info = HostInfo {
            pid: 100,
            start_time: Some(5),
            socket: None,
            bongos_version: "0.0.0-test".to_string(),
            mode: HostMode::Window,
            started: chrono::DateTime::from_timestamp_millis(T0).unwrap(),
            moving: Some(Moving {
                to_pid: NEXT_WRITER_PID,
                to_start_time: Some(NEXT_WRITER_START),
            }),
        };
        std::fs::create_dir_all(&self.state).unwrap();
        std::fs::write(
            self.state.join(HOST_FILE),
            serde_json::to_vec(&info).unwrap(),
        )
        .unwrap();
        self.set_alive(NEXT_WRITER_PID, Some(NEXT_WRITER_START), true);
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot::from_json(&std::fs::read_to_string(self.paths.snapshot()).expect("a snapshot"))
            .expect("the snapshot parses")
    }

    fn alerts(&self) -> Vec<AlertLine> {
        std::fs::read_to_string(self.paths.alerts())
            .unwrap_or_default()
            .lines()
            .map(|line| AlertLine::from_json(line).expect("an alert line"))
            .collect()
    }

    fn host_record(&self) -> HostRecord {
        serde_json::from_str(&std::fs::read_to_string(self.paths.host_json()).unwrap()).unwrap()
    }
}

pub(crate) fn definition(id: &str, test_mode: bool) -> RunToml {
    RunToml {
        schema: RUN_SCHEMA,
        id: id.to_string(),
        workflow: "build".to_string(),
        layer: "shipped".to_string(),
        subject: RunSubject::Task {
            id: "task-1".to_string(),
        },
        task_id: "task-1".to_string(),
        created: "2027-01-15T10:00:00Z".to_string(),
        started_by: StartedBy::TreeRun,
        parent: None,
        lane: Some(LaneRef {
            id: "lane-1".to_string(),
            kind: "ship".to_string(),
        }),
        unattended: None,
        origin: None,
        tree: None,
        definitions: None,
        env: Vec::new(),
        lane_dirs: Default::default(),
        todo: None,
        repos: Vec::new(),
        inputs: Vec::new(),
        attempts: Vec::new(),
        test_mode,
        pass_limits: Vec::new(),
        node_tiers: Vec::new(),
    }
}

/// One running run whose node is alive.
fn live_run() -> Observed {
    Observed {
        runs: vec![ObservedRun {
            definition: definition("run-1", false),
            lifecycle: Lifecycle::Running,
            attention: Default::default(),
            failure: None,
            failed_at: None,
            attention_since: None,
            started_at: None,
            progress_at: None,
            last_event_at: None,
            checked: false,
            time_limit_at: None,
            overrun_dismissed: false,
            nodes: vec![Node {
                key: "compile".to_string(),
                attempt: Some(1),
                pid: Some(300),
                start_time: Some(11),
                last_output_at: Some(T0),
                ..Node::default()
            }],
        }],
        ..Observed::default()
    }
}

/// One running run whose node lost its process.
fn run_with_dead_node() -> Observed {
    let mut observed = live_run();
    observed.runs[0].nodes[0].process_gone = true;
    observed
}

fn done(mut observed: Observed) -> Observed {
    for run in &mut observed.runs {
        run.lifecycle = Lifecycle::Done;
    }
    observed
}

fn keys(alerts: &[AlertLine]) -> Vec<String> {
    alerts.iter().map(|line| line.key.clone()).collect()
}

#[test]
fn the_overrun_fields_reach_the_snapshot() {
    let fixture = Fixture::new();
    let mut writer = fixture.window_writer();
    let mut observed = live_run();
    {
        let run = &mut observed.runs[0];
        run.progress_at = Some(T0 - 5);
        run.last_event_at = Some(T0 - 2);
        run.checked = true;
        run.time_limit_at = Some(T0 + 9);
        run.overrun_dismissed = true;
        run.nodes[0].uncounted_wait = Some(UncountedWait {
            reason: "usage".into(),
            count: Some(3),
            bound: Some(12),
        });
    }
    writer.start(&observed, T0).unwrap();
    let run = &fixture.snapshot().runs[0];
    assert_eq!(run.progress_at, Some(T0 - 5));
    assert_eq!(run.last_event_at, Some(T0 - 2));
    assert!(run.checked && run.overrun_dismissed);
    assert_eq!(run.time_limit_at, Some(T0 + 9));
    assert!(!run.started_by.is_empty());
    assert_eq!(
        run.nodes[0].uncounted_wait.as_ref().and_then(|w| w.bound),
        Some(12)
    );
}

#[test]
fn closing_every_window_leaves_the_host_running_with_its_alerts_logged() {
    let fixture = Fixture::new();
    let mut writer = fixture.window_writer();
    let observed = run_with_dead_node();
    assert_eq!(writer.start(&observed, T0).unwrap(), HostAction::Started);
    let mut host = fixture.start_host();
    assert_eq!(host.pass(T0).unwrap().decision, Decision::Stay);

    // The last window hands the writer to an engine host and closes.
    fixture.record_moving();
    let drained = writer.drain(&observed, T0 + MINUTE).unwrap();
    assert!(drained.live);
    let handover = drained.handover.expect("the handover mark");
    assert_eq!(handover.to_pid, NEXT_WRITER_PID);
    assert!(handover.to_alive);
    drop(writer);
    fixture.writer_alive.set(false);

    for minute in 1..=5 {
        let report = host.pass(T0 + minute * MINUTE).unwrap();
        assert_eq!(report.decision, Decision::Stay, "minute {minute}");
    }
    let alerts = fixture.alerts();
    assert!(
        alerts
            .iter()
            .any(|line| line.key.starts_with("dead:run:") && line.to == To::Person),
        "the alert raised after the windows closed is in the log: {:?}",
        keys(&alerts)
    );
    assert!(
        !keys(&alerts).contains(&"dead:writer".to_string()),
        "a writer moving to a live process is not dead"
    );
    assert_eq!(fixture.spawn_count(), 1, "the host was never stopped");
    assert_eq!(fixture.host_record().pid, HOST_PID);
}

#[test]
fn a_handover_keeps_the_same_host_when_the_old_writer_exits_first() {
    let fixture = Fixture::new();
    let mut old = fixture.window_writer();
    old.start(&live_run(), T0).unwrap();
    let mut host = fixture.start_host();
    host.pass(T0).unwrap();

    // The work finished; the writer moves and its process exits before the next one writes.
    fixture.record_moving();
    let drained = old.drain(&done(live_run()), T0 + MINUTE).unwrap();
    assert!(!drained.live);
    drop(old);
    fixture.writer_alive.set(false);
    let at = T0 + 2 * MINUTE;
    let timeout = Thresholds::default().handover_timeout_seconds;
    let linger = Thresholds::default().linger_minutes;
    assert_eq!(
        host_exit::decide(Some(&drained), false, at, linger, timeout),
        Decision::Stay
    );
    let unmarked = Snapshot {
        handover: None,
        ..drained
    };
    assert_eq!(
        host_exit::decide(Some(&unmarked), false, at, linger, timeout),
        Decision::Exit,
        "without the mark the host would leave"
    );
    assert_eq!(host.pass(at).unwrap().decision, Decision::Stay);

    let mut next = fixture.writer_as(NEXT_WRITER_PID, NEXT_WRITER_START as i64, "host");
    fixture.writer_alive.set(true);
    assert_eq!(
        next.start(&live_run(), T0 + 3 * MINUTE).unwrap(),
        HostAction::Adopted
    );
    assert_eq!(host.pass(T0 + 3 * MINUTE).unwrap().decision, Decision::Stay);
    assert_eq!(fixture.spawn_count(), 1, "the same watcher host");
    assert_eq!(fixture.host_record().pid, HOST_PID);
    assert_eq!(fixture.snapshot().writer.pid, NEXT_WRITER_PID);
    assert_eq!(fixture.snapshot().handover, None);
}

#[test]
fn a_clean_quit_lets_the_host_leave_after_the_linger() {
    let fixture = Fixture::new();
    let mut writer = fixture.window_writer();
    writer.start(&live_run(), T0).unwrap();
    let mut host = fixture.start_host();
    host.pass(T0).unwrap();
    writer.quit(&live_run(), T0 + MINUTE).unwrap();
    assert!(!fixture.snapshot().live);
    let linger = Thresholds::default().linger_minutes as Timestamp;
    let before = host.pass(T0 + MINUTE + (linger - 1) * MINUTE).unwrap();
    assert_eq!(before.decision, Decision::Stay);
    let after = host.pass(T0 + MINUTE + linger * MINUTE).unwrap();
    assert_eq!(after.decision, Decision::Exit);
}

#[test]
fn a_killed_writer_leaves_the_host_running_and_reporting_dead_process() {
    let fixture = Fixture::new();
    let mut writer = fixture.window_writer();
    writer.start(&live_run(), T0).unwrap();
    writer.tick(&live_run(), T0 + MINUTE).unwrap();
    let mut host = fixture.start_host();
    // Killed: no last snapshot, `live: true` stays.
    drop(writer);
    fixture.writer_alive.set(false);
    for minute in 1..=10 {
        let report = host.pass(T0 + minute * MINUTE).unwrap();
        assert_eq!(report.decision, Decision::Stay, "minute {minute}");
    }
    let alerts = fixture.alerts();
    assert!(
        alerts
            .iter()
            .any(|line| line.watcher == "dead-process" && line.key == "dead:writer"),
        "dead-process reports the writer: {:?}",
        keys(&alerts)
    );
}

#[test]
fn a_live_host_is_adopted_and_a_dead_record_is_not() {
    let fixture = Fixture::new();
    fixture.record_host(T0);
    fixture.set_alive(HOST_PID, Some(HOST_START), true);
    let mut writer = fixture.window_writer();
    assert_eq!(writer.start(&live_run(), T0).unwrap(), HostAction::Adopted);
    assert_eq!(fixture.spawn_count(), 0);

    // The same pid with another start time is another process.
    let other = Fixture::new();
    other.record_host(T0);
    other.set_alive(HOST_PID, Some(HOST_START + 1), true);
    let mut writer = other.window_writer();
    assert_eq!(writer.start(&live_run(), T0).unwrap(), HostAction::Started);
    assert_eq!(other.spawn_count(), 1);
    assert!(
        other.alerts().is_empty(),
        "a first start raises no restart alert"
    );
}

#[test]
fn first_use_with_nothing_live_starts_no_host() {
    let fixture = Fixture::new();
    let mut writer = fixture.window_writer();
    let idle = Observed {
        lanes: vec![Lane {
            id: "lane-1".to_string(),
            state: LaneState::Idle,
            ..Lane::default()
        }],
        ..Observed::default()
    };
    assert_eq!(writer.start(&idle, T0).unwrap(), HostAction::Idle);
    assert_eq!(writer.tick(&idle, T0 + MINUTE).unwrap(), HostAction::Idle);
    assert_eq!(fixture.spawn_count(), 0);
    assert!(!fixture.snapshot().live);

    // A lane that starts running is live work: the host is started, with no alert.
    let running = Observed {
        lanes: vec![Lane {
            state: LaneState::Running,
            ..idle.lanes[0].clone()
        }],
        ..Observed::default()
    };
    assert_eq!(
        writer.tick(&running, T0 + 2 * MINUTE).unwrap(),
        HostAction::Started
    );
    assert_eq!(fixture.spawn_count(), 1);
    assert!(fixture.snapshot().live);
    assert!(fixture.alerts().is_empty());
}

#[test]
fn a_dead_host_is_restarted_three_times_an_hour_then_one_alert() {
    let fixture = Fixture::new();
    let mut writer = fixture.window_writer();
    let observed = live_run();
    assert_eq!(writer.start(&observed, T0).unwrap(), HostAction::Started);
    let mut now = T0;
    let up = |now: Timestamp, writer: &mut SnapshotWriter| {
        fixture.record_host(now);
        fixture.set_alive(HOST_PID, Some(HOST_START), true);
        assert_eq!(writer.tick(&observed, now).unwrap(), HostAction::Adopted);
        fixture.set_alive(HOST_PID, Some(HOST_START), false);
    };
    for restart in 1..=3 {
        now += MINUTE;
        up(now, &mut writer);
        now += MINUTE;
        assert_eq!(
            writer.tick(&observed, now).unwrap(),
            HostAction::Restarted,
            "restart {restart}"
        );
    }
    now += MINUTE;
    up(now, &mut writer);
    for _ in 0..3 {
        now += MINUTE;
        assert_eq!(writer.tick(&observed, now).unwrap(), HostAction::Bounded);
    }
    assert_eq!(
        fixture.spawn_count(),
        4,
        "the first start and three restarts"
    );
    let alerts = fixture.alerts();
    assert_eq!(
        keys(&alerts),
        vec![
            RESTARTED_KEY,
            RESTARTED_KEY,
            RESTARTED_KEY,
            RESTART_LIMIT_KEY
        ]
    );
    assert!(
        alerts
            .iter()
            .all(|line| line.to == To::Person && line.target == Target::Project)
    );
    assert_eq!(alerts[0].text, "watcher host restarted");
    let seqs: Vec<u64> = alerts.iter().map(|line| line.seq).collect();
    assert_eq!(seqs, vec![1, 2, 3, 4]);

    // An hour after the first restart one is allowed again.
    let first_restart = T0 + 2 * MINUTE;
    assert_eq!(
        writer.tick(&observed, first_restart + 60 * MINUTE).unwrap(),
        HostAction::Restarted
    );
    assert_eq!(fixture.spawn_count(), 5);
}

#[test]
fn the_snapshot_is_written_atomically_and_old_or_new_is_readable() {
    let fixture = Fixture::new();
    let mut writer = fixture.window_writer();
    writer.start(&live_run(), T0).unwrap();
    let first = fixture.snapshot();
    // A writer killed in the middle of a write leaves its temporary file; the snapshot is the
    // old one, whole.
    let temporary = fixture.paths.dir.join(".snapshot.json.tmp");
    std::fs::write(&temporary, "{\"schema\": \"watch-snap").unwrap();
    assert_eq!(fixture.snapshot(), first);
    writer.tick(&live_run(), T0 + MINUTE).unwrap();
    assert_eq!(fixture.snapshot().at, T0 + MINUTE);
    let names: Vec<String> = std::fs::read_dir(&fixture.paths.dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        names.iter().all(|name| !name.contains(".tmp-")),
        "no temporary file of the writer is left: {names:?}"
    );
}

#[test]
fn the_snapshot_takes_identity_and_test_mode_from_the_run_definition() {
    let fixture = Fixture::new();
    let mut writer = fixture.window_writer();
    let mut observed = live_run();
    observed.runs.push(ObservedRun {
        definition: definition("run-2", true),
        ..observed.runs[0].clone()
    });
    writer.start(&observed, T0).unwrap();
    let snapshot = fixture.snapshot();
    assert_eq!(snapshot.writer.pid, 100);
    assert_eq!(snapshot.writer.mode, "window");
    let runs: Vec<(String, String, String, bool)> = snapshot
        .runs
        .iter()
        .map(|run| {
            (
                run.id.clone(),
                run.workflow.clone(),
                run.lane.clone(),
                run.test_mode,
            )
        })
        .collect();
    assert_eq!(
        runs,
        vec![
            ("run-1".into(), "build".into(), "lane-1".into(), false),
            ("run-2".into(), "build".into(), "lane-1".into(), true),
        ]
    );
    assert_eq!(snapshot.runs[0].nodes[0].attempt, Some(1));
}

// The participant.

struct FakeSource {
    state: PathBuf,
    observed: Rc<RefCell<Observed>>,
}

impl SnapshotSource for FakeSource {
    fn state_dir(&self, _project: &str, _cx: &App) -> Option<PathBuf> {
        Some(self.state.clone())
    }

    fn observe(&self, _project: &str, _cx: &App) -> Observed {
        self.observed.borrow().clone()
    }
}

fn participant(
    fixture: &Fixture,
    observed: Observed,
    clock: Arc<AtomicI64>,
    enabled: bool,
    cx: &mut TestAppContext,
) -> Rc<SupervisionParticipant> {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        SupervisionSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.supervision.get_or_insert_default().enabled = Some(enabled);
            });
        });
        let source = Rc::new(FakeSource {
            state: fixture.state.clone(),
            observed: Rc::new(RefCell::new(observed)),
        });
        let spawns = fixture.spawns.clone();
        let alive = fixture.alive.clone();
        SupervisionParticipant::with_seams(
            source,
            Box::new(move || WriterSeams {
                spawner: Box::new(FakeSpawner(spawns.clone())),
                liveness: Box::new(FakeLiveness(alive.clone())),
            }),
            Arc::new(move || clock.load(Ordering::SeqCst)),
        )
        .register(cx)
    })
}

fn interval(cx: &mut TestAppContext) -> Duration {
    cx.update(|cx| SupervisionSettings::get_global(cx).watch.interval)
}

#[gpui::test]
fn the_participant_writes_drains_resumes_and_quits(cx: &mut TestAppContext) {
    use bongos_engine_host::WriterParticipant as _;
    let fixture = Fixture::new();
    let clock = Arc::new(AtomicI64::new(T0));
    let participant = participant(&fixture, live_run(), clock.clone(), true, cx);
    cx.update(|cx| participant.started("project-1", cx));
    cx.run_until_parked();
    assert_eq!(fixture.snapshot().at, T0);
    assert!(fixture.snapshot().live);
    assert_eq!(fixture.spawn_count(), 1);

    let interval = interval(cx);
    clock.store(T0 + MINUTE, Ordering::SeqCst);
    cx.executor().advance_clock(interval);
    cx.run_until_parked();
    assert_eq!(fixture.snapshot().at, T0 + MINUTE, "the timer wrote again");

    fixture.record_moving();
    clock.store(T0 + 2 * MINUTE, Ordering::SeqCst);
    cx.update(|cx| participant.drain("project-1", cx)).detach();
    cx.run_until_parked();
    let snapshot = fixture.snapshot();
    assert!(snapshot.live);
    assert_eq!(
        snapshot.handover.map(|handover| handover.to_pid),
        Some(NEXT_WRITER_PID)
    );
    clock.store(T0 + 3 * MINUTE, Ordering::SeqCst);
    cx.executor().advance_clock(interval * 3);
    cx.run_until_parked();
    assert_eq!(fixture.snapshot().at, T0 + 2 * MINUTE, "drained: no timer");

    cx.update(|cx| participant.undrain("project-1", cx))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(fixture.snapshot().at, T0 + 3 * MINUTE);
    assert_eq!(fixture.snapshot().handover, None);

    clock.store(T0 + 4 * MINUTE, Ordering::SeqCst);
    cx.update(|cx| participant.quit_all(cx));
    let last = fixture.snapshot();
    assert_eq!(last.at, T0 + 4 * MINUTE);
    assert!(!last.live, "a clean quit leaves `live: false`");
}

#[gpui::test]
fn the_participant_does_nothing_while_supervision_is_off(cx: &mut TestAppContext) {
    use bongos_engine_host::WriterParticipant as _;
    let fixture = Fixture::new();
    let clock = Arc::new(AtomicI64::new(T0));
    let participant = participant(&fixture, live_run(), clock, false, cx);
    cx.update(|cx| participant.started("project-1", cx));
    cx.run_until_parked();
    let interval = interval(cx);
    cx.executor().advance_clock(interval * 3);
    cx.run_until_parked();
    cx.update(|cx| participant.drain("project-1", cx)).detach();
    cx.run_until_parked();
    cx.update(|cx| participant.undrain("project-1", cx))
        .unwrap();
    cx.update(|cx| participant.quit_all(cx));
    cx.run_until_parked();
    assert!(!fixture.paths.snapshot().exists(), "nothing written");
    assert!(!fixture.paths.dir.exists(), "not even the folder");
    assert_eq!(fixture.spawn_count(), 0, "no host started");
}

#[test]
fn a_timer_pass_after_a_drain_keeps_the_handover_mark() {
    let fixture = Fixture::new();
    let mut writer = fixture.window_writer();
    writer.start(&live_run(), T0).unwrap();
    fixture.record_moving();
    writer.drain(&live_run(), T0 + MINUTE).unwrap();
    assert_eq!(
        writer.tick(&live_run(), T0 + 2 * MINUTE).unwrap(),
        HostAction::Sealed
    );
    let snapshot = fixture.snapshot();
    assert_eq!(snapshot.at, T0 + MINUTE);
    assert_eq!(
        snapshot.handover.expect("the handover mark").to_pid,
        NEXT_WRITER_PID
    );
}

#[test]
fn a_timer_pass_after_a_quit_keeps_live_false() {
    let fixture = Fixture::new();
    let mut writer = fixture.window_writer();
    writer.start(&live_run(), T0).unwrap();
    writer.quit(&live_run(), T0 + MINUTE).unwrap();
    assert_eq!(
        writer.tick(&live_run(), T0 + 2 * MINUTE).unwrap(),
        HostAction::Sealed
    );
    let snapshot = fixture.snapshot();
    assert!(!snapshot.live);
    assert_eq!(snapshot.at, T0 + MINUTE);
}

#[test]
fn timer_passes_write_again_after_an_undrain() {
    let fixture = Fixture::new();
    let mut writer = fixture.window_writer();
    writer.start(&live_run(), T0).unwrap();
    fixture.record_moving();
    writer.drain(&live_run(), T0 + MINUTE).unwrap();
    writer.start(&live_run(), T0 + 2 * MINUTE).unwrap();
    assert_eq!(fixture.snapshot().handover, None);
    writer.tick(&live_run(), T0 + 3 * MINUTE).unwrap();
    assert_eq!(fixture.snapshot().at, T0 + 3 * MINUTE);
}

#[test]
fn a_stale_first_pass_after_a_drain_keeps_the_handover_mark() {
    let fixture = Fixture::new();
    let mut writer = fixture.window_writer();
    let epoch = writer.open();
    fixture.record_moving();
    writer.drain(&live_run(), T0 + MINUTE).unwrap();
    // The first pass of the stopped timer gets the lock only now.
    assert_eq!(
        writer
            .pass(epoch, true, &live_run(), T0 + 2 * MINUTE)
            .unwrap(),
        HostAction::Sealed
    );
    assert_eq!(
        writer
            .pass(epoch, false, &live_run(), T0 + 3 * MINUTE)
            .unwrap(),
        HostAction::Sealed
    );
    let snapshot = fixture.snapshot();
    assert_eq!(snapshot.at, T0 + MINUTE);
    assert_eq!(
        snapshot.handover.expect("the handover mark").to_pid,
        NEXT_WRITER_PID
    );
    assert_eq!(fixture.spawn_count(), 0);
}

#[test]
fn a_stale_first_pass_after_a_quit_keeps_live_false() {
    let fixture = Fixture::new();
    let mut writer = fixture.window_writer();
    let epoch = writer.open();
    writer.quit(&live_run(), T0 + MINUTE).unwrap();
    assert_eq!(
        writer
            .pass(epoch, true, &live_run(), T0 + 2 * MINUTE)
            .unwrap(),
        HostAction::Sealed
    );
    assert_eq!(
        writer.tick(&live_run(), T0 + 3 * MINUTE).unwrap(),
        HostAction::Sealed
    );
    let snapshot = fixture.snapshot();
    assert!(!snapshot.live);
    assert_eq!(snapshot.at, T0 + MINUTE);
    assert_eq!(fixture.spawn_count(), 0);
}

#[test]
fn a_pass_of_a_replaced_timer_writes_nothing() {
    let fixture = Fixture::new();
    let mut writer = fixture.window_writer();
    let old = writer.open();
    fixture.record_moving();
    writer.drain(&live_run(), T0 + MINUTE).unwrap();
    let new = writer.open();
    assert_eq!(
        writer
            .pass(new, true, &live_run(), T0 + 2 * MINUTE)
            .unwrap(),
        HostAction::Started
    );
    assert_eq!(
        writer
            .pass(old, true, &live_run(), T0 + 3 * MINUTE)
            .unwrap(),
        HostAction::Sealed
    );
    assert_eq!(fixture.snapshot().at, T0 + 2 * MINUTE);
    // A drain after the reopen still wins over the old timer's late pass.
    writer.drain(&live_run(), T0 + 4 * MINUTE).unwrap();
    assert_eq!(
        writer
            .pass(old, false, &live_run(), T0 + 5 * MINUTE)
            .unwrap(),
        HostAction::Sealed
    );
    assert_eq!(
        writer
            .pass(new, false, &live_run(), T0 + 5 * MINUTE)
            .unwrap(),
        HostAction::Sealed
    );
    let snapshot = fixture.snapshot();
    assert_eq!(snapshot.at, T0 + 4 * MINUTE);
    assert!(snapshot.handover.is_some());
}

#[test]
fn a_drain_overtaken_by_a_reopen_writes_nothing() {
    let fixture = Fixture::new();
    let mut writer = fixture.window_writer();
    writer.start(&live_run(), T0).unwrap();
    fixture.record_moving();
    let drain = writer.seal();
    let epoch = writer.open();
    assert_eq!(
        writer.drain_pass(drain, &live_run(), T0 + MINUTE).unwrap(),
        None
    );
    assert_eq!(fixture.snapshot().at, T0);
    writer
        .pass(epoch, true, &live_run(), T0 + 2 * MINUTE)
        .unwrap();
    let snapshot = fixture.snapshot();
    assert_eq!(snapshot.at, T0 + 2 * MINUTE);
    assert_eq!(snapshot.handover, None);
}

#[gpui::test]
fn a_drain_before_the_first_pass_keeps_the_handover_mark(cx: &mut TestAppContext) {
    use bongos_engine_host::WriterParticipant as _;
    let fixture = Fixture::new();
    let clock = Arc::new(AtomicI64::new(T0));
    let participant = participant(&fixture, live_run(), clock, true, cx);
    fixture.record_moving();
    cx.update(|cx| {
        participant.started("project-1", cx);
        participant.drain("project-1", cx).detach();
    });
    cx.run_until_parked();
    let interval = interval(cx);
    cx.executor().advance_clock(interval * 3);
    cx.run_until_parked();
    let snapshot = fixture.snapshot();
    assert_eq!(
        snapshot.handover.map(|handover| handover.to_pid),
        Some(NEXT_WRITER_PID)
    );
    assert_eq!(fixture.spawn_count(), 0, "no pass ran after the drain");
}

#[gpui::test]
fn a_quit_before_the_first_pass_keeps_live_false(cx: &mut TestAppContext) {
    use bongos_engine_host::WriterParticipant as _;
    let fixture = Fixture::new();
    let clock = Arc::new(AtomicI64::new(T0));
    let participant = participant(&fixture, live_run(), clock, true, cx);
    cx.update(|cx| {
        participant.started("project-1", cx);
        participant.quit_all(cx);
    });
    cx.run_until_parked();
    let interval = interval(cx);
    cx.executor().advance_clock(interval * 3);
    cx.run_until_parked();
    assert!(!fixture.snapshot().live);
    assert_eq!(fixture.spawn_count(), 0, "no pass ran after the quit");
}
