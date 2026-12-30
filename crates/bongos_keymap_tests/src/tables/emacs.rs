//! The Emacs base keymap itself: every command key and what it runs in an editor (and in mark mode),
//! the conflicts it wins inside editors, the keys it leaves alone, the reserved keys and the
//! terminals. The rows load the shipped Linux and macOS files as `load_default_keymap` does. The
//! checks a row cannot say (the action inputs, comparing two keymaps, the registered action names,
//! the reserved keys and the notification commands) are the tests after the table. The macOS
//! keystroke shapes (`window::emacs`) and the switch-off of the base keymap through the settings
//! (`emacs_key_window_tests`, which need the app's keymap loader) stay in their own tests.

use gpui::{KeyBinding, Keymap, TestAppContext};
use settings::{BaseKeymap, KeybindSource, KeymapFile, MetaModifier};

use crate::harness::{self, Expect, Load, Platform, Row};

/// A platform's default keymap, its Emacs base keymap and its specific overrides.
const LINUX_EMACS_FILES: &[(&str, KeybindSource)] = &[
    ("keymaps/default-linux.json", KeybindSource::Default),
    ("keymaps/linux/emacs.json", KeybindSource::Base),
    ("keymaps/specific-overrides.json", KeybindSource::Default),
];
const MACOS_EMACS_FILES: &[(&str, KeybindSource)] = &[
    ("keymaps/default-macos.json", KeybindSource::Default),
    ("keymaps/macos/emacs.json", KeybindSource::Base),
    (
        "keymaps/specific-overrides-macos.json",
        KeybindSource::Default,
    ),
];
/// The same without the Emacs base.
const LINUX_ZED_FILES: &[(&str, KeybindSource)] = &[
    ("keymaps/default-linux.json", KeybindSource::Default),
    ("keymaps/specific-overrides.json", KeybindSource::Default),
];
const MACOS_ZED_FILES: &[(&str, KeybindSource)] = &[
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

/// Both platforms: the Emacs files, the Emacs base's own file and the files without the base.
const PLATFORMS: [(&[(&str, KeybindSource)], &[(&str, KeybindSource)], &str); 2] = [
    (
        LINUX_EMACS_FILES,
        LINUX_ZED_FILES,
        "keymaps/linux/emacs.json",
    ),
    (
        MACOS_EMACS_FILES,
        MACOS_ZED_FILES,
        "keymaps/macos/emacs.json",
    ),
];

/// The Emacs and VS Code profiles on Linux, as the settings select them.
const EMACS_PROFILE: Load = Load::Profile {
    base: BaseKeymap::Emacs,
    vim: false,
    platform: Platform::Linux,
    meta: MetaModifier::Alt,
};
const VSCODE_PROFILE: Load = Load::Profile {
    base: BaseKeymap::VSCode,
    vim: false,
    platform: Platform::Linux,
    meta: MetaModifier::Alt,
};

/// Keymaps of one or two bindings on the Option and Meta chords, for the keystroke shapes of the
/// macOS tests (`window::emacs`), which feed the same chords with the `key_char` macOS reports.
const NONE: &[&str] = &[];
const ONE_ALT_SHIFT_U: Load =
    Load::FilesWithHost(&[], r#"[{"bindings": {"alt-shift-u": "menu::Cancel"}}]"#);
const ONE_ALT_SHIFT_Z: Load =
    Load::FilesWithHost(&[], r#"[{"bindings": {"alt-shift-z": "menu::Cancel"}}]"#);
const ONE_CTRL_ALT_SHIFT_Z: Load = Load::FilesWithHost(
    &[],
    r#"[{"bindings": {"ctrl-alt-shift-z": "menu::Cancel"}}]"#,
);
const ONE_ALT_F: Load = Load::FilesWithHost(&[], r#"[{"bindings": {"alt-f": "menu::Cancel"}}]"#);
const ONE_ALT_U: Load = Load::FilesWithHost(&[], r#"[{"bindings": {"alt-u": "menu::Cancel"}}]"#);
const ONE_U: Load = Load::FilesWithHost(&[], r#"[{"bindings": {"u": "menu::Cancel"}}]"#);
const TWO: Load = Load::FilesWithHost(
    &[],
    r#"[{"bindings": {"alt-shift-u": "menu::Cancel", "alt-u": "menu::Confirm"}}]"#,
);

const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const MARK_MODE_EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full selection_mode"];
const PANE: &[&str] = &["Workspace", "Pane"];
const PANE_PROJECT: &[&str] = &["Workspace", "Pane", "ProjectPanel"];
const TERMINAL: &[&str] = &["Workspace", "Pane", "Terminal"];
const CHAT_TERMINAL: &[&str] = &[
    "Workspace",
    "Pane",
    "ChatBuffer major_mode=chat-mode",
    "Terminal",
];
/// A picker's query editor is an editor in single-line mode.
const QUERY_EDITOR: &[&str] = &["Workspace", "Modal", "Picker", "Editor mode=single_line"];
const GIT_PANEL: &[&str] = &["Workspace", "Pane", "GitPanel"];

/// The actions of the prefix argument and open line, which only full editors have.
const PREFIX_ACTIONS: &[&str] = &[
    "emacs::UniversalArgument",
    "emacs::DigitArgument",
    "emacs::NegativeArgument",
    "emacs::OpenLine",
];

/// Keys where the Emacs action replaces Zed's inside editors, with Zed's Linux action in an
/// editor without the Emacs base (`None` where Zed's key is a chord prefix there).
const CONFLICTS: &[(&str, &str, Option<&str>)] = &[
    ("ctrl-k", "emacs::KillLine", None),
    (
        "ctrl-w",
        "emacs::KillRegionOrLine",
        Some("pane::CloseActiveItem"),
    ),
    ("ctrl-l", "emacs::Recenter", Some("editor::SelectLine")),
    (
        "ctrl-t",
        "emacs::TransposeChars",
        Some("project_symbols::Toggle"),
    ),
    (
        "ctrl-=",
        "emacs::ExpandRegion",
        Some("bongos::IncreaseBufferFontSize"),
    ),
    (
        "ctrl--",
        "emacs::ContractRegion",
        Some("bongos::DecreaseBufferFontSize"),
    ),
    ("alt-up", "emacs::MoveLineUp", Some("editor::MoveLineUp")),
];

/// Every key of the base and per-command tables and the action it runs in an editor.
pub const EDITOR_KEYS: &[(&str, &str)] = &[
    ("ctrl-g", "emacs::KeyboardQuit"),
    ("ctrl-a", "editor::MoveToBeginningOfLine"),
    ("ctrl-e", "editor::MoveToEndOfLine"),
    ("alt-f", "emacs::ForwardWord"),
    ("alt-b", "emacs::BackwardWord"),
    ("alt-d", "emacs::KillWord"),
    ("alt-backspace", "emacs::BackwardKillWord"),
    ("alt-delete", "emacs::BackwardKillWord"),
    ("alt-u", "emacs::UpcaseWord"),
    ("alt-l", "emacs::DowncaseWord"),
    ("alt-c", "emacs::CapitalizeWord"),
    ("alt-shift-u", "emacs::UpcasePreviousWord"),
    ("alt-shift-l", "emacs::DowncasePreviousWord"),
    ("alt-shift-c", "emacs::CapitalizePreviousWord"),
    ("alt-t", "emacs::TransposeWords"),
    ("alt-shift-t", "emacs::TransposeWordsReverse"),
    ("ctrl-t", "emacs::TransposeChars"),
    ("ctrl-x ctrl-t", "emacs::TransposeLines"),
    ("alt-up", "emacs::MoveLineUp"),
    ("alt-down", "emacs::MoveLineDown"),
    ("ctrl-c y", "emacs::DuplicateLine"),
    ("ctrl-c Y", "emacs::DuplicateAndComment"),
    ("ctrl-c ;", "emacs::CommentDwim"),
    ("ctrl-c a", "emacs::CopyFromAbove"),
    ("ctrl-backspace", "emacs::DeleteHorizontalSpace"),
    ("alt-space", "emacs::JustOneSpace"),
    ("ctrl-x ctrl-o", "emacs::DeleteBlankLines"),
    ("alt-z", "emacs::ZapToChar"),
    ("alt-shift-z", "emacs::ZapUpToChar"),
    ("ctrl-alt-z", "emacs::ZapBackToChar"),
    ("ctrl-alt-shift-z", "emacs::ZapBackUpToChar"),
    ("ctrl-k", "emacs::KillLine"),
    ("ctrl-w", "emacs::KillRegionOrLine"),
    ("alt-w", "emacs::CopyRegionOrLine"),
    ("ctrl-l", "emacs::Recenter"),
    ("alt-r", "emacs::Reposition"),
    ("alt-g g", "emacs::GotoLine"),
    ("alt-g alt-g", "emacs::GotoLine"),
    ("ctrl-=", "emacs::ExpandRegion"),
    ("ctrl--", "emacs::ContractRegion"),
    ("ctrl-y", "emacs::Yank"),
    ("alt-y", "emacs::YankPop"),
    ("alt-shift-y", "emacs::BrowseKillRing"),
    ("ctrl-alt-k", "emacs::KillWholeLine"),
    ("ctrl-alt-w", "emacs::AppendNextKill"),
    ("ctrl-space", "emacs::SetMarkCommand"),
    ("ctrl-@", "emacs::SetMarkCommand"),
    ("ctrl-.", "emacs::SetMarkCommand"),
    ("ctrl-x ctrl-space", "emacs::PopMark"),
    ("ctrl-x ctrl-x", "emacs::ExchangePointAndMark"),
    ("ctrl-x space", "emacs::RectangleMarkMode"),
    ("ctrl-x r alt-w", "emacs::CopyRectangleAsKill"),
    ("ctrl-x r k", "emacs::KillRectangle"),
    ("ctrl-x r d", "emacs::DeleteRectangle"),
    ("ctrl-x r o", "emacs::OpenRectangle"),
    ("ctrl-x r c", "emacs::ClearRectangle"),
    ("ctrl-x r t", "emacs::StringRectangle"),
    ("ctrl-x r y", "emacs::YankRectangle"),
    ("ctrl-x r shift-k", "emacs::KeepRectangle"),
    ("alt-<", "emacs::BeginningOfBuffer"),
    ("alt->", "emacs::EndOfBuffer"),
    ("alt-.", "emacs::XrefFindDefinitions"),
    ("ctrl-u", "emacs::UniversalArgument"),
    ("alt--", "emacs::NegativeArgument"),
    ("ctrl-o", "emacs::OpenLine"),
    ("alt-n", "emacs::SymbolJumpNext"),
    ("alt-p", "emacs::SymbolJumpPrev"),
    ("alt-i", "emacs::SymbolOverlayPut"),
    ("alt-shift-i", "emacs::SymbolOverlayRemoveAll"),
];
const UNBOUND: [&str; 18] = [
    "emacs::ToggleMetaKey",
    "emacs::ForwardSexp",
    "emacs::BackwardSexp",
    "emacs::MarkParagraph",
    "emacs::MarkWord",
    "emacs::MarkSexp",
    "emacs::DabbrevExpand",
    "emacs::Ignore",
    "emacs::ForwardSentence",
    "emacs::BackwardSentence",
    "emacs::KillSentence",
    "emacs::GotoStackBack",
    "emacs::GotoStackForward",
    "emacs::GotoStackPush",
    "emacs::XrefHistoryList",
    "emacs::PopGlobalMark",
    "emacs::XrefFindImplementations",
    "emacs::DigitArgument",
];
/// Every `emacs::` action: the editor keys' actions and the unbound ones.
const ALL_EMACS: &[&str] = &[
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

pub const ROWS: &[Row] = &[
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-g",
        expect: Expect::First("emacs::KeyboardQuit"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-g",
        expect: Expect::First("emacs::KeyboardQuit"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-a",
        expect: Expect::First("editor::MoveToBeginningOfLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-a",
        expect: Expect::First("editor::SelectToBeginningOfLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-e",
        expect: Expect::First("editor::MoveToEndOfLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-e",
        expect: Expect::First("editor::SelectToEndOfLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-f",
        expect: Expect::First("emacs::ForwardWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-f",
        expect: Expect::First("emacs::ForwardWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-b",
        expect: Expect::First("emacs::BackwardWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-b",
        expect: Expect::First("emacs::BackwardWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-d",
        expect: Expect::First("emacs::KillWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-d",
        expect: Expect::First("emacs::KillWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-backspace",
        expect: Expect::First("emacs::BackwardKillWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-backspace",
        expect: Expect::First("emacs::BackwardKillWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-delete",
        expect: Expect::First("emacs::BackwardKillWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-delete",
        expect: Expect::First("emacs::BackwardKillWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-u",
        expect: Expect::First("emacs::UpcaseWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-u",
        expect: Expect::First("emacs::UpcaseWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-l",
        expect: Expect::First("emacs::DowncaseWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-l",
        expect: Expect::First("emacs::DowncaseWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-c",
        expect: Expect::First("emacs::CapitalizeWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-c",
        expect: Expect::First("emacs::CapitalizeWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-shift-u",
        expect: Expect::First("emacs::UpcasePreviousWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-shift-u",
        expect: Expect::First("emacs::UpcasePreviousWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-shift-l",
        expect: Expect::First("emacs::DowncasePreviousWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-shift-l",
        expect: Expect::First("emacs::DowncasePreviousWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-shift-c",
        expect: Expect::First("emacs::CapitalizePreviousWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-shift-c",
        expect: Expect::First("emacs::CapitalizePreviousWord"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-t",
        expect: Expect::First("emacs::TransposeWords"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-t",
        expect: Expect::First("emacs::TransposeWords"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-shift-t",
        expect: Expect::First("emacs::TransposeWordsReverse"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-shift-t",
        expect: Expect::First("emacs::TransposeWordsReverse"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-t",
        expect: Expect::First("emacs::TransposeChars"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-t",
        expect: Expect::First("emacs::TransposeChars"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x ctrl-t",
        expect: Expect::First("emacs::TransposeLines"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x ctrl-t",
        expect: Expect::First("emacs::TransposeLines"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-up",
        expect: Expect::First("emacs::MoveLineUp"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-up",
        expect: Expect::First("emacs::MoveLineUp"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-down",
        expect: Expect::First("emacs::MoveLineDown"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-down",
        expect: Expect::First("emacs::MoveLineDown"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-c y",
        expect: Expect::First("emacs::DuplicateLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-c y",
        expect: Expect::First("emacs::DuplicateLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-c Y",
        expect: Expect::First("emacs::DuplicateAndComment"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-c Y",
        expect: Expect::First("emacs::DuplicateAndComment"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-c ;",
        expect: Expect::First("emacs::CommentDwim"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-c ;",
        expect: Expect::First("emacs::CommentDwim"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-c a",
        expect: Expect::First("emacs::CopyFromAbove"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-c a",
        expect: Expect::First("emacs::CopyFromAbove"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-backspace",
        expect: Expect::First("emacs::DeleteHorizontalSpace"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-backspace",
        expect: Expect::First("emacs::DeleteHorizontalSpace"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-space",
        expect: Expect::First("emacs::JustOneSpace"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-space",
        expect: Expect::First("emacs::JustOneSpace"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x ctrl-o",
        expect: Expect::First("emacs::DeleteBlankLines"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x ctrl-o",
        expect: Expect::First("emacs::DeleteBlankLines"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-z",
        expect: Expect::First("emacs::ZapToChar"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-z",
        expect: Expect::First("emacs::ZapToChar"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-shift-z",
        expect: Expect::First("emacs::ZapUpToChar"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-shift-z",
        expect: Expect::First("emacs::ZapUpToChar"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-alt-z",
        expect: Expect::First("emacs::ZapBackToChar"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-alt-z",
        expect: Expect::First("emacs::ZapBackToChar"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-alt-shift-z",
        expect: Expect::First("emacs::ZapBackUpToChar"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-alt-shift-z",
        expect: Expect::First("emacs::ZapBackUpToChar"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-k",
        expect: Expect::First("emacs::KillLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-k",
        expect: Expect::First("emacs::KillLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-w",
        expect: Expect::First("emacs::KillRegionOrLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-w",
        expect: Expect::First("emacs::KillRegionOrLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-w",
        expect: Expect::First("emacs::CopyRegionOrLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-w",
        expect: Expect::First("emacs::CopyRegionOrLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-l",
        expect: Expect::First("emacs::Recenter"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-l",
        expect: Expect::First("emacs::Recenter"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-r",
        expect: Expect::First("emacs::Reposition"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-r",
        expect: Expect::First("emacs::Reposition"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-g g",
        expect: Expect::First("emacs::GotoLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-g g",
        expect: Expect::First("emacs::GotoLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-g alt-g",
        expect: Expect::First("emacs::GotoLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-g alt-g",
        expect: Expect::First("emacs::GotoLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-=",
        expect: Expect::First("emacs::ExpandRegion"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-=",
        expect: Expect::First("emacs::ExpandRegion"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl--",
        expect: Expect::First("emacs::ContractRegion"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl--",
        expect: Expect::First("emacs::ContractRegion"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-y",
        expect: Expect::First("emacs::Yank"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-y",
        expect: Expect::First("emacs::Yank"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-y",
        expect: Expect::First("emacs::YankPop"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-y",
        expect: Expect::First("emacs::YankPop"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-shift-y",
        expect: Expect::First("emacs::BrowseKillRing"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-shift-y",
        expect: Expect::First("emacs::BrowseKillRing"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-alt-k",
        expect: Expect::First("emacs::KillWholeLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-alt-k",
        expect: Expect::First("emacs::KillWholeLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-alt-w",
        expect: Expect::First("emacs::AppendNextKill"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-alt-w",
        expect: Expect::First("emacs::AppendNextKill"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-space",
        expect: Expect::First("emacs::SetMarkCommand"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-space",
        expect: Expect::First("emacs::SetMarkCommand"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-@",
        expect: Expect::First("emacs::SetMarkCommand"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-@",
        expect: Expect::First("emacs::SetMarkCommand"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-.",
        expect: Expect::First("emacs::SetMarkCommand"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-.",
        expect: Expect::First("emacs::SetMarkCommand"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x ctrl-space",
        expect: Expect::First("emacs::PopMark"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x ctrl-space",
        expect: Expect::First("emacs::PopMark"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x ctrl-x",
        expect: Expect::First("emacs::ExchangePointAndMark"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x ctrl-x",
        expect: Expect::First("emacs::ExchangePointAndMark"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x space",
        expect: Expect::First("emacs::RectangleMarkMode"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x space",
        expect: Expect::First("emacs::RectangleMarkMode"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x r alt-w",
        expect: Expect::First("emacs::CopyRectangleAsKill"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x r alt-w",
        expect: Expect::First("emacs::CopyRectangleAsKill"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x r k",
        expect: Expect::First("emacs::KillRectangle"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x r k",
        expect: Expect::First("emacs::KillRectangle"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x r d",
        expect: Expect::First("emacs::DeleteRectangle"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x r d",
        expect: Expect::First("emacs::DeleteRectangle"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x r o",
        expect: Expect::First("emacs::OpenRectangle"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x r o",
        expect: Expect::First("emacs::OpenRectangle"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x r c",
        expect: Expect::First("emacs::ClearRectangle"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x r c",
        expect: Expect::First("emacs::ClearRectangle"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x r t",
        expect: Expect::First("emacs::StringRectangle"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x r t",
        expect: Expect::First("emacs::StringRectangle"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x r y",
        expect: Expect::First("emacs::YankRectangle"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x r y",
        expect: Expect::First("emacs::YankRectangle"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x r shift-k",
        expect: Expect::First("emacs::KeepRectangle"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x r shift-k",
        expect: Expect::First("emacs::KeepRectangle"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-<",
        expect: Expect::First("emacs::BeginningOfBuffer"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-<",
        expect: Expect::First("editor::SelectToBeginning"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt->",
        expect: Expect::First("emacs::EndOfBuffer"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt->",
        expect: Expect::First("editor::SelectToEnd"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-.",
        expect: Expect::First("emacs::XrefFindDefinitions"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-.",
        expect: Expect::First("emacs::XrefFindDefinitions"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-u",
        expect: Expect::First("emacs::UniversalArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-u",
        expect: Expect::First("emacs::UniversalArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt--",
        expect: Expect::First("emacs::NegativeArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt--",
        expect: Expect::First("emacs::NegativeArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-o",
        expect: Expect::First("emacs::OpenLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-o",
        expect: Expect::First("emacs::OpenLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-n",
        expect: Expect::First("emacs::SymbolJumpNext"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-n",
        expect: Expect::First("emacs::SymbolJumpNext"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-p",
        expect: Expect::First("emacs::SymbolJumpPrev"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-p",
        expect: Expect::First("emacs::SymbolJumpPrev"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-i",
        expect: Expect::First("emacs::SymbolOverlayPut"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-i",
        expect: Expect::First("emacs::SymbolOverlayPut"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-shift-i",
        expect: Expect::First("emacs::SymbolOverlayRemoveAll"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-shift-i",
        expect: Expect::First("emacs::SymbolOverlayRemoveAll"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-g",
        expect: Expect::First("emacs::KeyboardQuit"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-g",
        expect: Expect::First("emacs::KeyboardQuit"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-a",
        expect: Expect::First("editor::MoveToBeginningOfLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-a",
        expect: Expect::First("editor::SelectToBeginningOfLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-e",
        expect: Expect::First("editor::MoveToEndOfLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-e",
        expect: Expect::First("editor::SelectToEndOfLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-f",
        expect: Expect::First("emacs::ForwardWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-f",
        expect: Expect::First("emacs::ForwardWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-b",
        expect: Expect::First("emacs::BackwardWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-b",
        expect: Expect::First("emacs::BackwardWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-d",
        expect: Expect::First("emacs::KillWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-d",
        expect: Expect::First("emacs::KillWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-backspace",
        expect: Expect::First("emacs::BackwardKillWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-backspace",
        expect: Expect::First("emacs::BackwardKillWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-delete",
        expect: Expect::First("emacs::BackwardKillWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-delete",
        expect: Expect::First("emacs::BackwardKillWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-u",
        expect: Expect::First("emacs::UpcaseWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-u",
        expect: Expect::First("emacs::UpcaseWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-l",
        expect: Expect::First("emacs::DowncaseWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-l",
        expect: Expect::First("emacs::DowncaseWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-c",
        expect: Expect::First("emacs::CapitalizeWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-c",
        expect: Expect::First("emacs::CapitalizeWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-shift-u",
        expect: Expect::First("emacs::UpcasePreviousWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-shift-u",
        expect: Expect::First("emacs::UpcasePreviousWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-shift-l",
        expect: Expect::First("emacs::DowncasePreviousWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-shift-l",
        expect: Expect::First("emacs::DowncasePreviousWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-shift-c",
        expect: Expect::First("emacs::CapitalizePreviousWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-shift-c",
        expect: Expect::First("emacs::CapitalizePreviousWord"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-t",
        expect: Expect::First("emacs::TransposeWords"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-t",
        expect: Expect::First("emacs::TransposeWords"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-shift-t",
        expect: Expect::First("emacs::TransposeWordsReverse"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-shift-t",
        expect: Expect::First("emacs::TransposeWordsReverse"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-t",
        expect: Expect::First("emacs::TransposeChars"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-t",
        expect: Expect::First("emacs::TransposeChars"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x ctrl-t",
        expect: Expect::First("emacs::TransposeLines"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x ctrl-t",
        expect: Expect::First("emacs::TransposeLines"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-up",
        expect: Expect::First("emacs::MoveLineUp"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-up",
        expect: Expect::First("emacs::MoveLineUp"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-down",
        expect: Expect::First("emacs::MoveLineDown"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-down",
        expect: Expect::First("emacs::MoveLineDown"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-c y",
        expect: Expect::First("emacs::DuplicateLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-c y",
        expect: Expect::First("emacs::DuplicateLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-c Y",
        expect: Expect::First("emacs::DuplicateAndComment"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-c Y",
        expect: Expect::First("emacs::DuplicateAndComment"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-c ;",
        expect: Expect::First("emacs::CommentDwim"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-c ;",
        expect: Expect::First("emacs::CommentDwim"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-c a",
        expect: Expect::First("emacs::CopyFromAbove"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-c a",
        expect: Expect::First("emacs::CopyFromAbove"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-backspace",
        expect: Expect::First("emacs::DeleteHorizontalSpace"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-backspace",
        expect: Expect::First("emacs::DeleteHorizontalSpace"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-space",
        expect: Expect::First("emacs::JustOneSpace"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-space",
        expect: Expect::First("emacs::JustOneSpace"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x ctrl-o",
        expect: Expect::First("emacs::DeleteBlankLines"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x ctrl-o",
        expect: Expect::First("emacs::DeleteBlankLines"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-z",
        expect: Expect::First("emacs::ZapToChar"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-z",
        expect: Expect::First("emacs::ZapToChar"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-shift-z",
        expect: Expect::First("emacs::ZapUpToChar"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-shift-z",
        expect: Expect::First("emacs::ZapUpToChar"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-alt-z",
        expect: Expect::First("emacs::ZapBackToChar"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-alt-z",
        expect: Expect::First("emacs::ZapBackToChar"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-alt-shift-z",
        expect: Expect::First("emacs::ZapBackUpToChar"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-alt-shift-z",
        expect: Expect::First("emacs::ZapBackUpToChar"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-k",
        expect: Expect::First("emacs::KillLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-k",
        expect: Expect::First("emacs::KillLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-w",
        expect: Expect::First("emacs::KillRegionOrLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-w",
        expect: Expect::First("emacs::KillRegionOrLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-w",
        expect: Expect::First("emacs::CopyRegionOrLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-w",
        expect: Expect::First("emacs::CopyRegionOrLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-l",
        expect: Expect::First("emacs::Recenter"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-l",
        expect: Expect::First("emacs::Recenter"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-r",
        expect: Expect::First("emacs::Reposition"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-r",
        expect: Expect::First("emacs::Reposition"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-g g",
        expect: Expect::First("emacs::GotoLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-g g",
        expect: Expect::First("emacs::GotoLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-g alt-g",
        expect: Expect::First("emacs::GotoLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-g alt-g",
        expect: Expect::First("emacs::GotoLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-=",
        expect: Expect::First("emacs::ExpandRegion"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-=",
        expect: Expect::First("emacs::ExpandRegion"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl--",
        expect: Expect::First("emacs::ContractRegion"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl--",
        expect: Expect::First("emacs::ContractRegion"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-y",
        expect: Expect::First("emacs::Yank"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-y",
        expect: Expect::First("emacs::Yank"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-y",
        expect: Expect::First("emacs::YankPop"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-y",
        expect: Expect::First("emacs::YankPop"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-shift-y",
        expect: Expect::First("emacs::BrowseKillRing"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-shift-y",
        expect: Expect::First("emacs::BrowseKillRing"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-alt-k",
        expect: Expect::First("emacs::KillWholeLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-alt-k",
        expect: Expect::First("emacs::KillWholeLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-alt-w",
        expect: Expect::First("emacs::AppendNextKill"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-alt-w",
        expect: Expect::First("emacs::AppendNextKill"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-space",
        expect: Expect::First("emacs::SetMarkCommand"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-space",
        expect: Expect::First("emacs::SetMarkCommand"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-@",
        expect: Expect::First("emacs::SetMarkCommand"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-@",
        expect: Expect::First("emacs::SetMarkCommand"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-.",
        expect: Expect::First("emacs::SetMarkCommand"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-.",
        expect: Expect::First("emacs::SetMarkCommand"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x ctrl-space",
        expect: Expect::First("emacs::PopMark"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x ctrl-space",
        expect: Expect::First("emacs::PopMark"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x ctrl-x",
        expect: Expect::First("emacs::ExchangePointAndMark"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x ctrl-x",
        expect: Expect::First("emacs::ExchangePointAndMark"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x space",
        expect: Expect::First("emacs::RectangleMarkMode"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x space",
        expect: Expect::First("emacs::RectangleMarkMode"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x r alt-w",
        expect: Expect::First("emacs::CopyRectangleAsKill"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x r alt-w",
        expect: Expect::First("emacs::CopyRectangleAsKill"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x r k",
        expect: Expect::First("emacs::KillRectangle"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x r k",
        expect: Expect::First("emacs::KillRectangle"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x r d",
        expect: Expect::First("emacs::DeleteRectangle"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x r d",
        expect: Expect::First("emacs::DeleteRectangle"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x r o",
        expect: Expect::First("emacs::OpenRectangle"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x r o",
        expect: Expect::First("emacs::OpenRectangle"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x r c",
        expect: Expect::First("emacs::ClearRectangle"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x r c",
        expect: Expect::First("emacs::ClearRectangle"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x r t",
        expect: Expect::First("emacs::StringRectangle"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x r t",
        expect: Expect::First("emacs::StringRectangle"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x r y",
        expect: Expect::First("emacs::YankRectangle"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x r y",
        expect: Expect::First("emacs::YankRectangle"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-x r shift-k",
        expect: Expect::First("emacs::KeepRectangle"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-x r shift-k",
        expect: Expect::First("emacs::KeepRectangle"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-<",
        expect: Expect::First("emacs::BeginningOfBuffer"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-<",
        expect: Expect::First("editor::SelectToBeginning"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt->",
        expect: Expect::First("emacs::EndOfBuffer"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt->",
        expect: Expect::First("editor::SelectToEnd"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-.",
        expect: Expect::First("emacs::XrefFindDefinitions"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-.",
        expect: Expect::First("emacs::XrefFindDefinitions"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-u",
        expect: Expect::First("emacs::UniversalArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-u",
        expect: Expect::First("emacs::UniversalArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt--",
        expect: Expect::First("emacs::NegativeArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt--",
        expect: Expect::First("emacs::NegativeArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-o",
        expect: Expect::First("emacs::OpenLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "ctrl-o",
        expect: Expect::First("emacs::OpenLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-n",
        expect: Expect::First("emacs::SymbolJumpNext"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-n",
        expect: Expect::First("emacs::SymbolJumpNext"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-p",
        expect: Expect::First("emacs::SymbolJumpPrev"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-p",
        expect: Expect::First("emacs::SymbolJumpPrev"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-i",
        expect: Expect::First("emacs::SymbolOverlayPut"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-i",
        expect: Expect::First("emacs::SymbolOverlayPut"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-shift-i",
        expect: Expect::First("emacs::SymbolOverlayRemoveAll"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-shift-i",
        expect: Expect::First("emacs::SymbolOverlayRemoveAll"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-0",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-1",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-2",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-3",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-4",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-5",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-6",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-7",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-8",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-9",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-0",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-1",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-2",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-3",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-4",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-5",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-6",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-7",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-8",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-9",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-0",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-1",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-2",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-3",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-4",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-5",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-6",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-7",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-8",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-9",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-0",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-1",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-2",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-3",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-4",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-5",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-6",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-7",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-8",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: MARK_MODE_EDITOR,
        keys: "alt-9",
        expect: Expect::First("emacs::DigitArgument"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: QUERY_EDITOR,
        keys: "ctrl-u",
        expect: Expect::NoneOf(PREFIX_ACTIONS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: QUERY_EDITOR,
        keys: "alt-1",
        expect: Expect::NoneOf(PREFIX_ACTIONS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: QUERY_EDITOR,
        keys: "alt-0",
        expect: Expect::NoneOf(PREFIX_ACTIONS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: QUERY_EDITOR,
        keys: "alt--",
        expect: Expect::NoneOf(PREFIX_ACTIONS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: QUERY_EDITOR,
        keys: "ctrl-o",
        expect: Expect::NoneOf(PREFIX_ACTIONS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: QUERY_EDITOR,
        keys: "ctrl-u",
        expect: Expect::NoneOf(PREFIX_ACTIONS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: QUERY_EDITOR,
        keys: "alt-1",
        expect: Expect::NoneOf(PREFIX_ACTIONS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: QUERY_EDITOR,
        keys: "alt-0",
        expect: Expect::NoneOf(PREFIX_ACTIONS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: QUERY_EDITOR,
        keys: "alt--",
        expect: Expect::NoneOf(PREFIX_ACTIONS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: QUERY_EDITOR,
        keys: "ctrl-o",
        expect: Expect::NoneOf(PREFIX_ACTIONS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE,
        keys: "alt-1",
        expect: Expect::First("pane::ActivateItem"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE,
        keys: "alt-2",
        expect: Expect::First("pane::ActivateItem"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE,
        keys: "alt-3",
        expect: Expect::First("pane::ActivateItem"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE,
        keys: "alt-4",
        expect: Expect::First("pane::ActivateItem"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE,
        keys: "alt-5",
        expect: Expect::First("pane::ActivateItem"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE,
        keys: "alt-6",
        expect: Expect::First("pane::ActivateItem"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE,
        keys: "alt-7",
        expect: Expect::First("pane::ActivateItem"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE,
        keys: "alt-8",
        expect: Expect::First("pane::ActivateItem"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE,
        keys: "alt-9",
        expect: Expect::First("pane::ActivateItem"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-k",
        expect: Expect::First("emacs::KillLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE,
        keys: "ctrl-k",
        expect: Expect::PendingAlone,
    },
    Row {
        load: LINUX_ZED,
        contexts: PANE,
        keys: "ctrl-k",
        expect: Expect::PendingAlone,
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE_PROJECT,
        keys: "ctrl-k",
        expect: Expect::PendingAlone,
    },
    Row {
        load: LINUX_ZED,
        contexts: PANE_PROJECT,
        keys: "ctrl-k",
        expect: Expect::PendingAlone,
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-w",
        expect: Expect::First("emacs::KillRegionOrLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE,
        keys: "ctrl-w",
        expect: Expect::First("pane::CloseActiveItem"),
    },
    Row {
        load: LINUX_ZED,
        contexts: PANE,
        keys: "ctrl-w",
        expect: Expect::First("pane::CloseActiveItem"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE_PROJECT,
        keys: "ctrl-w",
        expect: Expect::First("pane::CloseActiveItem"),
    },
    Row {
        load: LINUX_ZED,
        contexts: PANE_PROJECT,
        keys: "ctrl-w",
        expect: Expect::First("pane::CloseActiveItem"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-l",
        expect: Expect::First("emacs::Recenter"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE,
        keys: "ctrl-l",
        expect: Expect::Unbound,
    },
    Row {
        load: LINUX_ZED,
        contexts: PANE,
        keys: "ctrl-l",
        expect: Expect::Unbound,
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE_PROJECT,
        keys: "ctrl-l",
        expect: Expect::Unbound,
    },
    Row {
        load: LINUX_ZED,
        contexts: PANE_PROJECT,
        keys: "ctrl-l",
        expect: Expect::Unbound,
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-t",
        expect: Expect::First("emacs::TransposeChars"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE,
        keys: "ctrl-t",
        expect: Expect::First("project_symbols::Toggle"),
    },
    Row {
        load: LINUX_ZED,
        contexts: PANE,
        keys: "ctrl-t",
        expect: Expect::First("project_symbols::Toggle"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE_PROJECT,
        keys: "ctrl-t",
        expect: Expect::First("project_symbols::Toggle"),
    },
    Row {
        load: LINUX_ZED,
        contexts: PANE_PROJECT,
        keys: "ctrl-t",
        expect: Expect::First("project_symbols::Toggle"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-=",
        expect: Expect::First("emacs::ExpandRegion"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE,
        keys: "ctrl-=",
        expect: Expect::First("bongos::IncreaseBufferFontSize"),
    },
    Row {
        load: LINUX_ZED,
        contexts: PANE,
        keys: "ctrl-=",
        expect: Expect::First("bongos::IncreaseBufferFontSize"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE_PROJECT,
        keys: "ctrl-=",
        expect: Expect::First("bongos::IncreaseBufferFontSize"),
    },
    Row {
        load: LINUX_ZED,
        contexts: PANE_PROJECT,
        keys: "ctrl-=",
        expect: Expect::First("bongos::IncreaseBufferFontSize"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl--",
        expect: Expect::First("emacs::ContractRegion"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE,
        keys: "ctrl--",
        expect: Expect::First("bongos::DecreaseBufferFontSize"),
    },
    Row {
        load: LINUX_ZED,
        contexts: PANE,
        keys: "ctrl--",
        expect: Expect::First("bongos::DecreaseBufferFontSize"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE_PROJECT,
        keys: "ctrl--",
        expect: Expect::First("bongos::DecreaseBufferFontSize"),
    },
    Row {
        load: LINUX_ZED,
        contexts: PANE_PROJECT,
        keys: "ctrl--",
        expect: Expect::First("bongos::DecreaseBufferFontSize"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-up",
        expect: Expect::First("emacs::MoveLineUp"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE,
        keys: "alt-up",
        expect: Expect::Unbound,
    },
    Row {
        load: LINUX_ZED,
        contexts: PANE,
        keys: "alt-up",
        expect: Expect::Unbound,
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE_PROJECT,
        keys: "alt-up",
        expect: Expect::Unbound,
    },
    Row {
        load: LINUX_ZED,
        contexts: PANE_PROJECT,
        keys: "alt-up",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-k",
        expect: Expect::First("emacs::KillLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: PANE,
        keys: "ctrl-k",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_ZED,
        contexts: PANE,
        keys: "ctrl-k",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_EMACS,
        contexts: PANE_PROJECT,
        keys: "ctrl-k",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_ZED,
        contexts: PANE_PROJECT,
        keys: "ctrl-k",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-w",
        expect: Expect::First("emacs::KillRegionOrLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: PANE,
        keys: "ctrl-w",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_ZED,
        contexts: PANE,
        keys: "ctrl-w",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_EMACS,
        contexts: PANE_PROJECT,
        keys: "ctrl-w",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_ZED,
        contexts: PANE_PROJECT,
        keys: "ctrl-w",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-l",
        expect: Expect::First("emacs::Recenter"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: PANE,
        keys: "ctrl-l",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_ZED,
        contexts: PANE,
        keys: "ctrl-l",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_EMACS,
        contexts: PANE_PROJECT,
        keys: "ctrl-l",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_ZED,
        contexts: PANE_PROJECT,
        keys: "ctrl-l",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-t",
        expect: Expect::First("emacs::TransposeChars"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: PANE,
        keys: "ctrl-t",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_ZED,
        contexts: PANE,
        keys: "ctrl-t",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_EMACS,
        contexts: PANE_PROJECT,
        keys: "ctrl-t",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_ZED,
        contexts: PANE_PROJECT,
        keys: "ctrl-t",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-=",
        expect: Expect::First("emacs::ExpandRegion"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: PANE,
        keys: "ctrl-=",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_ZED,
        contexts: PANE,
        keys: "ctrl-=",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_EMACS,
        contexts: PANE_PROJECT,
        keys: "ctrl-=",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_ZED,
        contexts: PANE_PROJECT,
        keys: "ctrl-=",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl--",
        expect: Expect::First("emacs::ContractRegion"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: PANE,
        keys: "ctrl--",
        expect: Expect::First("pane::GoBack"),
    },
    Row {
        load: MACOS_ZED,
        contexts: PANE,
        keys: "ctrl--",
        expect: Expect::First("pane::GoBack"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: PANE_PROJECT,
        keys: "ctrl--",
        expect: Expect::First("pane::GoBack"),
    },
    Row {
        load: MACOS_ZED,
        contexts: PANE_PROJECT,
        keys: "ctrl--",
        expect: Expect::First("pane::GoBack"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "alt-up",
        expect: Expect::First("emacs::MoveLineUp"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: PANE,
        keys: "alt-up",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_ZED,
        contexts: PANE,
        keys: "alt-up",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_EMACS,
        contexts: PANE_PROJECT,
        keys: "alt-up",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_ZED,
        contexts: PANE_PROJECT,
        keys: "alt-up",
        expect: Expect::Unbound,
    },
    Row {
        load: LINUX_ZED,
        contexts: EDITOR,
        keys: "ctrl-k",
        expect: Expect::Pending,
    },
    Row {
        load: LINUX_ZED,
        contexts: EDITOR,
        keys: "ctrl-w",
        expect: Expect::First("pane::CloseActiveItem"),
    },
    Row {
        load: LINUX_ZED,
        contexts: EDITOR,
        keys: "ctrl-l",
        expect: Expect::First("editor::SelectLine"),
    },
    Row {
        load: LINUX_ZED,
        contexts: EDITOR,
        keys: "ctrl-t",
        expect: Expect::First("project_symbols::Toggle"),
    },
    Row {
        load: LINUX_ZED,
        contexts: EDITOR,
        keys: "ctrl-=",
        expect: Expect::First("bongos::IncreaseBufferFontSize"),
    },
    Row {
        load: LINUX_ZED,
        contexts: EDITOR,
        keys: "ctrl--",
        expect: Expect::First("bongos::DecreaseBufferFontSize"),
    },
    Row {
        load: LINUX_ZED,
        contexts: EDITOR,
        keys: "alt-up",
        expect: Expect::First("editor::MoveLineUp"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE,
        keys: "ctrl-k",
        expect: Expect::Pending,
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE,
        keys: "ctrl-k e",
        expect: Expect::First("pane::CloseItemsToTheLeft"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE,
        keys: "ctrl-w",
        expect: Expect::First("pane::CloseActiveItem"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-g",
        expect: Expect::First("terminal::SendKeystroke"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-a",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-e",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-f",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-b",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-d",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-backspace",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-delete",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-u",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-l",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-c",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-shift-u",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-shift-l",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-shift-c",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-t",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-shift-t",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-t",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x ctrl-t",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-up",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-down",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-c y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-c Y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-c ;",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-c a",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-backspace",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-space",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x ctrl-o",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-z",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-shift-z",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-alt-z",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-alt-shift-z",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-k",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-w",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-w",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-l",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-r",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-g g",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-g alt-g",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-=",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl--",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-shift-y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-alt-k",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-alt-w",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-space",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-@",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-.",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x ctrl-space",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x ctrl-x",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x space",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x r alt-w",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x r k",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x r d",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x r o",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x r c",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x r t",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x r y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x r shift-k",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-<",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt->",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-.",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-u",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt--",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-o",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-n",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-p",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-i",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: TERMINAL,
        keys: "alt-shift-i",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-g",
        expect: Expect::First("terminal::SendKeystroke"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-a",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-e",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-f",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-b",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-d",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-backspace",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-delete",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-u",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-l",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-c",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-shift-u",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-shift-l",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-shift-c",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-t",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-shift-t",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-t",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x ctrl-t",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-up",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-down",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-c y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-c Y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-c ;",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-c a",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-backspace",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-space",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x ctrl-o",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-z",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-shift-z",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-alt-z",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-alt-shift-z",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-k",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-w",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-w",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-l",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-r",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-g g",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-g alt-g",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-=",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl--",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-shift-y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-alt-k",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-alt-w",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-space",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-@",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-.",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x ctrl-space",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x ctrl-x",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x space",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x r alt-w",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x r k",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x r d",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x r o",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x r c",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x r t",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x r y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x r shift-k",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-<",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt->",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-.",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-u",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt--",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-o",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-n",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-p",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-i",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-shift-i",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-g",
        expect: Expect::First("terminal::SendKeystroke"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-a",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-e",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-f",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-b",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-d",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-backspace",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-delete",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-u",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-l",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-c",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-shift-u",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-shift-l",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-shift-c",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-t",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-shift-t",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-t",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x ctrl-t",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-up",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-down",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-c y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-c Y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-c ;",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-c a",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-backspace",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-space",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x ctrl-o",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-z",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-shift-z",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-alt-z",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-alt-shift-z",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-k",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-w",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-w",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-l",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-r",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-g g",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-g alt-g",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-=",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl--",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-shift-y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-alt-k",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-alt-w",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-space",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-@",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-.",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x ctrl-space",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x ctrl-x",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x space",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x r alt-w",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x r k",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x r d",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x r o",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x r c",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x r t",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x r y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x r shift-k",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-<",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt->",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-.",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-u",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt--",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "ctrl-o",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-n",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-p",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-i",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: TERMINAL,
        keys: "alt-shift-i",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-g",
        expect: Expect::First("terminal::SendKeystroke"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-a",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-e",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-f",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-b",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-d",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-backspace",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-delete",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-u",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-l",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-c",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-shift-u",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-shift-l",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-shift-c",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-t",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-shift-t",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-t",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x ctrl-t",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-up",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-down",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-c y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-c Y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-c ;",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-c a",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-backspace",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-space",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x ctrl-o",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-z",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-shift-z",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-alt-z",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-alt-shift-z",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-k",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-w",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-w",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-l",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-r",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-g g",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-g alt-g",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-=",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl--",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-shift-y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-alt-k",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-alt-w",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-space",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-@",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-.",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x ctrl-space",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x ctrl-x",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x space",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x r alt-w",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x r k",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x r d",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x r o",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x r c",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x r t",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x r y",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x r shift-k",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-<",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt->",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-.",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-u",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt--",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-o",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-n",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-p",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-i",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: MACOS_EMACS,
        contexts: CHAT_TERMINAL,
        keys: "alt-shift-i",
        expect: Expect::NoneOf(ALL_EMACS),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE,
        keys: "ctrl-g",
        expect: Expect::Contains("emacs::KeyboardQuit"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: PANE_PROJECT,
        keys: "ctrl-g",
        expect: Expect::Contains("emacs::KeyboardQuit"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: PANE,
        keys: "ctrl-g",
        expect: Expect::Contains("emacs::KeyboardQuit"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: PANE_PROJECT,
        keys: "ctrl-g",
        expect: Expect::Contains("emacs::KeyboardQuit"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: GIT_PANEL,
        keys: "ctrl-g",
        expect: Expect::Pending,
    },
    Row {
        load: MACOS_EMACS,
        contexts: GIT_PANEL,
        keys: "ctrl-g",
        expect: Expect::NoneOf(&["emacs::KeyboardQuit"]),
    },
    Row {
        load: MACOS_EMACS,
        contexts: GIT_PANEL,
        keys: "ctrl-g ctrl-g",
        expect: Expect::First("git::Fetch"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: GIT_PANEL,
        keys: "ctrl-g up",
        expect: Expect::First("git::Push"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-g",
        expect: Expect::Pending,
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-g",
        expect: Expect::NoneOf(&["emacs::GotoLine"]),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-g g",
        expect: Expect::First("emacs::GotoLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-g g",
        expect: Expect::NoneOf(&["go_to_line::Toggle"]),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-g alt-g",
        expect: Expect::First("emacs::GotoLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-g alt-g",
        expect: Expect::NoneOf(&["go_to_line::Toggle"]),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-g b",
        expect: Expect::First("git::Blame"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-g m",
        expect: Expect::First("git::OpenModifiedFiles"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "alt-g r",
        expect: Expect::First("git::ReviewDiff"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "cmd-c",
        expect: Expect::First("editor::Copy"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "cmd-z",
        expect: Expect::First("editor::Undo"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "cmd-s",
        expect: Expect::First("workspace::Save"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-c y",
        expect: Expect::First("emacs::DuplicateLine"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-c c n",
        expect: Expect::First("chat::New"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-c w w",
        expect: Expect::First("work::Show"),
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-c",
        expect: Expect::Pending,
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-c c",
        expect: Expect::Pending,
    },
    Row {
        load: LINUX_EMACS,
        contexts: EDITOR,
        keys: "ctrl-c w",
        expect: Expect::Pending,
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-c y",
        expect: Expect::First("emacs::DuplicateLine"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-c c n",
        expect: Expect::First("chat::New"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-c w w",
        expect: Expect::First("work::Show"),
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-c",
        expect: Expect::Pending,
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-c c",
        expect: Expect::Pending,
    },
    Row {
        load: MACOS_EMACS,
        contexts: EDITOR,
        keys: "ctrl-c w",
        expect: Expect::Pending,
    },
    Row {
        load: EMACS_PROFILE,
        contexts: PANE,
        keys: "alt-x",
        expect: Expect::First("command_palette::Toggle"),
    },
    Row {
        load: EMACS_PROFILE,
        contexts: EDITOR,
        keys: "ctrl-k",
        expect: Expect::First("emacs::KillLine"),
    },
    Row {
        load: VSCODE_PROFILE,
        contexts: EDITOR,
        keys: "ctrl-k",
        expect: Expect::NotFirst(&["emacs::KillLine"]),
    },
    Row {
        load: VSCODE_PROFILE,
        contexts: PANE,
        keys: "alt-x",
        expect: Expect::NotFirst(&["command_palette::Toggle"]),
    },
    Row {
        load: VSCODE_PROFILE,
        contexts: PANE,
        keys: "ctrl-k",
        expect: Expect::PendingAlone,
    },
    Row {
        load: VSCODE_PROFILE,
        contexts: EDITOR,
        keys: "ctrl-w",
        expect: Expect::First("pane::CloseActiveItem"),
    },
    Row {
        load: VSCODE_PROFILE,
        contexts: PANE,
        keys: "ctrl-w",
        expect: Expect::First("pane::CloseActiveItem"),
    },
    Row {
        load: ONE_ALT_SHIFT_U,
        contexts: NONE,
        keys: "alt-shift-u",
        expect: Expect::First("menu::Cancel"),
    },
    Row {
        load: ONE_ALT_U,
        contexts: NONE,
        keys: "alt-u",
        expect: Expect::First("menu::Cancel"),
    },
    Row {
        load: ONE_ALT_SHIFT_Z,
        contexts: NONE,
        keys: "alt-shift-z",
        expect: Expect::First("menu::Cancel"),
    },
    Row {
        load: ONE_CTRL_ALT_SHIFT_Z,
        contexts: NONE,
        keys: "ctrl-alt-shift-z",
        expect: Expect::First("menu::Cancel"),
    },
    Row {
        load: ONE_ALT_F,
        contexts: NONE,
        keys: "alt-f",
        expect: Expect::First("menu::Cancel"),
    },
    Row {
        load: ONE_U,
        contexts: NONE,
        keys: "u",
        expect: Expect::First("menu::Cancel"),
    },
    Row {
        load: ONE_ALT_SHIFT_U,
        contexts: NONE,
        keys: "alt-u",
        expect: Expect::Unbound,
    },
    Row {
        load: ONE_ALT_SHIFT_U,
        contexts: NONE,
        keys: "shift-u",
        expect: Expect::Unbound,
    },
    Row {
        load: ONE_ALT_SHIFT_U,
        contexts: NONE,
        keys: "alt-shift-z",
        expect: Expect::Unbound,
    },
    Row {
        load: TWO,
        contexts: NONE,
        keys: "alt-shift-u",
        expect: Expect::First("menu::Cancel"),
    },
    Row {
        load: TWO,
        contexts: NONE,
        keys: "alt-u",
        expect: Expect::First("menu::Confirm"),
    },
];

/// Keys other features own (D13), and the only actions the Emacs base may bind on them until
/// each owner replaces its row.
const RESERVED: &[(&str, &[&str])] = &[
    // Incremental search, and the search bar's own next and previous match.
    // The diagram canvas searches its boxes with C-s, and its search prompt steps with C-s, C-r.
    (
        "ctrl-s",
        &[
            "isearch::Forward",
            "search::SelectNextMatch",
            "diagram::SearchBoxes",
            "diagram::SearchNext",
        ],
    ),
    (
        "ctrl-r",
        &[
            "isearch::Backward",
            "search::SelectPreviousMatch",
            "diagram::SearchPrevious",
        ],
    ),
];

/// The bindings of the files, each loaded with its source, in order.
fn load_all(files: &[(&str, KeybindSource)], cx: &TestAppContext) -> Vec<KeyBinding> {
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

fn keymap_of(files: &[(&str, KeybindSource)], cx: &TestAppContext) -> Keymap {
    Keymap::new(load_all(files, cx))
}

fn keystrokes(input: &str) -> Vec<gpui::Keystroke> {
    input
        .split(' ')
        .map(|key| gpui::Keystroke::parse(key).unwrap())
        .collect()
}

/// The bindings a key resolves to, deepest first, and whether it waits for more keys.
fn bindings(keymap: &Keymap, input: &str, contexts: &[&str]) -> (Vec<KeyBinding>, bool) {
    let (bindings, pending) =
        keymap.bindings_for_input(&keystrokes(input), &harness::stack(contexts));
    (bindings.into_iter().collect(), pending)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn the_emacs_keymap_tests(cx: &mut TestAppContext) {
        harness::init(cx);
        harness::check(cx, "emacs_keymap_tests", ROWS);
        harness::check_census(cx, "emacs_keymap_tests", ROWS);
    }

    #[gpui::test]
    fn the_word_motions_extend_the_region_in_mark_mode(cx: &mut TestAppContext) {
        harness::init(cx);
        for (files, _, _) in PLATFORMS {
            let keymap = keymap_of(files, cx);
            for input in ["alt-f", "alt-b"] {
                let (found, _) = bindings(&keymap, input, MARK_MODE_EDITOR);
                let input_json = found[0].action_input().unwrap_or_default();
                assert!(input_json.contains("\"select\""), "{input}: {input_json}");
                let (found, _) = bindings(&keymap, input, EDITOR);
                assert_eq!(found[0].action_input(), None, "{input}");
            }
        }
    }

    #[gpui::test]
    fn the_digit_keys_start_a_prefix_argument_with_their_digit(cx: &mut TestAppContext) {
        harness::init(cx);
        for (files, _, emacs) in PLATFORMS {
            let keymap = keymap_of(files, cx);
            for contexts in [EDITOR, MARK_MODE_EDITOR] {
                for digit in 0..=9u8 {
                    let input = format!("alt-{digit}");
                    let (found, pending) = bindings(&keymap, &input, contexts);
                    assert!(!pending, "{input}");
                    assert_eq!(
                        found[0].action().name(),
                        "emacs::DigitArgument",
                        "{emacs}: {input} in {contexts:?}"
                    );
                    assert_eq!(
                        found[0].action_input().as_deref(),
                        Some(format!("{{\"digit\":{digit}}}").as_str()),
                        "{emacs}: {input}"
                    );
                }
            }
        }
    }

    #[gpui::test]
    fn the_key_table_covers_every_emacs_action(cx: &mut TestAppContext) {
        harness::init(cx);
        cx.update(|cx| {
            let names = cx.all_action_names();
            // Every emacs action has an editor key; the cursor toggle is left unbound on purpose.
            // `pop-global-mark` is a workspace key (the `mark` keymap table) and the
            // implementations jump stays in the palette. The digit keys carry an argument, so
            // they are tested apart. The goto stack's arrows (center pane editors only) and
            // `xref-history-list` (a workspace key) are tested in the `symbol` keymap table.
            // `emacs::ToggleMetaKey` is a palette-only settings toggle, hidden off macOS.
            // The sentence commands are palette-only until a later step binds them.
            // The expression, mark, dabbrev and ignore commands are palette-only too.
            for name in names
                .iter()
                .filter(|name| name.starts_with("emacs::") && !UNBOUND.contains(name))
            {
                assert!(
                    EDITOR_KEYS.iter().any(|(_, action)| action == name),
                    "{name} has no key in the table"
                );
            }
            for (_, action) in EDITOR_KEYS {
                assert!(names.contains(action), "{action} is not an action");
            }
            // The rows' list of every Emacs action is the editor keys' actions and the unbound.
            let mut all: Vec<&str> = EDITOR_KEYS
                .iter()
                .map(|(_, action)| *action)
                .chain(UNBOUND)
                .filter(|action| action.starts_with("emacs::"))
                .collect();
            all.sort();
            all.dedup();
            assert_eq!(all, ALL_EMACS);
        });
    }

    #[gpui::test]
    fn emacs_changes_nothing_outside_editors(cx: &mut TestAppContext) {
        harness::init(cx);
        for (emacs_files, zed_files, emacs_path) in PLATFORMS {
            let emacs = keymap_of(emacs_files, cx);
            let zed = keymap_of(zed_files, cx);
            for (input, _, _) in CONFLICTS {
                // Outside editors the key does what it did without the Emacs base.
                for contexts in [PANE, PANE_PROJECT] {
                    assert_eq!(
                        harness::resolve(&emacs, input, contexts),
                        harness::resolve(&zed, input, contexts),
                        "{emacs_path}: {input} in {contexts:?}"
                    );
                }
            }
        }
    }

    #[gpui::test]
    fn ctrl_g_quits_in_the_workspace_and_is_sent_to_terminals(cx: &mut TestAppContext) {
        harness::init(cx);
        for (files, _, emacs) in PLATFORMS {
            let keymap = keymap_of(files, cx);
            for contexts in [PANE, PANE_PROJECT] {
                let (_, pending) = harness::resolve(&keymap, "ctrl-g", contexts);
                assert!(!pending, "{emacs}: {contexts:?}");
            }
            for contexts in [TERMINAL, CHAT_TERMINAL] {
                let (found, pending) = bindings(&keymap, "ctrl-g", contexts);
                assert!(!pending, "{emacs}: {contexts:?}");
                assert_eq!(
                    found.first().map(|binding| binding.action().name()),
                    Some("terminal::SendKeystroke"),
                    "{emacs}: {contexts:?}"
                );
                assert_eq!(
                    found[0].action_input(),
                    Some("\"ctrl-g\"".into()),
                    "{emacs}"
                );
            }
        }
    }

    #[gpui::test]
    fn emacs_and_zed_actions_are_listed_for_the_keymap_editor_and_palette(cx: &mut TestAppContext) {
        harness::init(cx);
        cx.update(|cx| {
            // Settings > Keymap lists `all_action_names`, bound or not.
            let names = cx.all_action_names();
            let emacs = EDITOR_KEYS
                .iter()
                .map(|(_, action)| *action)
                .filter(|action| action.starts_with("emacs::"));
            for action in emacs.chain(["cursor::ToggleStyle"]).chain([
                "pane::CloseActiveItem",
                "editor::KillRingCut",
                "editor::KillRingYank",
                "editor::Rewrap",
                "editor::ToggleSoftWrap",
                "pane::CloseItemsToTheLeft",
                "pane::CloseItemsToTheRight",
                "pane::CloseCleanItems",
                "pane::CloseAllItems",
                "workspace::CloseAllItemsAndPanes",
                "go_to_line::Toggle",
                "git::Blame",
            ]) {
                assert!(names.contains(&action), "{action}");
            }
        });
    }

    #[gpui::test]
    fn reserved_keys_carry_only_the_interim_rows(cx: &mut TestAppContext) {
        harness::init(cx);
        for (_, _, path) in PLATFORMS {
            let emacs = cx.update(|cx| KeymapFile::load_asset(path, None, cx));
            let emacs = emacs.unwrap();
            for (input, allowed) in RESERVED {
                for binding in &emacs {
                    // `Some(true)`: a longer binding starting with the key; `Some(false)`: the key.
                    let Some(pending) = binding.match_keystrokes(&keystrokes(input)) else {
                        continue;
                    };
                    let name = binding.action().name();
                    assert!(
                        !pending && allowed.contains(&name),
                        "{path}: {input} is reserved but bound to {name}"
                    );
                }
            }
        }
    }

    /// `notifications: send test` and `notifications: toggle` are palette commands: no keymap
    /// binds them.
    #[gpui::test]
    fn no_keymap_binds_the_notification_commands(cx: &mut TestAppContext) {
        harness::init(cx);
        let assets = [
            "keymaps/default-linux.json",
            "keymaps/default-macos.json",
            "keymaps/default-windows.json",
            "keymaps/initial.json",
            "keymaps/specific-overrides.json",
            "keymaps/specific-overrides-macos.json",
            "keymaps/vim.json",
            "keymaps/linux/emacs.json",
            "keymaps/linux/vscode.json",
            "keymaps/linux/vscode-tail.json",
            "keymaps/macos/emacs.json",
            "keymaps/macos/emacs-command-meta.json",
            "keymaps/macos/vscode.json",
            "keymaps/macos/vscode-tail.json",
        ];
        cx.update(|cx| {
            for path in assets {
                let bindings = KeymapFile::load_asset(path, None, cx)
                    .unwrap_or_else(|error| panic!("{path}: {error}"));
                for binding in bindings {
                    let name = binding.action().name();
                    assert!(!name.starts_with("notifications::"), "{path} binds {name}");
                }
            }
        });
    }
}
