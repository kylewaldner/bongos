//! The project profile key table of the Emacs base keymap: every `project_profile::` action but
//! the debug dump bound under `C-c w p`, `C-c w p n` still creating a project, no clash with the
//! keys of the other Work features, and the keys of the profile views.

use gpui::{KeyBinding, KeyContext, Keymap, Keystroke, TestAppContext};
use settings::KeymapFile;

use super::tests::init_keymap_test;

const LINUX: (&str, &str) = ("keymaps/default-linux.json", "keymaps/linux/emacs.json");
const MACOS: (&str, &str) = ("keymaps/default-macos.json", "keymaps/macos/emacs.json");

const PROFILE_KEYS: &[(&str, &str)] = &[
    ("ctrl-c w p i", "project_profile::Install"),
    ("ctrl-c w p u", "project_profile::Uninstall"),
    ("ctrl-c w p v", "project_profile::Verify"),
    ("ctrl-c w p V", "project_profile::DeepVerify"),
    ("ctrl-c w p s", "project_profile::Show"),
    ("ctrl-c w p c", "project_profile::New"),
    ("ctrl-c w p w", "project_profile::Switch"),
    ("ctrl-c w p d", "project_profile::Validate"),
    ("ctrl-c w p r", "project_profile::ShowChanges"),
    ("ctrl-c w p l", "project_profile::ShowInstalled"),
    ("ctrl-c w p t", "project_profile::Status"),
];

/// The command that stays in the palette with no key.
const UNBOUND: &[&str] = &["project_profile::Dump"];

/// The prefixes of the other features that share the `C-c w` and `C-c f` trees: graph (46),
/// checks (26), builder (28), workflow and lanes (03, 19, 20, 47, 48, 51, 52).
const OTHER_PREFIXES: &[&str] = &[
    "ctrl-c w g",
    "ctrl-c w x",
    "ctrl-c w i",
    "ctrl-c w A",
    "ctrl-c w X",
    "ctrl-c w b",
    "ctrl-c w B",
    "ctrl-c w v",
    "ctrl-c w V",
    "ctrl-c w L",
    "ctrl-c f L",
    "ctrl-c f S",
];

fn load(paths: &[&str], cx: &TestAppContext) -> (Keymap, Vec<KeyBinding>) {
    cx.update(|cx| {
        let mut all = Vec::new();
        for path in paths {
            all.extend(
                KeymapFile::load_asset(path, None, cx)
                    .unwrap_or_else(|error| panic!("{path}: {error}")),
            );
            // The view keys live in the specific overrides, which every profile loads after its
            // base keymap.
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

fn resolve(keymap: &Keymap, input: &str, contexts: &[&str]) -> (Vec<&'static str>, bool) {
    let keys: Vec<Keystroke> = input
        .split(' ')
        .map(|key| Keystroke::parse(key).unwrap())
        .collect();
    let stack: Vec<KeyContext> = contexts
        .iter()
        .map(|context| KeyContext::parse(context).unwrap())
        .collect();
    let (bindings, pending) = keymap.bindings_for_input(&keys, &stack);
    (
        bindings
            .iter()
            .map(|binding| binding.action().name())
            .collect(),
        pending,
    )
}

/// `input` as a binding spells its keystrokes (`V` is `shift-v`).
fn normal(input: &str) -> String {
    input
        .split(' ')
        .map(|key| Keystroke::parse(key).unwrap().unparse())
        .collect::<Vec<_>>()
        .join(" ")
}

fn sequence(binding: &KeyBinding) -> String {
    binding
        .keystrokes()
        .iter()
        .map(|keystroke| keystroke.inner().unparse())
        .collect::<Vec<_>>()
        .join(" ")
}

#[gpui::test]
async fn emacs_binds_every_project_profile_key_without_a_clash(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for (default, emacs) in [LINUX, MACOS] {
        let (keymap, bindings) = load(&[default, emacs], cx);
        for (input, action) in PROFILE_KEYS {
            let (names, pending) = resolve(&keymap, input, &["Workspace", "Pane"]);
            assert_eq!(names, [*action], "{emacs}: {input}");
            assert!(!pending, "{emacs}: {input}");
        }
        // `C-c w p n` is still `project: new`, and the prefix alone waits for the next key.
        let (names, pending) = resolve(&keymap, "ctrl-c w p n", &["Workspace", "Pane"]);
        assert_eq!(names, ["project::New"], "{emacs}");
        assert!(!pending, "{emacs}");
        let (names, pending) = resolve(&keymap, "ctrl-c w p", &["Workspace", "Pane"]);
        assert!(names.is_empty() && pending, "{emacs}: the prefix is bound");

        // Every action of the namespace is in the table or stays unbound.
        for binding in &bindings {
            let name = binding.action().name();
            assert!(!UNBOUND.contains(&name), "{emacs}: {name} is bound");
            if name.starts_with("project_profile::") {
                assert!(
                    PROFILE_KEYS.iter().any(|(_, action)| *action == name),
                    "{emacs}: {name} is bound but not in the table"
                );
            }
            // Nothing else lives under `C-c w p` but `project: new` and the table.
            let keys = sequence(binding);
            if keys.starts_with("ctrl-c w p ") {
                assert!(
                    [
                        "project::New",
                        "project::List",
                        "project::Open",
                        "project::Code",
                        "project::View",
                    ]
                    .contains(&name)
                        || PROFILE_KEYS
                            .iter()
                            .any(|(input, action)| normal(input) == keys && *action == name),
                    "{emacs}: {keys} runs {name}"
                );
            }
        }
        // No key of the table is one of the other features' prefixes or under it.
        for (input, _) in PROFILE_KEYS {
            for prefix in OTHER_PREFIXES {
                assert!(
                    !input.starts_with(prefix),
                    "{emacs}: {input} under {prefix}"
                );
            }
        }
        // Each sequence of the table is bound once.
        for (input, _) in PROFILE_KEYS {
            let count = bindings
                .iter()
                .filter(|binding| sequence(binding) == normal(input))
                .count();
            assert_eq!(count, 1, "{emacs}: {input}");
        }
    }
}

#[gpui::test]
async fn default_base_has_no_project_profile_binding(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for (default, _) in [LINUX, MACOS] {
        let (_, bindings) = load(&[default], cx);
        for binding in &bindings {
            let name = binding.action().name();
            assert!(
                !name.starts_with("project_profile"),
                "{default}: {name} is bound"
            );
        }
    }
}

#[gpui::test]
async fn the_profile_views_bind_their_keys(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for (default, emacs) in [LINUX, MACOS] {
        let (keymap, _) = load(&[default, emacs], cx);
        for (input, contexts, action) in [
            (
                "v",
                ["Workspace", "ProjectProfileStatus", "Editor mode=full"],
                "project_profile_status::VerifyNow",
            ),
            (
                "enter",
                ["Workspace", "ProjectProfileProblems", "Editor mode=full"],
                "project_profile_problems::OpenProblem",
            ),
        ] {
            let (names, _) = resolve(&keymap, input, &contexts);
            assert_eq!(names.first(), Some(&action), "{emacs}: {input}");
        }
    }
}
