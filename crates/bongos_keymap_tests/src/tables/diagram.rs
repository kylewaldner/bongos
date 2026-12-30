//! The keys of diagrams: every `diagram` action (and the two `review` ones) resolves to its chord
//! under the Emacs base on Linux and macOS, the keys are the same on both, and the default base
//! binds none of them.

use gpui::{KeyBinding, TestAppContext};
use settings::{KeybindSource, KeymapFile};

use crate::harness::{self, Expect, Load, Row};

type Files = &'static [(&'static str, KeybindSource)];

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

const WORKSPACE: &[&str] = &["Workspace", "Pane"];
const CANVAS: &[&str] = &["Workspace", "Pane", "DiagramCanvas"];
/// A review canvas with a suggestion shown.
const SUGGESTION: &[&str] = &["Workspace", "Pane", "DiagramCanvas suggestion"];
const FREEFORM: &[&str] = &["Workspace", "Pane", "DiagramCanvas freeform"];
/// A title being typed on a freeform canvas: the canvas is not `DiagramCanvas` meanwhile.
const TITLE_EDIT: &[&str] = &[
    "Workspace",
    "Pane",
    "DiagramEditing",
    "DiagramTitleEdit",
    "Editor mode=full",
];
const FOCUS: &[&str] = &["Workspace", "Pane", "DiagramCanvas DiagramFocus"];
const SEARCH: &[&str] = &[
    "Workspace",
    "Modal",
    "Minibuffer",
    "DiagramSearch",
    "Editor mode=full",
];
/// The search prompt as a centered modal: the `diagram` prompt is not routed to the strip by
/// default.
const SEARCH_MODAL: &[&str] = &["Workspace", "Modal", "DiagramSearch", "Editor mode=full"];
const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];

