//! The keys of the buffers model: `C-x k` is `buffer::KillBuffer` wherever the buffer is, the
//! other `C-x` buffer keys resolve, describe-mode has a key in each profile, the binding page is
//! current, and without the Emacs base `C-x k` is not taken over.

use gpui::Keymap;
use settings::BaseKeymap;

use super::keybinding_profile_tests::{EDITOR, TERMINAL, WORKSPACE, first, load_profile, resolve};
use super::tests::init_keymap_test;

const KILL_BUFFER: &str = "buffer::KillBuffer";
const DESCRIBE_MODE: &str = "help::DescribeMode";
/// The contexts of a chat buffer's terminal, as `ChatBufferView` and its terminal view set them.
const CHAT_TERMINAL: [&str; 4] = [
    "Workspace",
    "Pane",
    "ChatBuffer major_mode=chat-mode",
    "Terminal",
];
const WORK_PANEL: [&str; 2] = ["Workspace", "major_mode=work-mode"];
const HELIX_NORMAL: [&str; 3] = [
    "Workspace",
    "Pane",
    "Editor mode=full vim_mode=helix_normal vim_operator=none VimControl",
];

#[gpui::test]
async fn ctrl_x_k_kills_the_buffer_in_file_terminal_chat_and_work(cx: &mut gpui::TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        let keymap = Keymap::new(load_profile(BaseKeymap::Emacs, false, macos, cx));
        for contexts in [
            &EDITOR[..],
            &TERMINAL[..],
            &CHAT_TERMINAL[..],
            &WORK_PANEL[..],
        ] {
            let (names, pending) = resolve(&keymap, "ctrl-x k", contexts);
            assert_eq!(
                names.first(),
                Some(&KILL_BUFFER),
                "macos={macos} {contexts:?}"
            );
            assert!(!pending, "macos={macos} {contexts:?}");
        }
    }
}

#[gpui::test]
async fn the_ctrl_x_buffer_rows_resolve_in_every_context_they_are_bound_in(
    cx: &mut gpui::TestAppContext,
) {
    init_keymap_test(cx);
    let rows: [(&str, &str, &[&[&str]]); 4] = [
        (
            "ctrl-x b",
            "navigation::SwitchBuffer",
            &[&WORKSPACE, &EDITOR, &TERMINAL, &CHAT_TERMINAL, &WORK_PANEL],
        ),
        (
            "ctrl-x ctrl-b",
            "tab_switcher::Toggle",
            &[&WORKSPACE, &EDITOR, &TERMINAL, &CHAT_TERMINAL, &WORK_PANEL],
        ),
        ("ctrl-x k", KILL_BUFFER, &[&WORKSPACE, &EDITOR, &WORK_PANEL]),
        (
            "ctrl-x ctrl-f",
            "navigation::GoToFile",
            &[&WORKSPACE, &EDITOR, &WORK_PANEL],
        ),
    ];
    for macos in [false, true] {
        let keymap = Keymap::new(load_profile(BaseKeymap::Emacs, false, macos, cx));
        for (key, action, all_contexts) in rows {
            for contexts in all_contexts {
                let (names, pending) = resolve(&keymap, key, contexts);
                assert_eq!(
                    names.first(),
                    Some(&action),
                    "macos={macos} {key} {contexts:?}"
                );
                assert!(!pending, "macos={macos} {key} {contexts:?}");
            }
        }
    }
}

#[gpui::test]
async fn describe_mode_has_a_key_in_the_emacs_vscode_and_vim_profiles(
    cx: &mut gpui::TestAppContext,
) {
    init_keymap_test(cx);
    for macos in [false, true] {
        let emacs = Keymap::new(load_profile(BaseKeymap::Emacs, false, macos, cx));
        assert_eq!(
            first(&emacs, "ctrl-h m", &EDITOR),
            Some(DESCRIBE_MODE),
            "macos={macos}"
        );
        let vscode = Keymap::new(load_profile(BaseKeymap::VSCode, false, macos, cx));
        let chord = if macos {
            "cmd-k cmd-h"
        } else {
            "ctrl-k ctrl-h"
        };
        assert_eq!(
            first(&vscode, chord, &EDITOR),
            Some(DESCRIBE_MODE),
            "macos={macos}"
        );
        let vim = Keymap::new(load_profile(BaseKeymap::Vim, true, macos, cx));
        assert_eq!(
            first(&vim, "space h m", &HELIX_NORMAL),
            Some(DESCRIBE_MODE),
            "macos={macos}"
        );
    }
}

#[gpui::test]
async fn the_binding_page_is_current_with_the_buffers_model_keys(cx: &mut gpui::TestAppContext) {
    init_keymap_test(cx);
    let (rendered, checked_in) = super::keybinding_page_tests::rendered_and_checked_in(cx);
    assert!(
        rendered == checked_in,
        "docs/keybindings.md is out of date with the keymaps: rerun the keybindings page test \
         with BONGOS_UPDATE_KEYBINDINGS_PAGE=1 to rewrite it, then commit the file"
    );
}

#[gpui::test]
async fn without_the_emacs_base_the_tab_keeps_its_close_key_and_ctrl_x_k_is_not_kill_buffer(
    cx: &mut gpui::TestAppContext,
) {
    init_keymap_test(cx);
    for macos in [false, true] {
        let keymap = Keymap::new(load_profile(BaseKeymap::VSCode, false, macos, cx));
        let (names, _) = resolve(&keymap, "ctrl-x k", &EDITOR);
        assert!(!names.contains(&KILL_BUFFER), "macos={macos}: {names:?}");
        // The stock key that closes the tab is unchanged.
        let close = if macos { "cmd-w" } else { "ctrl-w" };
        assert_eq!(
            first(&keymap, close, &EDITOR),
            Some("pane::CloseActiveItem"),
            "macos={macos}"
        );
    }
}
