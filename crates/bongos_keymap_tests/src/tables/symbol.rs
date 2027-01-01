//! The keys of symbol jump, symbol overlays and the goto stack in the Emacs base keymap: `alt-n`,
//! `alt-p`, `alt-i` and `alt-shift-i` in full editors, `ctrl-c x h` in the workspace, and the
//! arrows of center pane editors (`left`, `right` and `up` walk and push the goto stack, `down`
//! stays Zed's). Everywhere else the arrows keep what they did before: the expected resolution is
//! the same profile without the goto stack rows, which `Load::ProfileWithout` loads. That the keys
//! are registered and the names Settings > Keymap and the palette show for them stay in the app's
//! `symbol_key_window_tests`, which need the command palette.

use gpui::{KeyBinding, Keymap, TestAppContext};
use settings::{BaseKeymap, MetaModifier};

use crate::harness::{self, Expect, Load, Platform, Row};

const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const WORKSPACE: &[&str] = &["Workspace"];
const PANE: &[&str] = &["Workspace", "Pane"];
const PANE_TERMINAL: &[&str] = &["Workspace", "Pane", "Terminal"];
const VIM_NORMAL: &[&str] = &[
    "Workspace",
    "Pane",
    "Editor mode=full vim_mode=normal vim_operator=none VimControl",
];

const STACK_ACTIONS: [(&str, &str); 3] = [
    ("left", "emacs::GotoStackBack"),
    ("right", "emacs::GotoStackForward"),
    ("up", "emacs::GotoStackPush"),
];

/// The names of the goto stack actions, which `is_stack_row` matches by prefix.
const GOTO_STACK: &[&str] = &[
    "emacs::GotoStackBack",
    "emacs::GotoStackForward",
    "emacs::GotoStackPush",
];

const ARROWS: [&str; 4] = ["left", "right", "up", "down"];

/// A center pane editor with a region (mark mode).
const REGION_EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full selection_mode"];

/// Places whose arrows are not stack keys, with what they are.
const NATIVE: &[(&str, &[&str])] = &[
    ("pane", &["Workspace", "Pane"]),
    (
        "pane single-line editor",
        &["Workspace", "Pane", "Editor mode=single_line"],
    ),
    (
        "pane auto-height editor",
        &["Workspace", "Pane", "Editor mode=auto_height"],
    ),
    (
        "buffer search",
        &[
            "Workspace",
            "Pane",
            "BufferSearchBar",
            "Editor mode=auto_height",
        ],
    ),
    (
        "buffer search, single line",
        &[
            "Workspace",
            "Pane",
            "BufferSearchBar",
            "Editor mode=single_line",
        ],
    ),
    (
        "picker query",
        &["Workspace", "Modal", "Picker", "Editor mode=single_line"],
    ),
    (
        "minibuffer",
        &["Workspace", "Minibuffer", "Picker", "Editor mode=full"],
    ),
    (
        "minibuffer prompt",
        &["Workspace", "Minibuffer", "Editor mode=full"],
    ),
    ("isearch", &["Workspace", "Isearch", "Editor mode=full"]),
    ("center terminal", PANE_TERMINAL),
    (
        "debugger pane editor",
        &[
            "Workspace",
            "Pane",
            "DebugPanel",
            "Pane",
            "Editor mode=full",
        ],
    ),
    ("project panel", &["Workspace", "Pane", "ProjectPanel"]),
    (
        "completions",
        &["Workspace", "Pane", "Editor mode=full showing_completions"],
    ),
    (
        "completions in a region",
        &[
            "Workspace",
            "Pane",
            "Editor mode=full selection_mode showing_completions",
        ],
    ),
    (
        "code actions",
        &["Workspace", "Pane", "Editor mode=full showing_code_actions"],
    ),
    (
        "signature help",
        &[
            "Workspace",
            "Pane",
            "Editor mode=full showing_signature_help",
        ],
    ),
    (
        "vim insert",
        &["Workspace", "Pane", "Editor mode=full vim_mode=insert"],
    ),
    (
        "vim insert in a region",
        &[
            "Workspace",
            "Pane",
            "Editor mode=full selection_mode vim_mode=insert",
        ],
    ),
    ("vim normal", VIM_NORMAL),
];

/// The Emacs profile as the app loads it, on both platforms.
const fn emacs(vim: bool) -> Load {
    Load::Profile {
        base: BaseKeymap::Emacs,
        vim,
        platform: Platform::Both,
        meta: MetaModifier::Alt,
    }
}

/// The same without the goto stack rows.
const fn emacs_without(vim: bool) -> Load {
    Load::ProfileWithout {
        base: BaseKeymap::Emacs,
        vim,
        platform: Platform::Both,
        meta: MetaModifier::Alt,
        without: "emacs::GotoStack",
    }
}

