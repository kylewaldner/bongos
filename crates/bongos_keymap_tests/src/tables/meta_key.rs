//! Command as Meta: the macOS Emacs profile rewrites its `alt-` chords to `cmd-` chords, drops the
//! default chords they take, and drops Option plus printable key chords. The loads pass `macos` and
//! the meta modifier explicitly so they run on any platform.

use gpui::{Keymap, TestAppContext};
use serde_json::Value;
use settings::{
    BaseKeymap, KeybindSource, KeymapFile, KeymapFileLoadResult, MetaModifier, alt_to_cmd,
};

use crate::harness::{self, Expect, Load, Platform, Row};

const PICKER: &[&str] = &["Workspace", "Picker", "Editor mode=single_line"];
const MINIBUFFER: &[&str] = &["Workspace", "Minibuffer", "Picker", "Editor mode=full"];
const MODAL_FILE_FINDER: &[&str] = &["Workspace", "FileFinder", "Picker", "Editor mode=full"];
const FILE_FINDER_FIELD: &[&str] = &[
    "Workspace",
    "FileFinder",
    "Picker",
    "Editor mode=single_line",
];
const TEXT_FINDER_FIELD: &[&str] = &[
    "Workspace",
    "TextFinder",
    "Picker",
    "Editor mode=single_line",
];
const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const PROMPTS_EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full prompts"];
const WORKSPACE: &[&str] = &["Workspace"];

const SELECTION_EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full selection_mode"];
const BUFFER_SEARCH: &[&str] = &[
    "Workspace",
    "Pane",
    "BufferSearchBar",
    "Editor mode=single_line",
];
const DIAGRAM_CANVAS: &[&str] = &["Workspace", "Pane", "DiagramCanvas"];
const FREEFORM_CANVAS: &[&str] = &["Workspace", "Pane", "DiagramCanvas freeform"];
const DIAGRAM_SEARCH: &[&str] = &[
    "Workspace",
    "Pane",
    "DiagramSearch",
    "Editor mode=single_line",
];
const DIAGRAM_TITLE: &[&str] = &[
    "Workspace",
    "Pane",
    "DiagramTitleEdit",
    "Editor mode=single_line",
];
const ISEARCH: &[&str] = &["Workspace", "Minibuffer", "Isearch", "Editor mode=full"];
const PANE: &[&str] = &["Workspace", "Pane"];
const KILL_RING: &[&str] = &["Workspace", "KillRing", "Editor"];
const FREE_TEXT_PROMPT: &[&str] = &["Workspace", "Minibuffer", "Editor mode=full"];
const QUICK_SEARCH: &[&str] = &[
    "Workspace",
    "Minibuffer",
    "ProjectSearchQuick",
    "Picker",
    "Editor mode=full",
];
const QUERY_REPLACE: &[&str] = &["Workspace", "QueryReplacePrompt", "Editor mode=full"];
const RUNNERS: &[&str] = &["Workspace", "Pane", "RunnersView", "Editor mode=full"];
const SCRATCH_LIST: &[&str] = &["Workspace", "Pane", "ScratchList"];
const MULTI_PICK: &[&str] = &["Workspace", "Pane", "multi_pick", "Editor mode=single_line"];

const MAC_EMACS: &str = "keymaps/macos/emacs.json";
const MAC_OVERRIDES: &str = "keymaps/specific-overrides-macos.json";

const fn emacs(platform: Platform, meta: MetaModifier) -> Load {
    Load::Profile {
        base: BaseKeymap::Emacs,
        vim: false,
        platform,
        meta,
    }
}

/// The Emacs profile on macOS with Command as Meta.
const COMMAND: Load = emacs(Platform::MacOs, MetaModifier::Command);
/// The Emacs profile on macOS with Option as Meta.
const OPTION: Load = emacs(Platform::MacOs, MetaModifier::Alt);
/// The Emacs profile on Linux, where the chooser yields Alt.
const LINUX: Load = emacs(Platform::Linux, MetaModifier::Alt);

