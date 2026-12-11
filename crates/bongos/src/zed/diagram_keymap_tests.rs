//! The keys of diagrams: every `diagram` action (and the two `review` ones) resolves to its chord
//! under the Emacs base on Linux and macOS, the keys are the same on both, and the default base
//! binds none of them.

use gpui::{KeyBinding, KeyContext, Keymap, Keystroke, TestAppContext};
use settings::KeymapFile;

use super::tests::init_keymap_test;

const LINUX: [&str; 3] = [
    "keymaps/default-linux.json",
    "keymaps/linux/emacs.json",
    "keymaps/specific-overrides.json",
];
const MACOS: [&str; 3] = [
    "keymaps/default-macos.json",
    "keymaps/macos/emacs.json",
    "keymaps/specific-overrides-macos.json",
];

const WORKSPACE: [&str; 2] = ["Workspace", "Pane"];
const CANVAS: [&str; 3] = ["Workspace", "Pane", "DiagramCanvas"];
/// A review canvas with a suggestion shown.
const SUGGESTION: [&str; 3] = ["Workspace", "Pane", "DiagramCanvas suggestion"];
const FREEFORM: [&str; 3] = ["Workspace", "Pane", "DiagramCanvas freeform"];
/// A title being typed on a freeform canvas: the canvas is not `DiagramCanvas` meanwhile.
const TITLE_EDIT: [&str; 5] = [
    "Workspace",
    "Pane",
    "DiagramEditing",
    "DiagramTitleEdit",
    "Editor mode=full",
];
const FOCUS: [&str; 3] = ["Workspace", "Pane", "DiagramCanvas DiagramFocus"];
const SEARCH: [&str; 5] = [
    "Workspace",
    "Modal",
    "Minibuffer",
    "DiagramSearch",
    "Editor mode=full",
];
/// The search prompt as a centered modal: the `diagram` prompt is not routed to the strip by
/// default.
const SEARCH_MODAL: [&str; 4] = ["Workspace", "Modal", "DiagramSearch", "Editor mode=full"];
const EDITOR: [&str; 3] = ["Workspace", "Pane", "Editor mode=full"];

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

fn resolve(keymap: &Keymap, input: &str, contexts: &[&str]) -> Vec<&'static str> {
    let keys: Vec<Keystroke> = input
        .split(' ')
        .map(|key| Keystroke::parse(key).unwrap())
        .collect();
    let stack: Vec<KeyContext> = contexts
        .iter()
        .map(|context| KeyContext::parse(context).unwrap())
        .collect();
    let (bindings, _) = keymap.bindings_for_input(&keys, &stack);
    bindings
        .iter()
        .map(|binding| binding.action().name())
        .collect()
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

#[gpui::test]
async fn every_diagram_action_resolves_to_its_key_under_the_emacs_base(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for paths in [&LINUX[..], &MACOS[..]] {
        let profile = paths[0];
        let keymap = Keymap::new(load(paths, cx));
        for (input, contexts, action) in KEYS {
            assert_eq!(
                resolve(&keymap, input, contexts).first().copied(),
                Some(*action),
                "{profile}: {input} in {contexts:?}"
            );
        }
        // The search keys hold in the prompt wherever it opens.
        for (input, contexts, action) in KEYS.iter().filter(|(_, contexts, _)| **contexts == SEARCH)
        {
            assert_eq!(
                resolve(&keymap, input, &SEARCH_MODAL).first().copied(),
                Some(*action),
                "{profile}: {input} in {SEARCH_MODAL:?}, not {contexts:?}"
            );
        }
        // Every action has a key in the table or is listed as unbound.
        for action in all_actions() {
            assert!(
                KEYS.iter().any(|(_, _, bound)| *bound == action) || UNBOUND.contains(&action),
                "{profile}: {action} has no key in the table"
            );
        }
        // The canvas letters are not bound where text is typed.
        for (input, _, _) in KEYS.iter().filter(|(_, contexts, _)| **contexts == CANVAS) {
            if input.len() == 1 {
                assert!(
                    !resolve(&keymap, input, &EDITOR)
                        .iter()
                        .any(|name| name.starts_with("diagram::")),
                    "{profile}: {input} typed in an editor"
                );
            }
        }
        // The freeform keys are the canvas's: not in an editor and not in a title being typed,
        // where a letter is text.
        for (input, _, _) in KEYS
            .iter()
            .filter(|(_, contexts, _)| **contexts == FREEFORM)
        {
            if input.len() == 1 {
                for contexts in [&EDITOR[..], &TITLE_EDIT[..]] {
                    assert!(
                        !resolve(&keymap, input, contexts)
                            .iter()
                            .any(|name| name.starts_with("diagram::")),
                        "{profile}: {input} typed in {contexts:?}"
                    );
                }
            }
        }
        // The search keys are the prompt's: in an editor C-s is still isearch.
        assert_eq!(
            resolve(&keymap, "ctrl-s", &EDITOR).first().copied(),
            Some("isearch::Forward"),
            "{profile}"
        );
    }
}

