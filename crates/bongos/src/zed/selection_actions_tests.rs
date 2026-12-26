//! The actions of the removed Selection menu (the editor toolbar dropdown) stay registered, reach
//! the command palette from a focused editor, and keep their keys in every profile.
//!
//! `agent::AddSelectionToThread` is not in the table: its panel was removed, so it has no handler,
//! key or menu use left. Nothing here checks it, so it may stay registered or go.

use editor::Editor;
use gpui::{Keymap, TestAppContext, VisualTestContext};
use project::Project;
use serde_json::json;
use settings::BaseKeymap;
use std::path::PathBuf;
use util::path;
use workspace::{MultiWorkspace, OpenOptions};

use super::keybinding_profile_tests::{EDITOR, first, load_profile};
use super::tests::{init_keymap_test, init_test};

/// The keys of one profile: what the keymap resolves in an editor, on Linux and on macOS.
/// `None` means the profile binds the action nowhere on that platform. `SHADOWED` means the
/// keymap binds a key to the action that another binding wins in an editor, so no key resolves.
struct Keys {
    linux: Option<&'static str>,
    macos: Option<&'static str>,
}

const SHADOWED: Option<&str> = Some("");

const fn keys(linux: Option<&'static str>, macos: Option<&'static str>) -> Keys {
    Keys { linux, macos }
}

/// One former menu entry.
struct Entry {
    label: &'static str,
    action: &'static str,
    emacs: Keys,
    vim: Keys,
    vscode: Keys,
}

/// The same cells under all three profiles.
const fn same(linux: Option<&'static str>, macos: Option<&'static str>) -> [Keys; 3] {
    [keys(linux, macos), keys(linux, macos), keys(linux, macos)]
}

const fn entry(
    label: &'static str,
    action: &'static str,
    [emacs, vim, vscode]: [Keys; 3],
) -> Entry {
    Entry {
        label,
        action,
        emacs,
        vim,
        vscode,
    }
}

const ENTRIES: [Entry; 15] = [
    entry(
        "Select All",
        "editor::SelectAll",
        [
            keys(Some("ctrl-x h"), Some("ctrl-x h")),
            keys(Some("ctrl-a"), Some("super-a")),
            keys(Some("ctrl-a"), Some("super-a")),
        ],
    ),
    entry(
        "Select Next Occurrence",
        "editor::SelectNext",
        [
            keys(Some("ctrl-shift-down"), Some("super-d")),
            keys(Some("ctrl-d"), Some("super-d")),
            keys(Some("ctrl-d"), Some("super-d")),
        ],
    ),
    entry(
        "Expand Selection",
        "editor::SelectLargerSyntaxNode",
        same(Some("alt-shift-right"), Some("ctrl-shift-right")),
    ),
    entry(
        "Shrink Selection",
        "editor::SelectSmallerSyntaxNode",
        same(Some("alt-shift-left"), Some("ctrl-shift-left")),
    ),
    entry(
        "Add Cursor Above",
        "editor::AddSelectionAbove",
        same(Some("alt-shift-up"), Some("alt-super-up")),
    ),
    entry(
        "Add Cursor Below",
        "editor::AddSelectionBelow",
        same(Some("alt-shift-down"), Some("alt-super-down")),
    ),
    entry(
        "Go to Symbol",
        "outline::Toggle",
        same(Some("ctrl-shift-o"), Some("super-shift-o")),
    ),
    entry(
        "Go to Line/Column",
        "go_to_line::Toggle",
        [
            keys(None, None),
            // `ctrl-g` is bound to the action, but `menu::Cancel` wins it in an editor.
            keys(SHADOWED, SHADOWED),
            keys(SHADOWED, SHADOWED),
        ],
    ),
    entry(
        "Next Problem",
        "editor::GoToDiagnostic",
        same(Some("f8"), Some("f8")),
    ),
    entry(
        "Previous Problem",
        "editor::GoToPreviousDiagnostic",
        same(Some("shift-f8"), Some("shift-f8")),
    ),
    entry(
        "Next Hunk",
        "editor::GoToHunk",
        [
            keys(Some("ctrl-f8"), Some("super-f8")),
            keys(Some("alt-."), Some("super-f8")),
            keys(Some("alt-."), Some("super-f8")),
        ],
    ),
    entry(
        "Previous Hunk",
        "editor::GoToPreviousHunk",
        [
            keys(Some("ctrl-shift-f8"), Some("super-shift-f8")),
            keys(Some("alt-,"), Some("super-shift-f8")),
            keys(Some("alt-,"), Some("super-shift-f8")),
        ],
    ),
    entry(
        "Move Line Up",
        "editor::MoveLineUp",
        [
            keys(None, None),
            keys(Some("alt-up"), Some("alt-up")),
            keys(Some("alt-up"), Some("alt-up")),
        ],
    ),
    entry(
        "Move Line Down",
        "editor::MoveLineDown",
        [
            keys(None, None),
            keys(Some("alt-down"), Some("alt-down")),
            keys(Some("alt-down"), Some("alt-down")),
        ],
    ),
    entry(
        "Duplicate Selection",
        "editor::DuplicateLineDown",
        same(Some("ctrl-alt-shift-down"), Some("alt-shift-down")),
    ),
];

