//! The keys of the buffer list: each resolves to its action in the `BufferList` context under
//! every profile, and `g` runs at once instead of waiting as the prefix of vim's `g t`.

use gpui::{Keymap, TestAppContext};
use settings::BaseKeymap;

use super::keybinding_profile_tests::{load_profile, resolve};
use super::tests::init_keymap_test;

const BUFFER_LIST: [&str; 3] = ["Workspace", "Pane", "BufferList"];

const KEYS: &[(&str, &str)] = &[
    ("enter", "buffer_list::Visit"),
    ("o", "buffer_list::VisitOtherWindow"),
    ("d", "buffer_list::MarkKill"),
    ("s", "buffer_list::MarkSave"),
    ("u", "buffer_list::Unmark"),
    ("x", "buffer_list::Execute"),
    ("n", "buffer_list::Next"),
    ("down", "buffer_list::Next"),
    ("p", "buffer_list::Previous"),
    ("up", "buffer_list::Previous"),
    ("tab", "buffer_list::ToggleFold"),
    ("g", "buffer_list::Refresh"),
    (",", "buffer_list::CycleSort"),
    ("f m", "buffer_list::FilterMode"),
    ("f p", "buffer_list::FilterProject"),
    ("f s", "buffer_list::CycleShown"),
    ("F", "buffer_list::ClearFilters"),
];

#[gpui::test]
async fn every_buffer_list_key_resolves_under_every_profile(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        for (base, vim) in [
            (BaseKeymap::Emacs, false),
            (BaseKeymap::Emacs, true),
            (BaseKeymap::VSCode, false),
            (BaseKeymap::VSCode, true),
        ] {
            let keymap = Keymap::new(load_profile(base, vim, macos, cx));
            for (key, action) in KEYS {
                let (names, pending) = resolve(&keymap, key, &BUFFER_LIST);
                let label = format!("macos={macos} {base:?} vim={vim}: {key}");
                assert_eq!(names.first(), Some(action), "{label}");
                // `f` waits for its second key, every other key runs at once.
                assert_eq!(pending, false, "{label}");
            }
            let (_, pending) = resolve(&keymap, "f", &BUFFER_LIST);
            assert!(pending, "macos={macos} {base:?} vim={vim}: f");
        }
    }
}
