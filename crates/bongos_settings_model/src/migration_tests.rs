//! The core settings file: every setting has a description and a control, and the schema keeps
//! old files loading.

use serde_json::{Value, json};
use settings_content::{SettingsContent, ui_meta::MINIBUFFER_ROUTES};

use crate::{
    Control, DefaultShown, PathSegment, ProblemKind, RowSpec, SettingPath, problems, rows,
};

/// The top-level keys of the core settings file that bongos itself defines.
const KEYS: &[&str] = &[
    "minibuffer",
    "navigation",
    "undo_tree",
    "scratch_buffers",
    "work",
    "inbox",
    "project_repository",
    "chats",
    "prompts",
    "task_builder",
    "linear",
    "slack",
    "notion",
    "workflows",
    "lanes",
    "server",
    "scratch",
    "notes",
    "mcp",
    "graph_edits",
    "pools",
    "queues",
    "triggers",
    "hooks",
    "project_profile",
    "unattended_runs",
    "supervision",
    "wait_graph",
    "task_checks",
    "review",
    "diagram",
    "confinement",
    "setup",
    "settings_editor",
    "approval_integrity",
    "shell_environment",
];

fn schema() -> Value {
    serde_json::to_value(schemars::schema_for!(SettingsContent)).unwrap()
}

fn defaults() -> Value {
    serde_json_lenient::from_str(include_str!("../../../assets/settings/default.json")).unwrap()
}

fn all_rows() -> Vec<RowSpec> {
    rows(&schema(), &defaults())
}

fn first_key(row: &RowSpec) -> Option<&str> {
    match row.path.0.first() {
        Some(PathSegment::Key(key)) => Some(key),
        _ => None,
    }
}

fn row_at(rows: &[RowSpec], keys: &[&str]) -> RowSpec {
    let path = SettingPath::keys(keys);
    rows.iter()
        .find(|row| row.path == path)
        .unwrap_or_else(|| panic!("no row at {keys:?}"))
        .clone()
}

fn visit(rows: &[RowSpec], out: &mut Vec<RowSpec>) {
    for row in rows {
        out.push(row.clone());
        match &row.control {
            Control::List { item } => visit(item, out),
            Control::Keyed { value, .. } => visit(value, out),
            _ => {}
        }
    }
}

#[test]
fn every_row_of_the_core_file_has_a_description_and_a_control() {
    let top = all_rows();
    let mut flat = Vec::new();
    visit(&top, &mut flat);
    let mut bad = Vec::new();
    let mut seen = 0;
    for row in &flat {
        let in_scope = row.path.0.first().is_some_and(
            |segment| matches!(segment, PathSegment::Key(key) if KEYS.contains(&key.as_str())),
        );
        if !in_scope {
            continue;
        }
        seen += 1;
        // A list's item row shares the description of the list's own row.
        let is_item = row.path.0.last() == Some(&PathSegment::Item);
        if !is_item && row.description.trim().is_empty() {
            bad.push(format!("{:?}: no description", row.path));
        }
        if let Control::Unsupported(reason) = &row.control {
            bad.push(format!("{:?}: unsupported ({reason})", row.path));
        }
    }
    assert!(seen > 200, "only {seen} rows seen");
    for key in KEYS {
        assert!(
            top.iter().any(|row| first_key(row) == Some(key))
                || schema()["properties"][key]["x-hidden"].is_string(),
            "{key} has no rows and no x-hidden reason"
        );
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

#[test]
fn a_stray_enabled_for_name_loads_and_is_a_problem() {
    let file = r#"{ "minibuffer": { "enabled_for": ["command_palette", "no_such_prompt"] } }"#;
    let parsed: SettingsContent = serde_json::from_str(file).unwrap();
    assert_eq!(
        parsed.minibuffer.unwrap().enabled_for.unwrap(),
        vec!["command_palette".to_string(), "no_such_prompt".to_string()]
    );
    let found = problems(file, &schema());
    assert_eq!(found.len(), 1, "{found:#?}");
    assert_eq!(found[0].kind, ProblemKind::NotAChoice);
    assert_eq!(found[0].path.0[0], PathSegment::Key("minibuffer".into()));
    assert!(
        found[0].raw.contains("no_such_prompt"),
        "{:?}",
        found[0].raw
    );
    assert!(
        problems(
            &json!({ "minibuffer": { "enabled_for": MINIBUFFER_ROUTES } }).to_string(),
            &schema()
        )
        .is_empty()
    );
}

#[test]
fn a_removed_selections_menu_key_is_not_a_problem() {
    for file in [
        r#"{ "toolbar": { "selections_menu": false } }"#,
        r#"{ "toolbar": { "selections_menu": true } }"#,
    ] {
        let parsed: SettingsContent = serde_json::from_str(file).unwrap();
        assert!(parsed.editor.toolbar.is_some());
        let found = problems(file, &schema());
        assert!(found.is_empty(), "{found:#?}");
    }
}

#[test]
fn shell_environment_has_an_inherit_switch_and_a_folder_list() {
    let rows = all_rows();
    let inherit = row_at(&rows, &["shell_environment", "inherit"]);
    assert_eq!(inherit.control, Control::Switch);
    assert!(!inherit.description.trim().is_empty());
    let extra = row_at(&rows, &["shell_environment", "extra_paths"]);
    let Control::List { item } = extra.control else {
        panic!("shell_environment.extra_paths is not a list");
    };
    assert_eq!(item.len(), 1, "{item:#?}");
    assert!(!extra.description.trim().is_empty());
}

#[test]
fn repository_schema_defaults_equal_the_code_defaults() {
    let rows = all_rows();
    let Control::List { item } = row_at(&rows, &["work", "repositories"]).control else {
        panic!("work.repositories is not a list");
    };
    let content: settings::WorkRepositoryContent =
        serde_json::from_value(json!({ "name": "r", "path": "p" })).unwrap();
    let code = bongos_work::Repository::from(&content);
    let shown = |field: &str| -> Value {
        let row = item
            .iter()
            .find(|row| row.path.0.last() == Some(&PathSegment::Key(field.into())))
            .unwrap_or_else(|| panic!("no item row {field}"));
        match &row.default {
            DefaultShown::Value(value) => value.clone(),
            other => panic!("{field}: {other:?}"),
        }
    };
    assert_eq!(shown("merge_is_ship"), json!(code.merge_is_ship));
    assert_eq!(shown("deployments"), json!(code.deployments));
    assert_eq!(shown("branch_template"), json!(code.branch_template));
}

#[test]
fn supervision_wake_is_a_dropdown_of_three() {
    let rows = all_rows();
    let row = row_at(&rows, &["supervision", "watch", "wake"]);
    let Control::Dropdown(choices) = row.control else {
        panic!("{:?}", row.control);
    };
    let values: Vec<&str> = choices.iter().map(|c| c.value.as_str()).collect();
    assert_eq!(values, ["alerts", "jobs", "never"]);
}
