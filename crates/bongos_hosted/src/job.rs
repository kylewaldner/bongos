//! The driver of `github job`: one hosted job, run in the foreground on a runner.
//!
//! The driver starts the engine host of the project checkout (its output goes to its log file in
//! the logs directory, never to the job's log) and waits until it serves, gives back a claim an
//! earlier run left on this engine's lane, sends `github prepare` (the clones, the credential
//! helpers and the engine-only secrets), runs the runner preflight (the profile's install actions,
//! then verify), and starts the one lane of its kind (`lanes start --only-kind <kind>`). It then
//! polls `lanes status --json` and sends `lanes stop` when the lane has been idle with no job for
//! `idle_exit_seconds`, as soon as it is halted or paused, or once `stop_new_work_minutes` have
//! passed since the job started. When the lane is at rest it stops the host and exits.
//!
//! Idleness is judged from the lane's status alone: a lane that waits with no job (for a task
//! held elsewhere, or one that waits on a dependency) counts as idle, so such a task does not keep
//! the job alive. A lane that holds its task while this runner starts the task's worktree
//! ([`RUNNER_STARTS_TASK`]) is not idle: its work is about to begin. The dispatcher's own
//! "nothing left" (`lanes.exit_when_idle`) is not used.
//!
//! The job's log holds the driver's phases and the lane's state words only: no task id, goal,
//! run or answer text of the host reaches it. What the host said when a step failed goes to the
//! host's detail file through [`JobHost::record`].
//!
//! Exit codes: [`EXIT_AT_REST`] when the lane came to rest, [`EXIT_FAILED`] when the lane halted
//! or a step after the lanes started failed, [`EXIT_NOT_READY`] when the host, the give-back, the
//! preparation, the preflight or the lane start did not succeed.

use std::time::Duration;

use serde_json::Value;

/// The lane came to rest: it stopped (or paused) at a job boundary.
pub const EXIT_AT_REST: i32 = 0;
/// The lane halted, or the host could not be read or stopped.
pub const EXIT_FAILED: i32 = 1;
/// The job never started working: the host, the give-back, the preparation, the preflight or the
/// lane start failed.
pub const EXIT_NOT_READY: i32 = 3;

/// The wait reason of a lane on a runner that holds its task while it starts the task's worktree.
pub const RUNNER_STARTS_TASK: &str = "starting the task's worktree on this runner";

/// How many status reads in a row may fail before the job gives up.
pub const STATUS_FAILURES: u32 = 5;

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
}

impl JobTiming {
    /// The timing of the `timing` table of a `github status --json` document; the defaults of the
    /// hosted settings for a key it lacks.
    pub fn from_status(doc: &Value) -> Self {
        let defaults = bongos_hosted_model::Timing::default();
        let number = |key: &str, default: u32| {
            doc["timing"][key]
                .as_u64()
                .map_or(u64::from(default), |value| value)
        };
        Self {
            idle_exit: Duration::from_secs(number("idle_exit_seconds", defaults.idle_exit_seconds)),
            stop_new_work: Duration::from_secs(
                60 * number("stop_new_work_minutes", defaults.stop_new_work_minutes),
            ),
        }
    }
}

/// What the driver asks of the engine host. Every method returns the host's answer text, or the
/// text of what went wrong; the driver never writes either to the job's log.
pub trait JobHost {
    /// Starts the engine host of the checkout and returns once it serves.
    fn start(&mut self) -> Result<(), String>;
    /// The `github status --json` document.
    fn hosted_status(&mut self) -> Result<Value, String>;
    /// Gives back a claim this engine's lane of `kind` still holds from an earlier run.
    fn give_back(&mut self, kind: &str) -> Result<String, String>;
    /// `github prepare`.
    fn prepare(&mut self) -> Result<String, String>;
    /// The runner preflight: the profile's install actions, then verify.
    fn preflight(&mut self) -> Result<String, String>;
    /// `lanes start --only-kind <kind>`.
    fn start_lanes(&mut self, kind: &str) -> Result<String, LanesStartError>;
    /// `lanes status --json`.
    fn lanes_status(&mut self) -> Result<Value, String>;
    /// `lanes stop`.
    fn stop_lanes(&mut self) -> Result<String, String>;
    /// Stops the engine host at its job boundary.
    fn stop_host(&mut self) -> Result<String, String>;
    /// Keeps `text` (what the host said about `step`) in the host's detail file, out of the
    /// job's log.
    fn record(&mut self, step: &str, text: &str);
}

