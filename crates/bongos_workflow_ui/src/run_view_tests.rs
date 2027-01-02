//! Tests of the run view: what it shows of a run (and never of the worktree), the list and graph
//! toggle, and the approve of a gate card. A child of the view tests, so it shares the engine's
//! test world, definitions and scripted runner.

use std::sync::Arc;

use bongos_workflow_model::Limits;
use chrono::{DateTime, Duration, Utc};
use gpui::{AppContext as _, Entity};

use super::*;
use crate::commands::{APPROVE_NEEDS_A_PERSON, GATE_NEEDS_A_PERSON};
use crate::run_view::RunView;
use bongos_work_model::{AgentInput, PersonAtKeyboard};
use bongos_workflow::lifecycle::NOTHING_TO_ANSWER;
use bongos_workflow::present::run_view::{
    ALLOW_UNSANDBOXED_LABEL, Mode, STOP_LABEL, Snapshot, UNSANDBOXED_NOTE, dump, try_dir,
};
use bongos_workflow::remote::ALLOW_NEEDS_PERSON;
pub(super) use bongos_workflow::test_world::run_view::{engine_of, start, world};
use gpui::VisualTestContext;

const MARKER: &str = "WORKTREE-MARKER-9f3a1";

fn view(engine: &WorkflowEngine, run: &str, cx: &mut TestAppContext) -> Entity<RunView> {
    let engine = engine.clone();
    let run = run.to_string();
    cx.new(|cx| RunView::new(engine, run, cx))
}

#[gpui::test]
fn the_view_never_shows_what_is_in_the_worktree(cx: &mut TestAppContext) {
    let world = world();
    let engine = engine_of(&world, cx);
    let run = start(&engine, &world, "single", cx);
    let (worktree, attempt) = {
        engine.read(|runs: &RunsView<'_>| {
            (
                runs.worktree(&run).unwrap().path.clone(),
                runs.current_attempt_dir(&run).unwrap(),
            )
        })
    };
    fs::write(worktree.join("secret.txt"), MARKER).unwrap();
    fs::write(worktree.join("work.md"), MARKER).unwrap();
    // A log in the run's record is shown; the worktree is not read.
    let key = NodeKey::new("work", 1);
    let dir = try_dir(&attempt, &key, 1);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("stdout.log"), "a line of the log\n").unwrap();

    let view = view(&engine, &run, cx);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            for _ in 0..2 {
                let text = view.text();
                assert!(text.contains("Run single"), "{text}");
                assert!(text.contains("a line of the log"), "{text}");
                assert!(!text.contains(MARKER), "{text}");
                assert!(!text.contains("secret.txt"), "{text}");
                view.toggle_graph(cx);
            }
        })
    });
}

#[gpui::test]
fn g_toggles_between_the_list_and_the_graph(cx: &mut TestAppContext) {
    let world = world();
    let engine = engine_of(&world, cx);
    let run = start(&engine, &world, "two", cx);
    let view = view(&engine, &run, cx);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            assert_eq!(view.mode(), Mode::List);
            assert!(view.text().contains("nodes (run order)"));
            assert!(!view.text().contains("column 0"));
            view.toggle_graph(cx);
            assert_eq!(view.mode(), Mode::Graph);
            let text = view.text();
            assert!(text.contains("column 0"), "{text}");
            assert!(text.contains("plan -> work"), "{text}");
            view.toggle_graph(cx);
            assert_eq!(view.mode(), Mode::List);
        })
    });
}

#[gpui::test]
fn approving_a_gate_card_approves_the_gate(cx: &mut TestAppContext) {
    let world = world();
    let engine = engine_of(&world, cx);
    let run = start(&engine, &world, "gated", cx);
    let view = view(&engine, &run, cx);
    let key = cx.update(|cx| {
        view.update(cx, |view, _| {
            let snapshot = view.snapshot().unwrap();
            assert_eq!(snapshot.gates.len(), 1);
            assert_eq!(snapshot.gates[0].question, "Go ahead?");
            assert!(view.text().contains("gate at work: Go ahead?"));
            snapshot.gates[0].key.clone()
        })
    });
    assert_eq!(engine.open_gates(&run), vec![key.clone()]);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.approve_gate(&key, PersonAtKeyboard::for_test(), cx)
        })
    })
    .unwrap();
    assert!(engine.open_gates(&run).is_empty());
    cx.update(|cx| {
        view.update(cx, |view, _| {
            assert!(view.snapshot().unwrap().gates.is_empty());
        })
    });
}

