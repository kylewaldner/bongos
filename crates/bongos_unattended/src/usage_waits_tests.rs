//! The usage-limit coordinator over feature 20's runtime and its scripted runner: the shared
//! record and the prober lock in a fresh temporary directory, a scripted probe and a pinned
//! clock moved by hand. Nothing sleeps and no process starts; every time is an offset from the
//! pinned instant.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use bongos_unattended_model::usage::{LimitRecord, probed, rfc3339};
use bongos_workflow::runtime::fake::FakeRunner;
use bongos_workflow::runtime::{RunSpec, Runtime};
use bongos_workflow::{NodeGo, WaitDue};
use bongos_workflow_model::definition::AgentKind;
use bongos_workflow_model::{
    Attention, ClearedBy, EnvWait, Event, FailureReason, Limits, NodeKey, ResumeWhy, RunState,
    WaitAction, parse, replay,
};
use chrono::{DateTime, Duration, Utc};
use futures::channel::oneshot;
use gpui::{App, AppContext as _, Task, TestAppContext};
use tempfile::TempDir;

use crate::usage_waits::{
    CheckOutcome, Checked, LimitFiles, ProbeResult, UsageCoordinator, UsageGate, UsageProber,
    UsageWait,
};

const RUNNER: &str = "claude";

const SINGLE: &str = r#"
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

/// The pinned instant every test starts at.
fn base() -> DateTime<Utc> {
    DateTime::from_timestamp(2_000_000_000, 0).unwrap()
}

fn run_id(n: u32) -> String {
    format!("01890a5d-ac96-774b-bcce-b302{n:08x}")
}

fn work() -> NodeKey {
    NodeKey::new("work", 1)
}

/// A probe that answers from a script, in order, counting its calls. While `held` is set, the
/// next probe answers only once the test sends on the paired sender.
#[derive(Default)]
struct ScriptedProber {
    calls: Cell<u32>,
    answers: RefCell<VecDeque<bool>>,
    held: RefCell<Option<oneshot::Receiver<()>>>,
}

impl ScriptedProber {
    fn answering(answers: &[bool]) -> Rc<Self> {
        Rc::new(Self {
            answers: RefCell::new(answers.iter().copied().collect()),
            ..Self::default()
        })
    }

    /// Holds the next probe until the returned sender is sent on.
    fn hold(&self) -> oneshot::Sender<()> {
        let (sender, receiver) = oneshot::channel();
        *self.held.borrow_mut() = Some(receiver);
        sender
    }
}

impl UsageProber for ScriptedProber {
    fn probe(&self, _runner: &str, cx: &mut App) -> Task<ProbeResult> {
        self.calls.set(self.calls.get() + 1);
        let ok = self
            .answers
            .borrow_mut()
            .pop_front()
            .expect("a scripted probe");
        let result = ProbeResult { ok, cost_usd: 0.01 };
        match self.held.borrow_mut().take() {
            Some(held) => cx.background_spawn(async move {
                held.await.ok();
                result
            }),
            None => Task::ready(result),
        }
    }
}

/// A pinned clock the test moves.
#[derive(Clone)]
struct Clock(Rc<Cell<DateTime<Utc>>>);

impl Clock {
    fn new() -> Self {
        Self(Rc::new(Cell::new(base())))
    }

    fn now(&self) -> DateTime<Utc> {
        self.0.get()
    }

    fn advance(&self, by: Duration) {
        self.0.set(self.0.get() + by);
    }

    fn coordinator(&self, files: &LimitFiles, prober: Rc<ScriptedProber>) -> UsageCoordinator {
        let cell = self.0.clone();
        UsageCoordinator::new(files.clone(), prober, Rc::new(move || cell.get()))
    }
}

/// One writer's runtime with environment waits on, over the scripted runner, and its usage
/// coordinator on a record directory of its own.
struct Bench {
    temp: TempDir,
    clock: Clock,
    files: LimitFiles,
    prober: Rc<ScriptedProber>,
    coordinator: UsageCoordinator,
    runtime: Runtime<FakeRunner>,
    gated: bool,
}

