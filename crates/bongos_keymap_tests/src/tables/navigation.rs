//! The navigation keys: the Emacs rows that start the pickers resolve on both platforms, the keys
//! of an open session beat the minibuffer row and the Emacs `ctrl-k`, `alt-?` is quick project
//! search in an editor, the `navigation` commands are in the command palette, and the navigation
//! settings are defined by default.

use gpui::{Keymap, Keystroke, TestAppContext};
use settings::{KeybindSource, KeymapFile, Settings as _, SettingsStore};

use crate::harness::{self, Expect, Load, Row};

type Files = &'static [(&'static str, KeybindSource)];

/// A platform's default keymap, its Emacs base keymap and its specific overrides, in load order.
const LINUX: Files = &[
    ("keymaps/default-linux.json", KeybindSource::Default),
    ("keymaps/linux/emacs.json", KeybindSource::Base),
    ("keymaps/specific-overrides.json", KeybindSource::Default),
];
const MACOS: Files = &[
    ("keymaps/default-macos.json", KeybindSource::Default),
    ("keymaps/macos/emacs.json", KeybindSource::Base),
    (
        "keymaps/specific-overrides-macos.json",
        KeybindSource::Default,
    ),
];

const WORKSPACE: &[&str] = &["Workspace"];
const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const SWITCHER: &[&str] = &[
    "Workspace",
    "Minibuffer",
    "NavSwitcher",
    "Picker",
    "Editor mode=full",
];
const CENTERED_SWITCHER: &[&str] = &["Workspace", "NavSwitcher", "Picker", "Editor mode=full"];
const QUICK: &[&str] = &[
    "Workspace",
    "Minibuffer",
    "ProjectSearchQuick",
    "Picker",
    "Editor mode=full",
];
const CENTERED_QUICK: &[&str] = &[
    "Workspace",
    "ProjectSearchQuick",
    "Picker",
    "Editor mode=full",
];
const ISEARCH: &[&str] = &["Workspace", "Minibuffer", "Isearch", "Editor mode=full"];

/// The keys that start a navigation picker, with the context they are pressed in.
const STARTERS: &[(&str, &[&str], &str)] = &[
    ("ctrl-x b", WORKSPACE, "navigation::SwitchBuffer"),
    ("ctrl-x ctrl-b", WORKSPACE, "buffer_list::Open"),
    ("ctrl-x ctrl-f", WORKSPACE, "navigation::GoToFile"),
    (
        "ctrl-x 4 ctrl-f",
        WORKSPACE,
        "navigation::GoToFileOtherPane",
    ),
    ("alt-?", WORKSPACE, "project_search::Quick"),
    ("alt-s /", EDITOR, "navigation::SearchBufferLines"),
];

/// The keys of a quick project search session.
const QUICK_KEYS: &[(&str, &str)] = &[
    ("alt-r", "project_search::QuickToggleRegex"),
    ("alt-c", "project_search::QuickToggleCaseSensitive"),
    ("alt-w", "project_search::QuickToggleWholeWord"),
    ("alt-i", "project_search::QuickSetInclude"),
    ("alt-e", "project_search::QuickSetExclude"),
    ("alt-d", "project_search::QuickScopeDirectory"),
    ("alt-b", "project_search::QuickScopeOpenBuffers"),
    ("alt-%", "project_search::QuickToggleReplace"),
    ("ctrl-c %", "project_search::QuickToggleReplace"),
    ("ctrl-c ctrl-r", "project_search::QuickReplaceAll"),
    ("ctrl-c ctrl-b", "project_search::QuickToBuffer"),
];

