//! The scratch buffer keys of the Emacs base keymap: `C-x k` is `buffer::KillBuffer` in a scratch
//! editor too, no keymap binds a `KillScratch` action, and the Emacs base has no `C-c s` buffer
//! row. That the binding page is current and that scratch buffers are on by default move verbatim
//! to the app's `buffers_key_window_tests`, which need the key bindings page and the app state.

use gpui::TestAppContext;
use settings::{BaseKeymap, MetaModifier};

use crate::harness::{self, Expect, Load, Platform, Row};

const EMACS: Load = Load::Profile {
    base: BaseKeymap::Emacs,
    vim: false,
    platform: Platform::Both,
    meta: MetaModifier::Alt,
};

const SCRATCH_EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full scratch_buffer"];

/// `C-x k` in a scratch editor is the kill buffer action and does not wait for more keys.
const ROWS: &[Row] = &[Row {
    load: EMACS,
    contexts: SCRATCH_EDITOR,
    keys: "ctrl-x k",
    expect: Expect::First("buffer::KillBuffer"),
}];

#[gpui::test]
fn the_scratch_buffer_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    harness::check(cx, "buffers_keymap_tests", ROWS);
    harness::check_census(cx, "buffers_keymap_tests", ROWS);
}

#[gpui::test]
fn the_scratch_editor_keeps_its_key_context(cx: &mut TestAppContext) {
    harness::init(cx);
    // The key context the scratch editor adds is still there for other bindings.
    assert_eq!(bongos_buffers::registry::KEY_CONTEXT, "scratch_buffer");
}

#[gpui::test]
fn no_keymap_binds_kill_scratch(cx: &mut TestAppContext) {
    harness::init(cx);
    for macos in [false, true] {
        for (base, vim_enabled) in [
            (BaseKeymap::Emacs, false),
            (BaseKeymap::VSCode, false),
            (BaseKeymap::Vim, false),
            (BaseKeymap::Vim, true),
        ] {
            let rows = cx.update(|cx| {
                settings::profile_key_bindings(base, vim_enabled, macos, MetaModifier::Alt, cx)
            });
            assert!(
                rows.iter()
                    .all(|binding| binding.action().name() != "buffer::KillScratch"),
                "{base:?} vim={vim_enabled} macos={macos}"
            );
        }
    }
}

#[gpui::test]
fn emacs_has_no_ctrl_c_s_buffer_row(cx: &mut TestAppContext) {
    harness::init(cx);
    for macos in [false, true] {
        let rows = cx.update(|cx| {
            settings::profile_key_bindings(BaseKeymap::Emacs, false, macos, MetaModifier::Alt, cx)
        });
        assert!(
            rows.iter().all(|binding| {
                let keys = harness::keys_of(binding);
                !(binding.action().name().starts_with("buffer::")
                    && keys.len() >= 2
                    && keys[0] == "ctrl-c"
                    && keys[1] == "s")
            }),
            "macos={macos}: a buffer action is bound under ctrl-c s"
        );
    }
}
