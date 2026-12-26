//! The project view keys: the global rows (`project: list`, `open`, `code`, `view`) in the Emacs,
//! Vim and VS Code profiles, and the in-buffer rows of the project view and the Projects list,
//! which are the same in every profile.

use gpui::{KeyContext, Keymap, Keystroke, TestAppContext};
use settings::BaseKeymap;

use super::keybinding_profile_tests::{VIM_NORMAL, load_profile};
use super::tests::init_keymap_test;

const GLOBAL_KEYS: &[(&str, &str)] = &[
    ("a", "project::List"),
    ("o", "project::Open"),
    ("e", "project::Code"),
    ("h", "project::View"),
    ("n", "project::New"),
];

const PROJECT_VIEW_ROWS: &[(&str, &str)] = &[
    ("1", "project_view::ShowGraph"),
    ("2", "project_view::ShowNotes"),
    ("3", "project_view::ShowRepositories"),
    ("tab", "project_view::NextView"),
    ("shift-tab", "project_view::PreviousView"),
    ("enter", "project_view::Activate"),
    ("down", "project_view::Next"),
    ("ctrl-n", "project_view::Next"),
    ("up", "project_view::Previous"),
    ("ctrl-p", "project_view::Previous"),
    ("n", "project_view::NewNote"),
    ("a", "project_view::AddRepository"),
    ("d", "project_view::RemoveRepository"),
];

const PROJECTS_LIST_ROWS: &[(&str, &str)] = &[
    ("enter", "projects_list::Activate"),
    ("down", "projects_list::Next"),
    ("ctrl-n", "projects_list::Next"),
    ("up", "projects_list::Previous"),
    ("ctrl-p", "projects_list::Previous"),
    ("n", "projects_list::New"),
    ("shift-a", "projects_list::Archive"),
    ("shift-u", "projects_list::Unarchive"),
    ("a", "projects_list::ToggleArchived"),
    ("/", "projects_list::Filter"),
];

const WORKSPACE: [&str; 2] = ["Workspace", "Pane"];

fn resolve(keymap: &Keymap, input: &str, contexts: &[&str]) -> (Vec<&'static str>, bool) {
    let keys: Vec<Keystroke> = input
        .split(' ')
        .map(|key| Keystroke::parse(key).unwrap())
        .collect();
    let stack: Vec<KeyContext> = contexts
        .iter()
        .map(|context| KeyContext::parse(context).unwrap())
        .collect();
    let (bindings, pending) = keymap.bindings_for_input(&keys, &stack);
    (
        bindings
            .iter()
            .map(|binding| binding.action().name())
            .collect(),
        pending,
    )
}

/// Every profile with the key sequence that reaches the Work tree and the context it runs in.
fn profiles(macos: bool) -> Vec<(BaseKeymap, bool, &'static str, &'static [&'static str])> {
    let vscode = if macos { "cmd-k b w p" } else { "ctrl-k b w p" };
    vec![
        (BaseKeymap::Emacs, false, "ctrl-c w p", &WORKSPACE),
        (BaseKeymap::VSCode, false, vscode, &WORKSPACE),
        (BaseKeymap::Vim, true, "space w p", &VIM_NORMAL),
    ]
}

#[gpui::test]
async fn the_global_project_keys_resolve_in_every_profile(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        for (base, vim, prefix, contexts) in profiles(macos) {
            let keymap = Keymap::new(load_profile(base, vim, macos, cx));
            for (key, action) in GLOBAL_KEYS {
                let input = format!("{prefix} {key}");
                let (names, pending) = resolve(&keymap, &input, contexts);
                assert_eq!(
                    names.first(),
                    Some(action),
                    "{base:?} macos={macos}: {input}"
                );
                assert!(!pending, "{base:?} macos={macos}: {input}");
            }
        }
    }
}

#[gpui::test]
async fn project_code_binding_works_and_takes_the_prefix_argument_form(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        for (base, vim, prefix, contexts) in profiles(macos) {
            let keymap = Keymap::new(load_profile(base, vim, macos, cx));
            let input = format!("{prefix} e");
            let keys: Vec<Keystroke> = input
                .split(' ')
                .map(|key| Keystroke::parse(key).unwrap())
                .collect();
            let stack: Vec<KeyContext> = contexts
                .iter()
                .map(|context| KeyContext::parse(context).unwrap())
                .collect();
            let (bindings, _) = keymap.bindings_for_input(&keys, &stack);
            let binding = bindings.first().expect("project: code is bound");
            // The bare key is the action with the worktree flag off.
            assert_eq!(
                binding.action().name(),
                "project::Code",
                "{base:?} macos={macos}"
            );
        }
    }
}

#[gpui::test]
async fn the_in_buffer_rows_resolve_in_every_profile(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        for (base, vim) in [
            (BaseKeymap::Emacs, false),
            (BaseKeymap::VSCode, false),
            (BaseKeymap::Vim, true),
        ] {
            let keymap = Keymap::new(load_profile(base, vim, macos, cx));
            let view = [
                "Workspace",
                "Pane",
                "ProjectView",
                "major_mode=project-view-mode",
            ];
            for (input, action) in PROJECT_VIEW_ROWS {
                let (names, pending) = resolve(&keymap, input, &view);
                assert_eq!(
                    names.first(),
                    Some(action),
                    "{base:?} macos={macos}: project view {input}"
                );
                assert!(!pending, "{base:?} macos={macos}: project view {input}");
            }
            let list = [
                "Workspace",
                "Pane",
                "ProjectsList",
                "major_mode=projects-list-mode",
            ];
            for (input, action) in PROJECTS_LIST_ROWS {
                let (names, pending) = resolve(&keymap, input, &list);
                assert_eq!(
                    names.first(),
                    Some(action),
                    "{base:?} macos={macos}: projects list {input}"
                );
                assert!(!pending, "{base:?} macos={macos}: projects list {input}");
            }
            // Outside the two buffers the letters bind nothing of theirs.
            for input in ["n", "a", "d", "1"] {
                let (names, _) = resolve(&keymap, input, &WORKSPACE);
                assert!(
                    names.iter().all(|name| !name.starts_with("project_view::")
                        && !name.starts_with("projects_list::")),
                    "{base:?} macos={macos}: {input}"
                );
            }
        }
    }
}

#[gpui::test]
async fn the_picker_row_is_bound_once(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        for (base, vim) in [
            (BaseKeymap::Emacs, false),
            (BaseKeymap::VSCode, false),
            (BaseKeymap::Vim, true),
        ] {
            let bindings = load_profile(base, vim, macos, cx);
            let count = bindings
                .iter()
                .filter(|binding| binding.action().name() == "projects_list::OpenFromPicker")
                .count();
            assert_eq!(count, 1, "{base:?} macos={macos}");
            let keymap = Keymap::new(bindings);
            let (names, _) = resolve(
                &keymap,
                "ctrl-c ctrl-b",
                &["Workspace", "Pane", "ProjectOpen", "Editor"],
            );
            assert_eq!(names.first(), Some(&"projects_list::OpenFromPicker"));
        }
    }
}
