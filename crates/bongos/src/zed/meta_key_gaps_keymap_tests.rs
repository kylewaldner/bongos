//! The Meta keys for sentences, expressions, marking, dabbrev, the other window's scrolling and
//! the `M-g` prefix: they resolve on Linux and on macOS under both Meta keys, picker and isearch
//! prompts keep `M-a` and `M-e` inert, and the keys that were bound before keep their actions.
//! The tests pass `macos` and the meta modifier to the loader explicitly so they run on any
//! platform.

use gpui::{Action, KeyBinding, Keymap, Keystroke, TestAppContext};
use serde_json::json;
use settings::{BaseKeymap, MetaModifier, alt_to_cmd};

use super::keybinding_profile_tests::{EDITOR, TERMINAL, WORKSPACE, first, resolve, stack};
use super::meta_key_keymap_tests::mac_emacs;
use super::tests::init_keymap_test;

const MARK_MODE_EDITOR: [&str; 3] = ["Workspace", "Pane", "Editor mode=full selection_mode"];
const PICKER: [&str; 3] = ["Workspace", "Picker", "Editor mode=single_line"];
const MINIBUFFER_PICKER: [&str; 4] = ["Workspace", "Minibuffer", "Picker", "Editor mode=full"];
const QUICK_SEARCH: [&str; 5] = [
    "Workspace",
    "Minibuffer",
    "ProjectSearchQuick",
    "Picker",
    "Editor mode=full",
];
const FREE_TEXT_PROMPT: [&str; 3] = ["Workspace", "Minibuffer", "Editor mode=full"];
const ISEARCH: [&str; 4] = ["Workspace", "Minibuffer", "Isearch", "Editor mode=full"];
const FILE_FINDER_FIELD: [&str; 4] = [
    "Workspace",
    "FileFinder",
    "Picker",
    "Editor mode=single_line",
];

/// The actions this set of keys binds for the first time.
const NEW_ACTIONS: &[&str] = &[
    "emacs::BackwardSentence",
    "emacs::ForwardSentence",
    "emacs::KillSentence",
    "emacs::MarkParagraph",
    "emacs::MarkWord",
    "emacs::MarkSexp",
    "emacs::ForwardSexp",
    "emacs::BackwardSexp",
    "emacs::DabbrevExpand",
    "emacs::Ignore",
    "window::ScrollOtherWindow",
    "window::ScrollOtherWindowDown",
];

/// The new rows of the `Editor` block, written with `alt-` as the keymaps write them.
const NEW_EDITOR_ROWS: &[(&str, &str)] = &[
    ("alt-a", "emacs::BackwardSentence"),
    ("alt-e", "emacs::ForwardSentence"),
    ("alt-k", "emacs::KillSentence"),
    ("alt-h", "emacs::MarkParagraph"),
    ("ctrl-c h", "emacs::MarkParagraph"),
    ("alt-@", "emacs::MarkWord"),
    ("alt-\\", "emacs::DeleteHorizontalSpace"),
    ("alt-j", "editor::Newline"),
    ("ctrl-alt-j", "editor::Newline"),
    ("alt-/", "emacs::DabbrevExpand"),
    ("alt-,", "emacs::GotoStackBack"),
    ("ctrl-alt-f", "emacs::ForwardSexp"),
    ("ctrl-alt-b", "emacs::BackwardSexp"),
    ("ctrl-alt-@", "emacs::MarkSexp"),
    ("ctrl-alt-\\", "editor::AutoIndent"),
    ("ctrl-alt-v", "window::ScrollOtherWindow"),
    ("ctrl-alt-shift-v", "window::ScrollOtherWindowDown"),
];

/// The motions the region-selection block extends the region with.
const NEW_SELECTION_ROWS: &[(&str, &str)] = &[
    ("alt-a", "emacs::BackwardSentence"),
    ("alt-e", "emacs::ForwardSentence"),
    ("ctrl-alt-f", "emacs::ForwardSexp"),
    ("ctrl-alt-b", "emacs::BackwardSexp"),
];

