//! The driver of `github job`: one hosted job, run in the foreground on a runner.
//!
//! The driver starts the engine host of the project checkout (its output goes to its log file in
//! the logs directory, never to the job's log) and waits until it serves, gives back a claim an
//! earlier run left on this engine's lane, sends `github prepare` (the clones, the credential
//! helpers and the engine-only secrets), runs the runner preflight (the profile's install actions,
//! then verify), and starts the one lane of its kind (`lanes start --only-kind <kind>`). It then
//! polls `lanes status --json` and sends `lanes stop` when the lane has been idle with no job for
//! `idle_exit_seconds`, as soon as it is halted or paused, or once `stop_new_work_minutes` have
//! passed since the job started. A halted lane whose run has a heal in flight
//! ([`JobHost::healing`]) counts as busy until the heal ends, `heal_wait_minutes` pass or the
//! deadline comes; only then is the halt final. At `job_minutes - 20` (the deadline) it sets the class
//! `JobTimeLimit` for the claim's release, cancels the lane's live run through the host and stops
//! the lane; a run the status shows waiting on a usage limit ([`USAGE_LIMIT_KEY`]) is ended the
//! same way with `UsageLimit`, and its reset time goes to the give-back, which pauses lane starts
//! until then. A run the status shows waiting on a logged-out agent ([`AGENT_LOGGED_OUT_KEY`]) is
//! ended with `AgentLoggedOut`, which pauses lane starts for the default cool-down of a usage
//! limit with no reset time but never counts toward a halt, and the job's log raises an alert
//! naming the agent token. A run the status shows giving its task back ([`GIVE_BACK_KEY`], under
//! the hosted job budget) is ended the same way with the class it names: `FanWaited`, which does not count,
//! or a lost branch's own class, which does. At each tick the driver also asks the host to
//! publish the live run's progress ([`crate::progress`]) and its evidence record
//! ([`crate::evidence`]) and, every [`CANCEL_READ_EVERY`], reads the cancel record
//! `hosted/cancel-<run id>`; when it is there the run is ended the same way with `Cancelled`, and
//! the give-back that honors it deletes the record. When the lane is at rest it runs the
//! give-back of [`crate::finish`] (the job's end) in the host, stops the host and exits.
//!
//! Idleness is judged from the lane's status alone: a lane that waits with no job (for a task
//! held elsewhere, or one that waits on a dependency) counts as idle, so such a task does not keep
//! the job alive. A lane that holds its task while this runner starts the task's worktree
//! ([`RUNNER_STARTS_TASK`]) is not idle: its work is about to begin. The dispatcher's own
//! "nothing left" (`lanes.exit_when_idle`) is not used.
//!
//! The job's log holds the driver's phases and the lane's state words, plus a scrubbed, bounded
//! tail of the text of a step that failed. The driver itself never logs a task id or goal; the
//! failed-step tail is the host's scrubbed text. The full text of a failed step goes to the host's
//! detail file through [`JobHost::record`].
//!
//! Exit codes: [`EXIT_AT_REST`] when the lane came to rest, [`EXIT_FAILED`] when the lane halted
//! or a step after the lanes started failed, [`EXIT_NOT_READY`] when the host, the give-back, the
//! preparation, the preflight or the lane start did not succeed.

use std::time::Duration;

use bongos_engine_protocol::exit::ExitClass;
use bongos_hosted_model::note::EndClass;
use serde_json::Value;

use crate::finish::{Caller, JobOutcome};

/// The key of a lane's entry in `lanes status --json` while its run waits on a usage limit:
/// `{ "until": <unix seconds or null> }`.
pub const USAGE_LIMIT_KEY: &str = "usage_limit";

/// The key of a lane's entry in `lanes status --json` while its run waits on an agent that is
/// not installed or logged out (its agent token refused or expired): `true`.
pub const AGENT_LOGGED_OUT_KEY: &str = "agent_logged_out";

/// The key of a lane's entry in `lanes status --json` while its run gives its task back (its
/// fan placement asked it to, under the hosted job budget): `{ "class": <end class word>,
/// "reason": <text> }`, the class being `fan-waited` (not counted) or the class of a branch lost
/// past its retries (`runner-lost`, `job-time-limit`, counted).
pub const GIVE_BACK_KEY: &str = "give_back";

/// The key of the answer of `github healing`: `{ "healing": <bool> }`, whether a heal for the run
/// of the lane is in flight.
pub const HEALING_KEY: &str = "healing";

/// The lane came to rest: it stopped (or paused) at a job boundary.
pub const EXIT_AT_REST: i32 = ExitClass::Done.code();
/// The lane halted, or the host could not be read or stopped.
pub const EXIT_FAILED: i32 = ExitClass::Refused.code();
/// The job never started working: the host, the give-back, the preparation, the preflight or the
/// lane start failed.
pub const EXIT_NOT_READY: i32 = ExitClass::HostStart.code();

/// The wait reason of a lane on a runner that holds its task while it starts the task's worktree.
pub const RUNNER_STARTS_TASK: &str = "starting the task's worktree on this runner";

/// How many status reads in a row may fail before the job gives up.
pub const STATUS_FAILURES: u32 = 5;

/// How long status reads may keep failing while the engine host is still alive and serving (a host
/// starved by a compile answers slowly) before the job gives up.
pub const SLOW_STATUS_BOUND: Duration = Duration::from_secs(20 * 60);

