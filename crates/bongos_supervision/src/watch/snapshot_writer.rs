//! The snapshot writer: what the writer process of a project leaves for its watcher host, and
//! how it keeps that host running.
//!
//! # The snapshot
//!
//! Every `supervision.watch.interval_seconds` the writer writes
//! `<project folder>/state/watchers/snapshot.json` atomically (a temporary file in the same
//! directory, `sync_all`, then a rename over the old one), so a reader sees the old snapshot or
//! the new one and never a torn one. The format is [`Snapshot`], schema `watch-snapshot 1`:
//!
//! ```text
//! {
//!   "schema": "watch-snapshot 1",
//!   "at": <unix ms>,
//!   "writer": { "pid", "start_time", "mode": "window" | "host", "gone": false },
//!   "live": <whether any run or lane is live, see `is_live`>,
//!   "handover": null | { "to_pid", "to_alive", "since" },
//!   "runs": [ { "id", "workflow", "lane", "lifecycle", "attention", "test_mode",
//!               "failure": null | { "class", "reason", "key" }, "failed_at",
//!               "attention_since", "started_at", "started_by", "overrun_dismissed",
//!               "progress_at", "last_event_at", "checked", "time_limit_at",
//!               "nodes": [ { "key", "try", "pid", "start_time", "last_output_at",
//!                            "try_started_at",
//!                            "uncounted_wait": null | { "reason", "count", "bound" },
//!                            "waiting": "none" | "pool" | "wait" | "gate" | "environment"
//!                                       | "check" | "parked" | "prerequisite",
//!                            "process_gone" } ] } ],
//!   "lanes": [ { "id", "kind", "state", "halt_reason", "halted_at", "host_pid", "host_gone",
//!                "recorded_live", "stopped_by_request" } ],
//!   "queues_exhausted": [ { "queue", "item", "at" } ],
//!   "waits": [ { "run", "reason", "since", "long" } ],
//!   "checks_waiting": [ { "task", "check", "pool", "since" } ],
//!   "locations": [ { "name", "path", "floor" } ],
//!   "drives": [ { "name", "mount" } ],
//!   "stop_requested": <bool>,
//!   "last_job": null | <text>,
//!   "owners": [ { "task", "lane", "state", "since" } ],
//!   "area_waits": [ { "task", "tag", "with", "where_" } ],
//!   "holds": [ { "pool", "holder", "level", "since", "waiters" } ],
//!   "holds_too_long": [ { "pool", "holder", "held" } ],
//!   "estimates": [ { "run", "estimate", "margin", "source", "at" } ]
//! }
//! ```
//!
//! A run's `id`, `workflow`, `lane` and `test_mode` come from its definition (`run.toml`:
//! [`RunToml::is_test_mode`]); the rest is read live through a [`SnapshotSource`]. `handover` is
//! set only by the snapshot written when the writer drains for a handover: `to_pid` is the
//! process the writer moves to, as the project's `state/host.json` records it (`moving`), so the
//! watcher host stays through the move ([`host_exit::decide`]). The last snapshot of a writer
//! that quits cleanly says `live: false`; a writer that was killed leaves `live: true` behind,
//! which the host reports as a dead writer.
//!
//! # The watcher host
//!
//! The writer adopts a live watcher host (the pid and start time `state/watchers/host.json`
//! records both name a live process) and starts one (`bongos --watcher-host <project id>`) only
//! while a run or lane of the project is live. A host that dies while work is live is restarted
//! at most `supervision.watch.host_restarts_per_hour` times an hour, each restart with one alert
//! line `watcher-host:restarted` in `state/watchers/alerts.jsonl`; past the bound one alert says
//! so and the host is not restarted until a restart of the last hour ages out.
//!
//! [`host_exit::decide`]: bongos_supervision_model::host_exit::decide

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bongos_engine_host::{HOST_FILE, HostInfo};
use bongos_supervision_model::alert::{ALERT_SCHEMA, AlertLine};
use bongos_supervision_model::snapshot::{
    AreaWait, ArrivalEntry, Attention, CheckWaiting, CycleEntry, Drive, EstimateEntry, Failure,
    Handover, Hold, HoldTooLong, Lane, LaneState, Lifecycle, Location, Node, Owner, QueueExhausted,
    Run, SNAPSHOT_SCHEMA, Snapshot, Timestamp, Wait, Writer,
};
use bongos_supervision_model::watchers::{Severity, Target, To};
use bongos_workflow_model::record::RunToml;

