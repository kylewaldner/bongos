//! Tests of the judge of a success end through the engine (feature 53, D11), with a fake judge:
//! it runs only after every check before the advance passed, its verdict is recorded once per
//! finished call as `Judged`, a `halt` halts the run for good across reloads, it never runs again
//! once `Verified { Pre }` is recorded, it holds a run slot and a session slot while its process
//! runs, and a drain or a crash stops it with nothing recorded so step A runs again from its
//! start. A child of the verification tests, sharing their engine and helpers.

use bongos_workflow_model::{Attention, JudgeVerdict};

use super::*;
use crate::run_end_checks::{JudgeStep, RunJudge};

/// A workflow like `single` whose success end the judge reads.
const JUDGED: &str = r#"
schema = 1
name = "single"
start = "work"
judge = true

[nodes.work]
kind = "agent"
prompt = "work.md"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// A judge that reads only the runs of a workflow with `judge = true`, answering from a script
/// (a pass once it runs out). With `process` set it runs its agent through the runtime as the
/// run's verification process holding a session slot, and answers once that ends; with `hold`
/// set it answers only when released.
#[derive(Default)]
struct FakeJudge {
    /// Every call that judged, in order.
    calls: Cell<u32>,
    answers: RefCell<VecDeque<JudgeStep>>,
    process: Cell<bool>,
    hold: Cell<bool>,
    held: RefCell<Vec<oneshot::Sender<()>>>,
}

impl FakeJudge {
    fn register(cx: &mut TestAppContext) -> Rc<Self> {
        let judge = Rc::new(Self::default());
        cx.update(|cx| RunEndChecks::set_judge(judge.clone(), cx));
        judge
    }

    fn answer(&self, verdict: JudgeVerdict, why: &str) {
        self.answers.borrow_mut().push_back(JudgeStep::Verdict {
            verdict,
            why: why.to_string(),
        });
    }

    fn release_last(&self) {
        let sender = self.held.borrow_mut().pop().expect("a held judge");
        sender.send(()).ok();
    }
}

impl RunJudge for FakeJudge {
    fn judge(&self, run: &RunRef, _state: &RunState, cx: &mut App) -> Option<GpuiTask<JudgeStep>> {
        if !run.judge.unwrap_or(false) {
            return None;
        }
        self.calls.set(self.calls.get() + 1);
        let answer = self
            .answers
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| JudgeStep::Verdict {
                verdict: JudgeVerdict::Pass,
                why: "the work matches its result".to_string(),
            });
        if self.process.get() {
            let request = crate::runtime::ProcessRequest {
                program: "judge-agent".to_string(),
                session: true,
                ..Default::default()
            };
            let process = run.run_process(request, cx);
            return Some(cx.spawn(async move |_| match process.await {
                Ok(_) => answer,
                Err(failure) => JudgeStep::Wait(failure),
            }));
        }
        if !self.hold.get() {
            return Some(GpuiTask::ready(answer));
        }
        let (sender, receiver) = oneshot::channel();
        self.held.borrow_mut().push(sender);
        Some(cx.background_spawn(async move {
            receiver.await.ok();
            answer
        }))
    }
}

/// The markers of the log with each `Judged` by its verdict.
fn trail(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .flat_map(|event| match event {
            Event::Judged { verdict, .. } => vec![format!("judged {verdict:?}")],
            event => markers(std::slice::from_ref(event)),
        })
        .collect()
}

fn judged_count(world: &World, run: &str) -> usize {
    logged(world, run)
        .iter()
        .filter(|event| matches!(event, Event::Judged { .. }))
        .count()
}

/// A world whose `single` workflow has the judge on.
fn judged_world() -> World {
    let world = World::new();
    write_definition(world.profile(), "single", JUDGED);
    world
}