/// How long a host that serves but has not answered a single status read in this job may stay
/// silent before the driver takes it for wedged, replaces it with a fresh host and gives up. A
/// host that answered at least once keeps [`SLOW_STATUS_BOUND`].
pub const WEDGED_STATUS_BOUND: Duration = Duration::from_secs(5 * 60);

/// How often the driver reads the cancel record (a fetch of the remote's refs): at the first tick
/// and then once this much time has passed.
pub const CANCEL_READ_EVERY: Duration = Duration::from_secs(10);

/// How long the driver waits for the host to take work (`lanes start` refused because the host is
/// not ready yet, as while a restore at its start holds work back).
pub const READY_WAIT: Duration = Duration::from_secs(120);

/// Why `lanes start` did not start the lane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LanesStartError {
    /// The host is not ready for work yet; asking again later may start it.
    NotYet(String),
    /// Refused for good.
    Failed(String),
}

/// The time limits of a job, from the hosted settings' `timing`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobTiming {
    /// `idle_exit_seconds`: how long the lane may be idle with no job before it is stopped.
    pub idle_exit: Duration,
    /// `stop_new_work_minutes`: when the lane is stopped whatever it does.
    pub stop_new_work: Duration,
    /// `job_minutes - 20` (at least a minute): when the job's live run is cancelled and its task
    /// given back with `JobTimeLimit`.
    pub deadline: Duration,
    /// `self_healing.heal_wait_minutes`: how long a halted lane whose run has a heal in flight is
    /// waited for before it is given back as halted.
    pub heal_wait: Duration,
    /// `self_healing.enabled`: off, a halt is final at once and no heal is asked about.
    pub self_healing: bool,
    /// `run_reporting` (`github_lanes.run_reporting`): on, the driver tracks the run its trigger
    /// started by hand, waits for it before it exits and cancels it with the lane's run. Absent
    /// reads off.
    pub run_reporting: bool,
}

/// How long a halted lane is waited for after its first halted read, with self-healing on, for a
/// heal of its run to appear (it starts a moment after the lane shows halted).
pub const HEAL_START_GRACE: Duration = Duration::from_secs(10);

/// How long a halted lane is still waited for after the probe stopped seeing its heal, with
/// self-healing on: the heal's marker clears a moment before the lane shows running again.
pub const HEAL_END_GRACE: Duration = Duration::from_secs(10);

/// How long before `job_minutes` the deadline is.
pub const DEADLINE_MARGIN_MINUTES: u64 = 20;

impl JobTiming {
    /// The timing of the `timing` table of a `github status --json` document; the defaults of the
    /// hosted settings for a key it lacks.
    pub fn from_status(doc: &Value) -> Self {
        Self::from_status_of_kind(doc, "")
    }

    /// As `from_status`, for a job of lane kind `kind`.
    pub fn from_status_of_kind(doc: &Value, kind: &str) -> Self {
        let defaults = bongos_hosted_model::Timing::default();
        let number = |key: &str, default: u32| {
            doc["timing"][key]
                .as_u64()
                .map_or(u64::from(default), |value| value)
        };
        let deadline_minutes = number("job_minutes", defaults.job_minutes)
            .saturating_sub(DEADLINE_MARGIN_MINUTES)
            .max(1);
        let mut stop_new_work_minutes =
            number("stop_new_work_minutes", defaults.stop_new_work_minutes);
        // The kind's own expected unit length, else the global one.
        let unit_minutes = doc["timing"]["unit_minutes_by_kind"][kind]
            .as_u64()
            .unwrap_or_else(|| number("unit_minutes", defaults.unit_minutes));
        if unit_minutes > 0 {
            // A unit started later than this could not finish before the job is cut.
            stop_new_work_minutes =
                stop_new_work_minutes.min(deadline_minutes.saturating_sub(unit_minutes));
        }
        Self {
            idle_exit: Duration::from_secs(number("idle_exit_seconds", defaults.idle_exit_seconds)),
            stop_new_work: Duration::from_secs(60 * stop_new_work_minutes),
            deadline: Duration::from_secs(60 * deadline_minutes),
            heal_wait: Duration::from_secs(
                60 * doc["self_healing"]["heal_wait_minutes"]
                    .as_u64()
                    .unwrap_or(u64::from(
                        bongos_hosted_model::SelfHealing::default().heal_wait_minutes,
                    )),
            ),
            self_healing: doc["self_healing"]["enabled"].as_bool().unwrap_or(false),
            run_reporting: doc["run_reporting"].as_bool().unwrap_or(false),
        }
    }
}

/// What a trigger job's firing came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fired {
    /// What happened, for the detail file and the job's log (`not fired: ...` when nothing was
    /// fired).
    pub text: String,
    /// The id of the run the trigger started by hand, when the firing started one.
    pub run: Option<String>,
}

/// Why a wedged engine host could not be replaced: the text of what went wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostReplaceError(pub String);

