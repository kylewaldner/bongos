//! The quick project search style setting shows in the settings editor, and a session opens in
//! both styles.

use collections::HashMap;
use gpui::{
    BorrowAppContext as _, Focusable as _, TestAppContext, VisualTestContext, WindowHandle,
};
use project::Project;
use serde_json::Value;
use settings::{SettingsJsonSchemaParams, SettingsStore};
use workspace::{AppState, MultiWorkspace};

/// The schema object named `name` anywhere in the schema, such as a type's definition.
fn find_named<'a>(schema: &'a Value, name: &str) -> Option<&'a Value> {
    match schema {
        Value::Object(map) => map
            .get(name)
            .or_else(|| map.values().find_map(|value| find_named(value, name))),
        Value::Array(items) => items.iter().find_map(|value| find_named(value, name)),
        _ => None,
    }
}

#[gpui::test]
async fn the_style_setting_row_shows_its_description_and_defaults_to_modal(
    cx: &mut TestAppContext,
) {
    let schema = cx.update(|cx| {
        SettingsStore::test(cx);
        SettingsStore::json_schema(&SettingsJsonSchemaParams {
            language_names: &[],
            font_names: &[],
            theme_names: &[],
            lsp_adapter_names: &[],
            action_names: &[],
            action_documentation: &HashMap::default(),
            deprecations: &HashMap::default(),
            deprecation_messages: &HashMap::default(),
        })
    });
    let row = find_named(&schema, "ProjectSearchSettingsContent")
        .and_then(|definition| definition.pointer("/properties/quick_style"))
        .expect("the schema has project_search.quick_style");
    assert_eq!(row.get("x-hidden"), None, "{row}");
    let description = row.get("description").and_then(Value::as_str).unwrap_or("");
    assert!(description.contains("Default: modal"), "{row}");
    assert!(
        settings::default_settings().contains("\"quick_style\": \"modal\""),
        "default.json does not default quick_style to modal"
    );
}

#[gpui::test]
async fn quick_project_search_opens_in_both_styles(cx: &mut TestAppContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        bongos_navigation::init(cx);
        app_state
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    for (style, host) in [
        (
            settings::QuickStyleContent::Minibuffer,
            workspace::MinibufferHost::Strip,
        ),
        (
            settings::QuickStyleContent::Modal,
            workspace::MinibufferHost::Dialog,
        ),
    ] {
        cx.update(|_, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.project_search.get_or_insert_default().quick_style = Some(style);
                });
            });
        });
        for regex in [false, true] {
            if regex {
                cx.dispatch_action(bongos_navigation::quick::actions::QuickRegex);
            } else {
                cx.dispatch_action(bongos_navigation::quick::actions::Quick);
            }
            cx.run_until_parked();
            assert_eq!(
                workspace.read_with(&cx, |workspace, cx| workspace
                    .modal_layer()
                    .read(cx)
                    .minibuffer_modal()),
                Some(host),
                "{style:?} regex={regex}"
            );
            cx.dispatch_action(zed_actions::minibuffer::Cancel);
            cx.run_until_parked();
        }
    }
}
