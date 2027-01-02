use std::cell::Cell;
use std::collections::VecDeque;
use std::time::Duration;

use bongos_hosted_model::note::EndClass;
use serde_json::{Value, json};

use crate::evidence::{Begin, EvidenceWriter, Outcome as EvidenceOutcome};
use crate::finish::{Caller, GiveBackRequest, JobOutcome, class_word, give_back};
use crate::job::{
    AGENT_LOGGED_OUT_KEY, EXIT_AT_REST, EXIT_FAILED, EXIT_NOT_READY, Fired, GIVE_BACK_KEY,
    HostReplaceError, JobClock, JobHost, JobOptions, JobTiming, LaneView, LanesStartError,
    READY_WAIT, RUNNER_STARTS_TASK, SLOW_STATUS_BOUND, STATUS_FAILURES, USAGE_LIMIT_KEY,
    WEDGED_STATUS_BOUND, run_job,
};
use crate::progress::WriteResult;

/// A goal and a task id the fake host puts in every answer; the job's log must never hold them.
const TASK_TEXT: &str = "Write the secret billing note";
const TASK_ID: &str = "4f1c2b9e-task-id";

/// A clock that moves only when the driver sleeps.
struct FakeClock {
    now: Cell<Duration>,
    /// The wall time at the clock's zero, in seconds since the epoch; none by default.
    epoch: Option<u64>,
}

impl FakeClock {
    fn new() -> Self {
        Self {
            now: Cell::new(Duration::ZERO),
            epoch: None,
        }
    }

    /// A clock whose zero is `epoch` seconds since the epoch.
    fn at_epoch(epoch: u64) -> Self {
        Self {
            epoch: Some(epoch),
            ..Self::new()
        }
    }
}

impl JobClock for FakeClock {
    fn now(&self) -> Duration {
        self.now.get()
    }

    fn sleep(&self, duration: Duration) {
        self.now.set(self.now.get() + duration);
    }

    fn epoch_secs(&self) -> Option<u64> {
        self.epoch.map(|epoch| epoch + self.now.get().as_secs())
    }
}

/// A host that records each call and answers from scripts.
#[derive(Default)]
struct FakeHost {
    calls: Vec<String>,
    /// The `lanes status` documents, in order; the last one repeats.
    statuses: VecDeque<Result<Value, String>>,
    fail: Option<String>,
    timing: Option<(u64, u64)>,
    /// `job_minutes` of the hosted status; its default when `None`.
    job_minutes: Option<u64>,
    /// Extra `timing` keys (`unit_minutes`, `unit_minutes_by_kind`) merged into the hosted status.
    unit_timing: Option<Value>,
    recorded: Vec<String>,
    /// How many status reads to answer before the lane stops after a stop was sent.
    stopped_after_stop: Option<Value>,
    stop_sent: bool,
    /// How many `lanes start` calls answer that the host is not ready yet.
    not_ready_starts: u32,
    /// When set, the end give-back runs the real give-back over these seams.
    seams: Option<crate::finish_tests::Fake>,
    /// How many times the driver asked the host for the live run's progress.
    progress_calls: u32,
    /// The progress request fails.
    progress_fails: bool,
    /// Whether the cancel record exists (read from the seams' remote when there are seams).
    cancel_found: bool,
    /// The cancel record cannot be read.
    cancel_read_fails: bool,
    /// The engine host process is alive and serving.
    serving: bool,
    /// How many times the cancel record was read, and when (the fake clock's time).
    cancel_reads: Vec<Duration>,
    now: Option<std::rc::Rc<Cell<Duration>>>,
    /// How many times the driver asked the host to write the evidence.
    evidence_calls: u32,
    /// The host's evidence writer and its store, while self-healing is on.
    evidence: Option<FakeEvidence>,
    /// The answers of the healing probe, in order; the last one repeats; none answers no.
    healing: VecDeque<Result<bool, String>>,
    /// How many times the driver asked whether a heal is in flight.
    healing_calls: u32,
    /// `self_healing.heal_wait_minutes` of the hosted status; its default when `None`.
    heal_wait_minutes: Option<u64>,
    /// The status doc says `self_healing.enabled` is false.
    self_healing_off: bool,
    /// The status doc says `run_reporting` is true.
    run_reporting: bool,
    /// The id of the run the trigger's firing started; none when it started nothing.
    trigger_run: Option<String>,
    /// The answers of the run-live probe, in order; the last one repeats; none answers no.
    live: VecDeque<Result<bool, String>>,
    /// A cancel that names an `end` is refused.
    refuse_end: bool,
    /// The unit the host says the pass planned for the job; asked about only when set.
    planned: Option<String>,
    /// Secret values the host's scrub knows (with the task text and id).
    secrets: Vec<String>,
    /// Text appended to the failure of the step named by `fail`.
    fail_detail: String,
    /// The reset time each `mark-end` carried, in order.
    mark_end_until: Vec<Option<u64>>,
    /// The job deadline each `lanes start` carried, in order.
    job_deadlines: Vec<Option<u64>>,
}

/// The host side of the evidence while self-healing is on: the real writer over a store that
/// keeps one record whole, and a run whose record changes at every tick.
struct FakeEvidence {
    writer: EvidenceWriter,
    /// The ticks seen, which the run's record names (it grows every tick).
    ticks: u32,
    /// The record the store holds.
    stored: Option<String>,
    /// When each write that took was made, by the fake clock.
    written_at: Vec<Duration>,
    /// What each write that took carried, in order.
    written: Vec<String>,
    /// How many writes fail before one takes.
    fail_writes: u32,
}

impl FakeEvidence {
    fn every(minutes: u32) -> Self {
        Self {
            writer: EvidenceWriter::new(minutes),
            ticks: 0,
            stored: None,
            written_at: Vec::new(),
            written: Vec::new(),
            fail_writes: 0,
        }
    }

    fn tick(&mut self, now: Duration) -> Result<String, String> {
        self.ticks += 1;
        let current = format!("run = \"run-1\"\nticks = {}\n", self.ticks);
        match self.writer.begin(now.as_secs(), Some(&current), false) {
            Begin::Skip(outcome) => Ok(outcome.text()),
            Begin::Write(record) => {
                let result = if self.fail_writes > 0 {
                    self.fail_writes -= 1;
                    WriteResult::Failed("the swap was refused".to_string())
                } else {
                    self.stored = Some(record.clone());
                    self.written_at.push(now);
                    self.written.push(record.clone());
                    WriteResult::Written
                };
                self.writer.finish(record, &result);
                match EvidenceOutcome::from(result) {
                    failed @ EvidenceOutcome::Failed(_) => Err(failed.text()),
                    outcome => Ok(outcome.text()),
                }
            }
        }
    }
}

impl FakeHost {
    fn answer(&mut self, call: &str) -> Result<String, String> {
        self.calls.push(call.to_string());
        if self.fail.as_deref() == Some(call) {
            Err(format!(
                "{call} refused for task {TASK_ID} ({TASK_TEXT}){}",
                self.fail_detail
            ))
        } else {
            Ok(format!("{call} done for task {TASK_ID} ({TASK_TEXT})"))
        }
    }
}

impl JobHost for FakeHost {
    fn start(&mut self) -> Result<(), String> {
        self.answer("start").map(|_| ())
    }

    fn hosted_status(&mut self) -> Result<Value, String> {
        self.answer("github status")?;
        let (idle, stop) = self.timing.unwrap_or((120, 210));
        let job = self.job_minutes.unwrap_or(330);
        let mut doc = json!({ "timing": {
            "idle_exit_seconds": idle,
            "stop_new_work_minutes": stop,
            "job_minutes": job,
        } });
        if let Some(Value::Object(extra)) = &self.unit_timing {
            for (key, value) in extra {
                doc["timing"][key] = value.clone();
            }
        }
        if self.run_reporting {
            doc["run_reporting"] = json!(true);
        }
        // Self-healing is on when a wait or a probe answer is set, unless `self_healing_off`.
        if self.heal_wait_minutes.is_some() || !self.healing.is_empty() {
            doc["self_healing"] = json!({
                "enabled": !self.self_healing_off,
                "heal_wait_minutes": self.heal_wait_minutes.unwrap_or(45),
            });
        }
        Ok(doc)
    }

    fn give_back(
        &mut self,
        kind: &str,
        caller: Caller,
        outcome: JobOutcome,
        pause_until: Option<u64>,
    ) -> Result<String, String> {
        assert_eq!(kind, "build");
        match caller {
            Caller::Start => {
                assert_eq!(outcome, JobOutcome::AtRest);
                assert_eq!(pause_until, None);
                self.answer("give-back")
            }
            _ => {
                if let Some(seams) = self.seams.as_mut() {
                    let request = GiveBackRequest {
                        caller,
                        outcome,
                        pause_until,
                        now: 0,
                        no_reset_pause_minutes: 30,
                        max_pause_minutes: 360,
                    };
                    give_back(seams, &request).map_err(|error| error.to_string())?;
                }
                let word = match outcome {
                    JobOutcome::AtRest => "at rest",
                    JobOutcome::Halted => "halted",
                    JobOutcome::Deferred => "deferred",
                    JobOutcome::Ended(class) => class_word(class),
                };
                let until = pause_until.map_or(String::new(), |until| format!(" until {until}"));
                self.answer(&format!("give-back {} {word}{until}", caller.word()))
            }
        }
    }

    fn mark_end(
        &mut self,
        kind: &str,
        class: EndClass,
        pause_until: Option<u64>,
    ) -> Result<String, String> {
        assert_eq!(kind, "build");
        self.mark_end_until.push(pause_until);
        self.answer(&format!("mark-end {}", class_word(class)))
    }

    fn cancel_run(&mut self, run: &str, end: Option<EndClass>) -> Result<String, String> {
        match end {
            Some(class) => {
                let call = format!("cancel {run} end {}", class_word(class));
                if self.refuse_end {
                    self.calls.push(call);
                    return Err("an end is not taken".to_string());
                }
                self.answer(&call)
            }
            None => self.answer(&format!("cancel {run}")),
        }
    }

    fn run_live(&mut self, run: &str) -> Result<bool, String> {
        self.calls.push(format!("run-live {run}"));
        let next = if self.live.len() > 1 {
            self.live.pop_front()
        } else {
            self.live.front().cloned()
        };
        next.unwrap_or(Ok(false))
    }

    fn progress(&mut self, kind: &str) -> Result<String, String> {
        assert_eq!(kind, "build");
        self.progress_calls += 1;
        if self.progress_fails {
            Err(format!("progress refused for task {TASK_ID}"))
        } else {
            Ok("progress written".to_string())
        }
    }

    fn evidence(&mut self, kind: &str) -> Result<String, String> {
        assert_eq!(kind, "build");
        self.evidence_calls += 1;
        let now = self.now.as_ref().map_or(Duration::ZERO, |now| now.get());
        match self.evidence.as_mut() {
            Some(evidence) => evidence.tick(now),
            // The real host answers with the command's stdout, a trailing newline included.
            None => Ok(format!("{}\n", crate::evidence::OFF_TEXT)),
        }
    }

    fn healing(&mut self, kind: &str) -> Result<bool, String> {
        assert_eq!(kind, "build");
        self.healing_calls += 1;
        let next = if self.healing.len() > 1 {
            self.healing.pop_front()
        } else {
            self.healing.front().cloned()
        };
        next.unwrap_or(Ok(false))
    }

