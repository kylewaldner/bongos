//! Steps parked on a prerequisite over the runtime and its scripted runner: each run in a fresh
//! temporary directory, no process and no sleep.

use bongos_workflow_model::prereq::MORE_THAN_ONE_REPORT;
use bongos_workflow_model::{
    Attention, Event, FailureReason, Limits, NodeKey, PrereqWait, ResumeWhy, RunState, parse,
};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::runtime::fake::FakeRunner;
use crate::runtime::{RunSpec, Runtime, RuntimeError};

const SINGLE: &str = r#"
schema = 1
name = "single"
start = "work"

[nodes.work]
kind = "agent"
prompt = "p"
retries = 2
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

const PROGRAM: &str = r#"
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

const SESSION: &str = "sess-prereq-0001";
const TARGET: &str = "00000000-0000-7000-8000-000000000003";
const NOW: &str = "2026-01-01T00:00:00Z";
const REACHED: &str = "The prerequisite Add the parser has reached merged. Continue.";

fn run_id(n: u32) -> String {
    format!("01890a5d-ac96-774b-bcce-b302{n:08x}")
}

fn work() -> NodeKey {
    NodeKey::new("work", 1)
}

fn report() -> Value {
    json!({
        "bongos_prerequisite": {
            "target": TARGET,
            "needs": "the parser module",
            "why": "the step calls it",
        }
    })
}

/// One writer's runtime with `unattended_runs.enabled` on, over the scripted runner.
struct Bench {
    temp: TempDir,
    runtime: Runtime<FakeRunner>,
}

impl Bench {
    fn new(limits: Limits) -> Self {
        let mut runner = FakeRunner::new();
        runner.auto_finish = true;
        runner.resumable = true;
        runner.session("work", SESSION);
        let mut runtime = Runtime::new(limits, runner);
        runtime.set_env_waits(true);
        Self {
            temp: TempDir::new().unwrap(),
            runtime,
        }
    }

    fn spec(&self, n: u32, text: &str) -> RunSpec {
        RunSpec {
            id: run_id(n),
            definition: parse(text).unwrap(),
            attempt_dir: self.temp.path().join(format!("runs/{n}/attempts/1")),
            loop_bound: 10,
        }
    }

    fn add(&mut self, n: u32, text: &str) {
        let spec = self.spec(n, text);
        self.runtime.add(spec).unwrap();
    }

    fn runner(&mut self) -> &mut FakeRunner {
        self.runtime.runner_mut()
    }

    /// Ticks the runtime and appends the prerequisite waits the runs call for, as the engine
    /// does at every publish, until nothing is left to do.
    fn settle(&mut self) {
        for _ in 0..8 {
            self.runtime.tick();
            self.runtime.record_prereq_waits(&|_, _, report| {
                PrereqWait::from_report(report, NOW, "Add the parser".to_string())
            });
        }
    }

    fn state(&self, n: u32) -> RunState {
        self.runtime.state(&run_id(n)).unwrap()
    }

    fn starts(&self, n: u32) -> usize {
        self.runtime
            .events(&run_id(n))
            .unwrap()
            .iter()
            .filter(|event| matches!(event, Event::NodeStarted { .. }))
            .count()
    }
}

#[test]
fn a_report_parks_the_run_with_no_process_session_or_run_slot_and_is_no_failure() {
    let mut bench = Bench::new(Limits {
        max_concurrent_runs: 1,
        ..Limits::default()
    });
    bench
        .runner()
        .script_next("work", report())
        .script("work", json!({ "summary": "done" }));
    bench.add(1, SINGLE);
    bench.settle();

    let state = bench.state(1);
    assert!(state.prereq_waits.contains_key(&work()));
    assert_eq!(state.prereq_reports.get(&work()), Some(&1));
    // Not a failure: no retry ran (retries = 2), the branch did not fail, the run did not end.
    assert_eq!(bench.starts(1), 1);
    assert!(
        state
            .finished
            .iter()
            .all(|finished| finished.failure.is_none())
    );
    assert!(state.ended.is_none());
    assert!(state.retry_floors.is_empty());
    // No process and no session.
    assert!(state.running.is_empty());
    assert!(bench.runtime.runner().in_flight().is_empty());
    assert_eq!(
        state.attention(),
        Some(Attention::WaitingOnWork(
            "Waiting on work: Add the parser (merged), for the parser module".to_string()
        ))
    );
    // No run slot: with one slot, a second run starts and ends while the first is parked.
    bench.runner().script("work", json!({ "summary": "done" }));
    bench.add(2, SINGLE);
    bench.settle();
    assert!(bench.state(2).ended.is_some());
    assert!(bench.state(1).prereq_waits.contains_key(&work()));
    assert_eq!(bench.starts(1), 1);
}

#[test]
fn the_clear_resumes_the_same_session_with_the_reached_text_and_cannot_clear_twice() {
    let mut bench = Bench::new(Limits::default());
    bench
        .runner()
        .script_next("work", report())
        .script("work", json!({ "summary": "done" }));
    bench.add(1, SINGLE);
    bench.settle();
    assert!(bench.state(1).prereq_waits.contains_key(&work()));

    bench
        .runtime
        .clear_prereq_wait(&run_id(1), &work(), REACHED)
        .unwrap();
    // A second clear finds no open wait.
    assert!(matches!(
        bench
            .runtime
            .clear_prereq_wait(&run_id(1), &work(), REACHED),
        Err(RuntimeError::NoPrereqWait(..))
    ));
    bench.settle();

    assert_eq!(
        bench.runtime.runner().resumes,
        vec![(work(), None), (work(), Some(SESSION.to_string()))]
    );
    let reply = bench
        .runtime
        .runner()
        .replies
        .last()
        .and_then(|(_, reply)| reply.clone())
        .expect("the resumed try is told why");
    assert_eq!(reply.why, ResumeWhy::Prerequisite);
    assert_eq!(reply.text, REACHED);
    let events = bench.runtime.events(&run_id(1)).unwrap();
    assert!(events.iter().any(|event| matches!(
        event,
        Event::SessionResumed { session_id, why: ResumeWhy::Prerequisite, .. } if session_id == SESSION
    )));
    let state = bench.state(1);
    assert!(state.prereq_waits.is_empty());
    assert_eq!(bench.starts(1), 2);
    assert!(state.ended.is_some());
}

