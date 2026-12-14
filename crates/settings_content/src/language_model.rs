use crate::merge_from::MergeFrom;
use collections::HashMap;
use language_model_core::ReasoningEffort;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use settings_macros::{MergeFrom, with_fallible_options};

use std::sync::Arc;

#[with_fallible_options]
#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, JsonSchema, MergeFrom)]
pub struct AllLanguageModelSettingsContent {
    pub anthropic: Option<AnthropicSettingsContent>,
    /// Anthropic-compatible providers, by the name they show under in the model selector.
    pub anthropic_compatible: Option<HashMap<Arc<str>, AnthropicCompatibleSettingsContent>>,
    pub bedrock: Option<AmazonBedrockSettingsContent>,
    pub deepseek: Option<DeepseekSettingsContent>,
    pub google: Option<GoogleSettingsContent>,
    pub lmstudio: Option<LmStudioSettingsContent>,
    pub mistral: Option<MistralSettingsContent>,
    pub ollama: Option<OllamaSettingsContent>,
    pub opencode: Option<OpenCodeSettingsContent>,
    pub open_router: Option<OpenRouterSettingsContent>,
    pub openai: Option<OpenAiSettingsContent>,
    /// OpenAI-compatible providers, by the name they show under in the model selector.
    pub openai_compatible: Option<HashMap<Arc<str>, OpenAiCompatibleSettingsContent>>,
    pub vercel_ai_gateway: Option<VercelAiGatewaySettingsContent>,
    pub x_ai: Option<XAiSettingsContent>,
}

#[with_fallible_options]
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, JsonSchema, MergeFrom)]
pub struct AnthropicSettingsContent {
    /// The URL of the Anthropic API.
    #[schemars(extend("x-label" = "API URL"))]
    pub api_url: Option<String>,
    /// Models to offer for Anthropic, in addition to the built-in ones.
    pub available_models: Option<Vec<AnthropicAvailableModel>>,
    /// Extra HTTP headers sent with every Anthropic request, as a map of header name to value.
    pub custom_headers: Option<HashMap<String, String>>,
}

#[with_fallible_options]
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, JsonSchema, MergeFrom)]
pub struct AnthropicCompatibleSettingsContent {
    /// The URL of the Anthropic-compatible API.
    #[schemars(extend("x-label" = "API URL"))]
    pub api_url: String,
    /// Models to offer for the Anthropic-compatible provider, in addition to the built-in ones.
    pub available_models: Vec<AnthropicCompatibleAvailableModel>,
    /// Extra HTTP headers sent with every Anthropic-compatible request, as a map of header name to value.
    pub custom_headers: Option<HashMap<String, String>>,
}

#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct AnthropicCompatibleAvailableModel {
    /// The model's name in the provider's API. e.g. claude-3-5-sonnet-latest
    pub name: String,
    /// The model's name in bongos's UI, such as in the model selector dropdown menu in the assistant panel.
    pub display_name: Option<String>,
    /// The model's context window size.
    pub max_tokens: u64,
    /// A model `name` to substitute when calling tools, in case the primary model doesn't support tool calling.
    pub tool_override: Option<String>,
    /// The most tokens the model may produce in one response.
    pub max_output_tokens: Option<u64>,
    /// The sampling temperature to use when a request does not set one.
    #[serde(serialize_with = "crate::serialize_optional_f32_with_two_decimal_places")]
    #[schemars(range(min = 0.0, max = 2.0))]
    pub default_temperature: Option<f32>,
    /// Extra beta feature flags sent to the provider in the `anthropic-beta` header.
    #[serde(default)]
    pub extra_beta_headers: Vec<String>,
    /// The model's mode (e.g. thinking)
    pub mode: Option<ModelMode>,
    /// What the model supports.
    #[serde(default)]
    pub capabilities: AnthropicCompatibleModelCapabilities,
}

#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct AnthropicCompatibleModelCapabilities {
    /// Whether the model supports tool calls.
    pub tools: bool,
    /// Whether the model accepts images.
    pub images: bool,
    /// Whether to send explicit `cache_control` breakpoints for prompt caching.
    /// Leave disabled if the provider rejects requests containing them.
    pub prompt_caching: bool,
}

impl Default for AnthropicCompatibleModelCapabilities {
    fn default() -> Self {
        Self {
            tools: true,
            images: false,
            prompt_caching: false,
        }
    }
}

