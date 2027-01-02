//! Tests of the Runs view's rows and filters. A child of the view tests, so it shares the
//! engine's test world, definitions and scripted runner.

use bongos_work_model::store::Task;

use super::run_view_tests::engine_of;
use super::*;
use crate::runs_panel::RunsPanel;
use bongos_workflow::lifecycle::RunStatus;
use bongos_workflow::present::runs_panel::{Filters, RunRow, cap_label};
use gpui::{Focusable as _, WeakEntity};

const SECOND: &str = "leaf-two";

/// The world with a second task, `second`, with a worktree of its own.
fn two_task_world() -> World {
    let mut world = World::new();
    let worktree = world.root.join("other-worktree");
    fs::create_dir_all(&worktree).unwrap();
    let mut file = TaskFile::new("Add logout", Kind::PrShip);
    file.id = SECOND.to_string();
    file.branch = Some("task/logout".to_string());
    file.worktree = Some(worktree.to_string_lossy().into_owned());
    file.todos = vec![todo("implement", Some("single"), TodoState::Open)];
    let dir = world
        .root
        .join("work")
        .join("app")
        .join("tasks")
        .join("logout");
    let leaf: Task = task(dir, file, Vec::new());
    world.tree.projects[0].task.children.push(leaf);
    world
}

fn start_task(
    engine: &WorkflowEngine,
    world: &World,
    task_id: &str,
    cx: &mut TestAppContext,
) -> String {
    let request = StartRequest {
        workflow: Some("single".to_string()),
        ..StartRequest::new(task_id)
    };
    let run = cx
        .update(|cx| engine.start_in(request, &world.tree, cx))
        .unwrap();
    for _ in 0..4 {
        engine.test_lifecycle().tick();
        cx.update(|cx| engine.publish(cx));
    }
    run
}

fn rows_of(engine: &WorkflowEngine) -> Vec<RunRow> {
    engine.read(RunRow::all)
}

#[gpui::test]
fn runs_across_two_tasks_are_listed_with_state_and_cost(cx: &mut TestAppContext) {
    let world = two_task_world();
    let engine = engine_of(&world, cx);
    let first = start_task(&engine, &world, LEAF, cx);
    let second = start_task(&engine, &world, SECOND, cx);
    cx.update(|cx| engine.cancel(&second, cx)).unwrap();

    let rows = rows_of(&engine);
    assert_eq!(rows.len(), 2);
    let a = rows.iter().find(|row| row.run == first).unwrap();
    let b = rows.iter().find(|row| row.run == second).unwrap();
    assert_eq!((a.task_id.as_str(), b.task_id.as_str()), (LEAF, SECOND));
    assert_eq!(a.todo, "implement");
    assert_eq!(b.status, RunStatus::Cancelled);
    assert_ne!(a.status, RunStatus::Cancelled);
    assert_ne!(a.project, b.project);
    assert!(a.text().contains(a.status.label()), "{}", a.text());
    assert!(a.text().contains("$0.00"), "{}", a.text());

    // The active run sorts above the cancelled one.
    let shown = Filters::default().apply(&rows);
    assert_eq!(shown[0].run, first);
    assert_eq!(shown[1].run, second);
}

#[gpui::test]
fn rows_filter_by_task_project_and_state(cx: &mut TestAppContext) {
    let world = two_task_world();
    let engine = engine_of(&world, cx);
    let first = start_task(&engine, &world, LEAF, cx);
    let second = start_task(&engine, &world, SECOND, cx);
    cx.update(|cx| engine.cancel(&second, cx)).unwrap();
    let rows = rows_of(&engine);
    let runs = |filters: &Filters| -> Vec<String> {
        filters
            .apply(&rows)
            .into_iter()
            .map(|row| row.run)
            .collect()
    };

    assert_eq!(runs(&Filters::default()).len(), 2);

    let mut by_task = Filters::default();
    by_task.cycle_task(&rows);
    assert_eq!(runs(&by_task).len(), 1);
    by_task.cycle_task(&rows);
    assert_eq!(runs(&by_task).len(), 1);
    by_task.cycle_task(&rows);
    assert_eq!(by_task.task, None, "cycles back to every task");
    by_task.task = Some(rows.iter().find(|r| r.run == second).unwrap().task.clone());
    assert_eq!(runs(&by_task), vec![second.clone()]);

    let mut by_project = Filters::default();
    by_project.project = Some(
        rows.iter()
            .find(|r| r.run == first)
            .unwrap()
            .project
            .clone(),
    );
    assert_eq!(runs(&by_project), vec![first]);

    let by_state = Filters {
        state: Some(RunStatus::Cancelled),
        ..Filters::default()
    };
    assert_eq!(runs(&by_state), vec![second]);

    // Filters combine: the cancelled run is not in the first task.
    let both = Filters {
        task: by_task.task.clone(),
        state: Some(RunStatus::Running),
        ..Filters::default()
    };
    assert!(runs(&both).is_empty());

    let mut cycled = Filters::default();
    cycled.cycle_state();
    assert_eq!(cycled.state, Some(RunStatus::WaitingOnYou));
    assert!(cycled.text().unwrap().contains("waiting on you"));
}

#[gpui::test]
fn a_cap_halted_row_shows_its_reason(cx: &mut TestAppContext) {
    let world = two_task_world();
    let engine = engine_of(&world, cx);
    start_task(&engine, &world, LEAF, cx);
    let mut row = rows_of(&engine).remove(0);
    assert_eq!(cap_label(&row), None);
    row.cap_reason = Some("cost cap of $1.00 reached at node a".to_string());
    assert_eq!(
        cap_label(&row).as_deref(),
        Some("cost cap of $1.00 reached at node a")
    );
    assert!(row.text().contains("cost cap of $1.00"), "{}", row.text());
}