#[gpui::test]
fn judge_can_halt_a_pass_and_the_run_stays_halted_across_a_reload(cx: &mut TestAppContext) {
    let world = judged_world();
    let checks = Checks::register(cx);
    let judge = FakeJudge::register(cx);
    judge.answer(JudgeVerdict::Halt, "the summary claims tests it never ran");
    let first = first(&world, auto_runner(), cx);
    let run = first.start(StartRequest::new(LEAF), cx);
    first.drive(cx);

    assert_eq!(
        trail(&logged(&world, &run)),
        ["verifying Pre", "judged Halt"]
    );
    assert_eq!(first.status(&run), RunStatus::Halted);
    let state = first.engine.lifecycle().state(&run).unwrap();
    assert!(!state.pre_passed, "a halt passes nothing");
    assert_eq!(
        state.attention(),
        Some(Attention::WaitingOnYou(
            "Waiting on you: judge: the summary claims tests it never ran".to_string()
        ))
    );
    assert!(first.open_gates(&run).is_empty(), "the end goes no further");
    assert_eq!(checks.journal(), ["pre"]);
    assert_eq!(first.writes.todo_states()[1].1, TodoState::Open);

    // A reload keeps it halted: neither the checks nor the judge run again.
    let reloaded = reload(&world, first.writes.clone(), cx);
    assert_eq!(reloaded.status(&run), RunStatus::Halted);
    reloaded.drive(cx);
    assert_eq!(checks.journal(), ["pre"]);
    assert_eq!(judge.calls.get(), 1);
    assert_eq!(judged_count(&world, &run), 1);
    assert!(!reloaded.engine.lifecycle().state(&run).unwrap().pre_passed);
}

#[gpui::test]
fn judge_never_runs_after_a_failed_or_waiting_check(cx: &mut TestAppContext) {
    let world = judged_world();
    let checks = Checks::register(cx);
    let judge = FakeJudge::register(cx);
    let failure = Failure::new(
        FailureReason::NoProgress,
        None,
        "the end state equals the start",
    );
    checks.pre.answer(VerifyStep::Fail(failure.clone()));
    let linked = first(&world, auto_runner(), cx);
    let run = linked.start(StartRequest::new(LEAF), cx);
    linked.drive(cx);
    assert_eq!(linked.status(&run), RunStatus::Failed);
    assert_eq!(judge.calls.get(), 0, "the judge never clears a failure");
    assert_eq!(judged_count(&world, &run), 0);

    let world = judged_world();
    checks.pre.answer(VerifyStep::Wait(wait_failure()));
    let linked = first(&world, auto_runner(), cx);
    let run = linked.start(StartRequest::new(LEAF), cx);
    linked.drive(cx);
    assert_eq!(trail(&logged(&world, &run)), ["verifying Pre", "wait"]);
    assert_eq!(judge.calls.get(), 0, "nor runs while a check waits");
}

#[gpui::test]
fn judge_pass_lets_the_end_go_on_and_is_recorded_before_verified(cx: &mut TestAppContext) {
    let world = judged_world();
    let checks = Checks::register(cx);
    let judge = FakeJudge::register(cx);
    let linked = first(&world, auto_runner(), cx);
    let run = linked.start(StartRequest::new(LEAF), cx);
    linked.drive(cx);
    linked.approve(&run, MERGE_GATE, cx);
    assert_eq!(linked.status(&run), RunStatus::Succeeded);
    assert_eq!(judge.calls.get(), 1);
    assert_eq!(checks.journal(), ["pre", "hook", "post"]);
    assert_eq!(
        trail(&logged(&world, &run))[..4],
        [
            "verifying Pre",
            "judged Pass",
            "verified Pre",
            "gate @merge"
        ]
    );
}

#[gpui::test]
fn judge_off_by_default_leaves_pre_to_the_checks_alone(cx: &mut TestAppContext) {
    // `single` says nothing of a judge: the checks alone decide.
    let world = World::new();
    let checks = Checks::register(cx);
    let judge = FakeJudge::register(cx);
    let linked = first(&world, auto_runner(), cx);
    let run = linked.start(StartRequest::new(LEAF), cx);
    linked.drive(cx);
    linked.approve(&run, MERGE_GATE, cx);
    assert_eq!(judge.calls.get(), 0);
    assert_eq!(linked.status(&run), RunStatus::Succeeded);
    assert_eq!(checks.calls("pre"), 1);
    assert_eq!(judged_count(&world, &run), 0);
}

