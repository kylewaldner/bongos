use serde_json::{Value, json};
use settings_content::ui_meta::{ChoicesFrom, ValueKind};

use crate::{Choice, Control, DefaultShown, KeySource, PathSegment, RowSpec, SettingPath, rows};

fn schema(properties: Value) -> Value {
    json!({ "type": "object", "properties": properties })
}

fn only_row(schema: &Value) -> RowSpec {
    let mut all = rows(schema, &json!({}));
    assert_eq!(all.len(), 1, "{all:#?}");
    all.remove(0)
}

fn control_of(property: Value) -> Control {
    only_row(&schema(json!({ "setting": property }))).control
}

fn choice(value: &str, label: &str) -> Choice {
    Choice {
        value: value.into(),
        label: label.into(),
    }
}

fn path(segments: Vec<PathSegment>) -> SettingPath {
    SettingPath(segments)
}

fn key(name: &str) -> PathSegment {
    PathSegment::Key(name.into())
}

#[test]
fn boolean_is_a_switch() {
    assert_eq!(control_of(json!({ "type": "boolean" })), Control::Switch);
}

#[test]
fn integer_range_is_a_number() {
    let control = control_of(json!({ "type": "integer", "minimum": 6, "maximum": 100 }));
    assert_eq!(
        control,
        Control::Number {
            integer: true,
            min: Some(6.0),
            max: Some(100.0),
        }
    );
    let control = control_of(json!({ "type": "number" }));
    assert_eq!(
        control,
        Control::Number {
            integer: false,
            min: None,
            max: None,
        }
    );
}

#[test]
fn enum_case_aliases_fold_into_one_choice() {
    let root = json!({
        "type": "object",
        "properties": { "base_keymap": { "$ref": "#/$defs/BaseKeymapContent" } },
        "$defs": {
            "BaseKeymapContent": {
                "description": "Base key bindings scheme.",
                "type": "string",
                "enum": ["Emacs", "Vim", "VSCode", "None", "emacs", "vim", "vscode", "none"]
            }
        }
    });
    let row = only_row(&root);
    assert_eq!(row.description, "Base key bindings scheme.");
    assert_eq!(
        row.control,
        Control::Dropdown(vec![
            choice("Emacs", "Emacs"),
            choice("Vim", "Vim"),
            choice("VSCode", "VS code"),
            choice("None", "None"),
        ])
    );
}

#[test]
fn enum_of_documented_variants_is_a_dropdown() {
    let control = control_of(json!({
        "oneOf": [
            { "type": "string", "const": "on_type", "description": "As you type." },
            { "type": "string", "const": "on_save", "description": "On save." }
        ]
    }));
    assert_eq!(
        control,
        Control::Dropdown(vec![
            choice("on_type", "On type"),
            choice("on_save", "On save")
        ])
    );
}

#[test]
fn array_of_enum_is_a_multi_select() {
    let control = control_of(json!({
        "type": "array",
        "items": { "type": "string", "enum": ["left", "right"] }
    }));
    assert_eq!(
        control,
        Control::MultiSelect(vec![choice("left", "Left"), choice("right", "Right")])
    );
}

#[test]
fn string_kinds_pick_path_or_text() {
    assert_eq!(
        control_of(json!({ "type": "string", "x-kind": "folder" })),
        Control::Path { folder: true }
    );
    assert_eq!(
        control_of(json!({ "type": "string", "x-kind": "file" })),
        Control::Path { folder: false }
    );
    assert_eq!(
        control_of(json!({ "type": "string", "x-kind": "command" })),
        Control::Text {
            kind: Some(ValueKind::Command)
        }
    );
    assert_eq!(
        control_of(json!({ "type": "string" })),
        Control::Text { kind: None }
    );
}

#[test]
fn choices_from_is_a_runtime_dropdown() {
    assert_eq!(
        control_of(json!({ "type": "string", "x-choices-from": "themes" })),
        Control::RuntimeDropdown(ChoicesFrom::Themes)
    );
    assert_eq!(
        control_of(json!({
            "type": "array",
            "items": { "type": "string", "x-choices-from": "fonts" }
        })),
        Control::RuntimeDropdown(ChoicesFrom::Fonts)
    );
}

#[test]
fn lists_and_maps_hold_item_rows() {
    let root = schema(json!({
        "tasks": {
            "type": "array",
            "items": {
                "type": "object",
                "properties": { "command": { "type": "string", "x-kind": "command" } }
            }
        },
        "languages": {
            "type": "object",
            "x-choices-from": "languages",
            "additionalProperties": { "type": "integer" }
        },
        "aliases": {
            "type": "object",
            "additionalProperties": { "type": "string" }
        }
    }));
    let all = rows(&root, &json!({}));
    assert_eq!(all.len(), 3);

    let Control::List { item } = &all[0].control else {
        panic!("not a list: {:?}", all[0].control);
    };
    assert_eq!(item.len(), 1);
    assert_eq!(
        item[0].path,
        path(vec![key("tasks"), PathSegment::Item, key("command")])
    );
    assert_eq!(item[0].label, "Command");
    assert_eq!(item[0].default, DefaultShown::Missing);

    let Control::Keyed { keys, value } = &all[1].control else {
        panic!("not keyed: {:?}", all[1].control);
    };
    assert_eq!(*keys, KeySource::Runtime(ChoicesFrom::Languages));
    assert_eq!(
        value[0].path,
        path(vec![key("languages"), PathSegment::AnyKey])
    );
    assert_eq!(value[0].label, "Languages");

    let Control::Keyed { keys, .. } = &all[2].control else {
        panic!("not keyed: {:?}", all[2].control);
    };
    assert_eq!(*keys, KeySource::Free);
}

