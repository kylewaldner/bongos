//! The query replace keys: in the prompt, `ctrl-q` (quoted insert) and `alt-c` (toggle case)
//! resolve to their `query_replace::` actions on both platforms and win over the default quit and
//! the Emacs capitalize-word binding; in an editor running a batch, `ctrl-g` stops it; in the
//! decision view the answer keys resolve to the `query_replace::` actions, `ctrl-g` beats the
//! strip's cancel and `ctrl-h` beats the Emacs help prefix. Outside those contexts the keys keep
//! their meaning. The starters `alt-%` and `ctrl-alt-%` are bound in an editor by the Emacs base
//! keymap, and the same chords hand an isearch session over.

use gpui::TestAppContext;
use settings::{KeybindSource, KeymapFile};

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

const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const PROMPT: &[&str] = &["Workspace", "QueryReplacePrompt", "Editor mode=full"];
const BATCH: &[&str] = &["Workspace", "Pane", "Editor mode=full QueryReplaceBatch"];
const STRIP_PROMPT: &[&str] = &[
    "Workspace",
    "Minibuffer",
    "QueryReplacePrompt",
    "Editor mode=full",
];

const VIEW: &[&str] = &["Workspace", "Minibuffer", "QueryReplace"];
const CENTERED_VIEW: &[&str] = &["Workspace", "QueryReplace"];
const STRIP: &[&str] = &["Workspace", "Minibuffer"];
const SESSION: &[&str] = &["Workspace", "Isearch", "Editor mode=full"];

/// The keys of the decision view and the action each runs.
const DECISION_KEYS: &[(&str, &str)] = &[
    ("y", "query_replace::Yes"),
    ("space", "query_replace::Yes"),
    ("n", "query_replace::No"),
    ("backspace", "query_replace::No"),
    ("!", "query_replace::All"),
    (".", "query_replace::ThisAndExit"),
    (",", "query_replace::ThisAndWait"),
    ("^", "query_replace::Previous"),
    ("u", "query_replace::Undo"),
    ("e", "query_replace::EditReplacement"),
    ("q", "query_replace::Exit"),
    ("enter", "query_replace::Exit"),
    ("escape", "query_replace::Exit"),
    ("ctrl-g", "query_replace::Abort"),
    ("ctrl-l", "query_replace::Recenter"),
    ("?", "query_replace::Help"),
    ("ctrl-h", "query_replace::Help"),
];

/// The chords as the platforms report them: Linux drops the shift of a symbol and keeps the
/// character; macOS also carries the character Option produced. Each is paired with the starter
/// it runs in an editor and the hand-off it runs in an isearch session.
const CHORDS: [(&str, &str, &str); 4] = [
    (
        "alt-%",
        "query_replace::QueryReplace",
        "isearch::QueryReplace",
    ),
    (
        "ctrl-alt-%",
        "query_replace::QueryReplaceRegexp",
        "isearch::QueryReplaceRegexp",
    ),
    (
        "alt-%->\u{2030}",
        "query_replace::QueryReplace",
        "isearch::QueryReplace",
    ),
    (
        "ctrl-alt-%->\u{2030}",
        "query_replace::QueryReplaceRegexp",
        "isearch::QueryReplaceRegexp",
    ),
];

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
        // The prompt keys resolve to the query replace actions.
        for contexts in [PROMPT, STRIP_PROMPT] {
            for (keys, action) in [
                ("ctrl-q", "query_replace::QuotedInsert"),
                ("alt-c", "query_replace::ToggleCase"),
            ] {
                add(load, contexts, keys, Expect::First(action));
            }
        }
        // Ctrl-g in a running batch is abort, and without a batch the key keeps its meaning.
        add(load, BATCH, "ctrl-g", Expect::First("query_replace::Abort"));
        add(
            load,
            EDITOR,
            "ctrl-g",
            Expect::NotFirst(&["query_replace::Abort"]),
        );
        // The decision view keys resolve to the query replace actions.
        for contexts in [VIEW, CENTERED_VIEW] {
            for &(keys, action) in DECISION_KEYS {
                add(load, contexts, keys, Expect::First(action));
            }
        }
        // The chords in an isearch session hand over.
        for (keys, _, handoff) in CHORDS {
            add(load, SESSION, keys, Expect::First(handoff));
        }
    }
    // The prompt's ctrl-q beats the default quit, which still quits outside the prompt.
    add(
        LINUX_PLAIN,
        PROMPT,
        "ctrl-q",
        Expect::First("query_replace::QuotedInsert"),
    );
    add(
        LINUX_PLAIN,
        PROMPT,
        "ctrl-q",
        Expect::Contains("bongos::Quit"),
    );
    add(LINUX_PLAIN, EDITOR, "ctrl-q", Expect::First("bongos::Quit"));
    for load in EMACS_LOADS {
        // The prompt's alt-c is not capitalize word.
        add(
            load,
            EDITOR,
            "alt-c",
            Expect::First("emacs::CapitalizeWord"),
        );
        add(
            load,
            PROMPT,
            "alt-c",
            Expect::First("query_replace::ToggleCase"),
        );
        // Ctrl-g in the decision view beats the strip cancel, which still cancels with another
        // prompt.
        add(load, VIEW, "ctrl-g", Expect::First("query_replace::Abort"));
        add(load, VIEW, "ctrl-g", Expect::Contains("minibuffer::Cancel"));
        add(load, STRIP, "ctrl-g", Expect::First("minibuffer::Cancel"));
        // Ctrl-h in the decision view beats the pending help prefix of the workspace.
        add(load, STRIP, "ctrl-h", Expect::Pending);
        add(load, VIEW, "ctrl-h", Expect::First("query_replace::Help"));
        // The starters resolve in an editor under the Emacs base.
        for (keys, starter, _) in CHORDS {
            add(load, EDITOR, keys, Expect::First(starter));
        }
    }
    for load in PLAIN_LOADS {
        // The starters are unbound without the Emacs base.
        for (keys, _, _) in CHORDS {
            add(load, EDITOR, keys, Expect::Unbound);
        }
    }
    rows
}

