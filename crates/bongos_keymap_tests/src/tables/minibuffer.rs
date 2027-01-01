//! The minibuffer key blocks of `specific-overrides*.json` and the `ctrl-h e` binding of the Emacs
//! base keymap: they resolve at editor depth under every base, hosts can override them, and they
//! change nothing outside a `Minibuffer` context.

use gpui::TestAppContext;
use settings::KeybindSource;

use crate::harness::{self, Expect, Load, Row};

const LINUX_DEFAULT: &str = "keymaps/default-linux.json";
const LINUX_EMACS: &str = "keymaps/linux/emacs.json";
const LINUX_OVERRIDES: &str = "keymaps/specific-overrides.json";
const MACOS_DEFAULT: &str = "keymaps/default-macos.json";
const MACOS_EMACS: &str = "keymaps/macos/emacs.json";
const MACOS_OVERRIDES: &str = "keymaps/specific-overrides-macos.json";

/// The keymaps in load order, with the sources the app loads them with (`load_default_keymap`),
/// per platform with and without the Emacs base.
const LINUX_WITH_EMACS_FILES: &[(&str, KeybindSource)] = &[
    (LINUX_DEFAULT, KeybindSource::Default),
    (LINUX_EMACS, KeybindSource::Base),
    (LINUX_OVERRIDES, KeybindSource::Default),
];
const LINUX_PLAIN_FILES: &[(&str, KeybindSource)] = &[
    (LINUX_DEFAULT, KeybindSource::Default),
    (LINUX_OVERRIDES, KeybindSource::Default),
];
const MACOS_WITH_EMACS_FILES: &[(&str, KeybindSource)] = &[
    (MACOS_DEFAULT, KeybindSource::Default),
    (MACOS_EMACS, KeybindSource::Base),
    (MACOS_OVERRIDES, KeybindSource::Default),
];
const MACOS_PLAIN_FILES: &[(&str, KeybindSource)] = &[
    (MACOS_DEFAULT, KeybindSource::Default),
    (MACOS_OVERRIDES, KeybindSource::Default),
];

const LINUX_EMACS_LOAD: Load = Load::Files(LINUX_WITH_EMACS_FILES);
const LINUX_PLAIN: Load = Load::Files(LINUX_PLAIN_FILES);
const MACOS_EMACS_LOAD: Load = Load::Files(MACOS_WITH_EMACS_FILES);
const MACOS_PLAIN: Load = Load::Files(MACOS_PLAIN_FILES);

/// Every platform with and without the Emacs base.
const ALL_LOADS: [Load; 4] = [LINUX_EMACS_LOAD, LINUX_PLAIN, MACOS_EMACS_LOAD, MACOS_PLAIN];
/// Every platform with the Emacs base.
const EMACS_LOADS: [Load; 2] = [LINUX_EMACS_LOAD, MACOS_EMACS_LOAD];
/// Every platform without the Emacs base.
const PLAIN_LOADS: [Load; 2] = [LINUX_PLAIN, MACOS_PLAIN];

/// Keys of the `Minibuffer > Editor` block.
const EDITOR_KEYS: &[(&str, &[&str])] = &[
    ("ctrl-g", &["minibuffer::Cancel"]),
    ("escape", &["minibuffer::Cancel"]),
    ("enter", &["minibuffer::Confirm"]),
    ("ctrl-j", &["minibuffer::ConfirmInput"]),
    ("ctrl-n", &["minibuffer::SelectNext"]),
    ("down", &["minibuffer::SelectNext"]),
    ("ctrl-p", &["minibuffer::SelectPrev"]),
    ("up", &["minibuffer::SelectPrev"]),
    ("alt-p", &["minibuffer::HistoryPrev"]),
    ("alt-n", &["minibuffer::HistoryNext"]),
    ("alt-x", &["minibuffer::Open"]),
];

