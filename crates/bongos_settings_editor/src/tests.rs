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
            .build_action(name, None)
            .unwrap_or_else(|_| panic!("{name} is registered"));
        CommandPaletteFilter::try_global(cx)
            .expect("the palette filter exists")
            .is_hidden(&*action)
    })
}

async fn workspace_with_actions(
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

fn dispatch(name: &str, cx: &mut VisualTestContext) {
    let action = cx.update(|_, cx| cx.build_action(name, None).unwrap());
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
async fn the_command_palette_shows_the_four_editor_commands_by_default(cx: &mut TestAppContext) {
    let (_workspace, cx) = workspace_with_actions(cx).await;
    assert_eq!(ENABLED_ACTIONS.len(), 4);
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