#[gpui::test]
fn a_click_on_approve_in_an_agent_driven_window_is_refused_and_a_person_s_approves(
    cx: &mut TestAppContext,
) {
    let world = world();
    let engine = engine_of(&world, cx);
    let run = start(&engine, &world, "gated", cx);
    let view = view(&engine, &run, cx);
    let key = engine.open_gates(&run).into_iter().next().unwrap();
    let window = cx.add_empty_window();

    // The marker the click handler builds, in a window an attached agent drives.
    let refused = window.update(|window, cx| {
        AgentInput::mark(window, cx);
        let person = PersonAtKeyboard::from_action(window, cx);
        view.update(cx, |view, cx| view.approve_gate(&key, person, cx))
    });
    assert_eq!(refused, Err(APPROVE_NEEDS_A_PERSON.to_string()));
    assert_eq!(
        engine.open_gates(&run),
        vec![key.clone()],
        "the gate stays open"
    );

    // Inside agent input too, whatever the window.
    let refused = window.update(|window, cx| {
        let _agent = AgentInput::scope();
        let person = PersonAtKeyboard::from_action(window, cx);
        view.update(cx, |view, cx| view.approve_gate(&key, person, cx))
    });
    assert_eq!(refused, Err(APPROVE_NEEDS_A_PERSON.to_string()));
    assert_eq!(engine.open_gates(&run), vec![key.clone()]);

    // A person's press in a window no agent drives approves.
    let other = cx.add_empty_window();
    other
        .update(|window, cx| {
            let person = PersonAtKeyboard::from_action(window, cx);
            assert!(!person.is_refused());
            view.update(cx, |view, cx| view.approve_gate(&key, person, cx))
        })
        .unwrap();
    assert!(engine.open_gates(&run).is_empty());
}

#[gpui::test]
fn the_dump_writes_the_text_of_the_view(cx: &mut TestAppContext) {
    let world = world();
    let engine = engine_of(&world, cx);
    let run = start(&engine, &world, "two", cx);
    let data = bongos_workflow::present::run_view::RunData::of(
        &engine,
        &run,
        Limits::default().session_limit(),
    )
    .unwrap();
    let text = Snapshot::build(&data, None).text(Mode::List);
    let path = dump(&world.root.join("logs"), &text).unwrap();
    assert!(path.ends_with("workflow-run-view.txt"));
    assert_eq!(fs::read_to_string(path).unwrap(), text);
}

#[gpui::test]
fn focusing_a_task_shows_its_active_run_only(cx: &mut TestAppContext) {
    let world = world();
    let engine = engine_of(&world, cx);
    assert_eq!(
        bongos_workflow::present::run_view::run_to_show(&engine, Some(LEAF)),
        None
    );
    assert_eq!(
        bongos_workflow::present::run_view::run_to_show(&engine, None),
        None
    );
    let run = start(&engine, &world, "gated", cx);
    assert_eq!(
        bongos_workflow::present::run_view::run_to_show(&engine, Some(LEAF)),
        Some(run)
    );
    assert_eq!(
        bongos_workflow::present::run_view::run_to_show(&engine, Some("other")),
        None
    );
}

const CHECKED: &str = r#"
schema = 1
name = "checked"
start = "verify"

[nodes.verify]
kind = "program"
use = "checks"
routes = [
  { when = { verdict = "pass" }, to = "done" },
  { when = { verdict = "fail" }, to = "broken" },
]

[ends.done]
kind = "success"

[ends.broken]
kind = "failure"
"#;

/// Answers one line for every key it is asked about, and remembers what it was asked.
struct FixedStatus(std::rc::Rc<std::cell::RefCell<Vec<(String, NodeKey)>>>);

impl bongos_workflow::node_status::NodeStatusSource for FixedStatus {
    fn status(
        &self,
        run_id: &str,
        key: &NodeKey,
        _: &gpui::App,
    ) -> Option<bongos_workflow::node_status::NodeStatus> {
        self.0.borrow_mut().push((run_id.to_string(), key.clone()));
        Some(bongos_workflow::node_status::NodeStatus {
            line: "tests: running part 2 of 3, 1 kept".to_string(),
            detail: Some("tests: waited 4m for test-slots".to_string()),
        })
    }
}

