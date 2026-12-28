//! The keys of the runners view resolve to its actions in every profile.

use gpui::{Keymap, TestAppContext};
use settings::BaseKeymap;

use super::keybinding_profile_tests::{first, load_profile};
use super::tests::init_keymap_test;

const RUNNERS_KEYS: &[(&str, &str)] = &[
    ("n", "runners::NextRow"),
    ("p", "runners::PreviousRow"),
    ("N", "runners::NextGroup"),
    ("P", "runners::PreviousGroup"),
    ("alt-n", "runners::NextGroup"),
    ("alt-p", "runners::PreviousGroup"),
    ("<", "runners::FirstRow"),
    (">", "runners::LastRow"),
    ("tab", "runners::ToggleGroup"),
    ("shift-tab", "runners::CycleGroups"),
    ("+", "runners::ZoomIn"),
    ("-", "runners::ZoomOut"),
    ("[", "runners::ScrollBack"),
    ("]", "runners::ScrollForward"),
    (".", "runners::FollowNow"),
    ("q", "runners::Bury"),
    ("enter", "runners::OpenRun"),
    ("t", "runners::JumpToTask"),
    ("b", "runners::OpenInBrowser"),
    ("k", "runners::CancelRun"),
    ("g", "runners::Refresh"),
];

#[gpui::test]
async fn runners_view_keys_resolve_in_every_profile(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        for (base, vim) in [
            (BaseKeymap::Emacs, false),
            (BaseKeymap::VSCode, false),
            (BaseKeymap::Vim, true),
        ] {
            let keymap = Keymap::new(load_profile(base, vim, macos, cx));
            let editor = if vim {
                "Editor mode=full vim_mode=normal"
            } else {
                "Editor mode=full"
            };
            let view = ["Workspace", "Pane", "RunnersView", editor];
            for (input, action) in RUNNERS_KEYS {
                assert_eq!(
                    first(&keymap, input, &view),
                    Some(*action),
                    "{base:?} macos={macos}: {input}"
                );
            }
            // Outside the view they bind nothing of the view.
            for (input, action) in RUNNERS_KEYS {
                let outside = ["Workspace", "Pane", editor];
                assert_ne!(
                    first(&keymap, input, &outside),
                    Some(*action),
                    "{base:?} macos={macos}: {input}"
                );
            }
        }
    }
}