/// The `Editor` block's `M-` keys as the Option profile spells them and as the Command profile does,
/// and the action each key runs in the file finder and text finder fields.
const EDITOR_M_KEYS: &[(&str, &str, &str, &str)] = &[
    ("alt-g g", "cmd-g g", "emacs::GotoLine", "emacs::GotoLine"),
    (
        "alt-g alt-g",
        "cmd-g cmd-g",
        "emacs::GotoLine",
        "emacs::GotoLine",
    ),
    (
        "alt-g n",
        "cmd-g n",
        "editor::GoToDiagnostic",
        "editor::GoToDiagnostic",
    ),
    (
        "alt-g alt-n",
        "cmd-g cmd-n",
        "editor::GoToDiagnostic",
        "editor::GoToDiagnostic",
    ),
    (
        "alt-g p",
        "cmd-g p",
        "editor::GoToPreviousDiagnostic",
        "editor::GoToPreviousDiagnostic",
    ),
    (
        "alt-g alt-p",
        "cmd-g cmd-p",
        "editor::GoToPreviousDiagnostic",
        "editor::GoToPreviousDiagnostic",
    ),
    (
        "ctrl-x r alt-w",
        "ctrl-x r cmd-w",
        "emacs::CopyRectangleAsKill",
        "emacs::CopyRectangleAsKill",
    ),
    (
        "alt-m",
        "cmd-m",
        "editor::MoveToBeginningOfLine",
        "editor::MoveToBeginningOfLine",
    ),
    (
        "alt-left",
        "cmd-left",
        "editor::MoveToPreviousWordStart",
        "editor::MoveToPreviousWordStart",
    ),
    (
        "alt-right",
        "cmd-right",
        "editor::MoveToNextWordEnd",
        "editor::MoveToNextWordEnd",
    ),
    ("alt-f", "cmd-f", "emacs::ForwardWord", "emacs::ForwardWord"),
    (
        "alt-b",
        "cmd-b",
        "emacs::BackwardWord",
        "emacs::BackwardWord",
    ),
    ("alt-u", "cmd-u", "emacs::UpcaseWord", "emacs::UpcaseWord"),
    (
        "alt-l",
        "cmd-l",
        "emacs::DowncaseWord",
        "emacs::DowncaseWord",
    ),
    (
        "alt-c",
        "cmd-c",
        "emacs::CapitalizeWord",
        "emacs::CapitalizeWord",
    ),
    (
        "alt-shift-u",
        "cmd-shift-u",
        "emacs::UpcasePreviousWord",
        "emacs::UpcasePreviousWord",
    ),
    (
        "alt-shift-l",
        "cmd-shift-l",
        "emacs::DowncasePreviousWord",
        "emacs::DowncasePreviousWord",
    ),
    (
        "alt-shift-c",
        "cmd-shift-c",
        "emacs::CapitalizePreviousWord",
        "emacs::CapitalizePreviousWord",
    ),
    (
        "alt-t",
        "cmd-t",
        "emacs::TransposeWords",
        "emacs::TransposeWords",
    ),
    (
        "alt-shift-t",
        "cmd-shift-t",
        "emacs::TransposeWordsReverse",
        "emacs::TransposeWordsReverse",
    ),
    ("alt-up", "cmd-up", "emacs::MoveLineUp", "emacs::MoveLineUp"),
    (
        "alt-down",
        "cmd-down",
        "emacs::MoveLineDown",
        "emacs::MoveLineDown",
    ),
    (
        "alt-space",
        "cmd-space",
        "emacs::JustOneSpace",
        "emacs::JustOneSpace",
    ),
    ("alt-z", "cmd-z", "emacs::ZapToChar", "emacs::ZapToChar"),
    (
        "alt-shift-z",
        "cmd-shift-z",
        "emacs::ZapUpToChar",
        "emacs::ZapUpToChar",
    ),
    (
        "ctrl-alt-z",
        "ctrl-cmd-z",
        "emacs::ZapBackToChar",
        "emacs::ZapBackToChar",
    ),
    (
        "ctrl-alt-shift-z",
        "ctrl-cmd-shift-z",
        "emacs::ZapBackUpToChar",
        "emacs::ZapBackUpToChar",
    ),
    (
        "alt-.",
        "cmd-.",
        "emacs::XrefFindDefinitions",
        "emacs::XrefFindDefinitions",
    ),
    (
        "alt-s /",
        "cmd-s /",
        "navigation::SearchBufferLines",
        "navigation::SearchBufferLines",
    ),
    (
        "alt-s p r",
        "cmd-s p r",
        "project_search::QuickRegex",
        "project_search::QuickRegex",
    ),
    (
        "alt-s p c",
        "cmd-s p c",
        "project_search::QuickCaseSensitive",
        "project_search::QuickCaseSensitive",
    ),
    (
        "alt-s p w",
        "cmd-s p w",
        "project_search::QuickWholeWord",
        "project_search::QuickWholeWord",
    ),
    (
        "alt-s p i",
        "cmd-s p i",
        "project_search::QuickInclude",
        "project_search::QuickInclude",
    ),
    (
        "alt-s p x",
        "cmd-s p x",
        "project_search::QuickExclude",
        "project_search::QuickExclude",
    ),
    ("alt-d", "cmd-d", "emacs::KillWord", "emacs::KillWord"),
    (
        "alt-backspace",
        "cmd-backspace",
        "emacs::BackwardKillWord",
        "emacs::BackwardKillWord",
    ),
    (
        "alt-delete",
        "cmd-delete",
        "emacs::BackwardKillWord",
        "emacs::BackwardKillWord",
    ),
    (
        "alt-w",
        "cmd-w",
        "emacs::CopyRegionOrLine",
        "emacs::CopyRegionOrLine",
    ),
    (
        "ctrl-alt-k",
        "ctrl-cmd-k",
        "emacs::KillWholeLine",
        "emacs::KillWholeLine",
    ),
    (
        "ctrl-alt-w",
        "ctrl-cmd-w",
        "emacs::AppendNextKill",
        "emacs::AppendNextKill",
    ),
    ("alt-y", "cmd-y", "emacs::YankPop", "emacs::YankPop"),
    (
        "alt-shift-y",
        "cmd-shift-y",
        "emacs::BrowseKillRing",
        "emacs::BrowseKillRing",
    ),
    ("alt-_", "cmd-_", "editor::Redo", "editor::Redo"),
    (
        "alt-{",
        "cmd-{",
        "editor::MoveToStartOfParagraph",
        "editor::MoveToStartOfParagraph",
    ),
    (
        "alt-}",
        "cmd-}",
        "editor::MoveToEndOfParagraph",
        "editor::MoveToEndOfParagraph",
    ),
    ("alt-v", "cmd-v", "editor::MovePageUp", "editor::MovePageUp"),
    (
        "alt-<",
        "cmd-<",
        "emacs::BeginningOfBuffer",
        "emacs::BeginningOfBuffer",
    ),
    ("alt->", "cmd->", "emacs::EndOfBuffer", "emacs::EndOfBuffer"),
    ("alt-r", "cmd-r", "emacs::Reposition", "emacs::Reposition"),
    (
        "ctrl-alt-s",
        "ctrl-cmd-s",
        "isearch::ForwardRegexp",
        "isearch::ForwardRegexp",
    ),
    (
        "ctrl-alt-r",
        "ctrl-cmd-r",
        "isearch::BackwardRegexp",
        "isearch::BackwardRegexp",
    ),
    (
        "alt-%",
        "cmd-%",
        "query_replace::QueryReplace",
        "query_replace::QueryReplace",
    ),
    (
        "ctrl-alt-%",
        "ctrl-cmd-%",
        "query_replace::QueryReplaceRegexp",
        "query_replace::QueryReplaceRegexp",
    ),
    ("alt-^", "cmd-^", "editor::JoinLines", "editor::JoinLines"),
    ("alt-q", "cmd-q", "editor::Rewrap", "editor::Rewrap"),
    ("alt-a", "cmd-a", "emacs::Ignore", "emacs::Ignore"),
    ("alt-e", "cmd-e", "emacs::Ignore", "emacs::Ignore"),
    (
        "alt-k",
        "cmd-k",
        "emacs::KillSentence",
        "emacs::KillSentence",
    ),
    ("alt-@", "cmd-@", "emacs::MarkWord", "emacs::MarkWord"),
    (
        "alt-\\",
        "cmd-\\",
        "emacs::DeleteHorizontalSpace",
        "emacs::DeleteHorizontalSpace",
    ),
    (
        "alt-/",
        "cmd-/",
        "emacs::DabbrevExpand",
        "emacs::DabbrevExpand",
    ),
    (
        "alt-,",
        "cmd-,",
        "emacs::GotoStackBack",
        "emacs::GotoStackBack",
    ),
    (
        "ctrl-alt-f",
        "ctrl-cmd-f",
        "emacs::ForwardSexp",
        "emacs::ForwardSexp",
    ),
    (
        "ctrl-alt-b",
        "ctrl-cmd-b",
        "emacs::BackwardSexp",
        "emacs::BackwardSexp",
    ),
    (
        "ctrl-alt-@",
        "ctrl-cmd-@",
        "emacs::MarkSexp",
        "emacs::MarkSexp",
    ),
    (
        "ctrl-alt-\\",
        "ctrl-cmd-\\",
        "editor::AutoIndent",
        "editor::AutoIndent",
    ),
    (
        "ctrl-alt-v",
        "ctrl-cmd-v",
        "window::ScrollOtherWindow",
        "window::ScrollOtherWindow",
    ),
    (
        "ctrl-alt-shift-v",
        "ctrl-cmd-shift-v",
        "window::ScrollOtherWindowDown",
        "window::ScrollOtherWindowDown",
    ),
];