    fn cancel_requested(&mut self) -> Result<bool, String> {
        self.cancel_reads
            .push(self.now.as_ref().map_or(Duration::ZERO, |now| now.get()));
        if self.cancel_read_fails {
            return Err("the remote cannot be reached".to_string());
        }
        Ok(self
            .seams
            .as_ref()
            .map_or(self.cancel_found, |seams| seams.cancel_record))
    }

    fn prepare(&mut self) -> Result<String, String> {
        self.answer("prepare")
    }

    fn preflight(&mut self) -> Result<String, String> {
        self.answer("preflight")
    }

    fn fire_firing(&mut self, firing: &str) -> Result<Fired, String> {
        let text = self.answer(&format!("fire {firing}"))?;
        Ok(Fired {
            text,
            run: self.trigger_run.clone(),
        })
    }

    fn planned_pick(&mut self, kind: &str) -> Option<String> {
        assert_eq!(kind, "build");
        let pick = self.planned.clone()?;
        self.calls.push("planned pick".to_string());
        Some(pick)
    }

    fn start_lanes(
        &mut self,
        kind: &str,
        job_deadline: Option<u64>,
    ) -> Result<String, LanesStartError> {
        assert_eq!(kind, "build");
        self.job_deadlines.push(job_deadline);
        if self.not_ready_starts > 0 {
            self.not_ready_starts -= 1;
            self.calls.push("lanes start".to_string());
            return Err(LanesStartError::NotYet(format!(
                "restoring, holding {TASK_TEXT}"
            )));
        }
        self.answer("lanes start").map_err(LanesStartError::Failed)
    }

    fn lanes_status(&mut self) -> Result<Value, String> {
        self.calls.push("lanes status".to_string());
        if self.stop_sent
            && let Some(doc) = &self.stopped_after_stop
        {
            return Ok(doc.clone());
        }
        let next = if self.statuses.len() > 1 {
            self.statuses.pop_front()
        } else {
            self.statuses.front().cloned()
        };
        next.unwrap_or_else(|| Ok(status("idle", None)))
    }

    fn stop_lanes(&mut self) -> Result<String, String> {
        self.stop_sent = true;
        self.answer("lanes stop")
    }

    fn host_serving(&mut self) -> bool {
        self.serving
    }

    fn replace_host(&mut self) -> Result<String, HostReplaceError> {
        self.answer("replace host").map_err(HostReplaceError)
    }

    fn stop_host(&mut self) -> Result<String, String> {
        self.answer("host stop")
    }

    fn record(&mut self, step: &str, text: &str) {
        self.recorded.push(format!("{step}: {text}"));
    }

    fn scrub(&self, text: &str) -> String {
        // The real host scrubs only secrets and private names. This fake additionally masks the
        // task text and id so the older no-task-text assertions keep checking the tail path.
        // In production the host guards task text by never putting it in a failure message of
        // these steps. Tests of secrets assert on `secrets` alone.
        let mut secrets = self.secrets.clone();
        secrets.push(TASK_TEXT.to_string());
        secrets.push(TASK_ID.to_string());
        crate::scrub::Scrub::new(secrets, Vec::<String>::new(), None).text(text)
    }
}

/// A status document whose lane `build-1` is in `state`, working on a run when `run` is set. The
/// lane always names the task and its goal, as the real document does.
fn status(state: &str, run: Option<&str>) -> Value {
    json!({
        "schema": "lanes-status 1",
        "header": { "dispatcher": "running" },
        "lanes": [{
            "id": "build-1",
            "kind": "build",
            "state": state,
            "reason": format!("waiting on {TASK_TEXT}"),
            "task": TASK_ID,
            "goal": TASK_TEXT,
            "run": run,
        }],
    })
}

/// A status document whose lane `build-1` holds its task and waits for this runner to start it.
fn starting_its_task() -> Value {
    let mut doc = status("waiting", None);
    doc["lanes"][0]["reason"] = json!(RUNNER_STARTS_TASK);
    doc
}

fn options() -> JobOptions {
    JobOptions {
        kind: "build".to_string(),
        poll: Duration::from_secs(2),
        firing: None,
    }
}

/// Runs the job; its exit code and its log.
fn run(host: &mut FakeHost, clock: &FakeClock) -> (i32, Vec<String>) {
    let mut log = Vec::new();
    let code = run_job(host, clock, &options(), &mut |line| {
        log.push(line.to_string())
    });
    (code, log)
}

fn assert_no_task_text(log: &[String]) {
    for line in log {
        assert!(
            !line.contains(TASK_TEXT),
            "task text in the job log: {line}"
        );
        assert!(!line.contains(TASK_ID), "a task id in the job log: {line}");
    }
}

#[test]
fn job_runs_the_steps_in_order_and_stops_an_idle_lane() {
    let mut host = FakeHost {
        statuses: VecDeque::from([
            Ok(status("running", Some("run-1"))),
            Ok(status("running", Some("run-1"))),
            Ok(status("idle", None)),
        ]),
        stopped_after_stop: Some(status("stopped", None)),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    let before_poll: Vec<&str> = host
        .calls
        .iter()
        .map(String::as_str)
        .filter(|call| *call != "lanes status")
        .collect();
    assert_eq!(
        before_poll,
        [
            "start",
            "github status",
            "give-back",
            "prepare",
            "preflight",
            "lanes start",
            "lanes stop",
            "give-back end at rest",
            "host stop",
        ]
    );
    // The lane was idle from the third read on; it was stopped once idle_exit_seconds passed.
    let idle_from = Duration::from_secs(4);
    assert!(clock.now() >= idle_from + Duration::from_secs(120));
    assert!(clock.now() <= idle_from + Duration::from_secs(124));
    assert!(
        log.iter().any(|line| line.contains("the lane is idle")),
        "{log:#?}"
    );
}

#[test]
fn job_reads_the_planned_unit_before_its_lane_starts_and_keeps_its_id_out_of_the_log() {
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(status("idle", None))]),
        stopped_after_stop: Some(status("stopped", None)),
        planned: Some("bugs-12-id".to_string()),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    let steps: Vec<&str> = host
        .calls
        .iter()
        .map(String::as_str)
        .filter(|call| ["preflight", "planned pick", "lanes start"].contains(call))
        .collect();
    assert_eq!(steps, ["preflight", "planned pick", "lanes start"]);
    assert!(
        log.iter().any(|line| line.contains("planned unit")),
        "{log:#?}"
    );
    assert!(
        log.iter().all(|line| !line.contains("bugs-12-id")),
        "{log:#?}"
    );
    assert!(
        host.recorded
            .contains(&"planned unit: bugs-12-id".to_string()),
        "{:#?}",
        host.recorded
    );
}

#[test]
fn job_without_a_planned_unit_logs_none_and_starts_its_lane_as_before() {
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(status("idle", None))]),
        stopped_after_stop: Some(status("stopped", None)),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert!(!host.calls.contains(&"planned pick".to_string()));
    assert!(
        log.iter().all(|line| !line.contains("planned unit")),
        "{log:#?}"
    );
    assert!(host.calls.contains(&"lanes start".to_string()));
}

#[test]
fn job_with_a_busy_lane_stops_at_stop_new_work_minutes() {
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(status("running", Some("run-1")))]),
        stopped_after_stop: Some(status("stopped", None)),
        timing: Some((30, 10)),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST);
    assert!(clock.now() >= Duration::from_secs(600));
    assert!(clock.now() <= Duration::from_secs(604));
    assert!(
        log.iter()
            .any(|line| line.contains("no new work after stop_new_work_minutes")),
        "{log:#?}"
    );
    assert_eq!(
        host.calls
            .iter()
            .filter(|call| *call == "lanes stop")
            .count(),
        1
    );
}

#[test]
fn job_ends_failed_when_the_lane_halts_and_at_rest_when_it_pauses() {
    for (state, want) in [("halted", EXIT_FAILED), ("paused", EXIT_AT_REST)] {
        let mut host = FakeHost {
            statuses: VecDeque::from([
                Ok(status("running", Some("run-1"))),
                Ok(status(state, None)),
            ]),
            ..FakeHost::default()
        };
        let clock = FakeClock::new();
        let (code, log) = run(&mut host, &clock);
        assert_eq!(code, want, "{state}: {log:#?}");
        assert!(host.calls.contains(&"lanes stop".to_string()), "{state}");
        assert_eq!(host.calls.last().map(String::as_str), Some("host stop"));
        // Stopped as soon as it showed the state, not after idle_exit_seconds.
        assert!(clock.now() < Duration::from_secs(10), "{state}");
    }
}

#[test]
fn job_exits_not_ready_when_a_step_before_the_lanes_fails() {
    for step in ["give-back", "prepare", "preflight", "lanes start"] {
        let mut host = FakeHost {
            fail: Some(step.to_string()),
            ..FakeHost::default()
        };
        let clock = FakeClock::new();
        let (code, log) = run(&mut host, &clock);
        assert_eq!(code, EXIT_NOT_READY, "{step}: {log:#?}");
        assert!(!host.calls.contains(&"lanes status".to_string()), "{step}");
        assert_eq!(host.calls.last().map(String::as_str), Some("host stop"));
        assert_no_task_text(&log);
        assert!(
            host.recorded
                .iter()
                .any(|line| line.starts_with(&format!("{step}: ")) && line.contains(TASK_TEXT)),
            "{step}: the host's text was not kept: {:#?}",
            host.recorded
        );
    }
}

const TOKEN: &str = "ghp_exampletoken123";

fn failing_host(step: &str, detail: String) -> FakeHost {
    FakeHost {
        fail: Some(step.to_string()),
        fail_detail: detail,
        secrets: vec![TOKEN.to_string()],
        ..FakeHost::default()
    }
}

fn run_with_firing(host: &mut FakeHost) -> Vec<String> {
    host.statuses.push_back(Ok(status("stopped", None)));
    let mut log = Vec::new();
    let options = JobOptions {
        firing: Some("nightly-7".to_string()),
        ..options()
    };
    run_job(host, &FakeClock::new(), &options, &mut |line| {
        log.push(line.to_string())
    });
    log
}

fn assert_clean(log: &[String]) {
    for line in log {
        assert!(!line.contains(TOKEN), "a secret in the job log: {line}");
    }
}

#[test]
fn job_log_carries_the_scrubbed_cause_of_a_failed_step() {
    for step in [
        "give-back",
        "prepare",
        "preflight",
        "lanes start",
        "fire nightly-7",
    ] {
        let mut host = failing_host(
            step,
            format!("\ntoken {TOKEN} in use\ninstall step exited 1"),
        );
        let log = if step.starts_with("fire") {
            run_with_firing(&mut host)
        } else {
            run(&mut host, &FakeClock::new()).1
        };
        assert!(
            log.iter()
                .any(|line| line.contains("install step exited 1")),
            "{step}: the cause is missing: {log:#?}"
        );
        assert_clean(&log);
    }
}

#[test]
fn job_log_bounds_the_failure_tail() {
    for step in ["give-back", "prepare", "preflight", "lanes start"] {
        let detail: String = (0..100)
            .map(|n| format!("\nline {n} of the failure"))
            .collect();
        let mut host = failing_host(step, detail);
        let (_, log) = run(&mut host, &FakeClock::new());
        let prefix = format!("github job: {step}: ");
        let tail: Vec<&String> = log.iter().filter(|l| l.starts_with(&prefix)).collect();
        assert!(!tail.is_empty(), "{step}: no tail: {log:#?}");
        assert!(tail.len() <= 20, "{step}: {} tail lines", tail.len());
        assert!(tail.iter().any(|l| l.contains("line 99 of the failure")));
        assert!(!tail.iter().any(|l| l.contains("line 10 of the failure")));
        let bytes: usize = tail.iter().map(|l| l.len() - prefix.len()).sum();
        assert!(bytes <= 4096, "{step}: {bytes} tail bytes");
    }
}

