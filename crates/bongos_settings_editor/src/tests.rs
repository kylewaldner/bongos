use bongos_settings_model::Draft;
use command_palette_hooks::CommandPaletteFilter;
use gpui::{BorrowAppContext as _, TestAppContext, VisualTestContext};
use project::Project;
use serde_json::{Value, json};
use settings::SettingsStore;
use workspace::notifications::NotificationId;
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::actions::LastToast;
use crate::{
    ENABLED_ACTIONS, OFF_MESSAGE, SettingsEditorToast, SettingsEditorView, action_types, view_model,
};

fn set_enabled(enabled: bool, cx: &mut gpui::App) {
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, |content| {
            content.settings_editor.get_or_insert_default().enabled = Some(enabled);
        });
    });
}

fn palette_hidden(name: &str, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| {
        let action = cx
            .build_action(
                name,
                (name == "bongos::OpenSettingsAt").then(|| json!({ "path": "x" })),
            )
            .unwrap_or_else(|_| panic!("{name} is registered"));
        CommandPaletteFilter::try_global(cx)
            .expect("the palette filter exists")
            .is_hidden(&*action)
    })
}

pub(crate) async fn workspace_with_actions(
    cx: &mut TestAppContext,
) -> (gpui::Entity<Workspace>, &mut VisualTestContext) {
    let app_state = cx.update(|cx| {
        command_palette_hooks::init(cx);
        let app_state = AppState::test(cx);
        crate::init(cx);
        app_state
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    workspace.update_in(cx, |workspace, window, cx| {
        crate::actions::register(workspace);
        window.focus(&gpui::Focusable::focus_handle(workspace, cx), cx)
    });
    cx.run_until_parked();
    (workspace, cx)
}

/// The action named `name`, with a path for the one that needs it.
fn build(name: &str, cx: &gpui::App) -> Box<dyn gpui::Action> {
    let data = (name == "bongos::OpenSettingsAt").then(|| json!({ "path": "theme.mode" }));
    cx.build_action(name, data).unwrap()
}

fn dispatch(name: &str, cx: &mut VisualTestContext) {
    let action = cx.update(|_, cx| build(name, cx));
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
}

fn toast_shown(workspace: &gpui::Entity<Workspace>, cx: &mut VisualTestContext) -> bool {
    workspace.read_with(cx, |workspace, _| {
        workspace
            .notification_ids()
            .contains(&NotificationId::unique::<SettingsEditorToast>())
    })
}

#[gpui::test]
async fn editor_actions_are_hidden_and_toast_while_off_and_shown_while_on(cx: &mut TestAppContext) {
    let (workspace, cx) = workspace_with_actions(cx).await;
    assert_eq!(ENABLED_ACTIONS.len(), action_types().len());
    cx.update(|_, cx| set_enabled(false, cx));
    for name in ENABLED_ACTIONS {
        assert!(palette_hidden(name, cx), "{name} is hidden while off");
        workspace.update(cx, |workspace, cx| {
            workspace.dismiss_notification(&NotificationId::unique::<SettingsEditorToast>(), cx)
        });
        dispatch(name, cx);
        assert!(toast_shown(&workspace, cx), "{name} shows the off toast");
        cx.update(|_, cx| assert_eq!(cx.global::<LastToast>().0, OFF_MESSAGE));
    }
    assert_eq!(
        OFF_MESSAGE,
        "The settings editor is off. To turn it on, set \"settings_editor\": { \"enabled\": true } \
         in your settings file (bongos: open settings file)."
    );
    let views = workspace.read_with(cx, |workspace, cx| {
        workspace.items_of_type::<SettingsEditorView>(cx).count()
    });
    assert_eq!(views, 0);

    cx.update(|_, cx| set_enabled(true, cx));
    for name in ENABLED_ACTIONS {
        assert!(!palette_hidden(name, cx), "{name} shows while on");
    }
    cx.update(|_, cx| set_enabled(false, cx));
    for name in ENABLED_ACTIONS {
        assert!(palette_hidden(name, cx), "{name} is hidden again");
    }
}

#[gpui::test]
async fn default_json_turns_the_settings_editor_on(_cx: &mut TestAppContext) {
    let defaults: Value =
        serde_json_lenient::from_str(include_str!("../../../assets/settings/default.json"))
            .expect("default.json parses");
    assert_eq!(defaults["settings_editor"]["enabled"], json!(true));
}

#[gpui::test]
async fn the_command_palette_shows_the_six_editor_commands_by_default(cx: &mut TestAppContext) {
    let (_workspace, cx) = workspace_with_actions(cx).await;
    assert_eq!(ENABLED_ACTIONS.len(), 6);
    for name in ENABLED_ACTIONS {
        assert!(!palette_hidden(name, cx), "{name} shows with default.json");
    }
}

#[gpui::test]
async fn open_editor_opens_one_item_per_workspace_and_refocuses_it(cx: &mut TestAppContext) {
    let (workspace, cx) = workspace_with_actions(cx).await;
    cx.update(|_, cx| set_enabled(true, cx));
    let views = |cx: &mut VisualTestContext| {
        workspace.read_with(cx, |workspace, cx| {
            workspace.items_of_type::<SettingsEditorView>(cx).count()
        })
    };
    dispatch("settings::OpenEditor", cx);
    assert_eq!(views(cx), 1);
    dispatch("settings::OpenEditor", cx);
    assert_eq!(views(cx), 1, "the open editor is focused, not opened again");
    let title = workspace.read_with(cx, |workspace, cx| {
        let view = workspace.item_of_type::<SettingsEditorView>(cx).unwrap();
        workspace::item::Item::tab_content_text(view.read(cx), 0, cx).to_string()
    });
    assert_eq!(title, "Settings");
}

fn editor_items(workspace: &gpui::Entity<Workspace>, cx: &mut VisualTestContext) -> usize {
    workspace.read_with(cx, |workspace, cx| {
        workspace.items_of_type::<SettingsEditorView>(cx).count()
    })
}

/// The editor items of every workspace window, one count per window, in the order opened.
fn items_by_window(cx: &mut TestAppContext) -> Vec<usize> {
    cx.update(|cx| {
        cx.windows()
            .into_iter()
            .filter_map(|window| window.downcast::<MultiWorkspace>())
            .map(|window| {
                window
                    .read_with(cx, |multi, cx| {
                        multi
                            .workspace()
                            .read(cx)
                            .items_of_type::<SettingsEditorView>(cx)
                            .count()
                    })
                    .unwrap()
            })
            .collect()
    })
}

/// The app with the editor's actions and no window.
fn app_without_windows(cx: &mut TestAppContext) -> std::sync::Arc<AppState> {
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        let app_state = AppState::test(cx);
        AppState::set_global(app_state.clone(), cx);
        workspace::init(app_state.clone(), cx);
        crate::init(cx);
        app_state
    })
}