/// Every Meta row of the shipped macOS keymaps with the stack it is bound in, as the Option profile
/// spells its keys and as the Command profile does, and its action.
const ALT_ROWS: &[(&[&str], &str, &str, &str)] = &[
    (EDITOR, "alt-g g", "cmd-g g", "emacs::GotoLine"),
    (EDITOR, "alt-g alt-g", "cmd-g cmd-g", "emacs::GotoLine"),
    (EDITOR, "alt-g n", "cmd-g n", "editor::GoToDiagnostic"),
    (
        EDITOR,
        "alt-g alt-n",
        "cmd-g cmd-n",
        "editor::GoToDiagnostic",
    ),
    (
        EDITOR,
        "alt-g p",
        "cmd-g p",
        "editor::GoToPreviousDiagnostic",
    ),
    (
        EDITOR,
        "alt-g alt-p",
        "cmd-g cmd-p",
        "editor::GoToPreviousDiagnostic",
    ),
    (
        EDITOR,
        "ctrl-x r alt-w",
        "ctrl-x r cmd-w",
        "emacs::CopyRectangleAsKill",
    ),
    (EDITOR, "alt-m", "cmd-m", "editor::MoveToBeginningOfLine"),
    (
        EDITOR,
        "alt-left",
        "cmd-left",
        "editor::MoveToPreviousWordStart",
    ),
    (
        EDITOR,
        "alt-right",
        "cmd-right",
        "editor::MoveToNextWordEnd",
    ),
    (EDITOR, "alt-f", "cmd-f", "emacs::ForwardWord"),
    (EDITOR, "alt-b", "cmd-b", "emacs::BackwardWord"),
    (EDITOR, "alt-u", "cmd-u", "emacs::UpcaseWord"),
    (EDITOR, "alt-l", "cmd-l", "emacs::DowncaseWord"),
    (EDITOR, "alt-c", "cmd-c", "emacs::CapitalizeWord"),
    (
        EDITOR,
        "alt-shift-u",
        "cmd-shift-u",
        "emacs::UpcasePreviousWord",
    ),
    (
        EDITOR,
        "alt-shift-l",
        "cmd-shift-l",
        "emacs::DowncasePreviousWord",
    ),
    (
        EDITOR,
        "alt-shift-c",
        "cmd-shift-c",
        "emacs::CapitalizePreviousWord",
    ),
    (EDITOR, "alt-t", "cmd-t", "emacs::TransposeWords"),
    (
        EDITOR,
        "alt-shift-t",
        "cmd-shift-t",
        "emacs::TransposeWordsReverse",
    ),
    (EDITOR, "alt-up", "cmd-up", "emacs::MoveLineUp"),
    (EDITOR, "alt-down", "cmd-down", "emacs::MoveLineDown"),
    (EDITOR, "alt-space", "cmd-space", "emacs::JustOneSpace"),
    (EDITOR, "alt-z", "cmd-z", "emacs::ZapToChar"),
    (EDITOR, "alt-shift-z", "cmd-shift-z", "emacs::ZapUpToChar"),
    (EDITOR, "ctrl-alt-z", "ctrl-cmd-z", "emacs::ZapBackToChar"),
    (
        EDITOR,
        "ctrl-alt-shift-z",
        "ctrl-cmd-shift-z",
        "emacs::ZapBackUpToChar",
    ),
    (EDITOR, "alt-.", "cmd-.", "emacs::XrefFindDefinitions"),
    (
        EDITOR,
        "alt-s /",
        "cmd-s /",
        "navigation::SearchBufferLines",
    ),
    (
        EDITOR,
        "alt-s p r",
        "cmd-s p r",
        "project_search::QuickRegex",
    ),
    (
        EDITOR,
        "alt-s p c",
        "cmd-s p c",
        "project_search::QuickCaseSensitive",
    ),
    (
        EDITOR,
        "alt-s p w",
        "cmd-s p w",
        "project_search::QuickWholeWord",
    ),
    (
        EDITOR,
        "alt-s p i",
        "cmd-s p i",
        "project_search::QuickInclude",
    ),
    (
        EDITOR,
        "alt-s p x",
        "cmd-s p x",
        "project_search::QuickExclude",
    ),
    (EDITOR, "alt-d", "cmd-d", "emacs::KillWord"),
    (
        EDITOR,
        "alt-backspace",
        "cmd-backspace",
        "emacs::BackwardKillWord",
    ),
    (
        EDITOR,
        "alt-delete",
        "cmd-delete",
        "emacs::BackwardKillWord",
    ),
    (EDITOR, "alt-w", "cmd-w", "emacs::CopyRegionOrLine"),
    (EDITOR, "ctrl-alt-k", "ctrl-cmd-k", "emacs::KillWholeLine"),
    (EDITOR, "ctrl-alt-w", "ctrl-cmd-w", "emacs::AppendNextKill"),
    (EDITOR, "alt-y", "cmd-y", "emacs::YankPop"),
    (
        EDITOR,
        "alt-shift-y",
        "cmd-shift-y",
        "emacs::BrowseKillRing",
    ),
    (EDITOR, "alt-_", "cmd-_", "editor::Redo"),
    (EDITOR, "alt-{", "cmd-{", "editor::MoveToStartOfParagraph"),
    (EDITOR, "alt-}", "cmd-}", "editor::MoveToEndOfParagraph"),
    (EDITOR, "alt-v", "cmd-v", "editor::MovePageUp"),
    (EDITOR, "alt-<", "cmd-<", "emacs::BeginningOfBuffer"),
    (EDITOR, "alt->", "cmd->", "emacs::EndOfBuffer"),
    (EDITOR, "alt-r", "cmd-r", "emacs::Reposition"),
    (EDITOR, "ctrl-alt-s", "ctrl-cmd-s", "isearch::ForwardRegexp"),
    (
        EDITOR,
        "ctrl-alt-r",
        "ctrl-cmd-r",
        "isearch::BackwardRegexp",
    ),
    (EDITOR, "alt-%", "cmd-%", "query_replace::QueryReplace"),
    (
        EDITOR,
        "ctrl-alt-%",
        "ctrl-cmd-%",
        "query_replace::QueryReplaceRegexp",
    ),
    (EDITOR, "alt-^", "cmd-^", "editor::JoinLines"),
    (EDITOR, "alt-q", "cmd-q", "editor::Rewrap"),
    (EDITOR, "alt-a", "cmd-a", "emacs::BackwardSentence"),
    (EDITOR, "alt-e", "cmd-e", "emacs::ForwardSentence"),
    (EDITOR, "alt-k", "cmd-k", "emacs::KillSentence"),
    (EDITOR, "alt-@", "cmd-@", "emacs::MarkWord"),
    (EDITOR, "alt-\\", "cmd-\\", "emacs::DeleteHorizontalSpace"),
    (EDITOR, "alt-/", "cmd-/", "emacs::DabbrevExpand"),
    (EDITOR, "alt-,", "cmd-,", "emacs::GotoStackBack"),
    (EDITOR, "ctrl-alt-f", "ctrl-cmd-f", "emacs::ForwardSexp"),
    (EDITOR, "ctrl-alt-b", "ctrl-cmd-b", "emacs::BackwardSexp"),
    (EDITOR, "ctrl-alt-@", "ctrl-cmd-@", "emacs::MarkSexp"),
    (EDITOR, "ctrl-alt-\\", "ctrl-cmd-\\", "editor::AutoIndent"),
    (
        EDITOR,
        "ctrl-alt-v",
        "ctrl-cmd-v",
        "window::ScrollOtherWindow",
    ),
    (
        EDITOR,
        "ctrl-alt-shift-v",
        "ctrl-cmd-shift-v",
        "window::ScrollOtherWindowDown",
    ),
    (EDITOR, "alt-0", "cmd-0", "emacs::DigitArgument"),
    (EDITOR, "alt-1", "cmd-1", "emacs::DigitArgument"),
    (EDITOR, "alt-2", "cmd-2", "emacs::DigitArgument"),
    (EDITOR, "alt-3", "cmd-3", "emacs::DigitArgument"),
    (EDITOR, "alt-4", "cmd-4", "emacs::DigitArgument"),
    (EDITOR, "alt-5", "cmd-5", "emacs::DigitArgument"),
    (EDITOR, "alt-6", "cmd-6", "emacs::DigitArgument"),
    (EDITOR, "alt-7", "cmd-7", "emacs::DigitArgument"),
    (EDITOR, "alt-8", "cmd-8", "emacs::DigitArgument"),
    (EDITOR, "alt-9", "cmd-9", "emacs::DigitArgument"),
    (EDITOR, "alt--", "cmd--", "emacs::NegativeArgument"),
    (EDITOR, "alt-j", "cmd-j", "editor::Newline"),
    (EDITOR, "ctrl-alt-j", "ctrl-cmd-j", "editor::Newline"),
    (EDITOR, "alt-n", "cmd-n", "emacs::SymbolJumpNext"),
    (EDITOR, "alt-p", "cmd-p", "emacs::SymbolJumpPrev"),
    (EDITOR, "alt-i", "cmd-i", "emacs::SymbolOverlayPut"),
    (
        EDITOR,
        "alt-shift-i",
        "cmd-shift-i",
        "emacs::SymbolOverlayRemoveAll",
    ),
    (EDITOR, "alt-;", "cmd-;", "avy::GotoCharTimer"),
    (EDITOR, "ctrl-alt-;", "ctrl-cmd-;", "avy::GotoLine"),
    (
        SELECTION_EDITOR,
        "alt-left",
        "cmd-left",
        "editor::SelectToPreviousWordStart",
    ),
    (
        SELECTION_EDITOR,
        "alt-right",
        "cmd-right",
        "editor::SelectToNextWordEnd",
    ),
    (SELECTION_EDITOR, "alt-v", "cmd-v", "editor::SelectPageUp"),
    (
        SELECTION_EDITOR,
        "alt-m",
        "cmd-m",
        "editor::SelectToBeginningOfLine",
    ),
    (SELECTION_EDITOR, "alt-f", "cmd-f", "emacs::ForwardWord"),
    (SELECTION_EDITOR, "alt-b", "cmd-b", "emacs::BackwardWord"),
    (
        SELECTION_EDITOR,
        "alt-a",
        "cmd-a",
        "emacs::BackwardSentence",
    ),
    (SELECTION_EDITOR, "alt-e", "cmd-e", "emacs::ForwardSentence"),
    (
        SELECTION_EDITOR,
        "ctrl-alt-f",
        "ctrl-cmd-f",
        "emacs::ForwardSexp",
    ),
    (
        SELECTION_EDITOR,
        "ctrl-alt-b",
        "ctrl-cmd-b",
        "emacs::BackwardSexp",
    ),
    (
        SELECTION_EDITOR,
        "alt-{",
        "cmd-{",
        "editor::SelectToStartOfParagraph",
    ),
    (
        SELECTION_EDITOR,
        "alt-}",
        "cmd-}",
        "editor::SelectToEndOfParagraph",
    ),
    (
        SELECTION_EDITOR,
        "alt-<",
        "cmd-<",
        "editor::SelectToBeginning",
    ),
    (SELECTION_EDITOR, "alt->", "cmd->", "editor::SelectToEnd"),
    (PICKER, "alt-a", "cmd-a", "emacs::Ignore"),
    (PICKER, "alt-e", "cmd-e", "emacs::Ignore"),
    (ISEARCH, "alt-a", "cmd-a", "emacs::Ignore"),
    (WORKSPACE, "alt-x", "cmd-x", "command_palette::Toggle"),
    (WORKSPACE, "alt-?", "cmd-?", "project_search::Quick"),
    (
        WORKSPACE,
        "ctrl-x alt-o",
        "ctrl-x cmd-o",
        "window::MoveBufferToPane",
    ),
    (DIAGRAM_CANVAS, "alt-]", "cmd-]", "diagram::NextSuggestion"),
    (
        DIAGRAM_CANVAS,
        "alt-[",
        "cmd-[",
        "diagram::PreviousSuggestion",
    ),
    (FREEFORM_CANVAS, "alt-w", "cmd-w", "diagram::CopySelection"),
    (DIAGRAM_TITLE, "alt-]", "cmd-]", "diagram::NextSuggestion"),
    (
        DIAGRAM_TITLE,
        "alt-[",
        "cmd-[",
        "diagram::PreviousSuggestion",
    ),
    (
        DIAGRAM_SEARCH,
        "alt-r",
        "cmd-r",
        "diagram::ToggleSearchRegexp",
    ),
    (
        BUFFER_SEARCH,
        "alt-c",
        "cmd-c",
        "search::ToggleCaseSensitive",
    ),
    (BUFFER_SEARCH, "alt-r", "cmd-r", "search::ToggleRegex"),
    (
        BUFFER_SEARCH,
        "alt-p",
        "cmd-p",
        "search::PreviousHistoryQuery",
    ),
    (BUFFER_SEARCH, "alt-n", "cmd-n", "search::NextHistoryQuery"),
    (PANE, "ctrl-alt-left", "ctrl-cmd-left", "pane::GoBack"),
    (PANE, "ctrl-alt-right", "ctrl-cmd-right", "pane::GoForward"),
    (
        FREE_TEXT_PROMPT,
        "alt-p",
        "cmd-p",
        "minibuffer::HistoryPrev",
    ),
    (
        FREE_TEXT_PROMPT,
        "alt-n",
        "cmd-n",
        "minibuffer::HistoryNext",
    ),
    (FREE_TEXT_PROMPT, "alt-x", "cmd-x", "minibuffer::Open"),
    (MINIBUFFER, "alt-v", "cmd-v", "minibuffer::PageUp"),
    (MINIBUFFER, "alt-o", "cmd-o", "minibuffer::Actions"),
    (MULTI_PICK, "alt-m", "cmd-m", "minibuffer::ToggleMark"),
    (
        QUICK_SEARCH,
        "alt-%",
        "cmd-%",
        "project_search::QuickToggleReplace",
    ),
    (
        QUICK_SEARCH,
        "alt-r",
        "cmd-r",
        "project_search::QuickToggleRegex",
    ),
    (
        QUICK_SEARCH,
        "alt-c",
        "cmd-c",
        "project_search::QuickToggleCaseSensitive",
    ),
    (
        QUICK_SEARCH,
        "alt-w",
        "cmd-w",
        "project_search::QuickToggleWholeWord",
    ),
    (
        QUICK_SEARCH,
        "alt-i",
        "cmd-i",
        "project_search::QuickSetInclude",
    ),
    (
        QUICK_SEARCH,
        "alt-e",
        "cmd-e",
        "project_search::QuickSetExclude",
    ),
    (
        QUICK_SEARCH,
        "alt-b",
        "cmd-b",
        "project_search::QuickScopeOpenBuffers",
    ),
    (
        QUICK_SEARCH,
        "alt-d",
        "cmd-d",
        "project_search::QuickScopeDirectory",
    ),
    (ISEARCH, "alt-p", "cmd-p", "isearch::RingPrevious"),
    (ISEARCH, "alt-n", "cmd-n", "isearch::RingNext"),
    (ISEARCH, "ctrl-alt-y", "ctrl-cmd-y", "isearch::YankChar"),
    (ISEARCH, "alt-s ctrl-e", "cmd-s ctrl-e", "isearch::YankLine"),
    (ISEARCH, "alt-s .", "cmd-s .", "isearch::YankSymbol"),
    (ISEARCH, "alt-e", "cmd-e", "isearch::EditString"),
    (ISEARCH, "alt-c", "cmd-c", "isearch::ToggleCaseFold"),
    (ISEARCH, "alt-r", "cmd-r", "isearch::ToggleRegexp"),
    (
        ISEARCH,
        "alt-s space",
        "cmd-s space",
        "isearch::ToggleLaxWhitespace",
    ),
    (ISEARCH, "alt-s alt-<", "cmd-s cmd-<", "isearch::FirstMatch"),
    (ISEARCH, "alt-s alt->", "cmd-s cmd->", "isearch::LastMatch"),
    (ISEARCH, "alt-%", "cmd-%", "isearch::QueryReplace"),
    (
        ISEARCH,
        "ctrl-alt-%",
        "ctrl-cmd-%",
        "isearch::QueryReplaceRegexp",
    ),
    (KILL_RING, "alt-n", "cmd-n", "minibuffer::SelectNext"),
    (KILL_RING, "alt-p", "cmd-p", "minibuffer::SelectPrev"),
    (QUERY_REPLACE, "alt-c", "cmd-c", "query_replace::ToggleCase"),
    (RUNNERS, "alt-n", "cmd-n", "runners::NextGroup"),
    (RUNNERS, "alt-p", "cmd-p", "runners::PreviousGroup"),
    (SCRATCH_LIST, "alt-<", "cmd-<", "menu::SelectFirst"),
    (SCRATCH_LIST, "alt->", "cmd->", "menu::SelectLast"),
];

