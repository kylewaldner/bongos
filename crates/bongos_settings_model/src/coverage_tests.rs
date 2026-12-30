//! Coverage of the real settings schema: every setting the editor could show has a description,
//! a control and a default, the `Default:` lines of the descriptions agree with `default.json`,
//! and the schema the JSON language server gets reads the same as the one the rows come from.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use collections::HashMap;
use gpui::App;
use serde_json::Value;
use settings::{SettingsJsonSchemaParams, SettingsStore};
use settings_content::ui_meta::{ALL_KEYWORDS, ChoicesFrom};

use crate::{Control, DefaultShown, PathSegment, RowSpec, SettingPath, rows};

/// The settings that carry `x-hidden`, as dotted paths (`*` stands for a list item or a map
/// value), each with its reason. Adding a hidden setting means adding it here.
const HIDDEN: &[(&str, &str)] = &[
    ("dev", OVERRIDE_REASON),
    ("linux", OVERRIDE_REASON),
    ("macos", OVERRIDE_REASON),
    ("nightly", OVERRIDE_REASON),
    ("preview", OVERRIDE_REASON),
    ("stable", OVERRIDE_REASON),
    ("windows", OVERRIDE_REASON),
    (
        "command_aliases",
        "Each value names a command, and the editor has no list of commands to pick from; edit the aliases in the settings file.",
    ),
    (
        "approval_integrity",
        "Signed approvals are always enforced, so the only setting here is removed and ignored.",
    ),
    (
        "toolbar.selections_menu",
        "The selection controls button was removed, so this key is ignored.",
    ),
    (
        "search.button",
        "Replaced by status_bar.project_search_button; a value here still applies when that key is not set in the same file.",
    ),
    ("agent.*", AGENT_REASON),
    ("agent_servers", AGENT_REASON),
    ("agent_buffer_font_size", AGENT_REASON),
    ("agent_ui_font_size", AGENT_REASON),
    ("context_server_timeout", AGENT_REASON),
    ("context_servers", AGENT_REASON),
    ("message_editor", AGENT_REASON),
    (
        "journal",
        "Nothing in bongos reads the journal settings, so changing them has no effect.",
    ),
    (
        "lsp.*.initialization_options",
        "The value is arbitrary JSON that differs for every language server; edit it in the settings file.",
    ),
    (
        "lsp.*.settings",
        "The value is arbitrary JSON that differs for every language server; edit it in the settings file.",
    ),
];

/// Why the keys of Zed's removed agent are hidden: nothing reads them, and an old settings file
/// that has them still loads.
const AGENT_REASON: &str = "Zed's agent was removed; this key is ignored.";

/// Why the release channel and platform overrides (`dev`, `linux`, ...) are hidden: each one
/// repeats every setting.
const OVERRIDE_REASON: &str = "Each release channel and platform override repeats every setting; edit the overrides in the settings file.";

/// The keys of the release channel and platform overrides at the root of the settings file.
const OVERRIDE_KEYS: &[&str] = &[
    "dev", "nightly", "preview", "stable", "macos", "linux", "windows",
];

fn defaults() -> Value {
    serde_json_lenient::from_str(include_str!("../../../assets/settings/default.json")).unwrap()
}

/// The schema `SettingsStore::json_schema` builds, with no run-time names.
fn real_schema(cx: &mut App) -> Value {
    SettingsStore::test(cx);
    SettingsStore::json_schema(&SettingsJsonSchemaParams {
        language_names: &[],
        font_names: &[],
        theme_names: &[],
        lsp_adapter_names: &[],
        action_names: &[],
        action_documentation: &HashMap::default(),
        deprecations: &HashMap::default(),
        deprecation_messages: &HashMap::default(),
    })
}

/// Every row, nested ones too, and the paths of the rows that sit inside one alternative of a
/// variant.
struct Flat {
    rows: Vec<RowSpec>,
    in_alternative: HashSet<String>,
}

