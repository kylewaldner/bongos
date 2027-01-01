//! The Chats key table of the Emacs base keymap (`C-c c`), the `ChatBuffer > Terminal` block that
//! keeps it working in chat terminals, and the `ChatList` letters.

use gpui::{KeyBinding, Keymap, TestAppContext};
use settings::{KeybindSource, KeymapFile};

use crate::harness::{self, Expect, Load, Row};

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
/// The default bases alone.
const LINUX_DEFAULT_ONLY: Load = Load::Files(&[(LINUX_DEFAULT, KeybindSource::Default)]);
const MACOS_DEFAULT_ONLY: Load = Load::Files(&[(MACOS_DEFAULT, KeybindSource::Default)]);

/// Every key sequence of the D21 table and the action it runs.
const CHAT_KEYS: &[(&str, &str)] = &[
    ("ctrl-c c n", "chat::New"),
    ("ctrl-c c P", "chat::ShowList"),
    ("ctrl-c c o", "chat::Open"),
    ("ctrl-c c ]", "chat::Next"),
    ("ctrl-c c [", "chat::Previous"),
    ("ctrl-c c k", "chat::Close"),
    ("ctrl-c c a", "chat::Archive"),
    ("ctrl-c c u", "chat::Restore"),
    ("ctrl-c c l", "chat::ShowArchive"),
    ("ctrl-c c r", "chat::Rename"),
    ("ctrl-c c F", "chat::Fork"),
    ("ctrl-c c f", "chat::ForkToTask"),
    ("ctrl-c c p", "chat::TogglePromptEditor"),
    ("ctrl-c c t", "chat::FocusTerminal"),
    ("ctrl-c c e", "chat::FocusPrompts"),
    ("ctrl-c c v", "chat::ShowArtifacts"),
];

/// The single keys of the chat list and the action each runs.
const LIST_KEYS: &[(&str, &[&str])] = &[
    ("/", &["chat::Filter"]),
    ("t", &["chat::ToggleAllTasks"]),
    ("f", &["chat::ForkToTask"]),
    ("r", &["chat::Rename"]),
    ("a", &["chat::Archive"]),
    ("u", &["chat::Restore"]),
];

/// Commands that stay in the palette with no key.
const UNBOUND: &[&str] = &[
    "chat::NewWithOptions",
    "chat::NewPlan",
    "chat::NewImplement",
    "chat::NewReview",
    "chat::NewThinking",
    "chat::NewFree",
    "chat::OpenAny",
    "chat::Delete",
    "chat::ForkToTaskAs",
    "chat::EditSessionType",
    "chat::SendRegion",
    "chat::DumpView",
];

