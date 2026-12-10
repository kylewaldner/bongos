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
    ("ctrl-s", &SEARCH, "diagram::SearchNext"),
    ("ctrl-r", &SEARCH, "diagram::SearchPrevious"),
    ("alt-r", &SEARCH, "diagram::ToggleSearchRegexp"),
];

/// The actions with no key: they are in the command palette.
const UNBOUND: &[&str] = &["diagram::DumpState", "diagram::RebindAllMoved"];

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
