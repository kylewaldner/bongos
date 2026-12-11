//! The swallow rule: under Command as Meta on macOS, a Command or Command-Shift chord on a
//! printable key that no Meta row takes, that is not kept and that macOS does not reserve is
//! unbound, so it does nothing instead of running its usual macOS action. Every surface a dropped
//! binding served stays reachable through another key or a menu item. The tests pass `macos`
//! and the meta modifier to the loader explicitly so they run on any platform.

use gpui::{Action, KeyBinding, Keymap, Keystroke, TestAppContext};
use serde_json::Value;
use settings::{BaseKeymap, KeymapFile, KeymapPart, MetaModifier, PartTransform};
use std::collections::HashSet;

use super::keybinding_profile_tests::{EDITOR, PANE_TERMINAL, WORKSPACE, first, stack};
use super::meta_key_keymap_tests::{mac_emacs, rows};
use super::tests::init_keymap_test;

const PICKER: [&str; 3] = ["Workspace", "Picker", "Editor mode=single_line"];
const FILE_FINDER_FIELD: [&str; 4] = [
    "Workspace",
    "FileFinder",
    "Picker",
    "Editor mode=single_line",
];
const TEXT_FINDER_FIELD: [&str; 4] = [
    "Workspace",
    "TextFinder",
    "Picker",
    "Editor mode=single_line",
];

/// A representative focus stack for each context a dropped binding can have. The first stack a
/// binding's context matches is the one its surface is checked in, so the plainer stacks come
/// first.
const STACKS: &[&[&str]] = &[
    &WORKSPACE,
    &["Workspace", "Pane"],
    &EDITOR,
    &["Workspace", "Pane", "Editor mode=full extension=md"],
    &["Workspace", "Pane", "Editor mode=full extension=svg"],
    &PANE_TERMINAL,
    &["Workspace", "Dock", "AgentPanel"],
    &["Workspace", "Dock", "AgentPanel", "AcpThread"],
    &[
        "Workspace",
        "Dock",
        "AgentPanel",
        "AcpThread",
        "Editor mode=full",
    ],
    &[
        "Workspace",
        "Pane",
        "BufferSearchBar",
        "Editor mode=single_line",
    ],
    &["Workspace", "Pane", "ProjectSearchView"],
    &["Workspace", "Pane", "ProjectSearchBar"],
    &["Workspace", "Pane", "KeymapEditor"],
    &["Workspace", "Pane", "ImageViewer"],
    &["Workspace", "Pane", "NotebookEditor"],
    &["Workspace", "Pane", "NotebookEditor", "Editor mode=full"],
    &["SettingsWindow"],
    &PICKER,
    &FILE_FINDER_FIELD,
    &TEXT_FINDER_FIELD,
    &[
        "Workspace",
        "RecentProjects",
        "Picker",
        "Editor mode=single_line",
    ],
    &[
        "Workspace",
        "ToolchainSelector",
        "Picker",
        "Editor mode=single_line",
    ],
];

/// The actions menu of the file and text finders (`Picker > menu`). A binding whose context names
/// `Picker > menu` is also checked there.
const MENU_STACKS: &[&[&str]] = &[
    &["Workspace", "FileFinder", "Picker", "menu"],
    &["Workspace", "TextFinder", "Picker", "menu"],
];

/// The items of the finders' actions menu: reachable by clicking or confirming them there.
const ACTIONS_MENU_ITEMS: &[&str] = &[
    "pane::SplitLeft",
    "pane::SplitRight",
    "pane::SplitUp",
    "pane::SplitDown",
];

/// Actions a finder forwards to another one: reachable where the other one is.
const FORWARDED: &[(&str, &str)] = &[("file_finder::SelectPrevious", "menu::SelectPrevious")];

/// `M-x` counts as an alternative key only for stacks made entirely of these contexts; pickers,
/// finders, menus and other panels need another key or a menu item.
const PALETTE_REACHABLE: &[&str] = &["Workspace", "Pane", "Editor"];

fn command(base: BaseKeymap, macos: bool, meta: MetaModifier) -> Vec<KeymapPart> {
    settings::profile_keymap_for_platform(base, false, macos, meta)
}

fn load(base: BaseKeymap, macos: bool, meta: MetaModifier, cx: &TestAppContext) -> Vec<KeyBinding> {
    cx.update(|cx| super::profile_key_bindings(base, false, macos, meta, cx))
}