impl Bench {
    fn new(probes: &[bool]) -> Self {
        let temp = TempDir::new().unwrap();
        let files = LimitFiles::new(temp.path().join("data/unattended"));
        let clock = Clock::new();
        let prober = ScriptedProber::answering(probes);
        let coordinator = clock.coordinator(&files, prober.clone());
        let mut runner = FakeRunner::new();
        runner.auto_finish = true;
        runner.resumable = true;
        let mut runtime = Runtime::new(Limits::default(), runner);
        runtime.set_env_waits(true);
        Self {
            temp,
            clock,
            files,
            prober,
            coordinator,
            runtime,
            gated: false,
        }
    }

    /// Asks the usage gate before every start from now on.
    fn gate(&mut self) {
        self.gated = true;
        self.runtime.set_start_gates(true);
    }

    fn add(&mut self, n: u32, text: &str) {
        self.runtime
            .add(RunSpec {
                id: run_id(n),
                definition: parse(text).unwrap(),
                attempt_dir: self.temp.path().join(format!("runs/{n}/attempts/1")),
                loop_bound: 5,
            })
            .unwrap();
    }

    fn runner(&mut self) -> &mut FakeRunner {
        self.runtime.runner_mut()
    }

    /// Ticks the runtime, answering the gate's questions and appending the waits, until it has
    /// nothing left to do.
    fn settle(&mut self) {
        for _ in 0..6 {
            self.runtime.tick();
            if self.gated {
                let requests = self.runtime.start_gates_mut().take_requests();
                for (run, key) in requests {
                    let node = self
                        .runtime
                        .definition(&run)
                        .and_then(|definition| definition.node(&key.node))
                        .cloned()
                        .unwrap();
                    let go = UsageGate::answer(&self.coordinator, &key, &node, AgentKind::Claude);
                    self.runtime.start_gates_mut().answer(&run, &key, go);
                }
            }
            let now = rfc3339(self.clock.now());
            let coordinator = self.coordinator.clone();
            self.runtime
                .record_env_waits(&|due: &WaitDue<'_>| coordinator.wait_for(due), &now);
        }
    }

    fn state(&self, n: u32) -> RunState {
        self.runtime.state(&run_id(n)).unwrap()
    }

    fn wait(&self, n: u32) -> Option<EnvWait> {
        self.state(n).env_waits.get(&Some(work())).cloned()
    }

    fn events(&self, n: u32) -> Vec<Event> {
        self.runtime.events(&run_id(n)).unwrap().to_vec()
    }

    /// Rechecks run `n`'s usage wait with `coordinator`, as the engine's probe does.
    async fn recheck_with(
        &self,
        coordinator: &UsageCoordinator,
        n: u32,
        cx: &mut TestAppContext,
    ) -> CheckOutcome {
        let wait = usage_wait(&self.state(n));
        let checking = cx.update(|cx| coordinator.check(RUNNER, &run_id(n), wait, cx));
        checking.await
    }

    async fn recheck(&self, n: u32, cx: &mut TestAppContext) -> CheckOutcome {
        let coordinator = self.coordinator.clone();
        self.recheck_with(&coordinator, n, cx).await
    }

    fn clear(&mut self, n: u32) {
        let at = rfc3339(self.clock.now());
        self.runtime
            .clear_wait_at(&run_id(n), &Some(work()), ClearedBy::Probe, None, Some(at))
            .unwrap();
    }
}

/// The usage wait of `state` at `work`, as the engine's probe hands it to the coordinator.
fn usage_wait(state: &RunState) -> UsageWait {
    let wait = state.env_waits.get(&Some(work())).expect("a usage wait");
    let parse = |text: &str| {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    };
    UsageWait {
        since: parse(&wait.since),
        due: parse(wait.next_check.as_deref().expect("a next check")),
        waited_before: state.usage_wait_seconds,
    }
}

fn starts_and_finishes(events: &[Event]) -> Vec<&'static str> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::NodeStarted { .. } => Some("started"),
            Event::NodeFinished { .. } => Some("finished"),
            Event::UsageLimited { .. } => Some("limited"),
            Event::EnvWaitStarted { .. } => Some("wait"),
            Event::EnvWaitCleared { .. } => Some("cleared"),
            Event::SessionResumed { .. } => Some("resumed"),
            Event::SessionLost { .. } => Some("lost"),
            _ => None,
        })
        .collect()
}

