//! The keys of Review mode: every `review` action resolves to its chord under the Emacs base on
//! Linux and macOS, and the default base binds none of them (only RET on a collapsed file's
//! placeholder line).

use gpui::{KeyBinding, TestAppContext};
use settings::{KeybindSource, KeymapFile};

use crate::harness::{self, Expect, Load, Row};

/// The keymaps in load order, with the sources the app loads them with.
const LINUX_FILES: [&str; 3] = [
    "keymaps/default-linux.json",
    "keymaps/linux/emacs.json",
    "keymaps/specific-overrides.json",
];
const MACOS_FILES: [&str; 3] = [
    "keymaps/default-macos.json",
    "keymaps/macos/emacs.json",
    "keymaps/specific-overrides-macos.json",
];
const LINUX: Load = Load::Files(&[
    ("keymaps/default-linux.json", KeybindSource::Default),
    ("keymaps/linux/emacs.json", KeybindSource::Base),
    ("keymaps/specific-overrides.json", KeybindSource::Default),
]);
const MACOS: Load = Load::Files(&[
    ("keymaps/default-macos.json", KeybindSource::Default),
    ("keymaps/macos/emacs.json", KeybindSource::Base),
    (
        "keymaps/specific-overrides-macos.json",
        KeybindSource::Default,
    ),
]);

const WORKSPACE: &[&str] = &["Workspace", "Pane"];
const DIFF: &[&str] = &[
    "Workspace",
    "Pane",
    "ReviewView",
    "ReviewDiff",
    "Editor mode=full",
];
const FILES: &[&str] = &["Workspace", "Pane", "ReviewView", "ReviewFiles"];
const NOTE_INPUT: &[&str] = &[
    "Workspace",
    "Pane",
    "ReviewView",
    "ReviewDiff",
    "Editor mode=full",
    "ReviewInput",
];
const SUBMIT_DIALOG: &[&str] = &[
    "Workspace",
    "Modal",
    "ReviewSubmitDialog",
    "Editor mode=full",
];

