//! The keys of Review mode: every `review` action resolves to its chord under the Emacs base on
//! Linux and macOS, and the default base binds none of them (only RET on a collapsed file's
//! placeholder line).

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
const DIFF: [&str; 5] = [
    "Workspace",
    "Pane",
    "ReviewView",
    "ReviewDiff",
    "Editor mode=full",
];
const FILES: [&str; 4] = ["Workspace", "Pane", "ReviewView", "ReviewFiles"];
const NOTE_INPUT: [&str; 6] = [
    "Workspace",
    "Pane",
    "ReviewView",
    "ReviewDiff",
    "Editor mode=full",
    "ReviewInput",
];
const SUBMIT_DIALOG: [&str; 4] = [
    "Workspace",
    "Modal",
    "ReviewSubmitDialog",
    "Editor mode=full",
];

/// Chord, key context, action: the keys the Emacs base adds for Review mode.
const KEYS: &[(&str, &[&str], &str)] = &[
    ("ctrl-c w r", &WORKSPACE, "task::NewReview"),
    ("ctrl-c r s", &WORKSPACE, "review::Start"),
    ("ctrl-c r o", &WORKSPACE, "review::Open"),
    ("ctrl-c r q", &WORKSPACE, "review::Exit"),
    ("ctrl-c r p", &WORKSPACE, "review::SwitchPr"),
    ("ctrl-c r t", &WORKSPACE, "review::DiffAgainstTrunk"),
    ("ctrl-c r shift-t", &WORKSPACE, "review::ShowThreads"),
    ("ctrl-c r h", &WORKSPACE, "review::AskAgent"),
    ("ctrl-c r l", &WORKSPACE, "review::ToggleLayout"),
    ("ctrl-c r g", &WORKSPACE, "review::Refresh"),
    ("ctrl-c r shift-s", &WORKSPACE, "review::Submit"),
    ("ctrl-c r a", &WORKSPACE, "review::AddNote"),
    ("ctrl-c r shift-a", &WORKSPACE, "review::AddPrNote"),
    ("ctrl-c r shift-e", &WORKSPACE, "review::EditNote"),
    ("ctrl-c r shift-p", &WORKSPACE, "review::PostNote"),
    ("ctrl-c r x", &WORKSPACE, "review::DeleteNote"),
    ("ctrl-c r k", &WORKSPACE, "review::PruneNotes"),
    ("ctrl-c r shift-f", &WORKSPACE, "review::OpenNotesFile"),
    ("ctrl-c r n", &WORKSPACE, "review::NextNote"),
    ("ctrl-c r shift-n", &WORKSPACE, "review::PreviousNote"),
    ("ctrl-c r r", &WORKSPACE, "review::Reply"),
    ("ctrl-c r c", &WORKSPACE, "review::NewThread"),
    ("ctrl-c r shift-x", &WORKSPACE, "review::ResolveThread"),
    ("ctrl-c r u", &WORKSPACE, "review::UnresolveThread"),
    ("ctrl-c r w", &WORKSPACE, "review::RunWorkflow"),
    ("ctrl-c r shift-r", &WORKSPACE, "review::RegenerateArtifact"),
    ("ctrl-c r i", &WORKSPACE, "review::ShowArtifacts"),
    (
        "ctrl-c r shift-z",
        &WORKSPACE,
        "review::ToggleArtifactsStrip",
    ),
    ("ctrl-c r shift-d", &WORKSPACE, "review::ToggleDescription"),
    ("ctrl-c r b", &WORKSPACE, "review::OpenInBrowser"),
    ("ctrl-c r f", &WORKSPACE, "review::OpenInEditor"),
    ("ctrl-c r ;", &WORKSPACE, "review::ToggleAllFiles"),
    ("ctrl-c r e", &WORKSPACE, "review::ExpandContext"),
    ("t", &FILES, "review::ToggleFileTree"),
    ("n", &DIFF, "review::NextHunk"),
    ("p", &DIFF, "review::PreviousHunk"),
    ("shift-n", &DIFF, "review::NextFile"),
    ("shift-p", &DIFF, "review::PreviousFile"),
    ("]", &DIFF, "review::NextThread"),
    ("[", &DIFF, "review::PreviousThread"),
    ("v", &DIFF, "review::ToggleViewed"),
    ("o", &DIFF, "review::OpenInEditor"),
    ("e", &DIFF, "review::EditNote"),
    ("s", &DIFF, "review::PostNote"),
    ("d", &DIFF, "review::DeleteNote"),
    ("ctrl-c ctrl-c", &NOTE_INPUT, "review::SaveInput"),
    ("ctrl-c ctrl-k", &NOTE_INPUT, "review::CancelInput"),
    ("ctrl-c ctrl-c", &SUBMIT_DIALOG, "review::Submit"),
    ("ctrl-x ctrl-s", &SUBMIT_DIALOG, "review::SaveDraftBody"),
    ("ctrl-c ctrl-v", &SUBMIT_DIALOG, "review::CycleVerdict"),
];

