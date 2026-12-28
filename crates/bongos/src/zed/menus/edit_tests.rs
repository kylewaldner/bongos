//! The Edit menu: its entries in order, that every one has a handler and none is removed, that
//! Find and Replace starts bongos isearch and query replace and never Zed's search bar, and that
//! a click in the client-side application menu does the same in the buffer that had focus.

use std::sync::Arc;
use std::time::Duration;

use bongos_minibuffer::SessionView;
use editor::{Editor, MultiBufferOffset};
use gpui::{
    Action, AppContext as _, Entity, Focusable as _, MenuItem, TestAppContext, VisualTestContext,
    WindowHandle,
};
use project::Project;
use search::BufferSearchBar;
use settings::KeymapFile;
use title_bar::ApplicationMenu;
use workspace::{AppState, MinibufferRouting, MultiWorkspace, Workspace};

use super::{MenuPlatform, build, build_specs, checks, edit};

/// Every action entry of the Edit menu, in order, as `label=action`.
const EDIT_ENTRIES: [&str; 16] = [
    "Undo=editor::Undo",
    "Redo=editor::Redo",
    "Cut=editor::Cut",
    "Copy=editor::Copy",
    "Paste=editor::Paste",
    "Select All=editor::SelectAll",
    "Find and Replace/Search Forward=isearch::Forward",
    "Find and Replace/Search Backward=isearch::Backward",
    "Find and Replace/Regexp Search Forward=isearch::ForwardRegexp",
    "Find and Replace/Regexp Search Backward=isearch::BackwardRegexp",
    "Find and Replace/Query Replace=query_replace::QueryReplace",
    "Find and Replace/Query Replace Regexp=query_replace::QueryReplaceRegexp",
    "Find and Replace/Replace String=query_replace::ReplaceString",
    "Find and Replace/Replace Regexp=query_replace::ReplaceRegexp",
    "Go to Line…=emacs::GotoLine",
    "Toggle Line Comment=editor::ToggleComments",
];

fn flatten(prefix: &str, items: &[MenuItem], out: &mut Vec<String>) {
    for item in items {
        match item {
            MenuItem::Action { name, action, .. } => {
                let label = if prefix.is_empty() {
                    name.to_string()
                } else {
                    format!("{prefix}/{name}")
                };
                out.push(format!("{label}={}", action.name()));
            }
            MenuItem::Submenu(menu) => {
                let prefix = if prefix.is_empty() {
                    menu.name.to_string()
                } else {
                    format!("{prefix}/{}", menu.name)
                };
                flatten(&prefix, &menu.items, out);
            }
            MenuItem::SystemMenu(_) | MenuItem::Separator => {}
        }
    }
}

/// The built Edit menu.
fn edit_menu(cx: &mut gpui::App) -> gpui::Menu {
    build(MenuPlatform::Linux, cx)
        .into_iter()
        .find(|menu| menu.name.as_ref() == "Edit")
        .expect("the bar has an Edit menu")
}

/// The action of the entry labeled `label` (`Submenu/Label` for a submenu entry), cloned from the
/// built menu.
fn entry_action(menu: &gpui::Menu, label: &str) -> Box<dyn Action> {
    fn find(prefix: &str, items: &[MenuItem], label: &str) -> Option<Box<dyn Action>> {
        for item in items {
            match item {
                MenuItem::Action { name, action, .. } => {
                    let full = if prefix.is_empty() {
                        name.to_string()
                    } else {
                        format!("{prefix}/{name}")
                    };
                    if full == label {
                        return Some(action.boxed_clone());
                    }
                }
                MenuItem::Submenu(menu) => {
                    let prefix = if prefix.is_empty() {
                        menu.name.to_string()
                    } else {
                        format!("{prefix}/{}", menu.name)
                    };
                    if let Some(found) = find(&prefix, &menu.items, label) {
                        return Some(found);
                    }
                }
                MenuItem::SystemMenu(_) | MenuItem::Separator => {}
            }
        }
        None
    }
    find("", &menu.items, label).unwrap_or_else(|| panic!("no entry {label}"))
}

