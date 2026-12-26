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
    ("/", "buffer_list::Narrow"),
    ("q", "buffer_list::Bury"),
];

/// What the focus is in while the narrowing prompt is open: the minibuffer's input, not the list.
const NARROW_PROMPT: [&str; 4] = ["Workspace", "Minibuffer", "Picker", "Editor mode=full"];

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

#[gpui::test]
async fn the_narrowing_prompt_types_the_list_keys_as_text(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        for (base, vim) in [
            (BaseKeymap::Emacs, false),
            (BaseKeymap::Emacs, true),
            (BaseKeymap::VSCode, false),
            (BaseKeymap::VSCode, true),
        ] {
            let keymap = Keymap::new(load_profile(base, vim, macos, cx));
            for key in ["d", "x", "q", "s", "u", "/"] {
                let (names, _) = resolve(&keymap, key, &NARROW_PROMPT);
                let label = format!("macos={macos} {base:?} vim={vim}: {key}");
                assert!(
                    names.iter().all(|name| !name.starts_with("buffer_list::")),
                    "{label}: {names:?}"
                );
            }
        }
    }
}

const EDITOR: [&str; 3] = ["Workspace", "Pane", "Editor mode=full"];
const VIM_NORMAL: [&str; 3] = [
    "Workspace",
    "Pane",
    "Editor mode=full vim_mode=normal vim_operator=none VimControl",
];
const SWITCHER: [&str; 5] = [
    "Workspace",
    "Minibuffer",
    "NavSwitcher",
    "Picker",
    "Editor mode=full",
];

#[gpui::test]
async fn the_list_opens_from_every_profile(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        let keymap = Keymap::new(load_profile(BaseKeymap::Emacs, false, macos, cx));
        for context in [&["Workspace"][..], &EDITOR[..]] {
            let (names, pending) = resolve(&keymap, "ctrl-x ctrl-b", context);
            assert_eq!(names.first().copied(), Some("buffer_list::Open"));
            assert!(!pending);
        }

        let keymap = Keymap::new(load_profile(BaseKeymap::Emacs, true, macos, cx));
        let (names, pending) = resolve(&keymap, "space b l", &VIM_NORMAL);
        assert_eq!(
            names.first().copied(),
            Some("buffer_list::Open"),
            "macos={macos} vim"
        );
        assert!(!pending);

        for vim in [false, true] {
            let keymap = Keymap::new(load_profile(BaseKeymap::VSCode, vim, macos, cx));
            let key = if macos {
                "cmd-k cmd-b"
            } else {
                "ctrl-k ctrl-b"
            };
            for context in [&["Workspace"][..], &EDITOR[..]] {
                let (names, pending) = resolve(&keymap, key, context);
                assert_eq!(
                    names.first().copied(),
                    Some("buffer_list::Open"),
                    "macos={macos} vscode vim={vim}: {key}"
                );
                assert!(!pending);
            }
        }
    }
}

#[gpui::test]
async fn the_switcher_opens_the_list_with_ctrl_c_ctrl_b(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        for (base, vim) in [
            (BaseKeymap::Emacs, false),
            (BaseKeymap::Emacs, true),
            (BaseKeymap::VSCode, false),
            (BaseKeymap::VSCode, true),
        ] {
            let keymap = Keymap::new(load_profile(base, vim, macos, cx));
            let (names, pending) = resolve(&keymap, "ctrl-c ctrl-b", &SWITCHER);
            let label = format!("macos={macos} {base:?} vim={vim}");
            assert_eq!(
                names.first().copied(),
                Some("buffer_list::OpenFromSwitcher"),
                "{label}"
            );
            assert!(!pending, "{label}");
        }
    }
}
