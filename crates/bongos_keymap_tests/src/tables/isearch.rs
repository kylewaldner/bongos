//! The incremental search keys: the four starters of the Emacs base keymap on both platforms,
//! Zed's keys under another base, the keys a session leaves to the starters, the commands the
//! overrides bind for a session and the default routing of the session to the minibuffer strip.

use gpui::{KeyBinding, Keymap, TestAppContext};
use settings::{BaseKeymap, KeybindSource, KeymapFile, MetaModifier};

use crate::harness::{self, Expect, Load, Platform, Row};

type Files = &'static [(&'static str, KeybindSource)];

/// A platform's default keymap, its Emacs base keymap and its specific overrides, in load order.
const LINUX_EMACS: Files = &[
    ("keymaps/default-linux.json", KeybindSource::Default),
    ("keymaps/linux/emacs.json", KeybindSource::Base),
    ("keymaps/specific-overrides.json", KeybindSource::Default),
];
const MACOS_EMACS: Files = &[
    ("keymaps/default-macos.json", KeybindSource::Default),
    ("keymaps/macos/emacs.json", KeybindSource::Base),
    (
        "keymaps/specific-overrides-macos.json",
        KeybindSource::Default,
    ),
];
/// The same without the Emacs base keymap.
const LINUX_PLAIN: Files = &[
    ("keymaps/default-linux.json", KeybindSource::Default),
    ("keymaps/specific-overrides.json", KeybindSource::Default),
];
const MACOS_PLAIN: Files = &[
    ("keymaps/default-macos.json", KeybindSource::Default),
    (
        "keymaps/specific-overrides-macos.json",
        KeybindSource::Default,
    ),
];
const OVERRIDES: [&str; 2] = [
    "keymaps/specific-overrides.json",
    "keymaps/specific-overrides-macos.json",
];

/// The starters, bound in an editor by the Emacs base keymap.
const STARTERS: &[(&str, &str)] = &[
    ("ctrl-s", "isearch::Forward"),
    ("ctrl-r", "isearch::Backward"),
    ("ctrl-alt-s", "isearch::ForwardRegexp"),
    ("ctrl-alt-r", "isearch::BackwardRegexp"),
];

const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const SESSION: &[&str] = &["Workspace", "Isearch", "Editor mode=full"];
const STRIP_SESSION: &[&str] = &["Workspace", "Minibuffer", "Isearch", "Editor mode=full"];
const TERMINAL: &[&str] = &["Workspace", "Pane", "Terminal"];
const SEARCH_BAR: &[&str] = &[
    "Workspace",
    "Pane",
    "BufferSearchBar",
    "Editor mode=auto_height",
];

/// Zed's keys under another base keymap, as the app loads them on Linux.
const VSCODE: Load = Load::Profile {
    base: BaseKeymap::VSCode,
    vim: false,
    platform: Platform::Linux,
    meta: MetaModifier::Alt,
};

fn row(load: Load, contexts: &'static [&'static str], keys: &'static str, expect: Expect) -> Row {
    Row {
        load,
        contexts,
        keys,
        expect,
    }
}

/// Every `isearch::` action registered, which no key of a terminal or of another base may run.
fn isearch_actions(cx: &TestAppContext) -> &'static [&'static str] {
    Box::leak(
        cx.update(|cx| {
            cx.all_action_names()
                .iter()
                .copied()
                .filter(|name| name.starts_with("isearch::"))
                .collect::<Vec<_>>()
        })
        .into_boxed_slice(),
    )
}