/// The `(context, keys, action name)` of every bound row of an asset.
fn asset_rows(path: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for section in KeymapFile::asset_sections(path).unwrap() {
        let context = section
            .get("context")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let Some(bindings) = section.get("bindings").and_then(Value::as_object) else {
            continue;
        };
        for (keys, action) in bindings {
            let name = match action {
                Value::String(name) => name.clone(),
                Value::Array(items) => items[0].as_str().unwrap().to_string(),
                _ => continue,
            };
            out.push((context.to_string(), keys.clone(), name));
        }
    }
    out
}

/// The context as the loaded binding prints it.
fn printed_context(context: &str) -> String {
    if context.is_empty() {
        return String::new();
    }
    gpui::KeyBindingContextPredicate::parse(context)
        .unwrap()
        .to_string()
}

/// Whether a `cmd` sequence starts on a chord macOS keeps, so no Meta row is translated onto it.
fn lands_on_kept(translated: &str) -> bool {
    let first = translated.split(' ').next().unwrap_or_default();
    settings::MACOS_KEPT_COMMAND_CHORDS
        .iter()
        .any(|kept| harness::normalize_keys(kept) == harness::normalize_keys(first))
}

fn first(keymap: &Keymap, input: &str, contexts: &[&str]) -> Option<&'static str> {
    harness::resolve(keymap, input, contexts).0.first().copied()
}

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
    // Linux never translates: Alt-f is forward word in an editor.
    add(LINUX, EDITOR, "alt-f", Expect::First("emacs::ForwardWord"));

    // M-f is forward word in every editor context, as Command-f under Command and Alt-f under
    // Option, and Option-f is no longer Meta under Command.
    for contexts in [
        EDITOR,
        PICKER,
        MINIBUFFER,
        PROMPTS_EDITOR,
        MODAL_FILE_FINDER,
        FILE_FINDER_FIELD,
        TEXT_FINDER_FIELD,
    ] {
        add(
            COMMAND,
            contexts,
            "cmd-f",
            Expect::First("emacs::ForwardWord"),
        );
        add(
            OPTION,
            contexts,
            "alt-f",
            Expect::First("emacs::ForwardWord"),
        );
    }
    add(
        COMMAND,
        EDITOR,
        "alt-f",
        Expect::NotFirst(&["emacs::ForwardWord"]),
    );

    // Every M- key of the Editor block works in the file and text finder fields, where the
    // overrides' cmd-h/j/k/l split rows are dropped.
    for &(keys, command_keys, file_finder, text_finder) in EDITOR_M_KEYS {
        for (field, expected) in [
            (FILE_FINDER_FIELD, file_finder),
            (TEXT_FINDER_FIELD, text_finder),
        ] {
            add(OPTION, field, keys, Expect::First(expected));
            add(COMMAND, field, command_keys, Expect::First(expected));
        }
    }

    // Every Meta row of the shipped macOS keymaps is bound under Option and, translated, under
    // Command.
    for &(contexts, keys, command_keys, action) in ALT_ROWS {
        add(OPTION, contexts, keys, Expect::Contains(action));
        add(COMMAND, contexts, command_keys, Expect::Contains(action));
    }

    // Quit, close frame and yank still resolve under Command, and C-x waits for more keys.
    add(
        COMMAND,
        WORKSPACE,
        "ctrl-x ctrl-c",
        Expect::First("bongos::Quit"),
    );
    add(
        COMMAND,
        WORKSPACE,
        "ctrl-x 5 0",
        Expect::First("window::Close"),
    );
    add(COMMAND, EDITOR, "ctrl-y", Expect::First("emacs::Yank"));
    add(COMMAND, WORKSPACE, "ctrl-x", Expect::Pending);

    // The shipped Meta-x is Command-x under Command.
    add(
        COMMAND,
        WORKSPACE,
        "cmd-x",
        Expect::First("command_palette::Toggle"),
    );
    rows
}

