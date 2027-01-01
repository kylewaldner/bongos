//! The prompts key block of the Emacs base keymap (`Editor && prompts`), and that it never reaches
//! a terminal.

use gpui::{KeyBinding, TestAppContext};
use settings::{KeybindSource, KeymapFile};

use crate::harness::{self, Expect, Load, Row};

type Files = &'static [(&'static str, KeybindSource)];

const LINUX_FILES: Files = &[
    ("keymaps/default-linux.json", KeybindSource::Default),
    ("keymaps/linux/emacs.json", KeybindSource::Base),
];
const MACOS_FILES: Files = &[
    ("keymaps/default-macos.json", KeybindSource::Default),
    ("keymaps/macos/emacs.json", KeybindSource::Base),
];
/// The default keymaps alone.
const LINUX_DEFAULT: Files = &[("keymaps/default-linux.json", KeybindSource::Default)];
const MACOS_DEFAULT: Files = &[("keymaps/default-macos.json", KeybindSource::Default)];

/// Every key sequence of the D12 table and the action it runs.
const PROMPTS_KEYS: &[(&str, &str)] = &[
    ("ctrl-c ctrl-c", "prompts::Send"),
    ("ctrl-c ctrl-r", "prompts::SendRegion"),
    ("ctrl-c ctrl-n", "prompts::New"),
    ("ctrl-c ctrl-p", "prompts::Previous"),
    ("ctrl-c ctrl-f", "prompts::Next"),
    ("ctrl-c ctrl-j", "prompts::NextPending"),
    ("ctrl-c ctrl-w", "prompts::Copy"),
    ("ctrl-c ctrl-u", "prompts::UseFile"),
    ("ctrl-c ctrl-d", "prompts::UseDefault"),
    ("ctrl-c ctrl-a", "prompts::ToggleAutoSubmit"),
];

/// Commands that stay in the palette with no key.
const UNBOUND: &[&str] = &[
    "prompts::SendWithoutMarking",
    "prompts::Open",
    "prompts::Mode",
    "prompts::DumpView",
];

/// The prompts editor's key context is one context: `Editor` with the `prompts` flag set.
const PROMPTS_EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full prompts"];
const PLAIN_EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const CHAT_TERMINAL: &[&str] = &[
    "Workspace",
    "Pane",
    "ChatBuffer major_mode=chat-mode",
    "Terminal",
];
const TERMINAL: &[&str] = &["Workspace", "Pane", "Terminal"];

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

fn rows(cx: &TestAppContext) -> Vec<Row> {
    let mut rows = Vec::new();
    // Every action of the namespace, which no prompts key may run in a terminal.
    let prompts_actions: &'static [&'static str] = Box::leak(
        cx.update(|cx| {
            cx.all_action_names()
                .iter()
                .copied()
                .filter(|name| name.starts_with("prompts::"))
                .collect::<Vec<_>>()
        })
        .into_boxed_slice(),
    );
    for files in [LINUX_FILES, MACOS_FILES] {
        let load = Load::Files(files);
        for contexts in [CHAT_TERMINAL, TERMINAL] {
            for &(keys, _) in PROMPTS_KEYS {
                rows.push(row(load, contexts, keys, Expect::NoneOf(prompts_actions)));
            }
        }
        for &(keys, action) in PROMPTS_KEYS {
            rows.push(row(load, PROMPTS_EDITOR, keys, Expect::First(action)));
        }
        rows.push(row(load, PROMPTS_EDITOR, "ctrl-c", Expect::Pending));
        // The keys do not reach an editor without the mode.
        for &(keys, action) in PROMPTS_KEYS {
            rows.push(row(
                load,
                PLAIN_EDITOR,
                keys,
                Expect::NotFirst(just(action)),
            ));
        }
        // Feature 04's interrupt is untouched.
        rows.push(row(
            load,
            CHAT_TERMINAL,
            "ctrl-c ctrl-c",
            Expect::First("terminal::SendKeystroke"),
        ));
        // The chat keys still work in a prompts editor.
        for (keys, action) in [
            ("ctrl-c c e", "chat::FocusPrompts"),
            ("ctrl-c c n", "chat::New"),
            ("ctrl-c w w", "work::Show"),
        ] {
            rows.push(row(load, PROMPTS_EDITOR, keys, Expect::First(action)));
        }
    }
    // The default keymaps alone have no prompts key.
    for files in [LINUX_DEFAULT, MACOS_DEFAULT] {
        let load = Load::Files(files);
        for &(keys, action) in PROMPTS_KEYS {
            rows.push(row(
                load,
                PROMPTS_EDITOR,
                keys,
                Expect::NotFirst(just(action)),
            ));
        }
    }
    rows
}

