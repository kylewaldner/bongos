//! The AI settings that outlive the agent panel: whether AI is enabled, the
//! default and commit message models, the commit message instructions, the
//! per-model parameters and the user-global `AGENTS.md`.
//!
//! The values are read from the `agent` key of the settings file.

mod user_agents_md;

use std::sync::Arc;

use gpui::App;
use language_model::{
    LanguageModel, LanguageModelId, LanguageModelProviderId, LanguageModelRegistry,
};
use project::DisableAiSettings;
use settings::{
    LanguageModelParameters, LanguageModelSelection, RegisterSetting, Settings, SettingsStore,
};

pub use crate::user_agents_md::{UserAgentsMd, UserAgentsMdState, init as init_user_agents_md};

#[derive(Clone, Debug, RegisterSetting)]
pub struct AiSettings {
    pub enabled: bool,
    pub default_model: Option<LanguageModelSelection>,
    pub commit_message_model: Option<LanguageModelSelection>,
    pub commit_message_instructions: Option<String>,
    pub model_parameters: Vec<LanguageModelParameters>,
}

impl AiSettings {
    pub fn enabled(&self, cx: &App) -> bool {
        self.enabled && !DisableAiSettings::get_global(cx).disable_ai
    }

    pub fn temperature_for_model(model: &Arc<dyn LanguageModel>, cx: &App) -> Option<f32> {
        let settings = Self::get_global(cx);
        for setting in settings.model_parameters.iter().rev() {
            if let Some(provider) = &setting.provider
                && provider.0 != model.provider_id().0
            {
                continue;
            }
            if let Some(setting_model) = &setting.model
                && *setting_model != model.id().0
            {
                continue;
            }
            return setting.temperature;
        }
        return None;
    }
}

impl Settings for AiSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let agent = content.agent.clone().unwrap();
        Self {
            enabled: agent.enabled.unwrap(),
            default_model: Some(agent.default_model.unwrap()),
            commit_message_model: agent.commit_message_model,
            commit_message_instructions: agent.commit_message_instructions,
            model_parameters: agent.model_parameters,
        }
    }
}

/// Selects the default and commit message models named in the settings, now
/// and again whenever the settings or the language model providers change.
pub fn init(cx: &mut App) {
    update_active_language_model_from_settings(cx);

    cx.observe_global::<SettingsStore>(update_active_language_model_from_settings)
        .detach();
    cx.subscribe(
        &LanguageModelRegistry::global(cx),
        |_, event: &language_model::Event, cx| match event {
            language_model::Event::ProviderStateChanged(_)
            | language_model::Event::AddedProvider(_)
            | language_model::Event::RemovedProvider(_)
            | language_model::Event::ProvidersChanged => {
                update_active_language_model_from_settings(cx);
            }
            _ => {}
        },
    )
    .detach();
}