fn rows(cx: &TestAppContext) -> Vec<Row> {
    let isearch = isearch_actions(cx);
    let mut rows = Vec::new();
    for (with, without) in [(LINUX_EMACS, LINUX_PLAIN), (MACOS_EMACS, MACOS_PLAIN)] {
        let load = Load::Files(with);
        // The Emacs base binds the four starters in an editor.
        for &(keys, action) in STARTERS {
            rows.push(row(load, EDITOR, keys, Expect::First(action)));
        }
        // The terminal resolves no isearch action, with the Emacs base and without it.
        for load in [load, Load::Files(without)] {
            for keys in ["ctrl-s", "ctrl-r"] {
                rows.push(row(load, TERMINAL, keys, Expect::NoneOf(isearch)));
            }
        }
        rows.push(row(
            load,
            TERMINAL,
            "ctrl-r",
            Expect::First("terminal::SendKeystroke"),
        ));
        // The search bar's next and previous match stay.
        rows.push(row(
            load,
            SEARCH_BAR,
            "ctrl-s",
            Expect::First("search::SelectNextMatch"),
        ));
        rows.push(row(
            load,
            SEARCH_BAR,
            "ctrl-r",
            Expect::First("search::SelectPreviousMatch"),
        ));
        // The search bar binds the option and history keys, and the query replace starters.
        for (keys, action) in [
            ("alt-c", "search::ToggleCaseSensitive"),
            ("alt-r", "search::ToggleRegex"),
            ("alt-p", "search::PreviousHistoryQuery"),
            ("alt-n", "search::NextHistoryQuery"),
            ("alt-%", "query_replace::QueryReplace"),
            ("ctrl-alt-%", "query_replace::QueryReplaceRegexp"),
        ] {
            rows.push(row(load, SEARCH_BAR, keys, Expect::First(action)));
        }
        // Alt-c in an editor still capitalizes a word.
        rows.push(row(
            load,
            EDITOR,
            "alt-c",
            Expect::First("emacs::CapitalizeWord"),
        ));
        // A session leaves the regexp starters to the editor.
        for contexts in [SESSION, STRIP_SESSION] {
            // Its own keys win over the starters ...
            rows.push(row(
                load,
                contexts,
                "ctrl-s",
                Expect::First("isearch::RepeatForward"),
            ));
            rows.push(row(
                load,
                contexts,
                "ctrl-r",
                Expect::First("isearch::RepeatBackward"),
            ));
            // ... and these are not its keys: they end it and run as the starters.
            for &(keys, action) in &STARTERS[2..] {
                rows.push(row(load, contexts, keys, Expect::First(action)));
            }
        }
    }
    // Another base keymap gets its own ctrl-s back and binds no starter.
    rows.push(row(
        VSCODE,
        EDITOR,
        "ctrl-s",
        Expect::First("workspace::Save"),
    ));
    for &(keys, _) in STARTERS {
        rows.push(row(VSCODE, EDITOR, keys, Expect::NoneOf(isearch)));
    }
    rows
}

#[gpui::test]
fn the_isearch_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows(cx);
    harness::check(cx, "isearch_keymap_tests", &rows);
    harness::check_census(cx, "isearch_keymap_tests", &rows);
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
fn the_terminal_resolves_as_it_does_without_the_emacs_base(cx: &mut TestAppContext) {
    harness::init(cx);
    for (with, without) in [(LINUX_EMACS, LINUX_PLAIN), (MACOS_EMACS, MACOS_PLAIN)] {
        let with_base = Keymap::new(bindings_of(with, cx));
        let without_base = Keymap::new(bindings_of(without, cx));
        for input in ["ctrl-s", "ctrl-r"] {
            assert_eq!(
                harness::resolve(&with_base, input, TERMINAL).0,
                harness::resolve(&without_base, input, TERMINAL).0,
                "{}: {input}",
                with[1].0
            );
        }
    }
}

#[gpui::test]
fn a_session_binds_every_in_session_command(cx: &mut TestAppContext) {
    harness::init(cx);
    for path in OVERRIDES {
        let overrides = cx
            .update(|cx| KeymapFile::load_asset(path, Some(KeybindSource::Default), cx))
            .unwrap();
        let bound: Vec<&str> = overrides
            .iter()
            .map(|binding| binding.action().name())
            .collect();
        for action in bongos_isearch::actions::IN_SESSION {
            assert!(bound.contains(action), "{path}: {action}");
        }
    }
}

#[gpui::test]
fn the_default_settings_route_the_session_to_the_strip(cx: &mut TestAppContext) {
    harness::init(cx);
    cx.update(|cx| {
        bongos_minibuffer::init(cx);
        assert!(workspace::routes_to_minibuffer("isearch", cx));
    });
}
