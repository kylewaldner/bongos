//! The window keys of the Emacs base keymap: the `C-x` keys and `C-c down` resolve to their
//! `window::` actions on both platforms, in the workspace and in editors and terminals (the chat
//! terminal and chat buffers included), and every window action has a doc comment and is listed
//! for the palette.

use gpui::TestAppContext;
use settings::KeybindSource;

use crate::harness::{self, Expect, Load, Row};

/// The keymaps in load order, with the sources the app loads them with.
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

/// The `C-x` window keys and the actions they run.
const CTRL_X_KEYS: &[(&str, &str)] = &[
    ("ctrl-x o", "window::SwitchWindow"),
    ("ctrl-x 1", "window::ToggleDeleteOtherWindows"),
    ("ctrl-x 2", "window::SplitWindowBelow"),
    ("ctrl-x 3", "window::SplitWindowRight"),
    ("ctrl-x 0", "window::DeleteWindow"),
    ("ctrl-x |", "window::SplitWindowHorizontallyInstead"),
    ("ctrl-x _", "window::SplitWindowVerticallyInstead"),
    ("ctrl-x +", "window::BalancePanes"),
    ("ctrl-x \\", "window::SwapPanes"),
    ("ctrl-x alt-o", "window::MoveBufferToPane"),
];

/// The dedication key, which lives on `C-c` and so is tested where `C-c` is a prefix.
const DEDICATION_KEY: (&str, &str) = ("ctrl-c down", "window::ToggleWindowDedication");

const WORKSPACE: &[&str] = &["Workspace"];
const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const TERMINAL: &[&str] = &["Workspace", "Pane", "Terminal"];
const CHAT_TERMINAL: &[&str] = &[
    "Workspace",
    "Pane",
    "ChatBuffer major_mode=chat-mode",
    "Terminal",
];
const CHAT_BUFFER: &[&str] = &["Workspace", "Pane", "ChatBuffer", "Terminal"];

/// The source text of the window action declarations.
const ACTIONS_SOURCE: &str = include_str!("../../../bongos_window/src/actions.rs");

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    for load in [LINUX, MACOS] {
        // The ctrl-x keys in the workspace, editors and terminals, and each window action runs
        // at once (these also hold the old interim rows gone: the first five keys resolve to a
        // `window::` action in editors).
        for contexts in [WORKSPACE, EDITOR, TERMINAL, CHAT_TERMINAL, CHAT_BUFFER] {
            for &(keys, action) in CTRL_X_KEYS {
                rows.push(Row {
                    load,
                    contexts,
                    keys,
                    expect: Expect::First(action),
                });
            }
        }
        for contexts in [WORKSPACE, EDITOR] {
            rows.push(Row {
                load,
                contexts,
                keys: DEDICATION_KEY.0,
                expect: Expect::First(DEDICATION_KEY.1),
            });
        }
    }
    rows
}

#[gpui::test]
fn the_window_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "window_keymap_tests", &rows);
    harness::check_census(cx, "window_keymap_tests", &rows);
}

#[gpui::test]
async fn every_window_action_is_in_the_palette_with_a_doc_comment(cx: &mut TestAppContext) {
    harness::init(cx);
    let actions = CTRL_X_KEYS
        .iter()
        .chain(std::iter::once(&DEDICATION_KEY))
        .map(|(_, action)| *action);
    cx.update(|cx| {
        let names = cx.all_action_names();
        let documentation = cx.action_documentation();
        for action in actions {
            assert!(names.contains(&action), "{action} is not registered");
            assert!(
                documentation
                    .get(action)
                    .is_some_and(|text| !text.trim().is_empty()),
                "{action} has no documentation"
            );
        }
    });
}

#[test]
fn every_window_action_has_a_doc_comment_in_its_source() {
    let lines: Vec<&str> = ACTIONS_SOURCE.lines().map(str::trim).collect();
    for (_, action) in CTRL_X_KEYS.iter().chain(std::iter::once(&DEDICATION_KEY)) {
        let declaration = format!("{},", action.trim_start_matches("window::"));
        let found = lines.iter().enumerate().any(|(index, line)| {
            *line == declaration && index > 0 && lines[index - 1].starts_with("///")
        });
        assert!(found, "{action} has no doc comment");
    }
}