fn update_active_language_model_from_settings(cx: &mut App) {
    let settings = AiSettings::get_global(cx);

    fn to_selected_model(selection: &LanguageModelSelection) -> language_model::SelectedModel {
        language_model::SelectedModel {
            provider: LanguageModelProviderId::from(selection.provider.0.clone()),
            model: LanguageModelId::from(selection.model.clone()),
        }
    }

    let default = settings.default_model.as_ref().map(to_selected_model);
    let commit_message = settings
        .commit_message_model
        .as_ref()
        .map(to_selected_model);

    LanguageModelRegistry::global(cx).update(cx, |registry, cx| {
        registry.select_default_model(default.as_ref(), cx);
        registry.select_commit_message_model(commit_message.as_ref(), cx);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, UpdateGlobal as _};
    use language_model::fake_provider::{FakeLanguageModel, FakeLanguageModelProvider};
    use project::DisableAiSettings;

    const MODEL_SETTINGS: &str = r#"{
        "agent": {
            "enabled": false,
            "default_model": { "provider": "fake", "model": "default-model" },
            "commit_message_model": { "provider": "fake", "model": "commit-model" },
            "commit_message_instructions": "Use the imperative mood.",
            "model_parameters": [
                { "provider": "fake", "model": "default-model", "temperature": 0.5 }
            ]
        }
    }"#;

    fn init_settings(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
        });
    }

    fn set_user_settings(json: &str, cx: &mut TestAppContext) {
        cx.update(|cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.set_user_settings(json, cx).unwrap();
            });
        });
    }

    fn fake_model(provider: &str, model: &str) -> Arc<dyn LanguageModel> {
        Arc::new(FakeLanguageModel::with_id_and_thinking(
            provider, model, model, false,
        ))
    }

    fn fake_provider(models: &[&str]) -> Arc<FakeLanguageModelProvider> {
        Arc::new(
            FakeLanguageModelProvider::default()
                .with_models(models.iter().map(|id| fake_model("fake", id)).collect()),
        )
    }

    #[gpui::test]
    fn ai_settings_reads_the_five_keys_from_user_settings(cx: &mut TestAppContext) {
        init_settings(cx);
        set_user_settings(MODEL_SETTINGS, cx);

        cx.update(|cx| {
            let settings = AiSettings::get_global(cx);
            assert!(!settings.enabled);
            let default_model = settings.default_model.as_ref().unwrap();
            assert_eq!(default_model.provider.0.to_string(), "fake");
            assert_eq!(default_model.model, "default-model");
            let commit_model = settings.commit_message_model.as_ref().unwrap();
            assert_eq!(commit_model.provider.0.to_string(), "fake");
            assert_eq!(commit_model.model, "commit-model");
            assert_eq!(
                settings.commit_message_instructions.as_deref(),
                Some("Use the imperative mood.")
            );
            assert_eq!(settings.model_parameters.len(), 1);
            assert_eq!(settings.model_parameters[0].temperature, Some(0.5));
        });
    }

    #[gpui::test]
    fn ai_settings_without_a_settings_file_is_enabled_without_models(cx: &mut TestAppContext) {
        init_settings(cx);

        cx.update(|cx| {
            let settings = AiSettings::get_global(cx);
            assert!(settings.enabled(cx));
            assert!(settings.commit_message_model.is_none());
            assert!(settings.commit_message_instructions.is_none());
            assert!(settings.model_parameters.is_empty());
        });
    }

    /// The defaults of the five keys, read from `default.json` with no user file, are the ones
    /// commit message generation has always had.
    #[gpui::test]
    fn ai_settings_defaults_match_the_shipped_defaults(cx: &mut TestAppContext) {
        init_settings(cx);

        cx.update(|cx| {
            let settings = AiSettings::get_global(cx);
            assert!(settings.enabled);
            assert_eq!(
                settings.default_model,
                Some(LanguageModelSelection {
                    provider: "anthropic".into(),
                    model: "claude-sonnet-5-5".to_string(),
                    enable_thinking: false,
                    effort: None,
                    speed: None,
                })
            );
            assert_eq!(settings.commit_message_model, None);
            assert_eq!(settings.commit_message_instructions, None);
            assert_eq!(settings.model_parameters, Vec::new());
        });
    }

    #[gpui::test]
    fn ai_settings_enabled_is_false_when_ai_is_disabled(cx: &mut TestAppContext) {
        init_settings(cx);

        cx.update(|cx| {
            assert!(AiSettings::get_global(cx).enabled(cx));
        });

        set_user_settings(r#"{ "disable_ai": true }"#, cx);
        cx.update(|cx| {
            assert!(DisableAiSettings::get_global(cx).disable_ai);
            assert!(AiSettings::get_global(cx).enabled);
            assert!(!AiSettings::get_global(cx).enabled(cx));
        });

        set_user_settings(
            r#"{ "disable_ai": false, "agent": { "enabled": false } }"#,
            cx,
        );
        cx.update(|cx| {
            assert!(!AiSettings::get_global(cx).enabled(cx));
        });
    }

    #[gpui::test]
    fn ai_settings_init_selects_default_and_commit_message_models(cx: &mut TestAppContext) {
        init_settings(cx);
        cx.update(|cx| {
            language_model::init(cx);
            LanguageModelRegistry::global(cx).update(cx, |registry, cx| {
                registry.register_provider(fake_provider(&["default-model"]), cx);
            });
            init(cx);
        });

        // No settings file: nothing is selected.
        cx.update(|cx| {
            let registry = LanguageModelRegistry::read_global(cx);
            assert!(registry.default_model().is_none());
            assert!(registry.commit_message_model(cx).is_none());
        });

        // Models named in the settings are selected when the settings change.
        set_user_settings(MODEL_SETTINGS, cx);
        cx.update(|cx| {
            let registry = LanguageModelRegistry::read_global(cx);
            assert_eq!(
                registry.default_model().unwrap().model.id().0.to_string(),
                "default-model"
            );
            // The commit message model is not provided yet, so it falls back
            // to the default model.
            assert_eq!(
                registry
                    .commit_message_model(cx)
                    .unwrap()
                    .model
                    .id()
                    .0
                    .to_string(),
                "default-model"
            );
        });

        // A provider event selects them again: the provider is replaced by one
        // that also provides the commit message model.
        cx.update(|cx| {
            LanguageModelRegistry::global(cx).update(cx, |registry, cx| {
                registry.unregister_provider(LanguageModelProviderId::from("fake".to_string()), cx);
                registry.register_provider(fake_provider(&["default-model", "commit-model"]), cx);
            });
        });
        cx.update(|cx| {
            let registry = LanguageModelRegistry::read_global(cx);
            assert_eq!(
                registry.default_model().unwrap().model.id().0.to_string(),
                "default-model"
            );
            assert_eq!(
                registry
                    .commit_message_model(cx)
                    .unwrap()
                    .model
                    .id()
                    .0
                    .to_string(),
                "commit-model"
            );
        });
    }

    #[gpui::test]
    fn ai_settings_temperature_for_model_honors_model_parameters(cx: &mut TestAppContext) {
        init_settings(cx);
        set_user_settings(
            r#"{
                "agent": {
                    "model_parameters": [
                        { "temperature": 0.1 },
                        { "provider": "fake", "temperature": 0.2 },
                        { "provider": "fake", "model": "model-a", "temperature": 0.3 }
                    ]
                }
            }"#,
            cx,
        );

        cx.update(|cx| {
            // The last matching entry wins.
            assert_eq!(
                AiSettings::temperature_for_model(&fake_model("fake", "model-a"), cx),
                Some(0.3)
            );
            assert_eq!(
                AiSettings::temperature_for_model(&fake_model("fake", "model-b"), cx),
                Some(0.2)
            );
            assert_eq!(
                AiSettings::temperature_for_model(&fake_model("other", "model-a"), cx),
                Some(0.1)
            );
        });

        set_user_settings(r#"{ "agent": { "model_parameters": [] } }"#, cx);
        cx.update(|cx| {
            assert_eq!(
                AiSettings::temperature_for_model(&fake_model("fake", "model-a"), cx),
                None
            );
        });
    }
}