#[test]
fn option_wrappers_unwrap_to_the_inner_type() {
    let root = json!({
        "type": "object",
        "properties": {
            "size": { "anyOf": [{ "$ref": "#/$defs/Size" }, { "type": "null" }] },
            "name": { "type": ["string", "null"] }
        },
        "$defs": { "Size": { "type": "integer", "minimum": 1 } }
    });
    let all = rows(&root, &json!({}));
    assert_eq!(
        all[0].control,
        Control::Number {
            integer: true,
            min: Some(1.0),
            max: None,
        }
    );
    assert_eq!(all[1].control, Control::Text { kind: None });
}

#[test]
fn recursive_reference_is_unsupported() {
    let root = json!({
        "type": "object",
        "properties": { "tree": { "$ref": "#/$defs/Node" } },
        "$defs": {
            "Node": { "type": "object", "properties": { "child": { "$ref": "#/$defs/Node" } } }
        }
    });
    let row = only_row(&root);
    assert_eq!(row.path, SettingPath::keys(&["tree", "child"]));
    assert_eq!(row.control, Control::Unsupported("recursive".into()));
}

#[test]
fn string_or_object_is_a_variant() {
    let control = control_of(json!({
        "anyOf": [
            { "type": "string" },
            { "type": "object", "additionalProperties": { "type": "boolean" } },
            { "type": "null" }
        ]
    }));
    let Control::Variant(variants) = control else {
        panic!("not a variant: {control:?}");
    };
    let names: Vec<&str> = variants.iter().map(|(c, _)| c.label.as_str()).collect();
    assert_eq!(names, ["string", "object"]);
    assert_eq!(variants[0].1, Control::Text { kind: None });
    assert!(matches!(variants[1].1, Control::Keyed { .. }));
}

#[test]
fn sections_and_labels_are_humanized_unless_given() {
    let root = schema(json!({
        "terminal": {
            "type": "object",
            "properties": {
                "font_size": { "type": "number" },
                "lineHeight": { "type": "number", "x-label": "Line spacing" },
                "shell": {
                    "type": "object",
                    "x-section": "Shell",
                    "properties": { "program": { "type": "string" } }
                }
            }
        },
        "hidden_thing": { "type": "boolean", "x-hidden": "set by another panel" }
    }));
    let all = rows(&root, &json!({}));
    let found: Vec<(String, String, String)> = all
        .iter()
        .map(|row| (row.path.to_string(), row.section.clone(), row.label.clone()))
        .collect();
    let expected = [
        ("terminal.font_size", "Terminal", "Font size"),
        ("terminal.lineHeight", "Terminal", "Line spacing"),
        ("terminal.shell.program", "Shell", "Program"),
    ]
    .map(|(p, s, l)| (p.to_string(), s.to_string(), l.to_string()));
    assert_eq!(found, expected);
}

#[test]
fn defaults_prefer_the_default_file_then_schema_then_follows() {
    let root = schema(json!({
        "a": { "type": "integer", "default": 1 },
        "b": { "type": "integer", "default": 2 },
        "c": { "type": "string", "x-follows": "ui.font" },
        "d": { "type": "string" },
        "e": { "type": "string", "x-follows": "ui.font", "default": "x" }
    }));
    let defaults = json!({ "a": 10, "c": null });
    let shown: Vec<DefaultShown> = rows(&root, &defaults)
        .into_iter()
        .map(|row| row.default)
        .collect();
    assert_eq!(
        shown,
        [
            DefaultShown::Value(json!(10)),
            DefaultShown::Value(json!(2)),
            DefaultShown::Follows(SettingPath::keys(&["ui", "font"])),
            DefaultShown::Missing,
            DefaultShown::Value(json!("x")),
        ]
    );
}

#[test]
fn a_list_of_folder_strings_holds_one_folder_item_row() {
    let root = schema(json!({
        "folders": {
            "type": "array",
            "items": { "type": "string", "x-kind": "folder" }
        }
    }));
    let all = rows(&root, &json!({}));
    assert_eq!(all.len(), 1);

    let Control::List { item } = &all[0].control else {
        panic!("not a list: {:?}", all[0].control);
    };
    assert_eq!(item.len(), 1);
    assert_eq!(item[0].path, path(vec![key("folders"), PathSegment::Item]));
    assert_eq!(item[0].control, Control::Path { folder: true });
}