impl std::fmt::Display for HostReplaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// What the driver asks of the engine host. Every method returns the host's answer text, or the
/// text of what went wrong; the driver writes neither to the job's log, except a scrubbed bounded
/// tail of the text of a failed step ([`JobHost::scrub`]).
pub trait JobHost {
    /// Starts the engine host of the checkout and returns once it serves.
    fn start(&mut self) -> Result<(), String>;
    /// The `github status --json` document.
    fn hosted_status(&mut self) -> Result<Value, String>;
    /// Runs the give-back of [`crate::finish`] for this engine's lane of `kind`: at the job's
    /// start (a claim an earlier run left) or at its end, with how the job ended and, for a usage
    /// limit, when it resets (unix seconds), so lane starts are paused until then.
    fn give_back(
        &mut self,
        kind: &str,
        caller: Caller,
        outcome: JobOutcome,
        pause_until: Option<u64>,
    ) -> Result<String, String>;
    /// Sets the end class of the claim the lane of `kind` holds, so its release writes the note
    /// of `class` ([`crate::finish::mark_end`]); for a usage limit, `pause_until` is its reset
    /// time, `None` when it named none.
    fn mark_end(
        &mut self,
        kind: &str,
        class: EndClass,
        pause_until: Option<u64>,
    ) -> Result<String, String>;
    /// Cancels the workflow run `run`; `end` is why it ends (the host records it on the run's
    /// report), `None` a plain cancel. A host that refuses `end` answers an error, and the driver
    /// then cancels again with `None`.
    fn cancel_run(&mut self, run: &str, end: Option<EndClass>) -> Result<String, String>;
    /// Whether the workflow run `run` is live (`github run-live`). The driver counts a failed
    /// probe as not live.
    fn run_live(&mut self, run: &str) -> Result<bool, String>;
    /// Asks the host to publish the progress of this engine's live run for `kind`'s lane
    /// ([`crate::progress`]): it writes at most every `progress_seconds`, only when the progress
    /// changed, and never waits for the write budget. Answers what it did, for the detail file.
    fn progress(&mut self, kind: &str) -> Result<String, String>;
    /// Asks the host to write the evidence record of this engine's live or just-ended run for
    /// `kind`'s lane ([`crate::evidence`]): only while self-healing is on, at most every
    /// `evidence_every_minutes`, only when the record changed. A failed write is offered again at
    /// a later tick. Answers what it did, for the detail file.
    fn evidence(&mut self, kind: &str) -> Result<String, String>;
    /// Whether a heal for the run of `kind`'s lane is in flight (always `false` while
    /// self-healing is off). The driver counts a failed probe as no heal.
    fn healing(&mut self, kind: &str) -> Result<bool, String>;
    /// Whether `hosted/cancel-<run id>` exists for the hosted run this job belongs to (a fresh
    /// read, not the mirror of the last pruning fetch). `false` for a job with no run identity.
    fn cancel_requested(&mut self) -> Result<bool, String>;
    /// The text with the host's masking of secrets and private names applied, as far as that
    /// host knows them.
    fn scrub(&self, text: &str) -> String;
    /// `github prepare`.
    fn prepare(&mut self) -> Result<String, String>;
    /// The runner preflight: the profile's install actions, then verify.
    fn preflight(&mut self) -> Result<String, String>;
    /// The trigger job's firing `firing`: claims the record `hosted/firing-<firing>` by a swap
    /// and fires its trigger once ([`crate::triggers::run_firing`]). Answers what happened; a
    /// claim another job won is an answer, not an error. Called once, only for a job started with
    /// a firing, before its lane starts.
    fn fire_firing(&mut self, firing: &str) -> Result<Fired, String>;
    /// The unit the dispatch pass planned for this job's slot (the pick of its start in the pass
    /// record), which the host also hands to the lane so it takes that unit first. Called once,
    /// before the lane starts. `None` when the pass planned none, the record cannot be read, or the
    /// host takes no plan; the job then takes work as it would without one.
    fn planned_pick(&mut self, _kind: &str) -> Option<String> {
        None
    }
    /// `lanes start --only-kind <kind>`, with the job's hard cut as epoch seconds when the clock
    /// knows the epoch: every node and check of the lane's runs gets it as `BONGOS_JOB_DEADLINE`.
    fn start_lanes(
        &mut self,
        kind: &str,
        job_deadline: Option<u64>,
    ) -> Result<String, LanesStartError>;
    /// `lanes status --json`.
    fn lanes_status(&mut self) -> Result<Value, String>;
    /// `lanes stop`.
    fn stop_lanes(&mut self) -> Result<String, String>;
    /// Whether the engine host process is still alive and serving, so a failed status read is
    /// slowness, not loss.
    fn host_serving(&mut self) -> bool {
        false
    }
    /// Force-stops a wedged engine host (one that serves but never answers) and starts a fresh
    /// one, so the give-back and the host stop that follow go to a host that answers.
    fn replace_host(&mut self) -> Result<String, HostReplaceError> {
        Err(HostReplaceError("not supported".to_string()))
    }
    /// Stops the engine host at its job boundary.
    fn stop_host(&mut self) -> Result<String, String>;
    /// Keeps `text` (what the host said about `step`) in the host's detail file in full. The job's
    /// log carries only a scrubbed, bounded tail of a failed step's text.
    fn record(&mut self, step: &str, text: &str);
}

/// The driver's clock.
pub trait JobClock {
    /// The time since an arbitrary fixed point.
    fn now(&self) -> Duration;
    /// Waits `duration` before the next status read.
    fn sleep(&self, duration: Duration);
    /// The wall-clock time as seconds since the Unix epoch; `None` for a clock that has no wall
    /// time, and then the job hands its lanes no deadline.
    fn epoch_secs(&self) -> Option<u64> {
        None
    }
}

/// The options of one job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobOptions {
    /// The lane kind this job runs; its lane is `<kind>-1`.
    pub kind: String,
    /// The time between two status reads.
    pub poll: Duration,
    /// The firing of the scheduled trigger that started this job, when it has one; it is named on
    /// the job's first log line.
    pub firing: Option<String>,
}