const WORKSPACE: &[&str] = &["Workspace", "Pane"];
const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const CHAT_TERMINAL: &[&str] = &[
    "Workspace",
    "Pane",
    "ChatBuffer major_mode=chat-mode",
    "Terminal",
];
const CHAT_LIST: &[&str] = &["Workspace", "Pane", "ChatList"];
const TERMINAL: &[&str] = &["Workspace", "Pane", "Terminal"];

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    let mut add = |load, contexts, keys, expect| {
        rows.push(Row {
            load,
            contexts,
            keys,
            expect,
        });
    };
    for load in [LINUX, MACOS] {
        // Every chat key in a workspace, the chat terminal and the chat list.
        for &(keys, action) in CHAT_KEYS {
            for contexts in [WORKSPACE, CHAT_TERMINAL, CHAT_LIST] {
                add(load, contexts, keys, Expect::First(action));
            }
        }
        for keys in ["ctrl-c", "ctrl-c c"] {
            add(load, WORKSPACE, keys, Expect::Pending);
        }
        add(load, CHAT_TERMINAL, "ctrl-c c", Expect::Pending);
        // The Editor sits under the Workspace, and the keys work there too.
        add(load, EDITOR, "ctrl-c c n", Expect::First("chat::New"));

        // The chat terminal sends the interrupt on ctrl-c ctrl-c; a lone ctrl-c waits for a second
        // key, with the exact binding as the fallback.
        add(
            load,
            CHAT_TERMINAL,
            "ctrl-c ctrl-c",
            Expect::First("terminal::SendKeystroke"),
        );
        add(
            load,
            CHAT_TERMINAL,
            "ctrl-c",
            Expect::FirstAndPending("terminal::SendKeystroke"),
        );

        // A plain terminal is unchanged, and ctrl-c ctrl-c is not an interrupt binding of its own
        // there.
        add(
            load,
            TERMINAL,
            "ctrl-c",
            Expect::First("terminal::SendKeystroke"),
        );
        add(load, TERMINAL, "ctrl-c ctrl-c", Expect::Unbound);

        // The list letters work only in the chat list: not in the chat session, the terminal inside
        // it, or the workspace.
        for &(keys, actions) in LIST_KEYS {
            add(load, CHAT_LIST, keys, Expect::First(actions[0]));
            for contexts in [CHAT_TERMINAL, WORKSPACE] {
                add(load, contexts, keys, Expect::NotFirst(actions));
            }
        }

        // The keys of the old panel rows resolve in chat and terminal buffers.
        for (keys, action) in [
            ("ctrl-c w B", "task::Propose"),
            ("ctrl-c ctrl-c", "terminal::SendKeystroke"),
            ("ctrl-g", "terminal::SendKeystroke"),
        ] {
            add(load, CHAT_TERMINAL, keys, Expect::First(action));
        }
        for (keys, action) in [
            ("ctrl-c", "terminal::SendKeystroke"),
            ("ctrl-g", "terminal::SendKeystroke"),
            ("ctrl-x ctrl-s", "terminal::SendText"),
        ] {
            add(load, TERMINAL, keys, Expect::First(action));
        }
    }
    // The default keymaps have no chat keys.
    for load in [LINUX_DEFAULT_ONLY, MACOS_DEFAULT_ONLY] {
        add(load, CHAT_TERMINAL, "ctrl-c c", Expect::Unbound);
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

#[gpui::test]
fn the_chat_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "chat_keymap_tests", &rows);
    harness::check_census(cx, "chat_keymap_tests", &rows);
}

#[gpui::test]
async fn chat_terminal_ctrl_c_ctrl_c_sends_ctrl_c(cx: &mut TestAppContext) {
    harness::init(cx);
    for (default, emacs) in [(LINUX_DEFAULT, LINUX_EMACS), (MACOS_DEFAULT, MACOS_EMACS)] {
        let keymap = Keymap::new(load(&[default, emacs], cx));
        // The binding sends ctrl-c, not another key.
        let keystrokes: Vec<gpui::Keystroke> = ["ctrl-c", "ctrl-c"]
            .iter()
            .map(|key| gpui::Keystroke::parse(key).unwrap())
            .collect();
        let (bindings, _) = keymap.bindings_for_input(&keystrokes, &harness::stack(CHAT_TERMINAL));
        assert_eq!(
            bindings.first().and_then(|binding| binding.action_input()),
            Some("\"ctrl-c\"".into()),
            "{emacs}"
        );
    }
}

#[gpui::test]
async fn emacs_leaves_the_other_chat_commands_unbound(cx: &mut TestAppContext) {
    harness::init(cx);
    for (default, emacs) in [(LINUX_DEFAULT, LINUX_EMACS), (MACOS_DEFAULT, MACOS_EMACS)] {
        let bindings = load(&[default, emacs], cx);
        for binding in &bindings {
            let name = binding.action().name();
            assert!(!UNBOUND.contains(&name), "{emacs}: {name} is bound");
        }
        let list_actions = LIST_KEYS.iter().map(|(_, actions)| &actions[0]);
        for action in CHAT_KEYS
            .iter()
            .map(|(_, action)| action)
            .chain(list_actions)
        {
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
async fn default_keymaps_bind_no_chat_actions(cx: &mut TestAppContext) {
    harness::init(cx);
    for default in [LINUX_DEFAULT, MACOS_DEFAULT] {
        for binding in &load(&[default], cx) {
            let name = binding.action().name();
            assert!(!name.starts_with("chat::"), "{default}: {name}");
        }
    }
}
