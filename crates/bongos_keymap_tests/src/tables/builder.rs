//! The task builder keys of the Emacs base keymap: the `C-c w` chords, the chat terminal chord
//! and the proposal view keys.

use std::collections::HashSet;

use gpui::{KeyBinding, Keystroke, TestAppContext};
use settings::{BaseKeymap, KeybindSource, KeymapFile, MetaModifier};

use crate::harness::{self, Expect, Load, Platform, Row};

const LINUX_DEFAULT: &str = "keymaps/default-linux.json";
const LINUX_EMACS: &str = "keymaps/linux/emacs.json";
const MACOS_DEFAULT: &str = "keymaps/default-macos.json";
const MACOS_EMACS: &str = "keymaps/macos/emacs.json";

/// The default base, the Emacs base and the overrides every profile loads after its base (the
/// panel keys live there), with the sources the app loads them with.
const LINUX: Load = Load::Files(&[
    (LINUX_DEFAULT, KeybindSource::Default),
    (LINUX_EMACS, KeybindSource::Base),
    ("keymaps/specific-overrides.json", KeybindSource::Default),
]);
const MACOS: Load = Load::Files(&[
    (MACOS_DEFAULT, KeybindSource::Default),
    (MACOS_EMACS, KeybindSource::Base),
    (
        "keymaps/specific-overrides-macos.json",
        KeybindSource::Default,
    ),
]);

/// Every builder chord of the `Workspace` block and the action it runs.
const BUILDER_KEYS: &[(&str, &str)] = &[
    ("ctrl-c w b", "task::Plan"),
    ("ctrl-c w B", "task::Propose"),
    ("ctrl-c w v", "task::ShowProposal"),
    ("ctrl-c w V", "task::EditProposal"),
    ("ctrl-c w A", "task::ApplyProposal"),
    ("ctrl-c w X", "task::RejectProposal"),
];

/// The builder keys under VS Code on Linux, each the leader `ctrl-k b` and the rest of the Emacs
/// chord after `ctrl-c`.
const VSCODE_LINUX_KEYS: &[(&str, &str)] = &[
    ("ctrl-k b w b", "task::Plan"),
    ("ctrl-k b w B", "task::Propose"),
    ("ctrl-k b w v", "task::ShowProposal"),
    ("ctrl-k b w V", "task::EditProposal"),
    ("ctrl-k b w A", "task::ApplyProposal"),
    ("ctrl-k b w X", "task::RejectProposal"),
];

/// The same on macOS, with the leader `cmd-k b`.
const VSCODE_MACOS_KEYS: &[(&str, &str)] = &[
    ("cmd-k b w b", "task::Plan"),
    ("cmd-k b w B", "task::Propose"),
    ("cmd-k b w v", "task::ShowProposal"),
    ("cmd-k b w V", "task::EditProposal"),
    ("cmd-k b w A", "task::ApplyProposal"),
    ("cmd-k b w X", "task::RejectProposal"),
];

/// Commands that stay in the palette with no key.
const UNBOUND: &[&str] = &["task::NewWithoutPlan", "task::ToggleAutoApply"];

/// Every action of the `proposal` namespace: none of them is bound outside the proposal view.
const PROPOSAL_NAMESPACE: &[&str] = &[
    "proposal::Descend",
    "proposal::Up",
    "proposal::DumpView",
    "proposal::DumpPreview",
];

const WORKSPACE: &[&str] = &["Workspace", "Pane"];
const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const CHAT: &[&str] = &[
    "Workspace",
    "Pane",
    "ChatBuffer major_mode=chat-mode",
    "Terminal",
];
const VIEW: &[&str] = &["Workspace", "Pane", "ProposalView"];
const VSCODE_WORKSPACE: &[&str] = &["Workspace"];

const fn vscode(platform: Platform) -> Load {
    Load::Profile {
        base: BaseKeymap::VSCode,
        vim: false,
        platform,
        meta: MetaModifier::Alt,
    }
}

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    let mut first = |load, contexts, keys, action| {
        rows.push(Row {
            load,
            contexts,
            keys,
            expect: Expect::First(action),
        });
    };
    for load in [LINUX, MACOS] {
        for contexts in [WORKSPACE, EDITOR] {
            for &(keys, action) in BUILDER_KEYS {
                first(load, contexts, keys, action);
            }
        }
        // The chat terminal binds propose and keeps its interrupt; the other chat keys are still
        // there.
        first(load, CHAT, "ctrl-c w B", "task::Propose");
        first(load, CHAT, "ctrl-c ctrl-c", "terminal::SendKeystroke");
        first(load, CHAT, "ctrl-c c n", "chat::New");
        first(load, VIEW, "enter", "proposal::Descend");
        first(load, VIEW, "^", "proposal::Up");
    }
    for (platform, keys) in [
        (Platform::Linux, VSCODE_LINUX_KEYS),
        (Platform::MacOs, VSCODE_MACOS_KEYS),
    ] {
        for &(keys, action) in keys {
            first(vscode(platform), VSCODE_WORKSPACE, keys, action);
        }
    }
    for load in [LINUX, MACOS] {
        // Outside the view they do nothing new.
        for keys in ["enter", "^"] {
            rows.push(Row {
                load,
                contexts: WORKSPACE,
                keys,
                expect: Expect::NoneOf(PROPOSAL_NAMESPACE),
            });
        }
    }
    rows
}