fn taken() -> HashSet<String> {
    let mut taken = HashSet::new();
    for part in command(BaseKeymap::Emacs, true, MetaModifier::Command) {
        taken.extend(part.translated_first_keystrokes().unwrap());
    }
    taken
}

fn sections(json: &str) -> Vec<Value> {
    serde_json::from_str(json).unwrap()
}

fn keys(sections: &[Value], index: usize) -> Vec<String> {
    sections[index]["bindings"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

/// Every binding of some sections as `(context, keys, action)`.
fn flat(sections: &[Value]) -> Vec<(String, String, Value)> {
    let mut out = Vec::new();
    for section in sections {
        let context = section
            .get("context")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if let Some(bindings) = section.get("bindings").and_then(Value::as_object) {
            for (keys, action) in bindings {
                out.push((context.to_string(), keys.clone(), action.clone()));
            }
        }
    }
    out
}

/// The `(context, keys, action)` rows the swallow rule drops from the macOS Emacs profile under
/// Command: the parts loaded with and without `drop_swallowed`.
fn swallowed_rows() -> Vec<(String, String, Value)> {
    dropped_rows(false)
}

/// The rows the swallow rule drops and, with `taken`, also the rows a Meta chord takes.
fn dropped_rows(include_taken: bool) -> Vec<(String, String, Value)> {
    let taken = taken();
    let mut dropped = Vec::new();
    for part in command(BaseKeymap::Emacs, true, MetaModifier::Command) {
        let KeymapPart::Asset {
            path, transform, ..
        } = part
        else {
            continue;
        };
        let sections = KeymapFile::asset_sections(path).unwrap();
        let without = match transform {
            PartTransform::DropMetaTaken => settings::drop_taken(&sections, &taken),
            PartTransform::AltToCmdDropTaken => {
                let (_, others) = settings::split_translated(&sections);
                settings::drop_taken(&others, &taken)
            }
            PartTransform::None | PartTransform::AltToCmd => continue,
        };
        let with = flat(&settings::drop_swallowed(&without, &taken));
        let before = if include_taken {
            match transform {
                PartTransform::AltToCmdDropTaken => flat(&settings::split_translated(&sections).1),
                _ => flat(&sections),
            }
        } else {
            flat(&without)
        };
        dropped.extend(before.into_iter().filter(|row| !with.contains(row)));
    }
    dropped
}

fn parse(keystroke: &str) -> (gpui::Modifiers, String) {
    let keystroke = Keystroke::parse(keystroke).unwrap();
    (keystroke.modifiers, keystroke.key)
}

fn menu_actions(cx: &mut TestAppContext) -> Vec<Box<dyn Action>> {
    fn collect(items: &[gpui::MenuItem], out: &mut Vec<Box<dyn Action>>) {
        for item in items {
            match item {
                gpui::MenuItem::Action { action, .. } => out.push(action.boxed_clone()),
                gpui::MenuItem::Submenu(menu) => collect(&menu.items, out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    for menu in cx.update(|cx| super::app_menus(cx)) {
        collect(&menu.items, &mut out);
    }
    out
}

#[test]
fn drop_swallowed_drops_printable_command_chords_only() {
    let input = sections(
        r#"[{ "context": "Workspace", "bindings": {
            "cmd-a": "a",
            "cmd-shift-a": "b",
            "cmd-a x": "c",
            "cmd-space": "d",
            "cmd-shift-space": "e",
            "cmd-h": "f",
            "cmd-`": "g",
            "cmd-enter": "h",
            "cmd-shift-enter": "i",
            "cmd-shift-tab": "j",
            "cmd-left": "k",
            "cmd-backspace": "l",
            "cmd-f1": "m",
            "ctrl-cmd-x": "n",
            "cmd-alt-x": "o",
            "fn-cmd-x": "p",
            "cmd-f": "q",
            "cmd-%": "r",
            "ctrl-x cmd-a": "s"
        } }]"#,
    );
    let taken: HashSet<String> = ["cmd-f".to_string()].into_iter().collect();
    let out = settings::drop_swallowed(&input, &taken);
    assert_eq!(out[0]["context"], "Workspace");
    assert_eq!(
        keys(&out, 0),
        [
            // `cmd-space` is reserved by macOS; `cmd-h` and `` cmd-` `` are kept.
            "cmd-space",
            "cmd-h",
            "cmd-`",
            "cmd-enter",
            "cmd-shift-enter",
            "cmd-shift-tab",
            "cmd-left",
            "cmd-backspace",
            "cmd-f1",
            "ctrl-cmd-x",
            "cmd-alt-x",
            "fn-cmd-x",
            // Taken by a Meta row: `drop_taken` decides, not the swallow rule.
            "cmd-f",
            // Reserved.
            "cmd-%",
            // Only the first keystroke counts.
            "ctrl-x cmd-a",
        ]
    );
    assert_eq!(out[0]["bindings"]["cmd-h"], "f");
    assert_eq!(settings::SWALLOWED_NAMED_KEYS, ["space"]);
    assert_eq!(settings::MACOS_KEPT_COMMAND_CHORDS, ["cmd-h", "cmd-`"]);
}

#[gpui::test]
async fn an_alt_row_onto_a_kept_chord_is_not_translated(cx: &mut TestAppContext) {
    let input = sections(
        r#"[{ "context": "Editor", "bindings": {
            "alt-h": "a",
            "alt-h x": "b",
            "alt-`": "c",
            "alt-f": "d",
            "ctrl-alt-h": "e",
            "ctrl-x alt-h": "f",
            "cmd-h": "g"
        } }]"#,
    );
    let (translated, others) = settings::split_translated(&input);
    assert_eq!(
        keys(&translated, 0),
        ["cmd-f", "ctrl-cmd-h", "ctrl-x cmd-h"]
    );
    assert_eq!(keys(&others, 0), ["cmd-h"]);
    let fixture_taken = settings::taken_first_keystrokes(&translated);
    assert!(!fixture_taken.contains("cmd-h"), "{fixture_taken:?}");
    assert_eq!(
        keys(&settings::alt_to_cmd_sections(&input), 0),
        ["cmd-f", "ctrl-cmd-h", "ctrl-x cmd-h", "cmd-h"]
    );

    // In the profile, Command-h keeps its macOS action and the file finder's split.
    init_keymap_test(cx);
    let keymap = Keymap::new(mac_emacs(MetaModifier::Command, cx));
    assert!(!taken_contains(&taken(), "cmd-h"));
    assert_eq!(first(&keymap, "cmd-h", &WORKSPACE), Some("zed::Hide"));
    assert_eq!(
        first(&keymap, "cmd-h", &FILE_FINDER_FIELD),
        Some("pane::SplitLeft")
    );
}

