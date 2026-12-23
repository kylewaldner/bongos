//! The dock actions are gone: no action registers under their names, no default keymap file names
//! one, the app menus have no dock entry, a user keymap naming one is reported as unknown and binds
//! nothing, and the binding page is current without them.

use std::path::{Path, PathBuf};

use gpui::{MenuItem, TestAppContext};
use settings::{BaseKeymap, KeymapFile, KeymapFileLoadResult};

use super::keybinding_profile_tests::load_profile;
use super::tests::init_keymap_test;

/// The dock toggle, close and size actions the workspace used to define.
const REMOVED_DOCK_ACTIONS: [&str; 14] = [
    "workspace::ToggleLeftDock",
    "workspace::ToggleRightDock",
    "workspace::ToggleBottomDock",
    "workspace::ToggleAllDocks",
    "workspace::CloseActiveDock",
    "workspace::CloseAllDocks",
    "workspace::ResetActiveDockSize",
    "workspace::ResetOpenDocksSize",
    "workspace::IncreaseActiveDockSize",
    "workspace::DecreaseActiveDockSize",
    "workspace::IncreaseOpenDocksSize",
    "workspace::DecreaseOpenDocksSize",
    "ToggleLeftDock",
    "ToggleAllDocks",
];

fn keymap_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            keymap_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "json") {
            out.push(path);
        }
    }
}

fn menu_action_names(items: &[MenuItem], out: &mut Vec<String>) {
    for item in items {
        match item {
            MenuItem::Action { action, name, .. } => {
                out.push(action.name().to_string());
                out.push(name.to_string());
            }
            MenuItem::Submenu(menu) => menu_action_names(&menu.items, out),
            MenuItem::Separator | MenuItem::SystemMenu(_) => {}
        }
    }
}

#[gpui::test]
async fn no_dock_action_registers(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        assert!(cx.all_action_names().len() > 100);
        for name in &REMOVED_DOCK_ACTIONS[..12] {
            assert!(
                !cx.all_action_names().contains(name),
                "{name} is still registered"
            );
            assert!(cx.build_action(name, None).is_err(), "{name} still builds");
        }
    });
}

#[test]
fn no_default_keymap_names_a_dock_action() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/keymaps");
    let mut files = Vec::new();
    keymap_files(&root, &mut files);
    assert!(files.len() >= 3, "only {} keymap files found", files.len());
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        for name in &REMOVED_DOCK_ACTIONS[..12] {
            assert!(
                !text.contains(&format!("\"{name}\"")),
                "{} names {name}",
                file.display()
            );
        }
    }
}

#[gpui::test]
async fn no_loaded_profile_binds_a_dock_action(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        for (base, vim_enabled) in [
            (BaseKeymap::Emacs, false),
            (BaseKeymap::VSCode, false),
            (BaseKeymap::Vim, true),
        ] {
            let rows = load_profile(base, vim_enabled, macos, cx);
            assert!(!rows.is_empty());
            for binding in rows {
                let name = binding.action().name();
                assert!(
                    !REMOVED_DOCK_ACTIONS.contains(&name),
                    "{base:?} macos={macos} binds {name}"
                );
            }
        }
    }
}

#[gpui::test]
async fn the_app_menus_have_no_dock_entry(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let mut names = Vec::new();
    cx.update(|cx| {
        for menu in super::app_menus(cx) {
            menu_action_names(&menu.items, &mut names);
        }
    });
    assert!(names.len() > 20, "the menus yielded {} names", names.len());
    for name in names {
        assert!(
            !REMOVED_DOCK_ACTIONS.contains(&name.as_str()) && !name.contains("Dock"),
            "a menu entry is a dock entry: {name}"
        );
    }
}

/// A user keymap naming a removed action is reported as unknown and binds nothing.
#[gpui::test]
async fn a_user_keymap_naming_a_removed_dock_action_binds_nothing(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let content = r#"[{ "bindings": { "ctrl-b": "workspace::ToggleLeftDock" } }]"#;
    cx.update(|cx| match KeymapFile::load(content, cx) {
        KeymapFileLoadResult::SomeFailedToLoad {
            key_bindings,
            error_message,
        } => {
            assert!(key_bindings.is_empty());
            assert!(
                error_message.0.contains("ToggleLeftDock"),
                "{}",
                error_message.0
            );
        }
        other => panic!("expected an unknown action failure, got {other:?}"),
    });
}

#[gpui::test]
async fn the_binding_page_is_current_without_the_dock_rows(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let (rendered, checked_in) = super::keybinding_page_tests::rendered_and_checked_in(cx);
    for name in &REMOVED_DOCK_ACTIONS[..12] {
        assert!(!rendered.contains(name), "the page names {name}");
    }
    assert!(
        rendered == checked_in,
        "docs/keybindings.md is out of date with the keymaps: rerun the keybindings page test \
         with BONGOS_UPDATE_KEYBINDINGS_PAGE=1 to rewrite it, then commit the file"
    );
}