/// The state of the job's lane in one status read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaneView {
    /// It works on a job.
    Busy,
    /// It holds its task and waits for this runner to start the task's worktree.
    Starting,
    /// It has no job: idle, or waiting with nothing to run.
    Idle,
    Paused,
    Halted,
    /// It halted, and a heal for its run is in flight: busy until the heal ends, the heal wait
    /// passes or the job's deadline comes. The status document never shows it; the driver does.
    Healing,
    Stopped,
    /// The status names no such lane, or the dispatcher's run ended.
    Gone,
}

/// Whether the lane's run is halted or waits on the owner, whatever the lane's own state says.
/// The lifecycle may carry a detail after a colon (`running: Waiting on environment...`).
fn stuck_run(entry: &Value) -> bool {
    let lifecycle = entry["run_lifecycle"].as_str().unwrap_or_default();
    let head = lifecycle.split(':').next().unwrap_or_default().trim();
    matches!(head, "halted" | "waitingonyou")
}

impl LaneView {
    /// The view of lane `lane` in a `lanes status --json` document.
    pub fn of(doc: &Value, lane: &str) -> Self {
        let ended = doc["header"]["dispatcher"].as_str() == Some("ended");
        let Some(entry) = doc["lanes"].as_array().and_then(|lanes| {
            lanes
                .iter()
                .find(|entry| entry["id"].as_str() == Some(lane))
        }) else {
            return LaneView::Gone;
        };
        let has_job = entry["run"].as_str().is_some_and(|run| !run.is_empty());
        match entry["state"].as_str().unwrap_or_default() {
            "halted" => LaneView::Halted,
            "paused" => LaneView::Paused,
            "stopped" => LaneView::Stopped,
            _ if ended => LaneView::Gone,
            _ if has_job && stuck_run(entry) => LaneView::Halted,
            "running" => LaneView::Busy,
            _ if has_job => LaneView::Busy,
            "waiting"
                if entry["task"].as_str().is_some()
                    && entry["reason"].as_str() == Some(RUNNER_STARTS_TASK) =>
            {
                LaneView::Starting
            }
            _ => LaneView::Idle,
        }
    }

    /// The word the job's log uses for it.
    fn word(self) -> &'static str {
        match self {
            LaneView::Busy => "working",
            LaneView::Starting => "starting its task",
            LaneView::Idle => "idle",
            LaneView::Paused => "paused",
            LaneView::Halted => "halted",
            LaneView::Healing => "healing",
            LaneView::Stopped => "stopped",
            LaneView::Gone => "gone",
        }
    }
}

/// The lane of `kind` on a hosted engine: always its first.
pub fn lane_of(kind: &str) -> String {
    format!("{kind}-1")
}

/// Runs one job over `host` and returns its exit code. `log` receives the lines of the job's log.
pub fn run_job(
    host: &mut dyn JobHost,
    clock: &dyn JobClock,
    options: &JobOptions,
    log: &mut dyn FnMut(&str),
) -> i32 {
    let started = clock.now();
    let started_epoch = clock.epoch_secs();
    match &options.firing {
        Some(firing) => log(&format!(
            "github job: kind {}, firing {firing}",
            options.kind
        )),
        None => log(&format!("github job: kind {}", options.kind)),
    }
    if let Err(text) = host.start() {
        host.record("start", &text);
        log(
            "github job: the engine host did not start; see its log (engine-host-*.log in the logs directory)",
        );
        return EXIT_NOT_READY;
    }
    log("github job: the engine host serves");
    let code = run_started(host, clock, options, (started, started_epoch), log);
    match host.stop_host() {
        Ok(text) => {
            host.record("host stop", &text);
            log("github job: the engine host was stopped");
            code
        }
        Err(text) => {
            host.record("host stop", &text);
            log("github job: the engine host could not be stopped");
            if code == EXIT_AT_REST {
                EXIT_FAILED
            } else {
                code
            }
        }
    }
}

/// The most lines of a failed step's text the job log carries.
const FAILURE_TAIL_LINES: usize = 20;
/// The most bytes of a failed step's text the job log carries.
const FAILURE_TAIL_BYTES: usize = 4096;

/// Logs the tail of a failed step's text, scrubbed by the host before the cut so the cut cannot
/// split a secret, one line per `log` call prefixed with the step.
fn log_failure_tail(host: &dyn JobHost, step: &str, text: &str, log: &mut dyn FnMut(&str)) {
    let scrubbed = host.scrub(text);
    let lines: Vec<&str> = scrubbed.lines().collect();
    let tail = lines[lines.len().saturating_sub(FAILURE_TAIL_LINES)..].join("\n");
    let mut start = tail.len().saturating_sub(FAILURE_TAIL_BYTES);
    while !tail.is_char_boundary(start) {
        start += 1;
    }
    // A cut that lands mid-line drops the partial first line, unless it is the only line.
    if start > 0 && tail.as_bytes()[start - 1] != b'\n' {
        if let Some(next) = tail[start..].find('\n') {
            start += next + 1;
        }
    }
    for line in tail[start..].lines().filter(|line| !line.trim().is_empty()) {
        log(&format!("github job: {step}: {line}"));
    }
}