fn taken_contains(taken: &HashSet<String>, keystroke: &str) -> bool {
    let wanted = parse(keystroke);
    taken.iter().any(|chord| parse(chord) == wanted)
}

/// The keys the enumeration covers: letters, digits, the US punctuation keys, the characters
/// they type with Shift, and `space`.
fn enumerated_keys() -> Vec<String> {
    let mut keys: Vec<String> = ('a'..='z').chain('0'..='9').map(String::from).collect();
    keys.extend("`-=[]\\;',./".chars().map(String::from));
    keys.extend("~!@#$%^&*()_+{}|:\"<>?".chars().map(String::from));
    keys.push("space".to_string());
    keys
}

#[gpui::test]
async fn every_command_chord_is_taken_kept_reserved_or_unbound(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let bindings = mac_emacs(MetaModifier::Command, cx);
    let taken = taken();
    let kept: Vec<_> = settings::MACOS_KEPT_COMMAND_CHORDS
        .iter()
        .map(|chord| parse(chord))
        .collect();
    let reserved: Vec<_> = settings::MACOS_RESERVED_CHORDS
        .iter()
        .map(|entry| parse(entry.chord))
        .collect();
    let mut failures = Vec::new();
    let mut checked = 0;
    let keys = enumerated_keys();
    for key in &keys {
        for chord in [format!("cmd-{key}"), format!("cmd-shift-{key}")] {
            let wanted = parse(&chord);
            checked += 1;
            if taken_contains(&taken, &chord)
                || kept.contains(&wanted)
                || reserved.contains(&wanted)
            {
                continue;
            }
            let bound: Vec<String> = bindings
                .iter()
                .filter(|binding| {
                    let keystroke = binding.keystrokes()[0].inner();
                    (keystroke.modifiers, keystroke.key.clone()) == wanted
                })
                .map(|binding| format!("{:?}", rows(std::slice::from_ref(binding))[0]))
                .collect();
            if !bound.is_empty() {
                failures.push(format!("{chord}: {bound:?}"));
            }
        }
    }
    assert_eq!(checked, 2 * keys.len());
    assert!(keys.len() > 60, "only {} keys", keys.len());
    assert!(
        failures.is_empty(),
        "Command chords still bound under Command as Meta:\n{}",
        failures.join("\n")
    );
}

