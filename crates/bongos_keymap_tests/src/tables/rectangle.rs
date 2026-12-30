//! The rectangle keys of the Emacs base keymap: `C-x SPC` and the `C-x r` commands resolve to
//! their `emacs::` actions in editors on both platforms, and every rectangle action has a doc
//! comment.

use gpui::TestAppContext;
use settings::KeybindSource;

use crate::harness::{self, Expect, Load, Row};

/// The keymaps in load order, with the sources the app loads them with (`load_default_keymap`).
const LINUX: Load = Load::Files(&[
    ("keymaps/default-linux.json", KeybindSource::Default),
    ("keymaps/linux/emacs.json", KeybindSource::Base),
    ("keymaps/specific-overrides.json", KeybindSource::Default),
]);
const MACOS: Load = Load::Files(&[
    ("keymaps/default-macos.json", KeybindSource::Default),
    ("keymaps/macos/emacs.json", KeybindSource::Base),
    (
        "keymaps/specific-overrides-macos.json",
        KeybindSource::Default,
    ),
]);

/// The rectangle keys of the `Editor` block and the actions they run.
const EDITOR_KEYS: &[(&str, &str)] = &[
    ("ctrl-x space", "emacs::RectangleMarkMode"),
    ("ctrl-x r alt-w", "emacs::CopyRectangleAsKill"),
    ("ctrl-x r k", "emacs::KillRectangle"),
    ("ctrl-x r d", "emacs::DeleteRectangle"),
    ("ctrl-x r o", "emacs::OpenRectangle"),
    ("ctrl-x r c", "emacs::ClearRectangle"),
    ("ctrl-x r t", "emacs::StringRectangle"),
    ("ctrl-x r y", "emacs::YankRectangle"),
    ("ctrl-x r shift-k", "emacs::KeepRectangle"),
];

const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];

/// The source text of the emacs action declarations.
const ACTIONS_SOURCE: &str = include_str!("../../../bongos_emacs/src/actions.rs");

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    for load in [LINUX, MACOS] {
        for &(keys, action) in EDITOR_KEYS {
            rows.push(Row {
                load,
                contexts: EDITOR,
                keys,
                expect: Expect::First(action),
            });
        }
        rows.push(Row {
            load,
            contexts: EDITOR,
            keys: "ctrl-x r",
            expect: Expect::Pending,
        });
        rows.push(Row {
            load,
            contexts: EDITOR,
            keys: "ctrl-y",
            expect: Expect::First("emacs::Yank"),
        });
    }
    rows
}

#[gpui::test]
fn the_rectangle_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "rectangle_keymap_tests", &rows);
    harness::check_census(cx, "rectangle_keymap_tests", &rows);
}

#[test]
fn every_rectangle_action_has_a_doc_comment() {
    for (_, action) in EDITOR_KEYS {
        let name = action.trim_start_matches("emacs::");
        let lines: Vec<&str> = ACTIONS_SOURCE.lines().map(str::trim).collect();
        let declaration = format!("{name},");
        let found = lines.iter().enumerate().any(|(index, line)| {
            *line == declaration && index > 0 && lines[index - 1].starts_with("///")
        });
        assert!(found, "{name} has no doc comment");
    }
}