#[gpui::test]
async fn after_the_reset_the_probe_runs_once_and_the_node_resumes_its_session(
    cx: &mut TestAppContext,
) {
    let mut bench = Bench::new(&[true]);
    let reset = base() + Duration::minutes(20);
    bench
        .runner()
        .limit("work", 1, Some(&rfc3339(reset)))
        .session("work", "sess-limit-0001");
    bench.add(1, SINGLE);
    bench.settle();

    // The try stopped at the limit: the run waits by itself, the record holds every agent node.
    let events = bench.events(1);
    assert!(events.iter().any(|event| matches!(
        event,
        Event::UsageLimited { runner, resets_at, session_id, .. }
            if runner == RUNNER
                && resets_at.as_deref() == Some(rfc3339(reset).as_str())
                && session_id.as_deref() == Some("sess-limit-0001")
    )));
    let due = reset + Duration::seconds(60);
    let wait = bench.wait(1).expect("the run waits");
    assert_eq!(wait.action, WaitAction::Wait);
    assert_eq!(wait.reason, FailureReason::UsageLimit);
    assert_eq!(
        bench.state(1).attention(),
        Some(Attention::WaitingOnEnvironment(format!(
            "Waiting on environment: usage limit reached, work: resumes at {}",
            rfc3339(due)
        )))
    );
    let record = bench.files.read(RUNNER).expect("the record is written");
    assert_eq!(record.until, Some(due));
    assert_eq!(record.seen_by_run, run_id(1));

    // Before the reset nothing is probed.
    bench.clock.advance(Duration::minutes(10));
    let outcome = bench.recheck(1, cx).await;
    assert_eq!(
        outcome.checked,
        Checked::Still(format!("resumes at {}", rfc3339(due)))
    );
    assert_eq!(bench.prober.calls.get(), 0);

    // After it, one probe; it passes and clears the record.
    bench.clock.0.set(due);
    let outcome = bench.recheck(1, cx).await;
    assert_eq!(outcome.checked, Checked::Clear);
    assert_eq!(bench.prober.calls.get(), 1);
    let record = bench.files.read(RUNNER).unwrap();
    assert_eq!(record.until, None);
    assert!(!record.holds(bench.clock.now()));

    bench.clear(1);
    bench.settle();
    assert_eq!(
        bench.runner().resumes,
        vec![
            (work(), None),
            (work(), Some("sess-limit-0001".to_string()))
        ]
    );
    let events = bench.events(1);
    assert!(events.iter().any(|event| matches!(
        event,
        Event::SessionResumed { session_id, n: 1, why: ResumeWhy::UsageLimit, .. }
            if session_id == "sess-limit-0001"
    )));
    // The wait is no try: no start or finish between the limit and the resume.
    assert_eq!(
        starts_and_finishes(&events),
        [
            "started", "finished", "limited", "wait", "cleared", "resumed", "started", "finished"
        ]
    );
    let state = bench.state(1);
    assert_eq!(state.resumes.get(&work()), Some(&1));
    assert_eq!(state.usage_wait_seconds, 20 * 60 + 60);
    assert_eq!(state.finished.len(), 2);
    assert!(state.finished[1].succeeded());
    assert!(state.ended.is_some());
}