fn place(name: &str) -> &'static [&'static str] {
    NATIVE.iter().find(|(place, _)| *place == name).unwrap().1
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
    for vim in [false, true] {
        // The arrows walk the goto stack in center pane editors, and `down` is unchanged.
        for contexts in [EDITOR, REGION_EDITOR] {
            for (keys, action) in STACK_ACTIONS {
                add(emacs(vim), contexts, keys, Expect::First(action));
            }
            add(
                emacs_without(vim),
                contexts,
                "down",
                Expect::NoneOf(GOTO_STACK),
            );
        }
        add(
            emacs(vim),
            EDITOR,
            "down",
            Expect::First("editor::MoveDown"),
        );
        add(
            emacs(vim),
            REGION_EDITOR,
            "down",
            Expect::First("editor::SelectDown"),
        );
        // The arrows keep their meaning everywhere else: none is a stack key, and each resolves as
        // it does without the stack rows (the `the_arrows_keep_their_meaning_everywhere_else` test
        // compares the two).
        for &(_, contexts) in NATIVE {
            for keys in ARROWS {
                add(emacs(vim), contexts, keys, Expect::NoneOf(GOTO_STACK));
                add(
                    emacs_without(vim),
                    contexts,
                    keys,
                    Expect::NoneOf(GOTO_STACK),
                );
            }
        }
    }

    // The menus and modes that own an arrow keep it.
    for (keys, name, action) in [
        ("up", "signature help", "editor::SignatureHelpPrevious"),
        ("up", "completions", "editor::ContextMenuPrevious"),
        ("up", "code actions", "editor::ContextMenuPrevious"),
        ("left", "pane single-line editor", "editor::MoveLeft"),
        ("left", "debugger pane editor", "editor::MoveLeft"),
        ("up", "minibuffer", "minibuffer::SelectPrev"),
        (
            "left",
            "project panel",
            "project_panel::CollapseSelectedEntry",
        ),
        (
            "right",
            "project panel",
            "project_panel::ExpandSelectedEntry",
        ),
        ("up", "center terminal", "terminal::SendKeystroke"),
    ] {
        add(emacs(false), place(name), keys, Expect::First(action));
    }
    for (keys, action) in [("left", "editor::MoveLeft"), ("up", "editor::MoveUp")] {
        add(
            emacs(true),
            place("vim insert"),
            keys,
            Expect::First(action),
        );
    }
    add(emacs(true), VIM_NORMAL, "left", Expect::First("vim::Left"));

    // An open menu owns the arrows while the mark is active.
    for (contexts, expected) in [
        (
            &[
                "Workspace",
                "Pane",
                "Editor mode=full selection_mode showing_completions",
            ][..],
            [
                ("up", "editor::ContextMenuPrevious"),
                ("down", "editor::ContextMenuNext"),
                ("pageup", "editor::ContextMenuFirst"),
                ("pagedown", "editor::ContextMenuLast"),
            ],
        ),
        (
            &[
                "Workspace",
                "Pane",
                "Editor mode=full selection_mode showing_code_actions",
            ][..],
            [
                ("up", "editor::ContextMenuPrevious"),
                ("down", "editor::ContextMenuNext"),
                ("pageup", "editor::ContextMenuFirst"),
                ("pagedown", "editor::ContextMenuLast"),
            ],
        ),
        (
            &[
                "Workspace",
                "Pane",
                "Editor mode=full selection_mode showing_signature_help",
            ][..],
            [
                ("up", "editor::SignatureHelpPrevious"),
                ("down", "editor::SignatureHelpNext"),
                ("ctrl-p", "editor::SignatureHelpPrevious"),
                ("ctrl-n", "editor::SignatureHelpNext"),
            ],
        ),
    ] {
        for (keys, action) in expected {
            add(emacs(false), contexts, keys, Expect::First(action));
        }
    }
    // `up` is the goto stack's push key in a center pane editor, so it is not listed here.
    for (keys, action) in [
        ("down", "editor::SelectDown"),
        ("pageup", "editor::SelectPageUp"),
        ("pagedown", "editor::SelectPageDown"),
        ("ctrl-f", "editor::SelectRight"),
    ] {
        add(emacs(false), REGION_EDITOR, keys, Expect::First(action));
    }

    // The symbol and history keys resolve in a full editor.
    for (keys, action) in [
        ("alt-n", "emacs::SymbolJumpNext"),
        ("alt-p", "emacs::SymbolJumpPrev"),
        ("alt-i", "emacs::SymbolOverlayPut"),
        ("alt-shift-i", "emacs::SymbolOverlayRemoveAll"),
        ("ctrl-c x h", "emacs::XrefHistoryList"),
    ] {
        add(emacs(false), EDITOR, keys, Expect::First(action));
    }
    // The history list is a workspace key.
    add(
        emacs(false),
        WORKSPACE,
        "ctrl-c x h",
        Expect::First("emacs::XrefHistoryList"),
    );
    // The hosts that own `alt-n` and `alt-p` keep them.
    for (contexts, next, previous) in [
        (
            &["Workspace", "Minibuffer", "Picker", "Editor mode=full"][..],
            "minibuffer::HistoryNext",
            "minibuffer::HistoryPrev",
        ),
        (
            &["Workspace", "Isearch", "Editor mode=full"][..],
            "isearch::RingNext",
            "isearch::RingPrevious",
        ),
    ] {
        add(emacs(false), contexts, "alt-n", Expect::First(next));
        add(emacs(false), contexts, "alt-p", Expect::First(previous));
    }

    // Pane go back stays reachable without alt-comma.
    add(
        emacs(false),
        EDITOR,
        "alt-,",
        Expect::NotFirst(&["pane::GoBack"]),
    );
    add(
        emacs(false),
        PANE,
        "ctrl-alt-left",
        Expect::First("pane::GoBack"),
    );
    // Zed's own Linux row.
    add(
        Load::Profile {
            base: BaseKeymap::Emacs,
            vim: false,
            platform: Platform::Linux,
            meta: MetaModifier::Alt,
        },
        PANE,
        "ctrl-alt--",
        Expect::First("pane::GoBack"),
    );
    add(emacs(false), PANE, "", Expect::Registered("pane::GoBack"));

    // The other profiles bind none of these commands, and their arrows in an editor are not Emacs
    // ones.
    for (base, vim) in [
        (BaseKeymap::VSCode, false),
        (BaseKeymap::VSCode, true),
        (BaseKeymap::Vim, true),
    ] {
        for keys in ARROWS {
            add(
                Load::Profile {
                    base,
                    vim,
                    platform: Platform::Both,
                    meta: MetaModifier::Alt,
                },
                EDITOR,
                keys,
                Expect::NoneOf(ALL_COMMANDS),
            );
        }
    }
    rows
}

