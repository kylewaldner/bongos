//! The Meta keys for sentences, expressions, marking, dabbrev, the other window's scrolling and
//! the `M-g` prefix: they resolve on Linux and on macOS under both Meta keys, picker and isearch
//! prompts keep `M-a` and `M-e` inert, and the keys that were bound before keep their actions.
//! The loads pass `macos` and the meta modifier explicitly so they run on any platform.

use gpui::{Action, Keymap, Keystroke, TestAppContext};
use serde_json::json;
use settings::{BaseKeymap, MetaModifier, alt_to_cmd};

use crate::harness::{self, Expect, Load, Platform, Row};

const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const WORKSPACE: &[&str] = &["Workspace"];
const TERMINAL: &[&str] = &["Workspace", "Pane", "Terminal"];
const MARK_MODE_EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full selection_mode"];
const PICKER: &[&str] = &["Workspace", "Picker", "Editor mode=single_line"];
const MINIBUFFER_PICKER: &[&str] = &["Workspace", "Minibuffer", "Picker", "Editor mode=full"];
const QUICK_SEARCH: &[&str] = &[
    "Workspace",
    "Minibuffer",
    "ProjectSearchQuick",
    "Picker",
    "Editor mode=full",
];
const FREE_TEXT_PROMPT: &[&str] = &["Workspace", "Minibuffer", "Editor mode=full"];
const ISEARCH: &[&str] = &["Workspace", "Minibuffer", "Isearch", "Editor mode=full"];
const FILE_FINDER_FIELD: &[&str] = &[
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
    ("alt-.", EDITOR, "emacs::XrefFindDefinitions"),
    ("alt-;", EDITOR, "avy::GotoCharTimer"),
    ("alt-?", WORKSPACE, "project_search::Quick"),
    ("alt-s /", EDITOR, "navigation::SearchBufferLines"),
    ("alt-i", EDITOR, "emacs::SymbolOverlayPut"),
    ("alt-_", EDITOR, "editor::Redo"),
    ("ctrl-alt-k", EDITOR, "emacs::KillWholeLine"),
    ("ctrl-alt-s", EDITOR, "isearch::ForwardRegexp"),
    ("ctrl-alt-r", EDITOR, "isearch::BackwardRegexp"),
    ("ctrl-alt-w", EDITOR, "emacs::AppendNextKill"),
    ("ctrl-alt-z", EDITOR, "emacs::ZapBackToChar"),
    ("ctrl-alt-;", EDITOR, "avy::GotoLine"),
    ("ctrl-alt-%", EDITOR, "query_replace::QueryReplaceRegexp"),
];

/// A Meta key a terminal keeps and the Emacs or window action it must not run.
const TERMINAL_KEYS: &[(&str, &str)] = &[
    ("alt-b", "emacs::BackwardWord"),
    ("alt-f", "emacs::ForwardWord"),
    ("alt-d", "emacs::KillWord"),
    ("ctrl-alt-v", "window::ScrollOtherWindow"),
    ("ctrl-alt-f", "emacs::ForwardSexp"),
    ("alt-a", "emacs::BackwardSentence"),
];

const fn emacs(platform: Platform, meta: MetaModifier) -> Load {
    Load::Profile {
        base: BaseKeymap::Emacs,
        vim: false,
        platform,
        meta,
    }
}

/// One loaded profile and how its Meta key is spelled.
#[derive(Clone, Copy)]
struct Profile {
    name: &'static str,
    load: Load,
    command: bool,
}