#[gpui::test]
async fn two_coordinators_on_one_record_probe_once_between_them(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let files = LimitFiles::new(temp.path().join("unattended"));
    let clock = Clock::new();
    // Two projects' writers on one machine, each with its own coordinator, one prober script.
    let prober = ScriptedProber::answering(&[true]);
    let first = clock.coordinator(&files, prober.clone());
    let second = clock.coordinator(&files, prober.clone());
    let since = clock.now();
    let due = since + Duration::minutes(5);
    first.note(RUNNER, "run-a", due);
    let wait = UsageWait {
        since,
        due,
        waited_before: 0,
    };
    clock.advance(Duration::minutes(6));

    // The first takes the lock and probes; while it probes, the second only reads.
    let release = prober.hold();
    let probing = cx.update(|cx| first.check(RUNNER, "run-a", wait, cx));
    let reading = cx
        .update(|cx| second.check(RUNNER, "run-b", wait, cx))
        .await;
    assert_eq!(
        reading.checked,
        Checked::Still("another writer probes the usage limit".to_string())
    );
    release.send(()).unwrap();
    let probed_outcome = probing.await;
    assert_eq!(probed_outcome.checked, Checked::Clear);
    assert_eq!(
        probed_outcome.probe,
        Some(ProbeResult {
            ok: true,
            cost_usd: 0.01
        })
    );

    // Once cleared, the second clears from the record, with no probe of its own.
    let cleared = cx
        .update(|cx| second.check(RUNNER, "run-b", wait, cx))
        .await;
    assert_eq!(cleared.checked, Checked::Clear);
    assert_eq!(cleared.probe, None);
    assert_eq!(prober.calls.get(), 1);
    assert_eq!(first.probes_made() + second.probes_made(), 1);
}

#[gpui::test]
async fn a_second_runs_agent_node_waits_on_the_record_without_starting_a_process(
    cx: &mut TestAppContext,
) {
    let mut bench = Bench::new(&[true]);
    bench.gate();
    let reset = base() + Duration::minutes(30);
    bench
        .runner()
        .limit("work", 1, Some(&rfc3339(reset)))
        .session("work", "sess-limit-0002");
    bench.add(1, SINGLE);
    bench.settle();
    assert_eq!(bench.runner().started.len(), 1);
    let due = reset + Duration::seconds(60);

    // A second run, and a program run, start while the record holds.
    bench.clock.advance(Duration::minutes(1));
    bench.add(2, SINGLE);
    bench.add(3, PROGRAM);
    bench.settle();
    let started: Vec<String> = bench
        .runner()
        .started
        .iter()
        .map(|(run, key)| format!("{run} {}", key.node))
        .collect();
    assert_eq!(
        started,
        [
            format!("{} work", run_id(1)),
            format!("{} build", run_id(3))
        ],
        "the second run's agent node started no process"
    );
    let wait = bench.wait(2).expect("the second run waits on the record");
    assert_eq!(wait.reason, FailureReason::UsageLimit);
    assert_eq!(wait.action, WaitAction::Wait);
    assert_eq!(wait.next_check, Some(rfc3339(due)));
    assert!(bench.state(2).finished.is_empty());

    // The first run's coordinator probes once the reset passed; the second only reads it.
    bench.clock.0.set(due);
    assert_eq!(bench.recheck(1, cx).await.checked, Checked::Clear);
    assert_eq!(bench.recheck(2, cx).await.checked, Checked::Clear);
    assert_eq!(bench.prober.calls.get(), 1);
    bench.clear(1);
    bench.clear(2);
    bench.settle();
    let resumes = &bench.runner().resumes;
    assert_eq!(
        resumes.last(),
        Some(&(work(), None)),
        "the held node never ran, so it starts a new session"
    );
    assert!(bench.state(2).ended.is_some());
}