/// The chords that keep the action they had before these keys were added, in an editor or the
/// workspace. `alt-s` is a prefix, checked through `alt-s /`.
const KEPT: &[(&str, &[&str], &str)] = &[
    ("alt-.", &EDITOR, "emacs::XrefFindDefinitions"),
    ("alt-;", &EDITOR, "avy::GotoCharTimer"),
    ("alt-?", &WORKSPACE, "project_search::Quick"),
    ("alt-s /", &EDITOR, "navigation::SearchBufferLines"),
    ("alt-i", &EDITOR, "emacs::SymbolOverlayPut"),
    ("alt-_", &EDITOR, "editor::Redo"),
    ("ctrl-alt-k", &EDITOR, "emacs::KillWholeLine"),
    ("ctrl-alt-s", &EDITOR, "isearch::ForwardRegexp"),
    ("ctrl-alt-r", &EDITOR, "isearch::BackwardRegexp"),
    ("ctrl-alt-w", &EDITOR, "emacs::AppendNextKill"),
    ("ctrl-alt-z", &EDITOR, "emacs::ZapBackToChar"),
    ("ctrl-alt-;", &EDITOR, "avy::GotoLine"),
    ("ctrl-alt-%", &EDITOR, "query_replace::QueryReplaceRegexp"),
];

/// One loaded profile and how its Meta key is spelled.
struct Profile {
    name: &'static str,
    keymap: Keymap,
    command: bool,
}

impl Profile {
    /// The keys as this profile types them: `alt-` becomes `cmd-` under Command.
    fn keys(&self, keys: &str) -> String {
        if self.command {
            alt_to_cmd(keys)
        } else {
            keys.to_string()
        }
    }
}

fn load(base: BaseKeymap, macos: bool, meta: MetaModifier, cx: &TestAppContext) -> Vec<KeyBinding> {
    cx.update(|cx| super::profile_key_bindings(base, false, macos, meta, cx))
}

/// Linux, macOS with Option as Meta and macOS with Command as Meta.
fn profiles(cx: &TestAppContext) -> Vec<Profile> {
    vec![
        Profile {
            name: "linux",
            keymap: Keymap::new(load(BaseKeymap::Emacs, false, MetaModifier::Alt, cx)),
            command: false,
        },
        Profile {
            name: "macos option",
            keymap: Keymap::new(mac_emacs(MetaModifier::Alt, cx)),
            command: false,
        },
        Profile {
            name: "macos command",
            keymap: Keymap::new(mac_emacs(MetaModifier::Command, cx)),
            command: true,
        },
    ]
}

/// Whether the first binding `input` resolves to in `contexts` runs exactly `action`.
fn runs(keymap: &Keymap, input: &str, contexts: &[&str], action: &dyn Action) -> bool {
    let keystrokes: Vec<Keystroke> = input
        .split(' ')
        .map(|key| Keystroke::parse(key).unwrap())
        .collect();
    let (bindings, _) = keymap.bindings_for_input(&keystrokes, &stack(contexts));
    bindings
        .first()
        .is_some_and(|binding| binding.action().partial_eq(action))
}

#[gpui::test]
async fn the_six_sentence_word_and_symbol_chords_resolve_in_full_editors(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for profile in profiles(cx) {
        for (keys, action) in [
            ("alt-a", "emacs::BackwardSentence"),
            ("alt-e", "emacs::ForwardSentence"),
            ("alt-n", "emacs::SymbolJumpNext"),
            ("alt-p", "emacs::SymbolJumpPrev"),
            ("alt-f", "emacs::ForwardWord"),
            ("alt-b", "emacs::BackwardWord"),
        ] {
            let keys = profile.keys(keys);
            assert_eq!(
                first(&profile.keymap, &keys, &EDITOR),
                Some(action),
                "{}: {keys}",
                profile.name
            );
        }
    }
}