use crate::watch::watcher_host::{
    HostPaths, HostRecord, PassError, append_lines, last_seq, write_atomic,
};

/// The hidden flag that runs the app as a project's watcher host.
pub const WATCHER_HOST_FLAG: &str = "--watcher-host";

/// The `watcher` of the lines the writer raises about the watcher host.
pub(crate) const HOST_WATCHER: &str = "watcher-host";

/// The key of the line that says the watcher host was restarted.
pub(crate) const RESTARTED_KEY: &str = "watcher-host:restarted";

/// The key of the line that says the watcher host died past its restart bound.
pub(crate) const RESTART_LIMIT_KEY: &str = "watcher-host:restart-limit";

const HOUR: Timestamp = 3_600_000;

/// One run as the source sees it: its definition and what it is doing now.
#[derive(Debug, Clone)]
pub struct ObservedRun {
    /// The run's `run.toml`: its id, workflow, lane and whether it runs in test mode.
    pub definition: RunToml,
    pub lifecycle: Lifecycle,
    pub attention: Attention,
    pub failure: Option<Failure>,
    pub failed_at: Option<Timestamp>,
    /// When the event that raised the run's attention happened, from the run log.
    pub attention_since: Option<Timestamp>,
    /// What `overrun` reads of the run, from its ledger and agent events. `started_at` falls back
    /// to the run record's `created` time when the source has none. Where a source cannot give a
    /// value, the default stays: nothing is progress, no event, no passed check, no time limit,
    /// not dismissed; the watcher then judges only what it can.
    pub started_at: Option<Timestamp>,
    pub progress_at: Option<Timestamp>,
    pub last_event_at: Option<Timestamp>,
    pub checked: bool,
    pub time_limit_at: Option<Timestamp>,
    /// Whether the `supervision/overrun/dismissed/<run id>` row exists in the `supervision`
    /// namespace.
    pub overrun_dismissed: bool,
    /// The nodes as the source reads them. A node's `uncounted_wait` is the source's to fill: the
    /// writer has no access to the run state's resume counts or the wait cleanup counts, so it
    /// copies what the source gives and a source without them leaves `None`, which `overrun`
    /// never judges.
    pub nodes: Vec<Node>,
}

/// Everything the writer puts in one snapshot besides its own identity and the time.
#[derive(Debug, Clone, Default)]
pub struct Observed {
    pub runs: Vec<ObservedRun>,
    pub lanes: Vec<Lane>,
    pub queues_exhausted: Vec<QueueExhausted>,
    pub waits: Vec<Wait>,
    pub checks_waiting: Vec<CheckWaiting>,
    pub locations: Vec<Location>,
    pub drives: Vec<Drive>,
    pub stop_requested: bool,
    pub last_job: Option<String>,
    /// What `stuck-holder` reads: the owner records, who waits for an area, the pool holds with
    /// their waiters and the holds past their `max_hold`.
    pub owners: Vec<Owner>,
    pub area_waits: Vec<AreaWait>,
    pub holds: Vec<Hold>,
    pub holds_too_long: Vec<HoldTooLong>,
    /// The `supervision/estimate/<run id>` rows.
    pub estimates: Vec<EstimateEntry>,
    /// The waiting items and the cycles of the published wait graph.
    pub arrivals: Vec<ArrivalEntry>,
    pub cycles: Vec<CycleEntry>,
}

