//! Checks the text of a user settings file without a running app: JSON syntax, migrations,
//! value types and unknown keys.

use crate::{SettingsJsonSchemaParams, SettingsStore, UserSettingsContent};
use collections::HashMap;
use serde_json::Value;
use settings_json::parse_json_with_comments;
use std::fmt;
use std::sync::OnceLock;

const MAX_SCHEMA_DEPTH: usize = 64;

/// What is wrong with a settings text, and the 1-based line when it is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsTextProblem {
    pub line: Option<usize>,
    pub message: String,
}

impl fmt::Display for SettingsTextProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "line {line}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for SettingsTextProblem {}

/// Checks that `text` is a settings file the app would load without complaint: valid JSON with
/// comments, values of the right types, and no unknown keys. Settings written under old names
/// are accepted, as the app migrates them on load.
pub fn validate_user_settings_text(text: &str) -> Result<(), SettingsTextProblem> {
    if text.trim().is_empty() {
        return Ok(());
    }

    if let Err(error) = serde_json_lenient::from_str::<Value>(text) {
        return Err(SettingsTextProblem {
            line: Some(error.line()),
            message: error.to_string(),
        });
    }

    let migrated = migrator::migrate_settings(text).map_err(|error| SettingsTextProblem {
        line: None,
        message: format!("could not migrate settings: {error}"),
    })?;
    let current = migrated.as_deref().unwrap_or(text);

    if let Err(error) = parse_json_with_comments::<UserSettingsContent>(current) {
        let line = serde_json_lenient::from_str::<UserSettingsContent>(current)
            .err()
            .map(|error| error.line());
        return Err(SettingsTextProblem {
            line,
            message: error.to_string(),
        });
    }

    let value: Value =
        serde_json_lenient::from_str(current).map_err(|error| SettingsTextProblem {
            line: None,
            message: error.to_string(),
        })?;
    if let Verdict::Unknown(path) = check_value(schema(), schema(), &value, "", 0) {
        let last_key = path.rsplit('.').next().unwrap_or(&path);
        let needle = format!("\"{last_key}\"");
        let line = text
            .lines()
            .position(|line| line.contains(&needle))
            .map(|index| index + 1);
        return Err(SettingsTextProblem {
            line,
            message: format!("unknown setting \"{path}\""),
        });
    }
    Ok(())
}

fn schema() -> &'static Value {
    static SCHEMA: OnceLock<Value> = OnceLock::new();
    SCHEMA.get_or_init(|| {
        let no_names: HashMap<&str, &str> = HashMap::default();
        SettingsStore::json_schema(&SettingsJsonSchemaParams {
            language_names: &[],
            font_names: &[],
            theme_names: &[],
            lsp_adapter_names: &[],
            action_names: &[],
            action_documentation: &no_names,
            deprecations: &no_names,
            deprecation_messages: &no_names,
        })
    })
}

enum Verdict {
    Ok,
    /// The dotted path of the first key the schema does not allow.
    Unknown(String),
    /// The schema describes another kind of value, so it says nothing about this one.
    NotApplicable,
}

fn type_matches(type_name: &str, value: &Value) -> bool {
    match type_name {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        _ => true,
    }
}

fn first_unknown(verdicts: impl IntoIterator<Item = Verdict>) -> Verdict {
    let mut unknown = None;
    let mut any_applicable = false;
    for verdict in verdicts {
        match verdict {
            Verdict::Ok => return Verdict::Ok,
            Verdict::Unknown(path) => {
                any_applicable = true;
                unknown.get_or_insert(path);
            }
            Verdict::NotApplicable => {}
        }
    }
    match unknown {
        Some(path) => Verdict::Unknown(path),
        None if any_applicable => Verdict::Ok,
        None => Verdict::NotApplicable,
    }
}

fn join_path(parent: &str, key: &str) -> String {
    if parent.is_empty() {
        key.to_string()
    } else {
        format!("{parent}.{key}")
    }
}

