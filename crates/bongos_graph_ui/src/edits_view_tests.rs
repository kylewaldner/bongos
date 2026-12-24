//! `graph: show edits` over a real project repository in a temporary directory: two workflow
//! landings and one person landing list the two with project, run, step and task ids; a pending
//! change shows first; the selected row names the run `enter` opens; the order, the limit and the
//! lines are checked on rows built by hand.

use std::cell::RefCell;
use std::rc::Rc;

use bongos_project_repo::{LandMode, LandRequest, LandingResult};
use bongos_project_repo_model::{Author, ChangeMeta};
use bongos_workflow::graph_edits::GraphEditReceipt;
use chrono::{Duration, TimeZone as _, Utc};
use gpui::{AppContext as _, Focusable as _, TestAppContext};
use serde_json::json;

use crate::edits_view::{
    EditRow, EditsView, RowState, SummaryCache, TaskIds, follow_up_of, load_rows, order_rows,
    projects_shown, task_ids,
};
use bongos_graph::edits::OpenProject;
use bongos_graph::rebalance_check_tests::{
    TABLE, change, complete, land, landed, project as rebalanced_project, row as rebalance_row,
    stamp_at_main,
};
use bongos_graph::test_support::*;

fn row(id: &str, state: RowState, minutes: i64) -> EditRow {
    EditRow {
        change_id: id.to_string(),
        commit: None,
        time: Utc.with_ymd_and_hms(2026, 3, 1, 10, 0, 0).unwrap() + Duration::minutes(minutes),
        project_id: "p".to_string(),
        project: "Invoicing".to_string(),
        workflow: "planner".to_string(),
        run: Some("01900000-0000-7000-8000-00000000abcd".to_string()),
        step: Some("plan".to_string()),
        state,
        created: vec!["t1".to_string()],
        changed: Vec::new(),
        follow_up: None,
    }
}

#[test]
fn a_line_names_time_project_workflow_run_step_state_and_task_ids() {
    let mut landed = row("a", RowState::Landed, 0);
    landed.follow_up = Some("rebalanced: 2 lanes".to_string());
    landed.changed = vec!["t2".to_string(), "t3".to_string()];
    assert_eq!(
        landed.line(),
        "2026-03-01 10:00  Invoicing  planner  run 0000abcd  step plan  landed  created: t1  changed: t2, t3  rebalanced: 2 lanes"
    );
}

#[test]
fn pending_rows_come_first_then_landed_newest_first_up_to_the_limit() {
    let rows = vec![
        row("old", RowState::Landed, 1),
        row("new", RowState::Landed, 5),
        row("mid", RowState::Landed, 3),
        row("pending", RowState::Pending, 0),
    ];
    let ids: Vec<String> = order_rows(rows, 2)
        .into_iter()
        .map(|row| row.change_id)
        .collect();
    assert_eq!(ids, ["pending", "new", "mid"]);
}

#[test]
fn task_ids_split_created_from_changed() {
    let summary = bongos_project_repo_model::ChangeSummary {
        tasks_added: vec!["n".to_string()],
        tasks_redefined: vec!["a".to_string()],
        retagged: vec!["a".to_string(), "n".to_string()],
        ..Default::default()
    };
    assert_eq!(
        task_ids(&summary),
        TaskIds {
            created: vec!["n".to_string()],
            changed: vec!["a".to_string()],
        }
    );
}

