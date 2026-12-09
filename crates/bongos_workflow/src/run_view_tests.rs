//! Tests of the run view: what it shows of a run (and never of the worktree), the list and graph
//! toggle, and the approve of a gate card. A child of the lifecycle tests, so it shares their
//! world, definitions and scripted runner.

use std::sync::Arc;

use bongos_workflow_model::Limits;
use chrono::{DateTime, Duration, Utc};
use gpui::{AppContext as _, Entity};

use super::*;
use crate::lifecycle::NOTHING_TO_ANSWER;
use crate::run_view::{
    ALLOW_UNSANDBOXED_LABEL, Mode, RunView, STOP_LABEL, Snapshot, UNSANDBOXED_NOTE, dump, try_dir,
};

const MARKER: &str = "WORKTREE-MARKER-9f3a1";

const GATED: &str = r#"
schema = 1
name = "gated"
start = "work"

[nodes.work]
kind = "agent"
prompt = "work.md"
gate = { when = "before", question = "Go ahead?" }
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

pub(super) fn world() -> World {
    let world = World::new();
    write_definition(world.profile(), "gated", GATED);
    world
}

pub(super) fn engine_of(world: &World, cx: &mut TestAppContext) -> WorkflowEngine {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        WorkflowsSettings::register(cx);
    });
    let worktrees = DirWorktrees {
        root: world.root.join("runs"),
        error: world.worktree_error.clone(),
    };
    let lifecycle = Lifecycle::new(
        Box::new(FakeRunner::new()) as EngineRunner,
        Box::new(worktrees),
        world.settings(),
    );
    WorkflowEngine::with_lifecycle(world.dirs.clone(), lifecycle)
}

pub(super) fn start(
    engine: &WorkflowEngine,
    world: &World,
    workflow: &str,
    cx: &mut TestAppContext,
) -> String {
    let run = cx
        .update(|cx| engine.start_in(with_workflow(workflow), &world.tree, cx))
        .unwrap();
    for _ in 0..4 {
        engine.lifecycle().tick();
        cx.update(|cx| engine.publish(cx));
    }
    run
}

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
        let lifecycle = engine.lifecycle();
        (
            lifecycle.worktree(&run).unwrap().path.clone(),
            lifecycle.current_attempt_dir(&run).unwrap(),
        )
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
    cx.update(|cx| view.update(cx, |view, cx| view.approve_gate(&key, cx)))
        .unwrap();
    assert!(engine.open_gates(&run).is_empty());
    cx.update(|cx| {
        view.update(cx, |view, _| {
            assert!(view.snapshot().unwrap().gates.is_empty());
        })
    });
}

#[gpui::test]
fn the_dump_writes_the_text_of_the_view(cx: &mut TestAppContext) {
    let world = world();
    let engine = engine_of(&world, cx);
    let run = start(&engine, &world, "two", cx);
    let data =
        crate::run_view::RunData::of(&engine, &run, Limits::default().session_limit()).unwrap();
    let text = Snapshot::build(&data, None).text(Mode::List);
    let path = dump(&world.root.join("logs"), &text).unwrap();
    assert!(path.ends_with("workflow-run-view.txt"));
    assert_eq!(fs::read_to_string(path).unwrap(), text);
}

#[gpui::test]
fn focusing_a_task_shows_its_active_run_only(cx: &mut TestAppContext) {
    let world = world();
    let engine = engine_of(&world, cx);
    assert_eq!(crate::run_view::run_to_show(&engine, Some(LEAF)), None);
    assert_eq!(crate::run_view::run_to_show(&engine, None), None);
    let run = start(&engine, &world, "gated", cx);
    assert_eq!(crate::run_view::run_to_show(&engine, Some(LEAF)), Some(run));
    assert_eq!(crate::run_view::run_to_show(&engine, Some("other")), None);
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

impl crate::node_status::NodeStatusSource for FixedStatus {
    fn status(
        &self,
        run_id: &str,
        key: &NodeKey,
        _: &gpui::App,
    ) -> Option<crate::node_status::NodeStatus> {
        self.0.borrow_mut().push((run_id.to_string(), key.clone()));
        Some(crate::node_status::NodeStatus {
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
        crate::node_status::NodeStatusSources::register(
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
    engine.lifecycle().runtime_mut().cancel(&run).unwrap();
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
    let data = crate::run_view::RunData {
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
    let world = world();
    write_definition(world.profile(), "sandboxed", SANDBOXED);
    fs::write(
        world.profile().join("sandboxed").join("lint.py"),
        "print('ok')\n",
    )
    .unwrap();
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        WorkflowsSettings::register(cx);
        // An unattended run is refused rather than asked, so the project default is off here.
        crate::ProjectUnattended::set(|_, _| false, cx);
    });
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
    let view = view(&engine, &run, cx);
    (engine, run, view, world)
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
        engine.lifecycle().status(&run),
        Some(RunStatus::WaitingOnYou)
    );
    cx.update(|cx| view.update(cx, |view, cx| view.allow_unsandboxed(cx)))
        .unwrap();
    assert_eq!(engine.lifecycle().consent_question(&run), None);
    assert!(engine.lifecycle().consent_grant(&run).is_some());
    // A second window answering finds nothing to answer.
    let other_window = self::view(&engine, &run, cx);
    let second = cx.update(|cx| other_window.update(cx, |view, cx| view.allow_unsandboxed(cx)));
    assert_eq!(second, Err(NOTHING_TO_ANSWER.to_string()));
    let text = cx.update(|cx| view.read(cx).text());
    assert!(!text.contains("sandbox ask:"), "{text}");

    // Stop: the ask is answered and nothing is granted.
    let (engine, run, view, _world) = asked_run(cx);
    cx.update(|cx| view.update(cx, |view, cx| view.refuse_unsandboxed(cx)))
        .unwrap();
    assert_eq!(engine.lifecycle().consent_question(&run), None);
    assert_eq!(engine.lifecycle().consent_grant(&run), None);
    for _ in 0..4 {
        engine.lifecycle().tick();
    }
    assert_eq!(engine.lifecycle().status(&run), Some(RunStatus::Failed));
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
    cx.update(|cx| view.update(cx, |view, cx| view.allow_unsandboxed(cx)))
        .unwrap();
    assert!(shows(cx), "the note shows while the grant is live");
    cx.update(|cx| engine.cancel(&run, cx)).unwrap();
    assert_eq!(engine.lifecycle().consent_grant(&run), None);
    assert!(!shows(cx), "the grant ended with the run");
}

#[gpui::test]
fn history_rows_show_the_time_of_the_fake_clock(cx: &mut TestAppContext) {
    let (_engine, _run, view, _world) = asked_run(cx);
    cx.update(|cx| view.update(cx, |view, cx| view.allow_unsandboxed(cx)))
        .unwrap();
    let expected = format!(
        "sandbox answer: allowed to run without a sandbox by {} at {}",
        crate::lifecycle::BY_PERSON,
        crate::consent::rfc3339(fake_now())
    );
    let text = cx.update(|cx| view.read(cx).text());
    assert!(text.contains(&expected), "{text}");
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
    let data = crate::run_view::RunData {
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
    let data = crate::run_view::RunData {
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
    };
    let snapshot = Snapshot::build(&data, None);
    assert!(
        snapshot
            .text(Mode::List)
            .contains("unattended: on (project setting)")
    );
    let old = Snapshot::build(
        &crate::run_view::RunData {
            unattended: None,
            ..data.clone()
        },
        None,
    );
    assert!(old.text(Mode::List).contains("unattended: not recorded"));
    let started = Snapshot::build(
        &crate::run_view::RunData {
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
