//! Coverage of the real settings schema: every setting the editor could show has a description,
//! a control and a default, the `Default:` lines of the descriptions agree with `default.json`,
//! and the schema the JSON language server gets reads the same as the one the rows come from.

use std::collections::BTreeMap;

use collections::HashMap;
use gpui::App;
use serde_json::Value;
use settings::{SettingsJsonSchemaParams, SettingsStore};
use settings_content::ui_meta::ALL_KEYWORDS;

use crate::{Control, DefaultShown, PathSegment, RowSpec, rows};

/// The settings that carry `x-hidden`, as dotted paths (`*` stands for a list item or a map
/// value), each with its reason. Adding a hidden setting means adding it here.
const HIDDEN: &[(&str, &str)] = &[(
    "command_aliases",
    "Command aliases map free-form names to action names, and the editor has no control for it yet",
)];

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

fn flatten(rows: &[RowSpec], out: &mut Vec<RowSpec>) {
    for row in rows {
        out.push(row.clone());
        match &row.control {
            Control::List { item } => flatten(item, out),
            Control::Keyed { value, .. } => flatten(value, out),
            Control::Variant(alternatives) => {
                for (_, alternative) in alternatives {
                    flatten_alternative(alternative, out);
                }
            }
            _ => {}
        }
    }
}

fn flatten_alternative(control: &Control, out: &mut Vec<RowSpec>) {
    match control {
        Control::Group(group) => flatten(group, out),
        Control::Variant(alternatives) => {
            for (_, alternative) in alternatives {
                flatten_alternative(alternative, out);
            }
        }
        _ => {}
    }
}

fn all_rows(schema: &Value) -> Vec<RowSpec> {
    let top = rows(schema, &defaults());
    let mut flat = Vec::new();
    flatten(&top, &mut flat);
    flat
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
            out.insert(path.to_string(), reason.to_string());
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

#[gpui::test]
fn every_row_has_a_description(cx: &mut App) {
    let schema = real_schema(cx);
    let flat = all_rows(&schema);
    assert!(flat.len() > 500, "only {} rows seen", flat.len());
    let missing: Vec<String> = flat
        .iter()
        .filter(|row| !shares_description(row) && row.description.trim().is_empty())
        .map(|row| row.path.to_string())
        .collect();
    assert!(missing.is_empty(), "no description: {missing:#?}");
}

#[gpui::test]
fn every_row_has_a_control_unless_it_is_hidden_for_a_reason(cx: &mut App) {
    let schema = real_schema(cx);
    let mut bad = Vec::new();
    for row in all_rows(&schema) {
        let mut reasons = Vec::new();
        unsupported(&row.control, &mut reasons);
        for reason in reasons {
            bad.push(format!("{}: unsupported ({reason})", row.path));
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
    let paths = |map: &BTreeMap<String, String>| map.keys().cloned().collect::<Vec<_>>();
    assert_eq!(
        paths(&hidden),
        paths(&pinned),
        "the settings marked x-hidden differ from the pinned list"
    );
}

#[gpui::test]
fn every_row_has_a_default(cx: &mut App) {
    let schema = real_schema(cx);
    let missing: Vec<String> = all_rows(&schema)
        .iter()
        .filter(|row| !is_nested(row) && row.default == DefaultShown::Missing)
        .map(|row| row.path.to_string())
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

/// The text after `Default:` on the last such line of a description.
fn default_line(description: &str) -> Option<String> {
    description
        .lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix("Default:"))
        .map(|text| text.trim().to_string())
}

/// Whether the text of a `Default:` line reads as `value`.
fn agrees(text: &str, value: &Value) -> bool {
    match value {
        Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null => {
            let shown = match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            normalize(text) == normalize(&shown)
        }
        // A list or a map reads as JSON when the line holds it all.
        _ => serde_json_lenient::from_str::<Value>(text).is_ok_and(|parsed| parsed == *value),
    }
}

#[gpui::test]
fn every_default_line_agrees_with_default_json(cx: &mut App) {
    let schema = real_schema(cx);
    let mut bad = Vec::new();
    for row in all_rows(&schema) {
        let Some(text) = default_line(&row.description) else {
            continue;
        };
        let DefaultShown::Value(value) = &row.default else {
            continue;
        };
        if !agrees(&text, value) {
            bad.push(format!("{}: says {text:?}, default is {value}", row.path));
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

#[gpui::test]
fn the_served_schema_reads_the_same_as_the_rows(cx: &mut App) {
    let schema = real_schema(cx);
    // What the JSON language server is served: the same schema with the feature flags filled in.
    let mut served = schema.clone();
    json_schema_store::inject_feature_flags_schema(&mut served);
    let rows = descriptions_and_choices(&schema);
    let served = descriptions_and_choices(&served);
    assert!(rows.len() > 500, "only {} rows seen", rows.len());
    let differing: Vec<&String> = rows
        .keys()
        .chain(served.keys())
        .filter(|path| rows.get(*path) != served.get(*path))
        .collect();
    assert!(
        differing.is_empty(),
        "descriptions or choices differ: {differing:#?}"
    );
}

#[gpui::test]
fn zz_dump(cx: &mut App) {
    let schema = real_schema(cx);
    std::fs::write("/mnt/bongos-workspace/scratch/cov/schema.json", serde_json::to_string_pretty(&schema).unwrap()).unwrap();
}