/// Everything between the host's start and its stop. `started` is when the job started, on the
/// clock and (when it has one) as epoch seconds.
fn run_started(
    host: &mut dyn JobHost,
    clock: &dyn JobClock,
    options: &JobOptions,
    (started, started_epoch): (Duration, Option<u64>),
    log: &mut dyn FnMut(&str),
) -> i32 {
    let timing = match host.hosted_status() {
        Ok(doc) => JobTiming::from_status_of_kind(&doc, &options.kind),
        Err(text) => {
            host.record("github status", &text);
            log("github job: the hosted settings could not be read");
            return EXIT_NOT_READY;
        }
    };
    // The job's hard cut as wall time, which the lane's nodes and checks read.
    let job_deadline = started_epoch.map(|epoch| epoch + timing.deadline.as_secs());
    let steps: [(
        &str,
        &str,
        fn(&mut dyn JobHost, &str) -> Result<String, String>,
    ); 3] = [
        ("give-back", "an earlier run's claim", |host, kind| {
            host.give_back(kind, Caller::Start, JobOutcome::AtRest, None)
        }),
        ("prepare", "the clones and credentials", |host, _| {
            host.prepare()
        }),
        ("preflight", "the runner preflight", |host, _| {
            host.preflight()
        }),
    ];
    for (step, what, call) in steps {
        match call(host, &options.kind) {
            Ok(text) => {
                host.record(step, &text);
                log(&format!("github job: {step}: done ({what})"));
            }
            Err(text) => {
                host.record(step, &text);
                log(&format!(
                    "github job: {step} failed ({what}); see the detail file in the state directory"
                ));
                log_failure_tail(host, step, &text, log);
                return EXIT_NOT_READY;
            }
        }
    }
    let mut trigger_run: Option<String> = None;
    if let Some(firing) = &options.firing {
        match host.fire_firing(firing) {
            Ok(Fired { text, run }) => {
                host.record("firing", &text);
                if text.starts_with("not fired") {
                    log(&format!("github job: firing: {text}"));
                } else {
                    log("github job: firing: done (the trigger)");
                }
                // The run is tracked in memory only, and only with run reporting on.
                if timing.run_reporting {
                    trigger_run = run.filter(|run| !run.is_empty());
                }
            }
            Err(text) => {
                // A claim that was taken is never fired again: the lane goes on.
                host.record("firing", &text);
                log(
                    "github job: firing failed (the trigger); see the detail file in the state directory",
                );
                log_failure_tail(host, "firing", &text, log);
            }
        }
    }
    if let Some(pick) = host.planned_pick(&options.kind) {
        // The driver never logs the unit's id (nor any task id or goal) itself.
        host.record("planned unit", &pick);
        log("github job: planned unit: set (the lane takes it first)");
    }
    if !start_lanes(host, clock, options, job_deadline, log) {
        return EXIT_NOT_READY;
    }
    let (code, outcome, pause_until) =
        watch(host, clock, options, &timing, started, trigger_run, log);
    match host.give_back(&options.kind, Caller::End, outcome, pause_until) {
        Ok(text) => {
            host.record("give-back", &text);
            log("github job: give-back: done (the job's end)");
            code
        }
        Err(text) => {
            host.record("give-back", &text);
            log("github job: give-back failed (the job's end); the claim stays for the next job");
            EXIT_FAILED
        }
    }
}

/// Starts the lane, trying again while the host is not ready for work yet (a restore at its start
/// holds work back) for up to [`READY_WAIT`]; whether it started.
fn start_lanes(
    host: &mut dyn JobHost,
    clock: &dyn JobClock,
    options: &JobOptions,
    job_deadline: Option<u64>,
    log: &mut dyn FnMut(&str),
) -> bool {
    let first = clock.now();
    loop {
        let (text, not_yet) = match host.start_lanes(&options.kind, job_deadline) {
            Ok(text) => {
                host.record("lanes start", &text);
                log("github job: lanes start: done (the lane)");
                return true;
            }
            Err(LanesStartError::NotYet(text)) => (text, true),
            Err(LanesStartError::Failed(text)) => (text, false),
        };
        host.record("lanes start", &text);
        if not_yet && clock.now().saturating_sub(first) < READY_WAIT {
            clock.sleep(options.poll);
            continue;
        }
        log(if not_yet {
            "github job: lanes start failed: the host was not ready for work in time"
        } else {
            "github job: lanes start failed (the lane); see the detail file in the state directory"
        });
        log_failure_tail(host, "lanes start", &text, log);
        // The lanes may have started their dispatcher before the refusal.
        if let Err(text) = host.stop_lanes() {
            host.record("lanes stop", &text);
        }
        return false;
    }
}