#[gpui::test]
async fn the_global_open_settings_makes_a_workspace_window_with_the_editor_when_none_is_open(
    cx: &mut TestAppContext,
) {
    app_without_windows(cx);
    assert!(cx.update(|cx| cx.windows().is_empty()));
    cx.update(|cx| cx.dispatch_action(&zed_actions::OpenSettings));
    cx.run_until_parked();
    assert_eq!(items_by_window(cx), [1], "one new window holds the editor");

    // A second command uses that window.
    cx.update(|cx| cx.dispatch_action(&zed_actions::OpenSettings));
    cx.run_until_parked();
    assert_eq!(items_by_window(cx), [1]);
}

#[gpui::test]
async fn the_global_open_settings_toasts_in_a_new_window_while_the_editor_is_off(
    cx: &mut TestAppContext,
) {
    app_without_windows(cx);
    cx.update(|cx| set_enabled(false, cx));
    cx.update(|cx| cx.dispatch_action(&zed_actions::OpenSettings));
    cx.run_until_parked();
    assert_eq!(items_by_window(cx), [0]);
    cx.update(|cx| assert_eq!(cx.global::<LastToast>().0, OFF_MESSAGE));
}

#[gpui::test]
async fn open_settings_in_two_windows_focuses_each_windows_own_item(cx: &mut TestAppContext) {
    let app_state = app_without_windows(cx);
    let mut windows = Vec::new();
    for _ in 0..2 {
        let project = Project::test(app_state.fs.clone(), [], cx).await;
        let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = window
            .read_with(cx, |multi, _| multi.workspace().clone())
            .unwrap();
        windows.push((window, workspace));
    }
    let mut ids = Vec::new();
    for (index, (window, workspace)) in windows.iter().enumerate() {
        let cx = VisualTestContext::from_window((*window).into(), cx).into_mut();
        workspace.update_in(cx, |workspace, window, cx| {
            window.focus(&gpui::Focusable::focus_handle(workspace, cx), cx)
        });
        dispatch("bongos::OpenSettings", cx);
        assert_eq!(
            editor_items(workspace, cx),
            1,
            "window {index} has its item"
        );
        dispatch("bongos::OpenSettings", cx);
        assert_eq!(editor_items(workspace, cx), 1, "window {index} reuses it");
        let view = workspace.read_with(cx, |workspace, cx| {
            workspace.active_item_as::<SettingsEditorView>(cx)
        });
        ids.push(view.expect("the item is active").entity_id());
    }
    assert_eq!(items_by_window(cx), [1, 1]);
    assert_ne!(ids[0], ids[1], "each window has an editor of its own");
}

