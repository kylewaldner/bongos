//! The kill ring keys of the Emacs base keymap: yank, yank-pop, browse-kill-ring,
//! kill-whole-line and append-next-kill resolve to their `emacs::` actions in editors, win over
//! Zed's git and agent keys only inside editors, and leave terminals, isearch and the kill ring
//! browser's own keys alone.

use gpui::{Keymap, TestAppContext};
use settings::KeybindSource;

use crate::harness::{self, Expect, Load, Row};

type Files = &'static [(&'static str, KeybindSource)];

const LINUX_EMACS_FILES: Files = &[
    ("keymaps/default-linux.json", KeybindSource::Default),
    ("keymaps/linux/emacs.json", KeybindSource::Base),
    ("keymaps/specific-overrides.json", KeybindSource::Default),
];
const MACOS_EMACS_FILES: Files = &[
    ("keymaps/default-macos.json", KeybindSource::Default),
    ("keymaps/macos/emacs.json", KeybindSource::Base),
    (
        "keymaps/specific-overrides-macos.json",
        KeybindSource::Default,
    ),
];
/// Zed's own keymap, without the Emacs base.
const LINUX_ZED_FILES: Files = &[
    ("keymaps/default-linux.json", KeybindSource::Default),
    ("keymaps/specific-overrides.json", KeybindSource::Default),
];
const MACOS_ZED_FILES: Files = &[
    ("keymaps/default-macos.json", KeybindSource::Default),
    (
        "keymaps/specific-overrides-macos.json",
        KeybindSource::Default,
    ),
];
const LINUX_EMACS: Load = Load::Files(LINUX_EMACS_FILES);
const MACOS_EMACS: Load = Load::Files(MACOS_EMACS_FILES);
const LINUX_ZED: Load = Load::Files(LINUX_ZED_FILES);
const MACOS_ZED: Load = Load::Files(MACOS_ZED_FILES);

/// The kill ring keys of the `Editor` block and the actions they run.
const EDITOR_KEYS: &[(&str, &str)] = &[
    ("ctrl-y", "emacs::Yank"),
    ("alt-y", "emacs::YankPop"),
    ("alt-shift-y", "emacs::BrowseKillRing"),
    ("ctrl-alt-k", "emacs::KillWholeLine"),
    ("ctrl-alt-w", "emacs::AppendNextKill"),
];

const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const TERMINAL: &[&str] = &["Workspace", "Pane", "Terminal"];
const CHAT_TERMINAL: &[&str] = &[
    "Workspace",
    "Pane",
    "ChatBuffer major_mode=chat-mode",
    "Terminal",
];
const ISEARCH: &[&str] = &["Workspace", "Isearch", "Editor mode=full"];
const STRIP_ISEARCH: &[&str] = &["Workspace", "Minibuffer", "Isearch", "Editor mode=full"];
const KILL_RING: &[&str] = &["Workspace", "KillRing", "Editor"];
const STRIP_KILL_RING: &[&str] = &["Workspace", "Minibuffer", "KillRing", "Editor"];

/// Every action of the `emacs` namespace: none of them runs from a terminal.
const EMACS_ACTIONS: &[&str] = &[
    "emacs::AppendNextKill",
    "emacs::BackwardKillWord",
    "emacs::BackwardSentence",
    "emacs::BackwardSexp",
    "emacs::BackwardWord",
    "emacs::BeginningOfBuffer",
    "emacs::BrowseKillRing",
    "emacs::CapitalizePreviousWord",
    "emacs::CapitalizeWord",
    "emacs::ClearRectangle",
    "emacs::CommentDwim",
    "emacs::ContractRegion",
    "emacs::CopyFromAbove",
    "emacs::CopyRectangleAsKill",
    "emacs::CopyRegionOrLine",
    "emacs::DabbrevExpand",
    "emacs::DeleteBlankLines",
    "emacs::DeleteHorizontalSpace",
    "emacs::DeleteRectangle",
    "emacs::DigitArgument",
    "emacs::DowncasePreviousWord",
    "emacs::DowncaseWord",
    "emacs::DuplicateAndComment",
    "emacs::DuplicateLine",
    "emacs::EndOfBuffer",
    "emacs::ExchangePointAndMark",
    "emacs::ExpandRegion",
    "emacs::ForwardSentence",
    "emacs::ForwardSexp",
    "emacs::ForwardWord",
    "emacs::GotoLine",
    "emacs::GotoStackBack",
    "emacs::GotoStackForward",
    "emacs::GotoStackPush",
    "emacs::Ignore",
    "emacs::JustOneSpace",
    "emacs::KeepRectangle",
    "emacs::KeyboardQuit",
    "emacs::KillLine",
    "emacs::KillRectangle",
    "emacs::KillRegionOrLine",
    "emacs::KillSentence",
    "emacs::KillWholeLine",
    "emacs::KillWord",
    "emacs::MarkParagraph",
    "emacs::MarkSexp",
    "emacs::MarkWord",
    "emacs::MoveLineDown",
    "emacs::MoveLineUp",
    "emacs::NegativeArgument",
    "emacs::OpenLine",
    "emacs::OpenRectangle",
    "emacs::PopGlobalMark",
    "emacs::PopMark",
    "emacs::Recenter",
    "emacs::RectangleMarkMode",
    "emacs::Reposition",
    "emacs::SetMarkCommand",
    "emacs::StringRectangle",
    "emacs::SymbolJumpNext",
    "emacs::SymbolJumpPrev",
    "emacs::SymbolOverlayPut",
    "emacs::SymbolOverlayRemoveAll",
    "emacs::ToggleMetaKey",
    "emacs::TransposeChars",
    "emacs::TransposeLines",
    "emacs::TransposeWords",
    "emacs::TransposeWordsReverse",
    "emacs::UniversalArgument",
    "emacs::UpcasePreviousWord",
    "emacs::UpcaseWord",
    "emacs::XrefFindDefinitions",
    "emacs::XrefFindImplementations",
    "emacs::XrefHistoryList",
    "emacs::Yank",
    "emacs::YankPop",
    "emacs::YankRectangle",
    "emacs::ZapBackToChar",
    "emacs::ZapBackUpToChar",
    "emacs::ZapToChar",
    "emacs::ZapUpToChar",
];