#[gpui::test]
async fn every_swallowed_surface_stays_reachable(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let keymap = Keymap::new(mac_emacs(MetaModifier::Command, cx));
    let menus = menu_actions(cx);
    let dropped = swallowed_rows();
    // Rows a Meta chord takes leave this set for `drop_taken`, so it shrinks as Meta rows are added.
    assert!(dropped.len() > 40, "only {} rows dropped", dropped.len());
    // The examples of the design: each is bound only on its swallowed chord.
    for (context, keys, action) in [
        (
            "Picker > Editor",
            "cmd-shift-a",
            "picker::ToggleActionsMenu",
        ),
        (
            "FileFinder || (FileFinder > Picker > Editor) || (FileFinder > Picker > menu)",
            "cmd-shift-p",
            "file_finder::SelectPrevious",
        ),
    ] {
        assert!(
            dropped.contains(&(context.into(), keys.into(), Value::from(action))),
            "{keys} {action}"
        );
    }
    let (failures, checked_in_menu) = unreachable(dropped, &keymap, &menus, cx);
    assert!(
        checked_in_menu > 0,
        "no binding was checked in a menu stack"
    );
    assert!(
        failures.is_empty(),
        "dropped and unreachable under Command as Meta:\n{}",
        failures.join("\n")
    );
}

/// The Command chords the sentence, expression, mark, dabbrev, go-back, newline, indent and
/// other-window Meta rows take.
const TAKEN_BY_SENTENCE_AND_SEXP_ROWS: &[&str] = &[
    "cmd-a",
    "cmd-e",
    "cmd-k",
    "cmd-j",
    "cmd-@",
    "cmd-\\",
    "cmd-/",
    "cmd-,",
    "ctrl-cmd-f",
    "ctrl-cmd-b",
    "ctrl-cmd-j",
    "ctrl-cmd-@",
    "ctrl-cmd-\\",
    "ctrl-cmd-v",
    "ctrl-cmd-shift-v",
];

#[gpui::test]
async fn every_surface_the_sentence_and_sexp_rows_take_stays_reachable(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let keymap = Keymap::new(mac_emacs(MetaModifier::Command, cx));
    let menus = menu_actions(cx);
    let chords: Vec<_> = TAKEN_BY_SENTENCE_AND_SEXP_ROWS
        .iter()
        .map(|chord| parse(chord))
        .collect();
    let dropped: Vec<_> = dropped_rows(true)
        .into_iter()
        .filter(|(_, keys, _)| chords.contains(&parse(keys.split(' ').next().unwrap())))
        .collect();
    // Select all, settings, the bottom dock, comments and full screen among them.
    assert!(dropped.len() > 10, "only {} rows taken", dropped.len());
    let (failures, _) = unreachable(dropped, &keymap, &menus, cx);
    assert!(
        failures.is_empty(),
        "taken or dropped and unreachable under Command as Meta:\n{}",
        failures.join("\n")
    );
}

