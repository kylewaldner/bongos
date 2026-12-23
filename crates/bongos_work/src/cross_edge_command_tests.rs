//! The edge commands and the rows with cross-task dependencies: which tasks `task: add edge`
//! offers, what it stores, what `remove edge` and `set unblock point` list, and how a row and the
//! graph show a `depends_on` edge. Driven like the tests in `command_tests_more`.

use std::collections::{BTreeMap, HashMap, HashSet};

use bongos_work_model::UnblockPoint;
use chrono::{TimeDelta, Utc};
use gpui::{TestAppContext, UpdateGlobal as _, VisualTestContext};
use settings::SettingsStore;

use crate::command_tests::{Input, harness};
use crate::filters::Filters;
use crate::registry::LiveModes;
use crate::view::{self, Inputs, Key, Level};

fn set_cross_task_edges(cx: &mut VisualTestContext, on: bool) {
    cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.work.get_or_insert_default().cross_task_edges = Some(on);
            });
        });
    });
    cx.run_until_parked();
}

/// The level of the group `phase` (a child of the project `invoicing`), as a list or a graph.
fn phase_level(tree: &bongos_work_model::store::WorkTree, graph: bool) -> Level {
    let needs_you = BTreeMap::new();
    let rebase = HashMap::new();
    let expanded = HashSet::new();
    let filters = Filters::default();
    let live = |_: &str| LiveModes::default();
    let chips = |_: &str| Vec::new();
    let badges = |_: &str| Vec::new();
    let summaries = |_: &str| Vec::new();
    let changed = |_: &str| None;
    view::build(
        &[Key::Task("g1".to_string()), Key::Task("g2".to_string())],
        &Inputs {
            tree,
            needs_you: &needs_you,
            rebase: &rebase,
            live_modes: &live,
            row_chips: &chips,
            group_records: &|_| None,
            row_badges: &badges,
            task_summaries: &summaries,
            changed_files: &changed,
            now: Utc::now(),
            expanded: &expanded,
            filters: &filters,
            fade: TimeDelta::days(365),
            stale: TimeDelta::days(365),
            graph,
            repositories: &BTreeMap::new(),
        },
    )
}

#[gpui::test]
async fn with_the_setting_on_the_picker_lists_cousins_and_stores_the_id(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    set_cross_task_edges(cx, true);

    harness
        .run(cx, "task::AddEdge", &[Input::Pick("beta")])
        .await;
    let rows = harness.choices(cx);
    assert_eq!(rows.len(), 2, "alpha and backfill: {rows:?}");
    assert!(
        rows.iter().any(|row| row.starts_with("Backfill  [")),
        "{rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.starts_with("Phase / Alpha  [")),
        "{rows:?}"
    );

    harness.answer(cx, &Input::Pick("Backfill")).await;
    // A cousin is never stacked on, so there is no kind to pick: the unblock point comes next.
    let before = harness.writes(cx);
    harness.answer(cx, &Input::Pick("merged")).await;
    crate::command_tests::wait_until(cx, "the edge to be written", |cx| {
        harness.writes(cx) > before
    })
    .await;
    let file = harness.file(cx, &["phase", "beta"]);
    assert!(file.after.is_empty());
    let edges = file.depends_on();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].id, "l1");
    assert_eq!(edges[0].unblock, UnblockPoint::Merged);

    // A sibling still gets the slug form.
    harness
        .run_and_wait(
            cx,
            "task::AddEdge",
            &[
                Input::Pick("alpha"),
                Input::Pick("Phase / Beta"),
                Input::Pick("after"),
                Input::Pick("merged"),
            ],
        )
        .await;
    let file = harness.file(cx, &["phase", "alpha"]);
    assert_eq!(file.after.len(), 1);
    assert_eq!(file.after[0].task, "beta");
    assert!(file.depends_on().is_empty());
}

#[gpui::test]
async fn with_the_setting_off_the_picker_lists_siblings_only(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    set_cross_task_edges(cx, false);
    harness
        .run(cx, "task::AddEdge", &[Input::Pick("beta")])
        .await;
    let rows = harness.choices(cx);
    assert_eq!(rows.len(), 1, "only alpha: {rows:?}");
    assert!(rows[0].starts_with("Alpha (alpha)"), "{rows:?}");
}

#[gpui::test]
async fn remove_edge_and_set_unblock_point_list_depends_on_entries(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    set_cross_task_edges(cx, true);
    harness
        .run_and_wait(
            cx,
            "task::AddEdge",
            &[
                Input::Pick("beta"),
                Input::Pick("Backfill"),
                Input::Pick("merged"),
            ],
        )
        .await;

    // Readers honor the edge whatever the setting says.
    set_cross_task_edges(cx, false);
    let tree = harness.tree(cx);
    let level = phase_level(&tree, false);
    let row: Vec<String> = level
        .lines
        .iter()
        .filter(|line| line.key == Some(Key::Task("l3".to_string())))
        .map(|line| line.text.clone())
        .collect();
    assert!(
        row.iter().any(|text| text.contains("needs Backfill")),
        "{row:?}"
    );
    let graph = phase_level(&tree, true);
    assert!(
        graph
            .lines
            .iter()
            .any(|line| line.text == "  v  needs (merged) Backfill"),
        "{:?}",
        graph.lines
    );

    harness
        .run_and_wait(
            cx,
            "task::SetUnblockPoint",
            &[
                Input::Pick("beta"),
                Input::Pick("needs Backfill"),
                Input::Pick("implemented"),
            ],
        )
        .await;
    assert_eq!(
        harness.file(cx, &["phase", "beta"]).depends_on()[0].unblock,
        UnblockPoint::Implemented
    );

    harness
        .run(cx, "task::RemoveEdge", &[Input::Pick("beta")])
        .await;
    assert_eq!(harness.choices(cx), ["needs Backfill (implemented)"]);
    harness.answer(cx, &Input::Pick("needs Backfill")).await;
    crate::command_tests::wait_until(cx, "the edge to go", |cx| {
        harness.file(cx, &["phase", "beta"]).depends_on().is_empty()
    })
    .await;
}