impl Profile {
    /// The keys as this profile types them: `alt-` becomes `cmd-` under Command. The spelling is
    /// leaked: it lives as long as the test process.
    fn keys(&self, keys: &'static str) -> &'static str {
        if self.command {
            Box::leak(alt_to_cmd(keys).into_boxed_str())
        } else {
            keys
        }
    }
}

/// Linux, macOS with Option as Meta and macOS with Command as Meta.
const PROFILES: [Profile; 3] = [
    Profile {
        name: "linux",
        load: emacs(Platform::Linux, MetaModifier::Alt),
        command: false,
    },
    Profile {
        name: "macos option",
        load: emacs(Platform::MacOs, MetaModifier::Alt),
        command: false,
    },
    Profile {
        name: "macos command",
        load: emacs(Platform::MacOs, MetaModifier::Command),
        command: true,
    },
];

const COMMAND: Load = emacs(Platform::MacOs, MetaModifier::Command);

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    for profile in PROFILES {
        let mut add = |contexts, keys, expect| {
            rows.push(Row {
                load: profile.load,
                contexts,
                keys,
                expect,
            });
        };
        // The six sentence, word and symbol chords resolve in full editors.
        for (keys, action) in [
            ("alt-a", "emacs::BackwardSentence"),
            ("alt-e", "emacs::ForwardSentence"),
            ("alt-n", "emacs::SymbolJumpNext"),
            ("alt-p", "emacs::SymbolJumpPrev"),
            ("alt-f", "emacs::ForwardWord"),
            ("alt-b", "emacs::BackwardWord"),
        ] {
            add(EDITOR, profile.keys(keys), Expect::First(action));
        }

        // Every new row resolves under both Meta keys. Command-h stays the macOS hide key;
        // `ctrl-c h` is mark-paragraph there.
        for &(keys, action) in NEW_EDITOR_ROWS {
            if profile.command && keys == "alt-h" {
                add(EDITOR, "cmd-h", Expect::First("bongos::Hide"));
                continue;
            }
            add(EDITOR, profile.keys(keys), Expect::First(action));
        }
        for &(keys, action) in NEW_SELECTION_ROWS {
            add(MARK_MODE_EDITOR, profile.keys(keys), Expect::First(action));
        }
        if profile.command {
            add(
                EDITOR,
                "ctrl-cmd-v",
                Expect::First("window::ScrollOtherWindow"),
            );
            add(EDITOR, "ctrl-cmd-f", Expect::First("emacs::ForwardSexp"));
        }

        // M-g is a prefix for goto line and the diagnostics.
        add(EDITOR, profile.keys("alt-g"), Expect::PendingAlone);
        for (keys, action) in [
            ("alt-g g", "emacs::GotoLine"),
            ("alt-g alt-g", "emacs::GotoLine"),
            ("alt-g n", "editor::GoToDiagnostic"),
            ("alt-g alt-n", "editor::GoToDiagnostic"),
            ("alt-g p", "editor::GoToPreviousDiagnostic"),
            ("alt-g alt-p", "editor::GoToPreviousDiagnostic"),
        ] {
            add(EDITOR, profile.keys(keys), Expect::First(action));
        }

        // The chords that stay keep their actions.
        for &(keys, contexts, action) in KEPT {
            add(contexts, profile.keys(keys), Expect::First(action));
        }

        // Prompts treat M-a and M-e by their kind.
        let m_a = profile.keys("alt-a");
        let m_e = profile.keys("alt-e");
        add(
            FREE_TEXT_PROMPT,
            m_a,
            Expect::First("emacs::BackwardSentence"),
        );
        for contexts in [PICKER, MINIBUFFER_PICKER] {
            for keys in [m_a, m_e] {
                add(contexts, keys, Expect::First("emacs::Ignore"));
            }
        }
        // The quick project search session keeps `M-a` inert and binds `M-e` to its exclude.
        add(QUICK_SEARCH, m_a, Expect::First("emacs::Ignore"));
        add(
            QUICK_SEARCH,
            m_e,
            Expect::First("project_search::QuickSetExclude"),
        );
        add(ISEARCH, m_e, Expect::First("isearch::EditString"));
        add(ISEARCH, m_a, Expect::First("emacs::Ignore"));

        // M-j is a newline in full editors only.
        for keys in ["alt-j", "ctrl-alt-j"] {
            let keys = profile.keys(keys);
            for contexts in [EDITOR, FREE_TEXT_PROMPT] {
                add(contexts, keys, Expect::First("editor::Newline"));
            }
            for contexts in [PICKER, FILE_FINDER_FIELD] {
                add(contexts, keys, Expect::NoneOf(&["editor::Newline"]));
            }
        }

        // Terminal Meta keys never reach an Emacs command.
        if !profile.command {
            for keys in ["alt-b", "alt-f"] {
                add(TERMINAL, keys, Expect::First("terminal::SendText"));
            }
        }
        for &(keys, action) in TERMINAL_KEYS {
            let actions: &'static [&'static str] = Box::leak(Box::new([action]));
            add(TERMINAL, profile.keys(keys), Expect::NoneOf(actions));
        }
        if profile.name != "linux" {
            // M-C-v takes `ctrl-cmd-v` under Command; the terminal keeps pasting text on it.
            add(TERMINAL, "ctrl-cmd-v", Expect::First("terminal::PasteText"));
        }
    }

    // Command-h keeps hide and the file finder split.
    let mut add = |contexts, keys, expect| {
        rows.push(Row {
            load: COMMAND,
            contexts,
            keys,
            expect,
        });
    };
    add(EDITOR, "cmd-h", Expect::First("bongos::Hide"));
    add(WORKSPACE, "cmd-h", Expect::First("bongos::Hide"));
    add(FILE_FINDER_FIELD, "cmd-h", Expect::First("pane::SplitLeft"));
    add(EDITOR, "ctrl-c h", Expect::First("emacs::MarkParagraph"));

    // Vim and VS Code bind none of the new keys: the goto-line prefix and the stand-in row stay
    // out of these profiles, also as leader rows derived from the Emacs keymap.
    for base in [BaseKeymap::VSCode, BaseKeymap::Vim] {
        for (platform, meta) in [
            (Platform::Linux, MetaModifier::Alt),
            (Platform::MacOs, MetaModifier::Alt),
            (Platform::MacOs, MetaModifier::Command),
        ] {
            for keys in ["alt-g g", "ctrl-k b h", "cmd-k b h", "space h"] {
                for contexts in [EDITOR, WORKSPACE] {
                    rows.push(Row {
                        load: Load::Profile {
                            base,
                            vim: false,
                            platform,
                            meta,
                        },
                        contexts,
                        keys,
                        expect: Expect::NoneOf(&["emacs::GotoLine", "emacs::MarkParagraph"]),
                    });
                }
            }
        }
    }
    rows
}

