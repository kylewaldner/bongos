use std::rc::Rc;

use bongos_settings_editor::{ExtraRow, ExtraRows, Placement, register_extra_source};
use bongos_supervision_model::settings_rows::{RowsInput, SettingsRows, rows};
use bongos_unattended_model::layers::{LAYERS, layer_note};
use bongos_workflow_model::definition::{HealDecl, Located};
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::{RootUserSettings as _, SettingsStore};

use crate::settings_rows::{
    ENABLED_ROW, GRAPH_AFTER_ROW, GRAPH_DESCRIPTION, GRAPH_TITLE, register, unattended_path,
    value_rows,
};

/// The rows registered over the default settings.
fn open(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        register(cx);
    });
}

fn extras(cx: &mut TestAppContext) -> Vec<ExtraRow> {
    cx.update(|cx| cx.global::<ExtraRows>().rows(cx))
}

fn after(rows: &[ExtraRow], path: &str) -> Vec<String> {
    rows.iter()
        .filter(|row| matches!(row.placement, Placement::AfterRow(row_path) if row_path == path))
        .map(|row| row.label.to_string())
        .collect()
}

fn defaults_block() -> serde_json::Value {
    let defaults =
        settings::SettingsContent::parse_json_with_comments(&settings::default_settings())
            .expect("the defaults parse");
    serde_json::to_value(defaults.supervision.as_ref().expect("supervision defaults"))
        .expect("the block is json")
}

#[gpui::test]
fn every_unattended_key_has_its_layer_note(cx: &mut TestAppContext) {
    open(cx);
    let shown = extras(cx);
    for (key, _) in LAYERS {
        let notes = after(&shown, &unattended_path(key));
        assert!(
            notes.contains(&layer_note(key)),
            "{key} has no note after its row: {notes:?}"
        );
    }
}

#[gpui::test]
fn a_workflow_layer_shows_in_a_value_line(cx: &mut TestAppContext) {
    let block = defaults_block();
    let none = |_: &str| None;
    let decl = HealDecl {
        enabled: None,
        max_per_job: Some(Located { value: 1, line: 1 }),
        same_key_limit: None,
        fix_rounds: None,
        timeout_minutes: None,
        rerun: None,
        review: None,
    };
    let workflows = [
        ("tight".to_string(), Some(decl)),
        ("loose".to_string(), None),
    ];
    let shown = SettingsRows {
        project: Some("demo".to_string()),
        rows: rows(&RowsInput {
            defaults: &block,
            user: &serde_json::Value::Null,
            project: &none,
            workflows: &workflows,
            fix_rounds_cap: None,
        }),
    };
    cx.update(|cx| register_extra_source(Rc::new(move |_| value_rows(&shown)), cx));
    let lines = after(&extras(cx), ENABLED_ROW);
    assert!(lines[0].contains("project demo"), "{lines:?}");
    for expected in [
        "[tight] heal.max_per_job: 1 (workflow)",
        "[loose] heal.max_per_job: 3 (default)",
        "heal.max_per_job: 3 (default)",
    ] {
        assert!(lines.iter().any(|line| line == expected), "{lines:?}");
    }
}

#[gpui::test]
fn a_capped_value_shows_in_the_registered_lines(cx: &mut TestAppContext) {
    open(cx);
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content
                    .supervision
                    .get_or_insert_default()
                    .heal
                    .get_or_insert_default()
                    .fix_rounds = Some(6);
                content
                    .unattended_runs
                    .get_or_insert_default()
                    .unattended
                    .get_or_insert_default()
                    .max_fix_rounds = Some(2);
            });
        });
    });
    cx.run_until_parked();
    let lines = after(&extras(cx), ENABLED_ROW);
    assert!(
        lines
            .iter()
            .any(|line| line == "heal.fix_rounds: 2 (user), capped by unattended.max_fix_rounds"),
        "{lines:?}"
    );
}

#[gpui::test]
fn the_graph_line_shows_read_only(cx: &mut TestAppContext) {
    open(cx);
    let shown = extras(cx);
    let graph: Vec<&ExtraRow> = shown
        .iter()
        .filter(|row| row.placement == Placement::AfterRow(GRAPH_AFTER_ROW))
        .filter(|row| row.label == GRAPH_TITLE)
        .collect();
    assert_eq!(graph.len(), 1);
    assert!(GRAPH_DESCRIPTION.contains("Read-only here"));
    // The line follows the layer note of the row it is placed after.
    let labels = after(&shown, GRAPH_AFTER_ROW);
    assert_eq!(labels[0], layer_note("unattended.stop_list.drop"));
    assert_eq!(labels[1], GRAPH_TITLE);
}