/// Chord, key context, action: the keys the Emacs base adds for diagrams.
const KEYS: &[(&str, &[&str], &str)] = &[
    ("ctrl-c d g", &WORKSPACE, "diagram::Generate"),
    ("ctrl-c d shift-g", &WORKSPACE, "diagram::Regenerate"),
    ("ctrl-c d o", &WORKSPACE, "diagram::Open"),
    ("ctrl-c d l", &WORKSPACE, "diagram::List"),
    ("ctrl-c d c", &WORKSPACE, "diagram::SendToChat"),
    ("ctrl-c d f", &WORKSPACE, "diagram::RevealFiles"),
    ("ctrl-c d h", &WORKSPACE, "diagram::ToggleHumanOnly"),
    ("ctrl-c r m", &WORKSPACE, "review::SetNodeClick"),
    ("ctrl-c r y", &WORKSPACE, "review::ShowInDiagram"),
    ("tab", &CANVAS, "diagram::SelectNextBox"),
    ("shift-tab", &CANVAS, "diagram::SelectPreviousBox"),
    ("up", &CANVAS, "diagram::SelectUp"),
    ("down", &CANVAS, "diagram::SelectDown"),
    ("left", &CANVAS, "diagram::SelectLeft"),
    ("right", &CANVAS, "diagram::SelectRight"),
    ("f", &CANVAS, "diagram::FollowEdgeOut"),
    ("shift-b", &CANVAS, "diagram::FollowEdgeIn"),
    ("^", &CANVAS, "diagram::SelectParent"),
    ("v", &CANVAS, "diagram::SelectFirstChild"),
    ("+", &CANVAS, "diagram::Expand"),
    ("-", &CANVAS, "diagram::Collapse"),
    ("*", &CANVAS, "diagram::ExpandAll"),
    ("_", &CANVAS, "diagram::CollapseAll"),
    ("o", &CANVAS, "diagram::OpenCode"),
    ("shift-o", &CANVAS, "diagram::OpenDiff"),
    ("enter", &CANVAS, "diagram::Focus"),
    ("n", &CANVAS, "diagram::AddNote"),
    ("shift-n", &CANVAS, "diagram::ShowNotes"),
    ("shift-l", &CANVAS, "diagram::AutoLayout"),
    ("0", &CANVAS, "diagram::Fit"),
    (".", &CANVAS, "diagram::FitSelection"),
    ("ctrl-s", &CANVAS, "diagram::SearchBoxes"),
    ("m", &CANVAS, "diagram::ToggleMinimap"),
    ("t", &CANVAS, "diagram::ToggleDirection"),
    ("!", &CANVAS, "diagram::ListStale"),
    ("b", &CANVAS, "diagram::Rebind"),
    ("shift-p", &CANVAS, "diagram::AcceptProposals"),
    ("ctrl-b", &CANVAS, "diagram::PanLeft"),
    ("ctrl-f", &CANVAS, "diagram::PanRight"),
    ("ctrl-p", &CANVAS, "diagram::PanUp"),
    ("ctrl-n", &CANVAS, "diagram::PanDown"),
    ("ctrl-shift-b", &CANVAS, "diagram::PanLargeLeft"),
    ("ctrl-shift-f", &CANVAS, "diagram::PanLargeRight"),
    ("ctrl-shift-p", &CANVAS, "diagram::PanLargeUp"),
    ("ctrl-shift-n", &CANVAS, "diagram::PanLargeDown"),
    ("ctrl-+", &CANVAS, "diagram::ZoomIn"),
    ("ctrl--", &CANVAS, "diagram::ZoomOut"),
    ("escape", &CANVAS, "diagram::ClearSelection"),
    ("q", &CANVAS, "diagram::Close"),
    ("]", &FOCUS, "diagram::FocusNext"),
    ("[", &FOCUS, "diagram::FocusPrevious"),
    ("^", &FOCUS, "diagram::FocusParent"),
    ("v", &FOCUS, "diagram::FocusChild"),
    ("s", &FOCUS, "diagram::ToggleStrip"),
    ("escape", &FOCUS, "diagram::ExitFocus"),
    ("ctrl-c d n", &WORKSPACE, "diagram::NewFreeform"),
    ("ctrl-c d r", &WORKSPACE, "diagram::ConvertToReview"),
    ("ctrl-c d e", &WORKSPACE, "diagram::Export"),
    ("ctrl-c d b", &WORKSPACE, "diagram::Rebind"),
    ("ctrl-c d p", &WORKSPACE, "diagram::Publish"),
    ("ctrl-c d w", &WORKSPACE, "diagram::OpenPublished"),
    ("ctrl-c d u", &WORKSPACE, "diagram::Unpublish"),
    ("ctrl-c d s", &WORKSPACE, "diagram::ToggleSuggestions"),
    ("tab", &SUGGESTION, "diagram::AcceptSuggestion"),
    ("alt-]", &CANVAS, "diagram::NextSuggestion"),
    ("alt-[", &CANVAS, "diagram::PreviousSuggestion"),
    ("alt-]", &TITLE_EDIT, "diagram::NextSuggestion"),
    ("alt-[", &TITLE_EDIT, "diagram::PreviousSuggestion"),
    ("v", &FREEFORM, "diagram::SelectTool"),
    ("t", &FREEFORM, "diagram::TextTool"),
    ("a", &FREEFORM, "diagram::ArrowTool"),
    ("g", &FREEFORM, "diagram::Group"),
    ("n", &FREEFORM, "diagram::NoteTool"),
    ("b", &FREEFORM, "diagram::NewBox"),
    ("p", &FREEFORM, "diagram::TogglePalette"),
    ("k", &FREEFORM, "diagram::SetKind"),
    ("l", &FREEFORM, "diagram::EditLabel"),
    ("y", &FREEFORM, "diagram::ArrowStyle"),
    ("r", &FREEFORM, "diagram::ReverseArrow"),
    ("c", &FREEFORM, "diagram::Connect"),
    ("shift-c", &FREEFORM, "diagram::Disconnect"),
    ("-", &FREEFORM, "diagram::Collapse"),
    ("+", &FREEFORM, "diagram::Expand"),
    ("shift-l", &FREEFORM, "diagram::AutoLayout"),
    ("0", &FREEFORM, "diagram::Fit"),
    (";", &FREEFORM, "diagram::ToggleSnap"),
    ("ctrl-enter", &FREEFORM, "diagram::NewBox"),
    ("tab", &FREEFORM, "diagram::NewConnectedBox"),
    ("ctrl-tab", &FREEFORM, "diagram::NewBranchBox"),
    ("shift-tab", &FREEFORM, "diagram::ReturnToSource"),
    ("delete", &FREEFORM, "diagram::DeleteSelection"),
    ("backspace", &FREEFORM, "diagram::DeleteSelection"),
    ("ctrl-a", &FREEFORM, "diagram::SelectAll"),
    ("alt-w", &FREEFORM, "diagram::CopySelection"),
    ("ctrl-w", &FREEFORM, "diagram::CutSelection"),
    ("ctrl-y", &FREEFORM, "diagram::PasteClipboard"),
    ("ctrl-d", &FREEFORM, "diagram::DuplicateSelection"),
    ("ctrl-/", &FREEFORM, "diagram::UndoEdit"),
    ("ctrl-?", &FREEFORM, "diagram::RedoEdit"),
    ("ctrl-x u", &FREEFORM, "diagram::UndoTree"),
    ("shift-up", &FREEFORM, "diagram::ResizeUp"),
    ("shift-down", &FREEFORM, "diagram::ResizeDown"),
    ("shift-left", &FREEFORM, "diagram::ResizeLeft"),
    ("shift-right", &FREEFORM, "diagram::ResizeRight"),
    ("ctrl-shift-up", &FREEFORM, "diagram::FineResizeUp"),
    ("ctrl-shift-down", &FREEFORM, "diagram::FineResizeDown"),
    ("ctrl-shift-left", &FREEFORM, "diagram::FineResizeLeft"),
    ("ctrl-shift-right", &FREEFORM, "diagram::FineResizeRight"),
    ("enter", &FREEFORM, "diagram::EditTitle"),
    ("escape", &FREEFORM, "diagram::ClearSelection"),
    ("ctrl-c d a l", &FREEFORM, "diagram::AlignLeft"),
    ("ctrl-c d a r", &FREEFORM, "diagram::AlignRight"),
    ("ctrl-c d a t", &FREEFORM, "diagram::AlignTop"),
    ("ctrl-c d a b", &FREEFORM, "diagram::AlignBottom"),
    ("ctrl-c d a c", &FREEFORM, "diagram::AlignCenter"),
    ("ctrl-c d d h", &FREEFORM, "diagram::DistributeHorizontal"),
    ("ctrl-c d d v", &FREEFORM, "diagram::DistributeVertical"),
    ("escape", &TITLE_EDIT, "diagram::ClearSelection"),
    ("tab", &TITLE_EDIT, "diagram::NewConnectedBox"),
    ("ctrl-tab", &TITLE_EDIT, "diagram::NewBranchBox"),
    ("shift-tab", &TITLE_EDIT, "diagram::ReturnToSource"),
    ("up", &TITLE_EDIT, "diagram::NewSiblingUp"),
    ("down", &TITLE_EDIT, "diagram::NewSiblingDown"),
    ("ctrl-k", &TITLE_EDIT, "diagram::SetKind"),
    ("ctrl-s", &SEARCH, "diagram::SearchNext"),
    ("ctrl-r", &SEARCH, "diagram::SearchPrevious"),
    ("alt-r", &SEARCH, "diagram::ToggleSearchRegexp"),
];
/// The actions with no key: they are in the command palette.
const UNBOUND: &[&str] = &[
    "diagram::DumpState",
    "diagram::RebindAllMoved",
    "diagram::DuplicateDiagram",
    "diagram::BoxTool",
];

