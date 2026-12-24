use crate::schema_defaults::apply_defaults;
use crate::{SettingsJsonSchemaParams, SettingsStore};
use collections::HashMap;
use serde_json::{Value, json};

fn real_schema() -> Value {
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

#[test]
fn schema_defaults_base_keymap() {
    let schema = real_schema();
    assert_eq!(
        schema.pointer("/properties/base_keymap/default"),
        Some(&json!("Emacs"))
    );
}

#[test]
fn schema_defaults_nested_work_enabled() {
    let schema = real_schema();
    assert_eq!(
        schema.pointer("/properties/work/properties/enabled/default"),
        Some(&json!(true))
    );
}

#[test]
fn schema_defaults_minibuffer_enabled_for() {
    let schema = real_schema();
    let default = schema
        .pointer("/properties/minibuffer/properties/enabled_for/default")
        .and_then(|value| value.as_array())
        .expect("enabled_for default is an array");
    assert!(default.contains(&json!("command_palette")));
}

#[test]
fn schema_defaults_shared_def_not_mutated() {
    let mut schema = json!({
        "type": "object",
        "properties": {
            "a": { "$ref": "#/$defs/Panel" },
            "b": { "anyOf": [{ "$ref": "#/$defs/Panel" }, { "type": "null" }] }
        },
        "$defs": {
            "Panel": {
                "type": "object",
                "properties": { "dock": { "type": "string" } }
            }
        }
    });
    let defaults = json!({ "a": { "dock": "left" }, "b": { "dock": "right" } });
    apply_defaults(&mut schema, &defaults);

    assert_eq!(
        schema.pointer("/properties/a/default"),
        Some(&json!({ "dock": "left" }))
    );
    assert_eq!(
        schema.pointer("/properties/a/$ref"),
        Some(&json!("#/$defs/Panel"))
    );
    assert_eq!(
        schema.pointer("/properties/a/properties/dock/default"),
        Some(&json!("left"))
    );
    assert_eq!(
        schema.pointer("/properties/b/properties/dock/default"),
        Some(&json!("right"))
    );
    assert_eq!(schema.pointer("/$defs/Panel/default"), None);
    assert_eq!(schema.pointer("/$defs/Panel/properties/dock/default"), None);
}

#[test]
fn schema_defaults_keeps_rust_default_without_entry() {
    let mut schema = json!({
        "type": "object",
        "properties": {
            "kept": { "type": "integer", "default": 7 },
            "replaced": { "type": "integer", "default": 1 }
        }
    });
    apply_defaults(&mut schema, &json!({ "replaced": 2 }));
    assert_eq!(schema.pointer("/properties/kept/default"), Some(&json!(7)));
    assert_eq!(
        schema.pointer("/properties/replaced/default"),
        Some(&json!(2))
    );
}