impl Observed {
    /// Whether work is live: a run queued or running, or a lane running or waiting for work.
    pub fn is_live(&self) -> bool {
        self.runs
            .iter()
            .any(|run| matches!(run.lifecycle, Lifecycle::Queued | Lifecycle::Running))
            || self
                .lanes
                .iter()
                .any(|lane| matches!(lane.state, LaneState::Running | LaneState::Waiting))
    }
}

/// Starts a watcher host process.
pub trait HostSpawner: Send {
    /// Starts the watcher host of `project_id`, detached in a session of its own.
    fn spawn(&self, project_id: &str) -> Result<(), String>;
}

/// Runs `<program> --watcher-host <project id>` in a new session with no input or output (the
/// host writes a log of its own), and reaps it whenever it exits.
pub struct ProgramHostSpawner {
    pub program: PathBuf,
}

impl ProgramHostSpawner {
    /// The spawner of this executable.
    pub fn current_exe() -> Result<Self, String> {
        Ok(Self {
            program: std::env::current_exe()
                .map_err(|error| format!("finding this executable: {error}"))?,
        })
    }
}

impl HostSpawner for ProgramHostSpawner {
    fn spawn(&self, project_id: &str) -> Result<(), String> {
        let mut command = std::process::Command::new(&self.program);
        command.arg(WATCHER_HOST_FLAG).arg(project_id);
        let mut child =
            util::process::Child::spawn(command, Stdio::null(), Stdio::null(), Stdio::null())
                .map_err(|error| format!("starting the watcher host: {error:#}"))?;
        let reaping = std::thread::Builder::new()
            .name("watcher-host-reaper".to_string())
            .spawn(move || {
                futures::executor::block_on(child.status()).ok();
            });
        if let Err(error) = reaping {
            log::error!("starting the watcher host's reaper: {error}");
        }
        Ok(())
    }
}

/// Whether a process runs now.
pub trait Liveness: Send {
    /// Whether `pid` runs with `start_time` (as the system reports it); with no start time
    /// known, whether `pid` runs at all.
    fn alive(&self, pid: u32, start_time: Option<u64>) -> bool;
}

/// The processes of this machine.
pub(crate) struct SystemLiveness;

impl Liveness for SystemLiveness {
    fn alive(&self, pid: u32, start_time: Option<u64>) -> bool {
        match start_time {
            Some(start_time) => {
                bongos_workflow::process::record_alive(bongos_workflow::process::ProcessRecord {
                    pid,
                    start_time,
                })
            }
            None => bongos_engine_host::process_is(pid, None),
        }
    }
}

/// Who writes the snapshots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriterIdentity {
    pub pid: u32,
    /// The start time as [`bongos_workflow::process::start_time`] reports it.
    pub start_time: i64,
    /// `window` or `host`.
    pub mode: String,
}

/// What the writer is told at start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriterConfig {
    pub project_id: String,
    pub identity: WriterIdentity,
    /// `supervision.watch.host_restarts_per_hour`.
    pub host_restarts_per_hour: u32,
    /// How long a host this writer started has to write `host.json` before it counts as dead.
    pub start_grace_ms: Timestamp,
}

/// The seams of a writer.
pub struct WriterSeams {
    pub spawner: Box<dyn HostSpawner>,
    pub liveness: Box<dyn Liveness>,
}

/// What the writer did about the watcher host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostAction {
    /// A live host is running; nothing to do.
    Adopted,
    /// No work is live and no host runs; none is started.
    Idle,
    /// A host this writer started has not written `host.json` yet.
    Starting,
    /// A host was started (none had run while work was live).
    Started,
    /// A host that died while work was live was started again, with an alert.
    Restarted,
    /// A host died past its restart bound; not started.
    Bounded,
    /// Starting a host failed.
    Failed,
    /// The writer was drained or quit, or the pass belongs to a timer that was replaced; the
    /// pass wrote nothing.
    Sealed,
}

