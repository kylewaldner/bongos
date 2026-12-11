//! The watch snapshot: what the writer saw at one moment, as plain data for the watchers.

use serde::{Deserialize, Serialize};

/// Unix milliseconds. The clock is always injected; nothing here reads the system time.
pub type Timestamp = i64;

pub const SNAPSHOT_SCHEMA: &str = "watch-snapshot 1";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub schema: String,
    pub at: Timestamp,
    pub writer: Writer,
    /// The record says work is live (a run or lane is active).
    pub live: bool,
    pub handover: Option<Handover>,
    pub runs: Vec<Run>,
    pub lanes: Vec<Lane>,
    pub queues_exhausted: Vec<QueueExhausted>,
    pub waits: Vec<Wait>,
    pub checks_waiting: Vec<CheckWaiting>,
    pub locations: Vec<Location>,
    pub drives: Vec<Drive>,
    pub stop_requested: bool,
    pub last_job: Option<String>,
    /// Byte offset into `alerts.jsonl` the router has already routed.
    pub alerts_offset: u64,
    /// The `seq` of the line that ends at `alerts_offset`; the host cuts only if the file still
    /// has that line there.
    pub alerts_seq: u64,
    /// The owner record of each top-level task that has one (the lanes' own records).
    pub owners: Vec<Owner>,
    /// Who waits for an area tag another task holds (the pure `explain` of the dispatcher).
    pub area_waits: Vec<AreaWait>,
    /// The pool holds, with their waiters (the data of `pool status --json`).
    pub holds: Vec<Hold>,
    /// The holds that went past their `max_hold`.
    pub holds_too_long: Vec<HoldTooLong>,
    /// The estimate row of each run that has one.
    pub estimates: Vec<EstimateEntry>,
    /// What each waiting item waits for and whether it will arrive (empty with the wait graph off).
    #[serde(default)]
    pub arrivals: Vec<ArrivalEntry>,
    /// The cycles of waits and the ways to break them (empty with the wait graph off).
    #[serde(default)]
    pub cycles: Vec<CycleEntry>,
}

/// One waiting item of the wait graph.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ArrivalEntry {
    /// The item's stable key (`task:<id>`, `run:<id>`, ...).
    pub item: String,
    pub label: String,
    /// The verdict: `will-arrive`, `needs-you` or `cannot-arrive`.
    pub value: String,
    /// The verdict in words: the next arrival, what is needed from whom, or why not.
    pub reason: String,
    /// The labels of the links of the chain of waits, in order.
    pub chain: Vec<String>,
    /// Since when the verdict has been this one (ms).
    pub since: Timestamp,
    /// The ids of the tasks on the chain, the item's own first.
    pub tasks: Vec<String>,
}

/// One cycle of waits of the wait graph.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CycleEntry {
    pub key: String,
    /// The labels of the links of the way around the cycle.
    pub chain: Vec<String>,
    pub breakers: Vec<String>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            schema: SNAPSHOT_SCHEMA.into(),
            at: 0,
            writer: Writer::default(),
            live: false,
            handover: None,
            runs: Vec::new(),
            lanes: Vec::new(),
            queues_exhausted: Vec::new(),
            waits: Vec::new(),
            checks_waiting: Vec::new(),
            locations: Vec::new(),
            drives: Vec::new(),
            stop_requested: false,
            last_job: None,
            alerts_offset: 0,
            alerts_seq: 0,
            owners: Vec::new(),
            area_waits: Vec::new(),
            holds: Vec::new(),
            holds_too_long: Vec::new(),
            estimates: Vec::new(),
            arrivals: Vec::new(),
            cycles: Vec::new(),
        }
    }
}

