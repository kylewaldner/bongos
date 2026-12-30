use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};
use bongos_settings_editor::extras::ExtraInfo;
use bongos_settings_editor::{EditorFile, ExtraPlace, ExtraRows, view_model_with_extras};
use credentials_provider::CredentialsProvider;
use edit_prediction::ApiKeyState;
use env_var::EnvVar;
use fs::{FakeFs, Fs as _};
use gpui::{App, AppContext as _, AsyncApp, Entity, SharedString, TestAppContext, WindowHandle};
use serde_json::json;
use workspace::AppState;

use crate::settings_rows::{
    CODESTRAL_ANCHOR, FIRST_ANCHOR, KeyRow, MERCURY_ANCHOR, NO_KEY_TEXT, OPEN_AI_COMPATIBLE_ANCHOR,
    RowState, register,
};

const URL: &str = "https://test.example/edit-prediction";
const SETTINGS: &str = "// my settings\n{\n  \"ui_font_size\": 15,\n}\n";

fn test_url(_: &mut App) -> SharedString {
    URL.into()
}

#[derive(Default)]
struct TestCredentials {
    stored: Mutex<HashMap<String, Vec<u8>>>,
    fail_writes: AtomicBool,
}

impl TestCredentials {
    fn stored(&self, url: &str) -> Option<Vec<u8>> {
        self.stored.lock().unwrap().get(url).cloned()
    }
}

impl CredentialsProvider for TestCredentials {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<Option<(String, Vec<u8>)>>> + 'a>> {
        Box::pin(async move { Ok(self.stored(url).map(|key| ("Bearer".to_string(), key))) })
    }

    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        _username: &'a str,
        password: &'a [u8],
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        Box::pin(async move {
            if self.fail_writes.load(Ordering::SeqCst) {
                return Err(anyhow!("the keychain is locked"));
            }
            self.stored
                .lock()
                .unwrap()
                .insert(url.to_string(), password.to_vec());
            Ok(())
        })
    }

    fn delete_credentials<'a>(
        &'a self,
        url: &'a str,
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        Box::pin(async move {
            if self.fail_writes.load(Ordering::SeqCst) {
                return Err(anyhow!("the keychain is locked"));
            }
            self.stored.lock().unwrap().remove(url);
            Ok(())
        })
    }
}

fn open_row(
    env_value: Option<&str>,
    credentials: Arc<TestCredentials>,
    cx: &mut TestAppContext,
) -> (WindowHandle<KeyRow>, Entity<ApiKeyState>) {
    cx.update(|cx| {
        AppState::test(cx);
    });
    let env = EnvVar {
        name: "TEST_EDIT_PREDICTION_KEY".into(),
        value: env_value.map(str::to_string),
    };
    let key_state = cx.new(|_| ApiKeyState::new(URL.into(), env));
    let state = key_state.clone();
    let window =
        cx.add_window(|window, cx| KeyRow::new("Test", state, test_url, credentials, window, cx));
    cx.run_until_parked();
    (window, key_state)
}

fn row_state(window: &WindowHandle<KeyRow>, cx: &mut TestAppContext) -> RowState {
    window
        .read_with(cx, |row, cx| row.state(cx))
        .expect("the row is open")
}

async fn confirm(window: &WindowHandle<KeyRow>, text: &str, cx: &mut TestAppContext) {
    let task = window
        .update(cx, |row, window, cx| {
            row.field()
                .update(cx, |field, cx| field.set_text(text, window, cx));
            row.confirm(window, cx)
        })
        .unwrap();
    task.await;
    cx.run_until_parked();
}

async fn reset(window: &WindowHandle<KeyRow>, cx: &mut TestAppContext) {
    let task = window
        .update(cx, |row, window, cx| row.reset(window, cx))
        .unwrap();
    task.await;
    cx.run_until_parked();
}