fn flatten(rows: &[RowSpec], in_alternative: bool, out: &mut Flat) {
    for row in rows {
        out.rows.push(row.clone());
        if in_alternative {
            out.in_alternative.insert(row.path.to_string());
        }
        match &row.control {
            Control::List { item } => flatten(item, in_alternative, out),
            Control::Keyed { value, .. } => flatten(value, in_alternative, out),
            Control::Variant(alternatives) => {
                for (_, alternative) in alternatives {
                    flatten_alternative(alternative, out);
                }
            }
            _ => {}
        }
    }
}

fn flatten_alternative(control: &Control, out: &mut Flat) {
    match control {
        Control::Group(group) => flatten(group, true, out),
        Control::Variant(alternatives) => {
            for (_, alternative) in alternatives {
                flatten_alternative(alternative, out);
            }
        }
        _ => {}
    }
}

fn flat_rows(schema: &Value) -> Flat {
    let top = rows(schema, &defaults());
    let mut flat = Flat {
        rows: Vec::new(),
        in_alternative: HashSet::new(),
    };
    flatten(&top, false, &mut flat);
    flat
}

fn all_rows(schema: &Value) -> Vec<RowSpec> {
    flat_rows(schema).rows
}

/// The path without the profile it sits in: a profile repeats every setting. The release channel
/// and platform overrides are hidden, so their copies never get here.
fn canonical(path: &str) -> String {
    path.strip_prefix("profiles.*.settings.")
        .unwrap_or(path)
        .to_string()
}

/// Whether the row sits under a list item or a map value, where `default.json` has no value.
fn is_nested(row: &RowSpec) -> bool {
    row.path
        .0
        .iter()
        .any(|segment| matches!(segment, PathSegment::Item | PathSegment::AnyKey))
}

