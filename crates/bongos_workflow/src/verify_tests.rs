//! Tests of the verification of a success end through the engine (feature 53, D11), with fake
//! checks: the checks before the advance run before 52's `Ending`, the checks after it run after
//! the completion hooks and before `Ended`; a `Wait` makes the whole run wait and its clear runs
//! the phase again; a `Fail` fails the run; with the setting off or no check nothing changes.
//! Every crash point is a reload of the run's log, cut where the crash would leave it, by a new
//! engine over the same files: nothing is verified or advanced twice. A child of the lifecycle
//! tests, sharing the task link tests' engine with task writes in memory.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};

use bongos_workflow_model::{
    ClearedBy, Failure, FailureReason, RunState, VerifyOutcome, VerifyPhase, WaitKey,
};
use futures::channel::oneshot;
use gpui::{App, AppContext as _, BorrowAppContext as _, Task as GpuiTask, TestAppContext};

use super::task_link_tests::{Linked, MemoryWrites, SharedRunner, auto_runner};
use super::*;
use crate::RunId;
use crate::builtin_merge::{MergeRefusal, MergeRequest};
use crate::completion::{CompletionHook, CompletionHooks};
use crate::graph_edits::{
    GraphEditReceipt, GraphEditRequest, GraphEditSink, GraphEditSinks, RunEndRequest,
};
use crate::run_end_checks::{RunEndCheck, RunEndChecks, RunRef, VerifyStep};
use crate::task_link::MERGE_GATE;

/// What happened, in order: each check's call by its name, and each completion hook's.
type Journal = Rc<RefCell<Vec<String>>>;

/// A check of `phase` that answers from a script (a pass once it runs out), recording each call
/// in the journal, and holding its answer until released while `hold` is set.
struct FakeCheck {
    name: &'static str,
    phase: VerifyPhase,
    journal: Journal,
    answers: RefCell<VecDeque<VerifyStep>>,
    hold: Cell<bool>,
    held: RefCell<Vec<oneshot::Sender<()>>>,
}

impl FakeCheck {
    fn new(name: &'static str, phase: VerifyPhase, journal: &Journal) -> Rc<Self> {
        Rc::new(Self {
            name,
            phase,
            journal: journal.clone(),
            answers: RefCell::default(),
            hold: Cell::new(false),
            held: RefCell::default(),
        })
    }

    fn answer(&self, step: VerifyStep) {
        self.answers.borrow_mut().push_back(step);
    }

    /// Releases the call held last.
    fn release_last(&self) {
        let sender = self.held.borrow_mut().pop().expect("a held call");
        sender.send(()).ok();
    }
}

impl RunEndCheck for FakeCheck {
    fn phase(&self) -> VerifyPhase {
        self.phase
    }

    fn check(&self, _run: &RunRef, _state: &RunState, cx: &mut App) -> GpuiTask<VerifyStep> {
        self.journal.borrow_mut().push(self.name.to_string());
        let answer = self
            .answers
            .borrow_mut()
            .pop_front()
            .unwrap_or(VerifyStep::Pass);
        if !self.hold.get() {
            return GpuiTask::ready(answer);
        }
        let (sender, receiver) = oneshot::channel();
        self.held.borrow_mut().push(sender);
        cx.background_spawn(async move {
            receiver.await.ok();
            answer
        })
    }
}

/// A completion hook that writes `hook` in the journal.
struct JournalHook(Journal);

impl CompletionHook for JournalHook {
    fn after_complete(&self, _: &str, _: &RunId, _: &Path, _: &mut App) -> GpuiTask<()> {
        self.0.borrow_mut().push("hook".to_string());
        GpuiTask::ready(())
    }
}

/// The checks and the journal of one test.
struct Checks {
    journal: Journal,
    pre: Rc<FakeCheck>,
    post: Rc<FakeCheck>,
}