/// Writes one project's snapshots and keeps its watcher host running.
pub struct SnapshotWriter {
    state_dir: PathBuf,
    paths: HostPaths,
    config: WriterConfig,
    seams: WriterSeams,
    /// A host ran (adopted or started by this writer).
    host_seen: bool,
    /// When this writer last started a host that has not shown up in `host.json` yet.
    spawned_at: Option<Timestamp>,
    /// The start times of the restarts of the last hour.
    restarts: VecDeque<Timestamp>,
    /// The bound alert was raised since the last restart.
    bound_alerted: bool,
    /// The `live` of the last snapshot written.
    last_live: bool,
    /// A drain or a quit wrote the last snapshot: timer passes write nothing until `open`.
    sealed: bool,
    /// The epoch of the current timer: bumped by `open`, `seal` and `quit`, so a pass of an
    /// earlier timer, still waiting for the lock, writes nothing.
    epoch: u64,
    /// The router's offset into the alert log, which the snapshot carries so the watcher host
    /// may cut the routed prefix. The router stores it after each pass.
    alerts_offset: Arc<AtomicU64>,
    /// The `seq` of the line that ends at `alerts_offset`.
    alerts_seq: Arc<AtomicU64>,
}

impl SnapshotWriter {
    /// The writer of the project whose state folder is `state_dir`.
    pub fn new(state_dir: &Path, config: WriterConfig, seams: WriterSeams) -> Self {
        Self {
            state_dir: state_dir.to_path_buf(),
            paths: HostPaths::new(state_dir),
            config,
            seams,
            host_seen: false,
            spawned_at: None,
            restarts: VecDeque::new(),
            bound_alerted: false,
            last_live: false,
            sealed: false,
            epoch: 0,
            alerts_offset: Arc::new(AtomicU64::new(0)),
            alerts_seq: Arc::new(AtomicU64::new(0)),
        }
    }

    /// The cell the alert router keeps the `seq` of its offset row in.
    pub fn alerts_seq_cell(&self) -> Arc<AtomicU64> {
        self.alerts_seq.clone()
    }

    /// The cell the alert router keeps the offset of its last pass in.
    pub fn alerts_offset_cell(&self) -> Arc<AtomicU64> {
        self.alerts_offset.clone()
    }

    pub fn paths(&self) -> &HostPaths {
        &self.paths
    }

    /// The snapshot of `observed` at `now`.
    pub fn snapshot(
        &self,
        observed: &Observed,
        now: Timestamp,
        live: bool,
        handover: Option<Handover>,
    ) -> Snapshot {
        let identity = &self.config.identity;
        Snapshot {
            schema: SNAPSHOT_SCHEMA.to_string(),
            at: now,
            writer: Writer {
                pid: identity.pid,
                start_time: identity.start_time,
                mode: identity.mode.clone(),
                gone: false,
            },
            live,
            handover,
            runs: observed.runs.iter().map(run_entry).collect(),
            lanes: observed.lanes.clone(),
            queues_exhausted: observed.queues_exhausted.clone(),
            waits: observed.waits.clone(),
            checks_waiting: observed.checks_waiting.clone(),
            locations: observed.locations.clone(),
            drives: observed.drives.clone(),
            stop_requested: observed.stop_requested,
            last_job: observed.last_job.clone(),
            alerts_offset: self.alerts_offset.load(Ordering::Relaxed),
            alerts_seq: self.alerts_seq.load(Ordering::Relaxed),
            owners: observed.owners.clone(),
            area_waits: observed.area_waits.clone(),
            holds: observed.holds.clone(),
            holds_too_long: observed.holds_too_long.clone(),
            estimates: observed.estimates.clone(),
            arrivals: observed.arrivals.clone(),
            cycles: observed.cycles.clone(),
        }
    }

    fn write(&mut self, snapshot: &Snapshot) -> Result<(), PassError> {
        write_atomic(&self.paths.snapshot(), snapshot.to_json().as_bytes())?;
        self.last_live = snapshot.live;
        Ok(())
    }

    /// A new timer starts: the writer is unsealed and the passes of every earlier timer go
    /// stale. Returns the epoch the new timer's passes carry.
    pub fn open(&mut self) -> u64 {
        self.sealed = false;
        self.epoch += 1;
        self.epoch
    }

