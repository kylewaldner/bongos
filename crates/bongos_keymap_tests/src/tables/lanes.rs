//! The lanes key table of the Emacs base keymap: every `lanes::` action bound under `C-c f L`,
//! nothing bound on the prefix itself, and no clash with another binding. The pools and github
//! keys beside them.

use gpui::{KeyBinding, TestAppContext};
use settings::{KeybindSource, KeymapFile};

use crate::harness::{self, Expect, Load, Row};

type Files = &'static [(&'static str, KeybindSource)];

/// The default keymap, the Emacs base and the specific overrides every profile loads after it,
/// where the panel keys live.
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
const QUEUE_VIEW: &[&str] = &["Workspace", "Pane", "QueueView"];
const POOLS_SECTION: &[&str] = &["Workspace", "Pane", "LanesView", "LanesPoolsSection"];
const GITHUB_STATUS: &[&str] = &["Workspace", "Editor GithubStatus"];
const PLAIN_EDITOR: &[&str] = &["Workspace", "Editor"];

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

fn row(load: Load, contexts: &'static [&'static str], keys: &'static str, expect: Expect) -> Row {
    Row {
        load,
        contexts,
        keys,
        expect,
    }
}

/// A one-element list of actions that lives as long as the program.
fn just(action: &'static str) -> &'static [&'static str] {
    Box::leak(Box::new([action]))
}

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    for files in [LINUX_FILES, MACOS_FILES] {
        let load = Load::Files(files);
        for &(keys, action) in LANES_KEYS {
            rows.push(row(load, WORKSPACE_PANE, keys, Expect::Only(action)));
        }
        // Every longer prefix (a lone `ctrl-c` is a copy key in places) only waits for more keys:
        // nothing is bound on it.
        for prefix in ["ctrl-c f", "ctrl-c f L"] {
            rows.push(row(load, WORKSPACE_PANE, prefix, Expect::PendingAlone));
        }
        for &(keys, action) in POOLS_KEYS {
            rows.push(row(load, WORKSPACE_PANE, keys, Expect::Only(action)));
        }
        for &(keys, action) in QUEUE_VIEW_KEYS {
            // A more general binding of the same key (`enter` confirms) stays below the view's.
            rows.push(row(load, QUEUE_VIEW, keys, Expect::First(action)));
        }
        // `z` on a hold in the Lanes view's Pools section is the same action as the workspace key.
        rows.push(row(load, POOLS_SECTION, "z", Expect::Only("pool::Release")));
        for &(keys, action) in GITHUB_KEYS {
            rows.push(row(load, WORKSPACE_PANE, keys, Expect::Only(action)));
        }
        rows.push(row(
            load,
            WORKSPACE_PANE,
            "ctrl-c f G",
            Expect::PendingAlone,
        ));
        // `enter` acts on the line only in the status buffer's key context.
        let (keys, action) = STATUS_KEY;
        rows.push(row(load, GITHUB_STATUS, keys, Expect::First(action)));
        rows.push(row(load, PLAIN_EDITOR, keys, Expect::NoneOf(just(action))));
    }
    rows
}

#[gpui::test]
fn the_lanes_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "lanes_keymap_tests", &rows);
    harness::check_census(cx, "lanes_keymap_tests", &rows);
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

#[gpui::test]
async fn emacs_binds_no_lanes_action_outside_the_table(cx: &mut TestAppContext) {
    harness::init(cx);
    for files in [LINUX_FILES, MACOS_FILES] {
        let emacs = files[1].0;
        for binding in &bindings_of(files, cx) {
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
    harness::init(cx);
    for files in [LINUX_DEFAULT, MACOS_DEFAULT] {
        for binding in &bindings_of(files, cx) {
            let name = binding.action().name();
            assert!(
                !name.starts_with("lanes::"),
                "{}: {name} is bound",
                files[0].0
            );
        }
    }
}

// Every pools action has its key beside the lanes keys, none clashes with a key of lanes, and the
// actions meant for the palette only are not bound in the workspace.
#[test]
fn the_pools_keys_sit_beside_the_lanes_keys_and_none_is_one_of_them() {
    for (input, _) in POOLS_KEYS {
        assert!(
            input.starts_with("ctrl-c f L ")
                && LANES_KEYS
                    .iter()
                    .all(|(lanes_input, _)| lanes_input != input),
            "{input} is beside the lanes keys and none of them"
        );
    }
}

#[gpui::test]
async fn emacs_binds_no_pools_action_outside_the_tables(cx: &mut TestAppContext) {
    harness::init(cx);
    for files in [LINUX_FILES, MACOS_FILES] {
        let emacs = files[1].0;
        for binding in &bindings_of(files, cx) {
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
    harness::init(cx);
    for files in [LINUX_DEFAULT, MACOS_DEFAULT] {
        for binding in &bindings_of(files, cx) {
            let name = binding.action().name();
            assert!(!is_pools_action(name), "{}: {name} is bound", files[0].0);
        }
    }
}

// The github actions have their keys under `C-c f G` and in the status buffer, and no other
// profile base binds them.
#[gpui::test]
async fn emacs_binds_every_github_action_once_and_the_default_base_none(cx: &mut TestAppContext) {
    harness::init(cx);
    for (files, default) in [(LINUX_FILES, LINUX_DEFAULT), (MACOS_FILES, MACOS_DEFAULT)] {
        let emacs = files[1].0;
        let github_bindings = bindings_of(files, cx)
            .iter()
            .filter(|binding| binding.action().name().starts_with("github::"))
            .count();
        assert_eq!(github_bindings, GITHUB_KEYS.len() + 1, "{emacs}");
        assert!(
            bindings_of(default, cx)
                .iter()
                .all(|binding| !binding.action().name().starts_with("github::")),
            "{}: a github action is bound",
            default[0].0
        );
    }
}
