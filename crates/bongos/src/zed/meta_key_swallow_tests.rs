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
