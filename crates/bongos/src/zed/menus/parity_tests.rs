//! The six menus the menu bar finalizes (the application menu, File, View, Go, Window and Help):
//! their exact order, what differs between the platforms, and that every entry runs something.

use std::collections::HashSet;

use editor::Editor;
use gpui::{Menu, MenuItem, TestAppContext, VisualTestContext};
use project::Project;
use serde_json::json;
use util::path;
use workspace::{MultiWorkspace, OpenOptions};

use super::checks::{available_action_names, removed, unhandled};
use super::{MenuPlatform, build};
use crate::zed::tests::init_test;

const SIX: [&str; 6] = ["bongos", "File", "View", "Go", "Window", "Help"];

/// One line per entry of `items`: `label=action name`, `-` for a separator, `label>` before the
/// entries of a submenu and `label=system` for a menu the operating system fills in.
fn lines(items: &[MenuItem], out: &mut Vec<String>) {
    for item in items {
        match item {
            MenuItem::Action { name, action, .. } => {
                out.push(format!("{name}={}", action.name()));
            }
            MenuItem::Submenu(menu) => {
                out.push(format!("{}>", menu.name));
                lines(&menu.items, out);
            }
            MenuItem::SystemMenu(menu) => out.push(format!("{}=system", menu.name)),
            MenuItem::Separator => out.push("-".to_string()),
        }
    }
}

fn menu_lines(menu: &Menu) -> Vec<String> {
    let mut out = Vec::new();
    lines(&menu.items, &mut out);
    out
}

fn bar(platform: MenuPlatform, cx: &mut TestAppContext) -> Vec<Menu> {
    cx.update(|cx| build(platform, cx))
}

fn named<'a>(menus: &'a [Menu], name: &str) -> &'a Menu {
    menus
        .iter()
        .find(|menu| menu.name == name)
        .unwrap_or_else(|| panic!("the bar has no {name} menu"))
}

fn expect(menu: &Menu, expected: &[&str]) {
    let expected: Vec<String> = expected.iter().map(|line| line.to_string()).collect();
    assert_eq!(menu_lines(menu), expected, "the {} menu", menu.name);
}

const SETTINGS: [&str; 15] = [
    "Settings>",
    "Settings Editor=settings::OpenEditor",
    "Open Settings=bongos::OpenSettings",
    "General Settings=settings::OpenGeneral",
    "Run First-Run Setup=setup::RunFirstRunSetup",
    "Open Settings File=bongos::OpenSettingsFile",
    "Open Project Settings=bongos::OpenProjectSettings",
    "Open Project Settings File=bongos::OpenProjectSettingsFile",
    "Open Default Settings=bongos::OpenDefaultSettings",
    "-",
    "Open Keymap=bongos::OpenKeymap",
    "Open Keymap File=bongos::OpenKeymapFile",
    "Open Default Key Bindings=bongos::OpenDefaultKeymap",
    "-",
    "Select Theme...=theme_selector::Toggle",
];

#[gpui::test]
fn the_linux_application_menu_is_settings_and_tools_only(cx: &mut TestAppContext) {
    let menus = bar(MenuPlatform::Linux, cx);
    let mut expected: Vec<&str> = SETTINGS.to_vec();
    expected.push("-");
    expected.push("Extensions=bongos::Extensions");
    #[cfg(not(target_os = "windows"))]
    {
        expected.push("Install CLI=bongos::InstallCli");
        expected.push("Import bongos Settings=bongos::ImportBongosSettings");
    }
    expect(named(&menus, "bongos"), &expected);
}

#[gpui::test]
fn the_macos_application_menu_has_about_services_hide_and_quit(cx: &mut TestAppContext) {
    let menus = bar(MenuPlatform::MacOs, cx);
    let mut expected: Vec<&str> = vec!["About bongos=bongos::About", "-"];
    expected.extend(SETTINGS);
    expected.extend(["-", "Services=system", "-", "Extensions=bongos::Extensions"]);
    #[cfg(not(target_os = "windows"))]
    {
        expected.push("Install CLI=bongos::InstallCli");
        expected.push("Import bongos Settings=bongos::ImportBongosSettings");
    }
    expected.extend([
        "-",
        "Hide bongos=bongos::Hide",
        "Hide Others=bongos::HideOthers",
        "Show All=bongos::ShowAll",
        "-",
        "Quit bongos=bongos::Quit",
    ]);
    expect(named(&menus, "bongos"), &expected);
}