#[gpui::test]
fn with_no_record_no_node_waits_and_a_limit_with_no_reset_waits_the_retry_interval(
    _cx: &mut TestAppContext,
) {
    let mut bench = Bench::new(&[]);
    let node = parse(SINGLE).unwrap().node("work").cloned().unwrap();
    assert_eq!(bench.files.read(RUNNER), None);
    assert_eq!(
        UsageGate::answer(&bench.coordinator, &work(), &node, AgentKind::Claude),
        NodeGo::Go
    );

    bench.runner().limit("work", 1, None);
    bench.add(1, SINGLE);
    bench.settle();
    let due = base() + Duration::minutes(15);
    let wait = bench.wait(1).expect("the run waits");
    assert_eq!(wait.next_check, Some(rfc3339(due)));
    assert_eq!(bench.files.read(RUNNER).unwrap().until, Some(due));
    assert!(matches!(
        UsageGate::answer(&bench.coordinator, &work(), &node, AgentKind::Claude),
        NodeGo::Wait(failure) if failure.reason == FailureReason::UsageLimit
    ));
    // A program node is never held.
    let program = parse(PROGRAM).unwrap().node("build").cloned().unwrap();
    assert_eq!(
        UsageGate::answer(
            &bench.coordinator,
            &NodeKey::new("build", 1),
            &program,
            AgentKind::Claude,
        ),
        NodeGo::Go
    );
    // Past `until` the gate lets nodes start; the prober decides.
    bench.clock.0.set(due);
    assert_eq!(
        UsageGate::answer(&bench.coordinator, &work(), &node, AgentKind::Claude),
        NodeGo::Go
    );
}

#[gpui::test]
async fn a_failed_probe_waits_the_retry_interval_and_probes_again(cx: &mut TestAppContext) {
    let mut bench = Bench::new(&[false, true]);
    let reset = base() + Duration::minutes(10);
    bench
        .runner()
        .limit("work", 1, Some(&rfc3339(reset)))
        .session("work", "sess-limit-0003");
    bench.add(1, SINGLE);
    bench.settle();
    let due = reset + Duration::seconds(60);
    bench.clock.0.set(due);
    let outcome = bench.recheck(1, cx).await;
    let retry = due + Duration::minutes(15);
    assert_eq!(
        outcome.checked,
        Checked::Still(format!(
            "the usage probe failed; next try at {}",
            rfc3339(retry)
        ))
    );
    assert_eq!(bench.files.read(RUNNER).unwrap().until, Some(retry));
    bench.clock.advance(Duration::minutes(14));
    assert!(matches!(
        bench.recheck(1, cx).await.checked,
        Checked::Still(_)
    ));
    assert_eq!(bench.prober.calls.get(), 1);
    bench.clock.0.set(retry);
    assert_eq!(bench.recheck(1, cx).await.checked, Checked::Clear);
    assert_eq!(bench.prober.calls.get(), 2);
}

#[gpui::test]
async fn an_unknown_session_reruns_from_the_start_and_records_session_lost(
    cx: &mut TestAppContext,
) {
    let mut bench = Bench::new(&[true]);
    bench
        .runner()
        .limit("work", 1, None)
        .session("work", "sess-limit-0004")
        .lose_sessions("work", 1);
    bench.add(1, SINGLE);
    bench.settle();
    bench.clock.advance(Duration::minutes(15));
    assert_eq!(bench.recheck(1, cx).await.checked, Checked::Clear);
    bench.clear(1);
    bench.settle();
    let events = bench.events(1);
    assert!(events.iter().any(|event| matches!(
        event,
        Event::SessionLost { key, why } if *key == work() && why.contains("sess-limit-0004")
    )));
    // The resumed try found no session; the next starts a new one, and the lost try is not
    // counted against `retries = 0`, so the run succeeds.
    assert_eq!(
        bench.runner().resumes,
        vec![
            (work(), None),
            (work(), Some("sess-limit-0004".to_string())),
            (work(), None)
        ]
    );
    let state = bench.state(1);
    assert_eq!(state.finished.len(), 3);
    assert!(state.finished[2].succeeded());
    assert!(matches!(
        state.ended,
        Some((bongos_workflow_model::record::EndState::Succeeded, _))
    ));
}