fn load(paths: &[&str], cx: &TestAppContext) -> Vec<KeyBinding> {
    cx.update(|cx| {
        let mut all = Vec::new();
        for path in paths {
            all.extend(
                KeymapFile::load_asset(path, None, cx)
                    .unwrap_or_else(|error| panic!("{path}: {error}")),
            );
        }
        all
    })
}

fn all_actions() -> Vec<&'static str> {
    bongos_diagram::actions::IGNORED
        .iter()
        .chain(bongos_diagram::actions::READS)
        .chain(bongos_diagram::actions::COUNTED)
        .chain(bongos_diagram::actions::review::NAMES)
        .chain(bongos_diagram::actions::publish::NAMES)
        .chain(bongos_diagram::actions::FREEFORM_IGNORED)
        .chain(bongos_diagram::actions::FREEFORM_COUNTED)
        .copied()
        .collect()
}

/// Every `diagram::` action registered, which no letter typed in an editor may run.
fn diagram_actions(cx: &TestAppContext) -> &'static [&'static str] {
    Box::leak(
        cx.update(|cx| {
            cx.all_action_names()
                .iter()
                .copied()
                .filter(|name| name.starts_with("diagram::"))
                .collect::<Vec<_>>()
        })
        .into_boxed_slice(),
    )
}