#[gpui::test]
fn the_file_menu_is_in_order(cx: &mut TestAppContext) {
    let menus = bar(MenuPlatform::Linux, cx);
    expect(
        named(&menus, "File"),
        &[
            "New=workspace::NewFile",
            "New Window=workspace::NewWindow",
            "-",
            "Open File…=workspace::OpenFiles",
            "Open Folder…=workspace::Open",
            "Open Recent…=projects::OpenRecent",
            "Add Folder to Project…=workspace::AddFolderToProject",
            "-",
            "Save=workspace::Save",
            "Save As…=workspace::SaveAs",
            "Save All=workspace::SaveAll",
            "-",
            "Close Buffer=buffer::KillBuffer",
            "Close Window=workspace::CloseWindow",
            "-",
            "Quit bongos=bongos::Quit",
        ],
    );
}

#[gpui::test]
fn the_view_menu_is_in_order(cx: &mut TestAppContext) {
    let menus = bar(MenuPlatform::Linux, cx);
    expect(
        named(&menus, "View"),
        &[
            "Zoom In=bongos::IncreaseBufferFontSize",
            "Zoom Out=bongos::DecreaseBufferFontSize",
            "Reset Zoom=bongos::ResetBufferFontSize",
            "-",
            "Split Right=window::SplitWindowRight",
            "Split Down=window::SplitWindowBelow",
            "Balance Windows=window::BalancePanes",
            "-",
            "Full Screen=bongos::ToggleFullScreen",
            "-",
            "Project Tree=project_tree::Show",
            "Outline=outline::ShowOutline",
            "Git=git::ShowPanel",
            "Debugger=debugger::Show",
            "Diagnostics=diagnostics::Deploy",
        ],
    );
}

#[gpui::test]
fn the_go_menu_is_in_order(cx: &mut TestAppContext) {
    let menus = bar(MenuPlatform::Linux, cx);
    expect(
        named(&menus, "Go"),
        &[
            "Back=pane::GoBack",
            "Forward=pane::GoForward",
            "-",
            "Go to File…=navigation::GoToFile",
            "Switch Buffer…=navigation::SwitchBuffer",
            "-",
            "Go to Symbol in Editor…=outline::Toggle",
            "Go to Line…=emacs::GotoLine",
            "-",
            "Go to Definition=emacs::XrefFindDefinitions",
            "Find All References=editor::FindAllReferences",
            "-",
            "Next Problem=editor::GoToDiagnostic",
            "Previous Problem=editor::GoToPreviousDiagnostic",
        ],
    );
}

#[gpui::test]
fn the_window_menu_is_in_order(cx: &mut TestAppContext) {
    let menus = bar(MenuPlatform::Linux, cx);
    expect(
        named(&menus, "Window"),
        &[
            "Split Right=window::SplitWindowRight",
            "Split Down=window::SplitWindowBelow",
            "-",
            "Other Window=window::SwitchWindow",
            "Close Other Windows=window::ToggleDeleteOtherWindows",
            "Delete Window=window::DeleteWindow",
            "Balance Windows=window::BalancePanes",
            "-",
            "Minimize=bongos::Minimize",
            "Zoom=bongos::Zoom",
        ],
    );
}

#[gpui::test]
fn the_help_menu_is_in_order(cx: &mut TestAppContext) {
    let menus = bar(MenuPlatform::Linux, cx);
    expect(
        named(&menus, "Help"),
        &[
            "Key Bindings=bongos::OpenKeymap",
            "Run Command…=command_palette::Toggle",
            "-",
            "View Dependency Licenses=bongos::OpenLicenses",
            "-",
            "About bongos=bongos::About",
        ],
    );
}

#[gpui::test]
fn the_run_menu_is_not_in_the_bar(cx: &mut TestAppContext) {
    for platform in [MenuPlatform::Linux, MenuPlatform::MacOs] {
        let menus = bar(platform, cx);
        assert!(
            menus.iter().all(|menu| menu.name != "Run"),
            "{platform:?} has a Run menu"
        );
    }
}

#[gpui::test]
fn the_platforms_differ_only_in_the_application_menu(cx: &mut TestAppContext) {
    let linux = bar(MenuPlatform::Linux, cx);
    let mac = bar(MenuPlatform::MacOs, cx);
    let names = |menus: &[Menu]| -> Vec<String> {
        menus.iter().map(|menu| menu.name.to_string()).collect()
    };
    assert_eq!(names(&linux), names(&mac));
    assert_ne!(
        menu_lines(named(&linux, "bongos")),
        menu_lines(named(&mac, "bongos"))
    );
    for (linux_menu, mac_menu) in linux.iter().zip(&mac) {
        if linux_menu.name == "bongos" {
            continue;
        }
        assert_eq!(
            menu_lines(linux_menu),
            menu_lines(mac_menu),
            "the {} menu differs between the platforms",
            linux_menu.name
        );
    }
}