fn row(load: Load, contexts: &'static [&'static str], keys: &'static str, expect: Expect) -> Row {
    Row {
        load,
        contexts,
        keys,
        expect,
    }
}

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    for emacs in [LINUX_EMACS, MACOS_EMACS] {
        for &(keys, action) in EDITOR_KEYS {
            rows.push(row(emacs, EDITOR, keys, Expect::First(action)));
        }
    }
    // Zed binds these in editors; the Emacs base takes them over there.
    rows.push(row(
        LINUX_ZED,
        EDITOR,
        "alt-y",
        Expect::First("git::StageAndNext"),
    ));
    // ctrl-alt-y keeps Zed's binding in editors.
    rows.push(row(
        LINUX_EMACS,
        EDITOR,
        "ctrl-alt-y",
        Expect::First("git::ToggleStaged"),
    ));
    for load in [LINUX_EMACS, MACOS_EMACS, LINUX_ZED, MACOS_ZED] {
        for contexts in [TERMINAL, CHAT_TERMINAL] {
            for &(keys, _) in EDITOR_KEYS {
                rows.push(row(load, contexts, keys, Expect::NoneOf(EMACS_ACTIONS)));
            }
        }
    }
    for emacs in [LINUX_EMACS, MACOS_EMACS] {
        for contexts in [ISEARCH, STRIP_ISEARCH] {
            rows.push(row(
                emacs,
                contexts,
                "ctrl-y",
                Expect::First("isearch::YankKill"),
            ));
        }
        for contexts in [KILL_RING, STRIP_KILL_RING] {
            for (keys, action) in [
                ("alt-n", "minibuffer::SelectNext"),
                ("alt-p", "minibuffer::SelectPrev"),
            ] {
                rows.push(row(emacs, contexts, keys, Expect::First(action)));
            }
        }
    }
    rows
}

#[gpui::test]
fn every_emacs_action_is_in_the_namespace_list(cx: &mut TestAppContext) {
    harness::init(cx);
    cx.update(|cx| {
        for name in cx.all_action_names() {
            if name.starts_with("emacs::") {
                assert!(
                    EMACS_ACTIONS.contains(name),
                    "{name} is missing from EMACS_ACTIONS"
                );
            }
        }
    });
}

#[gpui::test]
fn the_kill_ring_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "kill_ring_keymap_tests", &rows);
    harness::check_census(cx, "kill_ring_keymap_tests", &rows);
}

fn keymap_of(files: Files, cx: &TestAppContext) -> Keymap {
    cx.update(|cx| {
        let mut all = Vec::new();
        for &(path, source) in files {
            all.extend(
                settings::KeymapFile::load_asset(path, Some(source), cx)
                    .unwrap_or_else(|error| panic!("{path}: {error}")),
            );
        }
        Keymap::new(all)
    })
}

/// A terminal gets what Zed's own keymap gives it: the Emacs base changes nothing there.
#[gpui::test]
fn terminals_keep_receiving_the_kill_ring_keys(cx: &mut TestAppContext) {
    harness::init(cx);
    for (emacs, zed) in [
        (LINUX_EMACS_FILES, LINUX_ZED_FILES),
        (MACOS_EMACS_FILES, MACOS_ZED_FILES),
    ] {
        let emacs_keymap = keymap_of(emacs, cx);
        let zed_keymap = keymap_of(zed, cx);
        for contexts in [TERMINAL, CHAT_TERMINAL] {
            for (input, _) in EDITOR_KEYS {
                assert_eq!(
                    harness::resolve(&emacs_keymap, input, contexts).0,
                    harness::resolve(&zed_keymap, input, contexts).0,
                    "{}: {input} in {contexts:?}",
                    emacs[1].0
                );
            }
        }
    }
}

#[gpui::test]
fn the_default_settings_open_the_kill_ring_browser_in_the_strip(cx: &mut TestAppContext) {
    harness::init(cx);
    cx.update(|cx| {
        bongos_minibuffer::init(cx);
        assert!(workspace::routes_to_minibuffer("kill_ring", cx));
    });
}