#[test]
fn a_program_node_reruns_from_its_start() {
    let build = NodeKey::new("build", 1);
    let mut bench = Bench::new(Limits::default());
    bench
        .runner()
        .script_next("build", report())
        .script("build", json!({ "summary": "built" }));
    bench.add(1, PROGRAM);
    bench.settle();
    assert!(bench.state(1).prereq_waits.contains_key(&build));
    bench
        .runtime
        .clear_prereq_wait(&run_id(1), &build, REACHED)
        .unwrap();
    bench.settle();
    // The program reported no session, so it starts afresh.
    assert_eq!(
        bench.runtime.runner().resumes,
        vec![(build.clone(), None), (build, None)]
    );
    assert!(bench.state(1).ended.is_some());
}

#[test]
fn a_session_that_cannot_resume_gets_the_text_under_prerequisite_reached() {
    let mut bench = Bench::new(Limits::default());
    bench.runner().resumable = false;
    bench
        .runner()
        .script_next("work", report())
        .script("work", json!({ "summary": "done" }));
    bench.add(1, SINGLE);
    bench.settle();
    bench
        .runtime
        .clear_prereq_wait(&run_id(1), &work(), REACHED)
        .unwrap();
    bench.settle();
    // A new session, told the text under its header.
    assert_eq!(
        bench.runtime.runner().resumes,
        vec![(work(), None), (work(), None)]
    );
    let reply = bench
        .runtime
        .runner()
        .replies
        .last()
        .and_then(|(_, reply)| reply.clone())
        .expect("the rerun is told why");
    assert_eq!(
        crate::dispatch_agent::with_answered_under(
            "Do the work.\n",
            reply.header(),
            &reply.answered
        ),
        format!("Do the work.\n\nPrerequisite reached:\n{REACHED}\n")
    );
    assert!(bench.state(1).ended.is_some());
}

#[test]
fn a_report_beside_a_stop_is_a_definition_failure() {
    let mut bench = Bench::new(Limits::default());
    let mut both = report();
    both["bongos_stop"] = json!({ "item": "secret", "detail": "d" });
    bench.runner().script("work", both);
    bench.add(1, SINGLE);
    bench.settle();
    let state = bench.state(1);
    assert!(state.prereq_waits.is_empty());
    let failure = state.finished[0].failure.as_ref().expect("a failure");
    assert_eq!(failure.reason, FailureReason::NodeOutputInvalid);
    assert_eq!(failure.detail, MORE_THAN_ONE_REPORT);
}

#[test]
fn with_unattended_runs_off_a_report_parks_nothing() {
    let mut bench = Bench::new(Limits::default());
    bench.runtime.set_env_waits(false);
    bench.runner().script("work", report());
    bench.add(1, SINGLE);
    bench.settle();
    let state = bench.state(1);
    assert!(state.prereq_waits.is_empty());
    assert!(state.prereq_reports.is_empty());
    assert!(state.ended.is_some(), "the run goes on as before");
}

#[test]
fn a_crash_replays_the_parked_wait_with_no_process() {
    let mut bench = Bench::new(Limits::default());
    bench.runner().script_next("work", report());
    bench.add(1, SINGLE);
    bench.settle();
    assert!(bench.state(1).prereq_waits.contains_key(&work()));

    // A new process loads the run from its log.
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    let mut restarted = Runtime::new(Limits::default(), runner);
    restarted.set_env_waits(true);
    restarted.load(bench.spec(1, SINGLE)).unwrap();
    for _ in 0..4 {
        restarted.tick();
    }
    let state = restarted.state(&run_id(1)).unwrap();
    assert!(state.prereq_waits.contains_key(&work()));
    assert!(state.ended.is_none());
    assert!(restarted.runner().started.is_empty());
    assert!(restarted.runner().in_flight().is_empty());
}

#[test]
fn a_crash_between_the_finish_and_the_wait_parks_at_the_reload() {
    let mut bench = Bench::new(Limits::default());
    bench.runner().script_next("work", report());
    bench.add(1, SINGLE);
    // The finish is written; the wait is not (no `record_prereq_waits` ran).
    for _ in 0..4 {
        bench.runtime.tick();
    }
    let state = bench.state(1);
    assert!(state.prereq_waits.is_empty());
    assert_eq!(state.prereqs_due().len(), 1);
    assert!(
        state.ended.is_none(),
        "the report is not taken for a result"
    );

    let mut restarted = Runtime::new(Limits::default(), FakeRunner::new());
    restarted.set_env_waits(true);
    restarted.load(bench.spec(1, SINGLE)).unwrap();
    restarted.tick();
    restarted
        .record_prereq_waits(&|_, _, report| PrereqWait::from_report(report, NOW, String::new()));
    restarted.tick();
    let state = restarted.state(&run_id(1)).unwrap();
    assert!(state.prereq_waits.contains_key(&work()));
    assert!(state.ended.is_none());
    assert!(restarted.runner().started.is_empty());
}