#[gpui::test]
fn the_meta_key_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "meta_key_keymap_tests", &rows);
    harness::check_census(cx, "meta_key_keymap_tests", &rows);
}

#[gpui::test]
fn every_alt_binding_moves_to_cmd_under_command(cx: &mut TestAppContext) {
    harness::init(cx);
    let command = harness::rows(&harness::mac_emacs(MetaModifier::Command, cx));
    let option = harness::rows(&harness::mac_emacs(MetaModifier::Alt, cx));
    let mut checked = 0;
    for path in [MAC_EMACS, MAC_OVERRIDES] {
        for (context, keys, action) in asset_rows(path) {
            let translated = alt_to_cmd(&keys);
            if translated == keys || lands_on_kept(&translated) {
                continue;
            }
            let context = printed_context(&context);
            let option_row = (
                context.clone(),
                harness::normalize_keys(&keys),
                action.clone(),
            );
            let command_row = (context, harness::normalize_keys(&translated), action);
            assert!(option.contains(&option_row), "Option: {option_row:?}");
            assert!(command.contains(&command_row), "Command: {command_row:?}");
            checked += 1;
        }
    }
    assert!(checked > 100, "only {checked} alt rows checked");
}

#[gpui::test]
fn no_option_plus_printable_key_binding_remains_under_command(cx: &mut TestAppContext) {
    harness::init(cx);
    let option_printables = |bindings: &[gpui::KeyBinding]| -> Vec<String> {
        bindings
            .iter()
            .filter(|binding| {
                let keystroke = binding.keystrokes()[0].inner();
                let modifiers = keystroke.modifiers;
                modifiers.alt
                    && !modifiers.control
                    && !modifiers.platform
                    && keystroke.key.chars().count() == 1
            })
            .map(|binding| format!("{:?}", harness::row(binding)))
            .collect()
    };
    assert!(!option_printables(&harness::mac_emacs(MetaModifier::Alt, cx)).is_empty());
    assert_eq!(
        option_printables(&harness::mac_emacs(MetaModifier::Command, cx)),
        Vec::<String>::new()
    );
}