impl Snapshot {
    /// Parses one snapshot, ignoring unknown fields and rejecting another schema.
    pub fn from_json(text: &str) -> Result<Snapshot, String> {
        let snapshot: Snapshot = serde_json::from_str(text).map_err(|error| error.to_string())?;
        if snapshot.schema != SNAPSHOT_SCHEMA {
            return Err(format!("unknown schema `{}`", snapshot.schema));
        }
        Ok(snapshot)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Writer {
    pub pid: u32,
    pub start_time: i64,
    pub mode: String,
    /// The snapshot builder's verdict: the writer process no longer exists.
    pub gone: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Handover {
    pub to_pid: u32,
    /// Whether the receiving process is alive.
    pub to_alive: bool,
    /// When the handover began; the snapshot time if absent.
    pub since: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lifecycle {
    #[default]
    Queued,
    Running,
    Failed,
    Halted,
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Attention {
    #[default]
    None,
    Failure,
    Prerequisite,
    Waiting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeWaiting {
    #[default]
    None,
    Pool,
    Wait,
    Gate,
    Environment,
    Check,
    Parked,
    Prerequisite,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Failure {
    pub class: String,
    pub reason: String,
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Run {
    pub id: String,
    pub workflow: String,
    pub lane: String,
    pub lifecycle: Lifecycle,
    pub attention: Attention,
    pub test_mode: bool,
    pub failure: Option<Failure>,
    /// When the failure happened, for catch-up after a gap.
    pub failed_at: Option<Timestamp>,
    /// When the event that raised the run's attention happened (the gate opened, the question was
    /// held, the run was blocked or parked on a prerequisite), from the run log.
    pub attention_since: Option<Timestamp>,
    /// When the run started.
    pub started_at: Option<Timestamp>,
    /// Who started the run, as its record names it (`person`, `healer`, `lane` and so on); empty
    /// when unknown.
    pub started_by: String,
    /// Whether the `supervision/overrun/dismissed/<run id>` row exists: the run was dismissed as
    /// legitimately long.
    pub overrun_dismissed: bool,
    /// The latest commit, counted check or step row of the run's ledger; an uncounted wait row is
    /// none. Only this moves the overrun deadline.
    pub progress_at: Option<Timestamp>,
    /// The latest agent event of the run, subagent events included. Only silence reads it.
    pub last_event_at: Option<Timestamp>,
    /// Whether any check or build of the run has passed.
    pub checked: bool,
    /// When the job's declared time limit ends, if it has one.
    pub time_limit_at: Option<Timestamp>,
    pub nodes: Vec<Node>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Node {
    pub key: String,
    /// The try number; `None` while the node has not started.
    #[serde(rename = "try")]
    pub attempt: Option<u32>,
    pub pid: Option<u32>,
    pub start_time: Option<i64>,
    pub last_output_at: Option<Timestamp>,
    /// When the node's current try started.
    pub try_started_at: Option<Timestamp>,
    pub waiting: NodeWaiting,
    /// The snapshot builder's liveness verdict for `pid` and `start_time`.
    pub process_gone: bool,
    /// The wait the node sits in that does not count as progress, with how many times it was
    /// taken and the bound on that, when there is one.
    pub uncounted_wait: Option<UncountedWait>,
}

/// A wait that does not count as progress. `count` and `bound` are `None` when not stated.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UncountedWait {
    pub reason: String,
    pub count: Option<u32>,
    pub bound: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaneState {
    #[default]
    Idle,
    Running,
    Halted,
    Paused,
    Waiting,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Lane {
    pub id: String,
    pub kind: String,
    pub state: LaneState,
    pub halt_reason: Option<String>,
    pub halted_at: Option<Timestamp>,
    pub host_pid: Option<u32>,
    /// The lane's host process no longer exists.
    pub host_gone: bool,
    /// The record says the lane's host is live.
    pub recorded_live: bool,
    pub stopped_by_request: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct QueueExhausted {
    pub queue: String,
    pub item: String,
    pub at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Wait {
    pub run: String,
    /// `environment`, `prerequisite` and so on.
    pub reason: String,
    pub since: Timestamp,
    pub long: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckWaiting {
    pub task: String,
    pub check: String,
    pub pool: String,
    pub since: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Location {
    pub name: String,
    pub path: String,
    pub floor: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Drive {
    pub name: String,
    pub mount: String,
}

/// The state of a task's owner record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerState {
    #[default]
    Active,
    Halted,
    Stopped,
}

/// A top-level task's owner record: who owns it, and its state since when.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Owner {
    pub task: String,
    pub lane: String,
    pub state: OwnerState,
    pub since: Timestamp,
}

/// `task` waits for the area `tag`, which the task `with` holds.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AreaWait {
    pub task: String,
    pub tag: String,
    pub with: String,
    /// Where the waiting task would run.
    pub where_: String,
}

/// The level a pool hold is kept at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldLevel {
    #[default]
    Node,
    Job,
    Run,
}

/// One pool hold: `holder` (a run or job id) keeps `pool` at `level` for `waiters`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Hold {
    pub pool: String,
    pub holder: String,
    pub level: HoldLevel,
    pub since: Timestamp,
    pub waiters: Vec<String>,
}

/// A hold that went past its `max_hold`; `held` is that bound in milliseconds.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HoldTooLong {
    pub pool: String,
    pub holder: String,
    pub held: i64,
}

/// The estimate of one run, as its `supervision/estimate/<run id>` row says.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EstimateEntry {
    pub run: String,
    pub estimate: i64,
    pub margin: i64,
    pub source: crate::estimate::EstimateSource,
    /// When the estimate was written: the start of the job or run.
    pub at: Timestamp,
}