/// Keys of the `Minibuffer > Picker > Editor` block.
const PICKER_KEYS: &[(&str, &[&str])] = &[
    ("ctrl-v", &["minibuffer::PageDown"]),
    ("alt-v", &["minibuffer::PageUp"]),
    ("tab", &["minibuffer::CompleteCommonPrefix"]),
    ("alt-o", &["minibuffer::Actions"]),
];

/// Every `minibuffer::` action the shipped keymaps bind.
const MINIBUFFER_ACTIONS: &[&str] = &[
    "minibuffer::Actions",
    "minibuffer::Cancel",
    "minibuffer::CompleteCommonPrefix",
    "minibuffer::Confirm",
    "minibuffer::ConfirmInput",
    "minibuffer::HistoryNext",
    "minibuffer::HistoryPrev",
    "minibuffer::Open",
    "minibuffer::PageDown",
    "minibuffer::PageUp",
    "minibuffer::SelectNext",
    "minibuffer::SelectPrev",
    "minibuffer::ShowMessages",
    "minibuffer::ToggleMark",
];

/// The `pane::Split` actions the shipped keymaps bind.
const SPLIT_ACTIONS: &[&str] = &[
    "pane::SplitDown",
    "pane::SplitHorizontal",
    "pane::SplitLeft",
    "pane::SplitRight",
    "pane::SplitUp",
    "pane::SplitVertical",
];

const PICKER_EDITOR: &[&str] = &["Workspace", "Minibuffer", "Picker", "Editor mode=full"];
const PLAIN_EDITOR: &[&str] = &["Workspace", "Minibuffer", "Editor mode=full"];
const READ_KEY: &[&str] = &["Workspace", "Minibuffer"];
const HOST_PICKER_EDITOR: &[&str] = &[
    "Workspace",
    "Minibuffer",
    "TestHost",
    "Picker",
    "Editor mode=full",
];
/// A host's block, loaded after the shipped keymaps.
const HOST: &str = r#"[
    {
        "context": "Minibuffer > TestHost > Editor",
        "bindings": { "ctrl-g": "minibuffer::Confirm", "ctrl-v": "minibuffer::PageUp" }
    }
]"#;
const WORKSPACE_EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const PICKER_ONLY_EDITOR: &[&str] = &["Workspace", "Picker", "Editor mode=full"];
const WORKSPACE_PANE: &[&str] = &["Workspace", "Pane"];