#[test]
fn job_log_bounds_the_failure_tail_in_bytes() {
    // Twenty lines of 300 bytes: more than the byte cap, so the cap cuts the tail.
    let detail: String = (0..20)
        .map(|n| format!("\nlong {n:02} {}", "x".repeat(300)))
        .collect();
    let mut host = failing_host("prepare", detail);
    let (_, log) = run(&mut host, &FakeClock::new());
    let prefix = "github job: prepare: ";
    let tail: Vec<&String> = log.iter().filter(|l| l.starts_with(prefix)).collect();
    assert!(!tail.is_empty(), "{log:#?}");
    assert!(
        tail.iter().all(|l| l[prefix.len()..].starts_with("long ")),
        "a partial first line was kept: {log:#?}"
    );
    assert!(tail.iter().any(|l| l.contains("long 19 ")), "{log:#?}");
    assert!(!tail.iter().any(|l| l.contains("long 00 ")), "{log:#?}");
    let bytes: usize = tail.iter().map(|l| l.len() - prefix.len()).sum();
    assert!(bytes <= 4096, "{bytes} tail bytes");
}

#[test]
fn job_log_never_shows_part_of_a_secret_at_the_cut() {
    let detail = format!("\n{}{TOKEN}{}", "a".repeat(1000), "b".repeat(4096 - 5));
    let mut host = failing_host("prepare", detail);
    let (_, log) = run(&mut host, &FakeClock::new());
    assert!(log.iter().any(|l| l.contains("bbbb")), "{log:#?}");
    for line in &log {
        for from in 0..=TOKEN.len() - 3 {
            let fragment = &TOKEN[from..];
            assert!(!line.contains(fragment), "part of a secret: {line}");
        }
    }
}

#[test]
fn job_exits_not_ready_when_the_host_does_not_start() {
    let mut host = FakeHost {
        fail: Some("start".to_string()),
        ..FakeHost::default()
    };
    let (code, log) = run(&mut host, &FakeClock::new());
    assert_eq!(code, EXIT_NOT_READY);
    assert_eq!(host.calls, ["start"]);
    assert_no_task_text(&log);
}

#[test]
fn job_fails_when_the_status_cannot_be_read() {
    let mut host = FakeHost {
        statuses: VecDeque::from([Err(format!("no answer about {TASK_TEXT}"))]),
        ..FakeHost::default()
    };
    let (code, log) = run(&mut host, &FakeClock::new());
    assert_eq!(code, EXIT_FAILED);
    let reads = host
        .calls
        .iter()
        .filter(|call| *call == "lanes status")
        .count();
    assert_eq!(reads, STATUS_FAILURES as usize);
    assert_no_task_text(&log);
}

#[test]
fn job_tolerates_slow_status_reads_while_the_host_is_alive() {
    let mut statuses: VecDeque<Result<Value, String>> = (0..STATUS_FAILURES * 2)
        .map(|_| Err("no answer".to_string()))
        .collect();
    statuses.push_back(Ok(status("stopped", None)));
    let mut host = FakeHost {
        serving: true,
        statuses,
        ..FakeHost::default()
    };
    let (code, _) = run(&mut host, &FakeClock::new());
    assert_ne!(code, EXIT_FAILED);
    assert_eq!(code, EXIT_AT_REST);
    let first_stop = host.calls.iter().position(|call| call == "lanes stop");
    let last_read = host.calls.iter().rposition(|call| call == "lanes status");
    assert!(first_stop.is_none() || first_stop > last_read);
}

#[test]
fn job_gives_up_after_the_bound_when_the_host_is_alive_but_never_answers() {
    // The host answered once, so it is slow, not wedged: it keeps SLOW_STATUS_BOUND.
    let mut host = FakeHost {
        serving: true,
        statuses: VecDeque::from([
            Ok(status("running", Some("run-1"))),
            Err("no answer".to_string()),
        ]),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, _) = run(&mut host, &clock);
    assert_eq!(code, EXIT_FAILED);
    assert!(clock.now() >= SLOW_STATUS_BOUND);
    assert!(host.calls.iter().any(|call| call == "lanes stop"));
}

#[test]
fn job_replaces_a_wedged_host_that_serves_but_never_answered_and_gives_back_from_the_fresh_one() {
    let mut host = FakeHost {
        serving: true,
        statuses: VecDeque::from([Err("no answer".to_string())]),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_FAILED);
    assert!(clock.now() >= WEDGED_STATUS_BOUND);
    assert!(clock.now() < SLOW_STATUS_BOUND);
    let replaced = host.calls.iter().position(|call| call == "replace host");
    let given_back = host
        .calls
        .iter()
        .rposition(|call| call.starts_with("give-back end"));
    assert!(replaced.is_some(), "calls: {:?}", host.calls);
    assert!(given_back > replaced, "calls: {:?}", host.calls);
    assert!(host.calls.iter().any(|call| call == "lanes stop"));
    assert!(
        log.iter().any(|line| line.contains("wedged")),
        "log: {log:?}"
    );
    assert_no_task_text(&log);
}

#[test]
fn job_keeps_the_slow_bound_for_a_host_that_answered_once_then_fails() {
    let mut host = FakeHost {
        serving: true,
        statuses: VecDeque::from([
            Ok(status("running", Some("run-1"))),
            Err("no answer".to_string()),
        ]),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, _) = run(&mut host, &clock);
    assert_eq!(code, EXIT_FAILED);
    assert!(clock.now() >= SLOW_STATUS_BOUND);
    assert!(!host.calls.iter().any(|call| call == "replace host"));
}

#[test]
fn job_gives_up_at_its_deadline_when_the_host_is_alive_but_never_answers() {
    // job_minutes 21: the deadline is one minute in, well before SLOW_STATUS_BOUND.
    let mut host = FakeHost {
        serving: true,
        statuses: VecDeque::from([Err("no answer".to_string())]),
        timing: Some((30, 15)),
        job_minutes: Some(21),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, _) = run(&mut host, &clock);
    assert_eq!(code, EXIT_FAILED);
    assert!(clock.now() >= Duration::from_secs(60));
    assert!(clock.now() < SLOW_STATUS_BOUND);
    assert!(host.calls.iter().any(|call| call == "lanes stop"));
}

#[test]
fn job_stops_the_lane_when_it_gives_up_on_a_dead_host() {
    let mut host = FakeHost {
        serving: false,
        statuses: VecDeque::from([Err("no answer".to_string())]),
        ..FakeHost::default()
    };
    let (code, _) = run(&mut host, &FakeClock::new());
    assert_eq!(code, EXIT_FAILED);
    let reads = host
        .calls
        .iter()
        .filter(|call| *call == "lanes status")
        .count();
    assert_eq!(reads, STATUS_FAILURES as usize);
    assert!(host.calls.iter().any(|call| call == "lanes stop"));
}

#[test]
fn job_fails_when_the_host_cannot_be_stopped_after_a_clean_rest() {
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(status("stopped", None))]),
        fail: Some("host stop".to_string()),
        ..FakeHost::default()
    };
    let (code, _) = run(&mut host, &FakeClock::new());
    assert_eq!(code, EXIT_FAILED);
}

#[test]
fn job_a_task_waiting_on_a_dependency_does_not_keep_the_job_alive() {
    // The lane waits (its task waits on another task) with no job: that is idle, so the job ends
    // after idle_exit_seconds, though the dispatcher's own "nothing left" would count the task.
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(status("waiting", None))]),
        stopped_after_stop: Some(status("stopped", None)),
        timing: Some((60, 210)),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert!(clock.now() >= Duration::from_secs(60));
    assert!(clock.now() < Duration::from_secs(70), "{:?}", clock.now());
}

#[test]
fn job_log_holds_no_task_text() {
    let mut host = FakeHost {
        statuses: VecDeque::from([
            Ok(status("running", Some("run-1"))),
            Ok(status("waiting", Some("run-1"))),
            Ok(status("halted", None)),
        ]),
        ..FakeHost::default()
    };
    let (code, log) = run(&mut host, &FakeClock::new());
    assert_eq!(code, EXIT_FAILED);
    assert!(!log.is_empty());
    assert_no_task_text(&log);
}

#[test]
fn job_lane_view_reads_the_status_document() {
    assert_eq!(
        LaneView::of(&status("running", Some("r")), "build-1"),
        LaneView::Busy
    );
    assert_eq!(
        LaneView::of(&status("waiting", Some("r")), "build-1"),
        LaneView::Busy
    );
    assert_eq!(
        LaneView::of(&status("waiting", None), "build-1"),
        LaneView::Idle
    );
    assert_eq!(
        LaneView::of(&status("idle", None), "build-1"),
        LaneView::Idle
    );
    assert_eq!(
        LaneView::of(&status("stopped", None), "build-1"),
        LaneView::Stopped
    );
    assert_eq!(
        LaneView::of(&status("idle", None), "other-1"),
        LaneView::Gone
    );
    assert_eq!(
        LaneView::of(&starting_its_task(), "build-1"),
        LaneView::Starting
    );
    // The same wait with no task held is idle.
    let mut no_task = starting_its_task();
    no_task["lanes"][0]["task"] = Value::Null;
    assert_eq!(LaneView::of(&no_task, "build-1"), LaneView::Idle);
    let mut ended = status("idle", None);
    ended["header"]["dispatcher"] = json!("ended");
    assert_eq!(LaneView::of(&ended, "build-1"), LaneView::Gone);
    // A run whose lifecycle is stuck counts as halted; an environment wait stays busy.
    for lifecycle in ["halted", "waitingonyou"] {
        assert_eq!(
            LaneView::of(&running_with_lifecycle(lifecycle), "build-1"),
            LaneView::Halted,
            "{lifecycle}"
        );
    }
    assert_eq!(
        LaneView::of(
            &running_with_lifecycle("running: Waiting on environment..."),
            "build-1"
        ),
        LaneView::Busy
    );
}

#[test]
fn job_with_unit_minutes_stops_new_work_earlier() {
    // job_minutes 330 puts the deadline at 310 minutes; a 120 minute unit must start by 190.
    let doc = json!({ "timing": {
        "job_minutes": 330, "stop_new_work_minutes": 210, "unit_minutes": 120
    } });
    assert_eq!(
        JobTiming::from_status(&doc).stop_new_work,
        Duration::from_secs(190 * 60)
    );
    // A unit that fits before stop_new_work_minutes changes nothing; 0 is off.
    let short = json!({ "timing": {
        "job_minutes": 330, "stop_new_work_minutes": 210, "unit_minutes": 60
    } });
    assert_eq!(
        JobTiming::from_status(&short).stop_new_work,
        Duration::from_secs(210 * 60)
    );
    let off = json!({ "timing": {
        "job_minutes": 330, "stop_new_work_minutes": 210, "unit_minutes": 0
    } });
    assert_eq!(
        JobTiming::from_status(&off).stop_new_work,
        Duration::from_secs(210 * 60)
    );
}

#[test]
fn job_unit_minutes_by_kind_takes_a_short_unit_late_and_skips_a_long_one() {
    // The deadline is 310 minutes. A 45 minute step may start until 265; a 190 minute finish
    // only until 120; a kind with no entry uses the global unit_minutes (here 60, so 250).
    let doc = json!({ "timing": {
        "job_minutes": 330, "stop_new_work_minutes": 300, "unit_minutes": 60,
        "unit_minutes_by_kind": { "step": 45, "finish": 190 }
    } });
    let stop = |kind: &str| JobTiming::from_status_of_kind(&doc, kind).stop_new_work;
    assert_eq!(stop("step"), Duration::from_secs(265 * 60));
    assert_eq!(stop("finish"), Duration::from_secs(120 * 60));
    assert_eq!(stop("other"), Duration::from_secs(250 * 60));
    // Without the table the global number is unchanged.
    assert_eq!(
        JobTiming::from_status(&doc).stop_new_work,
        Duration::from_secs(250 * 60)
    );
}