/// Polls the lane until it is at rest, stopping it when the rules say so. Answers the exit code
/// and how the job ended, for its give-back.
fn watch(
    host: &mut dyn JobHost,
    clock: &dyn JobClock,
    options: &JobOptions,
    timing: &JobTiming,
    started: Duration,
    mut trigger_run: Option<String>,
    log: &mut dyn FnMut(&str),
) -> (i32, JobOutcome, Option<u64>) {
    let lane = lane_of(&options.kind);
    // Whether the last probe said the trigger's run is live; the exits wait while it is.
    let mut trigger_live = false;
    let mut idle_since: Option<Duration> = None;
    let mut stop_sent = false;
    let mut failures = 0;
    let mut halted = false;
    // How the job's work was ended early (the deadline or a usage limit, the first that came),
    // with a usage limit's reset time.
    let mut ended: Option<(EndClass, Option<u64>)> = None;
    // Whether that early end is the run's own give-back ([`GIVE_BACK_KEY`]).
    let mut given_back_seen = false;
    let mut last: Option<LaneView> = None;
    // When the current streak of failed status reads began.
    let mut failing_since: Option<Duration> = None;
    // Whether any status read has succeeded in this job; a host that never answered and still
    // serves is wedged after WEDGED_STATUS_BOUND.
    let mut answered = false;
    let mut cancel_read_at: Option<Duration> = None;
    // What the host last said of the progress, recorded when it changes.
    let mut last_progress: Option<String> = None;
    // What the host last said of the evidence, recorded when it changes.
    let mut last_evidence: Option<String> = None;
    // When the lane was first read halted in its current halt.
    let mut halted_since: Option<Duration> = None;
    // Whether a probe said a heal is in flight in this halt.
    let mut heal_seen = false;
    // When a probe last said a heal is in flight in this halt.
    let mut heal_last_seen: Option<Duration> = None;
    let outcome = |code: i32, halted: bool, ended: Option<(EndClass, Option<u64>)>| match ended {
        Some((class, until)) => (code, JobOutcome::Ended(class), until),
        None if halted => (code, JobOutcome::Halted, None),
        None => (code, JobOutcome::AtRest, None),
    };
    loop {
        let (view, doc) = match host.lanes_status() {
            Ok(doc) => {
                failures = 0;
                failing_since = None;
                answered = true;
                (LaneView::of(&doc, &lane), doc)
            }
            Err(text) => {
                host.record("lanes status", &text);
                failures += 1;
                let first = *failing_since.get_or_insert(clock.now());
                let mut wedged = false;
                let give_up = if host.host_serving() {
                    let streak = clock.now().saturating_sub(first);
                    wedged = !answered && streak >= WEDGED_STATUS_BOUND;
                    // The blind streak never outlasts the job's own deadline, so the stop and
                    // the give-back still run before the job is cut.
                    wedged
                        || streak >= SLOW_STATUS_BOUND
                        || clock.now().saturating_sub(started) >= timing.deadline
                } else {
                    failures >= STATUS_FAILURES
                };
                if wedged {
                    // The host serves but never answered in this job: replace it, so the
                    // give-back and the host stop that follow go to a fresh host.
                    log("github job: the engine host serves but never answered; it is wedged");
                    host.record("host wedged", "no status read answered in this job");
                    match host.replace_host() {
                        Ok(text) => {
                            host.record("host replace", &text);
                            log("github job: replaced the wedged engine host");
                        }
                        Err(HostReplaceError(text)) => {
                            host.record("host replace", &text);
                            log("github job: the wedged engine host could not be replaced");
                        }
                    }
                }
                if give_up {
                    log("github job: the lanes' status could not be read; giving up");
                    if let Err(text) = host.stop_lanes() {
                        host.record("lanes stop", &text);
                    }
                    if let Some(run) = &trigger_run
                        && probe_trigger(host, run) == Some(true)
                    {
                        cancel_trigger(host, run, Some(EndClass::RunnerLost), log);
                    }
                    return (EXIT_FAILED, JobOutcome::Ended(EndClass::RunnerLost), None);
                }
                clock.sleep(options.poll);
                continue;
            }
        };
        let now = clock.now();
        // The trigger's run, asked about at each tick while it may be live: once it is known
        // ended it is not asked about again.
        if let Some(run) = &trigger_run {
            let probed = probe_trigger(host, run);
            trigger_live = probed == Some(true);
            if probed == Some(false) {
                trigger_run = None;
            }
        }
        // The progress of the live run, published by the host when it is due and changed. A
        // failure is recorded and dropped: the next tick publishes the newer state.
        let progress = host.progress(&options.kind).unwrap_or_else(|text| text);
        if last_progress.as_deref() != Some(progress.as_str()) {
            host.record("progress", &progress);
            last_progress = Some(progress);
        }
        // The evidence of the live run, the same way: the host writes it when due and changed; a
        // failed write is recorded and the loop goes on (the host offers it again later). Off,
        // nothing is recorded.
        let evidence = host.evidence(&options.kind).unwrap_or_else(|text| text);
        if evidence.trim_end() != crate::evidence::OFF_TEXT
            && last_evidence.as_deref() != Some(evidence.as_str())
        {
            host.record("evidence", &evidence);
            last_evidence = Some(evidence);
        }
        let cancelled = ended.is_none()
            && cancel_read_at.is_none_or(|at| now.saturating_sub(at) >= CANCEL_READ_EVERY)
            && {
                cancel_read_at = Some(now);
                match host.cancel_requested() {
                    Ok(found) => found,
                    Err(text) => {
                        host.record("cancel record", &text);
                        false
                    }
                }
            };
        if ended.is_none() {
            let limit = lane_entry(&doc, &lane).and_then(|entry| entry.get(USAGE_LIMIT_KEY));
            let logged_out = lane_entry(&doc, &lane)
                .and_then(|entry| entry.get(AGENT_LOGGED_OUT_KEY))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let given_back = given_back_class(&doc, &lane);
            let early = if cancelled {
                log("github job: a cancel record names this run: giving its task back");
                Some((EndClass::Cancelled, None))
            } else if let Some(class) = given_back {
                log(&format!(
                    "github job: the lane's run gives its task back ({})",
                    crate::finish::class_word(class)
                ));
                given_back_seen = true;
                Some((class, None))
            } else if let Some(limit) = limit {
                log("github job: the lane's run reached a usage limit: giving its task back");
                Some((EndClass::UsageLimit, limit["until"].as_u64()))
            } else if logged_out {
                // Paused like a usage limit with no reset time, but never counted toward a
                // halt: the task goes back uncounted and lane starts pause for the default
                // cool-down, after which the next job probes the agent again; a working token
                // then resumes with nothing to clear.
                log(
                    "github job: ALERT: the lane's agent is logged out: its agent token was \
                     refused or has expired; replace the agent token. Giving its task back and \
                     pausing lane starts",
                );
                Some((EndClass::AgentLoggedOut, None))
            } else if now.saturating_sub(started) >= timing.deadline {
                log("github job: the job's time is up (job_minutes - 20): giving its task back");
                Some((EndClass::JobTimeLimit, None))
            } else {
                None
            };
            if let Some((class, until)) = early {
                ended = Some((class, until));
                let live_trigger = trigger_run.as_deref().filter(|_| trigger_live);
                end_work(
                    host,
                    options,
                    &doc,
                    &lane,
                    class,
                    EndWork {
                        pause_until: until,
                        given_back: given_back_seen,
                        stop_sent,
                        live_trigger,
                        send_end: timing.run_reporting,
                    },
                    log,
                );
                stop_sent = true;
                // The trigger's run was cancelled with the lane's: the exits do not wait for it
                // (the job's deadline bounds every wait).
                trigger_run = None;
                trigger_live = false;
            }
        }
        // A halted lane whose run has a heal in flight stays busy until the heal ends, the heal
        // wait (from the first halted read of this halt) passes or the job's work was ended (its
        // deadline above); then the halt is final. Only a halted lane is asked about.
        // A heal starts a moment after the lane shows halted, so with self-healing on a halt is
        // not final for a short grace after its first read unless a probe already said no heal
        // is coming after having said yes; the grace counts as busy.
        let view = if view == LaneView::Halted {
            let since = *halted_since.get_or_insert(now);
            let waited = now.saturating_sub(since);
            if timing.self_healing && ended.is_none() && waited < timing.heal_wait {
                if heal_in_flight(host, options) {
                    heal_seen = true;
                    heal_last_seen = Some(now);
                    LaneView::Healing
                } else if !heal_seen && waited < HEAL_START_GRACE.min(timing.heal_wait) {
                    LaneView::Healing
                } else if heal_last_seen
                    .is_some_and(|at| now.saturating_sub(at) < HEAL_END_GRACE.min(timing.heal_wait))
                {
                    // The heal ended a moment ago: the lane flips to running in a poll or two.
                    LaneView::Healing
                } else {
                    LaneView::Halted
                }
            } else {
                LaneView::Halted
            }
        } else {
            halted_since = None;
            heal_seen = false;
            heal_last_seen = None;
            view
        };
        if last != Some(view) {
            host.record("lanes status", &doc.to_string());
            log(&format!("github job: lane {lane} is {}", view.word()));
            last = Some(view);
        }
        // The exits wait while the trigger's run is live, until the work is ended early.
        let waiting = trigger_live && ended.is_none();
        let reason = match view {
            LaneView::Halted => {
                halted = true;
                Some("the lane halted")
            }
            LaneView::Paused => Some("the lane is paused"),
            LaneView::Stopped | LaneView::Gone => {
                if !stop_sent {
                    // At rest without being asked: stop it anyway, so nothing new starts.
                    send_stop(host, "the lane is at rest", log);
                    stop_sent = true;
                }
                if !waiting {
                    let code = if halted { EXIT_FAILED } else { EXIT_AT_REST };
                    return outcome(code, halted, ended);
                }
                None
            }
            LaneView::Idle => {
                let since = *idle_since.get_or_insert(now);
                (!waiting && now.saturating_sub(since) >= timing.idle_exit)
                    .then_some("the lane is idle")
            }
            LaneView::Busy | LaneView::Starting | LaneView::Healing => {
                idle_since = None;
                None
            }
        };
        // A heal in flight is the lane's own work, not new work: no stop while it lasts.
        let reason = reason.or_else(|| {
            (view != LaneView::Healing && now.saturating_sub(started) >= timing.stop_new_work)
                .then_some("no new work after stop_new_work_minutes")
        });
        if let Some(reason) = reason
            && !stop_sent
        {
            stop_sent = true;
            if !send_stop(host, reason, log) {
                if let Some(run) = trigger_run.as_deref().filter(|_| trigger_live) {
                    // Nothing else ends the trigger's run: the host is about to stop under it.
                    cancel_trigger(
                        host,
                        run,
                        ended.is_none().then_some(EndClass::RunnerLost),
                        log,
                    );
                }
                return outcome(EXIT_FAILED, halted, ended);
            }
        }
        if stop_sent && !waiting && matches!(view, LaneView::Halted | LaneView::Paused) {
            // A halted or paused lane keeps its state after the stop: it is at rest.
            let code = if halted { EXIT_FAILED } else { EXIT_AT_REST };
            return outcome(code, halted, ended);
        }
        clock.sleep(options.poll);
    }
}