/// The driver's clock.
pub trait JobClock {
    /// The time since an arbitrary fixed point.
    fn now(&self) -> Duration;
    /// Waits `duration` before the next status read.
    fn sleep(&self, duration: Duration);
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
    Stopped,
    /// The status names no such lane, or the dispatcher's run ended.
    Gone,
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
    let code = run_started(host, clock, options, started, log);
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

/// Everything between the host's start and its stop.
fn run_started(
    host: &mut dyn JobHost,
    clock: &dyn JobClock,
    options: &JobOptions,
    started: Duration,
    log: &mut dyn FnMut(&str),
) -> i32 {
    let timing = match host.hosted_status() {
        Ok(doc) => JobTiming::from_status(&doc),
        Err(text) => {
            host.record("github status", &text);
            log("github job: the hosted settings could not be read");
            return EXIT_NOT_READY;
        }
    };
    let steps: [(
        &str,
        &str,
        fn(&mut dyn JobHost, &str) -> Result<String, String>,
    ); 3] = [
        ("give-back", "an earlier run's claim", |host, kind| {
            host.give_back(kind)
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
                return EXIT_NOT_READY;
            }
        }
    }
    if !start_lanes(host, clock, options, log) {
        return EXIT_NOT_READY;
    }
    watch(host, clock, options, &timing, started, log)
}

/// Starts the lane, trying again while the host is not ready for work yet (a restore at its start
/// holds work back) for up to [`READY_WAIT`]; whether it started.
fn start_lanes(
    host: &mut dyn JobHost,
    clock: &dyn JobClock,
    options: &JobOptions,
    log: &mut dyn FnMut(&str),
) -> bool {
    let first = clock.now();
    loop {
        let (text, not_yet) = match host.start_lanes(&options.kind) {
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
        // The lanes may have started their dispatcher before the refusal.
        if let Err(text) = host.stop_lanes() {
            host.record("lanes stop", &text);
        }
        return false;
    }
}

/// Polls the lane until it is at rest, stopping it when the rules say so.
fn watch(
    host: &mut dyn JobHost,
    clock: &dyn JobClock,
    options: &JobOptions,
    timing: &JobTiming,
    started: Duration,
    log: &mut dyn FnMut(&str),
) -> i32 {
    let lane = lane_of(&options.kind);
    let mut idle_since: Option<Duration> = None;
    let mut stop_sent = false;
    let mut failures = 0;
    let mut halted = false;
    let mut last: Option<LaneView> = None;
    loop {
        let (view, doc) = match host.lanes_status() {
            Ok(doc) => {
                failures = 0;
                (LaneView::of(&doc, &lane), doc)
            }
            Err(text) => {
                host.record("lanes status", &text);
                failures += 1;
                if failures >= STATUS_FAILURES {
                    log("github job: the lanes' status could not be read; giving up");
                    return EXIT_FAILED;
                }
                clock.sleep(options.poll);
                continue;
            }
        };
        if last != Some(view) {
            host.record("lanes status", &doc.to_string());
            log(&format!("github job: lane {lane} is {}", view.word()));
            last = Some(view);
        }
        let now = clock.now();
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
                }
                return if halted { EXIT_FAILED } else { EXIT_AT_REST };
            }
            LaneView::Idle => {
                let since = *idle_since.get_or_insert(now);
                (now.saturating_sub(since) >= timing.idle_exit).then_some("the lane is idle")
            }
            LaneView::Busy | LaneView::Starting => {
                idle_since = None;
                None
            }
        };
        let reason = reason.or_else(|| {
            (now.saturating_sub(started) >= timing.stop_new_work)
                .then_some("no new work after stop_new_work_minutes")
        });
        if let Some(reason) = reason
            && !stop_sent
        {
            stop_sent = true;
            if !send_stop(host, reason, log) {
                return EXIT_FAILED;
            }
        }
        if stop_sent && matches!(view, LaneView::Halted | LaneView::Paused) {
            // A halted or paused lane keeps its state after the stop: it is at rest.
            return if halted { EXIT_FAILED } else { EXIT_AT_REST };
        }
        clock.sleep(options.poll);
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