#[gpui::test]
fn file_and_help_are_the_same_on_both_platforms_and_carry_quit_and_about(cx: &mut TestAppContext) {
    let linux = bar(MenuPlatform::Linux, cx);
    let mac = bar(MenuPlatform::MacOs, cx);
    for name in ["File", "Help"] {
        assert_eq!(
            menu_lines(named(&linux, name)),
            menu_lines(named(&mac, name)),
            "{name}"
        );
    }
    assert!(menu_lines(named(&linux, "File")).contains(&"Quit bongos=bongos::Quit".to_string()));
    assert!(menu_lines(named(&mac, "File")).contains(&"Quit bongos=bongos::Quit".to_string()));
    assert!(menu_lines(named(&linux, "Help")).contains(&"About bongos=bongos::About".to_string()));
    assert!(menu_lines(named(&mac, "Help")).contains(&"About bongos=bongos::About".to_string()));
}

#[gpui::test]
fn the_linux_application_menu_has_neither_about_nor_quit(cx: &mut TestAppContext) {
    let menus = bar(MenuPlatform::Linux, cx);
    let lines = menu_lines(named(&menus, "bongos"));
    for line in &lines {
        assert!(
            !line.contains("About") && !line.contains("Quit"),
            "the Linux application menu has {line}"
        );
    }
}

/// Registers what the app starts in `main` and the test app state does not, so that every entry
/// of the six menus has a handler wherever one can be built.
pub(super) fn init_handlers(cx: &mut TestAppContext) {
    cx.update(|cx| {
        crate::zed::init(cx);
        command_palette_hooks::init(cx);
        go_to_line::init(cx);
        outline::init(cx);
        recent_projects::init(cx);
        diagnostics::init(cx);
        theme_selector::init(cx);
        settings_ui::init(cx);
        keymap_editor::init(cx);
        bongos_minibuffer::init(cx);
        bongos_settings_editor::init(cx);
        bongos_setup::init(cx);
        bongos_emacs::init(cx);
        bongos_window::init(cx);
        bongos_navigation::init(cx);
        bongos_buffers::init(cx);
    });
}

/// The names of the actions available in the focus chain of a workspace window: one with nothing
/// open and one with a focused Rust buffer.
async fn available_in_both_windows(cx: &mut TestAppContext) -> HashSet<String> {
    let app_state = init_test(cx);
    init_handlers(cx);
    available_in_windows(&app_state, cx).await
}

/// `available_in_both_windows` for an app whose handlers are already registered.
pub(super) async fn available_in_windows(
    app_state: &std::sync::Arc<workspace::AppState>,
    cx: &mut TestAppContext,
) -> HashSet<String> {
    app_state
        .fs
        .as_fake()
        .insert_tree(path!("/root"), json!({ "main.rs": "fn main() {}\n" }))
        .await;

    let mut available = HashSet::new();

    let empty = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(empty.clone(), window, cx));
    let cx_empty = &mut VisualTestContext::from_window(*window, cx);
    cx_empty.update(|window, cx| {
        window.draw(cx).clear();
        available.extend(available_action_names(window, cx));
    });

    let project = Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx_buffer = &mut VisualTestContext::from_window(*window, cx);
    workspace
        .update_in(cx_buffer, |workspace, window, cx| {
            workspace.open_abs_path(
                std::path::PathBuf::from(path!("/root/main.rs")),
                OpenOptions::default(),
                window,
                cx,
            )
        })
        .await
        .unwrap()
        .downcast::<Editor>()
        .unwrap();
    cx_buffer.update(|window, cx| {
        window.draw(cx).clear();
        available.extend(available_action_names(window, cx));
    });
    available
}

#[gpui::test]
async fn every_entry_of_the_six_menus_has_a_handler_and_none_is_removed(cx: &mut TestAppContext) {
    let available = available_in_both_windows(cx).await;
    for platform in [MenuPlatform::Linux, MenuPlatform::MacOs] {
        let menus: Vec<Menu> = bar(platform, cx)
            .into_iter()
            .filter(|menu| SIX.contains(&menu.name.as_ref()))
            .collect();
        assert_eq!(menus.len(), SIX.len(), "{platform:?}");
        let mut missing = unhandled(&menus, &available);
        // Not fixtured: the Extensions page registers its action only once an extension store
        // exists, which needs the extension host, a node runtime and a network client.
        missing.retain(|entry| entry != "Extensions (bongos::Extensions)");
        // Not handled on Linux: the macOS-only entries of the application menu.
        if platform == MenuPlatform::MacOs {
            missing.retain(|entry| {
                !["Hide bongos", "Hide Others", "Show All"]
                    .iter()
                    .any(|label| entry.starts_with(label))
            });
        }
        assert!(
            missing.is_empty(),
            "{platform:?}: no handler for {missing:?}"
        );
        assert_eq!(removed(&menus), Vec::<String>::new(), "{platform:?}");
    }
}