#[gpui::test]
async fn the_diagram_keys_are_the_same_on_both_platforms(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let bound = |paths: &[&str], cx: &TestAppContext| -> Vec<String> {
        let mut keys: Vec<String> = load(&paths[1..2], cx)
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
    let linux = bound(&LINUX, cx);
    assert!(linux.len() >= KEYS.len());
    assert_eq!(linux, bound(&MACOS, cx));
}

#[gpui::test]
async fn the_default_base_binds_no_diagram_action(cx: &mut TestAppContext) {
    init_keymap_test(cx);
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

#[gpui::test]
async fn ctrl_c_d_keys_leave_the_keys_of_the_review_chat_and_work_prefixes_alone(
    cx: &mut TestAppContext,
) {
    init_keymap_test(cx);
    let keymap = Keymap::new(load(&LINUX, cx));
    for (input, action) in [
        ("ctrl-c r s", "review::Start"),
        ("ctrl-c r w", "review::RunWorkflow"),
        ("ctrl-c w r", "task::NewReview"),
    ] {
        assert_eq!(
            resolve(&keymap, input, &WORKSPACE).first().copied(),
            Some(action)
        );
    }
}

#[gpui::test]
async fn b_is_new_box_on_a_freeform_canvas_and_rebind_on_a_review_canvas(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for paths in [&LINUX[..], &MACOS[..]] {
        let keymap = Keymap::new(load(paths, cx));
        assert_eq!(
            resolve(&keymap, "b", &FREEFORM).first().copied(),
            Some("diagram::NewBox")
        );
        assert_eq!(
            resolve(&keymap, "b", &CANVAS).first().copied(),
            Some("diagram::Rebind")
        );
        // The workspace key rebinds on either canvas.
        assert_eq!(
            resolve(&keymap, "ctrl-c d b", &WORKSPACE).first().copied(),
            Some("diagram::Rebind")
        );
    }
}

#[gpui::test]
async fn tab_accepts_a_suggestion_only_where_one_is_shown(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for paths in [&LINUX[..], &MACOS[..]] {
        let keymap = Keymap::new(load(paths, cx));
        let first = |contexts: &[&str]| resolve(&keymap, "tab", contexts).first().copied();
        assert_eq!(first(&SUGGESTION), Some("diagram::AcceptSuggestion"));
        assert_eq!(first(&CANVAS), Some("diagram::SelectNextBox"));
        assert_eq!(first(&FREEFORM), Some("diagram::NewConnectedBox"));
    }
}

#[gpui::test]
async fn next_suggestion_beats_edit_prediction_in_a_title_being_typed(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for paths in [&LINUX[..], &MACOS[..]] {
        let keymap = Keymap::new(load(paths, cx));
        assert_eq!(
            resolve(&keymap, "alt-]", &TITLE_EDIT).first().copied(),
            Some("diagram::NextSuggestion")
        );
        assert_eq!(
            resolve(&keymap, "alt-[", &TITLE_EDIT).first().copied(),
            Some("diagram::PreviousSuggestion")
        );
        // In a plain editor the keys stay the edit prediction's.
        assert_ne!(
            resolve(&keymap, "alt-]", &EDITOR).first().copied(),
            Some("diagram::NextSuggestion")
        );
    }
}