#[gpui::test]
async fn every_former_selection_action_is_registered_and_builds(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        let names: Vec<&str> = cx.all_action_names().iter().copied().collect();
        for entry in &ENTRIES {
            let action = cx.build_action(entry.action, None).unwrap_or_else(|error| {
                panic!("{} ({}) does not build: {error}", entry.label, entry.action)
            });
            assert_eq!(action.name(), entry.action, "{}", entry.label);
            assert!(
                names.contains(&entry.action),
                "{} ({}) is not registered",
                entry.label,
                entry.action
            );
        }
    });
}

#[gpui::test]
async fn every_former_selection_action_is_available_in_a_focused_editor(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    // The app starts these two in `main`; the test app state does not.
    cx.update(|cx| {
        go_to_line::init(cx);
        outline::init(cx);
    });
    app_state
        .fs
        .as_fake()
        .insert_tree(path!("/root"), json!({ "file.txt": "hello\nworld\n" }))
        .await;
    let project = Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = &mut VisualTestContext::from_window(*window, cx);
    workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_abs_path(
                PathBuf::from(path!("/root/file.txt")),
                OpenOptions::default(),
                window,
                cx,
            )
        })
        .await
        .unwrap()
        .downcast::<Editor>()
        .unwrap();
    cx.update(|window, cx| {
        window.draw(cx).clear();
    });

    let available: Vec<&'static str> = cx.update(|window, cx| {
        window
            .available_actions(cx)
            .iter()
            .map(|action| action.name())
            .collect()
    });
    for entry in &ENTRIES {
        assert!(
            available.contains(&entry.action),
            "{} ({}) is not available in a focused editor",
            entry.label,
            entry.action
        );
        let hidden = cx.update(|_, cx| {
            let action = cx.build_action(entry.action, None).unwrap();
            command_palette_hooks::CommandPaletteFilter::try_global(cx)
                .is_some_and(|filter| filter.is_hidden(&*action))
        });
        assert!(
            !hidden,
            "{} ({}) is hidden from the command palette",
            entry.label, entry.action
        );
    }
}

#[gpui::test]
async fn every_former_selection_action_keeps_its_key_in_every_profile(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        for (profile, base, vim_enabled) in [
            ("emacs", BaseKeymap::Emacs, false),
            ("vim", BaseKeymap::Vim, true),
            ("vscode", BaseKeymap::VSCode, false),
        ] {
            let bindings = load_profile(base, vim_enabled, macos, cx);
            let names: Vec<&str> = bindings
                .iter()
                .map(|binding| binding.action().name())
                .collect();
            let keymap = Keymap::new(bindings);
            for entry in &ENTRIES {
                let cells = match profile {
                    "emacs" => &entry.emacs,
                    "vim" => &entry.vim,
                    _ => &entry.vscode,
                };
                let key = if macos { cells.macos } else { cells.linux };
                let label = format!("{} ({}) {profile} macos={macos}", entry.label, entry.action);
                match key {
                    Some("") => assert!(names.contains(&entry.action), "{label}"),
                    Some(key) => assert_eq!(
                        first(&keymap, key, &EDITOR),
                        Some(entry.action),
                        "{label}: {key}"
                    ),
                    None => assert!(
                        !names.contains(&entry.action),
                        "{label} has a key now; record it in the table"
                    ),
                }
            }
        }
    }
}