#[gpui::test]
fn the_query_replace_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "query_replace_keymap_tests", &rows);
    harness::check_census(cx, "query_replace_keymap_tests", &rows);
}

/// The decision actions the session's interceptor lets through are exactly the actions the
/// decision view's rows bind, on both platforms.
#[gpui::test]
async fn the_in_session_actions_are_the_decision_view_rows(cx: &mut TestAppContext) {
    harness::init(cx);
    let contexts = harness::stack(VIEW);
    for overrides in [LINUX_OVERRIDES, MACOS_OVERRIDES] {
        let bindings = cx
            .update(|cx| KeymapFile::load_asset(overrides, Some(KeybindSource::Default), cx))
            .unwrap();
        let mut bound: Vec<&str> = bindings
            .iter()
            .filter(|binding| binding.action().name().starts_with("query_replace::"))
            .filter(|binding| {
                binding
                    .predicate()
                    .is_some_and(|predicate| predicate.depth_of(&contexts).is_some())
            })
            .map(|binding| binding.action().name())
            .collect();
        bound.sort_unstable();
        bound.dedup();
        let mut in_session = bongos_query_replace::actions::IN_SESSION.to_vec();
        in_session.sort_unstable();
        assert_eq!(bound, in_session, "{overrides}");
    }
}

/// No binding of the app uses the chords except the four rows, and each row sits in its own
/// context: the starters in the Emacs base's editor block, the hand-offs in a session block. The
/// one other use is `alt-%` in the quick project search prompt, which switches that prompt to its
/// replace mode, the same hand-off as in an isearch session.
#[gpui::test]
async fn the_chords_shadow_no_other_binding(cx: &mut TestAppContext) {
    harness::init(cx);
    for (files, emacs) in [
        (LINUX_WITH_EMACS_FILES, LINUX_EMACS),
        (MACOS_WITH_EMACS_FILES, MACOS_EMACS),
    ] {
        let bindings = cx.update(|cx| {
            let mut all = Vec::new();
            for &(path, source) in files {
                all.extend(
                    KeymapFile::load_asset(path, Some(source), cx)
                        .unwrap_or_else(|error| panic!("{path}: {error}")),
                );
            }
            all
        });
        for binding in bindings {
            let keys = binding.keystrokes();
            if !keys
                .iter()
                .any(|key| key.inner().key == "%" && key.inner().modifiers.alt)
            {
                continue;
            }
            let name = binding.action().name();
            assert!(
                name.starts_with("query_replace::QueryReplace")
                    || name.starts_with("isearch::QueryReplace")
                    || name == "project_search::QuickToggleReplace",
                "{emacs}: {name} is bound to a query replace chord"
            );
            assert_eq!(keys.len(), 1, "{emacs}: {name}");
        }
    }
}