#[gpui::test]
async fn every_new_row_resolves_under_both_meta_keys(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for profile in profiles(cx) {
        for (keys, action) in NEW_EDITOR_ROWS {
            // Command-h stays the macOS hide key; `ctrl-c h` is mark-paragraph there.
            if profile.command && *keys == "alt-h" {
                assert_eq!(
                    first(&profile.keymap, "cmd-h", &EDITOR),
                    Some("bongos::Hide")
                );
                continue;
            }
            let keys = profile.keys(keys);
            assert_eq!(
                first(&profile.keymap, &keys, &EDITOR),
                Some(*action),
                "{}: {keys}",
                profile.name
            );
        }
        for (keys, action) in NEW_SELECTION_ROWS {
            let keys = profile.keys(keys);
            let expected = cx
                .update(|cx| cx.build_action(action, Some(json!({ "select": true }))))
                .unwrap();
            assert!(
                runs(&profile.keymap, &keys, &MARK_MODE_EDITOR, expected.as_ref()),
                "{}: {keys} in mark mode",
                profile.name
            );
        }
        if profile.command {
            assert_eq!(
                first(&profile.keymap, "ctrl-cmd-v", &EDITOR),
                Some("window::ScrollOtherWindow")
            );
            assert_eq!(
                first(&profile.keymap, "ctrl-cmd-f", &EDITOR),
                Some("emacs::ForwardSexp")
            );
        }
    }
}

#[gpui::test]
async fn m_g_is_a_prefix_for_goto_line_and_the_diagnostics(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for profile in profiles(cx) {
        let (names, pending) = resolve(&profile.keymap, &profile.keys("alt-g"), &EDITOR);
        assert!(pending, "{}: M-g waits for a key", profile.name);
        assert!(names.is_empty(), "{}: {names:?}", profile.name);
        for (keys, action) in [
            ("alt-g g", "emacs::GotoLine"),
            ("alt-g alt-g", "emacs::GotoLine"),
            ("alt-g n", "editor::GoToDiagnostic"),
            ("alt-g alt-n", "editor::GoToDiagnostic"),
            ("alt-g p", "editor::GoToPreviousDiagnostic"),
            ("alt-g alt-p", "editor::GoToPreviousDiagnostic"),
        ] {
            let keys = profile.keys(keys);
            assert_eq!(
                first(&profile.keymap, &keys, &EDITOR),
                Some(action),
                "{}: {keys}",
                profile.name
            );
        }
    }
}

#[gpui::test]
async fn the_chords_that_stay_keep_their_actions(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for profile in profiles(cx) {
        for (keys, contexts, action) in KEPT {
            let keys = profile.keys(keys);
            assert_eq!(
                first(&profile.keymap, &keys, contexts),
                Some(*action),
                "{}: {keys}",
                profile.name
            );
        }
    }
}

#[gpui::test]
async fn prompts_treat_m_a_and_m_e_by_their_kind(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for profile in profiles(cx) {
        let m_a = profile.keys("alt-a");
        let m_e = profile.keys("alt-e");
        let name = profile.name;
        assert_eq!(
            first(&profile.keymap, &m_a, &FREE_TEXT_PROMPT),
            Some("emacs::BackwardSentence"),
            "{name}"
        );
        for contexts in [&PICKER[..], &MINIBUFFER_PICKER[..]] {
            for keys in [&m_a, &m_e] {
                assert_eq!(
                    first(&profile.keymap, keys, contexts),
                    Some("emacs::Ignore"),
                    "{name}: {keys} in {contexts:?}"
                );
            }
        }
        // The quick project search session keeps `M-a` inert and binds `M-e` to its exclude.
        assert_eq!(
            first(&profile.keymap, &m_a, &QUICK_SEARCH),
            Some("emacs::Ignore"),
            "{name}"
        );
        assert_eq!(
            first(&profile.keymap, &m_e, &QUICK_SEARCH),
            Some("project_search::QuickSetExclude"),
            "{name}"
        );
        assert_eq!(
            first(&profile.keymap, &m_e, &ISEARCH),
            Some("isearch::EditString"),
            "{name}"
        );
        assert_eq!(
            first(&profile.keymap, &m_a, &ISEARCH),
            Some("emacs::Ignore"),
            "{name}"
        );
    }
}

