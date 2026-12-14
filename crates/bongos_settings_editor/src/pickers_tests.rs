use std::cell::Cell;
use std::path::{Path, PathBuf};

use bongos_settings_model::{Draft, SettingPath, Staged};
use gpui::{FILE_PICKER_PORTAL_MISSING, TestAppContext};
use serde_json::{Value, json};
use settings::SettingsJsonSchemaParams;
use settings_content::ui_meta::ChoicesFrom;

use crate::EditorFile;
use crate::choices::{ChoiceProvider, RuntimeChoices, choice_list};
use crate::pickers::{self, PortalState, browse_available, is_portal_missing};

fn no_env(_: &str) -> Option<String> {
    None
}

fn wayland_only(name: &str) -> Option<String> {
    (name == "WAYLAND_DISPLAY").then(|| "wayland-0".to_string())
}

#[gpui::test]
async fn browse_fills_the_staged_folder_from_the_path_prompt(cx: &mut TestAppContext) {
    let file = cx.update(|cx| EditorFile::shared(Path::new("/pickers-browse/settings.json"), cx));
    file.update(cx, |file, _| {
        file.draft = Draft::new("{}".to_string());
        file.loaded = true;
    });
    let path = SettingPath::keys(&["projects_dir"]);
    let portal = PortalState::new();
    cx.update(|cx| pickers::browse(&file, &path, true, portal.clone(), cx));
    cx.simulate_path_prompt_response(|options| {
        assert!(options.directories && !options.files && !options.multiple);
        Some(vec![PathBuf::from("/home/me/work")])
    });
    cx.run_until_parked();
    let staged = file.read_with(cx, |file, _| file.draft.staged.get(&path).cloned());
    assert_eq!(staged, Some(Staged::Set(json!("/home/me/work"))));
    assert!(!portal.is_missing());
}

#[test]
fn no_display_hides_browse_and_the_note_explains() {
    assert!(!browse_available(false, &no_env, false));
    assert!(browse_available(false, &wayland_only, false));
    assert_eq!(
        pickers::NO_DIALOG_NOTE,
        "No system file dialog in this session; type a path"
    );
}

#[test]
fn the_portal_missing_error_hides_browse_for_the_session_only() {
    let missing = anyhow::anyhow!(FILE_PICKER_PORTAL_MISSING);
    let other = anyhow::anyhow!("the dialog was closed");
    assert!(is_portal_missing(&missing));
    assert!(!is_portal_missing(&other));

    let session = PortalState::new();
    let another = PortalState::new();
    session.record_error(&other);
    assert!(browse_available(false, &wayland_only, session.is_missing()));
    session.record_error(&missing);
    assert!(session.is_missing());
    assert!(!browse_available(
        false,
        &wayland_only,
        session.is_missing()
    ));
    assert!(!another.is_missing());
}

#[test]
fn a_platform_with_native_dialogs_always_shows_browse() {
    assert!(browse_available(true, &no_env, false));
    assert!(browse_available(true, &no_env, true));
}

fn choices_with_themes(themes: &[gpui::SharedString]) -> RuntimeChoices {
    let empty = Default::default();
    let params = SettingsJsonSchemaParams {
        language_names: &[],
        font_names: &[],
        theme_names: themes,
        lsp_adapter_names: &[],
        action_names: &[],
        action_documentation: &empty,
        deprecations: &empty,
        deprecation_messages: &empty,
    };
    RuntimeChoices::from_params(&params, Vec::new(), Vec::new())
}

#[test]
fn the_theme_list_comes_from_the_schema_params() {
    let themes = vec!["One Dark".into(), "One Light".into()];
    let choices = choices_with_themes(&themes);
    let list = choice_list(&choices, ChoicesFrom::Themes, Some(&json!("One Dark")));
    let values: Vec<&str> = list.choices.iter().map(|c| c.value.as_str()).collect();
    assert_eq!(values, ["One Dark", "One Light"]);
    assert_eq!(list.problem, None);
}

#[test]
fn a_value_outside_its_list_is_a_problem_naming_the_value() {
    let choices = RuntimeChoices {
        themes: vec!["One Dark".to_string()],
        ..Default::default()
    };
    let list = choice_list(&choices, ChoicesFrom::Themes, Some(&json!("Gone Theme")));
    let problem = list.problem.expect("a problem");
    assert!(problem.contains("Gone Theme"), "{problem}");
    let number = choice_list(&choices, ChoicesFrom::Themes, Some(&Value::from(3)));
    assert!(number.problem.expect("a problem").contains('3'));
}

struct CountingProvider {
    calls: Cell<usize>,
}

impl ChoiceProvider for CountingProvider {
    fn names(&self, _from: ChoicesFrom) -> Vec<String> {
        self.calls.set(self.calls.get() + 1);
        vec!["a".to_string()]
    }
}

#[test]
fn providers_are_plain_data_and_ask_once_without_any_request() {
    let provider = CountingProvider {
        calls: Cell::new(0),
    };
    let list = choice_list(&provider, ChoicesFrom::Models, Some(&json!("a")));
    assert_eq!(list.choices.len(), 1);
    assert_eq!(provider.calls.get(), 1);

    // The data provider answers the same from fixed lists and holds no client or handle.
    let data = RuntimeChoices {
        models: vec!["m".to_string()],
        ..Default::default()
    };
    assert_eq!(data.names(ChoicesFrom::Models), ["m"]);
    assert_eq!(data.clone(), data);
}

#[gpui::test]
async fn gathering_lists_the_models_of_the_language_model_registry(cx: &mut TestAppContext) {
    let languages = language::LanguageRegistry::test(cx.executor());
    let unset = cx.update(|cx| RuntimeChoices::gather(&languages, cx));
    assert!(unset.models.is_empty());
    cx.update(|cx| {
        language_model::LanguageModelRegistry::test(cx);
    });
    let set = cx.update(|cx| RuntimeChoices::gather(&languages, cx));
    assert_eq!(set.models, ["fake"]);
}

#[gpui::test]
async fn gathering_on_open_fills_themes_from_the_registered_theme_registry(
    cx: &mut TestAppContext,
) {
    let languages = language::LanguageRegistry::test(cx.executor());
    let (choices, registered) = cx.update(|cx| {
        let registry = theme::ThemeRegistry::default_global(cx);
        (
            RuntimeChoices::gather(&languages, cx),
            registry.list_names(),
        )
    });
    assert!(!registered.is_empty());
    assert_eq!(
        choices.themes,
        registered
            .iter()
            .map(|name| name.to_string())
            .collect::<Vec<_>>()
    );
    assert!(choices.models.is_empty());
}
