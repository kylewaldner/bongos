//! The lanes key table of the Emacs base keymap: every `lanes::` action bound under `C-c f L`,
//! nothing bound on the prefix itself, and no clash with another binding.

use gpui::{KeyBinding, KeyContext, Keymap, Keystroke, TestAppContext};
use settings::KeymapFile;

use super::tests::init_keymap_test;

const LINUX: (&str, &str) = ("keymaps/default-linux.json", "keymaps/linux/emacs.json");
const MACOS: (&str, &str) = ("keymaps/default-macos.json", "keymaps/macos/emacs.json");

const LANES_KEYS: &[(&str, &str)] = &[
    ("ctrl-c f L L", "lanes::Show"),
    ("ctrl-c f L s", "lanes::Start"),
    ("ctrl-c f L S", "lanes::Stop"),
    ("ctrl-c f L p", "lanes::Pause"),
    ("ctrl-c f L c", "lanes::Resume"),
    ("ctrl-c f L d", "lanes::DryRun"),
    ("ctrl-c f L j", "lanes::Pick"),
    ("ctrl-c f L o", "lanes::Adopt"),
    ("ctrl-c f L a", "lanes::AcceptGraph"),
];

/// Commands that stay in the palette with no key.
const UNBOUND: &[&str] = &["task::Run", "lanes::Dump"];

fn load(paths: &[&str], cx: &TestAppContext) -> (Keymap, Vec<KeyBinding>) {
    cx.update(|cx| {
        let mut all = Vec::new();
        for path in paths {
            all.extend(
                KeymapFile::load_asset(path, None, cx)
                    .unwrap_or_else(|error| panic!("{path}: {error}")),
            );
            // The panel keys live in the specific overrides, which every profile loads after
            // its base keymap.
            let overrides = match *path {
                "keymaps/linux/emacs.json" => Some("keymaps/specific-overrides.json"),
                "keymaps/macos/emacs.json" => Some("keymaps/specific-overrides-macos.json"),
                _ => None,
            };
            if let Some(overrides) = overrides {
                all.extend(
                    KeymapFile::load_asset(overrides, None, cx)
                        .unwrap_or_else(|error| panic!("{overrides}: {error}")),
                );
            }
        }
        (Keymap::new(all.clone()), all)
    })
}

fn stack(contexts: &[&str]) -> Vec<KeyContext> {
    contexts
        .iter()
        .map(|context| KeyContext::parse(context).unwrap())
        .collect()
}

fn resolve(keymap: &Keymap, input: &str, contexts: &[&str]) -> (Vec<&'static str>, bool) {
    let keys: Vec<Keystroke> = input
        .split(' ')
        .map(|key| Keystroke::parse(key).unwrap())
        .collect();
    let (bindings, pending) = keymap.bindings_for_input(&keys, &stack(contexts));
    (
        bindings
            .iter()
            .map(|binding| binding.action().name())
            .collect(),
        pending,
    )
}

#[gpui::test]
async fn emacs_binds_every_lanes_key_without_a_clash(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for (default, emacs) in [LINUX, MACOS] {
        let (keymap, bindings) = load(&[default, emacs], cx);
        for (input, action) in LANES_KEYS {
            let (names, pending) = resolve(&keymap, input, &["Workspace", "Pane"]);
            assert_eq!(names, [*action], "{emacs}: {input}");
            assert!(!pending, "{emacs}: {input}");
            // Every longer prefix (a lone `ctrl-c` is a copy key in places) only waits for more keys: nothing is bound on it.
            let keys: Vec<&str> = input.split(' ').collect();
            for length in 2..keys.len() {
                let (names, pending) =
                    resolve(&keymap, &keys[..length].join(" "), &["Workspace", "Pane"]);
                assert!(
                    names.is_empty(),
                    "{emacs}: {} is bound",
                    keys[..length].join(" ")
                );
                assert!(pending, "{emacs}: {}", keys[..length].join(" "));
            }
        }
        for binding in &bindings {
            let name = binding.action().name();
            assert!(!UNBOUND.contains(&name), "{emacs}: {name} is bound");
            if name.starts_with("lanes::") {
                assert!(
                    LANES_KEYS.iter().any(|(_, action)| *action == name),
                    "{emacs}: {name} is bound but not in the table"
                );
            }
        }
    }
}

#[gpui::test]
async fn default_base_has_no_lanes_binding(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for (default, _) in [LINUX, MACOS] {
        let (_, bindings) = load(&[default], cx);
        for binding in &bindings {
            let name = binding.action().name();
            assert!(!name.starts_with("lanes::"), "{default}: {name} is bound");
        }
    }
}

const POOLS_KEYS: &[(&str, &str)] = &[
    ("ctrl-c f L q", "queue::Show"),
    ("ctrl-c f L Q", "queue::Requeue"),
    ("ctrl-c f L t", "trigger::Show"),
    ("ctrl-c f L f", "trigger::Fire"),
    ("ctrl-c f L z", "pool::Release"),
    ("ctrl-c f L h", "hook::Show"),
];

/// The keys of the queue view, which only apply while it has focus.
const QUEUE_VIEW_KEYS: &[(&str, &str)] = &[
    ("enter", "queue::ToggleItem"),
    ("a", "queue::Push"),
    ("Q", "queue::Requeue"),
    ("k", "queue::Close"),
    ("o", "queue::OpenRun"),
    ("g", "queue::Refresh"),
];

/// Commands of pools that stay in the palette with no key of the workspace.
const POOLS_UNBOUND: &[&str] = &["queue::Push", "queue::Close", "pool::Dump"];