    /// The writer is drained: timer passes write nothing until `open`, and the passes of every
    /// earlier timer go stale. Returns the epoch the drain snapshot is written with
    /// ([`Self::drain_pass`]).
    pub fn seal(&mut self) -> u64 {
        self.sealed = true;
        self.epoch += 1;
        self.epoch
    }

    /// One pass of the timer whose epoch is `epoch`; `first` for the first pass after `open`.
    /// A pass of a timer that was replaced, or one after a drain or a quit, writes nothing, so
    /// it cannot overwrite their snapshot or unseal the writer.
    pub fn pass(
        &mut self,
        epoch: u64,
        first: bool,
        observed: &Observed,
        now: Timestamp,
    ) -> Result<HostAction, PassError> {
        if self.sealed || epoch != self.epoch {
            return Ok(HostAction::Sealed);
        }
        let was_live = !first && self.last_live;
        let live = observed.is_live();
        self.write(&self.snapshot(observed, now, live, None))?;
        Ok(self.keep_host(live, was_live, now))
    }

    /// This process became the writer: the first snapshot, then a live host adopted, or one
    /// started when work is live.
    pub fn start(&mut self, observed: &Observed, now: Timestamp) -> Result<HostAction, PassError> {
        let epoch = self.open();
        self.pass(epoch, true, observed, now)
    }

    /// One pass of the current timer: the snapshot, then the host checked (and restarted when
    /// it died while work was live).
    pub fn tick(&mut self, observed: &Observed, now: Timestamp) -> Result<HostAction, PassError> {
        self.pass(self.epoch, false, observed, now)
    }

    /// The writer moves to another process: the snapshot with the true `live` and the
    /// `handover` mark, naming the process `state/host.json` says the writer moves to. The host
    /// is left running.
    pub fn drain(&mut self, observed: &Observed, now: Timestamp) -> Result<Snapshot, PassError> {
        self.seal();
        self.write_drain(observed, now)
    }

    /// The drain snapshot of the drain that sealed the writer at `epoch`; nothing (`None`) when
    /// the writer was opened again since.
    pub fn drain_pass(
        &mut self,
        epoch: u64,
        observed: &Observed,
        now: Timestamp,
    ) -> Result<Option<Snapshot>, PassError> {
        if !self.sealed || epoch != self.epoch {
            return Ok(None);
        }
        self.write_drain(observed, now).map(Some)
    }

    fn write_drain(&mut self, observed: &Observed, now: Timestamp) -> Result<Snapshot, PassError> {
        let handover = self.moving_to(now);
        let snapshot = self.snapshot(observed, now, observed.is_live(), handover);
        self.write(&snapshot)?;
        Ok(snapshot)
    }

    /// A clean quit: the last snapshot, with `live: false`, so the host leaves after
    /// `supervision.watch.linger_minutes`.
    pub fn quit(&mut self, observed: &Observed, now: Timestamp) -> Result<(), PassError> {
        self.seal();
        self.write(&self.snapshot(observed, now, false, None))
    }

    /// The `handover` mark from the `moving` of the project's `state/host.json`.
    fn moving_to(&self, now: Timestamp) -> Option<Handover> {
        let bytes = std::fs::read(self.state_dir.join(HOST_FILE)).ok()?;
        let info: HostInfo = serde_json::from_slice(&bytes)
            .map_err(|error| log::warn!("watchers: reading {HOST_FILE}: {error}"))
            .ok()?;
        let moving = info.moving?;
        Some(Handover {
            to_pid: moving.to_pid,
            to_alive: self
                .seams
                .liveness
                .alive(moving.to_pid, moving.to_start_time),
            since: Some(now),
        })
    }

    /// The live watcher host `state/watchers/host.json` names, if any.
    pub fn live_host(&self) -> Option<HostRecord> {
        let text = std::fs::read_to_string(self.paths.host_json()).ok()?;
        let record: HostRecord = serde_json::from_str(&text).ok()?;
        self.seams
            .liveness
            .alive(record.pid, Some(record.start_time))
            .then_some(record)
    }