#[gpui::test]
fn the_meta_gap_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "meta_key_gaps_keymap_tests", &rows);
    harness::check_census(cx, "meta_key_gaps_keymap_tests", &rows);
}

/// Whether the first binding `input` resolves to in `contexts` runs exactly `action`.
fn runs(keymap: &Keymap, input: &str, contexts: &[&str], action: &dyn Action) -> bool {
    let keystrokes: Vec<Keystroke> = input
        .split(' ')
        .map(|key| Keystroke::parse(key).unwrap())
        .collect();
    let (bindings, _) = keymap.bindings_for_input(&keystrokes, &harness::stack(contexts));
    bindings
        .first()
        .is_some_and(|binding| binding.action().partial_eq(action))
}

/// The loaded keymap of a profile.
fn keymap_of(profile: &Profile, cx: &TestAppContext) -> Keymap {
    let (macos, meta) = match profile.name {
        "linux" => (false, MetaModifier::Alt),
        "macos option" => (true, MetaModifier::Alt),
        _ => (true, MetaModifier::Command),
    };
    Keymap::new(
        cx.update(|cx| settings::profile_key_bindings(BaseKeymap::Emacs, false, macos, meta, cx)),
    )
}

#[gpui::test]
fn the_selection_rows_extend_the_region_under_both_meta_keys(cx: &mut TestAppContext) {
    harness::init(cx);
    for profile in PROFILES {
        let keymap = keymap_of(&profile, cx);
        for (keys, action) in NEW_SELECTION_ROWS {
            let keys = profile.keys(keys);
            let expected = cx
                .update(|cx| cx.build_action(action, Some(json!({ "select": true }))))
                .unwrap();
            assert!(
                runs(&keymap, keys, MARK_MODE_EDITOR, expected.as_ref()),
                "{}: {keys} in mark mode",
                profile.name
            );
        }
    }
}

#[gpui::test]
fn terminal_meta_keys_never_reach_an_emacs_command(cx: &mut TestAppContext) {
    harness::init(cx);
    for profile in PROFILES {
        let keymap = keymap_of(&profile, cx);
        let name = profile.name;
        for keys in [
            "alt-b",
            "alt-f",
            "alt-d",
            "ctrl-alt-v",
            "ctrl-alt-f",
            "alt-a",
        ] {
            let keys = profile.keys(keys);
            let (names, _) = harness::resolve(&keymap, keys, TERMINAL);
            assert!(
                !names
                    .iter()
                    .any(|action| action.starts_with("emacs::") || action.starts_with("window::")),
                "{name}: {keys} in a terminal: {names:?}"
            );
        }
    }
}

#[gpui::test]
fn vim_and_vscode_bind_none_of_the_new_keys(cx: &mut TestAppContext) {
    harness::init(cx);
    for base in [BaseKeymap::VSCode, BaseKeymap::Vim] {
        for (macos, meta) in [
            (false, MetaModifier::Alt),
            (true, MetaModifier::Alt),
            (true, MetaModifier::Command),
        ] {
            let bindings =
                cx.update(|cx| settings::profile_key_bindings(base, false, macos, meta, cx));
            for binding in &bindings {
                let action = binding.action().name();
                assert!(
                    !NEW_ACTIONS.contains(&action),
                    "{base:?} macos={macos} {meta:?}: {action} is bound"
                );
            }
        }
    }
}