#[gpui::test]
fn the_prompts_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows(cx);
    harness::check(cx, "prompts_keymap_tests", &rows);
    harness::check_census(cx, "prompts_keymap_tests", &rows);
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
fn prompts_keys_never_resolve_in_a_terminal(cx: &mut TestAppContext) {
    harness::init(cx);
    for files in [LINUX_FILES, MACOS_FILES] {
        let emacs = files[1].0;
        let keymap = gpui::Keymap::new(bindings_of(files, cx));
        for contexts in [CHAT_TERMINAL, TERMINAL] {
            for (input, _) in PROMPTS_KEYS {
                for name in harness::resolve(&keymap, input, contexts).0 {
                    assert!(
                        !name.starts_with("prompts::"),
                        "{emacs}: {input} in {contexts:?} runs {name}"
                    );
                }
            }
        }
    }
}

/// Risk 7: a later `ctrl-c ctrl-<letter>` binding that matches a prompts editor must sit before
/// the prompts block, or it shadows it. Nothing but the prompts block matches one today.
#[gpui::test]
fn no_other_ctrl_c_chord_matches_a_prompts_editor_after_the_block(cx: &mut TestAppContext) {
    harness::init(cx);
    for files in [LINUX_FILES, MACOS_FILES] {
        let emacs = files[1].0;
        let bindings = bindings_of(files, cx);
        let first_prompts = bindings
            .iter()
            .position(|binding| binding.action().name().starts_with("prompts::"))
            .expect("a prompts binding");
        let prompts_editor = harness::stack(PROMPTS_EDITOR);
        for binding in &bindings[first_prompts..] {
            let keystrokes = binding.keystrokes();
            let ctrl_c_chord = keystrokes.len() == 2
                && keystrokes[0].key() == "c"
                && keystrokes[0].modifiers().control
                && keystrokes[1].modifiers().control;
            let matches = binding
                .predicate()
                .is_none_or(|predicate| predicate.eval(&prompts_editor));
            let name = binding.action().name();
            assert!(
                !(ctrl_c_chord && matches && !name.starts_with("prompts::")),
                "{emacs}: {name} would shadow the prompts keys"
            );
        }
    }
}

#[gpui::test]
fn emacs_leaves_the_other_prompts_commands_unbound(cx: &mut TestAppContext) {
    harness::init(cx);
    for files in [LINUX_FILES, MACOS_FILES] {
        let emacs = files[1].0;
        let bindings = bindings_of(files, cx);
        for binding in &bindings {
            let name = binding.action().name();
            assert!(!UNBOUND.contains(&name), "{emacs}: {name} is bound");
        }
        for (_, action) in PROMPTS_KEYS {
            assert!(
                bindings
                    .iter()
                    .any(|binding| binding.action().name() == *action),
                "{action}"
            );
        }
    }
}

#[gpui::test]
fn default_keymaps_have_no_prompts_bindings(cx: &mut TestAppContext) {
    harness::init(cx);
    for files in [LINUX_DEFAULT, MACOS_DEFAULT] {
        for binding in &bindings_of(files, cx) {
            let name = binding.action().name();
            assert!(!name.starts_with("prompts::"), "{}: {name}", files[0].0);
        }
    }
}
