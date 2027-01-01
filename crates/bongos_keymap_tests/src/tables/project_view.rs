//! The project view keys: the global rows (`project: list`, `open`, `code`, `view`) in the Emacs,
//! Vim and VS Code profiles, and the in-buffer rows of the project view and the Projects list,
//! which are the same in every profile.

use gpui::TestAppContext;
use settings::{BaseKeymap, MetaModifier};

use crate::harness::{self, Expect, Load, Platform, Row};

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

/// Every action of the `project_view` and `projects_list` namespaces: outside the two buffers the
/// letters bind none of them.
const OWN_ACTIONS: &[&str] = &[
    "project_view::ShowGraph",
    "project_view::ShowNotes",
    "project_view::ShowRepositories",
    "project_view::NextView",
    "project_view::PreviousView",
    "project_view::Activate",
    "project_view::Next",
    "project_view::Previous",
    "project_view::NewNote",
    "project_view::AddRepository",
    "project_view::RemoveRepository",
    "project_view::RemoveProject",
    "project_view::Dump",
    "projects_list::Activate",
    "projects_list::Next",
    "projects_list::Previous",
    "projects_list::New",
    "projects_list::Archive",
    "projects_list::Unarchive",
    "projects_list::ToggleArchived",
    "projects_list::Filter",
    "projects_list::OpenFromPicker",
];

const WORKSPACE: &[&str] = &["Workspace", "Pane"];
const VIM_NORMAL: &[&str] = &[
    "Workspace",
    "Pane",
    "Editor mode=full vim_mode=normal vim_operator=none VimControl",
];
const VIEW: &[&str] = &[
    "Workspace",
    "Pane",
    "ProjectView",
    "major_mode=project-view-mode",
];
const LIST: &[&str] = &[
    "Workspace",
    "Pane",
    "ProjectsList",
    "major_mode=projects-list-mode",
];
const PICKER: &[&str] = &["Workspace", "Pane", "ProjectOpen", "Editor"];
const OUTSIDE: [&[&str]; 3] = [
    WORKSPACE,
    &["Workspace", "Pane", "Editor major_mode=text-mode"],
    &["Workspace", "Pane", "Terminal"],
];

const fn profile(base: BaseKeymap, vim: bool, platform: Platform) -> Load {
    Load::Profile {
        base,
        vim,
        platform,
        meta: MetaModifier::Alt,
    }
}

/// Every profile, on both platforms.
const PROFILES: [Load; 3] = [
    profile(BaseKeymap::Emacs, false, Platform::Both),
    profile(BaseKeymap::VSCode, false, Platform::Both),
    profile(BaseKeymap::Vim, true, Platform::Both),
];

/// Every profile on one platform with the key sequence that reaches the Work tree and the
/// context it runs in.
fn global_profiles(platform: Platform) -> [(Load, &'static str, &'static [&'static str]); 3] {
    let vscode = if platform == Platform::MacOs {
        "cmd-k b w p"
    } else {
        "ctrl-k b w p"
    };
    [
        (
            profile(BaseKeymap::Emacs, false, platform),
            "ctrl-c w p",
            WORKSPACE,
        ),
        (
            profile(BaseKeymap::VSCode, false, platform),
            vscode,
            WORKSPACE,
        ),
        (
            profile(BaseKeymap::Vim, true, platform),
            "space w p",
            VIM_NORMAL,
        ),
    ]
}

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    for platform in [Platform::Linux, Platform::MacOs] {
        for (load, prefix, contexts) in global_profiles(platform) {
            for &(key, action) in GLOBAL_KEYS {
                let keys: &'static str = format!("{prefix} {key}").leak();
                rows.push(Row {
                    load,
                    contexts,
                    keys,
                    expect: Expect::First(action),
                });
            }
        }
    }
    for load in PROFILES {
        for &(keys, action) in PROJECT_VIEW_ROWS {
            rows.push(Row {
                load,
                contexts: VIEW,
                keys,
                expect: Expect::First(action),
            });
        }
        for &(keys, action) in PROJECTS_LIST_ROWS {
            rows.push(Row {
                load,
                contexts: LIST,
                keys,
                expect: Expect::First(action),
            });
        }
        // Outside the two buffers the letters bind nothing of theirs.
        for contexts in OUTSIDE {
            for keys in ["n", "a", "d", "1"] {
                rows.push(Row {
                    load,
                    contexts,
                    keys,
                    expect: Expect::NoneOf(OWN_ACTIONS),
                });
            }
        }
        rows.push(Row {
            load,
            contexts: PICKER,
            keys: "ctrl-c ctrl-b",
            expect: Expect::First("projects_list::OpenFromPicker"),
        });
    }
    rows
}

#[gpui::test]
fn every_project_action_is_in_the_namespace_list(cx: &mut TestAppContext) {
    harness::init(cx);
    cx.update(|cx| {
        for name in cx.all_action_names() {
            if name.starts_with("project_view::") || name.starts_with("projects_list::") {
                assert!(
                    OWN_ACTIONS.contains(name),
                    "{name} is missing from OWN_ACTIONS"
                );
            }
        }
    });
}

#[gpui::test]
fn the_project_view_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "project_view_keymap_tests", &rows);
    harness::check_census(cx, "project_view_keymap_tests", &rows);
}

#[gpui::test]
async fn project_code_binding_is_bound_with_the_worktree_flag_off(cx: &mut TestAppContext) {
    harness::init(cx);
    for platform in [Platform::Linux, Platform::MacOs] {
        let macos = platform == Platform::MacOs;
        for (base, vim, prefix, contexts) in [
            (BaseKeymap::Emacs, false, "ctrl-c w p", WORKSPACE),
            (
                BaseKeymap::VSCode,
                false,
                if macos { "cmd-k b w p" } else { "ctrl-k b w p" },
                WORKSPACE,
            ),
            (BaseKeymap::Vim, true, "space w p", VIM_NORMAL),
        ] {
            let bindings = cx.update(|cx| {
                settings::profile_key_bindings(base, vim, macos, MetaModifier::Alt, cx)
            });
            let keymap = gpui::Keymap::new(bindings);
            let input = format!("{prefix} e");
            let keys: Vec<gpui::Keystroke> = input
                .split(' ')
                .map(|key| gpui::Keystroke::parse(key).unwrap())
                .collect();
            let (bindings, _) = keymap.bindings_for_input(&keys, &harness::stack(contexts));
            let binding = bindings.first().expect("project: code is bound");
            // The bare key is the action with the worktree flag off.
            assert!(
                binding
                    .action()
                    .partial_eq(&bongos_work::project::Code { worktree: false }),
                "{base:?} macos={macos}: {:?}",
                binding.action().name()
            );
        }
    }
}

#[gpui::test]
async fn the_picker_row_is_bound_once(cx: &mut TestAppContext) {
    harness::init(cx);
    for macos in [false, true] {
        for (base, vim) in [
            (BaseKeymap::Emacs, false),
            (BaseKeymap::VSCode, false),
            (BaseKeymap::Vim, true),
        ] {
            let bindings = cx.update(|cx| {
                settings::profile_key_bindings(base, vim, macos, MetaModifier::Alt, cx)
            });
            let count = bindings
                .iter()
                .filter(|binding| binding.action().name() == "projects_list::OpenFromPicker")
                .count();
            assert_eq!(count, 1, "{base:?} macos={macos}");
        }
    }
}