#[gpui::test]
async fn a_cli_that_cannot_resume_reruns_the_node_from_its_start(cx: &mut TestAppContext) {
    let mut bench = Bench::new(&[true]);
    bench.runner().resumable = false;
    bench
        .runner()
        .limit("work", 1, None)
        .session("work", "sess-limit-0005");
    bench.add(1, SINGLE);
    bench.settle();
    bench.clock.advance(Duration::minutes(15));
    assert_eq!(bench.recheck(1, cx).await.checked, Checked::Clear);
    bench.clear(1);
    bench.settle();
    assert_eq!(bench.runner().resumes, vec![(work(), None), (work(), None)]);
    let events = bench.events(1);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::SessionResumed { .. }))
    );
    assert!(bench.state(1).finished[1].succeeded());
}

#[gpui::test]
fn a_thirty_hour_reset_leaves_the_run_waiting_on_you(_cx: &mut TestAppContext) {
    let mut bench = Bench::new(&[]);
    let reset = base() + Duration::hours(30);
    bench.runner().limit("work", 1, Some(&rfc3339(reset)));
    bench.add(1, SINGLE);
    bench.settle();
    let wait = bench.wait(1).expect("the run waits");
    assert_eq!(wait.action, WaitAction::Ask);
    assert_eq!(
        bench.state(1).attention(),
        Some(Attention::WaitingOnYou(
            "Waiting on environment: usage limit reached, work: usage limit: reset in 30 hours \
             exceeds wait.usage_ceiling_hours"
                .to_string()
        ))
    );
    // Not failed, not healed, and no further try ran. The limit is the account's, so the record
    // holds every other agent node until the reset even though this run asks a person.
    assert!(bench.state(1).ended.is_none());
    assert_eq!(bench.runner().started.len(), 1);
    assert_eq!(
        bench.files.read(RUNNER).and_then(|record| record.until),
        Some(reset + Duration::seconds(60))
    );
}

#[gpui::test]
fn the_thirteenth_resume_leaves_the_run_waiting_on_you(_cx: &mut TestAppContext) {
    // A log whose node stopped at the limit and resumed twelve times, stopping again each time.
    let key = work();
    let at = |minutes: i64| rfc3339(base() + Duration::minutes(minutes));
    let mut events = vec![Event::Created];
    for n in 0..=12u32 {
        if n > 0 {
            events.push(Event::EnvWaitStarted {
                key: Some(key.clone()),
                wait: EnvWait {
                    next_check: Some(at(i64::from(n) * 10)),
                    ..EnvWait::for_failure(
                        &bongos_workflow_model::Failure::new(
                            FailureReason::UsageLimit,
                            Some(key.clone()),
                            "limit",
                        ),
                        WaitAction::Wait,
                        at(i64::from(n) * 10 - 5),
                    )
                },
            });
            events.push(Event::EnvWaitCleared {
                key: Some(key.clone()),
                by: ClearedBy::Probe,
                at: Some(at(i64::from(n) * 10)),
            });
            events.push(Event::SessionResumed {
                key: key.clone(),
                session_id: "sess-limit-0006".to_string(),
                n,
                why: ResumeWhy::UsageLimit,
            });
        }
        events.push(Event::NodeStarted {
            key: key.clone(),
            try_number: n + 1,
            pid: 4000 + n,
            pid_start_time: 0,
        });
        events.push(Event::NodeFinished {
            key: key.clone(),
            try_number: n + 1,
            result: None,
            failure: Some(bongos_workflow_model::Failure::new(
                FailureReason::UsageLimit,
                Some(key.clone()),
                "limit",
            )),
            cost_usd: 0.0,
            turns: None,
            elapsed_ms: 0,
            session_id: Some("sess-limit-0006".to_string()),
            confinement_refusals: Vec::new(),
            tokens: None,
            stop: Default::default(),
        });
        events.push(Event::UsageLimited {
            key: key.clone(),
            runner: RUNNER.to_string(),
            resets_at: Some(at(i64::from(n) * 10 + 5)),
            session_id: Some("sess-limit-0006".to_string()),
        });
    }
    let state = replay(&events);
    assert_eq!(state.resumes.get(&key), Some(&12));
    assert_eq!(state.usage_wait_seconds, 12 * 5 * 60);
    let failure = state.env_waits_due().pop().expect("a wait is due").1;
    let bench = Bench::new(&[]);
    let now = at(200);
    let wait = bench.coordinator.wait_for(&WaitDue {
        run: &run_id(1),
        state: &state,
        key: &key,
        failure: &failure,
        declared: None,
        now: &now,
    });
    assert_eq!(wait.action, WaitAction::Ask);
    assert!(wait.waits_for.contains("wait.max_resumes"), "{wait:?}");
    // The limit still holds every agent on the account: a wait handed to a person notes it too.
    let record = bench.files.read(RUNNER).expect("the record is written");
    assert!(record.until.is_some(), "{record:?}");
    assert_eq!(record.seen_by_run, run_id(1));
    let mut waiting = events.clone();
    waiting.push(Event::EnvWaitStarted {
        key: Some(key),
        wait,
    });
    assert!(matches!(
        replay(&waiting).attention(),
        Some(Attention::WaitingOnYou(_))
    ));
}

