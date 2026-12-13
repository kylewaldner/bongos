//! The shipped `supervision` defaults hold nothing that belongs to one machine.

use gpui::TestAppContext;
use serde_json::Value;
use settings::SettingsStore;

/// Every string in `value` with the path of keys that leads to it.
fn strings(value: &Value, at: &str, out: &mut Vec<(String, String)>) {
    match value {
        Value::String(text) => out.push((at.to_string(), text.clone())),
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                strings(item, &format!("{at}[{index}]"), out);
            }
        }
        Value::Object(map) => {
            for (key, item) in map {
                out.push((format!("{at}.{key} (key)"), key.clone()));
                strings(item, &format!("{at}.{key}"), out);
            }
        }
        _ => {}
    }
}

fn is_absolute_path(text: &str) -> bool {
    let drive = text.len() >= 3
        && text.as_bytes()[0].is_ascii_alphabetic()
        && text.as_bytes()[1] == b':'
        && matches!(text.as_bytes()[2], b'\\' | b'/');
    text.starts_with('/') || text.starts_with('~') || text.starts_with("\\\\") || drive
}

fn names_a_machine(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "claude-",
        "gpt-",
        "gemini-",
        "localhost",
        "/home/",
        "/users/",
        "/mnt/",
        "/run/media",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// What the shipped defaults hold for a lane name, a drive, a location or a model id.
const MACHINE_KEYS: [&str; 8] = [
    "lanes",
    "lane",
    "drives",
    "locations",
    "hosts",
    "host",
    "model",
    "models",
];

fn machine_lists_are_empty(value: &Value, at: &str) {
    if let Value::Object(map) = value {
        for (key, item) in map {
            let here = format!("{at}.{key}");
            if MACHINE_KEYS.contains(&key.as_str()) {
                let empty = match item {
                    Value::Null => true,
                    Value::Array(items) => items.is_empty(),
                    Value::Object(entries) => entries.is_empty(),
                    Value::String(text) => text.is_empty(),
                    _ => false,
                };
                assert!(empty, "{here} names a machine in the shipped defaults");
            }
            machine_lists_are_empty(item, &here);
        }
    }
}

#[gpui::test]
fn the_shipped_supervision_defaults_name_no_machine(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        let supervision = store
            .raw_default_settings()
            .supervision
            .as_ref()
            .expect("default.json has a supervision section");
        let value = serde_json::to_value(supervision).expect("the section serializes");
        assert!(value.is_object() && !value.as_object().unwrap().is_empty());

        let mut found = Vec::new();
        strings(&value, "supervision", &mut found);
        assert!(!found.is_empty(), "the section holds string values");
        for (at, text) in &found {
            assert!(
                !is_absolute_path(text),
                "{at} is an absolute path: {text:?}"
            );
            assert!(!names_a_machine(text), "{at} names a machine: {text:?}");
            assert!(
                !text.contains('@') && !text.contains(".local") && !text.contains(".lan"),
                "{at} names a user or a host: {text:?}"
            );
        }
        machine_lists_are_empty(&value, "supervision");

        let watch = &value["watch"];
        assert!(
            watch
                .get("samplers")
                .is_none_or(|s| s.as_array().is_some_and(Vec::is_empty)),
            "no sampler is shipped"
        );
        assert!(
            watch.get("disk_floor").is_some_and(Value::is_object),
            "the disk floor is a generic threshold"
        );
    });
}