#[gpui::test]
fn a_row_shows_whether_its_run_is_unattended_and_why(cx: &mut TestAppContext) {
    let world = two_task_world();
    let engine = engine_of(&world, cx);
    start_task(&engine, &world, LEAF, cx);
    let mut row = rows_of(&engine).remove(0);
    assert_eq!(
        row.unattended,
        Some(UnattendedChoice {
            value: true,
            source: UnattendedSource::Project,
        })
    );
    assert!(
        row.text().contains("unattended: on (project setting)"),
        "{}",
        row.text()
    );
    row.unattended = None;
    assert!(row.text().contains("unattended: not recorded"));
    row.unattended = Some(UnattendedChoice {
        value: false,
        source: UnattendedSource::Start,
    });
    assert!(row.text().contains("unattended: off (your choice)"));
}

#[test]
fn a_run_holding_a_question_shows_its_attention_text_without_env_waits() {
    use bongos_workflow_model::record::{NodeKey, Question};

    let mut state = bongos_workflow_model::RunState::default();
    assert_eq!(
        bongos_workflow::present::runs_panel::env_wait_text(&state),
        None
    );
    state.questions.insert(
        NodeKey::new("work", 1),
        Question {
            question: "Which parser?".to_string(),
            options: vec!["nom".to_string(), "pest".to_string()],
            recommended: None,
            why: String::new(),
        },
    );
    assert!(state.env_waits.is_empty());
    let text =
        bongos_workflow::present::runs_panel::env_wait_text(&state).expect("a held question shows");
    assert!(text.contains("Which parser?"), "{text}");
}

#[test]
fn a_cancelled_run_at_a_gate_shows_no_attention_text() {
    use bongos_workflow_model::record::NodeKey;

    let mut state = bongos_workflow_model::RunState::default();
    state
        .open_gates
        .insert(NodeKey::new("review", 1), "Ship it?".to_string());
    assert!(bongos_workflow::present::runs_panel::env_wait_text(&state).is_some());
    state.cancelled = true;
    assert_eq!(
        bongos_workflow::present::runs_panel::env_wait_text(&state),
        None
    );
}

#[gpui::test]
fn explain_on_the_selected_run_asks_for_that_run(cx: &mut TestAppContext) {
    let world = two_task_world();
    cx.update(|cx| {
        workspace::AppState::test(cx);
    });
    let engine = engine_of(&world, cx);
    let run = start_task(&engine, &world, LEAF, cx);
    cx.update(|cx| cx.set_global(engine.clone()));

    let (panel, cx) = cx.add_window_view(|_, cx| RunsPanel::new(WeakEntity::new_invalid(), cx));
    let handle = panel.read_with(cx, |panel, cx| panel.focus_handle(cx));
    cx.update(|window, cx| window.focus(&handle, cx));
    cx.dispatch_action(bongos_wait_graph::Explain);
    cx.run_until_parked();

    let key = cx.update(|_, cx| bongos_wait_graph::take_explain_request(cx));
    assert_eq!(key, Some(format!("run:{run}")));
}

#[gpui::test]
fn a_hosted_run_shows_its_system_and_url(cx: &mut TestAppContext) {
    let world = two_task_world();
    let engine = engine_of(&world, cx);
    let first = start_task(&engine, &world, LEAF, cx);
    let second = start_task(&engine, &world, SECOND, cx);
    let infos = bongos_workflow::present::runs_panel::HostedRunInfos(
        [(
            first.clone(),
            (
                "github".to_string(),
                Some("https://example.test/runs/42".to_string()),
            ),
        )]
        .into(),
    );
    let rows = infos.apply(rows_of(&engine));
    let a = rows.iter().find(|row| row.run == first).unwrap();
    let b = rows.iter().find(|row| row.run == second).unwrap();
    assert_eq!(a.system.as_deref(), Some("github"));
    assert_eq!(a.run_url.as_deref(), Some("https://example.test/runs/42"));
    assert_eq!((b.system.clone(), b.run_url.clone()), (None, None));
}

#[derive(
    Clone,
    Debug,
    Default,
    PartialEq,
    gpui::private::serde::Deserialize,
    gpui::private::schemars::JsonSchema,
    gpui::Action,
)]
#[action(namespace = github)]
#[serde(crate = "gpui::private::serde")]
#[schemars(crate = "gpui::private::schemars")]
struct ShowEvidenceFor {
    run: String,
}

#[gpui::test]
fn a_hosted_run_has_a_show_evidence_entry_and_a_local_one_has_none(cx: &mut TestAppContext) {
    let world = two_task_world();
    let engine = engine_of(&world, cx);
    let first = start_task(&engine, &world, LEAF, cx);
    let infos = bongos_workflow::present::runs_panel::HostedRunInfos(
        [(first, ("github".to_string(), None))].into(),
    );
    let rows = infos.apply(rows_of(&engine));
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        let action =
            crate::runs_panel::evidence_action(&rows[0], cx).expect("a hosted run has an entry");
        assert_eq!(
            action.as_any().downcast_ref::<ShowEvidenceFor>(),
            Some(&ShowEvidenceFor {
                run: rows[0].run.to_string()
            }),
            "the entry names the selected run"
        );
        let local = rows_of(&engine).remove(0);
        assert!(crate::runs_panel::evidence_action(&local, cx).is_none());
        command_palette_hooks::CommandPaletteFilter::update_global(cx, |filter, _| {
            filter.hide_namespace("github");
        });
        assert!(crate::runs_panel::evidence_action(&rows[0], cx).is_none());
    });
}