const KILL_BUFFER: &str = "navigation::KillBuffer";

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    for files in [LINUX, MACOS] {
        let row = |contexts, keys, expect| Row {
            load: Load::Files(files),
            contexts,
            keys,
            expect,
        };
        for &(keys, contexts, action) in STARTERS {
            rows.push(row(contexts, keys, Expect::First(action)));
        }
        for &(keys, action) in QUICK_KEYS {
            rows.push(row(QUICK, keys, Expect::First(action)));
        }
        rows.push(row(SWITCHER, "ctrl-k", Expect::First(KILL_BUFFER)));
        // The multi-key prefixes keep waiting for their next key.
        for prefix in ["ctrl-x", "ctrl-x 4", "alt-s"] {
            rows.push(row(EDITOR, prefix, Expect::Pending));
        }
        // In a plain editor `ctrl-k` is not the buffer kill.
        rows.push(row(EDITOR, "ctrl-k", Expect::NotFirst(&[KILL_BUFFER])));
        rows.push(row(CENTERED_SWITCHER, "ctrl-k", Expect::First(KILL_BUFFER)));
        // In the strip and in the centered picker alike, the session's keys come first, ahead of
        // the `Minibuffer > Editor` row and the Emacs editor keys (`alt-c` is capitalize there).
        for contexts in [QUICK, CENTERED_QUICK] {
            for &(keys, action) in QUICK_KEYS {
                rows.push(row(contexts, keys, Expect::First(action)));
            }
        }
        // Outside the session the same keys keep their Emacs meaning.
        for &(keys, _) in QUICK_KEYS {
            let not: &'static [&'static str] = Box::leak(Box::new([QUICK_KEYS
                .iter()
                .find(|(seen, _)| *seen == keys)
                .map(|(_, action)| *action)
                .unwrap()]));
            rows.push(row(EDITOR, keys, Expect::NotFirst(not)));
        }
        // `alt-?` is quick project search in an editor, not find all references.
        rows.push(row(EDITOR, "alt-?", Expect::First("project_search::Quick")));
        rows.push(row(
            EDITOR,
            "alt-?",
            Expect::NoneOf(&["editor::FindAllReferences"]),
        ));
        // Isearch, query replace and the switcher keep their keys.
        for (keys, contexts, action) in [
            ("ctrl-s", EDITOR, "isearch::Forward"),
            ("ctrl-r", EDITOR, "isearch::Backward"),
            ("alt-%", EDITOR, "query_replace::QueryReplace"),
            ("ctrl-s", ISEARCH, "isearch::RepeatForward"),
            ("ctrl-r", ISEARCH, "isearch::RepeatBackward"),
            ("ctrl-g", ISEARCH, "isearch::Abort"),
        ] {
            rows.push(row(contexts, keys, Expect::First(action)));
        }
    }
    rows
}

#[gpui::test]
fn the_navigation_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "navigation_keymap_tests", &rows);
    harness::check_census(cx, "navigation_keymap_tests", &rows);
}

fn load_all(files: Files, cx: &TestAppContext) -> Vec<gpui::KeyBinding> {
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
fn a_session_key_shadows_a_lower_row_of_the_switcher_key(cx: &mut TestAppContext) {
    harness::init(cx);
    for files in [LINUX, MACOS] {
        let keymap = Keymap::new(load_all(files, cx));
        for contexts in [SWITCHER, CENTERED_SWITCHER] {
            let names = harness::resolve(&keymap, "ctrl-k", contexts).0;
            assert!(names.len() > 1, "a lower row is shadowed: {names:?}");
        }
    }
}

#[gpui::test]
fn the_terminal_gets_its_own_ctrl_x_4_ctrl_f(cx: &mut TestAppContext) {
    harness::init(cx);
    let keys: Vec<Keystroke> = "ctrl-x 4 ctrl-f"
        .split(' ')
        .map(|key| Keystroke::parse(key).unwrap())
        .collect();
    for files in [LINUX, MACOS] {
        let path = files[1].0;
        // The terminal sends its own keys: the compound row sends them to the pty.
        let emacs = cx.update(|cx| KeymapFile::load_asset(path, None, cx).unwrap());
        assert!(
            emacs.iter().any(|binding| {
                binding.match_keystrokes(&keys) == Some(false)
                    && binding.action().name() == "terminal::SendText"
            }),
            "{path}: ctrl-x 4 ctrl-f is not sent to the terminal"
        );
    }
}

#[gpui::test]
fn navigation_commands_are_in_the_command_palette(cx: &mut TestAppContext) {
    harness::init(cx);
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        bongos_navigation::init(cx);
        let filter = command_palette_hooks::CommandPaletteFilter::try_global(cx)
            .expect("the command palette filter is set");
        let names: Vec<&str> = cx
            .all_action_names()
            .iter()
            .copied()
            .filter(|name| name.starts_with("navigation::"))
            .collect();
        for expected in [
            "SwitchBuffer",
            "KillBuffer",
            "OpenInPane",
            "GoToFile",
            "GoToFileOtherPane",
            "GoToFileSplitRight",
            "GoToFileSplitDown",
            "SearchBufferLines",
        ] {
            let name = format!("navigation::{expected}");
            assert!(names.contains(&name.as_str()), "{name} is not registered");
        }
        for name in names {
            let action = cx.build_action(name, None).unwrap();
            assert!(!filter.is_hidden(action.as_ref()), "{name} is hidden");
        }
    });
}

#[gpui::test]
fn the_navigation_settings_are_defined_by_default(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        bongos_navigation::init(cx);
        let settings = bongos_navigation::NavigationSettings::get_global(cx);
        assert!(settings.include_recent_closed);
        assert_eq!(settings.preview_max_file_size, 2 * 1024 * 1024);
    });
}
