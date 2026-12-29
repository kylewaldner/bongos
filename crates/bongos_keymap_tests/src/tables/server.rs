//! The server and window keys of the Emacs base keymap: the `C-x 5` window keys, `C-x C-c`,
//! `C-x k` and the wait-buffer keys resolve on both platforms, the old actions no longer answer
//! those keys, prompts mode keeps its `C-c C-c`, and every action has a doc comment and is
//! registered for the palette and Settings > Keymap.

use gpui::TestAppContext;
use settings::{BaseKeymap, MetaModifier};

use crate::harness::{self, Expect, Load, Platform, Row};

const EMACS: Load = Load::Profile {
    base: BaseKeymap::Emacs,
    vim: false,
    platform: Platform::Both,
    meta: MetaModifier::Alt,
};

const WORKSPACE: &[&str] = &["Workspace"];
const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const WAIT_EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full wait_buffer"];
const PROMPTS_EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full prompts"];

/// The keys bound in `Workspace`, and so in every editor, with the action each runs.
const SERVER_KEYS: &[(&str, &str)] = &[
    ("ctrl-x 5 2", "window::New"),
    ("ctrl-x 5 0", "window::Close"),
    ("ctrl-x 5 1", "window::CloseOthers"),
    ("ctrl-x 5 o", "window::Other"),
    ("ctrl-x 5 l", "window::List"),
    ("ctrl-x ctrl-c", "bongos::Quit"),
    ("ctrl-x k", "buffer::KillBuffer"),
];

/// The keys only a waited buffer binds.
const WAIT_KEYS: &[(&str, &str)] = &[
    ("ctrl-c ctrl-c", "buffer::Finish"),
    ("ctrl-c ctrl-k", "buffer::Abort"),
];

/// The action of each of `WAIT_KEYS`, which an ordinary editor does not run.
const WAIT_ONLY: &[&[&str]] = &[&["buffer::Finish"], &["buffer::Abort"]];

/// What the keys answered before the server actions took them over.
const OLD_ACTIONS: &[&str] = &[
    "zed::Quit",
    "workspace::CloseWindow",
    "workspace::NewWindow",
    "pane::CloseActiveItem",
];

fn row(contexts: &'static [&'static str], keys: &'static str, expect: Expect) -> Row {
    Row {
        load: EMACS,
        contexts,
        keys,
        expect,
    }
}

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    for &(keys, action) in SERVER_KEYS {
        for contexts in [WORKSPACE, EDITOR, WAIT_EDITOR] {
            rows.push(row(contexts, keys, Expect::First(action)));
            rows.push(row(contexts, keys, Expect::NoneOf(OLD_ACTIONS)));
        }
    }
    for (&(keys, action), not_in_editor) in WAIT_KEYS.iter().zip(WAIT_ONLY) {
        rows.push(row(WAIT_EDITOR, keys, Expect::First(action)));
        rows.push(row(EDITOR, keys, Expect::NoneOf(not_in_editor)));
    }
    rows.push(row(
        PROMPTS_EDITOR,
        "ctrl-c ctrl-c",
        Expect::First("prompts::Send"),
    ));
    rows.push(row(
        PROMPTS_EDITOR,
        "ctrl-c ctrl-c",
        Expect::NoneOf(&["buffer::Finish"]),
    ));
    rows
}

#[gpui::test]
fn the_server_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "server_keymap_tests", &rows);
    harness::check_census(cx, "server_keymap_tests", &rows);
}

#[gpui::test]
async fn every_server_action_is_in_the_palette_with_a_doc_comment(cx: &mut TestAppContext) {
    harness::init(cx);
    let actions = SERVER_KEYS
        .iter()
        .chain(WAIT_KEYS)
        .map(|(_, action)| *action)
        .chain(["bongos::ToggleStartAtLogin"]);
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