#[test]
fn job_stops_new_work_at_the_unit_minutes_of_its_own_kind() {
    // Deadline 310 minutes. The global 190 minute unit would stop new work at 120; the
    // "build" entry (45) at 265, which is what run_job must use for a build job.
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(status("running", Some("run-1")))]),
        stopped_after_stop: Some(status("stopped", None)),
        timing: Some((30, 300)),
        unit_timing: Some(json!({
            "unit_minutes": 190,
            "unit_minutes_by_kind": { "build": 45, "finish": 190 }
        })),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert!(clock.now() >= Duration::from_secs(265 * 60));
    assert!(clock.now() <= Duration::from_secs(265 * 60 + 4));
    assert!(
        log.iter()
            .any(|line| line.contains("no new work after stop_new_work_minutes")),
        "{log:#?}"
    );
}

#[test]
fn job_unit_minutes_by_kind_zero_turns_the_bound_off_for_that_kind() {
    let doc = json!({ "timing": {
        "job_minutes": 330, "stop_new_work_minutes": 300, "unit_minutes": 60,
        "unit_minutes_by_kind": { "step": 0 }
    } });
    assert_eq!(
        JobTiming::from_status_of_kind(&doc, "step").stop_new_work,
        Duration::from_secs(300 * 60)
    );
    assert_eq!(
        JobTiming::from_status_of_kind(&doc, "other").stop_new_work,
        Duration::from_secs(250 * 60)
    );
}

#[test]
fn job_timing_reads_the_status_document_with_defaults() {
    let timing = JobTiming::from_status(&json!({
        "timing": { "idle_exit_seconds": 5, "stop_new_work_minutes": 2 }
    }));
    assert_eq!(timing.idle_exit, Duration::from_secs(5));
    assert_eq!(timing.stop_new_work, Duration::from_secs(120));
    let defaults = JobTiming::from_status(&json!({}));
    assert_eq!(defaults.idle_exit, Duration::from_secs(120));
    assert_eq!(defaults.stop_new_work, Duration::from_secs(210 * 60));
}

#[test]
fn job_timing_reads_the_heal_wait_with_its_default() {
    let timing = JobTiming::from_status(&json!({
        "self_healing": { "enabled": true, "heal_wait_minutes": 7 }
    }));
    assert_eq!(timing.heal_wait, Duration::from_secs(7 * 60));
    assert!(timing.self_healing);
    let defaults = JobTiming::from_status(&json!({ "timing": { "job_minutes": 90 } }));
    assert_eq!(defaults.heal_wait, Duration::from_secs(45 * 60));
    assert!(!defaults.self_healing);
}

/// The lines of `log` that name the lane's state, in order, with repeats folded.
fn lane_states(log: &[String]) -> Vec<String> {
    let mut states: Vec<String> = Vec::new();
    for line in log {
        if let Some(state) = line.strip_prefix("github job: lane build-1 is ")
            && states.last().map(String::as_str) != Some(state)
        {
            states.push(state.to_string());
        }
    }
    states
}