fn provider_model(cx: &mut TestAppContext) -> bongos_settings_editor::ViewModel {
    cx.update(register);
    let infos: Vec<ExtraInfo> = cx.update(|cx| {
        cx.global::<ExtraRows>()
            .rows(cx)
            .iter()
            .map(|row| ExtraInfo {
                anchor: row.anchor,
                placement: row.placement.clone(),
                label: row.label.to_string(),
            })
            .collect()
    });
    let schema = json!({
        "type": "object",
        "properties": {
            "edit_predictions": {
                "type": "object",
                "properties": {
                    "provider": {
                        "type": "string",
                        "x-label": "Provider",
                        "x-section": "Edit predictions"
                    }
                }
            }
        }
    });
    view_model_with_extras(&schema, &json!({}), &Default::default(), &infos)
}

#[gpui::test]
fn the_copilot_row_and_the_three_key_rows_draw_after_the_active_provider_row(
    cx: &mut TestAppContext,
) {
    let model = provider_model(cx);
    let anchors: Vec<&str> = model.extras.iter().map(|e| e.anchor.as_str()).collect();
    // The first row carries the anchor the toolbar button opens the editor at.
    assert_eq!(
        anchors,
        [
            FIRST_ANCHOR,
            MERCURY_ANCHOR,
            CODESTRAL_ANCHOR,
            OPEN_AI_COMPATIBLE_ANCHOR
        ]
    );
    assert_eq!(FIRST_ANCHOR, "edit_predictions.providers");
    assert_eq!(
        model.sections[0].rows[0].path.to_string(),
        "edit_predictions.provider"
    );
    for extra in &model.extras {
        assert_eq!(extra.place, ExtraPlace::AfterRow(0, 0));
    }
    let labels: Vec<&str> = model.extras.iter().map(|e| e.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "GitHub Copilot",
            "Mercury API key",
            "Codestral API key",
            "OpenAI Compatible API key"
        ]
    );
}

#[gpui::test]
fn the_first_row_is_the_target_of_the_providers_path(cx: &mut TestAppContext) {
    let model = provider_model(cx);
    let entries = model.entries();
    // Resolve the path as the editor does: a row with that path, or an extra with that anchor.
    let target = entries
        .iter()
        .position(|entry| {
            let text = format!("{entry:?}");
            if let Some(extra) = text
                .strip_prefix("Extra(")
                .and_then(|rest| rest.strip_suffix(')'))
            {
                let extra: usize = extra.parse().unwrap();
                model.extras[extra].anchor == "edit_predictions.providers"
            } else if let Some(row) = text
                .strip_prefix("Row(")
                .and_then(|rest| rest.strip_suffix(')'))
            {
                let (section, row) = row.split_once(", ").unwrap();
                model.sections[section.parse::<usize>().unwrap()].rows
                    [row.parse::<usize>().unwrap()]
                .path
                .to_string()
                    == "edit_predictions.providers"
            } else {
                false
            }
        })
        .expect("the path resolves to an entry");
    assert_eq!(format!("{:?}", entries[target]), "Extra(0)");
    assert_eq!(format!("{:?}", entries[target - 1]), "Row(0, 0)");
    assert_eq!(
        model.sections[0].rows[0].path.to_string(),
        "edit_predictions.provider"
    );
    assert_eq!(model.extras[0].label, "GitHub Copilot");
}

#[gpui::test]
async fn confirming_a_key_stores_it_through_the_credentials_provider(cx: &mut TestAppContext) {
    let credentials = Arc::new(TestCredentials::default());
    let (window, key_state) = open_row(None, credentials.clone(), cx);
    assert_eq!(row_state(&window, cx), RowState::Missing);
    let (text, placeholder) = window
        .update(cx, |row, _, cx| {
            row.field()
                .update(cx, |field, cx| (field.text(cx), field.placeholder_text(cx)))
        })
        .unwrap();
    assert!(text.is_empty(), "the field starts empty");
    assert_eq!(placeholder.as_deref(), Some(NO_KEY_TEXT));

    confirm(&window, "sekret", cx).await;

    assert_eq!(credentials.stored(URL), Some(b"sekret".to_vec()));
    assert_eq!(row_state(&window, cx), RowState::Configured);
    assert!(key_state.read_with(cx, |state, _| state.has_key()));
    let field_text = window
        .read_with(cx, |row, cx| row.field().read(cx).text(cx))
        .unwrap();
    assert_eq!(field_text, "", "the secret does not stay in the field");
}