#[gpui::test]
fn a_running_node_shows_the_line_of_its_status_source(cx: &mut TestAppContext) {
    let world = world();
    write_definition(world.profile(), "checked", CHECKED);
    let engine = engine_of(&world, cx);
    let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    cx.update(|cx| {
        bongos_workflow::node_status::NodeStatusSources::register(
            "checks",
            std::rc::Rc::new(FixedStatus(asked.clone())),
            cx,
        )
    });
    let run = start(&engine, &world, "checked", cx);
    let view = view(&engine, &run, cx);
    let text = cx.update(|cx| view.read(cx).text());
    let lines: Vec<&str> = text.lines().collect();
    let at = lines
        .iter()
        .position(|line| line.trim_start().starts_with("verify"))
        .expect("the node's row");
    assert_eq!(
        lines[at + 1],
        "    tests: running part 2 of 3, 1 kept",
        "{text}"
    );
    assert!(
        text.contains("  live: tests: waited 4m for test-slots"),
        "{text}"
    );
    // A checks node holds no session slot.
    assert!(text.contains("sessions 0 of"), "{text}");
    assert!(
        asked
            .borrow()
            .iter()
            .all(|(asked_run, key)| *asked_run == run && key.node == "verify")
    );

    // Once the node is no longer running, it shows no line.
    engine.test_lifecycle().runtime_mut().cancel(&run).unwrap();
    cx.update(|cx| view.update(cx, |view, cx| view.refresh(cx)));
    let text = cx.update(|cx| view.read(cx).text());
    assert!(!text.contains("running part 2 of 3"), "{text}");
}

#[test]
fn the_view_text_gives_the_cost_cap_reason() {
    use bongos_workflow_model::{Event, NodeKey, parse, replay};
    let definition = parse(
        r#"
schema = 1
name = "single"
start = "implement"

[nodes.implement]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#,
    )
    .unwrap();
    let state = replay(&[
        Event::Created,
        Event::CapReached {
            cap_usd: 5.0,
            cost_usd: 5.12,
            key: NodeKey::new("implement", 1),
        },
        Event::Halted,
    ]);
    let data = bongos_workflow::present::run_view::RunData {
        run: "run".to_string(),
        workflow: "single".to_string(),
        layer: "user".to_string(),
        todo: "todo".to_string(),
        definition,
        state,
        worktree: None,
        attempt_dir: None,
        session_limit: 6,
        node_status: Default::default(),
        unsandboxed: false,
        unattended: None,
        sections: Vec::new(),
    };
    let snapshot = Snapshot::build(&data, None);
    assert_eq!(
        snapshot.cap_reason.as_deref(),
        Some("cost cap of $5.00 reached at node implement")
    );
    assert!(
        snapshot
            .text(Mode::List)
            .contains("halted: cost cap of $5.00 reached at node implement")
    );
}

// Cancelling a built-in's start gate from the run view, `workflow: cancel gate` and the verb a
// writer runs for another process.

use bongos_workflow::builtin_nodes::{BuiltinNode, BuiltinNodes, BuiltinStart};
use bongos_workflow::commands::{GATE_CANCELLED, NO_START_GATE};
use bongos_workflow::lifecycle::PERSON_ONLY_REFUSAL;
use bongos_workflow::remote::{WorkflowPayload, WorkflowVerb, execute};
use bongos_workflow::runtime::Finish;
use bongos_workflow_model::FailureReason;
use bongos_workflow_model::record::EndState;
use gpui::BorrowAppContext as _;

/// A program node whose built-in asks a question before every try.
const ASKING: &str = r#"
schema = 1
name = "asking"
start = "post"

[nodes.post]
kind = "program"
use = "wait"
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// A built-in that asks before each try and counts its starts; no try ever finishes.
#[derive(Default)]
struct AskingNode(std::sync::Mutex<usize>);

impl AskingNode {
    fn starts(&self) -> usize {
        *self.0.lock().unwrap()
    }
}

impl BuiltinNode for AskingNode {
    fn start_gate(&self, _: &BuiltinStart<'_>) -> Option<String> {
        Some("Post this to #team?".to_string())
    }

    fn start(&self, _: BuiltinStart<'_>) -> Result<(), bongos_workflow_model::Failure> {
        *self.0.lock().unwrap() += 1;
        Ok(())
    }

    fn poll(&self) -> Vec<Finish> {
        Vec::new()
    }

    fn stop(&self, _: &[(String, NodeKey)]) {}
}

/// The engine of `world` over the settings already installed, with `node` as the `wait` built-in.
fn asking_engine(world: &World, node: &Arc<AskingNode>) -> WorkflowEngine {
    let worktrees = DirWorktrees {
        root: world.root.join("runs"),
        error: world.worktree_error.clone(),
    };
    let lifecycle = Lifecycle::new(
        Box::new(FakeRunner::new()) as EngineRunner,
        Box::new(worktrees),
        world.settings(),
    );
    let engine = WorkflowEngine::with_lifecycle(world.dirs.clone(), lifecycle);
    let builtins = BuiltinNodes::default();
    builtins.insert("wait", node.clone());
    engine.test_lifecycle().runtime_mut().set_builtins(builtins);
    engine
}