/// The bindings of the files, in order, each Emacs base followed by the overrides every profile
/// loads after it.
fn load(paths: &[&str], cx: &TestAppContext) -> Vec<KeyBinding> {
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
                LINUX_EMACS => Some("keymaps/specific-overrides.json"),
                MACOS_EMACS => Some("keymaps/specific-overrides-macos.json"),
                _ => None,
            };
            if let Some(overrides) = overrides {
                all.extend(
                    KeymapFile::load_asset(overrides, None, cx)
                        .unwrap_or_else(|error| panic!("{overrides}: {error}")),
                );
            }
        }
        all
    })
}

fn keys(input: &str) -> Vec<Keystroke> {
    input
        .split(' ')
        .map(|key| Keystroke::parse(key).unwrap())
        .collect()
}

#[gpui::test]
fn every_proposal_action_is_in_the_namespace_list(cx: &mut TestAppContext) {
    harness::init(cx);
    cx.update(|cx| {
        for name in cx.all_action_names() {
            if name.starts_with("proposal::") {
                assert!(
                    PROPOSAL_NAMESPACE.contains(name),
                    "{name} is missing from PROPOSAL_NAMESPACE"
                );
            }
        }
    });
}

#[gpui::test]
fn the_builder_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "builder_keymap_tests", &rows);
    harness::check_census(cx, "builder_keymap_tests", &rows);
}

#[gpui::test]
async fn the_other_builder_commands_stay_unbound(cx: &mut TestAppContext) {
    harness::init(cx);
    for (default, emacs) in [(LINUX_DEFAULT, LINUX_EMACS), (MACOS_DEFAULT, MACOS_EMACS)] {
        let bindings = load(&[default, emacs], cx);
        for binding in &bindings {
            let name = binding.action().name();
            assert!(!UNBOUND.contains(&name), "{emacs}: {name} is bound");
        }
        // Every bound builder action is one of the table, plus the proposal view's two.
        let allowed: HashSet<&str> = BUILDER_KEYS
            .iter()
            .map(|(_, action)| *action)
            .chain(["proposal::Descend", "proposal::Up"])
            .collect();
        for binding in &bindings {
            let name = binding.action().name();
            if name.starts_with("proposal::")
                || ["task::Plan", "task::Propose", "task::ShowProposal"].contains(&name)
                || name.ends_with("Proposal")
            {
                assert!(allowed.contains(name), "{emacs}: {name}");
            }
        }
    }
}

#[gpui::test]
async fn no_builder_chord_is_bound_twice(cx: &mut TestAppContext) {
    harness::init(cx);
    let mut chords: Vec<&str> = BUILDER_KEYS.iter().map(|(chord, _)| *chord).collect();
    chords.extend(["enter", "^"]);
    for (default, emacs) in [(LINUX_DEFAULT, LINUX_EMACS), (MACOS_DEFAULT, MACOS_EMACS)] {
        let bindings = load(&[emacs], cx);
        let mut seen = HashSet::new();
        for binding in &bindings {
            let input: Vec<String> = binding
                .keystrokes()
                .iter()
                .map(|keystroke| keystroke.inner().unparse())
                .collect();
            let context = binding
                .predicate()
                .map(|predicate| predicate.to_string())
                .unwrap_or_default();
            if chords.contains(&input.join(" ").as_str()) {
                assert!(
                    seen.insert((context.clone(), input.clone())),
                    "{emacs} ({default}): {input:?} is bound twice in `{context}`"
                );
            }
        }
    }
}

#[gpui::test]
async fn vscode_binds_the_builder_keys_only_under_its_leader(cx: &mut TestAppContext) {
    harness::init(cx);
    for (macos, leader, table) in [
        (false, "ctrl-k b", VSCODE_LINUX_KEYS),
        (true, "cmd-k b", VSCODE_MACOS_KEYS),
    ] {
        let bindings = cx.update(|cx| {
            settings::profile_key_bindings(
                BaseKeymap::VSCode,
                false,
                macos,
                MetaModifier::Alt,
                cx,
            )
        });
        for (input, action) in BUILDER_KEYS {
            let derived = format!("{leader}{}", input.strip_prefix("ctrl-c").unwrap());
            // The rows of the table ask for exactly these keys.
            assert!(
                table.contains(&(derived.as_str(), *action)),
                "macos={macos}: {derived} is not in the table"
            );
            let expected: Vec<String> = keys(&derived).iter().map(|key| key.unparse()).collect();
            // The builder keys under VS Code are exactly the leader forms of the Emacs keys; the
            // chat terminal's `ctrl-c w B` has no VS Code form.
            let bound: Vec<Vec<String>> = bindings
                .iter()
                .filter(|binding| binding.action().name() == *action)
                .map(|binding| {
                    binding
                        .keystrokes()
                        .iter()
                        .map(|key| key.inner().unparse())
                        .collect()
                })
                .collect();
            assert_eq!(bound, vec![expected], "macos={macos}: {action}");
        }
        assert_eq!(table.len(), BUILDER_KEYS.len());
        for binding in &bindings {
            let name = binding.action().name();
            // The proposal view's panel keys are in the overrides every profile loads.
            if matches!(name, "proposal::Descend" | "proposal::Up") {
                continue;
            }
            assert!(
                !name.starts_with("proposal::") && !UNBOUND.contains(&name),
                "macos={macos}: {name}"
            );
        }
    }
}

#[gpui::test]
async fn the_default_keymap_has_no_builder_keys(cx: &mut TestAppContext) {
    harness::init(cx);
    for default in [LINUX_DEFAULT, MACOS_DEFAULT] {
        let set = [default];
        let bindings = load(&set, cx);
        for binding in &bindings {
            let name = binding.action().name();
            assert!(
                !name.starts_with("proposal::")
                    && !BUILDER_KEYS.iter().any(|(_, action)| *action == name)
                    && !UNBOUND.contains(&name),
                "{set:?}: {name}"
            );
        }
    }
}
