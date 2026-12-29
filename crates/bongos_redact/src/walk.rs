//! Walks over the strings of a JSON value, a TOML value or a rendered TOML document, handing each
//! string to a function that returns what it reads instead.

use crate::Keys;
use crate::escape::toml_escape;

/// Replaces every string of `value` (and, with [`Keys::Redact`], every object key) by `f` of it.
/// Numbers, booleans and null stay. The keys of an object are rebuilt into a new map in order,
/// so two keys that collide after `f` leave one entry, holding the later value.
pub fn json_strings(value: &mut serde_json::Value, keys: Keys, f: &dyn Fn(&str) -> String) {
    match value {
        serde_json::Value::String(text) => *text = f(text),
        serde_json::Value::Array(items) => {
            for item in items {
                json_strings(item, keys, f);
            }
        }
        serde_json::Value::Object(fields) => {
            let taken = std::mem::take(fields);
            *fields = taken
                .into_iter()
                .map(|(name, mut item)| {
                    json_strings(&mut item, keys, f);
                    let name = match keys {
                        Keys::Keep => name,
                        Keys::Redact => f(&name),
                    };
                    (name, item)
                })
                .collect();
        }
        _ => {}
    }
}

/// Replaces every string of `value` (and, with [`Keys::Redact`], every table key) by `f` of it.
/// Numbers, booleans and dates stay.
pub fn toml_strings(value: &mut toml::Value, keys: Keys, f: &dyn Fn(&str) -> String) {
    match value {
        toml::Value::String(text) => *text = f(text),
        toml::Value::Array(items) => {
            for item in items {
                toml_strings(item, keys, f);
            }
        }
        toml::Value::Table(table) => {
            let taken = std::mem::take(table);
            *table = taken
                .into_iter()
                .map(|(name, mut item)| {
                    toml_strings(&mut item, keys, f);
                    let name = match keys {
                        Keys::Keep => name,
                        Keys::Redact => f(&name),
                    };
                    (name, item)
                })
                .collect();
        }
        _ => {}
    }
}

/// Replaces every basic string of `document`, a TOML text as [`crate::escape::toml_escape`]
/// writes them (bare keys, numbers, basic strings and comments without quotes), by `f` of it:
/// each string is decoded, passed through `f` and escaped again, so a secret split across an
/// escape is still caught and the text stays valid TOML.
pub fn toml_document_strings(document: &str, f: &dyn Fn(&str) -> String) -> String {
    let mut out = String::with_capacity(document.len());
    let mut chars = document.chars();
    while let Some(c) = chars.next() {
        out.push(c);
        if c != '"' {
            continue;
        }
        let mut value = String::new();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => decode_escape(&mut chars, &mut value),
                c => value.push(c),
            }
        }
        out.push_str(&toml_escape(&f(&value)));
        out.push('"');
    }
    out
}

/// Reads one escape of a TOML basic string (after its backslash) into `value`.
fn decode_escape(chars: &mut std::str::Chars<'_>, value: &mut String) {
    let hex = |chars: &mut std::str::Chars<'_>, digits: usize, value: &mut String| {
        let code: String = chars.take(digits).collect();
        match u32::from_str_radix(&code, 16).ok().and_then(char::from_u32) {
            Some(c) => value.push(c),
            None => value.push(char::REPLACEMENT_CHARACTER),
        }
    };
    match chars.next() {
        Some('b') => value.push('\u{8}'),
        Some('t') => value.push('\t'),
        Some('n') => value.push('\n'),
        Some('f') => value.push('\u{c}'),
        Some('r') => value.push('\r'),
        Some('u') => hex(chars, 4, value),
        Some('U') => hex(chars, 8, value),
        Some(c) => value.push(c),
        None => {}
    }
}