fn asking_world() -> World {
    let world = world();
    write_definition(world.profile(), "asking", ASKING);
    world
}

/// Ticks `run` a few times: a cancelled start gate must not come back as a new try.
fn tick(engine: &WorkflowEngine, cx: &mut TestAppContext) {
    for _ in 0..4 {
        engine.test_lifecycle().tick();
        cx.update(|cx| engine.publish(cx));
    }
}

/// The run failed on `post` with `GateCancelled`, never started it and asks nothing more.
fn assert_cancelled(engine: &WorkflowEngine, run: &str, node: &AskingNode) {
    let state = engine.read(|runs: &RunsView<'_>| runs.state(run)).unwrap();
    let (end, failure) = state.ended.clone().expect("the run ended");
    assert_eq!(end, EndState::Failed);
    assert_eq!(failure.unwrap().reason, FailureReason::GateCancelled);
    assert!(state.open_gates.is_empty(), "not retried: no new gate");
    assert_eq!(node.starts(), 0, "the step never started");
}

#[gpui::test]
fn cancelling_a_start_gate_card_fails_the_step_without_a_retry(cx: &mut TestAppContext) {
    let world = asking_world();
    let node = Arc::new(AskingNode::default());
    engine_of(&world, cx);
    let engine = asking_engine(&world, &node);
    let run = start(&engine, &world, "asking", cx);
    let view = view(&engine, &run, cx);
    let key = cx.update(|cx| {
        let snapshot = view.read(cx).snapshot().unwrap().clone();
        assert_eq!(snapshot.gates.len(), 1);
        assert!(snapshot.gates[0].start_gate, "a start gate card");
        snapshot.gates[0].key.clone()
    });
    assert_eq!(engine.start_gates(&run), vec![key.clone()]);

    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.cancel_gate(&key, PersonAtKeyboard::for_test(), cx)
        })
    })
    .unwrap();
    tick(&engine, cx);
    assert_cancelled(&engine, &run, &node);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.refresh(cx);
            assert!(view.snapshot().unwrap().gates.is_empty());
        })
    });
    // A second cancel finds no gate.
    let again = cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.cancel_gate(&key, PersonAtKeyboard::for_test(), cx)
        })
    });
    assert!(again.is_err(), "{again:?}");
}

#[gpui::test]
fn a_static_gate_card_is_not_a_start_gate_and_cannot_be_cancelled(cx: &mut TestAppContext) {
    let world = world();
    let engine = engine_of(&world, cx);
    let run = start(&engine, &world, "gated", cx);
    let view = view(&engine, &run, cx);
    let key = cx.update(|cx| {
        let snapshot = view.read(cx).snapshot().unwrap().clone();
        assert!(!snapshot.gates[0].start_gate);
        snapshot.gates[0].key.clone()
    });
    assert!(engine.start_gates(&run).is_empty());
    let cancelled = cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.cancel_gate(&key, PersonAtKeyboard::for_test(), cx)
        })
    });
    assert!(cancelled.is_err(), "{cancelled:?}");
    assert_eq!(engine.open_gates(&run), vec![key]);
}

#[gpui::test]
fn the_cancel_gate_verb_is_refused_for_a_peer_without_a_person_and_runs_for_a_window(
    cx: &mut TestAppContext,
) {
    let world = asking_world();
    let node = Arc::new(AskingNode::default());
    engine_of(&world, cx);
    let engine = asking_engine(&world, &node);
    cx.update(|cx| cx.set_global(engine.clone()));
    let payload = |run: &str| WorkflowPayload {
        run: Some(run.to_string()),
        ..WorkflowPayload::default()
    };

    let run = start(&engine, &world, "asking", cx);
    // The command line cannot attest a person: refused, and the gate stays open.
    let refused = cx.update(|cx| execute(WorkflowVerb::CancelGate, payload(&run), false, cx));
    assert_eq!(refused, Err(PERSON_ONLY_REFUSAL.to_string()));
    tick(&engine, cx);
    assert_eq!(engine.start_gates(&run).len(), 1, "the gate is still open");
    assert_eq!(
        engine
            .read(|runs: &RunsView<'_>| runs.state(&run))
            .unwrap()
            .ended,
        None
    );

    // A window speaks for a person.
    let done = cx.update(|cx| execute(WorkflowVerb::CancelGate, payload(&run), true, cx));
    assert_eq!(done, Ok(GATE_CANCELLED.to_string()));
    tick(&engine, cx);
    assert_cancelled(&engine, &run, &node);
    // Nothing is left to cancel.
    let none = cx.update(|cx| execute(WorkflowVerb::CancelGate, payload(&run), true, cx));
    assert_eq!(none, Err(NO_START_GATE.to_string()));
    assert_eq!(
        serde_json::to_value(WorkflowVerb::CancelGate).unwrap(),
        serde_json::json!("cancel-gate")
    );
}

#[gpui::test]
async fn workflow_cancel_gate_in_a_run_view_cancels_its_start_gate(cx: &mut TestAppContext) {
    let (workspace, _, cx) = crate::actions_tests::workspace_with_actions(cx).await;
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.workflows.get_or_insert_default().enabled = Some(true);
            });
        })
    });
    let world = asking_world();
    let node = Arc::new(AskingNode::default());
    let engine = asking_engine(&world, &node);
    cx.update(|_, cx| cx.set_global(engine.clone()));
    let run = start(&engine, &world, "asking", cx);
    workspace.update_in(cx, |workspace, window, cx| {
        crate::run_view::show(engine.clone(), run.clone(), workspace, window, cx)
    });
    cx.run_until_parked();

    let action = cx.update(|_, cx| cx.build_action("workflow::CancelGate", None).unwrap());
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
    cx.update(|_, cx| assert_eq!(cx.global::<crate::actions::LastToast>().0, GATE_CANCELLED));
    tick(&engine, cx);
    assert_cancelled(&engine, &run, &node);

    // Nothing is left to cancel.
    let action = cx.update(|_, cx| cx.build_action("workflow::CancelGate", None).unwrap());
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
    cx.update(|_, cx| assert_eq!(cx.global::<crate::actions::LastToast>().0, NO_START_GATE));
}

