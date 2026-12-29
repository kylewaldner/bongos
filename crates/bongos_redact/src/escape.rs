//! The escapes a secret value may stand in: as itself, inside a TOML basic string and inside a
//! JSON string.

/// The forms in which `value` may stand in a decoded string of the record: as itself, escaped
/// inside a TOML basic string (in `run.toml`), and escaped inside a JSON string (in an event).
/// Sorted and without duplicates.
pub fn forms(value: &str) -> Vec<String> {
    let mut forms = vec![value.to_string(), toml_escape(value), json_escape(value)];
    forms.sort();
    forms.dedup();
    forms
}

/// `value` escaped for a TOML basic string, without the quotes.
pub fn toml_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// `value` escaped for a JSON string, without the quotes.
pub fn json_escape(value: &str) -> String {
    let quoted = serde_json::to_string(value).unwrap_or_default();
    quoted
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(&quoted)
        .to_string()
}