fn load(
    base: BaseKeymap,
    macos: bool,
    meta: MetaModifier,
    cx: &TestAppContext,
) -> Vec<gpui::KeyBinding> {
    cx.update(|cx| settings::profile_key_bindings(base, false, macos, meta, cx))
}

#[gpui::test]
fn vscode_and_vim_profiles_ignore_the_meta_modifier(cx: &mut TestAppContext) {
    harness::init(cx);
    for base in [BaseKeymap::VSCode, BaseKeymap::Vim] {
        for macos in [true, false] {
            assert_eq!(
                harness::rows(&load(base, macos, MetaModifier::Command, cx)),
                harness::rows(&load(base, macos, MetaModifier::Alt, cx)),
                "{base:?} macos={macos}"
            );
        }
    }
}

#[gpui::test]
fn linux_never_translates(cx: &mut TestAppContext) {
    harness::init(cx);
    // The chooser yields Alt off macOS, so the Linux profile is the Alt profile.
    let meta = settings::meta_modifier(false, BaseKeymap::Emacs, settings::MacMetaKey::Command);
    assert_eq!(meta, MetaModifier::Alt);
    assert_eq!(
        harness::rows(&load(BaseKeymap::Emacs, false, MetaModifier::Command, cx)),
        harness::rows(&load(BaseKeymap::Emacs, false, MetaModifier::Alt, cx)),
    );
    let keymap = Keymap::new(load(BaseKeymap::Emacs, false, meta, cx));
    assert_eq!(first(&keymap, "alt-f", EDITOR), Some("emacs::ForwardWord"));
}

