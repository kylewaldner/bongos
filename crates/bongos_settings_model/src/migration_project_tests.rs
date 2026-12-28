//! The terminal, agent, language model, project, title bar, extension and action settings: every
//! setting has a description and a control (or a reason it is hidden), the JDK settings are folder
//! paths, and `terminal.option_as_meta` shows that it follows another setting.

use schemars::JsonSchema;
use serde_json::Value;
use settings_content::{
    ExtensionSettingsContent, ProjectSettingsContent, SettingsContent, ui_meta::ChoicesFrom,
};

use crate::{Control, DefaultShown, KeySource, PathSegment, RowSpec, SettingPath, rows};

/// Top-level keys of types that these files define but that sit under a named field of
/// `SettingsContent` instead of being flattened into it.
const NAMED_KEYS: &[&str] = &[
    "terminal",
    "title_bar",
    "agent",
    "language_models",
    "git",
    "diagnostics",
    "global_lsp_settings",
    "session",
    "node",
];

/// In-scope top-level keys that are not shown on purpose (each carries an `x-hidden` reason).
const HIDDEN: &[&str] = &[
    "command_aliases",
    "context_servers",
    "context_server_timeout",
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

/// Every top-level key of the settings file whose type one of the seven content files defines.
fn scope() -> Vec<String> {
    let mut keys = Vec::new();
    keys.extend(keys_of::<ProjectSettingsContent>());
    keys.extend(keys_of::<ExtensionSettingsContent>());
    keys.extend(NAMED_KEYS.iter().map(|key| key.to_string()));
    keys.extend(HIDDEN.iter().map(|key| key.to_string()));
    keys
}

fn flatten(rows: &[RowSpec], out: &mut Vec<RowSpec>) {
    for row in rows {
        out.push(row.clone());
        match &row.control {
            Control::List { item } => flatten(item, out),
            Control::Keyed { value, .. } => flatten(value, out),
            Control::Variant(alternatives) => {
                for (_, alternative) in alternatives {
                    if let Control::Group(group) = alternative {
                        flatten(group, out);
                    }
                }
            }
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

/// The reasons of every unsupported control inside `control`, looking through variants. The
/// rows of a group are checked on their own.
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

#[test]
fn every_project_row_has_a_description_and_a_control() {
    let (top, flat) = in_scope_rows();
    assert!(flat.len() > 200, "only {} rows seen", flat.len());
    let mut bad = Vec::new();
    for row in &flat {
        // A list's item row shares the description of the list's own row, and so does a map's
        // value row.
        let shared = matches!(
            row.path.0.last(),
            Some(PathSegment::Item | PathSegment::AnyKey)
        );
        // The tag of a variant (`type`, `kind`) holds one fixed value, and `mode` is a type of
        // the language model crate, which the seven content files only refer to.
        let tag = matches!(row.path.0.last(), Some(PathSegment::Key(key)) if key == "type" || key == "kind")
            && row.path.0.len() > 1;
        let foreign = row.path.to_string().contains(".mode.");
        if !shared && !tag && !foreign && row.description.trim().is_empty() {
            bad.push(format!("{}: no description", row.path));
        }
        let mut reasons = Vec::new();
        unsupported(&row.control, &mut reasons);
        for reason in reasons {
            bad.push(format!("{}: unsupported ({reason})", row.path));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
    let schema = schema();
    for key in scope() {
        let hidden = HIDDEN.contains(&key.as_str());
        assert!(
            top.iter().any(|row| first_key(row) == Some(key.as_str())) || hidden,
            "{key} has no rows and is not listed as hidden"
        );
    }
    for key in HIDDEN {
        assert!(
            schema["properties"][key]["x-hidden"].is_string(),
            "{key} is listed as hidden but has no x-hidden reason"
        );
    }
    // Language server settings are a map keyed by language server name.
    let lsp = row_at(&flat, "lsp");
    let Control::Keyed { keys, .. } = &lsp.control else {
        panic!("lsp is {:?}", lsp.control);
    };
    assert_eq!(*keys, KeySource::Runtime(ChoicesFrom::LspAdapters));
    // Model names are run-time choices.
    let model = row_at(&flat, "agent.default_model.model");
    assert_eq!(model.control, Control::RuntimeDropdown(ChoicesFrom::Models));
}

#[test]
fn the_jdk_settings_are_folder_paths() {
    let (_, flat) = in_scope_rows();
    for path in ["kotlin.jdk_home", "java.server_jdk", "java.jdk_home"] {
        let row = row_at(&flat, path);
        assert_eq!(row.control, Control::Path { folder: true }, "{path}");
    }
}

#[test]
fn terminal_option_as_meta_follows_the_macos_meta_key() {
    let (_, flat) = in_scope_rows();
    let row = row_at(&flat, "terminal.option_as_meta");
    assert_eq!(
        row.default,
        DefaultShown::Follows(SettingPath::keys(&["emacs", "macos_meta_key"]))
    );
    assert!(row.meta.follows.is_some());
}

#[test]
fn terminal_home_directory_is_a_folder_path() {
    let (_, flat) = in_scope_rows();
    let row = row_at(&flat, "terminal.home_directory");
    assert_eq!(row.control, Control::Path { folder: true });
}

#[test]
fn terminal_default_position_is_a_dropdown_of_six_labeled_choices() {
    let (_, flat) = in_scope_rows();
    let row = row_at(&flat, "terminal.default_position");
    let Control::Dropdown(choices) = &row.control else {
        panic!("default_position is {:?}", row.control);
    };
    let pairs: Vec<(&str, &str)> = choices
        .iter()
        .map(|choice| (choice.value.as_str(), choice.label.as_str()))
        .collect();
    assert_eq!(
        pairs,
        [
            ("bottom", "Bottom"),
            ("right_side_column", "Right side column"),
            ("left_side_column", "Left side column"),
            ("right_side_full", "Right side full"),
            ("left_side_full", "Left side full"),
            ("full_screen", "Full screen"),
        ]
    );
}