/// One program node.
const SANDBOXED: &str = r#"
schema = 1
name = "sandboxed"
start = "lint"

[nodes.lint]
kind = "program"
script = "lint.py"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// The instant the fake clock reads, as an offset from the epoch.
fn fake_now() -> DateTime<Utc> {
    DateTime::<Utc>::UNIX_EPOCH + Duration::seconds(3_723)
}

/// A run of `sandboxed` whose node finds no OS sandbox, so it asks, on an engine whose answers
/// are timed by the fake clock, with a view of it.
fn asked_run(cx: &mut TestAppContext) -> (WorkflowEngine, String, Entity<RunView>, World) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        WorkflowsSettings::register(cx);
    });
    let (engine, run, world) = asked_engine(cx);
    let view = view(&engine, &run, cx);
    (engine, run, view, world)
}

/// The engine and run of [`asked_run`], on the settings already installed.
fn asked_engine(cx: &mut TestAppContext) -> (WorkflowEngine, String, World) {
    let world = world();
    write_definition(world.profile(), "sandboxed", SANDBOXED);
    fs::write(
        world.profile().join("sandboxed").join("lint.py"),
        "print('ok')\n",
    )
    .unwrap();
    // An unattended run is refused rather than asked, so the project default is off here.
    cx.update(|cx| bongos_workflow::ProjectUnattended::set(|_, _| false, cx));
    let mut runner = FakeRunner::new();
    runner.no_sandbox.insert("lint".to_string());
    let worktrees = DirWorktrees {
        root: world.root.join("runs"),
        error: world.worktree_error.clone(),
    };
    let mut lifecycle = Lifecycle::new(
        Box::new(runner) as EngineRunner,
        Box::new(worktrees),
        world.settings(),
    );
    lifecycle.set_wall_clock(Arc::new(fake_now));
    let engine = WorkflowEngine::with_lifecycle(world.dirs.clone(), lifecycle);
    let run = start(&engine, &world, "sandboxed", cx);
    (engine, run, world)
}