/// Whether the host says a heal for the run of the job's lane is in flight; a failed probe is
/// recorded and counts as no heal, so the halt is given back.
fn heal_in_flight(host: &mut dyn JobHost, options: &JobOptions) -> bool {
    match host.healing(&options.kind) {
        Ok(found) => found,
        Err(text) => {
            host.record("healing", &text);
            false
        }
    }
}

/// The entry of lane `lane` in a `lanes status --json` document.
fn lane_entry<'a>(doc: &'a Value, lane: &str) -> Option<&'a Value> {
    doc["lanes"]
        .as_array()?
        .iter()
        .find(|entry| entry["id"].as_str() == Some(lane))
}

/// What [`end_work`] knows besides the lane and the class.
struct EndWork<'a> {
    /// A usage limit's reset time, `None` when it named none (or the end is no usage limit).
    pause_until: Option<u64>,
    /// The early end is the run's own give-back ([`GIVE_BACK_KEY`]).
    given_back: bool,
    /// `lanes stop` was sent already.
    stop_sent: bool,
    /// The trigger's run when the last probe said it is live.
    live_trigger: Option<&'a str>,
    /// Run reporting is on: a time-limit cancel names its `end`.
    send_end: bool,
}

/// The class the lane's run gives its task back with ([`GIVE_BACK_KEY`]), when it does; a class
/// word not known is no give-back.
fn given_back_class(doc: &Value, lane: &str) -> Option<EndClass> {
    let entry = lane_entry(doc, lane)?.get(GIVE_BACK_KEY)?;
    crate::finish::parse_class(entry["class"].as_str()?)
}

