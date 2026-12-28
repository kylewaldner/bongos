//! The editor, language, workspace and theme settings: every setting has a description and a
//! control, and theme, font and language names are run-time dropdowns.

use schemars::JsonSchema;
use serde_json::Value;
use settings_content::{
    AllLanguageSettingsContent, EditorSettingsContent, SettingsContent, ThemeSettingsContent,
    WorkspaceSettingsContent, ui_meta::ChoicesFrom,
};

use crate::{Control, KeySource, PathSegment, RowSpec, SettingPath, rows};

/// Top-level keys of types that these files define but that sit under a named field of
/// `SettingsContent` instead of being flattened into it.
const NAMED_KEYS: &[&str] = &[
    "tabs",
    "tab_bar",
    "status_bar",
    "preview_tabs",
    "emacs",
    "project_panel",
];

/// In-scope top-level keys that are not shown on purpose (each carries an `x-hidden` reason).
const HIDDEN: &[&str] = &[
    "command_aliases",
    "agent_ui_font_size",
    "agent_buffer_font_size",
];

fn schema() -> Value {
    serde_json::to_value(schemars::schema_for!(SettingsContent)).unwrap()
}

fn defaults() -> Value {
    serde_json_lenient::from_str(include_str!("../../../assets/settings/default.json")).unwrap()
}

fn keys_of<T: JsonSchema>() -> Vec<String> {
    let schema = serde_json::to_value(schemars::schema_for!(T)).unwrap();
    schema["properties"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

/// Every top-level key of the settings file whose type one of the four content files defines.
fn scope() -> Vec<String> {
    let mut keys = Vec::new();
    keys.extend(keys_of::<ThemeSettingsContent>());
    keys.extend(keys_of::<WorkspaceSettingsContent>());
    keys.extend(keys_of::<EditorSettingsContent>());
    keys.extend(keys_of::<AllLanguageSettingsContent>());
    keys.extend(NAMED_KEYS.iter().map(|key| key.to_string()));
    keys
}

fn flatten(rows: &[RowSpec], out: &mut Vec<RowSpec>) {
    for row in rows {
        out.push(row.clone());
        match &row.control {
            Control::List { item } => flatten(item, out),
            Control::Keyed { value, .. } => flatten(value, out),
            _ => {}
        }
    }
}

fn in_scope_rows() -> (Vec<RowSpec>, Vec<RowSpec>) {
    let scope = scope();
    let top = rows(&schema(), &defaults());
    let top: Vec<RowSpec> = top
        .into_iter()
        .filter(|row| first_key(row).is_some_and(|key| scope.iter().any(|s| s == key)))
        .collect();
    let mut flat = Vec::new();
    flatten(&top, &mut flat);
    (top, flat)
}

fn first_key(row: &RowSpec) -> Option<&str> {
    match row.path.0.first() {
        Some(PathSegment::Key(key)) => Some(key),
        _ => None,
    }
}

fn row_at(flat: &[RowSpec], path: &str) -> RowSpec {
    let wanted: Vec<&str> = path.split('.').collect();
    let wanted = SettingPath::keys(&wanted);
    flat.iter()
        .find(|row| row.path == wanted)
        .unwrap_or_else(|| panic!("no row at {path}"))
        .clone()
}

#[test]
fn every_editor_language_workspace_and_theme_row_has_a_description() {
    let (top, flat) = in_scope_rows();
    assert!(flat.len() > 300, "only {} rows seen", flat.len());
    let mut bad = Vec::new();
    for row in &flat {
        // A list's item row shares the description of the list's own row, and so does a map's
        // value row.
        let shared = matches!(
            row.path.0.last(),
            Some(PathSegment::Item | PathSegment::AnyKey)
        );
        if !shared && row.description.trim().is_empty() {
            bad.push(row.path.to_string());
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
    for key in scope() {
        assert!(
            top.iter().any(|row| first_key(row) == Some(key.as_str()))
                || HIDDEN.contains(&key.as_str()),
            "{key} has no rows and is not listed as hidden"
        );
    }
}

#[test]
fn every_editor_language_workspace_and_theme_row_has_a_control() {
    let (_, flat) = in_scope_rows();
    let mut bad = Vec::new();
    for row in &flat {
        let mut reasons = Vec::new();
        unsupported(&row.control, &mut reasons);
        for reason in reasons {
            bad.push(format!("{}: unsupported ({reason})", row.path));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
    let schema = schema();
    for key in HIDDEN {
        assert!(
            schema["properties"][key]["x-hidden"].is_string(),
            "{key} is listed as hidden but has no x-hidden reason"
        );
    }
}

#[test]
fn theme_font_and_language_names_are_run_time_dropdowns() {
    let (_, flat) = in_scope_rows();
    let themes = ["theme", "markdown_preview_theme"];
    let fonts = ["buffer_font_family", "ui_font_family"];
    for path in themes {
        let row = row_at(&flat, path);
        let found = runtime(&row.control);
        assert_eq!(
            found,
            Some(ChoicesFrom::Themes),
            "{path}: {:?}",
            row.control
        );
    }
    for path in fonts {
        let row = row_at(&flat, path);
        let found = runtime(&row.control);
        assert_eq!(found, Some(ChoicesFrom::Fonts), "{path}: {:?}", row.control);
    }
    let languages = row_at(&flat, "languages");
    let Control::Keyed { keys, .. } = &languages.control else {
        panic!("languages is {:?}", languages.control);
    };
    assert_eq!(*keys, KeySource::Runtime(ChoicesFrom::Languages));
}

/// The run-time source of a control, looking through a variant's alternatives.
fn runtime(control: &Control) -> Option<ChoicesFrom> {
    match control {
        Control::RuntimeDropdown(from) => Some(*from),
        Control::Variant(alternatives) => alternatives.iter().find_map(|(_, c)| runtime(c)),
        _ => None,
    }
}

/// The reasons of every unsupported control inside `control`, looking through variants.
fn unsupported(control: &Control, out: &mut Vec<String>) {
    match control {
        Control::Unsupported(reason) => out.push(reason.clone()),
        Control::Variant(alternatives) => {
            for (_, alternative) in alternatives {
                unsupported(alternative, out);
            }
        }
        _ => {}
    }
}