// PRD 9: two workflow landings and one person landing list the two, with project, run, step and
// the ids of the tasks they created; a pending change of a workflow shows first; the row's run is
// what `enter` opens.
#[gpui::test]
async fn the_log_lists_workflow_landings_with_a_pending_change_first(cx: &mut TestAppContext) {
    let mut world = World::new(cx, Approval::Hook);
    let first = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "create", "ref": "x", "parent": RUN_TASK, "goal": "First task" }] }),
    );
    let second = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "create", "ref": "y", "parent": RUN_TASK, "goal": "Second task" }] }),
    );
    let receipts = world.drive(cx).await;
    let mut created = Vec::new();
    for receipt in &receipts {
        let GraphEditReceipt::Landed { created: ids, .. } = receipt else {
            panic!("landed: {receipts:?}");
        };
        created.extend(ids.values().cloned());
    }
    created.sort();
    assert_eq!(created.len(), 2);

    // A person's landing, which the list leaves out.
    let keyboard = bongos_work_model::commands::Context::at_keyboard(
        bongos_project_repo_model::PersonAtKeyboard::for_test(),
    );
    let person: Author = keyboard.author.clone();
    let copy = world
        .repo
        .create_working_copy("by-hand", "work/", &person, now())
        .await
        .unwrap();
    std::fs::create_dir_all(copy.path.join("definitions/tasks/by-hand")).unwrap();
    std::fs::write(
        copy.path.join("definitions/tasks/by-hand/task.toml"),
        task_toml("by-hand-task", "By hand", ""),
    )
    .unwrap();
    let landed = world
        .repo
        .land_as_person(
            &copy.change_id,
            LandRequest {
                meta: ChangeMeta::new("by hand", person.clone()),
                mode: LandMode::Land,
            },
            keyboard,
            now(),
        )
        .await
        .unwrap();
    assert!(matches!(landed, LandingResult::Landed { .. }), "{landed:?}");

    // A workflow change that has not landed.
    let mut author = Author::workflow("planner");
    author.run = Some("01900000-0000-7000-8000-0000000000ff".to_string());
    author.step = Some("plan".to_string());
    world
        .repo
        .create_working_copy("pending-edit", "work/", &author, now())
        .await
        .unwrap();

    let project = OpenProject {
        repo: world.repo.clone(),
        title: PROJECT_TITLE.to_string(),
    };
    let cache = SummaryCache::default();
    let rows = cx
        .update(|cx| {
            let (projects, cache) = (vec![project.clone()], cache.clone());
            cx.spawn(async move |cx| load_rows(projects, 10, now(), cache, &mut cx.clone()).await)
        })
        .await
        .unwrap();

    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[0].state, RowState::Pending);
    assert_eq!(rows[0].run.as_deref(), author.run.as_deref());
    let mut seen = Vec::new();
    for row in &rows[1..] {
        assert_eq!(row.state, RowState::Landed);
        assert_eq!(row.project, PROJECT_TITLE);
        assert_eq!(row.workflow, "planner");
        assert_eq!(row.step.as_deref(), Some("plan"));
        assert_eq!(row.created.len(), 1, "{row:?}");
        assert!(row.changed.is_empty(), "{row:?}");
        seen.push((row.run.clone().unwrap(), row.created[0].clone()));
    }
    let mut runs: Vec<String> = seen.iter().map(|(run, _)| run.clone()).collect();
    runs.sort();
    let mut expected = vec![first, second];
    expected.sort();
    assert_eq!(runs, expected);
    let mut ids: Vec<String> = seen.into_iter().map(|(_, id)| id).collect();
    ids.sort();
    assert_eq!(ids, created);
    assert_eq!(cache.len(), 2);

    // Newest first: the later landing leads.
    assert!(rows[1].time >= rows[2].time);
    // `enter` opens the run of the selected row.
    assert!(rows[1].line().contains("run "));
}

// `enter` opens the run of the selected row: the selection names it.
#[gpui::test]
async fn enter_opens_the_run_of_the_selected_row(cx: &mut TestAppContext) {
    let mut other = row("b", RowState::Landed, 1);
    other.run = Some("01900000-0000-7000-8000-000000001234".to_string());
    let view = cx.new(|cx| EditsView::with_rows(vec![row("a", RowState::Pending, 0), other], cx));
    view.update(cx, |view, _| {
        assert_eq!(
            view.selected_run().as_deref(),
            Some("01900000-0000-7000-8000-00000000abcd")
        );
    });
    view.update(cx, |view, cx| view.select_offset(1, cx));
    view.update(cx, |view, _| {
        assert_eq!(
            view.selected_run().as_deref(),
            Some("01900000-0000-7000-8000-000000001234")
        );
        assert_eq!(view.lines().len(), 2);
    });
}