/// Every review action but `review::LoadFile` (RET, bound by the default base) and
/// `review::SaveDraftBody`/`review::CycleVerdict`/`review::SaveInput`/`review::CancelInput` (bound in their own context).
const ALL_ACTIONS: &[&str] = &[
    "review::Start",
    "review::Open",
    "review::Exit",
    "review::RunWorkflow",
    "review::RegenerateArtifact",
    "review::ShowArtifacts",
    "review::ToggleArtifactsStrip",
    "review::AskAgent",
    "review::SwitchPr",
    "review::DiffAgainstTrunk",
    "review::ToggleLayout",
    "review::ToggleViewed",
    "review::OpenInEditor",
    "review::ToggleDescription",
    "review::OpenInBrowser",
    "review::ShowThreads",
    "review::Reply",
    "review::ResolveThread",
    "review::UnresolveThread",
    "review::NewThread",
    "review::AddNote",
    "review::AddPrNote",
    "review::EditNote",
    "review::DeleteNote",
    "review::OpenNotesFile",
    "review::PostNote",
    "review::PruneNotes",
    "review::Submit",
    "review::SaveDraftBody",
    "review::CycleVerdict",
    "review::Refresh",
    "review::ToggleFileTree",
    "review::ToggleAllFiles",
    "review::SaveInput",
    "review::CancelInput",
    "review::ExpandContext",
    "review::NextHunk",
    "review::PreviousHunk",
    "review::NextFile",
    "review::PreviousFile",
    "review::NextThread",
    "review::PreviousThread",
    "review::NextNote",
    "review::PreviousNote",
    "task::NewReview",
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

#[gpui::test]
async fn every_review_action_resolves_to_its_key_under_the_emacs_base(cx: &mut TestAppContext) {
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
        // C-g closes the dialog: the editor lets it through to the dialog's `menu::Cancel`.
        assert!(
            resolve(&keymap, "ctrl-g", &SUBMIT_DIALOG).contains(&"menu::Cancel"),
            "{profile}: ctrl-g in the submit dialog"
        );
        // Every action has a key, and the keys are listed once each.
        for action in ALL_ACTIONS {
            assert!(
                KEYS.iter().any(|(_, _, bound)| bound == action),
                "{action} has no key in the table"
            );
        }
        // The note keys are letters while a note is typed.
        for (input, _, _) in KEYS.iter().filter(|(_, contexts, _)| **contexts == DIFF) {
            assert!(
                !resolve(&keymap, input, &NOTE_INPUT)
                    .iter()
                    .any(|name| name.starts_with("review::")),
                "{profile}: {input} typed in a note"
            );
        }
    }
}

#[gpui::test]
async fn the_review_keys_are_the_same_on_both_platforms(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let bound = |paths: &[&str], cx: &TestAppContext| -> Vec<String> {
        let mut keys: Vec<String> = load(&paths[1..2], cx)
            .iter()
            .filter(|binding| binding.action().name().starts_with("review::"))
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
    assert_eq!(bound(&LINUX, cx), bound(&MACOS, cx));
}

#[gpui::test]
async fn the_default_base_binds_no_review_action_but_load_file(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for path in ["keymaps/default-linux.json", "keymaps/default-macos.json"] {
        let review: Vec<&'static str> = load(&[path], cx)
            .iter()
            .map(|binding| binding.action().name())
            .filter(|name| name.starts_with("review::") || *name == "task::NewReview")
            .collect();
        assert_eq!(review, ["review::LoadFile"], "{path}");
    }
}