/// Walks `value` against `schema` and reports the first key an object refuses. Anything the
/// walker does not understand is accepted.
fn check_value(root: &Value, schema: &Value, value: &Value, path: &str, depth: usize) -> Verdict {
    let Some(schema) = schema.as_object() else {
        return Verdict::Ok;
    };
    if depth > MAX_SCHEMA_DEPTH {
        return Verdict::Ok;
    }

    let type_ok = match schema.get("type") {
        Some(Value::String(name)) => type_matches(name, value),
        Some(Value::Array(names)) => names
            .iter()
            .filter_map(Value::as_str)
            .any(|name| type_matches(name, value)),
        _ => true,
    };
    if !type_ok {
        return Verdict::NotApplicable;
    }

    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        let target = reference
            .strip_prefix('#')
            .and_then(|pointer| root.pointer(pointer));
        if let Some(target) = target {
            match check_value(root, target, value, path, depth + 1) {
                Verdict::Ok => {}
                other => return other,
            }
        }
    }

    for keyword in ["anyOf", "oneOf", "allOf"] {
        if let Some(Value::Array(branches)) = schema.get(keyword) {
            let verdict = first_unknown(
                branches
                    .iter()
                    .map(|branch| check_value(root, branch, value, path, depth + 1)),
            );
            if let Verdict::Unknown(path) = verdict {
                return Verdict::Unknown(path);
            }
        }
    }

    match value {
        Value::Object(entries) => {
            let properties = schema.get("properties").and_then(Value::as_object);
            let additional = schema.get("additionalProperties");
            let has_patterns = schema.contains_key("patternProperties");
            for (key, child) in entries {
                if depth == 0 && key == "$schema" {
                    // An editor hint naming the schema file, not a setting.
                    continue;
                }
                let child_path = join_path(path, key);
                let child_schema = if let Some(property) = properties.and_then(|p| p.get(key)) {
                    property
                } else if has_patterns {
                    continue;
                } else {
                    match additional {
                        Some(Value::Bool(false)) => return Verdict::Unknown(child_path),
                        Some(additional @ Value::Object(_)) => additional,
                        _ => continue,
                    }
                };
                if let Verdict::Unknown(path) =
                    check_value(root, child_schema, child, &child_path, depth + 1)
                {
                    return Verdict::Unknown(path);
                }
            }
        }
        Value::Array(items) => {
            if let Some(item_schema @ Value::Object(_)) = schema.get("items") {
                for (index, item) in items.iter().enumerate() {
                    let item_path = join_path(path, &index.to_string());
                    if let Verdict::Unknown(path) =
                        check_value(root, item_schema, item, &item_path, depth + 1)
                    {
                        return Verdict::Unknown(path);
                    }
                }
            }
        }
        _ => {}
    }
    Verdict::Ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_comma_names_its_line() {
        let text = "{\n  \"ui_font_size\": 16\n  \"buffer_font_size\": 14\n}\n";
        let problem = validate_user_settings_text(text).unwrap_err();
        assert_eq!(problem.line, Some(3), "{problem}");
    }

    #[test]
    fn misspelled_top_level_key_is_refused() {
        let problem = validate_user_settings_text(r#"{ "ui_font_sise": 16 }"#).unwrap_err();
        assert!(problem.message.contains("ui_font_sise"), "{problem}");
        assert_eq!(problem.message, "unknown setting \"ui_font_sise\"");
    }

    #[test]
    fn unknown_nested_key_is_refused_by_dotted_path() {
        let problem = validate_user_settings_text(r#"{ "tab_bar": { "foo": true } }"#).unwrap_err();
        assert!(problem.message.contains("tab_bar.foo"), "{problem}");
        validate_user_settings_text(r#"{ "tab_bar": { "show": true } }"#).unwrap();
    }

    #[test]
    fn wrong_type_is_refused() {
        let problem = validate_user_settings_text(r#"{ "ui_font_size": "big" }"#).unwrap_err();
        assert!(problem.message.contains("invalid type"), "{problem}");
        assert!(problem.message.contains("big"), "{problem}");
    }

    #[test]
    fn empty_text_is_valid() {
        validate_user_settings_text("").unwrap();
        validate_user_settings_text("  \n\t ").unwrap();
        validate_user_settings_text("{}").unwrap();
    }

    #[test]
    fn shipped_settings_files_are_valid() {
        let initial = include_str!("../../../assets/settings/initial_user_settings.json");
        let default = include_str!("../../../assets/settings/default.json");
        if let Err(problem) = validate_user_settings_text(initial) {
            panic!("initial_user_settings.json: {problem}");
        }
        if let Err(problem) = validate_user_settings_text(default) {
            panic!("default.json: {problem}");
        }
    }

    #[test]
    fn renamed_deprecated_key_is_valid() {
        validate_user_settings_text(r#"{ "show_inline_completions": true }"#).unwrap();
    }
}
