//! The swallow rule: under Command as Meta on macOS, a Command or Command-Shift chord on a
//! printable key that no Meta row takes, that is not kept and that macOS does not reserve is
//! unbound, so it does nothing instead of running its usual macOS action. Every surface a dropped
//! binding served stays reachable through another key or a menu item.

use serde_json::Value;
use std::collections::HashSet;

fn sections(json: &str) -> Vec<Value> {
    serde_json::from_str(json).unwrap()
}

fn keys(sections: &[Value], index: usize) -> Vec<String> {
    sections[index]["bindings"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

#[test]
fn drop_swallowed_drops_printable_command_chords_only() {
    let input = sections(
        r#"[{ "context": "Workspace", "bindings": {
            "cmd-a": "a",
            "cmd-shift-a": "b",
            "cmd-a x": "c",
            "cmd-space": "d",
            "cmd-shift-space": "e",
            "cmd-h": "f",
            "cmd-`": "g",
            "cmd-enter": "h",
            "cmd-shift-enter": "i",
            "cmd-shift-tab": "j",
            "cmd-left": "k",
            "cmd-backspace": "l",
            "cmd-f1": "m",
            "ctrl-cmd-x": "n",
            "cmd-alt-x": "o",
            "fn-cmd-x": "p",
            "cmd-f": "q",
            "cmd-%": "r",
            "ctrl-x cmd-a": "s"
        } }]"#,
    );
    let taken: HashSet<String> = ["cmd-f".to_string()].into_iter().collect();
    let out = settings::drop_swallowed(&input, &taken);
    assert_eq!(out[0]["context"], "Workspace");
    assert_eq!(
        keys(&out, 0),
        [
            // `cmd-space` is reserved by macOS; `cmd-h` and `` cmd-` `` are kept.
            "cmd-space",
            "cmd-h",
            "cmd-`",
            "cmd-enter",
            "cmd-shift-enter",
            "cmd-shift-tab",
            "cmd-left",
            "cmd-backspace",
            "cmd-f1",
            "ctrl-cmd-x",
            "cmd-alt-x",
            "fn-cmd-x",
            // Taken by a Meta row: `drop_taken` decides, not the swallow rule.
            "cmd-f",
            // Reserved.
            "cmd-%",
            // Only the first keystroke counts.
            "ctrl-x cmd-a",
        ]
    );
    assert_eq!(out[0]["bindings"]["cmd-h"], "f");
    assert_eq!(settings::SWALLOWED_NAMED_KEYS, ["space"]);
    assert_eq!(settings::MACOS_KEPT_COMMAND_CHORDS, ["cmd-h", "cmd-`"]);
}

fn flat_dump(sections: &[Value]) -> Vec<(String, String, Value)> {
    let mut out = Vec::new();
    for section in sections {
        let context = section.get("context").and_then(Value::as_str).unwrap_or_default().to_string();
        if let Some(bindings) = section.get("bindings").and_then(Value::as_object) {
            for (keys, action) in bindings {
                out.push((context.clone(), keys.clone(), action.clone()));
            }
        }
    }
    out
}

#[test]
fn dump_swallowed() {
    use settings::{BaseKeymap, KeymapFile, KeymapPart, MetaModifier, PartTransform};
    let parts = settings::profile_keymap_for_platform(BaseKeymap::Emacs, false, true, MetaModifier::Command);
    let mut taken = HashSet::new();
    for part in &parts {
        taken.extend(part.translated_first_keystrokes().unwrap());
    }
    let mut out = String::new();
    for part in parts {
        let KeymapPart::Asset { path, transform, .. } = part else { continue; };
        let before = match transform {
            PartTransform::DropMetaTaken => settings::drop_taken(&KeymapFile::asset_sections(path).unwrap(), &taken),
            PartTransform::AltToCmdDropTaken => {
                let (_, others) = settings::split_translated(&KeymapFile::asset_sections(path).unwrap());
                settings::drop_taken(&others, &taken)
            }
            _ => continue,
        };
        let after = flat_dump(&settings::drop_swallowed(&before, &taken));
        for row in flat_dump(&before) {
            if !after.contains(&row) {
                out.push_str(&format!("DROPPED {path} | {} | {} | {}\n", row.0, row.1, row.2));
            }
        }
    }
    std::fs::write(std::env::var("SWALLOW_DUMP").unwrap(), out).unwrap();
}