/// The job's work ended early, at its deadline (`JobTimeLimit`), at a usage limit of its run
/// (`UsageLimit`), at a cancel record (`Cancelled`) or at its run's own give-back (`given_back`,
/// with the class the run named): `class` is set for the claim's release, the lane's live run
/// (as `doc` shows it) and the trigger's live run are cancelled and the lane stopped, so it comes
/// to rest and the job's give-back follows. A given-back run's cancel ends it as given back,
/// after the class is set and before the claim is released. With run reporting on, the cancels
/// of the job's own time limit name it as their end, and the trigger run's cancel at a usage limit
/// names the usage limit; the others are plain cancels. A step the
/// host refuses is recorded; the give-back still runs.
fn end_work(
    host: &mut dyn JobHost,
    options: &JobOptions,
    doc: &Value,
    lane: &str,
    class: EndClass,
    more: EndWork<'_>,
    log: &mut dyn FnMut(&str),
) {
    let (step, stop_reason) = match class {
        _ if more.given_back => ("give back", "the lane's run gives its task back"),
        EndClass::UsageLimit => ("usage limit", "the lane's run reached a usage limit"),
        EndClass::AgentLoggedOut => ("agent logged out", "the lane's agent is logged out"),
        EndClass::Cancelled => ("cancel request", "a cancel record names this run"),
        _ => ("time limit", "the job's time is up"),
    };
    match host.mark_end(&options.kind, class, more.pause_until) {
        Ok(text) => host.record(step, &text),
        Err(text) => {
            host.record(step, &text);
            log(&format!("github job: the {step} class could not be set"));
        }
    }
    if !more.stop_sent {
        send_stop(host, stop_reason, log);
    }
    let end =
        (more.send_end && !more.given_back && class == EndClass::JobTimeLimit).then_some(class);
    if let Some(run) = more.live_trigger {
        // A trigger run cut by a usage limit never gave its commit a verdict: naming the usage
        // limit lets the engine file it, so the commit is checked again.
        let trigger_end = end.or_else(|| {
            (more.send_end && !more.given_back && class == EndClass::UsageLimit).then_some(class)
        });
        cancel_trigger(host, run, trigger_end, log);
    }
    let run = lane_entry(doc, lane)
        .and_then(|entry| entry["run"].as_str())
        .filter(|run| !run.is_empty())
        .map(str::to_string);
    if let Some(run) = run {
        match cancel_with_end(host, &run, end) {
            Ok(text) => {
                host.record("cancel", &text);
                log("github job: the lane's live run was cancelled");
            }
            Err(text) => {
                host.record("cancel", &text);
                log("github job: the lane's live run could not be cancelled");
            }
        }
    }
}

/// Cancels `run` naming `end`; a host that refuses the `end` is asked again for a plain cancel.
fn cancel_with_end(
    host: &mut dyn JobHost,
    run: &str,
    end: Option<EndClass>,
) -> Result<String, String> {
    match host.cancel_run(run, end) {
        Err(text) if end.is_some() => {
            host.record("cancel", &text);
            host.cancel_run(run, None)
        }
        other => other,
    }
}

/// Cancels the trigger's run; a failure is recorded and the job goes on.
fn cancel_trigger(
    host: &mut dyn JobHost,
    run: &str,
    end: Option<EndClass>,
    log: &mut dyn FnMut(&str),
) {
    match cancel_with_end(host, run, end) {
        Ok(text) => {
            host.record("cancel trigger run", &text);
            log("github job: the trigger's live run was cancelled");
        }
        Err(text) => {
            host.record("cancel trigger run", &text);
            log("github job: the trigger's live run could not be cancelled");
        }
    }
}

/// Whether `run` is live, `None` when the probe failed (recorded; a failed probe counts as not
/// live).
fn probe_trigger(host: &mut dyn JobHost, run: &str) -> Option<bool> {
    match host.run_live(run) {
        Ok(live) => Some(live),
        Err(text) => {
            host.record("run live", &text);
            None
        }
    }
}

/// Sends `lanes stop`; whether it was taken.
fn send_stop(host: &mut dyn JobHost, reason: &str, log: &mut dyn FnMut(&str)) -> bool {
    match host.stop_lanes() {
        Ok(text) => {
            host.record("lanes stop", &text);
            log(&format!("github job: lanes stop sent: {reason}"));
            true
        }
        Err(text) => {
            host.record("lanes stop", &text);
            log("github job: lanes stop was refused");
            false
        }
    }
}