#[gpui::test]
async fn a_restarted_coordinator_resumes_the_same_wait_from_the_run_log(cx: &mut TestAppContext) {
    let mut bench = Bench::new(&[true]);
    let reset = base() + Duration::minutes(20);
    bench
        .runner()
        .limit("work", 1, Some(&rfc3339(reset)))
        .session("work", "sess-limit-0007");
    bench.add(1, SINGLE);
    bench.settle();
    let due = reset + Duration::seconds(60);
    // A crash lost the record (or it was never written): the log still has the wait and the
    // session, and the next recheck writes the record again.
    std::fs::remove_file(bench.files.record_path(RUNNER)).unwrap();
    let log = std::fs::read(bench.temp.path().join("runs/1/attempts/1/events.jsonl")).unwrap();
    let state = replay(&bongos_workflow_model::parse_log(&log).unwrap().events);
    assert_eq!(
        state
            .usage_limits
            .get(&work())
            .and_then(|stop| stop.session_id.as_deref()),
        Some("sess-limit-0007")
    );
    assert_eq!(usage_wait(&state).due, due);
    let restarted = bench.clock.coordinator(&bench.files, bench.prober.clone());
    let outcome = bench.recheck_with(&restarted, 1, cx).await;
    assert_eq!(
        outcome.checked,
        Checked::Still(format!("resumes at {}", rfc3339(due)))
    );
    assert_eq!(bench.files.read(RUNNER).unwrap().until, Some(due));
    assert_eq!(
        state.resume_due(&work()),
        None,
        "not before the wait clears"
    );
}

#[gpui::test]
fn the_record_is_written_whole_and_the_prober_lock_is_held_by_one_holder(_cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let files = LimitFiles::new(temp.path().join("unattended"));
    let schedule = Default::default();
    let first = probed(false, "run-a", base(), &schedule);
    files.write(RUNNER, &first).unwrap();
    // A temporary file a crash left behind is never read as the record.
    std::fs::write(
        files.dir().join(".limited-until-claude.json.1.tmp"),
        "{ \"until\": ",
    )
    .unwrap();
    assert_eq!(files.read(RUNNER), Some(first));
    let second = LimitRecord {
        until: None,
        seen_by_run: "run-b".to_string(),
        at: base() + Duration::minutes(1),
    };
    files.write(RUNNER, &second).unwrap();
    assert_eq!(files.read(RUNNER), Some(second));

    // Two handles in one process: the second cannot take the lock until the first lets go.
    let held = files
        .try_lock(RUNNER)
        .unwrap()
        .expect("the first takes the lock");
    assert!(files.try_lock(RUNNER).unwrap().is_none());
    drop(held);
    assert!(files.try_lock(RUNNER).unwrap().is_some());
}