#[test]
fn job_heal_a_healed_lane_goes_back_to_work_and_the_job_ends_at_rest() {
    let mut statuses = VecDeque::from([Ok(status("running", Some("run-1")))]);
    for _ in 0..5 {
        statuses.push_back(Ok(status("halted", None)));
    }
    for _ in 0..3 {
        statuses.push_back(Ok(status("running", Some("run-1"))));
    }
    statuses.push_back(Ok(status("idle", None)));
    let mut host = FakeHost {
        statuses,
        stopped_after_stop: Some(status("stopped", None)),
        timing: Some((30, 210)),
        healing: VecDeque::from([Ok(true)]),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert_eq!(
        lane_states(&log),
        ["working", "healing", "working", "idle", "stopped"],
        "{log:#?}"
    );
    // Asked only while the lane was halted.
    assert_eq!(host.healing_calls, 5);
    let stops: Vec<&String> = log
        .iter()
        .filter(|line| line.contains("lanes stop sent"))
        .collect();
    assert_eq!(stops.len(), 1, "{log:#?}");
    assert!(stops[0].ends_with("the lane is idle"), "{log:#?}");
    assert!(
        host.calls.contains(&"give-back end at rest".to_string()),
        "{:?}",
        host.calls
    );
    assert!(!host.calls.iter().any(|call| call.contains("halted")));
    assert_no_task_text(&log);
}

#[test]
fn job_heal_in_flight_is_not_stopped_at_stop_new_work_minutes() {
    // stop_new_work is one minute in; the heal runs until the five-minute wait passes.
    let mut host = FakeHost {
        statuses: VecDeque::from([
            Ok(status("running", Some("run-1"))),
            Ok(status("halted", None)),
        ]),
        timing: Some((30, 1)),
        heal_wait_minutes: Some(5),
        healing: VecDeque::from([Ok(true)]),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_FAILED, "{log:#?}");
    let stops: Vec<&String> = log
        .iter()
        .filter(|line| line.contains("lanes stop sent"))
        .collect();
    assert_eq!(stops.len(), 1, "{log:#?}");
    assert!(stops[0].ends_with("the lane halted"), "{log:#?}");
    assert!(clock.now() >= Duration::from_secs(302), "{:?}", clock.now());
}

#[test]
fn job_heal_past_the_heal_wait_gives_the_lane_back_halted() {
    let mut host = FakeHost {
        statuses: VecDeque::from([
            Ok(status("running", Some("run-1"))),
            Ok(status("halted", None)),
        ]),
        heal_wait_minutes: Some(1),
        healing: VecDeque::from([Ok(true)]),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_FAILED, "{log:#?}");
    assert_eq!(
        lane_states(&log),
        ["working", "healing", "halted"],
        "{log:#?}"
    );
    // Halted from 2 s on; the wait of a minute passed at 62 s.
    assert!(clock.now() >= Duration::from_secs(62), "{:?}", clock.now());
    assert!(clock.now() <= Duration::from_secs(66), "{:?}", clock.now());
    assert!(
        host.calls.contains(&"give-back end halted".to_string()),
        "{:?}",
        host.calls
    );
    assert_no_task_text(&log);
}

#[test]
fn job_heal_the_deadline_wins_over_a_heal_in_flight() {
    // job_minutes 21: the deadline is one minute in, long before the heal wait.
    let mut host = FakeHost {
        statuses: VecDeque::from([
            Ok(status("running", Some("run-1"))),
            Ok(status("halted", None)),
        ]),
        timing: Some((30, 15)),
        job_minutes: Some(21),
        healing: VecDeque::from([Ok(true)]),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_FAILED, "{log:#?}");
    assert_eq!(
        lane_states(&log),
        ["working", "healing", "halted"],
        "{log:#?}"
    );
    assert!(clock.now() >= Duration::from_secs(60), "{:?}", clock.now());
    assert!(clock.now() <= Duration::from_secs(64), "{:?}", clock.now());
    assert!(
        host.calls
            .contains(&"give-back end job-time-limit".to_string()),
        "{:?}",
        host.calls
    );
    assert!(host.calls.contains(&"mark-end job-time-limit".to_string()));
    assert_no_task_text(&log);
}

#[test]
fn job_heal_with_no_heal_appearing_in_the_grace_gives_back_the_halt() {
    let mut host = FakeHost {
        statuses: VecDeque::from([
            Ok(status("running", Some("run-1"))),
            Ok(status("halted", None)),
        ]),
        heal_wait_minutes: Some(45),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_FAILED, "{log:#?}");
    // Probed on every poll of the grace, and no stop was sent before it ran out.
    assert!(host.healing_calls >= 5, "{}", host.healing_calls);
    assert_eq!(
        lane_states(&log),
        ["working", "healing", "halted"],
        "{log:#?}"
    );
    let grace = crate::job::HEAL_START_GRACE;
    assert!(clock.now() >= grace, "{:?}", clock.now());
    assert!(
        clock.now() <= grace + Duration::from_secs(6),
        "{:?}",
        clock.now()
    );
    assert!(host.calls.contains(&"give-back end halted".to_string()));
}

#[test]
fn job_heal_appearing_one_poll_after_the_halt_is_waited_for() {
    let mut statuses = VecDeque::from([Ok(status("running", Some("run-1")))]);
    for _ in 0..4 {
        statuses.push_back(Ok(status("halted", None)));
    }
    for _ in 0..3 {
        statuses.push_back(Ok(status("running", Some("run-1"))));
    }
    statuses.push_back(Ok(status("idle", None)));
    let mut host = FakeHost {
        statuses,
        stopped_after_stop: Some(status("stopped", None)),
        timing: Some((30, 210)),
        // The first halted read probes no, the next one yes.
        healing: VecDeque::from([Ok(false), Ok(true)]),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert_eq!(
        lane_states(&log),
        ["working", "healing", "working", "idle", "stopped"],
        "{log:#?}"
    );
    assert!(host.calls.contains(&"give-back end at rest".to_string()));
    assert!(!host.calls.iter().any(|call| call.contains("halted")));
}

#[test]
fn job_heal_seen_in_one_halt_gives_the_next_halt_its_own_start_grace() {
    // A first halt with a heal, the lane back at work, then a second halt with no heal coming:
    // the second halt waits the start grace again (the first halt's sighting is forgotten)
    // instead of being given back at its first read.
    let mut statuses = VecDeque::from([Ok(status("running", Some("run-1")))]);
    for _ in 0..3 {
        statuses.push_back(Ok(status("halted", None)));
    }
    for _ in 0..2 {
        statuses.push_back(Ok(status("running", Some("run-1"))));
    }
    statuses.push_back(Ok(status("halted", None)));
    let mut host = FakeHost {
        statuses,
        heal_wait_minutes: Some(45),
        healing: VecDeque::from([Ok(true), Ok(true), Ok(true), Ok(false)]),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_FAILED, "{log:#?}");
    assert_eq!(
        lane_states(&log),
        ["working", "healing", "working", "healing", "halted"],
        "{log:#?}"
    );
    // Three probes in the first halt, then one on every poll of the second halt's grace.
    assert!(host.healing_calls >= 3 + 5, "{}", host.healing_calls);
    assert!(host.calls.contains(&"give-back end halted".to_string()));
}

#[test]
fn job_heal_marker_clearing_a_poll_before_the_lane_runs_does_not_give_the_lane_back() {
    let mut statuses = VecDeque::from([Ok(status("running", Some("run-1")))]);
    // Halted while the heal runs, one more halted read after its marker cleared.
    for _ in 0..4 {
        statuses.push_back(Ok(status("halted", None)));
    }
    for _ in 0..3 {
        statuses.push_back(Ok(status("running", Some("run-1"))));
    }
    statuses.push_back(Ok(status("idle", None)));
    let mut host = FakeHost {
        statuses,
        stopped_after_stop: Some(status("stopped", None)),
        timing: Some((30, 210)),
        healing: VecDeque::from([Ok(true), Ok(true), Ok(true), Ok(false)]),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert_eq!(
        lane_states(&log),
        ["working", "healing", "working", "idle", "stopped"],
        "{log:#?}"
    );
    assert!(host.calls.contains(&"give-back end at rest".to_string()));
    assert!(!host.calls.iter().any(|call| call.contains("halted")));
}

#[test]
fn job_heal_ended_for_good_gives_the_halt_back_after_the_end_grace() {
    let mut host = FakeHost {
        statuses: VecDeque::from([
            Ok(status("running", Some("run-1"))),
            Ok(status("halted", None)),
        ]),
        heal_wait_minutes: Some(45),
        healing: VecDeque::from([Ok(true), Ok(false)]),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_FAILED, "{log:#?}");
    assert!(
        clock.now() >= crate::job::HEAL_END_GRACE,
        "{:?}",
        clock.now()
    );
    assert!(
        clock.now() <= crate::job::HEAL_END_GRACE + Duration::from_secs(8),
        "{:?}",
        clock.now()
    );
    assert!(host.calls.contains(&"give-back end halted".to_string()));
}

#[test]
fn job_heal_with_self_healing_off_never_probes_and_a_halt_exits_at_once() {
    let mut host = FakeHost {
        statuses: VecDeque::from([
            Ok(status("running", Some("run-1"))),
            Ok(status("halted", None)),
        ]),
        heal_wait_minutes: Some(45),
        self_healing_off: true,
        healing: VecDeque::from([Ok(true)]),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_FAILED, "{log:#?}");
    assert_eq!(host.healing_calls, 0);
    assert_eq!(lane_states(&log), ["working", "halted"], "{log:#?}");
    assert!(clock.now() < Duration::from_secs(10), "{:?}", clock.now());
    assert!(host.calls.contains(&"give-back end halted".to_string()));
}

#[test]
fn job_heal_a_failed_probe_counts_as_no_heal() {
    let mut host = FakeHost {
        statuses: VecDeque::from([
            Ok(status("running", Some("run-1"))),
            Ok(status("halted", None)),
        ]),
        healing: VecDeque::from([Err(format!("probe refused for task {TASK_ID}"))]),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_FAILED, "{log:#?}");
    // The grace still applies: the failed probe is retried until it runs out.
    assert_eq!(
        lane_states(&log),
        ["working", "healing", "halted"],
        "{log:#?}"
    );
    assert!(
        clock.now() >= crate::job::HEAL_START_GRACE,
        "{:?}",
        clock.now()
    );
    assert!(host.calls.contains(&"give-back end halted".to_string()));
    assert!(
        host.recorded
            .iter()
            .any(|line| line.starts_with("healing: probe refused")),
        "{:?}",
        host.recorded
    );
    assert_no_task_text(&log);
}

#[test]
fn job_waits_for_the_host_to_be_ready_before_the_lane_starts() {
    let mut host = FakeHost {
        not_ready_starts: 3,
        statuses: VecDeque::from([Ok(status("stopped", None))]),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    let starts = host
        .calls
        .iter()
        .filter(|call| *call == "lanes start")
        .count();
    assert_eq!(starts, 4);
    assert_no_task_text(&log);
}

#[test]
fn job_hands_its_lanes_the_epoch_of_its_deadline_fixed_at_its_start() {
    // Two starts answer not ready, so the clock moves before the start that takes.
    let mut host = FakeHost {
        not_ready_starts: 2,
        statuses: VecDeque::from([Ok(status("stopped", None))]),
        ..FakeHost::default()
    };
    let clock = FakeClock::at_epoch(1_700_000_000);
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    // job_minutes 330 less the 20 minute margin: the cut is 310 minutes after the job started.
    let deadline = Some(1_700_000_000 + 310 * 60);
    assert_eq!(host.job_deadlines, [deadline, deadline, deadline]);
}

#[test]
fn job_with_a_clock_that_has_no_wall_time_hands_its_lanes_no_deadline() {
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(status("stopped", None))]),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert_eq!(host.job_deadlines, [None]);
}

#[test]
fn job_exits_not_ready_when_the_host_never_becomes_ready() {
    let mut host = FakeHost {
        not_ready_starts: u32::MAX,
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_NOT_READY, "{log:#?}");
    assert!(clock.now() >= READY_WAIT);
    assert!(clock.now() <= READY_WAIT + Duration::from_secs(2));
    assert!(!host.calls.contains(&"lanes status".to_string()));
    assert_eq!(host.calls.last().map(String::as_str), Some("host stop"));
}

#[test]
fn job_a_lane_starting_its_task_is_not_idle() {
    // The lane claimed its task and waits for this runner to start the task's worktree for longer
    // than idle_exit_seconds; then its job runs, then it is idle. It is stopped only after the
    // idle time that followed the job.
    let mut statuses = VecDeque::new();
    for _ in 0..50 {
        statuses.push_back(Ok(starting_its_task()));
    }
    statuses.push_back(Ok(status("running", Some("run-1"))));
    statuses.push_back(Ok(status("idle", None)));
    let mut host = FakeHost {
        statuses,
        stopped_after_stop: Some(status("stopped", None)),
        timing: Some((60, 210)),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    // 50 reads 2 seconds apart starting (100 s, past idle_exit_seconds), one running, then idle
    // from 102 s on: stopped 60 s later.
    let idle_from = Duration::from_secs(102);
    assert!(
        clock.now() >= idle_from + Duration::from_secs(60),
        "{:?}",
        clock.now()
    );
    assert!(
        clock.now() <= idle_from + Duration::from_secs(64),
        "{:?}",
        clock.now()
    );
    assert!(
        log.iter().any(|line| line.contains("is starting its task")),
        "{log:#?}"
    );
    assert!(
        log.iter().any(|line| line.contains("the lane is idle")),
        "{log:#?}"
    );
    assert_no_task_text(&log);
}

#[test]
fn job_at_its_deadline_sets_the_time_limit_cancels_the_live_run_and_gives_back() {
    // job_minutes 21: the deadline is one minute in, long before stop_new_work_minutes.
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(status("running", Some("run-1")))]),
        stopped_after_stop: Some(status("stopped", None)),
        timing: Some((30, 15)),
        job_minutes: Some(21),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert!(clock.now() >= Duration::from_secs(60));
    assert!(clock.now() <= Duration::from_secs(64), "{:?}", clock.now());
    let after_start: Vec<&str> = host
        .calls
        .iter()
        .map(String::as_str)
        .filter(|call| *call != "lanes status")
        .skip_while(|call| *call != "lanes start")
        .collect();
    assert_eq!(
        after_start,
        [
            "lanes start",
            "mark-end job-time-limit",
            "lanes stop",
            "cancel run-1",
            "give-back end job-time-limit",
            "host stop",
        ]
    );
    assert_no_task_text(&log);
}

#[test]
fn job_end_gives_back_a_halted_lane_as_halted() {
    let mut host = FakeHost {
        statuses: VecDeque::from([
            Ok(status("running", Some("run-1"))),
            Ok(status("halted", None)),
        ]),
        ..FakeHost::default()
    };
    let (code, _) = run(&mut host, &FakeClock::new());
    assert_eq!(code, EXIT_FAILED);
    assert!(
        host.calls.contains(&"give-back end halted".to_string()),
        "{:?}",
        host.calls
    );
    assert!(!host.calls.iter().any(|call| call.starts_with("cancel")));
}

/// A running lane with a run whose status document reports `run_lifecycle`.
fn running_with_lifecycle(run_lifecycle: &str) -> Value {
    let mut doc = status("running", Some("run-1"));
    doc["lanes"][0]["run_lifecycle"] = json!(run_lifecycle);
    doc
}

#[test]
fn job_gives_back_a_running_lane_whose_run_lifecycle_is_halted_or_waiting_on_you() {
    for lifecycle in ["halted", "waitingonyou"] {
        let mut host = FakeHost {
            statuses: VecDeque::from([Ok(running_with_lifecycle(lifecycle))]),
            stopped_after_stop: Some(status("stopped", None)),
            timing: Some((30, 10)),
            ..FakeHost::default()
        };
        let clock = FakeClock::new();
        let (code, log) = run(&mut host, &clock);
        assert_eq!(code, EXIT_FAILED, "{lifecycle}: {log:#?}");
        assert!(
            clock.now() < Duration::from_secs(10),
            "{lifecycle}: {:?}",
            clock.now()
        );
        assert!(
            host.calls.contains(&"lanes stop".to_string()),
            "{lifecycle}: {:?}",
            host.calls
        );
        assert!(
            host.calls.contains(&"give-back end halted".to_string()),
            "{lifecycle}: {:?}",
            host.calls
        );
        assert!(!host.calls.iter().any(|call| call.starts_with("cancel")));
    }
}

#[test]
fn job_fails_when_its_end_give_back_fails_and_still_stops_the_host() {
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(status("stopped", None))]),
        fail: Some("give-back end at rest".to_string()),
        ..FakeHost::default()
    };
    let (code, log) = run(&mut host, &FakeClock::new());
    assert_eq!(code, EXIT_FAILED, "{log:#?}");
    assert_eq!(host.calls.last().map(String::as_str), Some("host stop"));
    assert_no_task_text(&log);
}

#[test]
fn job_timing_puts_the_deadline_twenty_minutes_before_job_minutes() {
    let timing = JobTiming::from_status(&json!({ "timing": { "job_minutes": 90 } }));
    assert_eq!(timing.deadline, Duration::from_secs(70 * 60));
    let defaults = JobTiming::from_status(&json!({}));
    assert_eq!(defaults.deadline, Duration::from_secs(310 * 60));
    // A job shorter than the margin still gets a minute.
    let short = JobTiming::from_status(&json!({ "timing": { "job_minutes": 15 } }));
    assert_eq!(short.deadline, Duration::from_secs(60));
}

#[test]
fn job_at_a_usage_limit_gives_back_its_task_and_pauses_lane_starts_until_the_reset() {
    let mut limited = status("running", Some("run-1"));
    limited["lanes"][0][USAGE_LIMIT_KEY] = json!({ "until": 1_700 });
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(status("running", Some("run-1"))), Ok(limited)]),
        stopped_after_stop: Some(status("stopped", None)),
        seams: Some(crate::finish_tests::Fake::holding(
            crate::finish_tests::run("7", 1),
            crate::finish_tests::run("7", 1),
        )),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    // Ended at the read that showed the limit, not at the deadline or stop_new_work_minutes.
    assert!(clock.now() < Duration::from_secs(10), "{:?}", clock.now());
    let after_start: Vec<&str> = host
        .calls
        .iter()
        .map(String::as_str)
        .filter(|call| *call != "lanes status")
        .skip_while(|call| *call != "lanes start")
        .collect();
    assert_eq!(
        after_start,
        [
            "lanes start",
            "mark-end usage-limit",
            "lanes stop",
            "cancel run-1",
            "give-back end usage-limit until 1700",
            "host stop",
        ]
    );
    // The class the lane's own release writes knows the reset time.
    assert_eq!(host.mark_end_until, [Some(1_700)]);
    let seams = host.seams.as_ref().unwrap();
    assert_eq!(seams.pause, Some(1_700), "the pause is written");
    let record = seams.record.clone().unwrap();
    assert_eq!(record.owner, None, "the claim is released");
    assert!(!record.halted);
    let note = record.note.unwrap();
    assert_eq!(note.class, EndClass::UsageLimit);
    assert_eq!(note.attempts, 0, "a usage limit is not a try");
    assert_no_task_text(&log);
}