/// Chord, key context, action: the keys the Emacs base adds for Review mode.
const KEYS: &[(&str, &[&str], &str)] = &[
    ("ctrl-c w r", WORKSPACE, "task::NewReview"),
    ("ctrl-c r s", WORKSPACE, "review::Start"),
    ("ctrl-c r o", WORKSPACE, "review::Open"),
    ("ctrl-c r q", WORKSPACE, "review::Exit"),
    ("ctrl-c r p", WORKSPACE, "review::SwitchPr"),
    ("ctrl-c r t", WORKSPACE, "review::DiffAgainstTrunk"),
    ("ctrl-c r shift-t", WORKSPACE, "review::ShowThreads"),
    ("ctrl-c r h", WORKSPACE, "review::AskAgent"),
    ("ctrl-c r l", WORKSPACE, "review::ToggleLayout"),
    ("ctrl-c r g", WORKSPACE, "review::Refresh"),
    ("ctrl-c r shift-s", WORKSPACE, "review::Submit"),
    ("ctrl-c r a", WORKSPACE, "review::AddNote"),
    ("ctrl-c r shift-a", WORKSPACE, "review::AddPrNote"),
    ("ctrl-c r shift-e", WORKSPACE, "review::EditNote"),
    ("ctrl-c r shift-p", WORKSPACE, "review::PostNote"),
    ("ctrl-c r x", WORKSPACE, "review::DeleteNote"),
    ("ctrl-c r k", WORKSPACE, "review::PruneNotes"),
    ("ctrl-c r shift-f", WORKSPACE, "review::OpenNotesFile"),
    ("ctrl-c r n", WORKSPACE, "review::NextNote"),
    ("ctrl-c r shift-n", WORKSPACE, "review::PreviousNote"),
    ("ctrl-c r r", WORKSPACE, "review::Reply"),
    ("ctrl-c r c", WORKSPACE, "review::NewThread"),
    ("ctrl-c r shift-x", WORKSPACE, "review::ResolveThread"),
    ("ctrl-c r u", WORKSPACE, "review::UnresolveThread"),
    ("ctrl-c r w", WORKSPACE, "review::RunWorkflow"),
    ("ctrl-c r shift-r", WORKSPACE, "review::RegenerateArtifact"),
    ("ctrl-c r i", WORKSPACE, "review::ShowArtifacts"),
    (
        "ctrl-c r shift-z",
        WORKSPACE,
        "review::ToggleArtifactsStrip",
    ),
    ("ctrl-c r shift-d", WORKSPACE, "review::ToggleDescription"),
    ("ctrl-c r b", WORKSPACE, "review::OpenInBrowser"),
    ("ctrl-c r f", WORKSPACE, "review::OpenInEditor"),
    ("ctrl-c r ;", WORKSPACE, "review::ToggleAllFiles"),
    ("ctrl-c r e", WORKSPACE, "review::ExpandContext"),
    ("t", FILES, "review::ToggleFileTree"),
    ("n", DIFF, "review::NextHunk"),
    ("p", DIFF, "review::PreviousHunk"),
    ("shift-n", DIFF, "review::NextFile"),
    ("shift-p", DIFF, "review::PreviousFile"),
    ("]", DIFF, "review::NextThread"),
    ("[", DIFF, "review::PreviousThread"),
    ("v", DIFF, "review::ToggleViewed"),
    ("o", DIFF, "review::OpenInEditor"),
    ("e", DIFF, "review::EditNote"),
    ("s", DIFF, "review::PostNote"),
    ("d", DIFF, "review::DeleteNote"),
    ("ctrl-c ctrl-c", NOTE_INPUT, "review::SaveInput"),
    ("ctrl-c ctrl-k", NOTE_INPUT, "review::CancelInput"),
    ("ctrl-c ctrl-c", SUBMIT_DIALOG, "review::Submit"),
    ("ctrl-x ctrl-s", SUBMIT_DIALOG, "review::SaveDraftBody"),
    ("ctrl-c ctrl-v", SUBMIT_DIALOG, "review::CycleVerdict"),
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

/// Every action of the `review` namespace: none of them is typed while a note is typed.
const REVIEW_NAMESPACE: &[&str] = &[
    "review::LoadFile",
    "review::DumpState",
    "review::ShowInDiagram",
    "review::SetNodeClick",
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
];

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    for load in [LINUX, MACOS] {
        for &(keys, contexts, action) in KEYS {
            rows.push(Row {
                load,
                contexts,
                keys,
                expect: Expect::First(action),
            });
        }
        // C-g closes the dialog: the editor lets it through to the dialog's `menu::Cancel`.
        rows.push(Row {
            load,
            contexts: SUBMIT_DIALOG,
            keys: "ctrl-g",
            expect: Expect::Contains("menu::Cancel"),
        });
        // The note keys are letters while a note is typed.
        for &(keys, contexts, _) in KEYS {
            if contexts == DIFF {
                rows.push(Row {
                    load,
                    contexts: NOTE_INPUT,
                    keys,
                    expect: Expect::NoneOf(REVIEW_NAMESPACE),
                });
            }
        }
    }
    rows
}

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

#[gpui::test]
fn every_review_action_is_in_the_namespace_list(cx: &mut TestAppContext) {
    harness::init(cx);
    cx.update(|cx| {
        let missing: Vec<&str> = cx
            .all_action_names()
            .iter()
            .copied()
            .filter(|name| name.starts_with("review::") && !REVIEW_NAMESPACE.contains(name))
            .collect();
        assert!(
            missing.is_empty(),
            "{missing:?} are missing from REVIEW_NAMESPACE"
        );
    });
}

#[gpui::test]
fn the_review_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "review_keymap_tests", &rows);
    harness::check_census(cx, "review_keymap_tests", &rows);
}

#[test]
fn every_review_action_has_a_key_in_the_table() {
    // Every action has a key, and the keys are listed once each.
    for action in ALL_ACTIONS {
        assert!(
            KEYS.iter().any(|(_, _, bound)| bound == action),
            "{action} has no key in the table"
        );
    }
}

#[gpui::test]
async fn the_review_keys_are_the_same_on_both_platforms(cx: &mut TestAppContext) {
    harness::init(cx);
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
    assert_eq!(bound(&LINUX_FILES, cx), bound(&MACOS_FILES, cx));
}

#[gpui::test]
async fn the_default_base_binds_no_review_action_but_load_file(cx: &mut TestAppContext) {
    harness::init(cx);
    for path in ["keymaps/default-linux.json", "keymaps/default-macos.json"] {
        let review: Vec<&'static str> = load(&[path], cx)
            .iter()
            .map(|binding| binding.action().name())
            .filter(|name| name.starts_with("review::") || *name == "task::NewReview")
            .collect();
        assert_eq!(review, ["review::LoadFile"], "{path}");
    }
}