/// A list's item row and a map's value row share the description of the list or map itself.
fn shares_description(row: &RowSpec) -> bool {
    matches!(
        row.path.0.last(),
        Some(PathSegment::Item | PathSegment::AnyKey)
    )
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

/// Every setting marked `x-hidden`, by dotted path, with its reason.
fn hidden_settings(schema: &Value) -> BTreeMap<String, String> {
    fn visit(
        root: &Value,
        node: &Value,
        path: &str,
        refs: &mut Vec<String>,
        out: &mut BTreeMap<String, String>,
    ) {
        let Some(object) = node.as_object() else {
            return;
        };
        if let Some(reason) = object.get("x-hidden").and_then(Value::as_str) {
            out.insert(canonical(path), reason.to_string());
            return;
        }
        if let Some(reference) = object.get("$ref").and_then(Value::as_str) {
            if refs.iter().any(|seen| seen == reference) {
                return;
            }
            let target = reference
                .strip_prefix('#')
                .and_then(|pointer| root.pointer(pointer));
            if let Some(target) = target {
                refs.push(reference.to_string());
                visit(root, target, path, refs, out);
                refs.pop();
            }
        }
        let join = |key: &str| {
            if path.is_empty() {
                key.to_string()
            } else {
                format!("{path}.{key}")
            }
        };
        if let Some(properties) = object.get("properties").and_then(Value::as_object) {
            for (key, property) in properties {
                visit(root, property, &join(key), refs, out);
            }
        }
        for key in ["items", "additionalProperties"] {
            if let Some(child) = object.get(key) {
                visit(root, child, &join("*"), refs, out);
            }
        }
        for key in ["anyOf", "oneOf", "allOf"] {
            if let Some(Value::Array(alternatives)) = object.get(key) {
                for alternative in alternatives {
                    visit(root, alternative, path, refs, out);
                }
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(schema, schema, "", &mut Vec::new(), &mut out);
    out
}

/// The tag of a variant (`type`, `kind`) holds one fixed value and has no field to document it
/// on, and `mode` is a type of the language model crates, which the settings content only
/// refers to.
fn describes_itself_elsewhere(row: &RowSpec) -> bool {
    let tag = matches!(row.path.0.last(), Some(PathSegment::Key(key)) if key == "type" || key == "kind")
        && row.path.0.len() > 1;
    tag || row.path.to_string().contains(".mode.")
}

#[gpui::test]
fn every_setting_has_one_row(cx: &mut App) {
    let schema = real_schema(cx);
    let top = rows(&schema, &defaults());
    let mut seen = HashSet::new();
    let repeated: BTreeSet<String> = top
        .iter()
        .map(|row| row.path.to_string())
        .filter(|path| !seen.insert(path.clone()))
        .collect();
    assert!(
        repeated.is_empty(),
        "settings with more than one row: {repeated:#?}"
    );
    let overrides: BTreeSet<String> = top
        .iter()
        .map(|row| row.path.to_string())
        .filter(|path| {
            OVERRIDE_KEYS
                .iter()
                .any(|key| path == key || path.starts_with(&format!("{key}.")))
        })
        .collect();
    assert!(
        overrides.is_empty(),
        "rows of an override copy: {overrides:#?}"
    );
    // The real schema has hundreds of settings, one row each.
    assert!(top.len() > 500, "only {} rows", top.len());
}

#[gpui::test]
fn every_row_has_a_description(cx: &mut App) {
    let schema = real_schema(cx);
    let flat = all_rows(&schema);
    assert!(flat.len() > 500, "only {} rows seen", flat.len());
    let missing: BTreeSet<String> = flat
        .iter()
        .filter(|row| {
            !shares_description(row)
                && !describes_itself_elsewhere(row)
                && row.description.trim().is_empty()
        })
        .map(|row| canonical(&row.path.to_string()))
        .collect();
    assert!(missing.is_empty(), "no description: {missing:#?}");
}

#[gpui::test]
fn every_row_has_a_control_unless_it_is_hidden_for_a_reason(cx: &mut App) {
    let schema = real_schema(cx);
    let mut bad = BTreeSet::new();
    for row in all_rows(&schema) {
        let mut reasons = Vec::new();
        unsupported(&row.control, &mut reasons);
        for reason in reasons {
            bad.insert(format!(
                "{}: unsupported ({reason})",
                canonical(&row.path.to_string())
            ));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
    let hidden = hidden_settings(&schema);
    let pinned: BTreeMap<String, String> = HIDDEN
        .iter()
        .map(|(path, reason)| (path.to_string(), reason.to_string()))
        .collect();
    assert!(
        pinned.values().all(|reason| !reason.trim().is_empty()),
        "a pinned hidden setting has no reason"
    );
    assert_eq!(
        hidden, pinned,
        "the settings marked x-hidden, or their reasons, differ from the pinned list"
    );
}

/// Every key of Zed's removed agent is hidden with its reason, in the schema and in [`HIDDEN`],
/// and no row shows it.
#[gpui::test]
fn the_removed_agent_keys_are_hidden_with_their_reason(cx: &mut App) {
    const REMOVED: &[&str] = &[
        "agent.*",
        "agent_servers",
        "agent_buffer_font_size",
        "agent_ui_font_size",
        "context_server_timeout",
        "context_servers",
        "message_editor",
    ];
    let schema = real_schema(cx);
    let hidden = hidden_settings(&schema);
    for path in REMOVED {
        assert_eq!(
            hidden.get(*path).map(String::as_str),
            Some(AGENT_REASON),
            "{path} in the schema"
        );
        assert!(
            HIDDEN.contains(&(*path, AGENT_REASON)),
            "{path} is not pinned in HIDDEN with its reason"
        );
    }
    let agent_rows: BTreeSet<String> = all_rows(&schema)
        .into_iter()
        .map(|row| row.path.to_string())
        .filter(|path| path == "agent" || path.starts_with("agent."))
        .map(|path| path.split('.').nth(1).unwrap_or_default().to_string())
        .collect();
    let kept: BTreeSet<String> = [
        "commit_message_instructions",
        "commit_message_model",
        "default_model",
        "enabled",
        "model_parameters",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(agent_rows, kept);
    let top: BTreeSet<String> = all_rows(&schema)
        .into_iter()
        .filter_map(|row| row.path.to_string().split('.').next().map(String::from))
        .collect();
    for key in REMOVED.iter().filter(|path| !path.contains('.')) {
        assert!(!top.contains(*key), "{key} has a row");
    }
}

#[gpui::test]
fn every_row_has_a_default(cx: &mut App) {
    let schema = real_schema(cx);
    let flat = flat_rows(&schema);
    // A list item, a map value and a field of one alternative of a variant have no value of their
    // own in `default.json`: the default belongs to the list, the map or the variant.
    let missing: BTreeSet<String> = flat
        .rows
        .iter()
        .filter(|row| {
            let path = row.path.to_string();
            // The copies of the settings under the profiles override the settings themselves and
            // have no default of their own.
            canonical(&path) == path && !is_nested(row) && !flat.in_alternative.contains(&path)
        })
        .filter(|row| row.default == DefaultShown::Missing)
        .map(|row| canonical(&row.path.to_string()))
        .collect();
    assert!(
        missing.is_empty(),
        "no default in default.json, the schema or x-follows: {missing:#?}"
    );
}

/// Lowercase, without quotes, digit separators or a trailing `.0`.
fn normalize(text: &str) -> String {
    let text: String = text
        .trim()
        .chars()
        .filter(|c| !matches!(c, '"' | '\'' | '`' | '_'))
        .collect::<String>()
        .to_lowercase();
    text.strip_suffix(".0").unwrap_or(&text).to_string()
}

/// Whether `default.json` leaves a group above the setting unset (null).
fn under_unset_group(path: &SettingPath) -> bool {
    let mut current = &defaults();
    for segment in &path.0 {
        let PathSegment::Key(key) = segment else {
            return false;
        };
        if current.is_null() {
            return true;
        }
        match current.get(key) {
            Some(next) => current = next,
            None => return false,
        }
    }
    false
}

/// The text after `Default:` on the last such line of a description: the rest of that line, and
/// the whole rest of the description for a default that spans several lines.
fn default_line(description: &str) -> Option<(String, String)> {
    let lines: Vec<&str> = description.lines().collect();
    let start = lines
        .iter()
        .rposition(|line| line.trim().starts_with("Default:"))?;
    let first = lines[start]
        .trim()
        .strip_prefix("Default:")?
        .trim()
        .to_string();
    let mut whole = first.clone();
    for line in &lines[start + 1..] {
        whole.push('\n');
        whole.push_str(line);
    }
    Some((first, whole))
}

/// Whether the text of a `Default:` line reads as `value`.
fn agrees(first: &str, whole: &str, value: &Value) -> bool {
    match value {
        Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null => {
            let shown = match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            normalize(first) == normalize(&shown)
        }
        // A list or a map reads as JSON, which may span several lines.
        _ => serde_json_lenient::from_str::<Value>(whole).is_ok_and(|parsed| parsed == *value),
    }
}

#[gpui::test]
fn every_default_line_agrees_with_default_json(cx: &mut App) {
    let schema = real_schema(cx);
    let mut bad = BTreeSet::new();
    for row in all_rows(&schema) {
        // The copies under the release channels, platforms and profiles are overrides, with
        // defaults of their own in `default.json`.
        if canonical(&row.path.to_string()) != row.path.to_string() {
            continue;
        }
        let Some((first, whole)) = default_line(&row.description) else {
            continue;
        };
        let DefaultShown::Value(value) = &row.default else {
            continue;
        };
        // A group that is unset has no values, and what its fields say applies once it is set.
        if value.is_null() && under_unset_group(&row.path) {
            continue;
        }
        if !agrees(&first, &whole, value) {
            bad.insert(format!(
                "{}: says {first:?}, default is {value}",
                canonical(&row.path.to_string())
            ));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

#[gpui::test]
fn every_x_keyword_is_known(cx: &mut App) {
    fn visit(node: &Value, path: &str, bad: &mut Vec<String>) {
        match node {
            Value::Object(object) => {
                for (key, value) in object {
                    if key.starts_with("x-") && !ALL_KEYWORDS.contains(&key.as_str()) {
                        bad.push(format!("{path}: {key}"));
                    }
                    visit(value, &format!("{path}/{key}"), bad);
                }
            }
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    visit(item, &format!("{path}/{index}"), bad);
                }
            }
            _ => {}
        }
    }
    let schema = real_schema(cx);
    let mut bad = Vec::new();
    visit(&schema, "", &mut bad);
    assert!(bad.is_empty(), "unknown x- keywords: {bad:#?}");
}

/// The description and the choices of every row, by path.
fn descriptions_and_choices(schema: &Value) -> BTreeMap<String, (String, Vec<String>)> {
    all_rows(schema)
        .into_iter()
        .map(|row| {
            let choices = match &row.control {
                Control::Dropdown(choices) | Control::MultiSelect(choices) => {
                    choices.iter().map(|choice| choice.value.clone()).collect()
                }
                _ => Vec::new(),
            };
            (row.path.to_string(), (row.description, choices))
        })
        .collect()
}

/// The feature flags are listed one by one in the served schema, as many as the build knows.
fn is_feature_flag(path: &str) -> bool {
    let path = canonical(path);
    path == "feature_flags" || path.starts_with("feature_flags.")
}

#[gpui::test]
fn the_served_schema_reads_the_same_as_the_rows(cx: &mut App) {
    let schema = real_schema(cx);
    // What the JSON language server is served: the same schema with the feature flags filled in.
    let mut served = schema.clone();
    json_schema_store::inject_feature_flags_schema(&mut served);
    let rows = descriptions_and_choices(&schema);
    let served = descriptions_and_choices(&served);
    assert!(rows.len() > 500, "only {} rows seen", rows.len());
    let differing: BTreeSet<String> = rows
        .keys()
        .chain(served.keys())
        .filter(|path| !is_feature_flag(path) && rows.get(*path) != served.get(*path))
        .map(|path| canonical(path))
        .collect();
    assert!(
        differing.is_empty(),
        "descriptions or choices differ: {differing:#?}"
    );
    // Every flag the served schema lists reads as a description and a list of choices.
    for (path, (description, choices)) in &served {
        if is_feature_flag(path) && canonical(path) != "feature_flags" && !path.ends_with(".*") {
            assert!(!description.trim().is_empty(), "{path} has no description");
            assert!(!choices.is_empty(), "{path} has no choices");
        }
    }
}

#[gpui::test]
fn the_project_search_button_setting_is_a_labeled_switch_on_by_default(cx: &mut App) {
    let schema = real_schema(cx);
    let row = all_rows(&schema)
        .into_iter()
        .find(|row| row.path.to_string() == "status_bar.project_search_button")
        .expect("status_bar.project_search_button has a row");
    assert_eq!(row.control, Control::Switch);
    assert_eq!(row.label, "Show project search button");
    assert!(
        row.description
            .starts_with("Whether to show the project search button in the status bar."),
        "description: {}",
        row.description
    );
    assert_eq!(row.default, DefaultShown::Value(Value::Bool(true)));
    assert_eq!(row.meta.hidden, None);
}

#[gpui::test]
fn the_search_style_is_interactive_by_default_and_shows_in_the_editor(cx: &mut App) {
    let schema = real_schema(cx);
    assert!(
        !hidden_settings(&schema).contains_key("search.style"),
        "search.style is hidden"
    );
    let row = all_rows(&schema)
        .into_iter()
        .find(|row| row.path.to_string() == "search.style")
        .expect("search.style has a row in the settings editor");
    assert_eq!(row.label, "Search style");
    assert!(
        matches!(row.control, Control::Dropdown(_)),
        "{:?}",
        row.control
    );
    assert_eq!(
        row.default,
        DefaultShown::Value(Value::String("interactive".into()))
    );
    assert!(
        row.description.contains("clickable search bar"),
        "{}",
        row.description
    );
    assert!(
        row.description.contains("Default: interactive"),
        "{}",
        row.description
    );
}

#[gpui::test]
fn the_quick_project_search_style_shows_in_the_editor_with_a_description_and_modal_default(
    cx: &mut App,
) {
    let schema = real_schema(cx);
    assert!(
        !hidden_settings(&schema).contains_key("project_search.quick_style"),
        "project_search.quick_style is hidden"
    );
    let row = all_rows(&schema)
        .into_iter()
        .find(|row| row.path.to_string() == "project_search.quick_style")
        .expect("project_search.quick_style has a row in the settings editor");
    assert_eq!(row.label, "Quick project search style");
    assert!(
        matches!(row.control, Control::Dropdown(_)),
        "{:?}",
        row.control
    );
    assert!(
        row.description.contains("Default: modal"),
        "{}",
        row.description
    );
    assert_eq!(
        row.default,
        DefaultShown::Value(Value::String("modal".into()))
    );
}

/// The keys the old notifications page listed.
const NOTIFICATION_KEYS: &[&str] = &[
    "notifications.enabled",
    "notifications.lane_gates",
    "notifications.inbox",
    "notifications.runs",
    "notifications.sound",
    "notifications.when_focused",
    "notifications.inbox_kinds.decision_default",
    "notifications.inbox_kinds.workflow_healed",
    "notifications.inbox_kinds.manual_check",
    "notifications.inbox_kinds.run_finished",
    "notifications.inbox_kinds.run_failed",
    "notifications.inbox_kinds.run_waiting",
    "notifications.inbox_kinds.diagram_binding_stale",
    "notifications.inbox_kinds.rebase_needed",
    "notifications.inbox_kinds.pr_closed_outside",
    "notifications.inbox_kinds.other",
];

#[gpui::test]
fn the_rows_of_the_old_custom_pages_show_in_the_editor_with_descriptions(cx: &mut App) {
    let schema = real_schema(cx);
    let top = rows(&schema, &defaults());
    let flat = all_rows(&schema);
    let find = |path: &str| {
        flat.iter()
            .find(|row| row.path.to_string() == path)
            .unwrap_or_else(|| panic!("{path} has no row in the settings editor"))
    };

    let undescribed: Vec<&str> = NOTIFICATION_KEYS
        .iter()
        .copied()
        .filter(|path| find(path).description.trim().is_empty())
        .collect();
    assert!(
        undescribed.is_empty(),
        "notification rows with no description: {undescribed:?}"
    );

    // The rows come in the schema's property order, which puts the split button first in the
    // tab bar block; what matters is that both rows sit in the one block, so the two switches
    // show together.
    let positions: Vec<String> = top.iter().map(|row| row.path.to_string()).collect();
    let block: Vec<usize> = positions
        .iter()
        .enumerate()
        .filter(|(_, path)| path.starts_with("tab_bar."))
        .map(|(index, _)| index)
        .collect();
    assert!(
        block.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "the tab bar rows are not together: {positions:?}"
    );
    let buttons = find("tab_bar.show_tab_bar_buttons");
    assert_eq!(buttons.label, "Show tab bar buttons");
    assert!(
        positions
            .iter()
            .any(|path| path == "tab_bar.show_split_button")
    );
    assert!(
        !find("tab_bar.show_split_button")
            .description
            .trim()
            .is_empty()
    );

    for (path, from) in [
        ("theme", ChoicesFrom::Themes),
        ("buffer_font_family", ChoicesFrom::Fonts),
        ("ui_font_family", ChoicesFrom::Fonts),
    ] {
        fn runtime(control: &Control) -> Option<ChoicesFrom> {
            match control {
                Control::RuntimeDropdown(from) => Some(*from),
                Control::Variant(alternatives) => alternatives.iter().find_map(|(_, c)| runtime(c)),
                _ => None,
            }
        }
        assert_eq!(runtime(&find(path).control), Some(from), "{path}");
    }

    let repositories = find("work.repositories");
    assert!(
        matches!(repositories.control, Control::List { .. }),
        "{:?}",
        repositories.control
    );
    assert!(!repositories.description.trim().is_empty());

    let device = find("audio.experimental.output_audio_device");
    assert!(
        matches!(device.control, Control::Text { .. }),
        "{:?}",
        device.control
    );
    assert!(!device.description.trim().is_empty());
}