impl Checks {
    /// A `Pre` and a `Post` check and a completion hook, registered.
    fn register(cx: &mut TestAppContext) -> Self {
        let journal: Journal = Rc::default();
        let pre = FakeCheck::new("pre", VerifyPhase::Pre, &journal);
        let post = FakeCheck::new("post", VerifyPhase::Post, &journal);
        cx.update(|cx| {
            RunEndChecks::register(pre.clone(), cx);
            RunEndChecks::register(post.clone(), cx);
            CompletionHooks::register(Rc::new(JournalHook(journal.clone())), cx);
        });
        Self { journal, pre, post }
    }

    fn calls(&self, name: &str) -> usize {
        self.journal
            .borrow()
            .iter()
            .filter(|call| *call == name)
            .count()
    }

    fn journal(&self) -> Vec<String> {
        self.journal.borrow().clone()
    }
}

/// Turns `unattended_runs.enabled` on, as the user setting and in the engine's lifecycle.
fn unattended_on(linked: &Linked, world: &World, cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.unattended_runs.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    let mut settings = world.settings();
    settings.env_waits = true;
    linked.engine.lifecycle().set_settings(settings);
}

/// An engine over `world` with `writes` and a scripted runner, as the task link tests build one.
fn engine_with(
    world: &World,
    writes: Arc<MemoryWrites>,
    runner: FakeRunner,
    cx: &mut TestAppContext,
) -> Linked {
    cx.update(|cx| {
        if !cx.has_global::<SettingsStore>() {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            WorkflowsSettings::register(cx);
        }
    });
    let worktrees = DirWorktrees {
        root: world.root.join("runs"),
        error: world.worktree_error.clone(),
    };
    let runner = Arc::new(std::sync::Mutex::new(runner));
    let lifecycle = Lifecycle::new(
        Box::new(SharedRunner(runner.clone())) as EngineRunner,
        Box::new(worktrees),
        world.settings(),
    );
    let merges: Arc<std::sync::Mutex<Vec<MergeRequest>>> = Arc::default();
    let recorded = merges.clone();
    let engine = WorkflowEngine::with_lifecycle(world.dirs.clone(), lifecycle)
        .with_task_writes(writes.clone())
        .with_merger(Arc::new(move |request: &MergeRequest| {
            recorded.lock().unwrap().push(request.clone());
            Ok::<String, MergeRefusal>("abc123".to_string())
        }));
    let linked = Linked {
        engine,
        runner,
        writes,
        merges,
    };
    unattended_on(&linked, world, cx);
    linked
}

/// A first engine, unattended runs on.
fn first(world: &World, runner: FakeRunner, cx: &mut TestAppContext) -> Linked {
    engine_with(world, MemoryWrites::new(world.tree.clone()), runner, cx)
}

/// A new engine after a crash: it loads the runs on disk with `writes` as the work store, and
/// drives them.
fn reload(world: &World, writes: Arc<MemoryWrites>, cx: &mut TestAppContext) -> Linked {
    let linked = engine_with(world, writes, auto_runner(), cx);
    let tree = linked.writes.tree.lock().unwrap().clone();
    linked.engine.lifecycle().load_runs(&tree).unwrap();
    linked.drive(cx);
    linked
}

fn logged(world: &World, run: &str) -> Vec<Event> {
    let bytes = fs::read(events_of(world, run)).unwrap();
    bongos_workflow_model::record::parse_log(&bytes)
        .unwrap()
        .events
}

/// Cuts the log of `run` right after the first event `at` matches, as a crash there leaves it.
fn cut_after(world: &World, run: &str, at: impl Fn(&Event) -> bool) {
    let events = logged(world, run);
    let end = events.iter().position(at).expect("the event to cut at") + 1;
    let text: String = events[..end].iter().map(Event::to_line).collect();
    fs::write(events_of(world, run), text).unwrap();
}