fn is_pools_action(name: &str) -> bool {
    ["pool::", "queue::", "trigger::", "hook::"]
        .iter()
        .any(|namespace| name.starts_with(namespace))
}

// Every pools action has its key beside the lanes keys, none clashes with another binding or with
// a key of lanes, and the actions meant for the palette only are not bound in the workspace.
#[gpui::test]
async fn emacs_binds_every_pools_key_without_a_clash(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for (default, emacs) in [LINUX, MACOS] {
        let (keymap, bindings) = load(&[default, emacs], cx);
        for (input, action) in POOLS_KEYS {
            let (names, pending) = resolve(&keymap, input, &["Workspace", "Pane"]);
            assert_eq!(names, [*action], "{emacs}: {input}");
            assert!(!pending, "{emacs}: {input}");
            assert!(
                input.starts_with("ctrl-c f L ")
                    && LANES_KEYS
                        .iter()
                        .all(|(lanes_input, _)| lanes_input != input),
                "{emacs}: {input} is beside the lanes keys and none of them"
            );
        }
        // The lanes keys still mean what they did.
        for (input, action) in LANES_KEYS {
            let (names, _) = resolve(&keymap, input, &["Workspace", "Pane"]);
            assert_eq!(names, [*action], "{emacs}: {input}");
        }
        for (input, action) in QUEUE_VIEW_KEYS {
            let (names, pending) = resolve(&keymap, input, &["Workspace", "Pane", "QueueView"]);
            // A more general binding of the same key (`enter` confirms) stays below the view's.
            assert_eq!(
                names.first(),
                Some(action),
                "{emacs}: {input} in the queue view"
            );
            assert!(!pending, "{emacs}: {input} in the queue view");
        }
        // `z` on a hold in the Lanes view's Pools section is the same action as the workspace key.
        let (names, _) = resolve(
            &keymap,
            "z",
            &["Workspace", "Pane", "LanesView", "LanesPoolsSection"],
        );
        assert_eq!(names, ["pool::Release"], "{emacs}: z in the pools section");
        for binding in &bindings {
            let name = binding.action().name();
            if POOLS_UNBOUND.contains(&name) {
                assert!(
                    binding.predicate().is_some(),
                    "{emacs}: {name} is bound in every context"
                );
            }
            if is_pools_action(name) {
                let known = POOLS_KEYS
                    .iter()
                    .chain(QUEUE_VIEW_KEYS)
                    .any(|(_, action)| *action == name);
                assert!(known, "{emacs}: {name} is bound but not in a table");
            }
        }
    }
}

#[gpui::test]
async fn default_base_has_no_pools_binding(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for (default, _) in [LINUX, MACOS] {
        let (_, bindings) = load(&[default], cx);
        for binding in &bindings {
            let name = binding.action().name();
            assert!(!is_pools_action(name), "{default}: {name} is bound");
        }
    }
}

const GITHUB_KEYS: &[(&str, &str)] = &[
    ("ctrl-c f G r", "github::Requirements"),
    ("ctrl-c f G s", "github::Status"),
    ("ctrl-c f G f", "github::Sync"),
    ("ctrl-c f G u", "github::SetUp"),
    ("ctrl-c f G w", "github::RegenerateWorkflows"),
    ("ctrl-c f G x", "github::Switch"),
    ("ctrl-c f G c", "github::CancelRun"),
    ("ctrl-c f G l", "github::ReleaseTask"),
    ("ctrl-c f G p", "github::ClearPause"),
];

/// The status buffer's own key, bound beside the prefix keys.
const STATUS_KEY: (&str, &str) = ("enter", "github::ActOnStatusLine");

// The github actions have their keys under `C-c f G` and in the status buffer, nothing is bound on
// the prefix, and no other profile base binds them.
#[gpui::test]
async fn emacs_binds_every_github_key_without_a_clash(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for (default, emacs) in [LINUX, MACOS] {
        let (keymap, bindings) = load(&[default, emacs], cx);
        for (input, action) in GITHUB_KEYS {
            let (names, pending) = resolve(&keymap, input, &["Workspace", "Pane"]);
            assert_eq!(names, [*action], "{emacs}: {input}");
            assert!(!pending, "{emacs}: {input}");
            let (names, pending) = resolve(&keymap, "ctrl-c f G", &["Workspace", "Pane"]);
            assert!(names.is_empty() && pending, "{emacs}: ctrl-c f G");
        }
        let github_bindings = bindings
            .iter()
            .filter(|binding| binding.action().name().starts_with("github::"))
            .count();
        assert_eq!(github_bindings, GITHUB_KEYS.len() + 1, "{emacs}");
        let (_, base) = load(&[default], cx);
        assert!(
            base.iter()
                .all(|binding| !binding.action().name().starts_with("github::")),
            "{default}: a github action is bound"
        );
    }
}

// `enter` acts on the line only in the status buffer's key context.
#[gpui::test]
async fn enter_acts_on_the_status_line_only_in_the_status_buffer(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for (default, emacs) in [LINUX, MACOS] {
        let (keymap, _) = load(&[default, emacs], cx);
        let (input, action) = STATUS_KEY;
        let (names, _) = resolve(&keymap, input, &["Workspace", "Editor GithubStatus"]);
        assert_eq!(names.first().copied(), Some(action), "{emacs}");
        let (names, _) = resolve(&keymap, input, &["Workspace", "Editor"]);
        assert!(
            !names.contains(&action),
            "{emacs}: bound outside the buffer"
        );
    }
}
