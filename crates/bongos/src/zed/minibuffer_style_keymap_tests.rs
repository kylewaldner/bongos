//! The keys that open the minibuffer: `ctrl-shift-p` on Linux under every keymap profile, and the
//! page keys that only the dialog binds.

use gpui::{Keymap, TestAppContext};
use settings::BaseKeymap;

use super::keybinding_profile_tests::{
    EDITOR, TERMINAL, WORKSPACE, first, load_profile, resolve,
};
use super::tests::init_keymap_test;

const DIALOG_EDITOR: [&str; 5] = [
    "Workspace",
    "Modal",
    "Minibuffer",
    "Picker",
    "Editor mode=full",
];
const STRIP_EDITOR: [&str; 4] = ["Workspace", "Minibuffer", "Picker", "Editor mode=full"];

#[gpui::test]
async fn ctrl_shift_p_opens_the_minibuffer_under_every_profile(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for (base, vim) in [
        (BaseKeymap::Emacs, false),
        (BaseKeymap::Vim, true),
        (BaseKeymap::VSCode, false),
    ] {
        let keymap = Keymap::new(load_profile(base, vim, false, cx));
        for (name, contexts) in [
            ("Workspace", &WORKSPACE[..]),
            ("Editor", &EDITOR[..]),
            ("Terminal", &TERMINAL[..]),
        ] {
            assert_eq!(
                first(&keymap, "ctrl-shift-p", contexts),
                Some("minibuffer::Open"),
                "{base:?} in {name}"
            );
        }
    }
}

#[gpui::test]
async fn the_page_keys_are_bound_in_the_dialog_only(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for (base, vim) in [
        (BaseKeymap::Emacs, false),
        (BaseKeymap::Vim, true),
        (BaseKeymap::VSCode, false),
    ] {
        let keymap = Keymap::new(load_profile(base, vim, false, cx));
        for (key, action) in [
            ("pageup", "minibuffer::PageUp"),
            ("pagedown", "minibuffer::PageDown"),
        ] {
            assert_eq!(
                first(&keymap, key, &DIALOG_EDITOR),
                Some(action),
                "{base:?}: {key}"
            );
            assert_ne!(
                resolve(&keymap, key, &STRIP_EDITOR).0.first().copied(),
                Some(action),
                "{base:?}: {key} is not bound in the strip"
            );
        }
    }
}