    /// Adopts a live host, or starts one while work is `live`. `was_live`: the snapshot before
    /// this one said work was live, so a host that ran and is gone now died rather than left.
    fn keep_host(&mut self, live: bool, was_live: bool, now: Timestamp) -> HostAction {
        if self.live_host().is_some() {
            self.host_seen = true;
            self.spawned_at = None;
            return HostAction::Adopted;
        }
        if !live {
            return HostAction::Idle;
        }
        if let Some(at) = self.spawned_at {
            if now - at < self.config.start_grace_ms {
                return HostAction::Starting;
            }
            self.spawned_at = None;
        }
        if !(self.host_seen && was_live) {
            return self.spawn(now, HostAction::Started);
        }
        while self.restarts.front().is_some_and(|at| now - at >= HOUR) {
            self.restarts.pop_front();
        }
        if self.restarts.len() >= self.config.host_restarts_per_hour as usize {
            if !self.bound_alerted {
                self.bound_alerted = true;
                self.alert(
                    RESTART_LIMIT_KEY,
                    format!(
                        "watcher host died again after {} restarts this hour; not restarted \
                         until the hour is over",
                        self.restarts.len()
                    ),
                    now,
                );
            }
            return HostAction::Bounded;
        }
        self.restarts.push_back(now);
        self.bound_alerted = false;
        // The line is appended while no host runs, so the next host reads it at start and its
        // own lines continue after its `seq`.
        self.alert(RESTARTED_KEY, "watcher host restarted".to_string(), now);
        self.spawn(now, HostAction::Restarted)
    }

    fn spawn(&mut self, now: Timestamp, action: HostAction) -> HostAction {
        self.host_seen = true;
        self.spawned_at = Some(now);
        match self.seams.spawner.spawn(&self.config.project_id) {
            Ok(()) => action,
            Err(error) => {
                log::error!(
                    "watchers: starting the watcher host of {}: {error}",
                    self.config.project_id
                );
                HostAction::Failed
            }
        }
    }

    /// Appends one alert line to the person about the project to the alert log.
    fn alert(&self, key: &str, text: String, now: Timestamp) {
        let path = self.paths.alerts();
        if let Err(error) = crate::watch::watcher_host::trim_torn_line(&path) {
            log::warn!("watchers: {error}");
        }
        let line = AlertLine {
            schema: ALERT_SCHEMA.to_string(),
            seq: last_seq(&path) + 1,
            at: now,
            watcher: HOST_WATCHER.to_string(),
            kind: Severity::Alert,
            key: key.to_string(),
            target: Target::Project,
            severity: Severity::Alert,
            to: To::Person,
            text,
            late: false,
            again: false,
            notified: false,
        };
        if let Err(error) = append_lines(&path, &[line]) {
            log::error!("watchers: could not append the watcher host alert: {error}");
        }
    }
}

/// The snapshot entry of one run.
fn run_entry(run: &ObservedRun) -> Run {
    let definition = &run.definition;
    Run {
        id: definition.id.clone(),
        workflow: definition.workflow.clone(),
        lane: definition
            .lane
            .as_ref()
            .map(|lane| lane.id.clone())
            .unwrap_or_default(),
        lifecycle: run.lifecycle,
        attention: run.attention,
        test_mode: definition.is_test_mode(),
        failure: run.failure.clone(),
        failed_at: run.failed_at,
        attention_since: run.attention_since,
        started_at: run.started_at.or_else(|| {
            chrono::DateTime::parse_from_rfc3339(&definition.created)
                .ok()
                .map(|time| time.timestamp_millis())
        }),
        started_by: serde_json::to_value(definition.started_by)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default(),
        overrun_dismissed: run.overrun_dismissed,
        progress_at: run.progress_at,
        last_event_at: run.last_event_at,
        checked: run.checked,
        time_limit_at: run.time_limit_at,
        nodes: run.nodes.clone(),
    }
}