fn init(cx: &mut TestAppContext) -> Arc<AppState> {
    cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        bongos_emacs::init(cx);
        bongos_isearch::init(cx);
        bongos_query_replace::init(cx);
        cx.default_global::<MinibufferRouting>().set_routes(vec![
            "isearch".to_string(),
            "query_replace".to_string(),
        ]);
        let bindings =
            KeymapFile::load_asset_allow_partial_failure("keymaps/specific-overrides.json", cx)
                .expect("the overrides keymap loads");
        cx.bind_keys(bindings);
        app_state
    })
}

/// A window whose pane has a buffer search bar in its toolbar, as the app's panes do. With
/// `with_editor`, an editor on two lines is open and focused.
async fn window(
    app_state: &Arc<AppState>,
    with_editor: bool,
    cx: &mut TestAppContext,
) -> (
    Entity<Workspace>,
    Option<Entity<Editor>>,
    Entity<BufferSearchBar>,
    VisualTestContext,
) {
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> = {
        let project = project.clone();
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx))
    };
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    let (editor, bar) = workspace.update_in(&mut cx, |workspace, window, cx| {
        let bar = cx.new(|cx| BufferSearchBar::new(None, window, cx));
        workspace.active_pane().update(cx, |pane, cx| {
            pane.toolbar()
                .update(cx, |toolbar, cx| toolbar.add_item(bar.clone(), window, cx));
        });
        let editor = with_editor.then(|| {
            let buffer = project.update(cx, |project, cx| {
                project.create_local_buffer("abcdefgh\nabcdefgh\n", None, false, cx)
            });
            buffer.update(cx, |buffer, _| buffer.set_group_interval(Duration::ZERO));
            let editor =
                cx.new(|cx| Editor::for_buffer(buffer, Some(project.clone()), window, cx));
            workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
            editor.update(cx, |editor, cx| {
                editor.change_selections(Default::default(), window, cx, |selections| {
                    selections.select_ranges([MultiBufferOffset(5)..MultiBufferOffset(5)])
                })
            });
            window.focus(&editor.focus_handle(cx), cx);
            editor
        });
        (editor, bar)
    });
    cx.run_until_parked();
    (workspace, editor, bar, cx)
}

fn cursor(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> usize {
    editor.update(cx, |editor, cx| {
        let display = editor.display_snapshot(cx);
        let selections = editor.selections.all::<MultiBufferOffset>(&display);
        assert_eq!(selections.len(), 1);
        assert!(selections[0].is_empty());
        selections[0].head().0
    })
}

/// The prompt of the open session, if one is open.
fn open_prompt(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<String> {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<SessionView>(cx)
            .map(|view| view.read(cx).prompt_text().to_string())
    })
}

#[gpui::test]
fn edit_lists_the_find_and_replace_submenu_between_the_editing_entries_and_the_comment_toggle(
    cx: &mut TestAppContext,
) {
    let menu = cx.update(edit_menu);
    let mut lines = Vec::new();
    flatten("", &menu.items, &mut lines);
    assert_eq!(lines, EDIT_ENTRIES);
}

#[gpui::test]
async fn every_edit_entry_has_a_handler_and_none_is_removed(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (_workspace, _editor, _bar, mut cx) = window(&app_state, true, cx).await;
    let (available, menus) = cx.update(|window, cx| {
        (
            checks::available_action_names(window, cx),
            build_specs(vec![edit::menu(MenuPlatform::Linux, cx)]),
        )
    });
    assert!(available.len() > 50, "only {} actions", available.len());
    assert_eq!(checks::unhandled(&menus, &available), Vec::<String>::new());
    assert_eq!(checks::removed(&menus), Vec::<String>::new());
}

#[gpui::test]
async fn search_forward_starts_isearch_and_never_the_search_bar(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, _editor, bar, mut cx) = window(&app_state, true, cx).await;
    assert!(bar.read_with(&cx, |bar, _| bar.is_dismissed()));
    assert_eq!(open_prompt(&workspace, &mut cx), None);

    let action = cx.update(|_, cx| entry_action(&edit_menu(cx), "Find and Replace/Search Forward"));
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();

    assert_eq!(
        open_prompt(&workspace, &mut cx).as_deref(),
        Some("I-search: ")
    );
    assert!(
        bar.read_with(&cx, |bar, _| bar.is_dismissed()),
        "the search bar opened"
    );
}