#[gpui::test]
async fn open_settings_with_no_settings_file_opens_the_editor_on_an_empty_file_and_writes_nothing(
    cx: &mut TestAppContext,
) {
    let (workspace, cx) = workspace_with_actions(cx).await;
    let fs = workspace.read_with(cx, |workspace, cx| {
        workspace.project().read(cx).fs().as_fake()
    });
    assert!(fs.read_file_sync(paths::settings_file()).is_err());
    dispatch("bongos::OpenSettings", cx);
    assert_eq!(editor_items(&workspace, cx), 1);
    let text = workspace.read_with(cx, |workspace, cx| {
        let view = workspace.item_of_type::<SettingsEditorView>(cx).unwrap();
        view.read(cx).file().read(cx).draft.base.clone()
    });
    assert!(text.trim().is_empty(), "the file is empty: {text:?}");
    assert!(
        fs.read_file_sync(paths::settings_file()).is_err(),
        "opening makes no file"
    );
    assert_eq!(
        fs.write_count_for_path(paths::settings_file()),
        0,
        "opening writes nothing"
    );
}

/// A schema with `count` number rows in one section, like the real one has thousands of rows.
fn big_schema(count: usize) -> Value {
    let properties: serde_json::Map<String, Value> = (0..count)
        .map(|index| {
            (
                format!("setting_{index:04}"),
                json!({
                    "type": "integer", "x-label": format!("Setting {index}"),
                    "x-section": "General", "description": "A number."
                }),
            )
        })
        .collect();
    json!({ "type": "object", "properties": properties })
}

/// Opens the editor over `big_schema(count)` and draws the window once.
async fn open_big_editor(
    count: usize,
    cx: &mut TestAppContext,
) -> (gpui::Entity<SettingsEditorView>, &mut VisualTestContext) {
    let (workspace, cx) = workspace_with_actions(cx).await;
    cx.update(|_, cx| {
        set_enabled(true, cx);
        cx.set_global(crate::view::TestSchema(big_schema(count)));
    });
    dispatch("settings::OpenEditor", cx);
    cx.update(|window, cx| window.draw(cx).clear());
    let view = workspace.read_with(cx, |workspace, cx| {
        workspace
            .item_of_type::<SettingsEditorView>(cx)
            .expect("the editor is open")
    });
    (view, cx)
}

#[gpui::test]
async fn the_page_draws_only_the_rows_in_view(cx: &mut TestAppContext) {
    let (view, cx) = open_big_editor(2000, cx).await;
    let (items, drawn) = view.read_with(cx, |view, _| view.list_counts());
    // The title, the header, the section title and every row.
    assert_eq!(items, 2003);
    assert!(drawn > 3, "the page drew its first rows ({drawn})");
    assert!(drawn < 200, "the page drew {drawn} of {items} items");
    let model_rows = view.read_with(cx, |view, cx| view.view_model(cx).sections[0].rows.len());
    assert_eq!(model_rows, 2000);
}

#[gpui::test]
async fn a_staged_value_shows_in_the_next_frame(cx: &mut TestAppContext) {
    let (view, cx) = open_big_editor(50, cx).await;
    let file = view.read_with(cx, |view, _| view.file().clone());
    let row = |view: &SettingsEditorView| {
        view.drawn_model()
            .row("Setting 1")
            .cloned()
            .expect("the row exists")
    };
    let before = view.read_with(cx, |view, _| row(view));
    assert!(!before.modified);
    assert_eq!(before.value, None);
    cx.update(|_, cx| {
        crate::controls::set_value(
            &file,
            &bongos_settings_model::SettingPath::keys(&["setting_0001"]),
            json!(7),
            cx,
        )
    });
    cx.update(|window, cx| window.draw(cx).clear());
    let after = view.read_with(cx, |view, _| row(view));
    assert!(after.modified, "the drawn row is marked modified");
    assert_eq!(after.value.as_deref(), Some("7"));
    assert!(
        view.read_with(cx, |view, _| view.drawn_items().contains(&4)),
        "the row was drawn again"
    );
}