#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct AnthropicAvailableModel {
    /// The model's name in the Anthropic API. e.g. claude-3-5-sonnet-latest, claude-3-opus-20240229, etc
    pub name: String,
    /// The model's name in bongos's UI, such as in the model selector dropdown menu in the agent panel.
    pub display_name: Option<String>,
    /// The model's context window size.
    pub max_tokens: u64,
    /// A model `name` to substitute when calling tools, in case the primary model doesn't support tool calling.
    pub tool_override: Option<String>,
    /// Configuration of Anthropic's caching API.
    pub cache_configuration: Option<LanguageModelCacheConfiguration>,
    /// The most tokens the model may produce in one response.
    pub max_output_tokens: Option<u64>,
    /// The sampling temperature to use when a request does not set one.
    #[serde(serialize_with = "crate::serialize_optional_f32_with_two_decimal_places")]
    #[schemars(range(min = 0.0, max = 2.0))]
    pub default_temperature: Option<f32>,
    /// Extra beta feature flags sent to the provider in the `anthropic-beta` header.
    #[serde(default)]
    pub extra_beta_headers: Vec<String>,
    /// The model's mode (e.g. thinking)
    pub mode: Option<ModelMode>,
}

#[with_fallible_options]
#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, JsonSchema, MergeFrom)]
pub struct AmazonBedrockSettingsContent {
    /// Models to offer for Amazon Bedrock, in addition to the built-in ones.
    pub available_models: Option<Vec<BedrockAvailableModel>>,
    /// Extra HTTP headers sent with every Amazon Bedrock request, as a map of header name to value.
    pub custom_headers: Option<HashMap<String, String>>,
    /// The URL of the Bedrock endpoint to use instead of the regional default.
    #[schemars(extend("x-label" = "Endpoint URL"))]
    pub endpoint_url: Option<String>,
    /// The AWS region to send requests to.
    pub region: Option<String>,
    /// The name of the AWS profile to read credentials from.
    pub profile: Option<String>,
    /// How bongos signs in to Amazon Bedrock.
    pub authentication_method: Option<BedrockAuthMethodContent>,
    /// Whether Bedrock may route requests to any region (global inference).
    pub allow_global: Option<bool>,
    /// The guardrail identifier (ARN or ID) to apply to Bedrock API requests.
    pub guardrail_identifier: Option<String>,
    /// The guardrail version to use. Defaults to "DRAFT" if not specified.
    pub guardrail_version: Option<String>,
}

#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct BedrockAvailableModel {
    /// The model's name in the provider's API.
    pub name: String,
    /// The model's name in bongos's UI, such as in the model selector dropdown menu in the agent panel.
    pub display_name: Option<String>,
    /// The model's context window size, in tokens.
    pub max_tokens: u64,
    /// Configuration of prompt caching.
    pub cache_configuration: Option<LanguageModelCacheConfiguration>,
    /// The most tokens the model may produce in one response.
    pub max_output_tokens: Option<u64>,
    /// The sampling temperature to use when a request does not set one.
    #[serde(serialize_with = "crate::serialize_optional_f32_with_two_decimal_places")]
    #[schemars(range(min = 0.0, max = 2.0))]
    pub default_temperature: Option<f32>,
    pub mode: Option<ModelMode>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub enum BedrockAuthMethodContent {
    #[serde(rename = "named_profile")]
    NamedProfile,
    #[serde(rename = "sso")]
    SingleSignOn,
    #[serde(rename = "api_key")]
    ApiKey,
    /// IMDSv2, PodIdentity, env vars, etc.
    #[serde(rename = "default")]
    Automatic,
}

#[with_fallible_options]
#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, JsonSchema, MergeFrom)]
pub struct OllamaSettingsContent {
    /// The URL of the Ollama API.
    #[schemars(extend("x-label" = "API URL"))]
    pub api_url: Option<String>,
    /// Whether to offer every model the Ollama server has installed.
    ///
    /// Default: true
    pub auto_discover: Option<bool>,
    /// Models to offer for Ollama, in addition to the built-in ones.
    pub available_models: Option<Vec<OllamaAvailableModel>>,
    /// The context window size, in tokens, used for every Ollama model. Leave it unset to use each model's own.
    pub context_window: Option<u64>,
    /// Extra HTTP headers sent with every Ollama request, as a map of header name to value.
    pub custom_headers: Option<HashMap<String, String>>,
}