/// The dropped rows whose action no key, menu item or `M-x` reaches in the stack their context
/// is checked in, and how many rows were also checked in a finder's actions menu.
fn unreachable(
    dropped: Vec<(String, String, Value)>,
    keymap: &Keymap,
    menus: &[Box<dyn Action>],
    cx: &mut TestAppContext,
) -> (Vec<String>, usize) {
    let mut failures = Vec::new();
    let mut checked_in_menu = 0;
    for (context, keys, action) in dropped {
        let (name, data) = match &action {
            Value::Null => continue,
            Value::String(name) => (name.clone(), None),
            Value::Array(items) => (
                items[0].as_str().unwrap().to_string(),
                items.get(1).cloned(),
            ),
            other => panic!("{other:?}"),
        };
        let action = cx
            .update(|cx| cx.build_action(&name, data))
            .unwrap_or_else(|error| panic!("{name}: {error:?}"));
        let predicate = (!context.is_empty())
            .then(|| gpui::KeyBindingContextPredicate::parse(&context).unwrap());
        // As the keymap does, a context matches a stack when it matches one of its prefixes.
        let Some(contexts) = STACKS.iter().find(|contexts| {
            let contexts = stack(contexts);
            predicate.as_ref().is_none_or(|predicate| {
                (1..=contexts.len()).any(|depth| predicate.eval(&contexts[..depth]))
            })
        }) else {
            failures.push(format!(
                "no stack in STACKS matches `{context}` ({keys} {name})"
            ));
            continue;
        };
        let by_menu = menus.iter().any(|item| item.partial_eq(action.as_ref()));
        let by_key = by_key_in(&keymap, action.as_ref(), contexts);
        let by_palette = contexts.iter().all(|context| {
            PALETTE_REACHABLE
                .iter()
                .any(|name| context.split(' ').next() == Some(*name))
        }) && first(&keymap, "cmd-x", contexts) == Some("command_palette::Toggle");
        if !(by_menu || by_key || by_palette) {
            failures.push(format!("`{context}` {keys} {name} in {contexts:?}"));
        }
        // A binding that also names the finders' actions menu must stay reachable there.
        if context.contains("Picker > menu") {
            for contexts in MENU_STACKS.iter().filter(|contexts| {
                let contexts = stack(contexts);
                predicate
                    .as_ref()
                    .is_some_and(|predicate| predicate.eval(&contexts))
            }) {
                checked_in_menu += 1;
                let forwarded =
                    FORWARDED
                        .iter()
                        .filter(|(from, _)| *from == name)
                        .any(|(_, to)| {
                            let to = cx.update(|cx| cx.build_action(to, None)).unwrap();
                            by_key_in(&keymap, to.as_ref(), contexts)
                        });
                if !(ACTIONS_MENU_ITEMS.contains(&name.as_str())
                    || by_key_in(&keymap, action.as_ref(), contexts)
                    || forwarded)
                {
                    failures.push(format!("`{context}` {keys} {name} in {contexts:?}"));
                }
            }
        }
    }
    (failures, checked_in_menu)
}

/// Whether some key bound to `action` resolves to it first in the stack `contexts`.
fn by_key_in(keymap: &Keymap, action: &dyn Action, contexts: &[&str]) -> bool {
    keymap.bindings_for_action(action).any(|binding| {
        let (resolved, _) = keymap.bindings_for_input(
            &binding
                .keystrokes()
                .iter()
                .map(|keystroke| keystroke.inner().clone())
                .collect::<Vec<_>>(),
            &stack(contexts),
        );
        resolved
            .first()
            .is_some_and(|winner| winner.action().partial_eq(action))
    })
}

#[gpui::test]
async fn command_a_is_meta_a_and_c_x_h_selects_all(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let keymap = Keymap::new(mac_emacs(MetaModifier::Command, cx));
    // Command-A is M-a (backward-sentence) in editors and inert in a picker; select all is
    // unbound from it everywhere.
    for contexts in [&WORKSPACE[..], &PANE_TERMINAL[..]] {
        assert_eq!(first(&keymap, "cmd-a", contexts), None, "{contexts:?}");
    }
    assert_eq!(
        first(&keymap, "cmd-a", &EDITOR),
        Some("emacs::BackwardSentence")
    );
    assert_eq!(first(&keymap, "cmd-a", &PICKER), Some("emacs::Ignore"));
    assert_eq!(
        first(&keymap, "ctrl-x h", &EDITOR),
        Some("editor::SelectAll")
    );
    let option = Keymap::new(mac_emacs(MetaModifier::Alt, cx));
    assert_eq!(first(&option, "cmd-a", &EDITOR), Some("editor::SelectAll"));
}