#[gpui::test]
async fn a_wait_past_the_ceiling_goes_to_a_person_and_is_no_longer_rechecked(
    cx: &mut TestAppContext,
) {
    let mut bench = Bench::new(&[]);
    let reset = base() + Duration::hours(23);
    bench
        .runner()
        .limit("work", 1, Some(&rfc3339(reset)))
        .session("work", "sess-limit-0008");
    bench.add(1, SINGLE);
    bench.settle();
    let probe = crate::usage_waits::UsageWaits::new(bench.coordinator.clone());
    use bongos_workflow::EnvironmentProbe as _;
    assert!(probe.checks(&bench.wait(1).unwrap()));

    // The reset slipped (a failed probe moved it): past 24 hours of waiting a person decides.
    bench
        .files
        .write(
            RUNNER,
            &LimitRecord {
                until: Some(base() + Duration::hours(30)),
                seen_by_run: run_id(1),
                at: base(),
            },
        )
        .unwrap();
    bench.clock.advance(Duration::hours(25));
    let outcome = bench.recheck(1, cx).await;
    let Checked::Ask(text) = outcome.checked else {
        panic!("{outcome:?}");
    };
    assert_eq!(
        text,
        "usage limit: waited 25 hours, past wait.usage_ceiling_hours"
    );
    bench
        .runtime
        .ask_wait(&run_id(1), &Some(work()), text.clone())
        .unwrap();
    let wait = bench.wait(1).unwrap();
    assert_eq!(wait.action, WaitAction::Ask);
    assert!(!probe.checks(&wait));
    assert_eq!(
        bench.state(1).attention(),
        Some(Attention::WaitingOnYou(format!(
            "Waiting on environment: usage limit reached, work: {text}"
        )))
    );
    assert_eq!(bench.prober.calls.get(), 0);
    assert!(bench.state(1).ended.is_none());
}

// The record of one runner holds only that runner's agent nodes: a Codex node starts while
// Claude's limit holds.
#[gpui::test]
fn the_usage_gate_holds_only_the_nodes_of_the_runner_the_record_is_for(_cx: &mut TestAppContext) {
    let mut bench = Bench::new(&[]);
    bench.runner().limit("work", 1, None);
    bench.add(1, SINGLE);
    bench.settle();
    let node = parse(SINGLE).unwrap().node("work").cloned().unwrap();
    assert!(matches!(
        UsageGate::answer(&bench.coordinator, &work(), &node, AgentKind::Claude),
        NodeGo::Wait(failure) if failure.reason == FailureReason::UsageLimit
    ));
    assert_eq!(
        UsageGate::answer(&bench.coordinator, &work(), &node, AgentKind::Codex),
        NodeGo::Go
    );
}

// A note takes the record's write lock, not the prober lock a probe holds for its whole call, so
// it is never held up by a probe; every write of the record is made under the write lock (a
// second handle cannot take it at that moment), and the lock is let go once written.
#[cfg(unix)]
#[gpui::test]
fn a_note_is_written_under_the_write_lock_while_a_probe_holds_the_prober(_cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let mut files = LimitFiles::new(temp.path().join("data/unattended"));
    let observer = files.clone();
    let writes: Rc<RefCell<Vec<bool>>> = Rc::default();
    let seen = writes.clone();
    files.before_write = Some(Rc::new(move |runner: &str| {
        let free = observer.try_lock_writes(runner).unwrap().is_some();
        seen.borrow_mut().push(!free);
    }));
    let clock = Clock::new();
    let coordinator = clock.coordinator(&files, ScriptedProber::answering(&[]));
    let prober = files.try_lock(RUNNER).unwrap().expect("the prober lock");
    let until = base() + Duration::minutes(30);
    coordinator.note(RUNNER, &run_id(1), until);
    assert_eq!(files.read(RUNNER).unwrap().until, Some(until));
    drop(prober);
    let later = until + Duration::minutes(5);
    coordinator.note(RUNNER, &run_id(2), later);
    assert_eq!(files.read(RUNNER).unwrap().until, Some(later));
    assert_eq!(
        *writes.borrow(),
        [true, true],
        "each write held the write lock"
    );
    assert!(
        files.try_lock_writes(RUNNER).unwrap().is_some(),
        "let go once written"
    );
}
