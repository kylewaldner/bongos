//! The keys of Avy jump in the Emacs base keymap: `alt-;` (avy-goto-char-timer), `ctrl-;`
//! (avy-goto-word-1) and `ctrl-alt-;` (avy-goto-line) in full editors on both platforms, and
//! nowhere else: not in terminals, not in small editors such as the minibuffer's.

use gpui::TestAppContext;
use settings::{BaseKeymap, MetaModifier};

use crate::harness::{self, Expect, Load, Platform, Row};

const EMACS: Load = Load::Profile {
    base: BaseKeymap::Emacs,
    vim: false,
    platform: Platform::Both,
    meta: MetaModifier::Alt,
};

const KEYS: [(&str, &str); 3] = [
    ("alt-;", "avy::GotoCharTimer"),
    ("ctrl-;", "avy::GotoWord1"),
    ("ctrl-alt-;", "avy::GotoLine"),
];

/// Every `avy::` action.
const AVY_ACTIONS: &[&str] = &["avy::GotoCharTimer", "avy::GotoWord1", "avy::GotoLine"];

const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const TERMINAL: &[&str] = &["Workspace", "Pane", "Terminal"];

/// Editors that are not in the full mode, which never get the keys.
const SMALL_EDITORS: [&[&str]; 3] = [
    // The minibuffer.
    &[
        "Workspace",
        "Minibuffer",
        "Picker",
        "Editor mode=single_line",
    ],
    // A picker query.
    &["Workspace", "Modal", "Picker", "Editor mode=single_line"],
    // An auto-height editor.
    &[
        "Workspace",
        "Pane",
        "BufferSearchBar",
        "Editor mode=auto_height",
    ],
];

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    for (keys, action) in KEYS {
        rows.push(Row {
            load: EMACS,
            contexts: EDITOR,
            keys,
            expect: Expect::First(action),
        });
        for contexts in [TERMINAL].into_iter().chain(SMALL_EDITORS) {
            rows.push(Row {
                load: EMACS,
                contexts,
                keys,
                expect: Expect::NotFirst(AVY_ACTIONS),
            });
        }
    }
    rows.push(Row {
        load: EMACS,
        contexts: EDITOR,
        keys: "ctrl-c",
        expect: Expect::NotFirst(&["avy::GotoCharTimer"]),
    });
    rows
}

#[gpui::test]
fn the_avy_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "avy_keymap_tests", &rows);
    harness::check_census(cx, "avy_keymap_tests", &rows);
    for (input, _) in KEYS {
        assert!(!input.contains("ctrl-c"), "{input}");
    }
}
