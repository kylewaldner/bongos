//! Writes the values from `default.json` into the generated settings schema as
//! `default` keywords, so editors that read the schema show the real defaults.
//!
//! Design:
//! - The walk starts at the root `properties` and pairs each property with the
//!   same key in the parsed defaults object. When there is an entry, the
//!   property node gets `"default": <value>` (default.json wins over any
//!   default the Rust schema wrote). A property with no entry is left alone.
//! - Shared definitions (`$defs`) are never modified: two properties can
//!   reference one definition and have different defaults. The `default` goes
//!   on the node that holds the `$ref`, as a sibling of it (draft 2019-09
//!   allows siblings).
//! - When the default is an object, the declared child properties are found by
//!   following `$ref` (into the root `$defs` or `definitions`) and
//!   `allOf`/`anyOf`/`oneOf` branches, so `Option<T>` wrappers work. Each child
//!   that has an entry gets an overlay node, `{ "default": ..., "properties":
//!   { ... } }`, placed in a local `properties` map on the referencing node,
//!   next to its `$ref`. The overlay only carries defaults, so it adds no
//!   constraint beyond the referenced definition, and a consumer walking
//!   root -> property -> child finds the child's default on that path.
//! - Map-like objects (no declared properties) only get the property-level
//!   default; there is nothing to recurse into.

use serde_json::{Map, Value};

const MAX_DEPTH: usize = 16;

/// Sets `default` on the properties of `schema` that have an entry in `defaults`.
pub(crate) fn apply_defaults(schema: &mut Value, defaults: &Value) {
    let Some(defaults) = defaults.as_object() else {
        return;
    };
    let root = schema.clone();
    let Some(properties) = schema
        .get_mut("properties")
        .and_then(|properties| properties.as_object_mut())
    else {
        return;
    };
    for (key, value) in defaults {
        let Some(property) = properties.get_mut(key) else {
            continue;
        };
        let children = overlay_properties(&property.clone(), value, &root, 0);
        merge_overlay(property, &overlay(value, children));
    }
}

fn overlay(value: &Value, children: Map<String, Value>) -> Value {
    let mut node = Map::new();
    node.insert("default".to_string(), value.clone());
    if !children.is_empty() {
        node.insert("properties".to_string(), Value::Object(children));
    }
    Value::Object(node)
}

/// Merges `overlay` into `target`, creating `properties` entries as needed.
fn merge_overlay(target: &mut Value, overlay: &Value) {
    let (Some(target), Some(overlay)) = (target.as_object_mut(), overlay.as_object()) else {
        return;
    };
    if let Some(default) = overlay.get("default") {
        target.insert("default".to_string(), default.clone());
    }
    let Some(children) = overlay
        .get("properties")
        .and_then(|value| value.as_object())
    else {
        return;
    };
    let target_properties = target
        .entry("properties")
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(target_properties) = target_properties.as_object_mut() else {
        return;
    };
    for (key, child) in children {
        let entry = target_properties
            .entry(key.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        merge_overlay(entry, child);
    }
}

fn overlay_properties(
    node: &Value,
    value: &Value,
    root: &Value,
    depth: usize,
) -> Map<String, Value> {
    let mut result = Map::new();
    let Some(value) = value.as_object() else {
        return result;
    };
    if value.is_empty() {
        return result;
    }
    let mut declared = Vec::new();
    declared_properties(node, root, 0, &mut declared);
    if depth >= MAX_DEPTH {
        return result;
    }
    for (key, child_value) in value {
        let Some((_, child_schema)) = declared.iter().find(|(name, _)| name == key) else {
            continue;
        };
        let children = overlay_properties(child_schema, child_value, root, depth + 1);
        result.insert(key.clone(), overlay(child_value, children));
    }
    result
}

/// Collects the declared properties of `node`, following references and
/// `allOf`/`anyOf`/`oneOf` branches. The first declaration of a name wins.
fn declared_properties(node: &Value, root: &Value, depth: usize, out: &mut Vec<(String, Value)>) {
    if depth >= MAX_DEPTH {
        return;
    }
    let Some(object) = node.as_object() else {
        return;
    };
    if let Some(properties) = object.get("properties").and_then(|value| value.as_object()) {
        for (name, schema) in properties {
            if !out.iter().any(|(existing, _)| existing == name) {
                out.push((name.clone(), schema.clone()));
            }
        }
    }
    if let Some(target) = object
        .get("$ref")
        .and_then(|value| value.as_str())
        .and_then(|reference| reference.strip_prefix('#'))
        .and_then(|pointer| root.pointer(pointer))
    {
        declared_properties(target, root, depth + 1, out);
    }
    for keyword in ["allOf", "anyOf", "oneOf"] {
        if let Some(branches) = object.get(keyword).and_then(|value| value.as_array()) {
            for branch in branches {
                declared_properties(branch, root, depth + 1, out);
            }
        }
    }
}