/// The markers of the log, in order, by name.
fn markers(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Verifying { phase } => Some(format!("verifying {phase:?}")),
            Event::Verified { phase, outcome } => Some(match outcome {
                VerifyOutcome::Failed(_) => format!("failed {phase:?}"),
                _ => format!("verified {phase:?}"),
            }),
            Event::Advancing { .. } => Some("advancing".to_string()),
            Event::Ending { change_id: None } => Some("ending".to_string()),
            Event::GateOpened { key, .. } => Some(format!("gate {}", key.node)),
            Event::EnvWaitStarted { key: None, .. } => Some("wait".to_string()),
            Event::EnvWaitCleared { key: None, .. } => Some("cleared".to_string()),
            Event::Ended { state, .. } => Some(format!("ended {state:?}")),
            _ => None,
        })
        .collect()
}

fn is_marker(name: &'static str) -> impl Fn(&Event) -> bool {
    move |event| {
        markers(std::slice::from_ref(event))
            .first()
            .map(String::as_str)
            == Some(name)
    }
}

/// The leaf's todos with ids: `implement` (the run's), and a second open `implement` that is
/// not the run's.
fn twin_todos(world: &mut World) {
    let todos = &mut world.leaf_file().todos;
    todos[1].id = Some("0190aaaa-todo-implement".to_string());
    let mut twin = todo("implement", None, TodoState::Open);
    twin.id = Some("0190bbbb-todo-twin".to_string());
    todos.push(twin);
}

/// Runs `single` with unattended runs on to its end: `Pre`, the merge gate approved, the
/// advance, the hooks, `Post`. The engine, its run and the checks.
fn verified_run(world: &World, cx: &mut TestAppContext) -> (Linked, String, Checks) {
    let checks = Checks::register(cx);
    let linked = first(world, auto_runner(), cx);
    let run = linked.start(StartRequest::new(LEAF), cx);
    linked.drive(cx);
    linked.approve(&run, MERGE_GATE, cx);
    assert_eq!(linked.status(&run), RunStatus::Succeeded);
    (linked, run, checks)
}

fn todo_states(writes: &MemoryWrites) -> Vec<(String, TodoState)> {
    writes.todo_states()
}

#[gpui::test]
fn verify_pre_runs_before_the_end_and_post_after_the_hooks_and_before_ended(
    cx: &mut TestAppContext,
) {
    let world = World::new();
    let (linked, run, checks) = verified_run(&world, cx);
    assert_eq!(checks.journal(), ["pre", "hook", "post"]);
    assert_eq!(
        markers(&logged(&world, &run)),
        [
            "verifying Pre",
            "verified Pre",
            "gate @merge",
            "advancing",
            "verifying Post",
            "verified Post",
            "ended Succeeded",
        ]
    );
    assert_eq!(linked.writes.todo_states()[1].1, TodoState::Done);
}

/// One `before_end` the sink was asked for, with the answer to give.
struct EndAsked {
    answer: oneshot::Sender<Result<(), String>>,
}

/// A sink that stages every batch and answers each `before_end` when the test says.
#[derive(Default)]
struct EndSink {
    asked: RefCell<Vec<EndAsked>>,
    journal: RefCell<Option<Journal>>,
}

impl GraphEditSink for EndSink {
    fn submit(&self, _request: GraphEditRequest, _cx: &mut App) -> GpuiTask<GraphEditReceipt> {
        GpuiTask::ready(GraphEditReceipt::Staged {
            project: "p".to_string(),
            created: BTreeMap::new(),
        })
    }

    fn before_end(&self, _request: RunEndRequest, cx: &mut App) -> GpuiTask<Result<(), String>> {
        if let Some(journal) = self.journal.borrow().as_ref() {
            journal.borrow_mut().push("before_end".to_string());
        }
        let (answer, answered) = oneshot::channel();
        self.asked.borrow_mut().push(EndAsked { answer });
        cx.spawn(async move |_| {
            answered
                .await
                .unwrap_or_else(|_| Err("the test dropped the answer".to_string()))
        })
    }

    fn run_stopped(&self, _run_id: &str, _cx: &mut App) {}

