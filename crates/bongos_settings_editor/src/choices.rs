//! The run-time lists of dropdown rows (themes, fonts, languages, language servers, profiles,
//! models). They are plain data read from local state when the editor opens; nothing here makes
//! a request.

use bongos_settings_model::Choice;
use gpui::{AnyElement, App, Entity, Global, SharedString, Window};
use serde_json::Value;
use settings::{SettingsJsonSchemaParams, SettingsStore};
use settings_content::ui_meta::ChoicesFrom;
use ui::{Color, Label, LabelCommon as _, LabelSize, prelude::*};

use crate::controls::{dropdown, input_text};
use crate::editor_file::EditorFile;
use crate::view::RowDisplay;

/// Where the names of a run-time list come from.
pub trait ChoiceProvider {
    fn names(&self, from: ChoicesFrom) -> Vec<String>;
}

/// The run-time lists, as plain data.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RuntimeChoices {
    pub themes: Vec<String>,
    pub fonts: Vec<String>,
    pub languages: Vec<String>,
    pub lsp_adapters: Vec<String>,
    pub profiles: Vec<String>,
    pub models: Vec<String>,
}

impl Global for RuntimeChoices {}

impl RuntimeChoices {
    /// The themes, fonts, languages and language servers of the schema parameters, with the
    /// profile and model names already read from local state.
    pub fn from_params(
        params: &SettingsJsonSchemaParams,
        profiles: Vec<String>,
        models: Vec<String>,
    ) -> Self {
        Self {
            themes: params
                .theme_names
                .iter()
                .map(|name| name.to_string())
                .collect(),
            fonts: params.font_names.to_vec(),
            languages: params.language_names.to_vec(),
            lsp_adapters: params.lsp_adapter_names.to_vec(),
            profiles,
            models,
        }
    }

    /// Reads the lists from local registries (no request, no refresh): the theme registry, the
    /// font names of the text system, and the language and language server names of `languages`.
    /// Models come from the language model registry when one is set (empty otherwise), else from
    /// the plain-data global.
    pub fn gather(languages: &language::LanguageRegistry, cx: &mut App) -> Self {
        let themes = theme::ThemeRegistry::try_global(cx)
            .map(|registry| registry.list_names())
            .unwrap_or_default();
        let fonts = cx.text_system().all_font_names();
        let language_names: Vec<String> = languages
            .language_names()
            .into_iter()
            .map(|name| name.to_string())
            .collect();
        let mut lsp_adapters: Vec<String> = Vec::new();
        for name in languages
            .all_lsp_adapters()
            .into_iter()
            .map(|adapter| adapter.name())
            .chain(languages.available_lsp_adapter_names())
        {
            let name = name.to_string();
            if !lsp_adapters.contains(&name) {
                lsp_adapters.push(name);
            }
        }
        let empty = Default::default();
        let params = SettingsJsonSchemaParams {
            language_names: &language_names,
            font_names: &fonts,
            theme_names: &themes,
            lsp_adapter_names: &lsp_adapters,
            action_names: &[],
            action_documentation: &empty,
            deprecations: &empty,
            deprecation_messages: &empty,
        };
        let profiles = Self::read(cx).profiles;
        let mut models = registry_models(cx);
        if models.is_empty() {
            models = Self::read(cx).models;
        }
        Self::from_params(&params, profiles, models)
    }

    /// The lists in effect now: those the host set as a global, with the profile names read from
    /// the settings store.
    pub fn read(cx: &App) -> Self {
        let mut choices = cx.try_global::<Self>().cloned().unwrap_or_default();
        if choices.profiles.is_empty() {
            choices.profiles = cx
                .try_global::<SettingsStore>()
                .map(|store| {
                    store
                        .configured_settings_profiles()
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
        }
        choices
    }
}

impl ChoiceProvider for RuntimeChoices {
    fn names(&self, from: ChoicesFrom) -> Vec<String> {
        match from {
            ChoicesFrom::Themes => self.themes.clone(),
            ChoicesFrom::Fonts => self.fonts.clone(),
            ChoicesFrom::Languages => self.languages.clone(),
            ChoicesFrom::LspAdapters => self.lsp_adapters.clone(),
            ChoicesFrom::Profiles => self.profiles.clone(),
            ChoicesFrom::Models => self.models.clone(),
        }
    }
}

/// The model names of the language model registry, if one is set, read without any request.
///
/// The settings that use the Models list (`model` in a language model selection or in the model
/// parameters) store the bare model id, with the provider in a sibling `provider` field. So each
/// name is the model id alone, not `provider/model`; the names are sorted and have no repeats.
fn registry_models(cx: &App) -> Vec<String> {
    let Some(registry) = language_model::LanguageModelRegistry::try_global(cx) else {
        return Vec::new();
    };
    let registry = registry.read(cx);
    model_names(
        registry
            .available_models(cx)
            .map(|model| model.id().0.to_string()),
    )
}

/// Sorts model ids and drops repeats (two providers can offer the same id).
fn model_names(ids: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut names: Vec<String> = ids.into_iter().collect();
    names.sort();
    names.dedup();
    names
}

/// A list as a dropdown shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct ChoiceList {
    pub choices: Vec<Choice>,
    /// Set when the file's value is not in the list: text naming the value.
    pub problem: Option<String>,
}

/// The dropdown list for `from` and the problem of `current`, if any. An empty list means the
/// names are not known, so no value is called a problem.
pub fn choice_list(
    provider: &dyn ChoiceProvider,
    from: ChoicesFrom,
    current: Option<&Value>,
) -> ChoiceList {
    let names = provider.names(from);
    let problem = match current {
        Some(value) if !names.is_empty() => {
            let text = input_text(Some(value));
            let known = matches!(value, Value::String(name) if names.contains(name));
            (!known).then(|| format!("{text} is not in the list of {}", from.as_str()))
        }
        _ => None,
    };
    let choices = names
        .into_iter()
        .map(|name| Choice {
            value: name.clone(),
            label: name,
        })
        .collect();
    ChoiceList { choices, problem }
}

/// A run-time dropdown row: the dropdown over the list, and the problem line when needed.
pub fn render_runtime_dropdown(
    from: ChoicesFrom,
    row: &RowDisplay,
    file: &Entity<EditorFile>,
    id: SharedString,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let list = choice_list(&RuntimeChoices::read(cx), from, row.current.as_ref());
    let menu = dropdown(
        &list.choices,
        row.current.as_ref(),
        file,
        &row.path,
        id,
        window,
        cx,
    );
    let mut block = v_flex().gap_0p5().child(menu);
    if let Some(problem) = list.problem {
        block = block.child(
            Label::new(problem)
                .size(LabelSize::Small)
                .color(Color::Error),
        );
    }
    block.into_any_element()
}