#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct OllamaAvailableModel {
    /// The model name in the Ollama API (e.g. "llama3.2:latest")
    pub name: String,
    /// The model's name in bongos's UI, such as in the model selector dropdown menu in the agent panel.
    pub display_name: Option<String>,
    /// The Context Length parameter to the model (aka num_ctx or n_ctx)
    pub max_tokens: u64,
    /// The number of seconds to keep the connection open after the last request
    pub keep_alive: Option<KeepAlive>,
    /// Whether the model supports tools
    pub supports_tools: Option<bool>,
    /// Whether the model supports vision
    pub supports_images: Option<bool>,
    /// Whether to enable think mode
    pub supports_thinking: Option<bool>,
}

#[derive(Clone, Serialize, Deserialize, Debug, Eq, PartialEq, JsonSchema, MergeFrom)]
#[serde(untagged)]
pub enum KeepAlive {
    /// Keep model alive for N seconds
    Seconds(isize),
    /// Keep model alive for a fixed duration. Accepts durations like "5m", "10m", "1h", "1d", etc.
    Duration(String),
}

impl KeepAlive {
    /// Keep model alive until a new model is loaded or until Ollama shuts down
    pub fn indefinite() -> Self {
        Self::Seconds(-1)
    }
}

impl Default for KeepAlive {
    fn default() -> Self {
        Self::indefinite()
    }
}

#[with_fallible_options]
#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, JsonSchema, MergeFrom)]
pub struct OpenCodeSettingsContent {
    /// The URL of the OpenCode API.
    #[schemars(extend("x-label" = "API URL"))]
    pub api_url: Option<String>,
    /// Models to offer for OpenCode, in addition to the built-in ones.
    pub available_models: Option<Vec<OpenCodeAvailableModel>>,
    /// Extra HTTP headers sent with every OpenCode request, as a map of header name to value.
    pub custom_headers: Option<HashMap<String, String>>,
    /// Whether to show OpenCode Zen models. Defaults to true.
    pub show_zen_models: Option<bool>,
    /// Whether to show OpenCode Go models. Defaults to true.
    pub show_go_models: Option<bool>,
    /// Whether to show OpenCode Free models. Defaults to true.
    pub show_free_models: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, MergeFrom)]
#[serde(rename_all = "snake_case")]
pub enum OpenCodeModelSubscription {
    Zen,
    Go,
    Free,
}

#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct OpenCodeAvailableModel {
    /// The model's name in the provider's API.
    pub name: String,
    /// The model's name in bongos's UI, such as in the model selector dropdown menu in the agent panel.
    pub display_name: Option<String>,
    /// The model's context window size, in tokens.
    pub max_tokens: u64,
    /// The most tokens the model may produce in one response.
    pub max_output_tokens: Option<u64>,
    /// The API protocol to use for this model: "anthropic", "openai_responses", "openai_chat", or "google".
    #[schemars(extend("enum" = ["anthropic", "openai_responses", "openai_chat", "google"]))]
    pub protocol: String,
    /// The subscription for this model: "zen", "go", or "free". Defaults to Zen.
    pub subscription: Option<OpenCodeModelSubscription>,
    /// Custom Model API URL to use for this model.
    pub custom_model_api_url: Option<String>,
    /// Supported reasoning effort levels, for example `["low", "medium", "high"].
    pub reasoning_effort_levels: Option<Vec<ReasoningEffort>>,
    /// When using OpenAiChat protocol, whether thinking tokens are sent as a dedicated `reasoning_content` field or inline in message text.
    #[serde(default)]
    pub interleaved_reasoning: bool,
}

#[with_fallible_options]
#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, JsonSchema, MergeFrom)]
pub struct LmStudioSettingsContent {
    /// The URL of the LM Studio API.
    #[schemars(extend("x-label" = "API URL"))]
    pub api_url: Option<String>,
    /// The API key sent to the server, when it needs one.
    #[schemars(extend("x-label" = "API key"))]
    pub api_key: Option<String>,
    /// Models to offer for LM Studio, in addition to the built-in ones.
    pub available_models: Option<Vec<LmStudioAvailableModel>>,
    /// Extra HTTP headers sent with every LM Studio request, as a map of header name to value.
    pub custom_headers: Option<HashMap<String, String>>,
}

#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct LmStudioAvailableModel {
    /// The model's name in the provider's API.
    pub name: String,
    /// The model's name in bongos's UI, such as in the model selector dropdown menu in the agent panel.
    pub display_name: Option<String>,
    /// The model's context window size, in tokens.
    pub max_tokens: u64,
    /// Whether the model supports tool calls.
    pub supports_tool_calls: bool,
    /// Whether the model accepts images.
    pub supports_images: bool,
}