#[gpui::test]
fn the_buttons_answer_the_ask_through_the_lifecycle(cx: &mut TestAppContext) {
    // Allow: the ask is answered, the run is granted and its held node starts.
    let (engine, run, view, _world) = asked_run(cx);
    let text = cx.update(|cx| view.read(cx).text());
    assert!(
        text.contains("sandbox ask: Program node 'lint' was not run"),
        "{text}"
    );
    assert!(
        text.contains(ALLOW_UNSANDBOXED_LABEL) && text.contains(STOP_LABEL),
        "{text}"
    );
    assert_eq!(
        engine.read(|runs: &RunsView<'_>| runs.status(&run)),
        Some(RunStatus::WaitingOnYou)
    );
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.allow_unsandboxed(PersonAtKeyboard::for_test(), cx)
        })
    })
    .unwrap();
    assert_eq!(
        engine.read(|runs: &RunsView<'_>| runs.consent_question(&run)),
        None
    );
    assert!(
        engine
            .read(|runs: &RunsView<'_>| runs.consent_grant(&run))
            .is_some()
    );
    // A second window answering finds nothing to answer.
    let other_window = self::view(&engine, &run, cx);
    let second = cx.update(|cx| {
        other_window.update(cx, |view, cx| {
            view.allow_unsandboxed(PersonAtKeyboard::for_test(), cx)
        })
    });
    assert_eq!(second, Err(NOTHING_TO_ANSWER.to_string()));
    let text = cx.update(|cx| view.read(cx).text());
    assert!(!text.contains("sandbox ask:"), "{text}");

    // Stop: the ask is answered and nothing is granted.
    let (engine, run, view, _world) = asked_run(cx);
    cx.update(|cx| view.update(cx, |view, cx| view.refuse_unsandboxed(cx)))
        .unwrap();
    assert_eq!(
        engine.read(|runs: &RunsView<'_>| runs.consent_question(&run)),
        None
    );
    assert_eq!(
        engine.read(|runs: &RunsView<'_>| runs.consent_grant(&run)),
        None
    );
    for _ in 0..4 {
        engine.test_lifecycle().tick();
    }
    assert_eq!(
        engine.read(|runs: &RunsView<'_>| runs.status(&run)),
        Some(RunStatus::Failed)
    );
}

#[gpui::test]
fn the_unsandboxed_note_shows_only_while_a_grant_is_live(cx: &mut TestAppContext) {
    let (engine, run, view, _world) = asked_run(cx);
    let shows = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.refresh(cx);
                view.text().contains(UNSANDBOXED_NOTE)
            })
        })
    };
    assert!(!shows(cx), "no note while the ask is open");
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.allow_unsandboxed(PersonAtKeyboard::for_test(), cx)
        })
    })
    .unwrap();
    assert!(shows(cx), "the note shows while the grant is live");
    cx.update(|cx| engine.cancel(&run, cx)).unwrap();
    assert_eq!(
        engine.read(|runs: &RunsView<'_>| runs.consent_grant(&run)),
        None
    );
    assert!(!shows(cx), "the grant ended with the run");
}

#[gpui::test]
fn history_rows_show_the_time_of_the_fake_clock(cx: &mut TestAppContext) {
    let (_engine, _run, view, _world) = asked_run(cx);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.allow_unsandboxed(PersonAtKeyboard::for_test(), cx)
        })
    })
    .unwrap();
    let expected = format!(
        "sandbox answer: allowed to run without a sandbox by {} at {}",
        bongos_workflow::lifecycle::BY_PERSON,
        bongos_workflow::consent::rfc3339(fake_now())
    );
    let text = cx.update(|cx| view.read(cx).text());
    assert!(text.contains(&expected), "{text}");
}

#[gpui::test]
fn a_cancel_or_allow_press_in_an_agent_driven_window_is_refused_and_a_person_s_goes_through(
    cx: &mut TestAppContext,
) {
    // Cancel step on a start gate card.
    let world = asking_world();
    let node = Arc::new(AskingNode::default());
    engine_of(&world, cx);
    let engine = asking_engine(&world, &node);
    let run = start(&engine, &world, "asking", cx);
    let view = view(&engine, &run, cx);
    let key = engine.start_gates(&run).into_iter().next().unwrap();
    let window = cx.add_empty_window();
    let refused = window.update(|window, cx| {
        AgentInput::mark(window, cx);
        let person = PersonAtKeyboard::from_action(window, cx);
        view.update(cx, |view, cx| view.cancel_gate(&key, person, cx))
    });
    assert_eq!(refused, Err(GATE_NEEDS_A_PERSON.to_string()));
    tick(&engine, window);
    assert_eq!(
        engine.start_gates(&run),
        vec![key.clone()],
        "the gate stays open"
    );
    assert_eq!(
        engine
            .read(|runs: &RunsView<'_>| runs.state(&run))
            .unwrap()
            .ended,
        None
    );
    let other = cx.add_empty_window();
    other
        .update(|window, cx| {
            let person = PersonAtKeyboard::from_action(window, cx);
            view.update(cx, |view, cx| view.cancel_gate(&key, person, cx))
        })
        .unwrap();
    tick(&engine, other);
    assert_cancelled(&engine, &run, &node);

    // Run once without a sandbox.
    let (engine, run, view, _world) = asked_run(cx);
    let window = cx.add_empty_window();
    let refused = window.update(|window, cx| {
        AgentInput::mark(window, cx);
        let person = PersonAtKeyboard::from_action(window, cx);
        view.update(cx, |view, cx| view.allow_unsandboxed(person, cx))
    });
    assert_eq!(refused, Err(ALLOW_NEEDS_PERSON.to_string()));
    assert!(
        engine
            .read(|runs: &RunsView<'_>| runs.consent_question(&run))
            .is_some(),
        "still asked"
    );
    assert_eq!(
        engine.read(|runs: &RunsView<'_>| runs.consent_grant(&run)),
        None,
        "nothing granted"
    );
    let other = cx.add_empty_window();
    other
        .update(|window, cx| {
            let person = PersonAtKeyboard::from_action(window, cx);
            view.update(cx, |view, cx| view.allow_unsandboxed(person, cx))
        })
        .unwrap();
    assert!(
        engine
            .read(|runs: &RunsView<'_>| runs.consent_grant(&run))
            .is_some()
    );
}

/// Dispatches the action named `name` in the window of `cx`.
fn dispatch_in(name: &str, cx: &mut VisualTestContext) {
    let action = cx.update(|_, cx| cx.build_action(name, None).unwrap());
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
}

fn last_toast(cx: &mut VisualTestContext) -> String {
    cx.update(|_, cx| cx.global::<crate::actions::LastToast>().0.clone())
}

/// A key press the platform delivers to the window of `cx`: the person is at the keyboard again.
fn person_presses_a_key(cx: &mut VisualTestContext) {
    let window = cx.update(|window, _| window.window_handle());
    cx.simulate_platform_input(
        window,
        gpui::PlatformInput::KeyDown(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("a").unwrap(),
            is_held: false,
            prefer_character_input: false,
        }),
    );
    cx.run_until_parked();
}

fn enable_workflows(cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.workflows.get_or_insert_default().enabled = Some(true);
            });
        })
    });
}