// `enter` is `menu::Confirm`: dispatched to the focused view it opens the run of the selected row,
// and does nothing on a row that has no run.
#[gpui::test]
async fn confirm_opens_the_run_of_the_selected_row(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = settings::SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
    });
    let opened: Rc<RefCell<Vec<String>>> = Rc::default();
    let mut first = row("a", RowState::Pending, 0);
    first.run = None;
    let mut second = row("b", RowState::Landed, 1);
    second.run = Some("01900000-0000-7000-8000-000000001234".to_string());
    let record = opened.clone();
    let (view, cx) = cx.add_window_view(|_, cx| {
        EditsView::with_rows(vec![first, second], cx).opening_runs_with(Rc::new(
            move |run: &str, _, _| record.borrow_mut().push(run.to_string()),
        ))
    });
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx);
    });
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert!(
        opened.borrow().is_empty(),
        "a row with no run opens nothing"
    );

    cx.dispatch_action(menu::SelectNext);
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert_eq!(
        *opened.borrow(),
        ["01900000-0000-7000-8000-000000001234".to_string()]
    );
}

// A landing the rebalancer amended gets the first line of the report row under its stamp digest.
#[test]
fn a_rebalanced_landing_shows_the_follow_up_line_of_its_report_row() {
    let root = tempfile::TempDir::new().unwrap();
    let (repo, _) = rebalanced_project(&root, &[("lanes/lanes.toml", TABLE)]);
    let change_id = change(&repo, "complete", &[complete("d", "c")]);
    let commit = landed(land(&repo, &change_id));
    let digest = stamp_at_main(&repo).unwrap().digest;
    let report = rebalance_row(&repo, &digest).unwrap();
    let report = report.get("report").and_then(toml::Value::as_str).unwrap();
    let first = report.lines().find(|line| !line.trim().is_empty()).unwrap();

    let change = repo.change(&change_id).unwrap().unwrap();
    let line = futures::executor::block_on(follow_up_of(&repo, &change, &commit));
    assert_eq!(line, Some(format!("rebalanced: {}", first.trim())));

    // The line ends the row's text.
    let mut shown = row("x", RowState::Landed, 0);
    shown.follow_up = line;
    assert!(
        shown
            .line()
            .ends_with(&format!("rebalanced: {}", first.trim()))
    );
}

// The prefix argument lists every open project; without it only the focused one.
#[test]
fn the_prefix_argument_lists_every_open_project() {
    let root = tempfile::TempDir::new().unwrap();
    let open = |name: &str, id: &str| OpenProject {
        repo: project_in(&root, name, id, name, &[]),
        title: name.to_string(),
    };
    let projects = vec![open("one", "p1"), open("two", "p2")];
    let ids = |shown: Vec<OpenProject>| -> Vec<String> {
        shown
            .iter()
            .map(|project| project.id().to_string())
            .collect()
    };
    assert_eq!(ids(projects_shown(false, projects.clone())), ["p1"]);
    assert_eq!(ids(projects_shown(true, projects)), ["p1", "p2"]);
}

#[gpui::test]
async fn the_edits_view_reports_graph_edits_mode(cx: &mut TestAppContext) {
    let view = cx.new(|cx| EditsView::with_rows(Vec::new(), cx));
    let mode = view.read_with(cx, |view, cx| {
        workspace::item::Item::major_mode(view, cx).map(|mode| mode.as_str().to_string())
    });
    assert_eq!(mode.as_deref(), Some("graph-edits-mode"));
}