#[with_fallible_options]
#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, JsonSchema, MergeFrom)]
pub struct DeepseekSettingsContent {
    /// The URL of the DeepSeek API.
    #[schemars(extend("x-label" = "API URL"))]
    pub api_url: Option<String>,
    /// Models to offer for DeepSeek, in addition to the built-in ones.
    pub available_models: Option<Vec<DeepseekAvailableModel>>,
    /// Extra HTTP headers sent with every DeepSeek request, as a map of header name to value.
    pub custom_headers: Option<HashMap<String, String>>,
}

#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct DeepseekAvailableModel {
    /// The model's name in the provider's API.
    pub name: String,
    /// The model's name in bongos's UI, such as in the model selector dropdown menu in the agent panel.
    pub display_name: Option<String>,
    /// The model's context window size, in tokens.
    pub max_tokens: u64,
    /// The most tokens the model may produce in one response.
    pub max_output_tokens: Option<u64>,
}

#[with_fallible_options]
#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, JsonSchema, MergeFrom)]
pub struct MistralSettingsContent {
    /// The URL of the Mistral API.
    #[schemars(extend("x-label" = "API URL"))]
    pub api_url: Option<String>,
    /// Models to offer for Mistral, in addition to the built-in ones.
    pub available_models: Option<Vec<MistralAvailableModel>>,
    /// Extra HTTP headers sent with every Mistral request, as a map of header name to value.
    pub custom_headers: Option<HashMap<String, String>>,
}

#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct MistralAvailableModel {
    /// The model's name in the provider's API.
    pub name: String,
    /// The model's name in bongos's UI, such as in the model selector dropdown menu in the agent panel.
    pub display_name: Option<String>,
    /// The model's context window size, in tokens.
    pub max_tokens: u64,
    /// The most tokens the model may produce in one response.
    pub max_output_tokens: Option<u64>,
    /// The most tokens the model may use to complete one response.
    pub max_completion_tokens: Option<u64>,
    /// Whether the model supports tool calls.
    pub supports_tools: Option<bool>,
    /// Whether the model accepts images.
    pub supports_images: Option<bool>,
    /// Whether the model supports thinking.
    pub supports_thinking: Option<bool>,
}

#[with_fallible_options]
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, JsonSchema, MergeFrom)]
pub struct OpenAiSettingsContent {
    /// The URL of the OpenAI API.
    #[schemars(extend("x-label" = "API URL"))]
    pub api_url: Option<String>,
    /// Models to offer for OpenAI, in addition to the built-in ones.
    pub available_models: Option<Vec<OpenAiAvailableModel>>,
    /// Extra HTTP headers sent with every OpenAI request, as a map of header name to value.
    pub custom_headers: Option<HashMap<String, String>>,
}

#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct OpenAiAvailableModel {
    /// The model's name in the provider's API.
    pub name: String,
    /// The model's name in bongos's UI, such as in the model selector dropdown menu in the agent panel.
    pub display_name: Option<String>,
    /// The model's context window size, in tokens.
    pub max_tokens: u64,
    /// The most tokens the model may produce in one response.
    pub max_output_tokens: Option<u64>,
    /// The most tokens the model may use to complete one response.
    pub max_completion_tokens: Option<u64>,
    /// How much reasoning effort the model puts in by default.
    pub reasoning_effort: Option<OpenAiReasoningEffort>,
    /// What the model supports.
    #[serde(default)]
    pub capabilities: OpenAiModelCapabilities,
}

pub use language_model_core::ReasoningEffort as OpenAiReasoningEffort;

impl MergeFrom for OpenAiReasoningEffort {
    fn merge_from(&mut self, other: &Self) {
        *self = *other;
    }
}

#[with_fallible_options]
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, JsonSchema, MergeFrom)]
pub struct OpenAiCompatibleSettingsContent {
    /// The URL of the OpenAI-compatible API.
    #[schemars(extend("x-label" = "API URL"))]
    pub api_url: String,
    /// Models to offer for the OpenAI-compatible provider, in addition to the built-in ones.
    pub available_models: Vec<OpenAiCompatibleAvailableModel>,
    /// Extra HTTP headers sent with every OpenAI-compatible request, as a map of header name to value.
    pub custom_headers: Option<HashMap<String, String>>,
}