#[gpui::test]
async fn gate_commands_in_an_agent_driven_window_are_refused_and_a_person_s_go_through(
    cx: &mut TestAppContext,
) {
    let (workspace, _, cx) = crate::actions_tests::workspace_with_actions(cx).await;
    enable_workflows(cx);
    let world = asking_world();
    let node = Arc::new(AskingNode::default());
    let engine = asking_engine(&world, &node);
    cx.update(|_, cx| cx.set_global(engine.clone()));
    let run = start(&engine, &world, "asking", cx);
    workspace.update_in(cx, |workspace, window, cx| {
        crate::run_view::show(engine.clone(), run.clone(), workspace, window, cx)
    });
    cx.run_until_parked();
    let gates = engine.start_gates(&run);
    assert_eq!(gates.len(), 1);

    cx.update(|window, cx| AgentInput::mark(window, cx));
    for (name, refusal) in [
        ("workflow::Approve", APPROVE_NEEDS_A_PERSON),
        ("workflow::Revise", GATE_NEEDS_A_PERSON),
        ("workflow::CancelGate", GATE_NEEDS_A_PERSON),
    ] {
        dispatch_in(name, cx);
        assert_eq!(last_toast(cx), refusal, "{name}");
        tick(&engine, cx);
        assert_eq!(engine.start_gates(&run), gates, "{name} decided nothing");
        assert_eq!(
            engine
                .read(|runs: &RunsView<'_>| runs.state(&run))
                .unwrap()
                .ended,
            None
        );
        assert_eq!(node.starts(), 0, "{name} started nothing");
    }

    // The person's own key press ends the mark: revise is no longer refused and cancel gate
    // cancels.
    person_presses_a_key(cx);
    cx.update(|_, cx| cx.set_global(crate::actions::LastToast(String::new())));
    dispatch_in("workflow::Revise", cx);
    assert_ne!(last_toast(cx), GATE_NEEDS_A_PERSON);
    dispatch_in("workflow::CancelGate", cx);
    assert_eq!(last_toast(cx), GATE_CANCELLED);
    tick(&engine, cx);
    assert_cancelled(&engine, &run, &node);
}

#[gpui::test]
async fn allowing_without_a_sandbox_in_an_agent_driven_window_is_refused(cx: &mut TestAppContext) {
    let (workspace, _, cx) = crate::actions_tests::workspace_with_actions(cx).await;
    enable_workflows(cx);
    let (engine, run, _world) = asked_engine(cx);
    cx.update(|_, cx| cx.set_global(engine.clone()));
    workspace.update_in(cx, |workspace, window, cx| {
        crate::run_view::show(engine.clone(), run.clone(), workspace, window, cx)
    });
    cx.run_until_parked();
    let view = workspace
        .read_with(cx, |workspace, cx| workspace.active_item_as::<RunView>(cx))
        .expect("the run view is in front");
    assert!(
        engine
            .read(|runs: &RunsView<'_>| runs.consent_question(&run))
            .is_some()
    );

    cx.update(|window, cx| AgentInput::mark(window, cx));
    dispatch_in("workflow::AllowUnsandboxedOnce", cx);
    assert_eq!(last_toast(cx), ALLOW_NEEDS_PERSON);
    view.update_in(cx, |view, window, cx| view.press_consent(true, window, cx));
    cx.run_until_parked();
    assert_eq!(last_toast(cx), ALLOW_NEEDS_PERSON);
    assert!(
        engine
            .read(|runs: &RunsView<'_>| runs.consent_question(&run))
            .is_some(),
        "still asked"
    );
    assert_eq!(
        engine.read(|runs: &RunsView<'_>| runs.consent_grant(&run)),
        None,
        "nothing granted"
    );

    // The person's press of the same button allows.
    person_presses_a_key(cx);
    view.update_in(cx, |view, window, cx| view.press_consent(true, window, cx));
    cx.run_until_parked();
    assert_eq!(
        engine.read(|runs: &RunsView<'_>| runs.consent_question(&run)),
        None
    );
    assert!(
        engine
            .read(|runs: &RunsView<'_>| runs.consent_grant(&run))
            .is_some()
    );
}

#[test]
fn a_failed_run_shows_its_class_after_a_reload() {
    use bongos_workflow_model::record::EndState;
    use bongos_workflow_model::{Event, Failure, FailureReason, NodeKey, parse, replay};
    let definition = parse(
        r#"
schema = 1
name = "single"
start = "implement"

[nodes.implement]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#,
    )
    .unwrap();
    let events = [
        Event::Created,
        Event::Ended {
            state: EndState::Failed,
            failure: Some(Failure::new(
                FailureReason::DiskBelowFloor,
                Some(NodeKey::new("implement", 1)),
                "",
            )),
            note: None,
        },
    ];
    // The log as written, read back line by line.
    let reloaded = events
        .iter()
        .map(|event| serde_json::to_string(event).unwrap())
        .map(|line| serde_json::from_str::<Event>(&line).unwrap())
        .collect::<Vec<_>>();
    let data = bongos_workflow::present::run_view::RunData {
        run: "run".to_string(),
        workflow: "single".to_string(),
        layer: "user".to_string(),
        todo: "todo".to_string(),
        definition,
        state: replay(&reloaded),
        worktree: None,
        attempt_dir: None,
        session_limit: 6,
        node_status: Default::default(),
        unsandboxed: false,
        unattended: None,
        sections: Vec::new(),
    };
    let snapshot = Snapshot::build(&data, None);
    assert_eq!(
        snapshot.failure_class,
        Some(bongos_workflow_model::FailureClass::Environment)
    );
    assert!(
        snapshot
            .text(Mode::List)
            .contains("failure (environment): disk below floor at implement#1")
    );
}

#[test]
fn the_header_shows_whether_the_run_is_unattended_and_why() {
    use bongos_workflow_model::record::EndState;
    use bongos_workflow_model::{Event, Failure, FailureReason, NodeKey, parse, replay};
    let definition = parse(
        r#"
schema = 1
name = "single"
start = "implement"

[nodes.implement]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#,
    )
    .unwrap();
    let events = [
        Event::Created,
        Event::Ended {
            state: EndState::Failed,
            failure: Some(Failure::new(
                FailureReason::DiskBelowFloor,
                Some(NodeKey::new("implement", 1)),
                "",
            )),
            note: None,
        },
    ];
    // The log as written, read back line by line.
    let reloaded = events
        .iter()
        .map(|event| serde_json::to_string(event).unwrap())
        .map(|line| serde_json::from_str::<Event>(&line).unwrap())
        .collect::<Vec<_>>();
    let data = bongos_workflow::present::run_view::RunData {
        run: "run".to_string(),
        workflow: "single".to_string(),
        layer: "user".to_string(),
        todo: "todo".to_string(),
        definition,
        state: replay(&reloaded),
        worktree: None,
        attempt_dir: None,
        session_limit: 6,
        node_status: Default::default(),
        unsandboxed: false,
        unattended: Some(UnattendedChoice {
            value: true,
            source: UnattendedSource::Project,
        }),
        sections: Vec::new(),
    };
    let snapshot = Snapshot::build(&data, None);
    assert!(
        snapshot
            .text(Mode::List)
            .contains("unattended: on (project setting)")
    );
    let old = Snapshot::build(
        &bongos_workflow::present::run_view::RunData {
            unattended: None,
            ..data.clone()
        },
        None,
    );
    assert!(old.text(Mode::List).contains("unattended: not recorded"));
    let started = Snapshot::build(
        &bongos_workflow::present::run_view::RunData {
            unattended: Some(UnattendedChoice {
                value: false,
                source: UnattendedSource::Start,
            }),
            ..data
        },
        None,
    );
    assert!(
        started
            .text(Mode::List)
            .contains("unattended: off (your choice)")
    );
}
