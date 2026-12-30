//! The project profile key table of the Emacs base keymap: every `project_profile::` action but
//! the debug dump bound under `C-c w p`, `C-c w p n` still creating a project, no clash with the
//! keys of the other Work features, and the keys of the profile views.

use gpui::{KeyBinding, Keymap, TestAppContext};
use settings::{KeybindSource, KeymapFile};

use crate::harness::{self, Expect, Load, Row};

type Files = &'static [(&'static str, KeybindSource)];

/// The default keymap, the Emacs base and the specific overrides every profile loads after it.
const LINUX_FILES: Files = &[
    ("keymaps/default-linux.json", KeybindSource::Default),
    ("keymaps/linux/emacs.json", KeybindSource::Base),
    ("keymaps/specific-overrides.json", KeybindSource::Default),
];
const MACOS_FILES: Files = &[
    ("keymaps/default-macos.json", KeybindSource::Default),
    ("keymaps/macos/emacs.json", KeybindSource::Base),
    (
        "keymaps/specific-overrides-macos.json",
        KeybindSource::Default,
    ),
];
/// The default keymaps alone.
const LINUX_DEFAULT: Files = &[("keymaps/default-linux.json", KeybindSource::Default)];
const MACOS_DEFAULT: Files = &[("keymaps/default-macos.json", KeybindSource::Default)];

const WORKSPACE_PANE: &[&str] = &["Workspace", "Pane"];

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

const STATUS_VIEW: &[&str] = &["Workspace", "ProjectProfileStatus", "Editor mode=full"];
const PROBLEMS_VIEW: &[&str] = &["Workspace", "ProjectProfileProblems", "Editor mode=full"];

fn row(load: Load, contexts: &'static [&'static str], keys: &'static str, expect: Expect) -> Row {
    Row {
        load,
        contexts,
        keys,
        expect,
    }
}

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    for files in [LINUX_FILES, MACOS_FILES] {
        let load = Load::Files(files);
        for &(keys, action) in PROFILE_KEYS {
            rows.push(row(load, WORKSPACE_PANE, keys, Expect::Only(action)));
        }
        // `C-c w p n` is still `project: new`, and the prefix alone waits for the next key.
        rows.push(row(
            load,
            WORKSPACE_PANE,
            "ctrl-c w p n",
            Expect::Only("project::New"),
        ));
        rows.push(row(load, WORKSPACE_PANE, "ctrl-c w p", Expect::Pending));
        rows.push(row(
            load,
            STATUS_VIEW,
            "v",
            Expect::First("project_profile_status::VerifyNow"),
        ));
        rows.push(row(
            load,
            PROBLEMS_VIEW,
            "enter",
            Expect::First("project_profile_problems::OpenProblem"),
        ));
    }
    rows
}

#[gpui::test]
fn the_project_profile_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "project_profile_keymap_tests", &rows);
    harness::check_census(cx, "project_profile_keymap_tests", &rows);
}

fn bindings_of(files: Files, cx: &TestAppContext) -> Vec<KeyBinding> {
    cx.update(|cx| {
        let mut all = Vec::new();
        for &(path, source) in files {
            all.extend(
                KeymapFile::load_asset(path, Some(source), cx)
                    .unwrap_or_else(|error| panic!("{path}: {error}")),
            );
        }
        all
    })
}

/// `input` as a binding spells its keystrokes (`V` is `shift-v`).
fn normal(input: &str) -> String {
    harness::normalize_keys(input)
}

fn sequence(binding: &KeyBinding) -> String {
    binding
        .keystrokes()
        .iter()
        .map(|keystroke| keystroke.inner().unparse())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The prefix `C-c w p` alone is bound to nothing itself and waits for the next key.
#[gpui::test]
fn the_profile_prefix_waits_without_running_anything(cx: &mut TestAppContext) {
    harness::init(cx);
    for files in [LINUX_FILES, MACOS_FILES] {
        let keymap = Keymap::new(bindings_of(files, cx));
        let (names, pending) = harness::resolve(&keymap, "ctrl-c w p", WORKSPACE_PANE);
        assert!(
            names.is_empty() && pending,
            "{}: the prefix is bound",
            files[1].0
        );
    }
}

#[gpui::test]
fn emacs_binds_every_project_profile_key_without_a_clash(cx: &mut TestAppContext) {
    harness::init(cx);
    for files in [LINUX_FILES, MACOS_FILES] {
        let emacs = files[1].0;
        let bindings = bindings_of(files, cx);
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
fn default_base_has_no_project_profile_binding(cx: &mut TestAppContext) {
    harness::init(cx);
    for files in [LINUX_DEFAULT, MACOS_DEFAULT] {
        for binding in &bindings_of(files, cx) {
            let name = binding.action().name();
            assert!(
                !name.starts_with("project_profile"),
                "{}: {name} is bound",
                files[0].0
            );
        }
    }
}