#[test]
fn job_whose_agent_is_logged_out_gives_back_its_task_pauses_lane_starts_and_names_the_agent_token()
{
    let mut logged_out = status("running", Some("run-1"));
    logged_out["lanes"][0][AGENT_LOGGED_OUT_KEY] = json!(true);
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(status("running", Some("run-1"))), Ok(logged_out)]),
        stopped_after_stop: Some(status("stopped", None)),
        seams: Some(crate::finish_tests::Fake::holding(
            crate::finish_tests::run("7", 1),
            crate::finish_tests::run("7", 1),
        )),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    // Ended at the read that showed the logged-out agent, not at the deadline.
    assert!(clock.now() < Duration::from_secs(10), "{:?}", clock.now());
    let after_start: Vec<&str> = host
        .calls
        .iter()
        .map(String::as_str)
        .filter(|call| *call != "lanes status")
        .skip_while(|call| *call != "lanes start")
        .collect();
    assert_eq!(
        after_start,
        [
            "lanes start",
            "mark-end agent-logged-out",
            "lanes stop",
            "cancel run-1",
            "give-back end agent-logged-out",
            "host stop",
        ]
    );
    // No reset time: the short default pause (`no_reset_pause_minutes`, 30 here) from the
    // give-back's time, after which the next job probes the token again.
    assert_eq!(host.mark_end_until, [None]);
    let seams = host.seams.as_ref().unwrap();
    assert_eq!(
        seams.pause,
        Some(30 * 60),
        "lane starts are paused for a cool-down"
    );
    let reason = seams.pause_written.clone().unwrap().reason.unwrap();
    assert!(reason.contains("agent token"), "{reason}");
    let record = seams.record.clone().unwrap();
    assert_eq!(record.owner, None, "the claim is released");
    assert!(!record.halted);
    let note = record.note.unwrap();
    assert_eq!(note.attempts, 0, "a logged-out agent is not a try");
    // The alert names what a person must replace.
    assert!(
        log.iter().any(|line| line.contains("agent token")),
        "{log:#?}"
    );
    assert_no_task_text(&log);
}

#[test]
fn jobs_whose_agent_stays_logged_out_never_halt_the_task_and_keep_pausing_lane_starts() {
    let mut seams = crate::finish_tests::Fake::holding(
        crate::finish_tests::run("7", 1),
        crate::finish_tests::run("7", 1),
    );
    for end in 1..=4 {
        seams.record.as_mut().unwrap().owner = Some(crate::finish_tests::run("7", 1));
        seams.pause = None;
        let mut logged_out = status("running", Some("run-1"));
        logged_out["lanes"][0][AGENT_LOGGED_OUT_KEY] = json!(true);
        let mut host = FakeHost {
            statuses: VecDeque::from([Ok(status("running", Some("run-1"))), Ok(logged_out)]),
            stopped_after_stop: Some(status("stopped", None)),
            seams: Some(seams),
            ..FakeHost::default()
        };
        let clock = FakeClock::new();
        let (code, log) = run(&mut host, &clock);
        assert_eq!(code, EXIT_AT_REST, "{log:#?}");
        seams = host.seams.take().unwrap();
        assert!(
            seams.pause.is_some(),
            "lane starts are paused after end {end}"
        );
        let record = seams.record.clone().unwrap();
        assert!(!record.halted, "after end {end}");
        let note = record.note.unwrap();
        assert_eq!(
            (note.attempts, note.usage_ends),
            (0, 0),
            "a logged-out agent is not a try and not a usage end, after end {end}"
        );
        assert!(
            !bongos_hosted_model::note::reached(&note, 3, 6, 3),
            "a logged-out agent never halts the task, after end {end}"
        );
    }
}

/// Runs a job whose lane's run gives its task back with the class `word`; the calls after the
/// lane's start, and the released claim's note.
fn given_back_job(word: &str) -> (Vec<String>, bongos_hosted_model::note::HostedNote) {
    let mut giving = status("running", Some("run-1"));
    giving["lanes"][0][GIVE_BACK_KEY] = json!({
        "class": word,
        "reason": "request r1: no hosted job took a branch in time",
    });
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(status("running", Some("run-1"))), Ok(giving)]),
        // The cancel ends the run as given back: the lane comes to rest.
        stopped_after_stop: Some(status("paused", None)),
        seams: Some(crate::finish_tests::Fake::holding(
            crate::finish_tests::run("7", 1),
            crate::finish_tests::run("7", 1),
        )),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert!(clock.now() < Duration::from_secs(10), "{:?}", clock.now());
    assert_no_task_text(&log);
    let calls = host
        .calls
        .iter()
        .filter(|call| *call != "lanes status")
        .skip_while(|call| *call != "lanes start")
        .cloned()
        .collect();
    let seams = host.seams.as_ref().unwrap();
    assert_eq!(seams.pause, None, "a give-back pauses nothing");
    let record = seams.record.clone().unwrap();
    assert_eq!(record.owner, None, "the claim is released");
    assert!(!record.halted);
    (calls, record.note.unwrap())
}

#[test]
fn job_a_run_given_back_as_fan_waited_releases_its_task_uncounted() {
    let (calls, note) = given_back_job("fan-waited");
    assert_eq!(
        calls,
        [
            "lanes start",
            "mark-end fan-waited",
            "lanes stop",
            "cancel run-1",
            "give-back end fan-waited",
            "host stop",
        ]
    );
    assert_eq!(note.class, EndClass::FanWaited);
    assert_eq!(note.attempts, 0, "a fan that waited is not a try");
}

#[test]
fn job_a_run_given_back_for_a_lost_branch_counts_with_the_loss_class() {
    for (word, class) in [
        ("runner-lost", EndClass::RunnerLost),
        ("job-time-limit", EndClass::JobTimeLimit),
    ] {
        let (calls, note) = given_back_job(word);
        assert_eq!(
            calls,
            [
                "lanes start".to_string(),
                format!("mark-end {word}"),
                "lanes stop".to_string(),
                "cancel run-1".to_string(),
                format!("give-back end {word}"),
                "host stop".to_string(),
            ]
        );
        assert_eq!(note.class, class);
        assert_eq!(note.attempts, 1, "a loss past the retries counts once");
    }
}

#[test]
fn job_a_give_back_with_a_class_not_known_is_ignored() {
    let mut giving = status("running", Some("run-1"));
    giving["lanes"][0][GIVE_BACK_KEY] = json!({ "class": "no-such-class", "reason": "?" });
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(giving), Ok(status("stopped", None))]),
        ..FakeHost::default()
    };
    let (code, log) = run(&mut host, &FakeClock::new());
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert!(!host.calls.iter().any(|call| call.starts_with("mark-end")));
    assert!(host.calls.contains(&"give-back end at rest".to_string()));
}

#[test]
fn job_a_paused_lane_with_no_usage_limit_gives_back_at_rest_with_no_pause() {
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(status("paused", None))]),
        seams: Some(crate::finish_tests::Fake::holding(
            crate::finish_tests::run("7", 1),
            crate::finish_tests::run("7", 1),
        )),
        ..FakeHost::default()
    };
    let (code, log) = run(&mut host, &FakeClock::new());
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert!(host.calls.contains(&"give-back end at rest".to_string()));
    assert_eq!(host.seams.as_ref().unwrap().pause, None);
}

#[test]
fn job_names_its_firing_on_the_first_log_line() {
    let start_fails = || FakeHost {
        fail: Some("start".to_string()),
        ..FakeHost::default()
    };
    let mut options = options();
    options.firing = Some("nightly".to_string());
    let mut log = Vec::new();
    run_job(
        &mut start_fails(),
        &FakeClock::new(),
        &options,
        &mut |line| log.push(line.to_string()),
    );
    assert_eq!(log[0], "github job: kind build, firing nightly");
    let (_, plain) = run(&mut start_fails(), &FakeClock::new());
    assert_eq!(plain[0], "github job: kind build");
}

#[test]
fn job_asks_for_the_progress_at_each_tick_and_a_failed_request_changes_nothing() {
    let mut host = FakeHost {
        statuses: VecDeque::from([
            Ok(status("running", Some("run-1"))),
            Ok(status("running", Some("run-1"))),
            Ok(status("stopped", None)),
        ]),
        progress_fails: true,
        ..FakeHost::default()
    };
    let (code, log) = run(&mut host, &FakeClock::new());
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert_eq!(host.progress_calls, 3, "once per status read");
    assert!(
        host.recorded
            .iter()
            .any(|line| line.starts_with("progress:"))
    );
    assert_no_task_text(&log);
}

#[test]
fn job_with_a_cancel_record_ends_with_the_claim_released_under_the_note_rule() {
    let mut seams = crate::finish_tests::Fake::holding(
        crate::finish_tests::run("7", 1),
        crate::finish_tests::run("7", 1),
    );
    seams.cancel_record = true;
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(status("running", Some("run-1")))]),
        stopped_after_stop: Some(status("stopped", None)),
        seams: Some(seams),
        ..FakeHost::default()
    };
    let clock = FakeClock::new();
    let (code, log) = run(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    // Ended at the first tick: no deadline, no idle wait.
    assert!(clock.now() < Duration::from_secs(10), "{:?}", clock.now());
    let after_start: Vec<&str> = host
        .calls
        .iter()
        .map(String::as_str)
        .filter(|call| *call != "lanes status")
        .skip_while(|call| *call != "lanes start")
        .collect();
    assert_eq!(
        after_start,
        [
            "lanes start",
            "mark-end cancelled",
            "lanes stop",
            "cancel run-1",
            "give-back end cancelled",
            "host stop",
        ]
    );
    let seams = host.seams.as_ref().unwrap();
    assert!(!seams.cancel_record, "the give-back deleted the record");
    let record = seams.record.clone().unwrap();
    assert_eq!(record.owner, None, "the claim is released");
    assert!(!record.halted);
    let note = record.note.unwrap();
    assert_eq!(note.class, EndClass::Cancelled);
    assert_eq!(note.attempts, 0, "the first cancel on a tree is not a try");
    assert_eq!(note.cancels, 1);
    assert!(
        log.iter()
            .any(|line| line.contains("a cancel record names this run")),
        "{log:#?}"
    );
    assert_no_task_text(&log);
}

#[test]
fn job_with_no_cancel_record_for_its_run_goes_on() {
    // A record for another run id is not visible to this job's read, which names its own.
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(status("stopped", None))]),
        cancel_found: false,
        ..FakeHost::default()
    };
    let (code, _) = run(&mut host, &FakeClock::new());
    assert_eq!(code, EXIT_AT_REST);
    assert_eq!(host.cancel_reads.len(), 1);
    assert!(!host.calls.iter().any(|call| call.contains("cancelled")));
}

#[test]
fn job_reads_the_cancel_record_every_ten_seconds_and_a_failed_read_is_not_a_cancel() {
    let clock = std::rc::Rc::new(Cell::new(Duration::ZERO));
    struct Shared(std::rc::Rc<Cell<Duration>>);
    impl JobClock for Shared {
        fn now(&self) -> Duration {
            self.0.get()
        }

        fn sleep(&self, duration: Duration) {
            self.0.set(self.0.get() + duration);
        }
    }
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(status("running", Some("run-1")))]),
        stopped_after_stop: Some(status("stopped", None)),
        timing: Some((30, 1)),
        cancel_read_fails: true,
        now: Some(clock.clone()),
        ..FakeHost::default()
    };
    let mut log = Vec::new();
    let code = run_job(&mut host, &Shared(clock), &options(), &mut |line| {
        log.push(line.to_string())
    });
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert!(host.cancel_reads.len() >= 6, "{:?}", host.cancel_reads);
    for pair in host.cancel_reads.windows(2) {
        assert!(pair[1] - pair[0] >= Duration::from_secs(10), "{pair:?}");
    }
    assert!(
        host.recorded
            .iter()
            .any(|line| line.starts_with("cancel record:"))
    );
    assert!(!host.calls.iter().any(|call| call.contains("cancelled")));
}