fn rows(cx: &TestAppContext) -> Vec<Row> {
    let diagram = diagram_actions(cx);
    let mut rows = Vec::new();
    for files in [LINUX, MACOS] {
        let load = Load::Files(files);
        let row = |contexts, keys, expect| Row {
            load,
            contexts,
            keys,
            expect,
        };
        for &(keys, contexts, action) in KEYS {
            rows.push(row(contexts, keys, Expect::First(action)));
        }
        // The search keys hold in the prompt wherever it opens.
        for &(keys, _, action) in KEYS.iter().filter(|(_, contexts, _)| *contexts == SEARCH) {
            rows.push(row(SEARCH_MODAL, keys, Expect::First(action)));
        }
        // The canvas letters are not bound where text is typed.
        for &(keys, _, _) in KEYS.iter().filter(|(_, contexts, _)| *contexts == CANVAS) {
            if keys.len() == 1 {
                rows.push(row(EDITOR, keys, Expect::NoneOf(diagram)));
            }
        }
        // The freeform keys are the canvas's: not in an editor and not in a title being typed,
        // where a letter is text.
        for &(keys, _, _) in KEYS.iter().filter(|(_, contexts, _)| *contexts == FREEFORM) {
            if keys.len() == 1 {
                for contexts in [EDITOR, TITLE_EDIT] {
                    rows.push(row(contexts, keys, Expect::NoneOf(diagram)));
                }
            }
        }
        // The search keys are the prompt's: in an editor C-s is still isearch.
        rows.push(row(EDITOR, "ctrl-s", Expect::First("isearch::Forward")));
        // `b` is new box on a freeform canvas and rebind on a review canvas, and the workspace key
        // rebinds on either.
        rows.push(row(FREEFORM, "b", Expect::First("diagram::NewBox")));
        rows.push(row(CANVAS, "b", Expect::First("diagram::Rebind")));
        rows.push(row(
            WORKSPACE,
            "ctrl-c d b",
            Expect::First("diagram::Rebind"),
        ));
        // Tab accepts a suggestion only where one is shown.
        rows.push(row(
            SUGGESTION,
            "tab",
            Expect::First("diagram::AcceptSuggestion"),
        ));
        rows.push(row(CANVAS, "tab", Expect::First("diagram::SelectNextBox")));
        rows.push(row(
            FREEFORM,
            "tab",
            Expect::First("diagram::NewConnectedBox"),
        ));
        // The next and previous suggestion keys beat the edit prediction in a title being typed;
        // in a plain editor `alt-]` stays the edit prediction's.
        rows.push(row(
            TITLE_EDIT,
            "alt-]",
            Expect::First("diagram::NextSuggestion"),
        ));
        rows.push(row(
            TITLE_EDIT,
            "alt-[",
            Expect::First("diagram::PreviousSuggestion"),
        ));
        rows.push(row(
            EDITOR,
            "alt-]",
            Expect::NotFirst(&["diagram::NextSuggestion"]),
        ));
    }
    // The review, chat and work prefixes keep their keys beside `ctrl-c d` on Linux.
    for (keys, action) in [
        ("ctrl-c r s", "review::Start"),
        ("ctrl-c r w", "review::RunWorkflow"),
        ("ctrl-c w r", "task::NewReview"),
    ] {
        rows.push(Row {
            load: Load::Files(LINUX),
            contexts: WORKSPACE,
            keys,
            expect: Expect::First(action),
        });
    }
    rows
}

#[gpui::test]
fn the_diagram_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows(cx);
    harness::check(cx, "diagram_keymap_tests", &rows);
    harness::check_census(cx, "diagram_keymap_tests", &rows);
}

#[gpui::test]
fn every_diagram_action_has_a_key_in_the_table_or_is_unbound(cx: &mut TestAppContext) {
    harness::init(cx);
    for action in all_actions() {
        assert!(
            KEYS.iter().any(|(_, _, bound)| *bound == action) || UNBOUND.contains(&action),
            "{action} has no key in the table"
        );
    }
}

#[gpui::test]
fn the_diagram_keys_are_the_same_on_both_platforms(cx: &mut TestAppContext) {
    harness::init(cx);
    let bound = |path: &str, cx: &TestAppContext| -> Vec<String> {
        let mut keys: Vec<String> = load(&[path], cx)
            .iter()
            .filter(|binding| {
                let name = binding.action().name();
                name.starts_with("diagram::")
                    || name == "review::SetNodeClick"
                    || name == "review::ShowInDiagram"
            })
            .map(|binding| {
                format!(
                    "{:?} {} {}",
                    binding.predicate().map(|predicate| predicate.to_string()),
                    binding
                        .keystrokes()
                        .iter()
                        .map(|key| key.unparse())
                        .collect::<Vec<_>>()
                        .join(" "),
                    binding.action().name()
                )
            })
            .collect();
        keys.sort();
        keys
    };
    let linux = bound(LINUX[1].0, cx);
    assert!(linux.len() >= KEYS.len());
    assert_eq!(linux, bound(MACOS[1].0, cx));
}

#[gpui::test]
fn the_default_base_binds_no_diagram_action(cx: &mut TestAppContext) {
    harness::init(cx);
    let names = all_actions();
    for path in ["keymaps/default-linux.json", "keymaps/default-macos.json"] {
        let found: Vec<&'static str> = load(&[path], cx)
            .iter()
            .map(|binding| binding.action().name())
            .filter(|name| names.contains(name))
            .collect();
        assert!(found.is_empty(), "{path} binds {found:?}");
    }
}