#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct OpenAiModelCapabilities {
    /// Whether the model supports the chat completions API.
    #[serde(default = "default_true")]
    pub chat_completions: bool,
    /// Whether the model accepts images.
    #[serde(default = "default_true")]
    pub images: bool,
}

impl Default for OpenAiModelCapabilities {
    fn default() -> Self {
        Self {
            chat_completions: default_true(),
            images: default_true(),
        }
    }
}

#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct OpenAiCompatibleAvailableModel {
    /// The model's name in the provider's API.
    pub name: String,
    /// The model's name in bongos's UI, such as in the model selector dropdown menu in the agent panel.
    pub display_name: Option<String>,
    /// The model's context window size, in tokens.
    pub max_tokens: u64,
    /// The most tokens the model may produce in one response.
    pub max_output_tokens: Option<u64>,
    /// The most tokens the model may use to complete one response.
    pub max_completion_tokens: Option<u64>,
    /// How much reasoning effort the model puts in by default.
    pub reasoning_effort: Option<OpenAiReasoningEffort>,
    /// What the model supports.
    #[serde(default)]
    pub capabilities: OpenAiCompatibleModelCapabilities,
}

#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct OpenAiCompatibleModelCapabilities {
    /// Whether the model supports tool calls.
    pub tools: bool,
    /// Whether the model accepts images.
    pub images: bool,
    /// Whether the model may call several tools in one turn.
    pub parallel_tool_calls: bool,
    /// Whether to send a prompt cache key with requests, so the provider can reuse cached prompts.
    pub prompt_cache_key: bool,
    /// Whether the model supports the chat completions API.
    #[serde(default = "default_true")]
    pub chat_completions: bool,
    /// Whether thinking tokens are sent as a dedicated `reasoning_content` field instead of inline in the message text.
    #[serde(default)]
    pub interleaved_reasoning: bool,
    /// Whether to send the limit as `max_tokens` instead of `max_completion_tokens`.
    #[serde(default)]
    pub max_tokens_parameter: bool,
}

impl Default for OpenAiCompatibleModelCapabilities {
    fn default() -> Self {
        Self {
            tools: true,
            images: false,
            parallel_tool_calls: false,
            prompt_cache_key: false,
            chat_completions: default_true(),
            interleaved_reasoning: false,
            max_tokens_parameter: false,
        }
    }
}

#[with_fallible_options]
#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, JsonSchema, MergeFrom)]
pub struct VercelAiGatewaySettingsContent {
    /// The URL of the Vercel AI Gateway API.
    #[schemars(extend("x-label" = "API URL"))]
    pub api_url: Option<String>,
    /// Models to offer for Vercel AI Gateway, in addition to the built-in ones.
    pub available_models: Option<Vec<VercelAiGatewayAvailableModel>>,
    /// Extra HTTP headers sent with every Vercel AI Gateway request, as a map of header name to value.
    pub custom_headers: Option<HashMap<String, String>>,
}

#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct VercelAiGatewayAvailableModel {
    /// The model's name in the provider's API.
    pub name: String,
    /// The model's name in bongos's UI, such as in the model selector dropdown menu in the agent panel.
    pub display_name: Option<String>,
    /// The model's context window size, in tokens.
    pub max_tokens: u64,
    /// The most tokens the model may produce in one response.
    pub max_output_tokens: Option<u64>,
    /// The most tokens the model may use to complete one response.
    pub max_completion_tokens: Option<u64>,
    /// What the model supports.
    #[serde(default)]
    pub capabilities: OpenAiCompatibleModelCapabilities,
}

#[with_fallible_options]
#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, JsonSchema, MergeFrom)]
pub struct GoogleSettingsContent {
    /// The URL of the Google API.
    #[schemars(extend("x-label" = "API URL"))]
    pub api_url: Option<String>,
    /// Models to offer for Google, in addition to the built-in ones.
    pub available_models: Option<Vec<GoogleAvailableModel>>,
    /// Extra HTTP headers sent with every Google request, as a map of header name to value.
    pub custom_headers: Option<HashMap<String, String>>,
}

#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct GoogleAvailableModel {
    /// The model's name in the provider's API.
    pub name: String,
    /// The model's name in bongos's UI, such as in the model selector dropdown menu in the agent panel.
    pub display_name: Option<String>,
    /// The model's context window size, in tokens.
    pub max_tokens: u64,
    pub mode: Option<ModelMode>,
}