#[gpui::test]
fn m_f_is_forward_word_in_every_editor_context(cx: &mut TestAppContext) {
    harness::init(cx);
    let command = Keymap::new(harness::mac_emacs(MetaModifier::Command, cx));
    let option = Keymap::new(harness::mac_emacs(MetaModifier::Alt, cx));
    for contexts in [
        EDITOR,
        PICKER,
        MINIBUFFER,
        PROMPTS_EDITOR,
        MODAL_FILE_FINDER,
        FILE_FINDER_FIELD,
        TEXT_FINDER_FIELD,
    ] {
        assert_eq!(
            first(&command, "cmd-f", contexts),
            Some("emacs::ForwardWord"),
            "Command {contexts:?}"
        );
        assert_eq!(
            first(&option, "alt-f", contexts),
            Some("emacs::ForwardWord"),
            "Option {contexts:?}"
        );
    }
    assert_ne!(
        first(&command, "alt-f", EDITOR),
        Some("emacs::ForwardWord"),
        "Option-f is no longer Meta"
    );

    // Every M- key of the Editor block works in the file and text finder fields, where the
    // overrides' cmd-h/j/k/l split rows are dropped.
    let mut checked = 0;
    for (context, keys, action) in asset_rows(MAC_EMACS) {
        if context != "Editor" || alt_to_cmd(&keys) == keys || lands_on_kept(&alt_to_cmd(&keys)) {
            continue;
        }
        for field in [FILE_FINDER_FIELD, TEXT_FINDER_FIELD] {
            let expected = first(&option, &keys, field);
            assert_eq!(
                first(&command, &alt_to_cmd(&keys), field),
                expected,
                "{keys} ({action}) in {field:?}"
            );
        }
        checked += 1;
    }
    assert!(checked > 20, "only {checked} Editor M- keys checked");
}

#[gpui::test]
fn a_user_cmd_x_wins_over_the_shipped_meta_x(cx: &mut TestAppContext) {
    harness::init(cx);
    let profile = harness::mac_emacs(MetaModifier::Command, cx);
    assert_eq!(
        first(&Keymap::new(profile.clone()), "cmd-x", WORKSPACE),
        Some("command_palette::Toggle")
    );
    let user = cx.update(|cx| {
        match KeymapFile::load(
            r#"[{"context": "Workspace", "bindings": {"cmd-x": "menu::Confirm"}}]"#,
            cx,
        ) {
            KeymapFileLoadResult::Success { key_bindings } => key_bindings
                .into_iter()
                .map(|mut binding| {
                    binding.set_meta(KeybindSource::User.meta());
                    binding
                })
                .collect::<Vec<_>>(),
            _ => panic!("the user keymap does not load"),
        }
    });
    let mut all = profile;
    all.extend(user);
    assert_eq!(
        first(&Keymap::new(all), "cmd-x", WORKSPACE),
        Some("menu::Confirm")
    );
}