#[test]
fn job_with_a_firing_fires_it_once_before_its_lane_starts() {
    let mut options = options();
    options.firing = Some("nightly-7".to_string());
    let mut host = FakeHost::default();
    host.statuses.push_back(Ok(status("stopped", None)));
    let mut log = Vec::new();
    run_job(&mut host, &FakeClock::new(), &options, &mut |line| {
        log.push(line.to_string())
    });
    let fired: Vec<usize> = host
        .calls
        .iter()
        .enumerate()
        .filter(|(_, call)| call.starts_with("fire "))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(fired.len(), 1);
    assert_eq!(host.calls[fired[0]], "fire nightly-7");
    let lanes = host.calls.iter().position(|c| c == "lanes start").unwrap();
    let preflight = host.calls.iter().position(|c| c == "preflight").unwrap();
    assert!(preflight < fired[0] && fired[0] < lanes);
    assert_no_task_text(&log);
}

/// A clock the fake host reads too, so its evidence writer sees the driver's time.
struct SharedClock(std::rc::Rc<Cell<Duration>>);

impl JobClock for SharedClock {
    fn now(&self) -> Duration {
        self.0.get()
    }

    fn sleep(&self, duration: Duration) {
        self.0.set(self.0.get() + duration);
    }
}

/// Runs the job over `host` with a clock the host shares; its exit code and its log.
fn run_shared(host: &mut FakeHost) -> (i32, Vec<String>) {
    let clock = std::rc::Rc::new(Cell::new(Duration::ZERO));
    host.now = Some(clock.clone());
    let mut log = Vec::new();
    let code = run_job(host, &SharedClock(clock), &options(), &mut |line| {
        log.push(line.to_string())
    });
    (code, log)
}

/// The `evidence:` lines the host kept in its detail file.
fn evidence_lines(host: &FakeHost) -> Vec<String> {
    host.recorded
        .iter()
        .filter(|line| line.starts_with("evidence: "))
        .cloned()
        .collect()
}

#[test]
fn job_evidence_ticks_write_at_the_interval_by_the_clock() {
    // Working for five minutes (stop_new_work_minutes), one evidence write a minute at most.
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(status("running", Some("run-1")))]),
        stopped_after_stop: Some(status("stopped", None)),
        timing: Some((30, 5)),
        evidence: Some(FakeEvidence::every(1)),
        ..FakeHost::default()
    };
    let (code, log) = run_shared(&mut host);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    let evidence = host.evidence.as_ref().unwrap();
    assert_eq!(host.evidence_calls, evidence.ticks, "asked once per tick");
    assert!(host.evidence_calls > 100, "{}", host.evidence_calls);
    assert_eq!(evidence.written_at.first(), Some(&Duration::ZERO));
    assert!(
        (5..=6).contains(&evidence.written_at.len()),
        "{:?}",
        evidence.written_at
    );
    for pair in evidence.written_at.windows(2) {
        assert!(pair[1] - pair[0] >= Duration::from_secs(60), "{pair:?}");
    }
    assert_eq!(evidence.stored.as_ref(), evidence.written.last());
    // Recorded only when the answer changes, never twice the same in a row.
    let lines = evidence_lines(&host);
    assert!(lines.len() < host.evidence_calls as usize, "{lines:#?}");
    for pair in lines.windows(2) {
        assert_ne!(pair[0], pair[1]);
    }
    assert_no_task_text(&log);
}

#[test]
fn job_evidence_a_job_cut_at_the_deadline_leaves_the_last_ticks_record() {
    // job_minutes 21: the deadline is at one minute.
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(status("running", Some("run-1")))]),
        stopped_after_stop: Some(status("stopped", None)),
        job_minutes: Some(21),
        evidence: Some(FakeEvidence::every(1)),
        ..FakeHost::default()
    };
    let (code, log) = run_shared(&mut host);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert!(host.calls.contains(&"cancel run-1".to_string()));
    let evidence = host.evidence.as_ref().unwrap();
    // The tick at the deadline wrote before the run was cancelled; the store holds that record,
    // whole.
    assert_eq!(
        evidence.written_at,
        [Duration::ZERO, Duration::from_secs(60)]
    );
    let last = evidence.written.last().cloned().unwrap();
    assert_eq!(evidence.stored, Some(last.clone()));
    assert!(last.starts_with("run = \"run-1\"\n") && last.ends_with('\n'));
}

#[test]
fn job_evidence_a_failed_write_is_recorded_and_retried_at_a_later_tick() {
    let mut evidence = FakeEvidence::every(1);
    evidence.fail_writes = 1;
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(status("running", Some("run-1")))]),
        stopped_after_stop: Some(status("stopped", None)),
        timing: Some((30, 2)),
        evidence: Some(evidence),
        ..FakeHost::default()
    };
    let (code, log) = run_shared(&mut host);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    let lines = evidence_lines(&host);
    assert!(
        lines[0].starts_with("evidence: the evidence write failed"),
        "{lines:#?}"
    );
    let evidence = host.evidence.as_ref().unwrap();
    // The first write (at 0) was dropped; the loop went on and the next due tick wrote.
    assert_eq!(evidence.written_at.first(), Some(&Duration::from_secs(60)));
    assert!(evidence.stored.is_some());
    assert!(evidence.ticks > 30, "the loop went on: {}", evidence.ticks);
}

#[test]
fn job_evidence_off_nothing_is_written_or_recorded() {
    let mut host = FakeHost {
        statuses: VecDeque::from([
            Ok(status("running", Some("run-1"))),
            Ok(status("running", Some("run-1"))),
            Ok(status("stopped", None)),
        ]),
        ..FakeHost::default()
    };
    let (code, log) = run_shared(&mut host);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert_eq!(host.evidence_calls, 3, "once per status read");
    assert!(
        evidence_lines(&host).is_empty(),
        "{:?}",
        evidence_lines(&host)
    );
    assert!(
        !log.iter().any(|line| line.contains("evidence")),
        "{log:#?}"
    );
}

#[test]
fn job_without_a_firing_fires_nothing_and_a_failed_firing_still_runs_the_lane() {
    let mut host = FakeHost::default();
    host.statuses.push_back(Ok(status("stopped", None)));
    run(&mut host, &FakeClock::new());
    assert!(!host.calls.iter().any(|call| call.starts_with("fire ")));

    let mut options = options();
    options.firing = Some("nightly-7".to_string());
    let mut host = FakeHost {
        fail: Some("fire nightly-7".to_string()),
        ..FakeHost::default()
    };
    host.statuses.push_back(Ok(status("stopped", None)));
    let mut log = Vec::new();
    run_job(&mut host, &FakeClock::new(), &options, &mut |line| {
        log.push(line.to_string())
    });
    assert!(host.calls.contains(&"lanes start".to_string()));
    assert_no_task_text(&log);
}

/// What a group job's lane shows: the group branch, the group's workflows and a child goal. The
/// job's log must hold none of it.
const GROUP_BRANCH: &str = "group/zebra-harbor-migration";
const GROUP_DESIGN_WORKFLOW: &str = "zebra-design-flow";
const GROUP_FINISH_WORKFLOW: &str = "zebra-finish-flow";
const CHILD_GOAL: &str = "Port the harbor ledger to the new schema";

/// A status document whose lane `build-1` runs the design or finish job of a group with a group
/// branch (`workflow` names the job's workflow), the way the host's status would show it.
fn group_status(state: &str, run: Option<&str>, workflow: &str) -> Value {
    let mut doc = status(state, run);
    let lane = &mut doc["lanes"][0];
    lane["reason"] = json!(format!("{workflow} on {GROUP_BRANCH}: {CHILD_GOAL}"));
    lane["goal"] = json!(CHILD_GOAL);
    lane["branch"] = json!(GROUP_BRANCH);
    lane["workflow"] = json!(workflow);
    lane["children"] = json!([{ "goal": CHILD_GOAL }]);
    doc
}

fn assert_no_group_text(log: &[String]) {
    assert_no_task_text(log);
    for line in log {
        for text in [
            GROUP_BRANCH,
            GROUP_DESIGN_WORKFLOW,
            GROUP_FINISH_WORKFLOW,
            CHILD_GOAL,
        ] {
            assert!(!line.contains(text), "group text in the job log: {line}");
        }
    }
}

/// A host whose lane runs the group job of `workflow` to its end, and whose answers carry the
/// group's texts.
fn group_host(workflow: &str) -> FakeHost {
    FakeHost {
        statuses: VecDeque::from([
            Ok(group_status("running", Some("run-1"), workflow)),
            Ok(group_status("running", Some("run-1"), workflow)),
            Ok(group_status("idle", None, workflow)),
        ]),
        stopped_after_stop: Some(group_status("stopped", None, workflow)),
        ..FakeHost::default()
    }
}

#[test]
fn job_group_design_and_finish_jobs_run_to_rest_with_ids_and_states_only() {
    for workflow in [GROUP_DESIGN_WORKFLOW, GROUP_FINISH_WORKFLOW] {
        let mut host = group_host(workflow);
        let (code, log) = run(&mut host, &FakeClock::new());
        assert_eq!(code, EXIT_AT_REST, "{log:#?}");
        assert_no_group_text(&log);
        assert_eq!(
            lane_states(&log),
            ["working", "idle", "stopped"],
            "{log:#?}"
        );
        assert!(
            log.iter().all(|line| line.starts_with("github job: ")),
            "{log:#?}"
        );
        assert!(
            host.calls.contains(&"give-back end at rest".to_string()),
            "{:?}",
            host.calls
        );
    }
}

#[test]
fn job_group_job_that_halts_and_one_cut_at_a_usage_limit_leak_no_group_text() {
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(group_status("halted", None, GROUP_FINISH_WORKFLOW))]),
        ..FakeHost::default()
    };
    let (code, log) = run(&mut host, &FakeClock::new());
    assert_eq!(code, EXIT_FAILED, "{log:#?}");
    assert_no_group_text(&log);

    let mut limited = group_status("running", Some("run-1"), GROUP_DESIGN_WORKFLOW);
    limited["lanes"][0][USAGE_LIMIT_KEY] = json!({ "until": 1_000_000 });
    let mut host = FakeHost {
        statuses: VecDeque::from([Ok(limited)]),
        stopped_after_stop: Some(group_status("stopped", None, GROUP_DESIGN_WORKFLOW)),
        ..FakeHost::default()
    };
    let (_, log) = run(&mut host, &FakeClock::new());
    assert_no_group_text(&log);
}

/// A host whose job fires a trigger that started the run `trig-1`, as the probe `live` answers,
/// with run reporting on or off.
fn trigger_host(run_reporting: bool, live: Vec<Result<bool, String>>) -> FakeHost {
    FakeHost {
        run_reporting,
        trigger_run: Some("trig-1".to_string()),
        live: VecDeque::from(live),
        stopped_after_stop: Some(status("stopped", None)),
        ..FakeHost::default()
    }
}

/// Runs the job with a firing; its exit code and its log.
fn run_fired(host: &mut FakeHost, clock: &FakeClock) -> (i32, Vec<String>) {
    let mut options = options();
    options.firing = Some("nightly-7".to_string());
    let mut log = Vec::new();
    let code = run_job(host, clock, &options, &mut |line| {
        log.push(line.to_string())
    });
    (code, log)
}

/// The calls after `lanes start`, without the status reads.
fn after_start(host: &FakeHost) -> Vec<&str> {
    host.calls
        .iter()
        .map(String::as_str)
        .filter(|call| *call != "lanes status")
        .skip_while(|call| *call != "lanes start")
        .collect()
}