#[gpui::test]
fn judge_crash_while_it_runs_reruns_pre_from_its_start_and_records_judged_once(
    cx: &mut TestAppContext,
) {
    let world = judged_world();
    let checks = Checks::register(cx);
    let judge = FakeJudge::register(cx);
    judge.hold.set(true);
    let first = first(&world, auto_runner(), cx);
    let run = first.start(StartRequest::new(LEAF), cx);
    first.drive(cx);
    assert_eq!(judge.calls.get(), 1);
    assert_eq!(trail(&logged(&world, &run)), ["verifying Pre"]);

    // The first engine's judge never answers: a crash. A new engine runs step A again.
    let reloaded = reload(&world, first.writes.clone(), cx);
    assert_eq!(
        checks.journal(),
        ["pre", "pre"],
        "Pre runs again from its start"
    );
    assert_eq!(judge.calls.get(), 2);
    judge.release_last();
    reloaded.drive(cx);
    assert_eq!(
        trail(&logged(&world, &run)),
        [
            "verifying Pre",
            "judged Pass",
            "verified Pre",
            "gate @merge"
        ]
    );
    reloaded.approve(&run, MERGE_GATE, cx);
    assert_eq!(reloaded.status(&run), RunStatus::Succeeded);
    assert_eq!(judged_count(&world, &run), 1);
}

#[gpui::test]
fn judge_never_runs_again_after_verified_pre(cx: &mut TestAppContext) {
    let world = judged_world();
    let checks = Checks::register(cx);
    let judge = FakeJudge::register(cx);
    let first = first(&world, auto_runner(), cx);
    let run = first.start(StartRequest::new(LEAF), cx);
    first.drive(cx);
    first.approve(&run, MERGE_GATE, cx);
    assert_eq!(first.status(&run), RunStatus::Succeeded);
    cut_after(&world, &run, is_marker("verified Pre"));

    let writes = MemoryWrites::new(world.tree.clone());
    let reloaded = reload(&world, writes, cx);
    reloaded.approve(&run, MERGE_GATE, cx);
    assert_eq!(reloaded.status(&run), RunStatus::Succeeded);
    assert_eq!(checks.calls("pre"), 1, "Pre does not run again");
    assert_eq!(judge.calls.get(), 1, "nor does its judge");
    assert_eq!(judged_count(&world, &run), 1);
}

#[gpui::test]
fn judge_holds_a_run_slot_and_a_session_slot_and_a_handover_reruns_pre_in_the_host(
    cx: &mut TestAppContext,
) {
    let world = judged_world();
    let checks = Checks::register(cx);
    let judge = FakeJudge::register(cx);
    judge.process.set(true);
    let mut runner = auto_runner();
    runner.hold_processes = true;
    let window = first(&world, runner, cx);
    let run = window.start(StartRequest::new(LEAF), cx);
    window.drive(cx);

    // While the judge runs, the run executes for it: a run slot and a session slot.
    {
        let lifecycle = window.engine.lifecycle();
        let runtime = lifecycle.runtime();
        assert_eq!(runtime.in_flight(&run), [NodeKey::verify_pre()]);
        assert_eq!(runtime.sessions_in_flight(), 1);
    }
    let started = window.runner.lock().unwrap().processes_started.clone();
    assert_eq!(started.len(), 1);
    assert!(started[0].1.session);

    // A handover: the window drains, which stops the judge, and hands the run over.
    let _drained = window.engine.drain();
    assert_eq!(
        window.runner.lock().unwrap().stopped,
        [(run.clone(), NodeKey::verify_pre())]
    );
    cx.update(|cx| {
        window
            .engine
            .hand_over_runs(4242, std::slice::from_ref(&run), cx)
    });
    window.drive(cx);
    assert_eq!(
        judged_count(&world, &run),
        0,
        "a stopped judge records nothing"
    );

    // The host loads the run and runs step A again from its start.
    let host = reload(&world, window.writes.clone(), cx);
    assert_eq!(checks.journal(), ["pre", "pre"]);
    assert_eq!(judge.calls.get(), 2);
    assert_eq!(
        trail(&logged(&world, &run)),
        [
            "verifying Pre",
            "judged Pass",
            "verified Pre",
            "gate @merge"
        ]
    );
    host.approve(&run, MERGE_GATE, cx);
    assert_eq!(host.status(&run), RunStatus::Succeeded);
    assert_eq!(judged_count(&world, &run), 1);
}