#[gpui::test]
async fn option_linux_vscode_and_vim_are_untouched(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for (base, macos, meta) in [
        (BaseKeymap::Emacs, true, MetaModifier::Alt),
        (BaseKeymap::Emacs, false, MetaModifier::Alt),
        (BaseKeymap::Emacs, false, MetaModifier::Command),
        (BaseKeymap::VSCode, true, MetaModifier::Command),
        (BaseKeymap::VSCode, true, MetaModifier::Alt),
        (BaseKeymap::VSCode, false, MetaModifier::Alt),
        (BaseKeymap::Vim, true, MetaModifier::Command),
        (BaseKeymap::Vim, false, MetaModifier::Alt),
    ] {
        let parts = command(base, macos, meta);
        // No part is transformed, so the swallow rule never runs there.
        for part in &parts {
            if let KeymapPart::Asset { transform, .. } = part {
                assert_eq!(*transform, PartTransform::None, "{base:?} {macos} {meta:?}");
            }
        }
        let untransformed: Vec<KeyBinding> = cx.update(|cx| {
            parts
                .iter()
                .flat_map(|part| part.load(cx).unwrap())
                .collect()
        });
        assert_eq!(
            rows(&load(base, macos, meta, cx)),
            rows(&untransformed),
            "{base:?} macos={macos} {meta:?}"
        );
    }
    // The Command chords the rule unbinds under Command still work under Option and in VS Code
    // and Vim.
    for (base, meta) in [
        (BaseKeymap::Emacs, MetaModifier::Alt),
        (BaseKeymap::VSCode, MetaModifier::Command),
        (BaseKeymap::Vim, MetaModifier::Command),
    ] {
        let keymap = Keymap::new(load(base, true, meta, cx));
        assert_eq!(
            first(&keymap, "cmd-shift-p", &WORKSPACE),
            Some("command_palette::Toggle"),
            "{base:?}"
        );
        assert_eq!(
            first(&keymap, "cmd-,", &WORKSPACE),
            Some("zed::OpenSettings"),
            "{base:?}"
        );
        assert_eq!(
            first(&keymap, "cmd-shift-a", &PICKER),
            Some("picker::ToggleActionsMenu"),
            "{base:?}"
        );
    }
}

/// The Emacs keys added for surfaces the swallow rule leaves keyless, as `(keys, action)`.
const COMMAND_META_KEYS: &[(&str, &str)] = &[
    ("ctrl-c a", "picker::ToggleActionsMenu"),
    ("ctrl-c a", "recent_projects::ToggleActionsMenu"),
    ("ctrl-c n", "toolchain::AddToolchain"),
    ("ctrl-c ,", "settings_editor::OpenCurrentFile"),
    ("ctrl-c p", "file_finder::SelectPrevious"),
    ("ctrl-c j", "pane::SplitDown"),
    ("ctrl-c k", "pane::SplitUp"),
];

#[gpui::test]
async fn swallow_rule_keys_exist_only_under_command_as_meta(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    const PICKER_LIST: [&str; 3] = ["Workspace", "Picker", "menu"];
    const FILE_FINDER_MENU: [&str; 4] = ["Workspace", "FileFinder", "Picker", "menu"];
    let has_key = |bindings: &[KeyBinding], keys: &str, action: &str| {
        rows(bindings)
            .iter()
            .any(|(_, bound, name)| bound == keys && name == action)
    };

    // Elsewhere none of the keys is bound, and `ctrl-c` keeps what it did before them.
    for (base, macos, meta) in [
        (BaseKeymap::Emacs, true, MetaModifier::Alt),
        (BaseKeymap::Emacs, false, MetaModifier::Alt),
        (BaseKeymap::Emacs, false, MetaModifier::Command),
        (BaseKeymap::VSCode, true, MetaModifier::Command),
        (BaseKeymap::VSCode, true, MetaModifier::Alt),
        (BaseKeymap::Vim, true, MetaModifier::Command),
        (BaseKeymap::Vim, true, MetaModifier::Alt),
    ] {
        let bindings = load(base, macos, meta, cx);
        for (keys, action) in COMMAND_META_KEYS {
            assert!(
                !has_key(&bindings, keys, action),
                "{keys} {action} under {base:?} macos={macos} {meta:?}"
            );
        }
        let keymap = Keymap::new(bindings);
        if base == BaseKeymap::Emacs {
            assert_eq!(
                first(&keymap, "ctrl-c a", &PICKER),
                Some("emacs::CopyFromAbove"),
                "{base:?} macos={macos} {meta:?}"
            );
        } else {
            // In VS Code and Vim `ctrl-c` cancels a picker at once, without waiting for a key.
            for contexts in [
                &PICKER[..],
                &FILE_FINDER_FIELD[..],
                &TEXT_FINDER_FIELD[..],
                &PICKER_LIST[..],
            ] {
                assert_eq!(
                    super::keybinding_profile_tests::resolve(&keymap, "ctrl-c", contexts),
                    (vec!["menu::Cancel"], false),
                    "{base:?} {meta:?} {contexts:?}"
                );
            }
        }
    }

    // Under Command as Meta they resolve, and `ctrl-c` still cancels a menu at once.
    let bindings = mac_emacs(MetaModifier::Command, cx);
    for (keys, action) in COMMAND_META_KEYS {
        assert!(has_key(&bindings, keys, action), "{keys} {action}");
    }
    let keymap = Keymap::new(bindings);
    assert_eq!(
        first(&keymap, "ctrl-c a", &PICKER),
        Some("picker::ToggleActionsMenu")
    );
    assert_eq!(
        first(&keymap, "ctrl-c j", &FILE_FINDER_FIELD),
        Some("pane::SplitDown")
    );
    assert_eq!(
        first(&keymap, "ctrl-c k", &TEXT_FINDER_FIELD),
        Some("pane::SplitUp")
    );
    assert_eq!(
        first(&keymap, "ctrl-c a", &EDITOR),
        Some("emacs::CopyFromAbove")
    );
    const SETTINGS_MENU: [&str; 2] = ["SettingsWindow", "menu"];
    const SURFACE_MENUS: [[&str; 2]; 6] = [
        ["AcpThread", "menu"],
        ["ProjectSearchBar", "menu"],
        ["ProjectSearchView", "menu"],
        ["ImageViewer", "menu"],
        ["NotebookEditor", "menu"],
        ["KeymapEditor", "menu"],
    ];
    for contexts in [&PICKER_LIST[..], &FILE_FINDER_MENU[..], &SETTINGS_MENU[..]]
        .into_iter()
        .chain(SURFACE_MENUS.iter().map(|c| &c[..]))
    {
        let (actions, pending) =
            super::keybinding_profile_tests::resolve(&keymap, "ctrl-c", contexts);
        assert_eq!(actions.first(), Some(&"menu::Cancel"), "{contexts:?}");
        assert!(!pending, "{contexts:?}");
    }
    // In the plain settings window `ctrl-c ,` still resolves.
    assert_eq!(
        first(&keymap, "ctrl-c ,", &["SettingsWindow"]),
        Some("settings_editor::OpenCurrentFile")
    );
}