/// The calls after `lanes start`, without the status reads and the run-live probes.
fn after_start_unprobed(host: &FakeHost) -> Vec<&str> {
    after_start(host)
        .into_iter()
        .filter(|call| !call.starts_with("run-live"))
        .collect()
}

#[test]
fn job_timing_reads_run_reporting_and_an_absent_key_is_off() {
    assert!(JobTiming::from_status(&json!({ "run_reporting": true })).run_reporting);
    assert!(!JobTiming::from_status(&json!({ "run_reporting": false })).run_reporting);
    assert!(!JobTiming::from_status(&json!({})).run_reporting);
}

#[test]
fn job_run_reporting_at_the_deadline_cancels_the_live_trigger_run_and_the_lane_run_with_the_end() {
    let mut host = trigger_host(true, vec![Ok(true)]);
    host.statuses = VecDeque::from([Ok(status("running", Some("run-1")))]);
    host.timing = Some((30, 15));
    host.job_minutes = Some(21);
    let clock = FakeClock::new();
    let (code, log) = run_fired(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert_eq!(
        after_start_unprobed(&host),
        [
            "lanes start",
            "mark-end job-time-limit",
            "lanes stop",
            "cancel trig-1 end job-time-limit",
            "cancel run-1 end job-time-limit",
            "give-back end job-time-limit",
            "host stop",
        ]
    );
    // The run is not asked about again once it was cancelled.
    let probes = host
        .calls
        .iter()
        .filter(|call| call.starts_with("run-live"))
        .count();
    let cancelled = host
        .calls
        .iter()
        .position(|c| c.starts_with("cancel trig-1"))
        .unwrap();
    assert_eq!(
        host.calls[cancelled..]
            .iter()
            .filter(|call| call.starts_with("run-live"))
            .count(),
        0,
        "{:?}",
        host.calls
    );
    assert!(probes >= 2, "each tick polls the run: {:?}", host.calls);
    assert_no_task_text(&log);
}

#[test]
fn job_run_reporting_the_idle_exit_waits_while_the_trigger_run_is_live() {
    // The lane is idle from the start and idle_exit is 4 seconds; the run is live for four
    // probes (at 0, 2, 4 and 6 seconds, the fifth says it ended).
    let mut host = trigger_host(
        true,
        vec![Ok(true), Ok(true), Ok(true), Ok(true), Ok(false)],
    );
    host.statuses = VecDeque::from([Ok(status("idle", None))]);
    host.timing = Some((4, 210));
    let clock = FakeClock::new();
    let (code, log) = run_fired(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    let stop = host.calls.iter().position(|c| c == "lanes stop").unwrap();
    let probes_before_stop = host.calls[..stop]
        .iter()
        .filter(|call| call.starts_with("run-live"))
        .count();
    assert_eq!(probes_before_stop, 5, "{:?}", host.calls);
    assert_eq!(
        host.calls[stop..]
            .iter()
            .filter(|call| call.starts_with("run-live"))
            .count(),
        0,
        "an ended run is not asked about again: {:?}",
        host.calls
    );
    assert!(!host.calls.iter().any(|call| call.starts_with("cancel")));
    assert!(clock.now() >= Duration::from_secs(8), "{:?}", clock.now());
    assert_no_task_text(&log);
}

#[test]
fn job_run_reporting_a_stopped_lane_waits_for_the_live_trigger_run_too() {
    let mut host = trigger_host(true, vec![Ok(true), Ok(true), Ok(false)]);
    host.statuses = VecDeque::from([Ok(status("stopped", None))]);
    let clock = FakeClock::new();
    let (code, log) = run_fired(&mut host, &clock);
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert_eq!(
        host.calls
            .iter()
            .filter(|call| call.starts_with("run-live"))
            .count(),
        3
    );
    assert!(clock.now() >= Duration::from_secs(4), "{:?}", clock.now());
}

#[test]
fn job_run_reporting_a_status_that_cannot_be_read_cancels_the_live_trigger_run_with_the_end() {
    let mut host = trigger_host(true, vec![Ok(true)]);
    host.statuses = VecDeque::from([
        Ok(status("running", Some("run-1"))),
        Err("down".to_string()),
    ]);
    host.stopped_after_stop = None;
    let (code, log) = run_fired(&mut host, &FakeClock::new());
    assert_eq!(code, EXIT_FAILED, "{log:#?}");
    let calls = after_start_unprobed(&host);
    assert_eq!(
        calls,
        [
            "lanes start",
            "lanes stop",
            "cancel trig-1 end runner-lost",
            "give-back end runner-lost",
            "host stop",
        ]
    );
    assert_no_task_text(&log);
}

#[test]
fn job_run_reporting_a_status_that_cannot_be_read_leaves_an_ended_trigger_run_alone() {
    let mut host = trigger_host(true, vec![Ok(false)]);
    host.statuses = VecDeque::from([
        Ok(status("running", Some("run-1"))),
        Err("down".to_string()),
    ]);
    host.stopped_after_stop = None;
    let (code, _) = run_fired(&mut host, &FakeClock::new());
    assert_eq!(code, EXIT_FAILED);
    assert!(!host.calls.iter().any(|call| call.starts_with("cancel")));
}

#[test]
fn job_run_reporting_a_usage_limit_and_a_cancel_record_send_no_end_to_the_lane_run() {
    let mut limited = status("running", Some("run-1"));
    limited["lanes"][0][USAGE_LIMIT_KEY] = json!({ "until": 1_700 });
    let mut usage = trigger_host(true, vec![Ok(true)]);
    usage.statuses = VecDeque::from([Ok(limited)]);
    let (code, log) = run_fired(&mut usage, &FakeClock::new());
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert_eq!(
        after_start_unprobed(&usage),
        [
            "lanes start",
            "mark-end usage-limit",
            "lanes stop",
            // The trigger run names the usage limit (see the test below); the lane run does not.
            "cancel trig-1 end usage-limit",
            "cancel run-1",
            "give-back end usage-limit until 1700",
            "host stop",
        ]
    );

    let mut cancelled = trigger_host(true, vec![Ok(true)]);
    cancelled.statuses = VecDeque::from([Ok(status("running", Some("run-1")))]);
    cancelled.cancel_found = true;
    let (code, log) = run_fired(&mut cancelled, &FakeClock::new());
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert_eq!(
        after_start_unprobed(&cancelled),
        [
            "lanes start",
            "mark-end cancelled",
            "lanes stop",
            "cancel trig-1",
            "cancel run-1",
            "give-back end cancelled",
            "host stop",
        ]
    );
}

// A trigger run cut by a usage limit is cancelled naming the usage limit, so the engine files it
// and its commit is checked again; the lane's own run is cancelled plainly (its give-back
// carries the usage limit).
#[test]
fn job_run_reporting_a_usage_limit_cancels_the_trigger_run_with_the_usage_limit_end() {
    let mut limited = status("running", Some("run-1"));
    limited["lanes"][0][USAGE_LIMIT_KEY] = json!({ "until": 1_700 });
    let mut host = trigger_host(true, vec![Ok(true)]);
    host.statuses = VecDeque::from([Ok(limited)]);
    let (code, log) = run_fired(&mut host, &FakeClock::new());
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert_eq!(
        after_start_unprobed(&host),
        [
            "lanes start",
            "mark-end usage-limit",
            "lanes stop",
            "cancel trig-1 end usage-limit",
            "cancel run-1",
            "give-back end usage-limit until 1700",
            "host stop",
        ]
    );
}

#[test]
fn job_run_reporting_a_refused_end_is_followed_by_a_plain_cancel() {
    let mut host = trigger_host(true, vec![Ok(true)]);
    host.statuses = VecDeque::from([Ok(status("running", Some("run-1")))]);
    host.timing = Some((30, 15));
    host.job_minutes = Some(21);
    host.refuse_end = true;
    let (code, log) = run_fired(&mut host, &FakeClock::new());
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert_eq!(
        after_start_unprobed(&host),
        [
            "lanes start",
            "mark-end job-time-limit",
            "lanes stop",
            "cancel trig-1 end job-time-limit",
            "cancel trig-1",
            "cancel run-1 end job-time-limit",
            "cancel run-1",
            "give-back end job-time-limit",
            "host stop",
        ]
    );
    assert!(
        host.recorded
            .iter()
            .any(|line| line.contains("an end is not taken"))
    );
}

#[test]
fn job_run_reporting_a_failed_probe_counts_as_not_live() {
    let mut host = trigger_host(true, vec![Err("the probe failed".to_string())]);
    host.statuses = VecDeque::from([Ok(status("idle", None))]);
    host.timing = Some((4, 210));
    let (code, log) = run_fired(&mut host, &FakeClock::new());
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    // The idle exit comes at its time (the probes at 0, 2 and 4 seconds), and nothing is cancelled.
    let stop = host.calls.iter().position(|c| c == "lanes stop").unwrap();
    assert_eq!(
        host.calls[..stop]
            .iter()
            .filter(|call| call.starts_with("run-live"))
            .count(),
        3,
        "{:?}",
        host.calls
    );
    assert!(!host.calls.iter().any(|call| call.starts_with("cancel")));
    assert!(
        host.recorded
            .iter()
            .any(|line| line == "run live: the probe failed"),
        "{:?}",
        host.recorded
    );
}

#[test]
fn job_run_reporting_a_firing_that_started_nothing_runs_todays_loop() {
    let mut host = trigger_host(true, vec![Ok(true)]);
    host.trigger_run = None;
    host.statuses = VecDeque::from([Ok(status("idle", None))]);
    host.timing = Some((4, 210));
    let (code, _) = run_fired(&mut host, &FakeClock::new());
    assert_eq!(code, EXIT_AT_REST);
    assert!(!host.calls.iter().any(|call| call.starts_with("run-live")));
}

#[test]
fn job_run_reporting_off_or_absent_makes_todays_calls_exactly() {
    // Absent and false read alike: the status doc names no `run_reporting` key.
    let mut deadline = trigger_host(false, vec![Ok(true)]);
    deadline.statuses = VecDeque::from([Ok(status("running", Some("run-1")))]);
    deadline.timing = Some((30, 15));
    deadline.job_minutes = Some(21);
    let (code, log) = run_fired(&mut deadline, &FakeClock::new());
    assert_eq!(code, EXIT_AT_REST, "{log:#?}");
    assert_eq!(
        after_start(&deadline),
        [
            "lanes start",
            "mark-end job-time-limit",
            "lanes stop",
            "cancel run-1",
            "give-back end job-time-limit",
            "host stop",
        ]
    );

    let mut idle = trigger_host(false, vec![Ok(true)]);
    idle.statuses = VecDeque::from([Ok(status("idle", None))]);
    idle.timing = Some((4, 210));
    let clock = FakeClock::new();
    let (code, _) = run_fired(&mut idle, &clock);
    assert_eq!(code, EXIT_AT_REST);
    assert!(!idle.calls.iter().any(|call| call.starts_with("run-live")));
    assert!(clock.now() <= Duration::from_secs(6), "{:?}", clock.now());

    let mut unreadable = trigger_host(false, vec![Ok(true)]);
    unreadable.statuses = VecDeque::from([Err("down".to_string())]);
    unreadable.stopped_after_stop = None;
    let (code, _) = run_fired(&mut unreadable, &FakeClock::new());
    assert_eq!(code, EXIT_FAILED);
    assert!(
        !unreadable
            .calls
            .iter()
            .any(|call| call.starts_with("cancel") || call.starts_with("run-live"))
    );
}
