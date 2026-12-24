//! The keys of supervision in the Emacs base keymap: the commands under `C-c f S` beside the keys
//! of unattended runs, with no clash between them or with any other binding.

use gpui::{KeyBinding, KeyContext, Keymap, Keystroke, TestAppContext};
use settings::KeymapFile;

use super::tests::init_keymap_test;

const PROFILES: [[&str; 3]; 2] = [
    [
        "keymaps/default-linux.json",
        "keymaps/linux/emacs.json",
        "keymaps/specific-overrides.json",
    ],
    [
        "keymaps/default-macos.json",
        "keymaps/macos/emacs.json",
        "keymaps/specific-overrides-macos.json",
    ],
];

const SUPERVISION_KEYS: &[(&str, &str)] = &[
    ("ctrl-c f S S", "supervision::Show"),
    ("ctrl-c f S t", "heal::Toggle"),
    ("ctrl-c f S l", "heal::ShowLog"),
    ("ctrl-c f S c", "heal::Promote"),
    ("ctrl-c f S n", "heal::Now"),
    ("ctrl-c f S p", "heal::Pause"),
    ("ctrl-c f S P", "heal::Resume"),
    ("ctrl-c f S a", "watch::Add"),
    ("ctrl-c f S w", "watch::List"),
    ("ctrl-c f S k", "watch::Stop"),
    ("ctrl-c f S m", "watch::WakeMode"),
    ("ctrl-c f S u", "watch::ToggleMute"),
    ("ctrl-c f S r", "workflow::Roll"),
    ("ctrl-c f S M", "roll::MarkSafe"),
    ("ctrl-c f S U", "roll::Apply"),
    ("ctrl-c f S H", "supervision::HandOff"),
    ("ctrl-c f S x", "overrun::Explain"),
    ("ctrl-c f S d", "overrun::Dismiss"),
    ("ctrl-c f S X", "overrun::Status"),
];

/// The keys of unattended runs under the same prefix.
const UNATTENDED_KEYS: &[&str] = &["e", "o", "g", "T", "y", "Y", "i", "b"];

fn load(paths: &[&str], cx: &TestAppContext) -> Vec<KeyBinding> {
    cx.update(|cx| {
        let mut all = Vec::new();
        for path in paths {
            all.extend(
                KeymapFile::load_asset(path, None, cx)
                    .unwrap_or_else(|error| panic!("{path}: {error}")),
            );
        }
        all
    })
}

fn resolve(keymap: &Keymap, input: &str, contexts: &[&str]) -> (Vec<&'static str>, bool) {
    let keys: Vec<Keystroke> = input
        .split(' ')
        .map(|key| Keystroke::parse(key).unwrap())
        .collect();
    let contexts: Vec<KeyContext> = contexts
        .iter()
        .map(|context| KeyContext::parse(context).unwrap())
        .collect();
    let (bindings, pending) = keymap.bindings_for_input(&keys, &contexts);
    (
        bindings
            .iter()
            .map(|binding| binding.action().name())
            .collect(),
        pending,
    )
}

#[gpui::test]
async fn the_supervision_keys_resolve_to_their_actions_and_clash_with_nothing(
    cx: &mut TestAppContext,
) {
    init_keymap_test(cx);
    for paths in PROFILES {
        let bindings = load(&paths, cx);
        let keymap = Keymap::new(bindings.clone());
        for (input, action) in SUPERVISION_KEYS {
            let (names, pending) = resolve(&keymap, input, &["Workspace", "Pane"]);
            assert_eq!(names, [*action], "{}: {input}", paths[1]);
            assert!(!pending, "{}: {input}", paths[1]);
            let last = input.rsplit(' ').next().unwrap();
            assert!(
                !UNATTENDED_KEYS.contains(&last),
                "{}: {input} is taken by unattended runs",
                paths[1]
            );
        }
        // The prefix alone binds nothing, and no key is bound twice under it.
        let (names, pending) = resolve(&keymap, "ctrl-c f S", &["Workspace", "Pane"]);
        assert!(names.is_empty() && pending, "{}: C-c f S", paths[1]);
        let mut seen = std::collections::BTreeSet::new();
        for binding in &bindings {
            let keys: Vec<String> = binding
                .keystrokes()
                .iter()
                .map(|k| k.inner().unparse())
                .collect();
            // An upper-case key unparses as `shift-<letter>`.
            if keys.len() >= 3 && keys[..3] == ["ctrl-c", "f", "shift-s"] {
                assert!(keys.len() > 3, "{}: C-c f S is bound", paths[1]);
                assert!(seen.insert(keys.join(" ")), "{}: {keys:?} twice", paths[1]);
            }
        }
        assert_eq!(
            seen.len(),
            SUPERVISION_KEYS.len() + UNATTENDED_KEYS.len(),
            "{}: {seen:?}",
            paths[1]
        );
    }
}

#[gpui::test]
async fn wait_explain_is_bound_to_c_c_f_s_b_in_both_emacs_profiles(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for paths in PROFILES {
        let keymap = Keymap::new(load(&paths, cx));
        let (names, pending) = resolve(&keymap, "ctrl-c f S b", &["Workspace", "Pane"]);
        assert_eq!(names, ["wait::Explain"], "{}", paths[1]);
        assert!(!pending, "{}", paths[1]);
    }
}