/// What the app menu shows for the item running `action`, resolved against the loaded keymap.
fn menu_shortcut_for(
    action: &str,
    meta: MetaModifier,
    cx: &mut TestAppContext,
) -> gpui::MenuShortcut {
    let action = menu_actions(cx)
        .into_iter()
        .find(|item| item.name() == action)
        .unwrap_or_else(|| panic!("no menu item runs {action}"));
    let keymap = Keymap::new(mac_emacs(meta, cx));
    gpui::menu_shortcut(
        keymap.bindings_for_action(action.as_ref()),
        gpui::default_menu_context(),
    )
}

#[gpui::test]
async fn settings_and_open_show_command_keys_only_under_option(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for (action, key) in [("zed::OpenSettings", ","), ("workspace::Open", "o")] {
        match menu_shortcut_for(action, MetaModifier::Command, cx) {
            gpui::MenuShortcut::Key(keystroke) => {
                assert!(!keystroke.modifiers.platform, "{action}: {keystroke:?}")
            }
            gpui::MenuShortcut::Hint(_) | gpui::MenuShortcut::None => {}
        }
        match menu_shortcut_for(action, MetaModifier::Alt, cx) {
            gpui::MenuShortcut::Key(keystroke) => {
                assert!(keystroke.modifiers.platform, "{action}");
                assert!(!keystroke.modifiers.shift, "{action}");
                assert_eq!(keystroke.key, key, "{action}");
            }
            other => panic!("{action}: {other:?}"),
        }
    }
}

#[gpui::test]
async fn emacs_keys_for_quit_close_yank_and_find_file_resolve(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let keymap = Keymap::new(mac_emacs(MetaModifier::Command, cx));
    assert_eq!(
        first(&keymap, "ctrl-x ctrl-c", &EDITOR),
        Some("bongos::Quit")
    );
    assert_eq!(
        first(&keymap, "ctrl-x 0", &EDITOR),
        Some("window::DeleteWindow")
    );
    assert_eq!(first(&keymap, "ctrl-y", &EDITOR), Some("emacs::Yank"));
    assert_eq!(
        first(&keymap, "ctrl-x ctrl-f", &EDITOR),
        Some("navigation::GoToFile")
    );
}