#[gpui::test]
async fn a_focused_row_is_still_drawn_when_scrolled_out_of_view(cx: &mut TestAppContext) {
    let (view, cx) = open_big_editor(2000, cx).await;
    // Items 0 to 2 are the title, the header and the section title; item 3 is the first row.
    let handle = view
        .read_with(cx, |view, _| view.entry_focus(3))
        .expect("a row has a focus handle");
    cx.update(|window, cx| window.focus(&handle, cx));
    // A wheel scroll redraws the page through the list; here the page is told to redraw.
    view.update(cx, |view, cx| {
        view.list_state().scroll_to(gpui::ListOffset {
            item_ix: 1500,
            offset_in_item: gpui::px(0.),
        });
        cx.notify();
    });
    cx.update(|window, cx| window.draw(cx).clear());
    let drawn = view.read_with(cx, |view, _| view.drawn_items().to_vec());
    assert!(
        drawn.iter().any(|&index| index > 1000),
        "the list scrolled: {drawn:?}"
    );
    assert!(
        drawn.contains(&3),
        "the focused row is still drawn: {drawn:?}"
    );
    cx.update(|window, _| assert!(handle.is_focused(window), "the row keeps the focus"));
}

#[gpui::test]
async fn the_focused_page_keeps_the_workspace_commands(cx: &mut TestAppContext) {
    let (view, cx) = open_big_editor(50, cx).await;
    let page = view.read_with(cx, |view, cx| gpui::Focusable::focus_handle(view, cx));
    cx.update(|window, cx| {
        assert_eq!(
            window.focused(cx),
            Some(page.clone()),
            "the page has the focus"
        );
        // What the command palette lists: the actions on the focused node's dispatch path.
        let names: Vec<&str> = window
            .available_actions(cx)
            .iter()
            .map(|action| action.name())
            .collect();
        for name in ["settings::Save", "settings::Apply", "settings::OpenEditor"] {
            assert!(
                names.contains(&name),
                "{name} is offered on the page: {names:?}"
            );
        }
    });
    // A command run from the page reaches the workspace's handlers.
    dispatch("settings::OpenEditor", cx);
    cx.update(|window, cx| assert_eq!(window.focused(cx), Some(page.clone())));
}

fn schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "ui_font_size": {
                "type": "integer", "minimum": 6, "maximum": 100,
                "x-label": "UI font size", "x-section": "Appearance",
                "description": "Size of the UI font."
            },
            "buffer_font_size": {
                "type": "integer", "x-label": "Buffer font size",
                "x-section": "Appearance", "x-follows": "ui_font_size"
            }
        }
    })
}

fn model_of(file: &str) -> crate::ViewModel {
    view_model(
        &schema(),
        &json!({ "ui_font_size": 16 }),
        &Draft::new(file.to_string()),
    )
}

#[gpui::test]
async fn a_row_absent_from_the_file_shows_default(_cx: &mut TestAppContext) {
    let model = model_of(r#"{ "buffer_font_size": 12 }"#);
    let absent = model.row("UI font size").expect("the row exists");
    assert_eq!(absent.default_text.as_deref(), Some("default"));
    assert_eq!(absent.default_value.as_deref(), Some("16"));
    assert_eq!(absent.value, None);
    let set = model.row("Buffer font size").expect("the row exists");
    assert_eq!(set.default_text, None);
    assert_eq!(set.value.as_deref(), Some("12"));
}

#[gpui::test]
async fn a_row_that_follows_another_shows_its_label(_cx: &mut TestAppContext) {
    let model = model_of("{}");
    let row = model.row("Buffer font size").expect("the row exists");
    assert_eq!(row.follows_text.as_deref(), Some("follows UI font size"));
    assert!(row.lines().contains(&"follows UI font size".to_string()));
    assert_eq!(model.row("UI font size").unwrap().follows_text, None);
}

#[gpui::test]
async fn a_bad_value_shows_as_a_problem_with_its_raw_value(_cx: &mut TestAppContext) {
    let model = model_of(r#"{ "ui_font_size": "big", "mystery": [1] }"#);
    let row = model.row("UI font size").expect("the row exists");
    assert_eq!(row.value.as_deref(), Some("\"big\""));
    assert_eq!(row.problem.as_deref(), Some("wrong type: \"big\""));
    assert_eq!(model.unknown_keys, ["mystery: [1]"]);
    assert_eq!(model.row("Buffer font size").unwrap().problem, None);
}

#[test]
fn settings_editor_crate_depends_on_no_network_crate() {
    const FORBIDDEN: [&str; 4] = ["http_client", "reqwest_client", "client", "cloud_api_"];
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let text = std::fs::read_to_string(&path).expect("the manifest reads");
    for line in text.lines() {
        let name = line
            .trim()
            .split(|c: char| c == ' ' || c == '=' || c == '.')
            .next()
            .unwrap_or("");
        for forbidden in FORBIDDEN {
            let hit = if forbidden.ends_with('_') {
                name.starts_with(forbidden)
            } else {
                name == forbidden
            };
            assert!(!hit, "the crate depends on {name}");
        }
    }
}
