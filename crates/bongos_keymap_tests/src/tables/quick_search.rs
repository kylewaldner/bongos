//! The quick project search keys: the openers and mode keys resolve in the Emacs, Vim and VS Code
//! profiles on both platforms, shadow nothing, and the openers show their keys in the reverse
//! lookup the command palette uses.

use gpui::TestAppContext;
use settings::{BaseKeymap, MetaModifier};

use crate::harness::{self, Expect, Load, Platform, Row};

const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const VIM_NORMAL: &[&str] = &[
    "Workspace",
    "Pane",
    "Editor mode=full vim_mode=normal vim_operator=none VimControl",
];

const OPEN: &str = "project_search::Quick";
const REGEX: &str = "project_search::QuickRegex";
const CASE: &str = "project_search::QuickCaseSensitive";
const WORD: &str = "project_search::QuickWholeWord";
const INCLUDE: &str = "project_search::QuickInclude";
const EXCLUDE: &str = "project_search::QuickExclude";

type Keys = &'static [(&'static str, &'static str)];

/// The new keys of the Emacs profile, with the action each starts.
const EMACS_KEYS: Keys = &[
    ("alt-s p r", REGEX),
    ("alt-s p c", CASE),
    ("alt-s p w", WORD),
    ("alt-s p i", INCLUDE),
    ("alt-s p x", EXCLUDE),
];
/// The new keys of the Vim profile.
const VIM_KEYS: Keys = &[
    ("space s p p", OPEN),
    ("space s p r", REGEX),
    ("space s p c", CASE),
    ("space s p w", WORD),
    ("space s p i", INCLUDE),
    ("space s p x", EXCLUDE),
];
/// The new keys of the VS Code profile on Linux and on macOS.
const VSCODE_LINUX_KEYS: Keys = &[
    ("ctrl-k ctrl-f", OPEN),
    ("ctrl-k ctrl-shift-r", REGEX),
    ("ctrl-k ctrl-shift-c", CASE),
    ("ctrl-k ctrl-shift-w", WORD),
    ("ctrl-k ctrl-shift-i", INCLUDE),
    ("ctrl-k ctrl-shift-x", EXCLUDE),
];
const VSCODE_MACOS_KEYS: Keys = &[
    ("cmd-k cmd-f", OPEN),
    ("cmd-k cmd-shift-r", REGEX),
    ("cmd-k cmd-shift-c", CASE),
    ("cmd-k cmd-shift-w", WORD),
    ("cmd-k cmd-shift-i", INCLUDE),
    ("cmd-k cmd-shift-x", EXCLUDE),
];

/// A profile of the table: how it loads, the context its keys are pressed in, its new keys and the
/// keys the navigation features already bound, which keep their meaning.
struct Profile {
    load: Load,
    contexts: &'static [&'static str],
    keys: Keys,
    kept: Keys,
}

fn profiles() -> [Profile; 4] {
    let load = |base, vim, platform| Load::Profile {
        base,
        vim,
        platform,
        meta: MetaModifier::Alt,
    };
    [
        Profile {
            load: load(BaseKeymap::Emacs, false, Platform::Both),
            contexts: EDITOR,
            keys: EMACS_KEYS,
            kept: &[
                ("alt-s /", "navigation::SearchBufferLines"),
                ("ctrl-x b", "navigation::SwitchBuffer"),
                ("ctrl-x ctrl-b", "buffer_list::Open"),
                ("alt-?", OPEN),
            ],
        },
        Profile {
            load: load(BaseKeymap::Emacs, true, Platform::Both),
            contexts: VIM_NORMAL,
            keys: VIM_KEYS,
            kept: &[("space b l", "buffer_list::Open")],
        },
        Profile {
            load: load(BaseKeymap::VSCode, false, Platform::Linux),
            contexts: EDITOR,
            keys: VSCODE_LINUX_KEYS,
            kept: &[("ctrl-k ctrl-b", "buffer_list::Open")],
        },
        Profile {
            load: load(BaseKeymap::VSCode, false, Platform::MacOs),
            contexts: EDITOR,
            keys: VSCODE_MACOS_KEYS,
            kept: &[("cmd-k cmd-b", "buffer_list::Open")],
        },
    ]
}

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    for profile in profiles() {
        let row = |keys, expect| Row {
            load: profile.load,
            contexts: profile.contexts,
            keys,
            expect,
        };
        // Every new key resolves to its action in its profile, and the keys the navigation
        // features already bound keep their meaning.
        for &(keys, action) in profile.keys.iter().chain(profile.kept) {
            rows.push(row(keys, Expect::First(action)));
        }
        // The openers show their key in the reverse lookup of the command palette.
        for &(keys, action) in profile.keys {
            rows.push(row("", Expect::KeyFor { action, keys }));
        }
    }
    rows
}

#[gpui::test]
fn the_quick_search_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "quick_search_keymap_tests", &rows);
    harness::check_census(cx, "quick_search_keymap_tests", &rows);
}

#[gpui::test]
fn no_new_key_repeats_a_binding(cx: &mut TestAppContext) {
    harness::init(cx);
    for (base, vim, macos, keys) in [
        (BaseKeymap::Emacs, false, false, EMACS_KEYS),
        (BaseKeymap::Emacs, false, true, EMACS_KEYS),
        (BaseKeymap::Emacs, true, false, VIM_KEYS),
        (BaseKeymap::Emacs, true, true, VIM_KEYS),
        (BaseKeymap::VSCode, false, false, VSCODE_LINUX_KEYS),
        (BaseKeymap::VSCode, false, true, VSCODE_MACOS_KEYS),
    ] {
        let bindings = cx.update(|cx| {
            settings::profile_key_bindings(base, vim, macos, MetaModifier::Alt, cx)
        });
        for &(keys, action) in keys {
            // The chord is bound once, to its action, across every keymap the profile loads.
            let bound: Vec<&str> = bindings
                .iter()
                .filter(|binding| {
                    harness::keys_of(binding).join(" ") == harness::normalize_keys(keys)
                })
                .map(|binding| binding.action().name())
                .collect();
            assert_eq!(bound, [action], "{base:?} vim={vim} macos={macos}: {keys}");
        }
    }
}