    fn run_handed_over(&self, _run_id: &str, _cx: &mut App) {}
}

impl EndSink {
    fn answer_last(&self) {
        let asked = self.asked.borrow_mut().pop().expect("before_end was asked");
        asked.answer.send(Ok(())).unwrap();
    }
}

const ENDER: &str = r#"
schema = 1
name = "ender"
start = "work"

[graph_edits]
scope = "own-subtree"
land_at = "run-end"

[nodes.work]
kind = "agent"
prompt = "work.md"
output = { edits = { type = "graph_edits" }, summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// A run of `ender` (it lands its graph edits at its end) started with unattended runs on and
/// driven to its end, where the sink was asked to land.
fn ender_at_its_end(
    world: &World,
    checks: &Checks,
    cx: &mut TestAppContext,
) -> (Linked, String, Rc<EndSink>) {
    let sink = Rc::new(EndSink::default());
    *sink.journal.borrow_mut() = Some(checks.journal.clone());
    cx.update(|cx| GraphEditSinks::set(sink.clone(), cx));
    let mut runner = auto_runner();
    runner.script(
        "work",
        serde_json::json!({
            "edits": { "ops": [{ "op": "create", "parent": LEAF, "goal": "More" }] },
            "summary": "done",
        }),
    );
    let linked = first(world, runner, cx);
    linked
        .engine
        .lifecycle()
        .runtime_mut()
        .set_graph_edits(true);
    let run = linked.start(with_workflow("ender"), cx);
    linked.drive(cx);
    (linked, run, sink)
}

#[gpui::test]
fn verify_pre_runs_before_the_run_end_landing(cx: &mut TestAppContext) {
    let world = World::new();
    write_definition(world.profile(), "ender", ENDER);
    let checks = Checks::register(cx);
    let (linked, run, sink) = ender_at_its_end(&world, &checks, cx);
    assert_eq!(checks.journal(), ["pre", "before_end"]);
    assert_eq!(
        markers(&logged(&world, &run)),
        ["verifying Pre", "verified Pre", "ending"]
    );

    sink.answer_last();
    linked.drive(cx);
    linked.approve(&run, MERGE_GATE, cx);
    // 52's rule asks the landing again once the gate closed.
    sink.answer_last();
    linked.drive(cx);
    assert_eq!(linked.status(&run), RunStatus::Succeeded);
    assert_eq!(
        checks.journal(),
        ["pre", "before_end", "before_end", "hook", "post"]
    );
}

#[gpui::test]
fn verify_crash_inside_the_landing_reenters_it_once_and_never_runs_pre_again(
    cx: &mut TestAppContext,
) {
    let world = World::new();
    write_definition(world.profile(), "ender", ENDER);
    let checks = Checks::register(cx);
    let (first, run, sink) = ender_at_its_end(&world, &checks, cx);
    let state = first.engine.lifecycle().state(&run).unwrap();
    assert!(state.pre_passed);
    assert_eq!(state.ending, Some(None));

    // A crash while the landing waits: a new engine loads the run.
    let reloaded = reload(&world, first.writes, cx);
    assert_eq!(
        checks.journal(),
        ["pre", "before_end", "before_end"],
        "the landing is entered again once, and Pre does not run"
    );
    sink.answer_last();
    reloaded.drive(cx);
    reloaded.approve(&run, MERGE_GATE, cx);
    sink.answer_last();
    reloaded.drive(cx);
    assert_eq!(reloaded.status(&run), RunStatus::Succeeded);
    assert_eq!(checks.calls("pre"), 1);
    assert_eq!(checks.calls("post"), 1);
    let markers = markers(&logged(&world, &run));
    assert_eq!(
        markers
            .iter()
            .filter(|marker| *marker == "advancing")
            .count(),
        1
    );
    assert_eq!(
        markers[markers.len() - 4..],
        [
            "advancing",
            "verifying Post",
            "verified Post",
            "ended Succeeded"
        ]
    );
}

#[gpui::test]
fn verify_crash_during_pre_runs_pre_again_from_its_start(cx: &mut TestAppContext) {
    let world = World::new();
    let checks = Checks::register(cx);
    checks.pre.hold.set(true);
    let first = first(&world, auto_runner(), cx);
    let run = first.start(StartRequest::new(LEAF), cx);
    first.drive(cx);
    assert_eq!(checks.journal(), ["pre"]);
    assert_eq!(markers(&logged(&world, &run)), ["verifying Pre"]);

    // The first engine's check never answers: a crash. A new engine runs Pre again.
    let reloaded = reload(&world, first.writes.clone(), cx);
    assert_eq!(checks.journal(), ["pre", "pre"]);
    checks.pre.release_last();
    reloaded.drive(cx);
    assert_eq!(
        markers(&logged(&world, &run)),
        ["verifying Pre", "verified Pre", "gate @merge"],
        "Verifying is not appended twice"
    );
    reloaded.approve(&run, MERGE_GATE, cx);
    assert_eq!(reloaded.status(&run), RunStatus::Succeeded);
    assert_eq!(checks.journal(), ["pre", "pre", "hook", "post"]);
}

#[gpui::test]
fn verify_crash_after_pre_passed_and_before_advancing_never_runs_pre_again(
    cx: &mut TestAppContext,
) {
    let world = World::new();
    let (_first, run, checks) = verified_run(&world, cx);
    cut_after(&world, &run, is_marker("verified Pre"));

    let writes = MemoryWrites::new(world.tree.clone());
    let reloaded = reload(&world, writes.clone(), cx);
    // Its merge gate was cut off with the rest: it is offered again.
    reloaded.approve(&run, MERGE_GATE, cx);
    assert_eq!(reloaded.status(&run), RunStatus::Succeeded);
    assert_eq!(checks.calls("pre"), 1, "Pre does not run again");
    assert_eq!(checks.calls("post"), 2);
    assert_eq!(writes.todo_states()[1].1, TodoState::Done);
}

/// Runs to the end with twin todos, cuts the log right after `Advancing`, and reloads it over
/// a work store where the run's todo is `advanced` or still open.
fn crash_after_advancing(advanced: bool, cx: &mut TestAppContext) {
    let mut world = World::new();
    twin_todos(&mut world);
    let (first, run, checks) = verified_run(&world, cx);
    assert_eq!(
        todo_states(&first.writes)[1..],
        [
            ("implement".to_string(), TodoState::Done),
            ("implement".to_string(), TodoState::Open),
        ]
    );
    let advancing = logged(&world, &run)
        .into_iter()
        .find(|event| matches!(event, Event::Advancing { .. }));
    assert_eq!(
        advancing,
        Some(Event::Advancing {
            todo_id: Some("0190aaaa-todo-implement".to_string())
        })
    );
    cut_after(&world, &run, is_marker("advancing"));

    let mut tree = world.tree.clone();
    if advanced {
        tree = first.writes.tree.lock().unwrap().clone();
    }
    let writes = MemoryWrites::new(tree);
    let reloaded = reload(&world, writes.clone(), cx);
    assert_eq!(reloaded.status(&run), RunStatus::Succeeded);
    // The run's todo is advanced exactly once, and the twin of the same name is untouched.
    assert_eq!(
        todo_states(&writes)[1..],
        [
            ("implement".to_string(), TodoState::Done),
            ("implement".to_string(), TodoState::Open),
        ]
    );
    let advances = writes.changes.lock().unwrap().len();
    assert_eq!(advances, usize::from(!advanced));
    assert_eq!(checks.calls("pre"), 1);
    assert_eq!(checks.calls("post"), 2, "Post runs");
    assert!(
        reloaded.merges.lock().unwrap().is_empty(),
        "nothing merges again"
    );
    let markers = markers(&logged(&world, &run));
    assert_eq!(
        markers[markers.len() - 4..],
        [
            "advancing",
            "verifying Post",
            "verified Post",
            "ended Succeeded"
        ]
    );
    assert_eq!(
        markers
            .iter()
            .filter(|marker| *marker == "advancing")
            .count(),
        1
    );
}

#[gpui::test]
fn verify_crash_after_advancing_and_before_the_advance_advances_that_todo_once(
    cx: &mut TestAppContext,
) {
    crash_after_advancing(false, cx);
}

#[gpui::test]
fn verify_crash_after_the_advance_and_before_post_advances_nothing_again(cx: &mut TestAppContext) {
    crash_after_advancing(true, cx);
}

#[gpui::test]
fn verify_crash_after_verifying_post_runs_only_post_again(cx: &mut TestAppContext) {
    let world = World::new();
    let (first, run, checks) = verified_run(&world, cx);
    cut_after(&world, &run, is_marker("verifying Post"));

    let writes = MemoryWrites::new(first.writes.tree.lock().unwrap().clone());
    let reloaded = reload(&world, writes.clone(), cx);
    assert_eq!(reloaded.status(&run), RunStatus::Succeeded);
    assert_eq!(checks.calls("pre"), 1);
    assert_eq!(checks.calls("post"), 2);
    assert!(
        writes.changes.lock().unwrap().is_empty(),
        "no advance again"
    );
    assert_eq!(writes.todo_states()[1].1, TodoState::Done);
}

#[gpui::test]
fn verify_crash_after_post_passed_ends_the_run_at_load_and_runs_nothing(cx: &mut TestAppContext) {
    let world = World::new();
    let (first, run, checks) = verified_run(&world, cx);
    cut_after(&world, &run, is_marker("verified Post"));

    let writes = MemoryWrites::new(first.writes.tree.lock().unwrap().clone());
    let reloaded = reload(&world, writes.clone(), cx);
    assert_eq!(reloaded.status(&run), RunStatus::Succeeded);
    assert_eq!(
        checks.journal(),
        ["pre", "hook", "post"],
        "nothing runs again"
    );
    assert!(writes.changes.lock().unwrap().is_empty());
    let markers = markers(&logged(&world, &run));
    assert_eq!(
        markers[markers.len() - 2..],
        ["verified Post", "ended Succeeded"]
    );
}

fn wait_failure() -> Failure {
    Failure::new(
        FailureReason::NetworkUnavailable,
        None,
        "github.com unreachable",
    )
}

#[gpui::test]
fn verify_wait_makes_the_whole_run_wait_and_its_clear_runs_the_phase_again(
    cx: &mut TestAppContext,
) {
    let world = World::new();
    let checks = Checks::register(cx);
    checks.pre.answer(VerifyStep::Wait(wait_failure()));
    checks.post.answer(VerifyStep::Wait(wait_failure()));
    let linked = first(&world, auto_runner(), cx);
    let run = linked.start(StartRequest::new(LEAF), cx);
    linked.drive(cx);

    let none: WaitKey = None;
    let state = linked.engine.lifecycle().state(&run).unwrap();
    let wait = state.env_waits.get(&none).expect("a wait of the whole run");
    assert_eq!(wait.reason, FailureReason::NetworkUnavailable);
    assert_eq!(wait.waits_for, "github.com unreachable");
    // With no probe only a person clears it; it holds no slot and is not queued.
    assert_eq!(linked.status(&run), RunStatus::WaitingOnYou);
    assert!(!linked.engine.lifecycle().runtime().is_queued(&run));
    linked.drive(cx);
    assert_eq!(checks.calls("pre"), 1, "nothing runs while it waits");

    cx.update(|cx| linked.engine.clear_wait(&run, &none, ClearedBy::Person, cx))
        .unwrap();
    linked.drive(cx);
    assert_eq!(checks.calls("pre"), 2, "Pre runs again from its start");
    linked.approve(&run, MERGE_GATE, cx);

    // Post waits too: its clear runs Post again and advances nothing twice.
    assert!(
        linked
            .engine
            .lifecycle()
            .state(&run)
            .unwrap()
            .env_waits
            .contains_key(&none)
    );
    cx.update(|cx| linked.engine.clear_wait(&run, &none, ClearedBy::Person, cx))
        .unwrap();
    linked.drive(cx);
    assert_eq!(linked.status(&run), RunStatus::Succeeded);
    assert_eq!(
        checks.journal(),
        ["pre", "pre", "hook", "post", "hook", "post"]
    );
    assert_eq!(
        linked.writes.changes.lock().unwrap().len(),
        2,
        "start and one advance"
    );
    assert_eq!(
        markers(&logged(&world, &run)),
        [
            "verifying Pre",
            "wait",
            "cleared",
            "verified Pre",
            "gate @merge",
            "advancing",
            "verifying Post",
            "wait",
            "cleared",
            "verifying Post",
            "verified Post",
            "ended Succeeded",
        ]
    );
}

#[gpui::test]
fn verify_fail_ends_the_run_failed_with_that_failure(cx: &mut TestAppContext) {
    let world = World::new();
    let checks = Checks::register(cx);
    let failure = Failure::new(
        FailureReason::ClaimNotVerified,
        None,
        "PR 7 is OPEN, not merged",
    );
    checks.pre.answer(VerifyStep::Fail(failure.clone()));
    let linked = first(&world, auto_runner(), cx);
    let run = linked.start(StartRequest::new(LEAF), cx);
    linked.drive(cx);

    assert_eq!(linked.status(&run), RunStatus::Failed);
    let (_, ended) = linked
        .engine
        .lifecycle()
        .state(&run)
        .unwrap()
        .ended
        .unwrap();
    assert_eq!(ended, Some(failure));
    assert_eq!(
        markers(&logged(&world, &run)),
        ["verifying Pre", "failed Pre", "ended Failed"]
    );
    assert_eq!(linked.writes.todo_states()[1].1, TodoState::Open);
    assert!(linked.merges.lock().unwrap().is_empty());
    assert_eq!(checks.calls("post"), 0);
}

#[gpui::test]
fn verify_with_the_setting_off_or_no_check_the_end_is_unchanged(cx: &mut TestAppContext) {
    // Checks registered, the setting off.
    let world = World::new();
    let checks = Checks::register(cx);
    let linked = super::task_link_tests::linked(&world, auto_runner(), cx);
    let run = linked.start(StartRequest::new(LEAF), cx);
    linked.drive(cx);
    linked.approve(&run, MERGE_GATE, cx);
    assert_eq!(linked.status(&run), RunStatus::Succeeded);
    assert_eq!(checks.journal(), ["hook"]);
    assert_eq!(
        markers(&logged(&world, &run)),
        ["gate @merge", "ended Succeeded"]
    );
}

#[gpui::test]
fn verify_with_the_setting_on_and_no_check_the_end_is_unchanged(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = first(&world, auto_runner(), cx);
    let run = linked.start(StartRequest::new(LEAF), cx);
    linked.drive(cx);
    linked.approve(&run, MERGE_GATE, cx);
    assert_eq!(linked.status(&run), RunStatus::Succeeded);
    assert_eq!(
        markers(&logged(&world, &run)),
        ["gate @merge", "ended Succeeded"]
    );
    assert_eq!(linked.writes.todo_states()[1].1, TodoState::Done);
}

#[gpui::test]
fn verify_an_uncleared_wait_wins_over_verifying_at_load(cx: &mut TestAppContext) {
    let world = World::new();
    let checks = Checks::register(cx);
    checks.pre.answer(VerifyStep::Wait(wait_failure()));
    let first = first(&world, auto_runner(), cx);
    let run = first.start(StartRequest::new(LEAF), cx);
    first.drive(cx);
    assert_eq!(markers(&logged(&world, &run)), ["verifying Pre", "wait"]);

    let reloaded = reload(&world, first.writes.clone(), cx);
    let none: WaitKey = None;
    let state = reloaded.engine.lifecycle().state(&run).unwrap();
    assert_eq!(state.verifying, Some(VerifyPhase::Pre));
    assert!(state.env_waits.contains_key(&none));
    assert_eq!(reloaded.status(&run), RunStatus::WaitingOnYou);
    assert_eq!(checks.calls("pre"), 1, "held in the wait: Pre does not run");

    cx.update(|cx| {
        reloaded
            .engine
            .clear_wait(&run, &none, ClearedBy::Person, cx)
    })
    .unwrap();
    reloaded.drive(cx);
    assert_eq!(checks.calls("pre"), 2, "it runs once the wait clears");
    reloaded.approve(&run, MERGE_GATE, cx);
    assert_eq!(reloaded.status(&run), RunStatus::Succeeded);
}

/// A `Pre` check that runs a process through the runtime and passes when it exits 0.
struct ProcessCheck {
    outputs: Rc<RefCell<Vec<Result<crate::runtime::ProcessOutput, Failure>>>>,
}

impl RunEndCheck for ProcessCheck {
    fn phase(&self) -> VerifyPhase {
        VerifyPhase::Pre
    }

    fn check(&self, run: &RunRef, _state: &RunState, cx: &mut App) -> GpuiTask<VerifyStep> {
        let request = crate::runtime::ProcessRequest {
            program: "verify-claims".to_string(),
            ..Default::default()
        };
        let process = run.run_process(request, cx);
        let outputs = self.outputs.clone();
        cx.spawn(async move |_| {
            let output = process.await;
            outputs.borrow_mut().push(output.clone());
            match output {
                Ok(output) if output.succeeded() => VerifyStep::Pass,
                Ok(output) => VerifyStep::Fail(Failure::new(
                    FailureReason::VerificationFailed,
                    None,
                    output.output,
                )),
                Err(failure) => VerifyStep::Fail(failure),
            }
        })
    }
}

#[gpui::test]
fn verify_a_check_runs_its_process_through_the_runtime_holding_a_run_slot(cx: &mut TestAppContext) {
    let world = World::new();
    let outputs: Rc<RefCell<Vec<_>>> = Rc::default();
    cx.update(|cx| {
        RunEndChecks::register(
            Rc::new(ProcessCheck {
                outputs: outputs.clone(),
            }),
            cx,
        )
    });
    let mut runner = auto_runner();
    runner.hold_processes = true;
    let linked = first(&world, runner, cx);
    let run = linked.start(StartRequest::new(LEAF), cx);
    linked.drive(cx);

    assert_eq!(
        linked.runner.lock().unwrap().in_flight(),
        [(run.clone(), NodeKey::verify_pre())]
    );
    assert_eq!(
        linked.engine.lifecycle().runtime().in_flight(&run),
        [NodeKey::verify_pre()]
    );
    assert!(outputs.borrow().is_empty());

    // A drain stops it; the check still waits, and the process starts again after it.
    let _drained = linked.engine.lifecycle().runtime_mut().drain();
    assert_eq!(
        linked.runner.lock().unwrap().stopped,
        [(run.clone(), NodeKey::verify_pre())]
    );
    linked.engine.lifecycle().runtime_mut().undrain();
    linked.drive(cx);
    assert_eq!(linked.runner.lock().unwrap().processes_started.len(), 2);

    linked.runner.lock().unwrap().release(&run);
    linked.drive(cx);
    assert_eq!(outputs.borrow().len(), 1);
    assert!(
        outputs.borrow()[0]
            .as_ref()
            .is_ok_and(|output| output.succeeded())
    );
    assert_eq!(linked.open_gates(&run).len(), 1, "on to the merge gate");
    let state = linked.engine.lifecycle().state(&run).unwrap();
    assert!(state.pre_passed);
    assert!(state.verify_running.is_none());
}