#[gpui::test]
async fn query_replace_starts_the_query_replace_prompt(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, _editor, bar, mut cx) = window(&app_state, true, cx).await;
    assert_eq!(open_prompt(&workspace, &mut cx), None);

    let action = cx.update(|_, cx| entry_action(&edit_menu(cx), "Find and Replace/Query Replace"));
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();

    let prompt = open_prompt(&workspace, &mut cx).expect("a prompt is open");
    assert!(prompt.starts_with("Query replace"), "{prompt:?}");
    assert!(
        bar.read_with(&cx, |bar, _| bar.is_dismissed()),
        "the search bar opened"
    );
}

/// Clicks the entry `label` of the Edit popup of the client-side application menu: the popup is
/// built by the application menu's own builder from the built bar, the popup takes focus as it
/// does when it opens, and the entry is confirmed, which runs the handler of a click.
fn click_in_application_menu(label: &str, cx: &mut VisualTestContext) {
    let (popup, position) = cx.update(|window, cx| {
        let menus = build(MenuPlatform::Linux, cx);
        let owned = menus
            .into_iter()
            .find(|menu| menu.name.as_ref() == "Edit")
            .expect("the bar has an Edit menu")
            .owned();
        let mut entries = Vec::new();
        collect_entries("", &owned.items, &mut entries);
        let position = entries
            .iter()
            .position(|entry| entry == label)
            .unwrap_or_else(|| panic!("no entry {label}: {entries:?}"));
        let popup = ApplicationMenu::build_menu_from_items(owned, window, cx);
        // The popup takes focus once it is shown; the click then returns it to the buffer.
        window.focus(&popup.focus_handle(cx), cx);
        (popup, position)
    });
    popup.update_in(cx, |popup, window, cx| {
        popup.select_first(&menu::SelectFirst, window, cx);
        for _ in 0..position {
            popup.select_next(&menu::SelectNext, window, cx);
        }
        popup.confirm(&menu::Confirm, window, cx);
    });
    cx.run_until_parked();
}

/// The action entries of an owned menu in popup order, as `Submenu/Label`.
fn collect_entries(prefix: &str, items: &[gpui::OwnedMenuItem], out: &mut Vec<String>) {
    for item in items {
        match item {
            gpui::OwnedMenuItem::Action { name, .. } => {
                if prefix.is_empty() {
                    out.push(name.to_string());
                } else {
                    out.push(format!("{prefix}/{name}"));
                }
            }
            gpui::OwnedMenuItem::Submenu(menu) => {
                let prefix = if prefix.is_empty() {
                    menu.name.to_string()
                } else {
                    format!("{prefix}/{}", menu.name)
                };
                collect_entries(&prefix, &menu.items, out);
            }
            gpui::OwnedMenuItem::Separator | gpui::OwnedMenuItem::SystemMenu(_) => {}
        }
    }
}

#[gpui::test]
async fn a_click_in_the_application_menu_starts_isearch_in_the_focused_buffer(
    cx: &mut TestAppContext,
) {
    let app_state = init(cx);
    let (workspace, editor, bar, mut cx) = window(&app_state, true, cx).await;
    let editor = editor.expect("an editor is open");

    click_in_application_menu("Find and Replace/Search Forward", &mut cx);

    assert_eq!(
        open_prompt(&workspace, &mut cx).as_deref(),
        Some("I-search: ")
    );
    assert!(bar.read_with(&cx, |bar, _| bar.is_dismissed()));
    // The session searches the buffer that had focus: the cursor goes to the end of the match.
    assert_eq!(cursor(&editor, &mut cx), 5);
    cx.simulate_input("g");
    cx.run_until_parked();
    assert_eq!(cursor(&editor, &mut cx), 7);
}

#[gpui::test]
async fn a_click_with_no_buffer_open_does_nothing(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, editor, bar, mut cx) = window(&app_state, false, cx).await;
    assert!(editor.is_none());

    click_in_application_menu("Find and Replace/Search Forward", &mut cx);
    click_in_application_menu("Find and Replace/Query Replace", &mut cx);

    assert_eq!(open_prompt(&workspace, &mut cx), None);
    assert!(bar.read_with(&cx, |bar, _| bar.is_dismissed()));
}