const STRIP_FILE_FINDER: &[&str] = &[
    "Workspace",
    "Minibuffer",
    "FileFinder",
    "Picker",
    "Editor mode=full",
];
const MODAL_FILE_FINDER: &[&str] = &["Workspace", "FileFinder", "Picker", "Editor mode=full"];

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
    for load in ALL_LOADS {
        // Every minibuffer key resolves on every base.
        for &(keys, actions) in EDITOR_KEYS.iter().chain(PICKER_KEYS) {
            add(load, PICKER_EDITOR, keys, Expect::First(actions[0]));
        }
        // The block without a picker has the editor keys only.
        for &(keys, actions) in EDITOR_KEYS {
            add(load, PLAIN_EDITOR, keys, Expect::First(actions[0]));
        }
        for &(keys, actions) in PICKER_KEYS {
            add(load, PLAIN_EDITOR, keys, Expect::NotFirst(actions));
        }
        // The input-less read-key view cancels.
        for keys in ["ctrl-g", "escape"] {
            add(load, READ_KEY, keys, Expect::First("minibuffer::Cancel"));
        }
        // ctrl-j confirms the input instead of splitting.
        add(
            load,
            PICKER_EDITOR,
            "ctrl-j",
            Expect::First("minibuffer::ConfirmInput"),
        );
        // Nothing changes outside the minibuffer.
        for &(keys, _) in EDITOR_KEYS.iter().chain(PICKER_KEYS) {
            for contexts in [WORKSPACE_EDITOR, PICKER_ONLY_EDITOR, WORKSPACE_PANE] {
                add(load, contexts, keys, Expect::NoneOf(MINIBUFFER_ACTIONS));
            }
        }
    }
    for load in EMACS_LOADS {
        // ctrl-h e shows the messages in the Emacs workspace.
        add(load, WORKSPACE_PANE, "ctrl-h", Expect::Pending);
        add(
            load,
            WORKSPACE_PANE,
            "ctrl-h e",
            Expect::First("minibuffer::ShowMessages"),
        );
    }
    for load in PLAIN_LOADS {
        // Without the Emacs base the key is not bound.
        add(
            load,
            WORKSPACE_PANE,
            "ctrl-h e",
            Expect::NotFirst(&["minibuffer::ShowMessages"]),
        );
    }
    // Ctrl-v moves a page in a workspace editor under the Emacs base.
    for load in EMACS_LOADS {
        add(
            load,
            WORKSPACE_EDITOR,
            "ctrl-v",
            Expect::First("editor::MovePageDown"),
        );
    }

    // The accepted trade-off: default-linux binds ctrl-h to buffer_search::DeployReplace in an
    // editor, and the later-loaded Emacs `ctrl-h e` makes ctrl-h a pending prefix there.
    add(
        LINUX_PLAIN,
        WORKSPACE_EDITOR,
        "ctrl-h",
        Expect::First("buffer_search::DeployReplace"),
    );
    add(
        LINUX_EMACS_LOAD,
        WORKSPACE_EDITOR,
        "ctrl-h",
        Expect::FirstAndPending("buffer_search::DeployReplace"),
    );

    // A host block loaded after the shipped keymaps wins; a chord it leaves alone keeps the
    // shipped binding, and a minibuffer without the host keeps them all.
    for files in [
        LINUX_WITH_EMACS_FILES,
        LINUX_PLAIN_FILES,
        MACOS_WITH_EMACS_FILES,
        MACOS_PLAIN_FILES,
    ] {
        let load = Load::FilesWithHost(files, HOST);
        for (keys, action) in [
            ("ctrl-g", "minibuffer::Confirm"),
            ("ctrl-v", "minibuffer::PageUp"),
            ("ctrl-n", "minibuffer::SelectNext"),
        ] {
            add(load, HOST_PICKER_EDITOR, keys, Expect::First(action));
        }
        add(
            load,
            PICKER_EDITOR,
            "ctrl-g",
            Expect::First("minibuffer::Cancel"),
        );
    }

    // The routed file finder strip has no split keys.
    let load = LINUX_EMACS_LOAD;
    add(
        load,
        STRIP_FILE_FINDER,
        "ctrl-k",
        Expect::First("emacs::KillLine"),
    );
    add(
        load,
        STRIP_FILE_FINDER,
        "ctrl-l",
        Expect::First("emacs::Recenter"),
    );
    add(
        load,
        STRIP_FILE_FINDER,
        "ctrl-h",
        Expect::NoneOf(SPLIT_ACTIONS),
    );
    add(load, STRIP_FILE_FINDER, "ctrl-h", Expect::Pending);
    add(
        load,
        STRIP_FILE_FINDER,
        "ctrl-h e",
        Expect::First("minibuffer::ShowMessages"),
    );
    add(
        load,
        STRIP_FILE_FINDER,
        "ctrl-j",
        Expect::First("minibuffer::ConfirmInput"),
    );
    // The centered modal keeps its split keys.
    for (keys, action) in [
        ("ctrl-k", "pane::SplitUp"),
        ("ctrl-h", "pane::SplitLeft"),
        ("ctrl-l", "pane::SplitRight"),
        ("ctrl-j", "pane::SplitDown"),
    ] {
        add(load, MODAL_FILE_FINDER, keys, Expect::First(action));
    }
    rows
}

#[gpui::test]
fn the_minibuffer_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "minibuffer_keymap_tests", &rows);
    harness::check_census(cx, "minibuffer_keymap_tests", &rows);
}