#[gpui::test]
async fn m_j_is_a_newline_in_full_editors_only(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for profile in profiles(cx) {
        for keys in ["alt-j", "ctrl-alt-j"] {
            let keys = profile.keys(keys);
            for contexts in [&EDITOR[..], &FREE_TEXT_PROMPT[..]] {
                assert_eq!(
                    first(&profile.keymap, &keys, contexts),
                    Some("editor::Newline"),
                    "{}: {keys} in {contexts:?}",
                    profile.name
                );
            }
            for contexts in [&PICKER[..], &FILE_FINDER_FIELD[..]] {
                let (names, _) = resolve(&profile.keymap, &keys, contexts);
                assert!(
                    !names.contains(&"editor::Newline"),
                    "{}: {keys} in {contexts:?}: {names:?}",
                    profile.name
                );
            }
        }
    }
}

#[gpui::test]
async fn terminal_meta_keys_never_reach_an_emacs_command(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for profile in profiles(cx) {
        let name = profile.name;
        if !profile.command {
            for keys in ["alt-b", "alt-f"] {
                assert_eq!(
                    first(&profile.keymap, keys, &TERMINAL),
                    Some("terminal::SendText"),
                    "{name}: {keys}"
                );
            }
        }
        for keys in [
            "alt-b",
            "alt-f",
            "alt-d",
            "ctrl-alt-v",
            "ctrl-alt-f",
            "alt-a",
        ] {
            let keys = profile.keys(keys);
            let (names, _) = resolve(&profile.keymap, &keys, &TERMINAL);
            assert!(
                !names
                    .iter()
                    .any(|action| action.starts_with("emacs::") || action.starts_with("window::")),
                "{name}: {keys} in a terminal: {names:?}"
            );
        }
        if name != "linux" {
            // M-C-v takes `ctrl-cmd-v` under Command; the terminal keeps pasting text on it.
            assert_eq!(
                first(&profile.keymap, "ctrl-cmd-v", &TERMINAL),
                Some("terminal::PasteText"),
                "{name}"
            );
        }
    }
}

#[gpui::test]
async fn command_h_keeps_hide_and_the_file_finder_split(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let keymap = Keymap::new(mac_emacs(MetaModifier::Command, cx));
    assert_eq!(first(&keymap, "cmd-h", &EDITOR), Some("bongos::Hide"));
    assert_eq!(first(&keymap, "cmd-h", &WORKSPACE), Some("bongos::Hide"));
    assert_eq!(
        first(&keymap, "cmd-h", &FILE_FINDER_FIELD),
        Some("pane::SplitLeft")
    );
    assert_eq!(
        first(&keymap, "ctrl-c h", &EDITOR),
        Some("emacs::MarkParagraph")
    );
}

#[gpui::test]
async fn vim_and_vscode_bind_none_of_the_new_keys(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for base in [BaseKeymap::VSCode, BaseKeymap::Vim] {
        for (macos, meta) in [
            (false, MetaModifier::Alt),
            (true, MetaModifier::Alt),
            (true, MetaModifier::Command),
        ] {
            let bindings = load(base, macos, meta, cx);
            for binding in &bindings {
                let action = binding.action().name();
                assert!(
                    !NEW_ACTIONS.contains(&action),
                    "{base:?} macos={macos} {meta:?}: {action} is bound"
                );
            }
            // The goto-line prefix and the stand-in row stay out of these profiles, also as
            // leader rows derived from the Emacs keymap.
            let keymap = Keymap::new(bindings);
            for keys in ["alt-g g", "ctrl-k b h", "cmd-k b h", "space h"] {
                for contexts in [&EDITOR[..], &WORKSPACE[..]] {
                    let (names, _) = resolve(&keymap, keys, contexts);
                    assert!(
                        !names.contains(&"emacs::GotoLine")
                            && !names.contains(&"emacs::MarkParagraph"),
                        "{base:?} macos={macos} {meta:?}: {keys} {names:?}"
                    );
                }
            }
        }
    }
}
