use schemars::{JsonSchema, json_schema};
use serde::{Deserialize, Serialize};
use settings_macros::{MergeFrom, with_fallible_options};
use std::borrow::Cow;

/// The AI settings that outlive Zed's agent: whether AI is enabled, the default and commit
/// message models, the commit message instructions and the per-model parameters.
///
/// Any other key, one of Zed's removed agent, is kept in `removed_keys` and ignored. The schema
/// allows such keys, hidden with a reason, so an old settings file still validates.
#[with_fallible_options]
#[derive(Clone, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, Default)]
#[schemars(extend("additionalProperties" = { "x-hidden": "Zed's agent was removed; this key is ignored." }))]
pub struct AgentSettingsContent {
    /// Whether AI features such as commit message generation are enabled.
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// The default model, used when a feature names no model of its own.
    pub default_model: Option<LanguageModelSelection>,
    /// Model to use for generating git commit messages. Defaults to default_model when not specified.
    pub commit_message_model: Option<LanguageModelSelection>,
    /// Custom instructions to include in the prompt when generating git commit messages.
    /// Applied in addition to any project rules files (such as `.rules` or `AGENTS.md`).
    pub commit_message_instructions: Option<String>,
    /// Additional parameters for language model requests. When making a request
    /// to a model, parameters will be taken from the last entry in this list
    /// that matches the model's provider and name. In each entry, both provider
    /// and model are optional, so that you can specify parameters for either
    /// one.
    ///
    /// Default: []
    #[serde(default)]
    pub model_parameters: Vec<LanguageModelParameters>,
    /// The keys of Zed's removed agent (`default_profile`, `tool_permissions` and the like), as
    /// they are in the file. Nothing reads them.
    #[serde(flatten)]
    pub removed_keys: serde_json::Map<String, serde_json::Value>,
}

#[with_fallible_options]
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq)]
pub struct LanguageModelSelection {
    /// The language model provider, for example `anthropic` or `openai`.
    pub provider: LanguageModelProviderSetting,
    /// The name of the model, as the provider knows it.
    #[schemars(extend("x-choices-from" = "models"))]
    pub model: String,
    /// Whether the model thinks before it answers, when it supports thinking.
    ///
    /// Default: false
    #[serde(default)]
    pub enable_thinking: bool,
    /// How much reasoning effort the model puts in, when it offers several levels.
    pub effort: Option<String>,
    /// The speed tier to request from the model, when it offers more than one.
    pub speed: Option<language_model_core::Speed>,
}

#[with_fallible_options]
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq)]
pub struct LanguageModelParameters {
    /// The provider these parameters apply to. Leave it unset to match every provider.
    pub provider: Option<LanguageModelProviderSetting>,
    /// The model these parameters apply to. Leave it unset to match every model.
    #[schemars(extend("x-choices-from" = "models"))]
    pub model: Option<String>,
    /// The sampling temperature to send with requests to the model.
    #[serde(serialize_with = "crate::serialize_optional_f32_with_two_decimal_places")]
    #[schemars(range(min = 0.0, max = 2.0))]
    pub temperature: Option<f32>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, MergeFrom)]
pub struct LanguageModelProviderSetting(pub String);

impl JsonSchema for LanguageModelProviderSetting {
    fn schema_name() -> Cow<'static, str> {
        "LanguageModelProviderSetting".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        // list the builtin providers as a subset so that we still auto complete them in the settings
        json_schema!({
            "anyOf": [
                {
                    "type": "string",
                    "enum": [
                        "amazon-bedrock",
                        "anthropic",
                        "copilot_chat",
                        "deepseek",
                        "google",
                        "lmstudio",
                        "mistral",
                        "ollama",
                        "openai",
                        "opencode",
                        "openrouter",
                        "vercel_ai_gateway",
                        "x_ai"
                    ]
                },
                {
                    "type": "string",
                }
            ]
        })
    }
}

impl From<String> for LanguageModelProviderSetting {
    fn from(provider: String) -> Self {
        Self(provider)
    }
}

impl From<&str> for LanguageModelProviderSetting {
    fn from(provider: &str) -> Self {
        Self(provider.to_string())
    }
}