#[with_fallible_options]
#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, JsonSchema, MergeFrom)]
pub struct XAiSettingsContent {
    /// The URL of the xAI API.
    #[schemars(extend("x-label" = "API URL"))]
    pub api_url: Option<String>,
    /// Models to offer for xAI, in addition to the built-in ones.
    pub available_models: Option<Vec<XaiAvailableModel>>,
    /// Extra HTTP headers sent with every xAI request, as a map of header name to value.
    pub custom_headers: Option<HashMap<String, String>>,
}

#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct XaiAvailableModel {
    /// The model's name in the provider's API.
    pub name: String,
    /// The model's name in bongos's UI, such as in the model selector dropdown menu in the agent panel.
    pub display_name: Option<String>,
    /// The model's context window size, in tokens.
    pub max_tokens: u64,
    /// The most tokens the model may produce in one response.
    pub max_output_tokens: Option<u64>,
    /// The most tokens the model may use to complete one response.
    pub max_completion_tokens: Option<u64>,
    /// Whether the model accepts images.
    pub supports_images: Option<bool>,
    /// Whether the model supports tool calls.
    pub supports_tools: Option<bool>,
    /// Whether the model may call several tools in one turn.
    pub parallel_tool_calls: Option<bool>,
}

#[with_fallible_options]
#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, JsonSchema, MergeFrom)]
pub struct OpenRouterSettingsContent {
    /// The URL of the OpenRouter API.
    #[schemars(extend("x-label" = "API URL"))]
    pub api_url: Option<String>,
    /// Models to offer for OpenRouter, in addition to the built-in ones.
    pub available_models: Option<Vec<OpenRouterAvailableModel>>,
    /// Extra HTTP headers sent with every OpenRouter request, as a map of header name to value.
    pub custom_headers: Option<HashMap<String, String>>,
}

#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct OpenRouterAvailableModel {
    /// The model's name in the provider's API.
    pub name: String,
    /// The model's name in bongos's UI, such as in the model selector dropdown menu in the agent panel.
    pub display_name: Option<String>,
    /// The model's context window size, in tokens.
    pub max_tokens: u64,
    /// The most tokens the model may produce in one response.
    pub max_output_tokens: Option<u64>,
    /// The most tokens the model may use to complete one response.
    pub max_completion_tokens: Option<u64>,
    /// Whether the model supports tool calls.
    pub supports_tools: Option<bool>,
    /// Whether the model accepts images.
    pub supports_images: Option<bool>,
    pub mode: Option<ModelMode>,
    /// Which OpenRouter providers may serve requests to the model.
    pub provider: Option<OpenRouterProvider>,
}

#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct OpenRouterProvider {
    /// Provider names to try first, in order.
    order: Option<Vec<String>>,
    /// Whether OpenRouter may fall back to other providers when the preferred ones fail.
    ///
    /// Default: true
    #[serde(default = "default_true")]
    allow_fallbacks: bool,
    /// Whether to use only providers that support every parameter in the request.
    ///
    /// Default: false
    #[serde(default)]
    require_parameters: bool,
    /// Whether providers may collect data from your requests.
    ///
    /// Default: allow
    #[serde(default)]
    data_collection: DataCollection,
    /// Providers to use exclusively.
    only: Option<Vec<String>>,
    /// Providers never to use.
    ignore: Option<Vec<String>>,
    /// Quantization levels providers may serve the model at, for example `fp8`.
    quantizations: Option<Vec<String>>,
    /// How to rank providers when several can serve a request.
    #[schemars(extend("enum" = ["price", "throughput", "latency"]))]
    sort: Option<String>,
}

#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
#[serde(rename_all = "lowercase")]
pub enum DataCollection {
    #[default]
    Allow,
    Disallow,
}

fn default_true() -> bool {
    true
}

/// Configuration for caching language model messages.
#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct LanguageModelCacheConfiguration {
    /// The most cache breakpoints placed in one request.
    #[schemars(range(min = 0, max = 4))]
    pub max_cache_anchors: usize,
    /// Whether to cache speculatively, ahead of the next request.
    pub should_speculate: bool,
    /// The fewest tokens a request needs before it is cached.
    pub min_total_token: u64,
}

pub use language_model_core::ModelMode;

impl MergeFrom for ModelMode {
    fn merge_from(&mut self, other: &Self) {
        *self = *other;
    }
}