/// Every action the keys above name.
const ALL_COMMANDS: &[&str] = &[
    "emacs::GotoStackBack",
    "emacs::GotoStackForward",
    "emacs::GotoStackPush",
    "emacs::SymbolJumpNext",
    "emacs::SymbolJumpPrev",
    "emacs::SymbolOverlayPut",
    "emacs::SymbolOverlayRemoveAll",
    "emacs::XrefHistoryList",
];

#[gpui::test]
fn the_symbol_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "symbol_keymap_tests", &rows);
    harness::check_census(cx, "symbol_keymap_tests", &rows);
}

fn load_profile(base: BaseKeymap, vim: bool, macos: bool, cx: &TestAppContext) -> Vec<KeyBinding> {
    cx.update(|cx| settings::profile_key_bindings(base, vim, macos, MetaModifier::Alt, cx))
}

fn is_stack_row(binding: &KeyBinding) -> bool {
    binding.action().name().starts_with("emacs::GotoStack")
}

/// The Emacs profile as the app loads it, and the same without the goto stack rows.
fn emacs_keymaps(vim: bool, macos: bool, cx: &TestAppContext) -> (Keymap, Keymap) {
    let all = load_profile(BaseKeymap::Emacs, vim, macos, cx);
    let without = all
        .iter()
        .filter(|binding| !is_stack_row(binding))
        .cloned()
        .collect();
    (Keymap::new(all), Keymap::new(without))
}

/// `down` resolves as it does without the goto stack rows.
#[gpui::test]
fn down_is_unchanged_in_center_pane_editors(cx: &mut TestAppContext) {
    harness::init(cx);
    for macos in [false, true] {
        for vim in [false, true] {
            let (keymap, without) = emacs_keymaps(vim, macos, cx);
            for contexts in [EDITOR, REGION_EDITOR] {
                assert_eq!(
                    harness::resolve(&keymap, "down", contexts),
                    harness::resolve(&without, "down", contexts),
                    "macos={macos} vim={vim}: down in {contexts:?}"
                );
            }
        }
    }
}

#[gpui::test]
fn the_arrows_keep_their_meaning_everywhere_else(cx: &mut TestAppContext) {
    harness::init(cx);
    for macos in [false, true] {
        for vim in [false, true] {
            let (keymap, without) = emacs_keymaps(vim, macos, cx);
            for (place, contexts) in NATIVE {
                for input in ARROWS {
                    let resolved = harness::resolve(&keymap, input, contexts);
                    assert!(
                        !resolved
                            .0
                            .iter()
                            .any(|name| name.starts_with("emacs::GotoStack")),
                        "macos={macos} vim={vim}: {input} in the {place}: {resolved:?}"
                    );
                    assert_eq!(
                        resolved,
                        harness::resolve(&without, input, contexts),
                        "macos={macos} vim={vim}: {input} in the {place}"
                    );
                }
            }
        }
    }
}

#[gpui::test]
fn the_other_profiles_bind_none_of_these_commands(cx: &mut TestAppContext) {
    harness::init(cx);
    for macos in [false, true] {
        for (base, vim) in [
            (BaseKeymap::VSCode, false),
            (BaseKeymap::VSCode, true),
            (BaseKeymap::Vim, true),
        ] {
            let bindings = load_profile(base, vim, macos, cx);
            for binding in &bindings {
                let name = binding.action().name();
                assert!(
                    !ALL_COMMANDS.contains(&name),
                    "macos={macos} {base:?} vim={vim}: {name}"
                );
            }
            let keymap = Keymap::new(bindings);
            for input in ARROWS {
                assert!(
                    !harness::resolve(&keymap, input, EDITOR)
                        .0
                        .iter()
                        .any(|name| name.starts_with("emacs::")),
                    "macos={macos} {base:?}: {input}"
                );
            }
        }
    }
}