#[gpui::test]
async fn reset_key_clears_the_key(cx: &mut TestAppContext) {
    let credentials = Arc::new(TestCredentials::default());
    let (window, key_state) = open_row(None, credentials.clone(), cx);
    confirm(&window, "sekret", cx).await;
    assert_eq!(row_state(&window, cx), RowState::Configured);

    reset(&window, cx).await;

    assert_eq!(credentials.stored(URL), None);
    assert_eq!(row_state(&window, cx), RowState::Missing);
    assert!(!key_state.read_with(cx, |state, _| state.has_key()));
}

#[gpui::test]
async fn a_key_from_the_environment_shows_its_variable_and_no_field(cx: &mut TestAppContext) {
    let credentials = Arc::new(TestCredentials::default());
    let (window, _key_state) = open_row(Some("from-env"), credentials.clone(), cx);
    assert_eq!(
        row_state(&window, cx),
        RowState::FromEnv("TEST_EDIT_PREDICTION_KEY".into())
    );
    // A confirm cannot overwrite a key from the environment.
    confirm(&window, "other", cx).await;
    assert_eq!(credentials.stored(URL), None);
    assert_eq!(
        row_state(&window, cx),
        RowState::FromEnv("TEST_EDIT_PREDICTION_KEY".into())
    );
}

#[gpui::test]
async fn a_failing_write_shows_its_error_and_keeps_the_field_text(cx: &mut TestAppContext) {
    let credentials = Arc::new(TestCredentials::default());
    credentials.fail_writes.store(true, Ordering::SeqCst);
    let (window, _key_state) = open_row(None, credentials.clone(), cx);

    confirm(&window, "sekret", cx).await;

    assert_eq!(credentials.stored(URL), None);
    assert_eq!(row_state(&window, cx), RowState::Missing);
    let (error, text) = window
        .read_with(cx, |row, cx| {
            (row.error().cloned(), row.field().read(cx).text(cx))
        })
        .unwrap();
    assert!(
        error.is_some_and(|error| error.contains("the keychain is locked")),
        "the row shows the error"
    );
    assert_eq!(text, "sekret");
}

#[gpui::test]
async fn storing_and_resetting_leave_the_settings_file_and_the_editor_untouched(
    cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(cx.executor());
    let path = Path::new("/config/settings.json");
    fs.insert_tree("/config", json!({ "settings.json": SETTINGS }))
        .await;
    let file = cx.update(|cx| EditorFile::shared(path, cx));
    let load = file.update(cx, |file, cx| file.reload(fs.clone(), cx));
    load.await;
    cx.run_until_parked();

    let credentials = Arc::new(TestCredentials::default());
    let (window, _key_state) = open_row(None, credentials.clone(), cx);
    confirm(&window, "sekret", cx).await;
    assert_eq!(row_state(&window, cx), RowState::Configured);
    reset(&window, cx).await;
    assert_eq!(row_state(&window, cx), RowState::Missing);

    assert_eq!(fs.load(path).await.unwrap(), SETTINGS);
    file.read_with(cx, |file, _| {
        assert!(file.loaded);
        assert_eq!(file.draft.base, SETTINGS);
        assert!(file.draft.staged.is_empty(), "no unsaved changes");
    });
}

#[gpui::test]
async fn the_key_field_and_the_reset_button_are_tab_stops(cx: &mut TestAppContext) {
    let credentials = Arc::new(TestCredentials::default());
    let (window, _key_state) = open_row(None, credentials.clone(), cx);
    let field_handle = window
        .read_with(cx, |row, cx| row.field_handle(cx))
        .unwrap();
    assert!(field_handle.tab_stop, "the key field is a tab stop");
    window
        .update(cx, |_, window, cx| window.focus_next(cx))
        .unwrap();
    cx.run_until_parked();
    let focused_field = window
        .update(cx, |row, window, cx| {
            row.field_handle(cx).is_focused(window)
        })
        .unwrap();
    assert!(focused_field, "Tab reaches the key field");

    confirm(&window, "sekret", cx).await;
    assert_eq!(row_state(&window, cx), RowState::Configured);
    window
        .update(cx, |row, window, cx| {
            window.focus_next(cx);
            assert!(
                window.focused(cx).is_some() && !row.field_handle(cx).is_focused(window),
                "Tab reaches the Reset Key button"
            );
        })
        .unwrap();
}
