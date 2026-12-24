//! The server and window keys of the Emacs base keymap: the `C-x 5` window keys, `C-x C-c`,
//! `C-x k` and the wait-buffer keys resolve on both platforms, the old actions no longer answer
//! those keys, prompts mode keeps its `C-c C-c`, and every action has a doc comment and is
//! registered for the palette and Settings > Keymap.

use gpui::{Keymap, TestAppContext};
use settings::BaseKeymap;

use super::keybinding_profile_tests::{
    EDITOR, PROMPTS_EDITOR, WORKSPACE, first, load_profile, resolve,
};
use super::tests::init_keymap_test;

const WAIT_EDITOR: [&str; 3] = ["Workspace", "Pane", "Editor mode=full wait_buffer"];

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

/// What the keys answered before the server actions took them over.
const OLD_ACTIONS: &[&str] = &[
    "zed::Quit",
    "workspace::CloseWindow",
    "workspace::NewWindow",
    "pane::CloseActiveItem",
];

#[gpui::test]
async fn the_server_keys_resolve_in_workspace_and_editor(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        let keymap = Keymap::new(load_profile(BaseKeymap::Emacs, false, macos, cx));
        for (key, action) in SERVER_KEYS {
            for contexts in [&WORKSPACE[..], &EDITOR[..], &WAIT_EDITOR[..]] {
                let (names, pending) = resolve(&keymap, key, contexts);
                assert_eq!(
                    names.first(),
                    Some(action),
                    "macos={macos} {key} {contexts:?}"
                );
                assert!(!pending, "macos={macos} {key}");
                for old in OLD_ACTIONS {
                    assert!(!names.contains(old), "macos={macos} {key} still runs {old}");
                }
            }
        }
    }
}

#[gpui::test]
async fn the_wait_buffer_keys_resolve_only_in_a_waited_buffer(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        let keymap = Keymap::new(load_profile(BaseKeymap::Emacs, false, macos, cx));
        for (key, action) in WAIT_KEYS {
            assert_eq!(
                first(&keymap, key, &WAIT_EDITOR),
                Some(*action),
                "macos={macos} {key}"
            );
            let (names, _) = resolve(&keymap, key, &EDITOR);
            assert!(!names.contains(action), "macos={macos} {key}: {names:?}");
        }
    }
}

#[gpui::test]
async fn prompts_mode_keeps_its_ctrl_c_ctrl_c(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        let keymap = Keymap::new(load_profile(BaseKeymap::Emacs, false, macos, cx));
        assert_eq!(
            first(&keymap, "ctrl-c ctrl-c", &PROMPTS_EDITOR),
            Some("prompts::Send"),
            "macos={macos}"
        );
        let (names, _) = resolve(&keymap, "ctrl-c ctrl-c", &PROMPTS_EDITOR);
        assert!(
            !names.contains(&"buffer::Finish"),
            "macos={macos}: {names:?}"
        );
    }
}

#[gpui::test]
async fn every_server_action_is_in_the_palette_with_a_doc_comment(cx: &mut TestAppContext) {
    init_keymap_test(cx);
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
