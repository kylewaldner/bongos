mod action;
mod agent;
mod editor;
mod extension;
mod fallible_options;
mod language;
mod language_model;
mod legacy;
pub mod merge_from;
mod project;
mod serde_helper;
mod terminal;
mod theme;
mod title_bar;
pub mod ui_meta;
mod workspace;

pub use action::{ActionName, ActionWithArguments, CommandAliasTarget};
pub use agent::*;
pub use editor::*;
pub use extension::*;
pub use fallible_options::*;
pub use language::*;
pub use language_model::*;
pub use legacy::{fold_legacy_keys, fold_legacy_user_keys};
pub use merge_from::MergeFrom as MergeFromTrait;
pub use project::*;
use serde::de::DeserializeOwned;
pub use serde_helper::{
    serialize_f32_with_two_decimal_places, serialize_optional_f32_with_two_decimal_places,
};
use settings_json::parse_json_with_comments;
pub use terminal::*;
pub use theme::*;
pub use title_bar::*;
pub use workspace::*;

use collections::{HashMap, IndexMap};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use settings_macros::{MergeFrom, with_fallible_options};

/// Defines a settings override struct where each field is
/// `Option<Box<SettingsContent>>`, along with:
/// - `OVERRIDE_KEYS`: a `&[&str]` of the field names (the JSON keys)
/// - `get_by_key(&self, key) -> Option<&SettingsContent>`: accessor by key
///
/// The field list is the single source of truth for the override key strings.
macro_rules! settings_overrides {
    (
        $(#[$attr:meta])*
        pub struct $name:ident { $($field:ident),* $(,)? }
    ) => {
        $(#[$attr])*
        pub struct $name {
            // Each override repeats every setting, so the settings editor would show each one
            // eight times; it is edited in the settings file.
            $(
                #[schemars(extend("x-hidden" = "Each release channel and platform override repeats every setting; edit the overrides in the settings file."))]
                pub $field: Option<Box<SettingsContent>>,
            )*
        }

        impl $name {
            /// The JSON override keys, derived from the field names on this struct.
            pub const OVERRIDE_KEYS: &[&str] = &[$(stringify!($field)),*];

            /// Look up an override by its JSON key name.
            pub fn get_by_key(&self, key: &str) -> Option<&SettingsContent> {
                match key {
                    $(stringify!($field) => self.$field.as_deref(),)*
                    _ => None,
                }
            }
        }
    }
}
use std::collections::BTreeSet;
use std::hash::Hash;
use std::sync::Arc;
pub use util::serde::default_true;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseStatus {
    /// Settings were parsed successfully
    Success,
    /// Settings file was not changed, so no parsing was performed
    Unchanged,
    /// Settings failed to parse
    Failed { error: String },
}

/// Determines when the mouse cursor should be hidden in response to keyboard
/// input.
///
/// Default: on_typing_and_action
#[derive(
    Copy,
    Clone,
    Debug,
    Default,
    Serialize,
    Deserialize,
    PartialEq,
    Eq,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum HideMouseMode {
    /// Never hide the mouse cursor
    Never,
    /// Hide only when typing
    OnTyping,
    /// Hide on typing and on key bindings that resolve to an action
    #[default]
    OnTypingAndAction,
}

#[with_fallible_options]
#[derive(Debug, PartialEq, Default, Clone, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct SettingsContent {
    #[serde(flatten)]
    pub project: ProjectSettingsContent,

    #[serde(flatten)]
    pub theme: Box<ThemeSettingsContent>,

    #[serde(flatten)]
    pub extension: ExtensionSettingsContent,

    #[serde(flatten)]
    pub workspace: WorkspaceSettingsContent,

    #[serde(flatten)]
    pub editor: EditorSettingsContent,

    /// Settings related to the file finder.
    pub file_finder: Option<FileFinderSettingsContent>,

    pub git_panel: Option<GitPanelSettingsContent>,

    pub tabs: Option<ItemSettingsContent>,
    pub tab_bar: Option<TabBarSettingsContent>,
    pub status_bar: Option<StatusBarSettingsContent>,

    pub preview_tabs: Option<PreviewTabsSettingsContent>,

    pub agent: Option<AgentSettingsContent>,
    /// The agent servers of the removed agent. Nothing reads them.
    #[schemars(extend("x-hidden" = "Zed's agent was removed; this key is ignored."))]
    pub agent_servers: Option<serde_json::Value>,

    /// Configuration of audio in bongos.
    pub audio: Option<AudioSettingsContent>,

    /// This base keymap settings adjusts the default keybindings in bongos to be similar
    /// to other common code editors. By default, bongos uses the Emacs keymap; the "VSCode"
    /// setting gives a keymap that closely follows VSCode's, with minor adjustments.
    ///
    /// Default: Emacs
    #[schemars(extend("x-section" = "General"))]
    pub base_keymap: Option<BaseKeymapContent>,

    /// Settings of the Emacs mode.
    pub emacs: Option<EmacsSettingsContent>,

    pub debugger: Option<DebuggerSettingsContent>,

    /// Configuration for Diagnostics-related features.
    pub diagnostics: Option<DiagnosticsSettingsContent>,

    /// Configuration for Git-related features
    pub git: Option<GitSettings>,

    /// Common language server settings.
    pub global_lsp_settings: Option<GlobalLspSettingsContent>,

    /// The settings for the image viewer.
    pub image_viewer: Option<ImageViewerSettingsContent>,

    /// The settings for the markdown preview.
    pub markdown_preview: Option<MarkdownPreviewSettingsContent>,

    /// Settings for the markdown editor: the live view of markdown buffers.
    pub markdown: Option<MarkdownSettingsContent>,

    /// Whether or not to enable Helix mode.
    ///
    /// Default: false
    pub helix_mode: Option<bool>,

    /// Determines when the mouse cursor should be hidden in response to
    /// keyboard input. Applies globally across all input surfaces (editors,
    /// terminals, palettes, etc.).
    ///
    /// Default: on_typing_and_action
    pub hide_mouse: Option<HideMouseMode>,

    /// Settings specific to journaling.
    #[schemars(extend("x-hidden" = "Nothing in bongos reads the journal settings, so changing them has no effect."))]
    pub journal: Option<JournalSettingsContent>,

    /// A map of log scopes to the desired log level.
    /// Useful for filtering out noisy logs or enabling more verbose logging.
    ///
    /// Example: {"log": {"client": "warn"}}
    pub log: Option<HashMap<String, String>>,

    /// How the selection count reads in the status bar: `short` ("2 s, 15 l, 32 c") or `long`
    /// ("2 selections, 15 lines, 32 characters").
    ///
    /// Default: long
    pub line_indicator_format: Option<LineIndicatorFormat>,

    pub language_models: Option<AllLanguageModelSettingsContent>,

    pub outline_panel: Option<OutlinePanelSettingsContent>,

    pub project_panel: Option<ProjectPanelSettingsContent>,

    /// The message editor settings of the removed agent. Nothing reads them.
    #[schemars(extend("x-hidden" = "Zed's agent was removed; this key is ignored."))]
    pub message_editor: Option<serde_json::Value>,

    /// Configuration for Node-related features
    pub node: Option<NodeBinarySettings>,

    /// The proxy that bongos uses for its network requests, such as `socks5h://localhost:10808`
    /// or `http://127.0.0.1:10809`. Leave it empty to use the proxy of the system's environment
    /// variables.
    ///
    /// Default: ""
    pub proxy: Option<String>,

    /// The URL used as the key for credential storage.
    ///
    /// When set, credentials are stored under this URL instead of the server URL.
    /// This allows running multiple bongos instances side by side without them
    /// overwriting each other's keychain entries.
    pub credentials_url: Option<String>,

    /// Configuration for session-related features
    pub session: Option<SessionSettingsContent>,

    /// Configuration of the terminal in bongos.
    pub terminal: Option<TerminalSettingsContent>,

    pub title_bar: Option<TitleBarSettingsContent>,

    /// Whether or not to enable Vim mode.
    ///
    /// Default: false
    pub vim_mode: Option<bool>,

    /// Settings for the which-key popup.
    pub which_key: Option<WhichKeySettingsContent>,

    /// Settings for the minibuffer: the strip at the bottom of the window that hosts prompts.
    pub minibuffer: Option<MinibufferSettingsContent>,

    /// Settings for the navigation pickers: the buffer switcher, go to file and the lines picker.
    pub navigation: Option<NavigationSettingsContent>,
    /// Settings for project search.
    pub project_search: Option<ProjectSearchSettingsContent>,
    /// Settings for the undo tree: a view of a buffer's undo history as a tree.
    pub undo_tree: Option<UndoTreeSettingsContent>,
    /// Settings for scratch buffers: buffers that belong to no file.
    pub scratch_buffers: Option<ScratchBuffersSettingsContent>,
    /// Settings for the buffer list: every buffer kept alive whether or not a pane shows it.
    pub buffers: Option<BuffersSettingsContent>,

    /// Settings for the Work view: projects and tasks kept as files under `~/.bongos`.
    pub work: Option<WorkSettingsContent>,

    /// Settings for the inbox: items that agents and tools deliver as files under
    /// `~/.bongos/inbox`.
    pub inbox: Option<InboxSettingsContent>,

    /// Settings for project repositories: a project's definitions kept in a git repository.
    pub project_repository: Option<ProjectRepositorySettingsContent>,

    /// Settings for project authority: who may write a project's state, and how a refused
    /// write is retried.
    pub project_authority: Option<ProjectAuthoritySettingsContent>,

    /// Settings for the active runners chart: the runs of lanes and hosted jobs over time.
    pub runners: Option<RunnersSettingsContent>,

    /// Settings for GitHub-hosted lanes: lanes that run as workflow jobs on GitHub.
    pub github_lanes: Option<GithubLanesSettingsContent>,

    /// Settings for chat sessions: agent CLIs run in terminals and recorded under a task's
    /// `chats/` directory.
    pub chats: Option<ChatsSettingsContent>,

    /// Settings for the prompts editor: the major mode of `prompts.txt` files.
    pub prompts: Option<PromptsSettingsContent>,

    /// Settings for the task builder: proposals that lay out a task tree.
    pub task_builder: Option<TaskBuilderSettingsContent>,

    /// Settings for the Linear sync of tasks.
    pub linear: Option<LinearSettingsContent>,

    /// Settings for the Slack integration.
    pub slack: Option<SlackSettingsContent>,

    /// Settings for the Notion sync of documents.
    pub notion: Option<NotionSettingsContent>,
    /// Settings for workflows: runs of node graphs on a task.
    pub workflows: Option<WorkflowsSettingsContent>,

    /// Settings for lanes: background workflow runs hosted by a headless engine process.
    pub lanes: Option<LanesSettingsContent>,

    /// Settings for desktop notifications: what bongos shows outside its window.
    pub notifications: Option<NotificationsSettingsContent>,

    /// Settings for task groups that own one branch for their children.
    pub task_groups: Option<TaskGroupsSettingsContent>,

    /// Settings for the long-lived server: one bongos instance that outlives its windows.
    pub server: Option<ServerSettingsContent>,

    /// Settings for scratch notes: quick notes kept outside any project.
    pub scratch: Option<ScratchSettingsContent>,

    /// Settings for task notes: notes attached to tasks and projects.
    pub notes: Option<NotesSettingsContent>,

    /// Settings for the IDE MCP server: lets agent sessions call back into the IDE.
    #[schemars(extend("x-section" = "MCP"))]
    pub mcp: Option<McpSettingsContent>,

    /// Settings for graph edits: workflow steps that change the task graph.
    pub graph_edits: Option<GraphEditsSettingsContent>,

    /// Settings for pools: named limits on how much work runs at once.
    pub pools: Option<PoolsSettingsContent>,

    /// Settings for queues: lists of work items that lanes and triggers take from.
    pub queues: Option<QueuesSettingsContent>,

    /// Settings for triggers: workflows started by a timer or an event.
    pub triggers: Option<TriggersSettingsContent>,

    /// Settings for the lane job hooks: scripts run around a lane's jobs.
    pub hooks: Option<HooksSettingsContent>,

    /// Settings for project profiles: the per-machine values of a project (drives, locations,
    /// lane sizes, timers, variables) kept in a profile of the project.
    pub project_profile: Option<ProjectProfileSettingsContent>,

    /// Settings for the check of a project's definitions when the project opens.
    pub project_check: Option<ProjectCheckSettingsContent>,

    /// Settings for unattended runs: runs that wait out usage limits and environment problems
    /// and carry on without a person.
    pub unattended_runs: Option<UnattendedRunsSettingsContent>,

    /// Settings for supervision: healing a failed run, watching the lanes and rolling out an
    /// update.
    pub supervision: Option<SupervisionSettingsContent>,

    /// Settings for the wait graph: what every waiting thing is waiting on.
    pub wait_graph: Option<WaitGraphSettingsContent>,

    /// Settings for task checks: scripts and commands that must pass before a task is done.
    pub task_checks: Option<TaskChecksSettingsContent>,

    /// Settings for Review mode: reviewing a pull request in the editor.
    pub review: Option<ReviewSettingsContent>,

    /// Settings for diagrams: the box-and-edge picture of a codebase.
    pub diagram: Option<DiagramSettingsContent>,

    /// Settings for confining jobs (agent steps and task checks) to their job tree.
    pub confinement: Option<ConfinementSettingsContent>,

    /// Settings for first-run setup: the screen that asks for a keymap, a prompt style and
    /// repositories on the first start.
    pub setup: Option<SetupSettingsContent>,

    /// Settings for the settings editor: the screen that lists every setting and edits the
    /// settings file.
    pub settings_editor: Option<SettingsEditorSettingsContent>,

    /// Settings for the shell environment: whether bongos takes the PATH and environment of
    /// your login shell, and the folders put on PATH ahead of it.
    #[schemars(extend("x-section" = "General"))]
    pub shell_environment: Option<ShellEnvironmentSettingsContent>,

    /// Settings for signed, verifiable person approvals of changes.
    #[schemars(extend("x-hidden" = "Signed approvals are always enforced, so the only setting here is removed and ignored."))]
    pub approval_integrity: Option<ApprovalIntegritySettingsContent>,

    /// Settings related to Vim mode in bongos.
    pub vim: Option<VimSettingsContent>,

    /// Number of lines to search for modelines at the beginning and end of files.
    /// Modelines contain editor directives (e.g., vim/emacs settings) that configure
    /// the editor behavior for specific files.
    ///
    /// Default: 5
    pub modeline_lines: Option<usize>,

    /// Local overrides for feature flags, keyed by flag name.
    pub feature_flags: Option<FeatureFlagsMap>,

    /// Settings for developer-oriented instrumentation tools (profilers,
    /// tracers, etc.) that can be toggled at runtime.
    pub instrumentation: Option<InstrumentationSettingsContent>,
}

/// Configuration for developer-oriented instrumentation tools that collect
/// diagnostic data about a running bongos instance.
#[with_fallible_options]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct InstrumentationSettingsContent {
    /// Configuration for the performance profiler, accessed via the
    /// `bongos: open performance profiler` action.
    pub performance_profiler: Option<PerformanceProfilerSettingsContent>,
}

/// Configuration for the performance profiler which collects timing data
/// for foreground and background executor tasks.
#[with_fallible_options]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct PerformanceProfilerSettingsContent {
    /// Whether to collect timing data for foreground and background executor
    /// tasks. Enabling this may lead to increased memory usage, hence it's
    /// disabled by default for regular builds.
    ///
    /// Default: false
    pub enabled: Option<bool>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, MergeFrom)]
#[serde(transparent)]
pub struct FeatureFlagsMap(pub HashMap<String, String>);

// A manual `JsonSchema` impl keeps this type's schema registered under a
// unique name. The derived impl on a `#[serde(transparent)]` newtype around
// `HashMap<String, String>` would inline to the map's own schema name (`Map_of_string`),
// which is shared with every other `HashMap<String, String>` setting field in
// `SettingsContent`. A named placeholder lets `json_schema_store` find and
// replace just this field's schema at runtime without clobbering the others.
impl JsonSchema for FeatureFlagsMap {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "FeatureFlagsMap".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "object",
            "additionalProperties": { "type": "string" }
        })
    }
}

impl std::ops::Deref for FeatureFlagsMap {
    type Target = HashMap<String, String>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for FeatureFlagsMap {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl SettingsContent {
    pub fn languages_mut(&mut self) -> &mut HashMap<String, LanguageSettingsContent> {
        &mut self.project.all_languages.languages.0
    }
}

// These impls are there to optimize builds by avoiding monomorphization downstream. Yes, they're repetitive, but using default impls
// break the optimization, for whatever reason.
pub trait RootUserSettings: Sized + DeserializeOwned {
    fn parse_json(json: &str) -> (Option<Self>, ParseStatus);
    fn parse_json_with_comments(json: &str) -> anyhow::Result<Self>;
    /// Folds replaced keys into the keys that replace them (see [`fold_legacy_keys`]).
    fn fold_legacy_keys(&mut self);
}

impl RootUserSettings for SettingsContent {
    fn parse_json(json: &str) -> (Option<Self>, ParseStatus) {
        fallible_options::parse_json(json)
    }
    fn parse_json_with_comments(json: &str) -> anyhow::Result<Self> {
        parse_json_with_comments(json)
    }
    fn fold_legacy_keys(&mut self) {
        fold_legacy_keys(self)
    }
}
// Explicit opt-in instead of blanket impl to avoid monomorphizing downstream. Just a hunch though.
impl RootUserSettings for Option<SettingsContent> {
    fn parse_json(json: &str) -> (Option<Self>, ParseStatus) {
        fallible_options::parse_json(json)
    }
    fn parse_json_with_comments(json: &str) -> anyhow::Result<Self> {
        parse_json_with_comments(json)
    }
    fn fold_legacy_keys(&mut self) {
        if let Some(content) = self {
            fold_legacy_keys(content)
        }
    }
}
impl RootUserSettings for UserSettingsContent {
    fn parse_json(json: &str) -> (Option<Self>, ParseStatus) {
        fallible_options::parse_json(json)
    }
    fn parse_json_with_comments(json: &str) -> anyhow::Result<Self> {
        parse_json_with_comments(json)
    }
    fn fold_legacy_keys(&mut self) {
        fold_legacy_user_keys(self)
    }
}

settings_overrides! {
    #[with_fallible_options]
    #[derive(Debug, Default, PartialEq, Clone, Serialize, Deserialize, JsonSchema, MergeFrom)]
    pub struct ReleaseChannelOverrides { dev, nightly, preview, stable }
}

settings_overrides! {
    #[with_fallible_options]
    #[derive(Debug, Default, PartialEq, Clone, Serialize, Deserialize, JsonSchema, MergeFrom)]
    pub struct PlatformOverrides { macos, linux, windows }
}

/// Determines what settings a profile starts from before applying its overrides.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, MergeFrom,
)]
#[serde(rename_all = "snake_case")]
pub enum ProfileBase {
    /// Apply profile settings on top of the user's current settings.
    #[default]
    User,
    /// Apply profile settings on top of bongos's default settings, ignoring user customizations.
    Default,
}

/// A named settings profile that can temporarily override settings.
#[with_fallible_options]
#[derive(Debug, Default, PartialEq, Clone, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct SettingsProfile {
    /// What base settings to start from before applying this profile's overrides.
    ///
    /// - `user`: Apply on top of user's settings (default)
    /// - `default`: Apply on top of bongos's default settings, ignoring user customizations
    #[serde(default)]
    pub base: ProfileBase,

    /// The settings overrides for this profile.
    #[serde(default)]
    pub settings: Box<SettingsContent>,
}

#[with_fallible_options]
#[derive(Debug, Default, PartialEq, Clone, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct UserSettingsContent {
    #[serde(flatten)]
    pub content: Box<SettingsContent>,

    #[serde(flatten)]
    pub release_channel_overrides: ReleaseChannelOverrides,

    #[serde(flatten)]
    pub platform_overrides: PlatformOverrides,

    /// Named settings profiles. A profile overrides settings while it is switched on.
    #[serde(default)]
    pub profiles: IndexMap<String, SettingsProfile>,
}

pub struct ExtensionsSettingsContent {
    pub all_languages: AllLanguageSettingsContent,
}

/// Base key bindings scheme. Base keymaps can be overridden with user keymaps.
///
/// The JetBrains, Atom, SublimeText, TextMate and Cursor values are retired: they
/// still deserialize (so a stored value never breaks settings) and fall back to
/// Emacs, but they are not offered in the settings UI or the JSON schema.
///
/// Default: Emacs
#[derive(Copy, Clone, Debug, Serialize, Deserialize, MergeFrom, PartialEq, Eq, Default)]
pub enum BaseKeymapContent {
    #[serde(alias = "vscode")]
    VSCode,
    #[serde(alias = "vim")]
    Vim,
    #[doc(hidden)]
    JetBrains,
    #[doc(hidden)]
    SublimeText,
    #[doc(hidden)]
    Atom,
    #[doc(hidden)]
    TextMate,
    #[default]
    #[serde(alias = "emacs")]
    Emacs,
    #[doc(hidden)]
    Cursor,
    #[serde(alias = "none")]
    None,
}

impl BaseKeymapContent {
    /// Whether this value names a keymap that no longer exists.
    pub fn is_retired(self) -> bool {
        matches!(
            self,
            Self::JetBrains | Self::SublimeText | Self::Atom | Self::TextMate | Self::Cursor
        )
    }
}

impl strum::VariantArray for BaseKeymapContent {
    const VARIANTS: &'static [Self] = &[Self::Emacs, Self::Vim, Self::VSCode, Self::None];
}

impl strum::VariantNames for BaseKeymapContent {
    const VARIANTS: &'static [&'static str] = &["Emacs", "Vim", "VSCode", "None"];
}

impl JsonSchema for BaseKeymapContent {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "BaseKeymapContent".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "description": "Base key bindings scheme. Base keymaps can be overridden with user keymaps.\n\nDefault: Emacs",
            "type": "string",
            "enum": [
                "Emacs", "Vim", "VSCode", "None", "emacs", "vim", "vscode", "none"
            ]
        })
    }
}

/// Configuration of audio in bongos.
#[with_fallible_options]
#[derive(Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug)]
pub struct AudioSettingsContent {
    /// Select specific output audio device.
    #[serde(rename = "experimental.output_audio_device")]
    pub output_audio_device: Option<AudioOutputDeviceName>,
}

#[derive(Clone, Default, Debug, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq, Eq)]
#[serde(transparent)]
pub struct AudioOutputDeviceName(pub Option<String>);

impl AsRef<Option<String>> for AudioOutputDeviceName {
    fn as_ref(&self) -> &Option<String> {
        &self.0
    }
}

impl From<Option<String>> for AudioOutputDeviceName {
    fn from(value: Option<String>) -> Self {
        Self(value)
    }
}

#[with_fallible_options]
#[derive(Default, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Clone, MergeFrom)]
pub struct DebuggerSettingsContent {
    /// Determines the stepping granularity.
    ///
    /// Default: line
    pub stepping_granularity: Option<SteppingGranularity>,
    /// Whether the breakpoints should be reused across bongos sessions.
    ///
    /// Default: true
    pub save_breakpoints: Option<bool>,
    /// Time in milliseconds until timeout error when connecting to a TCP debug adapter
    ///
    /// The timeout is in milliseconds.
    ///
    /// Default: 2000
    pub timeout: Option<u64>,
    /// Whether to log messages between active debug adapters and bongos
    ///
    /// Default: true
    pub log_dap_communications: Option<bool>,
    /// Whether to format dap messages in when adding them to debug adapter logger
    ///
    /// Default: true
    pub format_dap_log_messages: Option<bool>,
}

/// The granularity of one 'step' in the stepping requests `next`, `stepIn`, `stepOut`, and `stepBack`.
#[derive(
    PartialEq,
    Eq,
    Debug,
    Hash,
    Clone,
    Copy,
    Deserialize,
    Serialize,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum SteppingGranularity {
    /// The step should allow the program to run until the current statement has finished executing.
    /// The meaning of a statement is determined by the adapter and it may be considered equivalent to a line.
    /// For example 'for(int i = 0; i < 10; i++)' could be considered to have 3 statements 'int i = 0', 'i < 10', and 'i++'.
    Statement,
    /// The step should allow the program to run until the current source line has executed.
    Line,
    /// The step should allow one instruction to execute (e.g. one x86 instruction).
    Instruction,
}

#[with_fallible_options]
#[derive(Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug)]
pub struct GitPanelSettingsContent {
    /// Default width of the panel in pixels.
    ///
    /// Default: 360
    #[serde(serialize_with = "crate::serialize_optional_f32_with_two_decimal_places")]
    pub default_width: Option<f32>,
    /// How entry statuses are displayed.
    ///
    /// Default: icon
    pub status_style: Option<StatusStyle>,

    /// Whether to show file icons in the git panel.
    ///
    /// Default: false
    pub file_icons: Option<bool>,

    /// Whether to show folder icons or chevrons for directories in the git panel.
    ///
    /// Default: true
    pub folder_icons: Option<bool>,

    /// How and when the scrollbar should be displayed.
    ///
    /// Default: inherits editor scrollbar settings
    pub scrollbar: Option<ScrollbarSettings>,

    /// What the default branch name should be when
    /// `init.defaultBranch` is not set in git
    ///
    /// Default: main
    pub fallback_branch_name: Option<String>,

    /// How to sort entries in the git panel.
    ///
    /// Default: path
    pub sort_by: Option<GitPanelSortBy>,

    /// How to group entries in the git panel.
    ///
    /// Default: status
    pub group_by: Option<GitPanelGroupBy>,

    /// Whether to collapse untracked files in the diff panel.
    ///
    /// Default: false
    pub collapse_untracked_diff: Option<bool>,

    /// Whether to show entries with tree or flat view in the panel
    ///
    /// Default: false
    pub tree_view: Option<bool>,

    /// Whether to show the addition/deletion change count next to each file in the Git panel.
    ///
    /// Default: true
    pub diff_stats: Option<bool>,

    /// Whether to show a badge on the git panel icon with the count of uncommitted changes.
    ///
    /// Default: false
    pub show_count_badge: Option<bool>,

    /// Whether the git panel should open on startup.
    ///
    /// Default: false
    pub starts_open: Option<bool>,

    /// Maximum length of the commit message title before a warning is shown.
    /// Set to 0 to disable.
    ///
    /// Default: 0
    pub commit_title_max_length: Option<usize>,

    /// Default action when clicking a changed file in the Git panel.
    ///
    /// Default: project_diff
    pub entry_primary_click_action: Option<GitPanelClickBehavior>,
}

#[derive(
    Default,
    Copy,
    Clone,
    Debug,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    PartialEq,
    Eq,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum GitPanelClickBehavior {
    /// Open the project diff, showing all changed files.
    #[default]
    ProjectDiff,
    /// Open a single-file diff view.
    FileDiff,
    /// Open the file in the editor without a diff view.
    ViewFile,
}

#[derive(
    Copy,
    Clone,
    Debug,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    PartialEq,
    Eq,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum GitPanelSortBy {
    #[default]
    Path,
    Name,
}

#[derive(
    Copy,
    Clone,
    Debug,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    PartialEq,
    Eq,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum GitPanelGroupBy {
    None,
    #[default]
    Status,
}

#[derive(
    Default,
    Copy,
    Clone,
    Debug,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    PartialEq,
    Eq,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum StatusStyle {
    #[default]
    Icon,
    LabelColor,
}

#[with_fallible_options]
#[derive(
    Copy, Clone, Default, Debug, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq, Eq,
)]
pub struct ScrollbarSettings {
    /// When to show the scrollbar. Leave it unset to inherit the editor scrollbar settings.
    ///
    /// Default: null
    pub show: Option<ShowScrollbar>,
}

#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct FileFinderSettingsContent {
    /// Whether to show file icons in the file finder.
    ///
    /// Default: true
    pub file_icons: Option<bool>,
    /// Determines how much space the file finder can take up in relation to the available window width.
    ///
    /// Default: small
    pub modal_max_width: Option<FileFinderWidthContent>,
    /// Determines whether the file finder should skip focus for the active file in search results.
    ///
    /// Default: true
    pub skip_focus_for_active_in_search: Option<bool>,
    /// Whether to use gitignored files when searching.
    /// Only the file bongos had indexed will be used, not necessary all the gitignored files.
    ///
    /// Default: Smart
    pub include_ignored: Option<IncludeIgnoredContent>,
    /// Inert in bongos, which has no channels.
    ///
    /// Default: false
    pub include_channels: Option<bool>,
}

#[derive(
    Debug,
    PartialEq,
    Eq,
    Clone,
    Copy,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum IncludeIgnoredContent {
    /// Use all gitignored files
    All,
    /// Use only the files bongos had indexed
    Indexed,
    /// Be smart and search for ignored when called from a gitignored worktree
    #[default]
    Smart,
}

#[derive(
    Debug,
    PartialEq,
    Eq,
    Clone,
    Copy,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "lowercase")]
pub enum FileFinderWidthContent {
    #[default]
    Small,
    Medium,
    Large,
    XLarge,
    Full,
}

#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Debug, JsonSchema, MergeFrom)]
pub struct VimSettingsContent {
    /// The mode that Vim mode starts in.
    ///
    /// Default: normal
    pub default_mode: Option<ModeContent>,
    /// Whether line numbers are relative in normal and visual mode and absolute in insert mode.
    ///
    /// Default: false
    pub toggle_relative_line_numbers: Option<bool>,
    pub use_system_clipboard: Option<UseSystemClipboard>,
    /// Whether `f` and `t` ignore case unless the typed character is upper case.
    ///
    /// Default: false
    pub use_smartcase_find: Option<bool>,
    /// Whether `/` and `?` search with regular expressions.
    ///
    /// Default: true
    pub use_regex_search: Option<bool>,
    /// When enabled, the `:substitute` command replaces all matches in a line
    /// by default. The 'g' flag then toggles this behavior.,
    pub gdefault: Option<bool>,
    /// Digraphs to add to the built-in ones, as a map of the two typed characters to the
    /// character they produce.
    ///
    /// Default: {}
    pub custom_digraphs: Option<HashMap<String, Arc<str>>>,
    /// How long the yanked text stays highlighted, in milliseconds. Zero turns the highlight off.
    ///
    /// Default: 200
    pub highlight_on_yank_duration: Option<u64>,
    pub cursor_shape: Option<CursorShapeSettings>,
    /// When enabled, edit predictions are shown in Vim normal mode.
    /// By default, edit predictions are only shown in insert and replace modes.
    pub show_edit_predictions_in_normal_mode: Option<bool>,
}

#[derive(
    Copy,
    Clone,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    PartialEq,
    Debug,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum ModeContent {
    #[default]
    Normal,
    Insert,
}

/// Controls when to use system clipboard.
#[derive(
    Copy,
    Clone,
    Debug,
    Serialize,
    Deserialize,
    PartialEq,
    Eq,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum UseSystemClipboard {
    /// Don't use system clipboard.
    Never,
    /// Use system clipboard.
    Always,
    /// Use system clipboard for yank operations.
    OnYank,
}

/// Cursor shape configuration for insert mode in Vim.
#[derive(
    Copy,
    Clone,
    Debug,
    Serialize,
    Deserialize,
    PartialEq,
    Eq,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum VimInsertModeCursorShape {
    /// Inherit cursor shape from the editor's base cursor_shape setting.
    Inherit,
    /// Vertical bar cursor.
    Bar,
    /// Block cursor that surrounds the character.
    Block,
    /// Underline cursor.
    Underline,
    /// Hollow box cursor.
    Hollow,
}

/// The settings for cursor shape.
#[with_fallible_options]
#[derive(
    Copy, Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, JsonSchema, MergeFrom,
)]
pub struct CursorShapeSettings {
    /// Cursor shape for the normal mode.
    ///
    /// Default: block
    pub normal: Option<CursorShape>,
    /// Cursor shape for the replace mode.
    ///
    /// Default: underline
    pub replace: Option<CursorShape>,
    /// Cursor shape for the visual mode.
    ///
    /// Default: block
    pub visual: Option<CursorShape>,
    /// Cursor shape for the insert mode.
    ///
    /// The default value follows the primary cursor_shape.
    pub insert: Option<VimInsertModeCursorShape>,
}

/// Settings specific to journaling
#[with_fallible_options]
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq)]
pub struct JournalSettingsContent {
    /// The path of the directory where journal entries are stored.
    ///
    /// Default: `~`
    pub path: Option<String>,
    /// What format to display the hours in.
    ///
    /// Default: hour12
    pub hour_format: Option<HourFormat>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum HourFormat {
    #[default]
    Hour12,
    Hour24,
}

#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct OutlinePanelSettingsContent {
    /// Customize default width (in pixels) taken by outline panel
    ///
    /// Default: 300
    #[serde(serialize_with = "crate::serialize_optional_f32_with_two_decimal_places")]
    pub default_width: Option<f32>,
    /// Whether to show file icons in the outline panel.
    ///
    /// Default: true
    pub file_icons: Option<bool>,
    /// Whether to show folder icons or chevrons for directories in the outline panel.
    ///
    /// Default: true
    pub folder_icons: Option<bool>,
    /// Whether to show the git status in the outline panel.
    ///
    /// Default: true
    pub git_status: Option<bool>,
    /// Amount of indentation (in pixels) for nested items.
    ///
    /// Default: 20
    #[serde(serialize_with = "crate::serialize_optional_f32_with_two_decimal_places")]
    pub indent_size: Option<f32>,
    /// Whether to reveal it in the outline panel automatically,
    /// when a corresponding project entry becomes active.
    /// Gitignored entries are never auto revealed.
    ///
    /// Default: true
    pub auto_reveal_entries: Option<bool>,
    /// Whether to fold directories automatically
    /// when directory has only one directory inside.
    ///
    /// Default: true
    pub auto_fold_dirs: Option<bool>,
    /// Settings related to indent guides in the outline panel.
    pub indent_guides: Option<IndentGuidesSettingsContent>,
    /// Scrollbar-related settings
    pub scrollbar: Option<ScrollbarSettingsContent>,
    /// Default depth to expand outline items in the current file.
    /// The default depth to which outline entries are expanded on reveal.
    /// - Set to 0 to collapse all items that have children
    /// - Set to 1 or higher to collapse items at that depth or deeper
    ///
    /// Default: 100
    pub expand_outlines_with_depth: Option<usize>,
}

#[derive(
    Copy,
    Clone,
    Debug,
    PartialEq,
    Eq,
    Deserialize,
    Serialize,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum ShowIndentGuides {
    Always,
    Never,
}

#[with_fallible_options]
#[derive(
    Copy, Clone, Debug, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq, Eq, Default,
)]
pub struct IndentGuidesSettingsContent {
    /// When to show the scrollbar in the outline panel.
    pub show: Option<ShowIndentGuides>,
}

#[derive(Clone, Copy, Default, PartialEq, Debug, JsonSchema, MergeFrom, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LineIndicatorFormat {
    Short,
    #[default]
    Long,
}

/// The settings for the markdown preview.
#[with_fallible_options]
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, MergeFrom, Default, PartialEq)]
pub struct MarkdownPreviewSettingsContent {
    /// Whether to limit the width of the rendered markdown content. When
    /// enabled, content is constrained to `max_width` and centered
    /// horizontally within the preview pane, for optimal readability.
    ///
    /// Default: true
    pub limit_content_width: Option<bool>,
    /// The maximum width, in pixels, of the rendered markdown content when
    /// `limit_content_width` is enabled.
    ///
    /// Default: 800
    pub max_width: Option<f32>,
}

/// The settings for the image viewer.
#[with_fallible_options]
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, MergeFrom, Default, PartialEq)]
pub struct ImageViewerSettingsContent {
    /// The unit to use for displaying image file sizes.
    ///
    /// Default: "binary"
    pub unit: Option<ImageFileSizeUnit>,
}

#[with_fallible_options]
#[derive(
    Clone,
    Copy,
    Debug,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    Default,
    PartialEq,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum ImageFileSizeUnit {
    /// Displays file size in binary units (e.g., KiB, MiB).
    #[default]
    Binary,
    /// Displays file size in decimal units (e.g., KB, MB).
    Decimal,
}

#[with_fallible_options]
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, JsonSchema, MergeFrom)]
pub struct SshConnection {
    pub host: String,
    pub username: Option<String>,
    pub port: Option<u16>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub projects: collections::BTreeSet<RemoteProject>,
    /// Name to use for this server in UI.
    pub nickname: Option<String>,
    // By default bongos will download the binary to the host directly.
    // If this is set to true, bongos will download the binary to your local machine,
    // and then upload it over the SSH connection. Useful if your SSH server has
    // limited outbound internet access.
    pub upload_binary_over_ssh: Option<bool>,

    pub port_forwards: Option<Vec<SshPortForwardOption>>,
    /// Timeout in seconds for SSH connection and downloading the remote server binary.
    /// Defaults to 10 seconds if not specified.
    pub connection_timeout: Option<u16>,
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, JsonSchema, MergeFrom, Debug)]
pub struct WslConnection {
    pub distro_name: String,
    pub user: Option<String>,
    #[serde(default)]
    pub projects: BTreeSet<RemoteProject>,
}

#[with_fallible_options]
#[derive(
    Clone, Debug, Default, Serialize, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema,
)]
pub struct RemoteProject {
    pub paths: Vec<String>,
}

#[with_fallible_options]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema, MergeFrom)]
pub struct SshPortForwardOption {
    pub local_host: Option<String>,
    pub local_port: u16,
    pub remote_host: Option<String>,
    pub remote_port: u16,
}

/// Settings for configuring the which-key popup behaviour.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct WhichKeySettingsContent {
    /// Whether to show the which-key popup when holding down key combinations
    ///
    /// Default: false
    pub enabled: Option<bool>,
    /// Delay in milliseconds before showing the which-key popup.
    ///
    /// Default: 1000
    pub delay_ms: Option<u64>,
}

/// Settings for the minibuffer.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct MinibufferSettingsContent {
    /// The prompts that open in the minibuffer at the bottom of the window instead of a centered
    /// modal. Remove a name to bring that prompt back as a centered modal. While the list is
    /// empty there is no minibuffer, nothing is routed to it and its commands are hidden. A name
    /// this version does not know is kept and reported, never dropped.
    ///
    /// Every route name is on unless the settings file says otherwise.
    #[schemars(schema_with = "minibuffer_routes_schema")]
    pub enabled_for: Option<Vec<String>>,
    /// The most candidate rows the minibuffer shows at once.
    ///
    /// Default: 15
    #[schemars(range(min = 1, max = 100))]
    pub max_rows: Option<usize>,
    /// Whether the minibuffer shows the number of matches in front of the prompt.
    ///
    /// Default: true
    pub show_count: Option<bool>,
    /// How long a message stays in the echo area, in milliseconds. Errors stay until the next
    /// keystroke.
    ///
    /// Default: 4000
    pub message_timeout: Option<u64>,
    /// Delay in milliseconds before the minibuffer shows the keys typed so far of a pending key
    /// sequence.
    ///
    /// Default: 500
    pub key_hint_delay: Option<u64>,
    /// Where routed prompts open: `modal` opens pickers in a centered dialog and keeps inline
    /// questions in the strip; `minibuffer` opens every routed prompt in the strip.
    ///
    /// Default: modal
    #[schemars(extend("x-section" = "General"))]
    pub style: Option<MinibufferStyleContent>,
}

/// The schema of `minibuffer.enabled_for`: a list whose items are the known route names.
fn minibuffer_routes_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": ["array", "null"],
        "items": { "type": "string", "enum": crate::ui_meta::MINIBUFFER_ROUTES },
    })
}

/// Where routed prompts open.
#[derive(
    Debug,
    PartialEq,
    Eq,
    Clone,
    Copy,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum MinibufferStyleContent {
    /// Pickers open in a centered dialog; inline questions stay in the strip.
    Modal,
    /// Every routed prompt opens in the strip.
    #[default]
    Minibuffer,
}

/// Settings for project search.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct ProjectSearchSettingsContent {
    /// Where quick project search opens: `modal`, a centered dialog with clickable controls, or
    /// `minibuffer`, the bottom strip prompt. Independent of `minibuffer.style`. Takes effect for
    /// the next search.
    ///
    /// Default: modal
    #[schemars(extend("x-label" = "Quick project search style"))]
    pub quick_style: Option<QuickStyleContent>,
}

/// Where quick project search opens.
#[derive(
    Debug,
    PartialEq,
    Eq,
    Clone,
    Copy,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum QuickStyleContent {
    /// A centered dialog with clickable controls.
    #[default]
    Modal,
    /// The prompt in the bottom strip.
    Minibuffer,
}

/// Settings for the navigation pickers.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct NavigationSettingsContent {
    /// Whether the buffer switcher lists recently closed files after the open buffers.
    ///
    /// Default: true
    pub include_recent_closed: Option<bool>,
    /// The largest file, in bytes, that a picker preview shows.
    ///
    /// Default: 2097152
    pub preview_max_file_size: Option<u64>,
}

/// How edits are grouped into undo states.
#[derive(
    Clone, Copy, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq, Eq,
)]
#[serde(rename_all = "lowercase")]
pub enum UndoGroupingContent {
    /// Group edits the way Emacs does.
    Emacs,
    /// Group edits the way the editor always has.
    #[default]
    Zed,
}

/// Settings for the undo tree.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct UndoTreeSettingsContent {
    /// The most nodes the undo tree keeps. Values below 100 count as 100.
    ///
    /// Default: 10000
    pub node_limit: Option<usize>,
    /// How edits are grouped into undo states: "emacs" or "zed".
    ///
    /// Default: emacs
    pub grouping: Option<UndoGroupingContent>,
}

/// Settings for scratch buffers.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct ScratchBuffersSettingsContent {
    /// Whether scratch buffers are on. While it is off their commands are hidden.
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// The size an appended buffer may reach, in megabytes, before it is trimmed. Values are kept
    /// between 1 and 1024.
    ///
    /// Default: 64
    #[schemars(range(min = 1, max = 1024))]
    pub append_limit_mb: Option<u64>,
    /// A scratch buffer with more characters than this is named in the quit notice.
    ///
    /// Default: 200
    pub quit_notice_chars: Option<usize>,
    /// Whether saving a scratch buffer asks for a name and keeps it as a note.
    ///
    /// Default: true
    pub save_flow: Option<bool>,
}

/// Settings for the buffer list.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct BuffersSettingsContent {
    /// How many hidden buffers may keep a live process. Values are kept between 1 and 64.
    ///
    /// Default: 8
    pub max_hidden_live_processes: Option<usize>,
    /// How many hidden clean file buffers keep their parsed state.
    ///
    /// Default: 32
    pub keep_parsed_hidden_files: Option<usize>,
}

/// Settings for the inbox.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct InboxSettingsContent {
    /// Whether the inbox is on. While it is off, bongos neither creates, reads nor watches
    /// `~/.bongos/inbox`.
    ///
    /// Default: true
    pub enabled: Option<bool>,
}

#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct WorkSettingsContent {
    /// Whether the Work view is on. While it is off, bongos neither reads nor watches
    /// `~/.bongos`.
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// Days without activity after which an open project or one-off fades.
    ///
    /// Default: 1.5
    pub fade_after_days: Option<f64>,
    /// Days without activity after which an open project or one-off is stale.
    ///
    /// Default: 3.0
    pub stale_after_days: Option<f64>,
    /// Default width of the Work window, in pixels.
    ///
    /// Default: 320
    #[schemars(range(min = 100.0, max = 2000.0))]
    pub default_width: Option<f32>,
    /// The repositories tasks can name. A task finds its repository from its own `repository`
    /// field, then its ancestors', then its project's.
    ///
    /// Default: []
    #[schemars(extend("x-section" = "General"))]
    pub repositories: Option<Vec<WorkRepositoryContent>>,
    /// Where the worktrees of tasks go when a repository names no `worktree_root` of its own. A
    /// path template: `{repo}` is the repository's name and `{slug}` the task's slug (appended
    /// when missing), `~` is the home directory, and a relative path is relative to the parent
    /// of the repository's checkout.
    ///
    /// Leave it unset to use the central directory.
    ///
    /// Default: null
    #[schemars(extend("x-kind" = "template"))]
    pub default_worktree_root: Option<String>,
    /// Whether dependency edges between tasks that are not siblings are read and written.
    ///
    /// Default: true
    pub cross_task_edges: Option<bool>,
}

/// Where each part of a project folder goes. `{folder}` is the project folder.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct ProjectRepositoryLayoutContent {
    /// The folder of the project's git repository. A path template.
    ///
    /// Default: "{folder}/repository"
    #[schemars(extend("x-kind" = "template"))]
    pub repository: Option<String>,
    /// The folder of the project's working copies. A path template.
    ///
    /// Default: "{folder}/working-copies"
    #[schemars(extend("x-kind" = "template"))]
    pub working_copies: Option<String>,
    /// The folder of the project's saved state. A path template.
    ///
    /// Default: "{folder}/state"
    #[schemars(extend("x-kind" = "template"))]
    pub state: Option<String>,
    /// The folder of the project's own files. A path template.
    ///
    /// Default: "{folder}/files"
    #[schemars(extend("x-kind" = "template"))]
    pub files: Option<String>,
}

#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct RunnersSettingsContent {
    /// Whether the active runners chart is on.
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// How many minutes of history the chart shows.
    ///
    /// Default: 120
    pub window_minutes: Option<u32>,
    /// How many minutes a finished run stays on the chart.
    ///
    /// Default: 30
    pub keep_finished_minutes: Option<u32>,
    /// How many seconds of clock difference between this machine and the remote are ignored.
    ///
    /// Default: 5
    pub skew_tolerance_seconds: Option<u32>,
    /// Whether a group whose runs have all finished is folded into one row.
    ///
    /// Default: false
    pub fold_finished_groups: Option<bool>,
}

#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct ProjectAuthoritySettingsContent {
    /// Whether project authority is on.
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// How many times a refused write is retried; a project's `state.retry_max` wins.
    ///
    /// Default: 5
    pub retry_max: Option<u32>,
    /// The ceiling of the first wait before a retry, in milliseconds; it doubles for each
    /// further retry. A project's `state.retry_base_delay_ms` wins.
    ///
    /// Default: 200
    pub retry_base_delay_ms: Option<u32>,
    /// The ceiling no wait exceeds, in milliseconds. A project's `state.retry_max_delay_ms` wins.
    ///
    /// Default: 5000
    pub retry_max_delay_ms: Option<u32>,
    /// How many seconds after a fetch of the remote state a value still counts as read from the
    /// remote; older values are shown as read from the cache.
    ///
    /// Default: 10
    pub fresh_seconds: Option<u64>,
    /// How many seconds pass between two automatic refreshes of the cache from the remote.
    ///
    /// Default: 60
    pub refresh_interval_seconds: Option<u64>,
    /// How many remote writes (pushes, lock renewals among them) this machine starts in any
    /// sliding minute; a write over it waits for the window and is never dropped.
    ///
    /// Default: 6
    pub max_writes_per_minute: Option<u32>,
}

#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct GithubLanesSettingsContent {
    /// Whether GitHub-hosted lanes are on. While it is off, nothing here is used.
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// How many seconds pass between two polls of the pull requests of hosted lanes.
    ///
    /// Default: 120
    pub pr_poll_seconds: Option<u32>,
    /// How many seconds pass between two refreshes of the status of hosted lanes.
    ///
    /// Default: 60
    pub status_refresh_seconds: Option<u32>,
    /// Whether a hosted lane may fan its work out over several hosted jobs.
    ///
    /// Default: true
    pub fan_out: Option<bool>,
    /// Whether hosted jobs are shared out by a budget of the account's concurrent jobs.
    ///
    /// Default: true
    pub job_budget: Option<bool>,
    /// Whether the checks and programs of a hosted lane, alone or mixed in one fan, fan out over
    /// several hosted jobs.
    ///
    /// Default: true
    pub fan_out_checks: Option<bool>,
    /// Whether hosted runs report their progress.
    ///
    /// Default: true
    pub run_reporting: Option<bool>,
    /// Whether a hosted project keeps a warm setup.
    ///
    /// Default: true
    pub warm_setup: Option<bool>,
    /// Whether hosted runs apply the cache limits.
    ///
    /// Default: true
    pub cache_limits: Option<bool>,
    /// The headless setup of a hosted project.
    pub setup: Option<GithubLanesSetupSettingsContent>,
}

#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct GithubLanesSetupSettingsContent {
    /// Whether the setup runs without a window.
    ///
    /// Default: true
    pub headless: Option<bool>,
    /// How many times a call to the forge is tried before the setup gives up.
    ///
    /// Default: 3
    pub api_attempts: Option<u32>,
    /// Seconds one call to the forge may take.
    ///
    /// Default: 30
    pub api_timeout_seconds: Option<u32>,
    /// Seconds the setup waits for the generated files to appear in the repository.
    ///
    /// Default: 600
    pub files_wait_seconds: Option<u32>,
    /// Seconds the setup waits for the verification run to finish.
    ///
    /// Default: unset, which waits for the verify job's own timeout (`timing.verify_minutes`)
    /// plus ten minutes
    pub verify_wait_seconds: Option<u32>,
    /// Seconds between two polls while the setup waits.
    ///
    /// Default: 10
    pub poll_seconds: Option<u32>,
    /// Seconds the setup waits for the handoff statement.
    ///
    /// Default: 900
    pub handoff_statement_seconds: Option<u32>,
}

#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct ProjectRepositorySettingsContent {
    /// Whether projects live in a git repository. While it is off, projects keep the old format.
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// The folder new project folders go in; null is `<data dir>/projects`.
    ///
    /// Default: null
    #[schemars(extend("x-kind" = "folder"))]
    pub projects_dir: Option<String>,
    /// Where each part of a project folder goes, resolved once when the project is created.
    pub layout: Option<ProjectRepositoryLayoutContent>,
    /// Default: "work/"
    #[schemars(extend("x-kind" = "name"))]
    /// The prefix of the branches that hold a task's work.
    ///
    /// Default: "work/"
    pub branch_prefix: Option<String>,
    /// Default: "bongos/state"
    #[schemars(extend("x-kind" = "name"))]
    /// The branch that holds the project's saved state.
    ///
    /// Default: "bongos/state"
    pub state_branch: Option<String>,
    /// Whether landing a task squashes its commits into one.
    ///
    /// Default: true
    pub squash: Option<bool>,
    /// Whether the branch of a landed task is kept.
    ///
    /// Default: false
    pub keep_landed: Option<bool>,
    /// Days without activity after which a working copy is stale.
    ///
    /// Default: 14
    pub stale_after_days: Option<u32>,
    /// Seconds a landing may wait in the queue before it gives up.
    ///
    /// Default: 120
    pub queue_limit_seconds: Option<u32>,
    /// The largest text file, in bytes, a landing accepts.
    ///
    /// Default: 1048576
    pub text_file_limit_bytes: Option<u64>,
    /// The largest image file, in bytes, a landing accepts.
    ///
    /// Default: 5242880
    pub image_limit_bytes: Option<u64>,
    /// Regular expressions a landing refuses to let through.
    ///
    /// Default: [
    ///   "AKIA[0-9A-Z]{16}",
    ///   "gh[pousr]_[A-Za-z0-9]{36}",
    ///   "-----BEGIN [A-Z ]*PRIVATE KEY-----",
    ///   "xox[abprs]-[A-Za-z0-9-]{10,}",
    ///   "sk-ant-[A-Za-z0-9_-]{20,}",
    ///   "sk-[A-Za-z0-9]{32,}"
    /// ]
    pub secret_patterns: Option<Vec<String>>,
    /// Whether a recorded judgment stays valid when the change after it touches unrelated files.
    ///
    /// Default: true
    pub judgment_survives_unrelated: Option<bool>,
    /// The fewest seconds between two snapshots of a working copy.
    ///
    /// Default: 60
    pub min_snapshot_gap_seconds: Option<u32>,
    /// Minutes before the first retry of a failed push.
    ///
    /// Default: 5
    pub push_retry_min_minutes: Option<u32>,
    /// The most minutes between two retries of a failed push.
    ///
    /// Default: 60
    pub push_retry_max_minutes: Option<u32>,
    /// Days after which old snapshots are thinned out.
    ///
    /// Default: 30
    pub thinning_after_days: Option<u32>,
    /// Days a replaced version is kept.
    ///
    /// Default: 30
    pub replaced_keep_days: Option<u32>,
    /// Default: null
    #[schemars(extend("x-kind" = "folder"))]
    /// A folder that gets a copy of the run records. Null means no copy.
    ///
    /// Default: null
    pub run_record_copy_dir: Option<String>,
    /// Minutes between two copies of the run records.
    ///
    /// Default: 60
    pub run_record_copy_interval_minutes: Option<u32>,
    /// The name of the project that holds one-off tasks.
    ///
    /// Default: "One-offs"
    #[schemars(extend("x-kind" = "name"))]
    pub oneoffs_project: Option<String>,
    /// Whether creating a task asks for its work kind.
    ///
    /// Default: false
    pub ask_work_kind: Option<bool>,
    /// Minutes between automatic snapshots of a working copy.
    ///
    /// Default: 15
    pub default_snapshot_interval_minutes: Option<u32>,
}

/// Settings for the prompts editor.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct PromptsSettingsContent {
    /// Whether the prompts mode is on. While it is off, no editor gets the mode (rules, current
    /// block, mode line) and the prompts commands are hidden. The `Prompts` language, which saves
    /// `prompts.txt` exactly as typed, applies either way.
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// Whether sending a prompt also submits it (presses Enter in the chat). A chat can override
    /// it for itself.
    ///
    /// Default: true
    pub auto_submit: Option<bool>,
    /// Whether sending a prompt saves the prompts file right after marking it sent. A file that
    /// changed on disk since it was opened is left unsaved.
    ///
    /// Default: true
    pub save_on_send: Option<bool>,
    /// The text a marker line starts with. An empty value, or one with a line break, falls back
    /// to the default. Markers in the default syntax are always recognized as well.
    ///
    /// Default: "=== prompt"
    pub marker_open: Option<String>,
    /// The text a marker line ends with. An empty value, or one with a line break, falls back to
    /// the default.
    ///
    /// Default: "==="
    pub marker_close: Option<String>,
}

/// Settings for the markdown editor.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct MarkdownSettingsContent {
    /// Whether markdown buffers start in the live view, with markup hidden and styled.
    ///
    /// Default: true
    pub live_view: Option<bool>,
    /// The largest markdown file, in bytes, that starts in the live view. A larger one starts as
    /// source. 0 means no limit.
    ///
    /// Default: 5000000
    pub live_view_max_file_size: Option<u64>,
}

/// Settings for the task builder.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct TaskBuilderSettingsContent {
    /// Whether the task builder is on. While it is off, its commands are hidden and each one only
    /// says so. The `Proposal` language, which saves `*.proposal.txt` files exactly as typed,
    /// applies either way.
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// Whether a proposal that is valid and written by a chat applies on its own, unless the
    /// project says otherwise.
    ///
    /// Default: true
    pub auto_apply: Option<bool>,
    /// The number of todos on a task after which the builder suggests splitting it.
    ///
    /// Default: 8
    pub todo_warning: Option<u32>,
    /// What to do with a proposal written as a text file by a chat. `accept` reads it, shows it
    /// and waits for you to apply it; `refuse` rejects it with an error.
    ///
    /// Default: refuse
    pub chat_text_proposals: Option<ChatTextProposals>,
}

/// How a text proposal written by a chat is treated.
#[derive(
    Copy, Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, JsonSchema, MergeFrom,
)]
#[serde(rename_all = "snake_case")]
pub enum ChatTextProposals {
    /// Read the proposal, show it and wait for you to apply it.
    Accept,
    /// Reject the proposal with an error.
    #[default]
    Refuse,
}

/// Settings for the Linear sync.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct LinearSettingsContent {
    /// Whether the Linear sync is on. It is on by default, and a task that is not linked to
    /// Linear is never touched or requested. While it is off, bongos makes no request to Linear
    /// and every Linear command is hidden and only says "Linear sync is off (linear.enabled)".
    ///
    /// Default: true
    pub enabled: Option<bool>,
}

/// Settings for the Slack integration.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct SlackSettingsContent {
    /// Whether the Slack integration is on. It is on by default, and enabling it starts nothing
    /// by itself: bongos makes no request to Slack until you connect and run a Slack command,
    /// step or chat request. While it is off, bongos makes no request to Slack and every Slack
    /// command is hidden.
    ///
    /// Default: true
    pub enabled: Option<bool>,
}

/// Settings for the Notion sync.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct NotionSettingsContent {
    /// Whether the Notion sync is on. It is on by default, and nothing is requested from Notion
    /// until you run a notion: command or add a Notion link. While it is off, bongos makes no
    /// request to Notion and every Notion command is hidden and only says "Notion sync is off
    /// (notion.enabled)".
    ///
    /// Default: true
    pub enabled: Option<bool>,
}

/// Settings for scratch notes.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct ScratchSettingsContent {
    /// Whether scratch notes are on. While it is off, the scratch commands are hidden and only
    /// say "Scratch notes are off (scratch.enabled)".
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// Milliseconds after the last edit before a scratch note is saved. Values outside 200 to
    /// 10000 are clamped.
    ///
    /// Default: 1000
    #[schemars(range(min = 200, max = 10000))]
    pub autosave_delay: Option<u64>,
}

/// Settings for first-run setup.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct SetupSettingsContent {
    /// Whether the first-run setup screen can show on a first start.
    ///
    /// Default: true
    pub enabled: Option<bool>,
}

/// Settings for the settings editor.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct SettingsEditorSettingsContent {
    /// Whether the settings editor can be opened.
    ///
    /// Default: true
    pub enabled: Option<bool>,
}

/// Settings for the shell environment.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct ShellEnvironmentSettingsContent {
    /// Use the PATH and environment of your login shell (run as a login shell in your home directory). Off keeps the environment bongos was started with.
    ///
    /// Default: true
    pub inherit: Option<bool>,
    /// Folders put on PATH ahead of the shell's, in this order; a missing folder is skipped.
    ///
    /// Default: []
    pub extra_paths: Option<Vec<ExtraPathFolder>>,
}

/// A folder to put on PATH. It is a string in the settings file; `~` stands for the home
/// directory.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ExtraPathFolder(pub String);

// A manual `JsonSchema` impl keeps the folder kind on the item schema of the array, inline,
// rather than behind a `$ref` the settings editor would have to follow.
impl JsonSchema for ExtraPathFolder {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "ExtraPathFolder".into()
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "x-kind": "folder"
        })
    }
}

/// Settings for task notes.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct NotesSettingsContent {
    /// Whether task notes are on. While it is off, the notes commands are hidden and only say
    /// "Notes are off (notes.enabled)".
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// Whether opening a chat also opens the task's or project's default note beside it.
    ///
    /// Default: true
    pub open_default_with_chat: Option<bool>,
}

/// Settings for the long-lived server.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct ServerSettingsContent {
    /// Whether bongos keeps running after its last window closes.
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// Whether a tray icon shows while the server runs without a window.
    ///
    /// Default: true
    pub tray: Option<bool>,
}

/// Settings for the IDE MCP server.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct McpSettingsContent {
    /// Whether the IDE MCP server is on. While it is off, no socket is opened and agent
    /// sessions get no IDE tools.
    ///
    /// Default: true
    pub enabled: Option<bool>,
}

/// Settings for task groups that own one branch for their children.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct TaskGroupsSettingsContent {
    /// Whether task groups may own a branch. While it is off, `[group_branch]` tables are not
    /// acted on: the group commands are off and every step is cut from its usual base, not from
    /// a group branch.
    ///
    /// Default: true
    pub branches: Option<bool>,
    /// How a step lands on its group branch: merged straight into it, or through a pull request
    /// against it. A project's `[task_groups]` table and a group's own `landing` override it.
    ///
    /// Default: direct
    pub landing: Option<LandingSetting>,
    /// How many times a step's landing on its group branch is retried before the step halts,
    /// naming the group branch.
    ///
    /// Default: 3
    pub landing_retries: Option<u32>,
    /// How many commits behind its base a group branch may fall before it is updated.
    ///
    /// Default: 50
    pub update_when_behind: Option<u32>,
    /// Seconds between two refreshes of a group branch's state.
    ///
    /// Default: 120
    #[schemars(range(min = 1, max = 86400))]
    pub refresh_interval_seconds: Option<u32>,
}

/// How a group branch lands.
#[derive(
    Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, MergeFrom,
)]
#[serde(rename_all = "kebab-case")]
pub enum LandingSetting {
    /// Merge straight into the group branch.
    #[default]
    Direct,
    /// Open a pull request against the group branch and merge it.
    PullRequest,
}

/// Settings for lanes.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct LanesSettingsContent {
    /// Whether lanes are on. While it is off, no engine host starts and it only says "lanes are
    /// off (lanes.enabled)".
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// Seconds between two looks at the project for work a lane could take.
    ///
    /// Default: 60
    #[schemars(range(min = 1, max = 86400))]
    pub reevaluate_interval: Option<u64>,
    /// Whether the engine host exits once every lane is idle and nothing is left to take.
    ///
    /// Default: false
    pub exit_when_idle: Option<bool>,
    /// What happens to a lane run that an interruption stopped: ask first, or resume it once on
    /// its own. A project's `lanes.toml` may override it.
    ///
    /// Default: ask
    pub on_interruption: Option<LanesOnInterruption>,
    /// What closing the last window does while lanes run in it: ask, keep them running in an
    /// engine host, or stop them. It applies only while the server is off; while
    /// `server.enabled` is on, the process outlives its windows and the runs keep running in it.
    ///
    /// Default: ask
    pub on_last_window_close: Option<LanesOnLastWindowClose>,
    /// The most picks `lanes: dry run` lists.
    ///
    /// Default: 12
    pub dry_run_limit: Option<u32>,
    /// Seconds a staleness script may run before it counts as failed.
    ///
    /// Default: 60
    pub staleness_timeout_seconds: Option<u64>,
    /// The largest file, in bytes, kept when a lane tree is saved before a reset; larger files
    /// are skipped and listed.
    ///
    /// Default: 10485760
    pub save_max_file_bytes: Option<u64>,
    /// Whether a project's `[pipeline]` table in `lanes.toml` takes effect. While it is off the
    /// table is read and ignored.
    ///
    /// Default: true
    pub pipelining: Option<bool>,
    /// How the engine host that runs lanes behaves.
    pub host: Option<LanesHostSettingsContent>,
}

/// Settings for desktop notifications.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct NotificationsSettingsContent {
    /// The master switch for desktop notifications. While it is off, bongos shows none.
    ///
    /// Default: false
    pub enabled: Option<bool>,
    /// Whether a lane run waiting on a person shows a desktop notification. It needs the master
    /// switch.
    ///
    /// Default: true
    pub lane_gates: Option<bool>,
    /// Whether new inbox items show a desktop notification. It needs the master switch.
    ///
    /// Default: false
    pub inbox: Option<bool>,
    /// Which kinds of inbox item show a desktop notification while `inbox` is on.
    pub inbox_kinds: Option<NotificationsInboxKindsContent>,
    /// Whether a finished, failed or waiting run shows a desktop notification. It needs the
    /// master switch.
    ///
    /// Default: false
    pub runs: Option<bool>,
    /// Whether a desktop notification plays a sound.
    ///
    /// Default: false
    pub sound: Option<bool>,
    /// Whether desktop notifications still show while a bongos window has focus.
    ///
    /// Default: false
    pub when_focused: Option<bool>,
}

/// Which kinds of inbox item show a desktop notification.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct NotificationsInboxKindsContent {
    /// A decision with a default that is waiting for its timeout.
    ///
    /// Default: true
    pub decision_default: Option<bool>,
    /// A workflow that healed itself.
    ///
    /// Default: true
    pub workflow_healed: Option<bool>,
    /// A manual check that needs a person.
    ///
    /// Default: true
    pub manual_check: Option<bool>,
    /// A run that finished.
    ///
    /// Default: true
    pub run_finished: Option<bool>,
    /// A run that failed.
    ///
    /// Default: true
    pub run_failed: Option<bool>,
    /// A run that is waiting on a person.
    ///
    /// Default: true
    pub run_waiting: Option<bool>,
    /// A diagram binding that went stale.
    ///
    /// Default: true
    pub diagram_binding_stale: Option<bool>,
    /// A branch that needs a rebase.
    ///
    /// Default: true
    pub rebase_needed: Option<bool>,
    /// A pull request that was closed outside bongos.
    ///
    /// Default: true
    pub pr_closed_outside: Option<bool>,
    /// Any other kind of inbox item.
    ///
    /// Default: true
    pub other: Option<bool>,
}

/// Settings for graph edits: workflow steps that create, change, move and remove tasks.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct GraphEditsSettingsContent {
    /// Whether a workflow step may change the task graph. While it is off, a step that returns
    /// graph edits fails with "graph edits are off (graph_edits.enabled)".
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// The most landed graph edits `graph: show edits` lists.
    ///
    /// Default: 50
    pub show_limit: Option<u32>,
}

/// What happens to a lane run that an interruption stopped.
#[derive(
    Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, MergeFrom,
)]
#[serde(rename_all = "snake_case")]
pub enum LanesOnInterruption {
    /// Ask a person before the run goes on.
    #[default]
    Ask,
    /// Resume the run once on its own.
    Resume,
}

/// What closing the last window does while lanes run in it.
#[derive(
    Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, MergeFrom,
)]
#[serde(rename_all = "snake_case")]
pub enum LanesOnLastWindowClose {
    /// Ask whether to keep the lanes running.
    #[default]
    Ask,
    /// Keep the lanes running in an engine host.
    Keep,
    /// Stop the lanes.
    Stop,
}

/// Settings of the engine host that runs lanes.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct LanesHostSettingsContent {
    /// Seconds an engine host with no lane running and no client waits before it exits.
    ///
    /// Default: 300
    #[schemars(extend("x-restart" = true))]
    pub idle_exit_seconds: Option<u64>,
    /// Seconds a window waits for a starting engine host to answer.
    ///
    /// Default: 15
    pub start_timeout_seconds: Option<u64>,
    /// Seconds a handover between a window and an engine host may take.
    ///
    /// Default: 1800
    pub handover_timeout_seconds: Option<u64>,
    /// The largest the engine host's log grows, in bytes, before it is rotated.
    ///
    /// Default: 1048576
    #[schemars(extend("x-restart" = true))]
    pub log_max_bytes: Option<u64>,
}

/// Settings for pools. Pools, their sizes and their guards are declared by a project in
/// `pools/pools.toml`; these settings only say how bongos waits on them.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct PoolsSettingsContent {
    /// Whether pools, queues, triggers and lane job hooks are on. While it is off, nothing waits
    /// on a pool and the `pools`, `queues` and `triggers` folders are not read.
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// The directory of the machine-wide pool store. Null means `pools` in the state directory.
    ///
    /// Default: null
    #[schemars(extend("x-kind" = "folder"))]
    pub machine_store_dir: Option<String>,
    /// Milliseconds between two looks at a pool a request waits on.
    ///
    /// Default: 1000
    #[schemars(extend("x-restart" = true))]
    pub poll_interval_ms: Option<u64>,
    /// Seconds to wait for the lock of the machine-wide pool store.
    ///
    /// Default: 10
    pub lock_timeout_seconds: Option<u64>,
    /// Seconds a waiter from another host may stay at the head of a machine pool's queue.
    ///
    /// Default: 60
    pub mixed_head_seconds: Option<u64>,
    /// Seconds between two readings of a pool's guard.
    ///
    /// Default: 5
    pub guard_interval_seconds: Option<u64>,
    /// Seconds a guard must keep passing before a request is granted, unless the pool says.
    ///
    /// Default: 5
    pub guard_settle_seconds: Option<u64>,
    /// Seconds a guard script may run before it counts as failed.
    ///
    /// Default: 30
    pub guard_script_timeout_seconds: Option<u64>,
    /// Minutes a hold may last when its pool sets no `max_hold`. Null means no limit.
    ///
    /// Default: null
    pub max_hold: Option<u64>,
}

/// Settings for queues.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct QueuesSettingsContent {
    /// Attempts at an item when its queue sets no `max_attempts`.
    ///
    /// Default: 3
    pub max_attempts: Option<u32>,
    /// Failures kept with each item.
    ///
    /// Default: 10
    pub failures_kept: Option<u32>,
    /// Whether queue items link to each other and to what they were made from.
    ///
    /// Default: true
    pub links: Option<bool>,
    /// Whether a fix carries a note of the scope it was filed for.
    ///
    /// Default: true
    pub fix_scope: Option<bool>,
}

/// Settings for triggers.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct TriggersSettingsContent {
    /// Whether the engine host keeps running while a trigger may still fire.
    ///
    /// Default: false
    pub keep_host_alive: Option<bool>,
    /// Minutes after its time a missed timer still fires.
    ///
    /// Default: 30
    pub scheduled_tolerance_minutes: Option<u32>,
    /// Firings kept in each trigger's history.
    ///
    /// Default: 50
    pub history_limit: Option<u32>,
    /// Seconds the checks before a scheduled firing may take.
    ///
    /// Default: 120
    pub preflight_timeout_seconds: Option<u64>,
}

/// Settings for the lane job hooks.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct HooksSettingsContent {
    /// Seconds a hook may run when it sets no `timeout`.
    ///
    /// Default: 900
    pub timeout_seconds: Option<u64>,
    /// Kilobytes of a hook's output kept at its end.
    ///
    /// Default: 16
    pub output_tail_kb: Option<u64>,
}

/// Settings for the check of a project's definitions when the project opens.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct ProjectCheckSettingsContent {
    /// Whether a project whose definitions have problems refuses to open. The check is the one
    /// `bongos-headless project check` runs, and only its problems with the definitions refuse:
    /// a problem that depends on this machine never does. False opens the project as always.
    ///
    /// Default: true
    pub refuse_at_start: Option<bool>,
}

/// Settings for project profiles.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct ProjectProfileSettingsContent {
    /// Whether project profiles are on. While it is off, nothing reads or applies a profile and
    /// the app behaves as if the project had none.
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// Whether a profile that is the same as the one you confirmed asks again before it is
    /// installed. False installs it without asking.
    ///
    /// Default: true
    pub confirm_unchanged: Option<bool>,
    /// Milliseconds the checks before a hand start may take.
    ///
    /// Default: 2000
    pub preflight_budget_ms: Option<u64>,
    /// Seconds a probe script may run.
    ///
    /// Default: 5
    pub probe_timeout_seconds: Option<u64>,
    /// Seconds a deep probe script may run.
    ///
    /// Default: 300
    pub deep_probe_timeout_seconds: Option<u64>,
    /// Seconds an install command may run.
    ///
    /// Default: 3600
    pub command_timeout_seconds: Option<u64>,
    /// Kilobytes of an install command's output kept at its end.
    ///
    /// Default: 16
    pub output_tail_kb: Option<u64>,
    /// Names whose parts (split at `_`, `-` and `.`) mark a variable as a secret, so it may not
    /// hold a literal value in a profile.
    ///
    /// Default: ["token", "secret", "password", "key"]
    pub secret_name_patterns: Option<Vec<String>>,
}

/// Settings for unattended runs.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct UnattendedRunsSettingsContent {
    /// Whether unattended runs are on. While it is off, runs behave as they did without this
    /// feature and its commands are hidden.
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// Whether a project's runs are unattended unless the project says otherwise.
    ///
    /// Default: true
    pub runs_unattended: Option<bool>,
    /// How a run waits for usage limits and environment problems.
    pub wait: Option<UnattendedWaitSettingsContent>,
    /// Which model tier a step runs on.
    pub routing: Option<UnattendedRoutingSettingsContent>,
    /// How strictly the run policy is applied.
    pub policy: Option<UnattendedPolicySettingsContent>,
    /// Limits on what a run may do without a person.
    pub unattended: Option<UnattendedLimitsSettingsContent>,
    /// Wording in an agent's output that marks a usage limit.
    ///
    /// Default: ["usage limit", "rate limit", "limit reached", "resets at"]
    pub usage_limit_patterns: Option<Vec<String>>,
    /// Whether a judge reads the end of a run to decide whether it succeeded.
    ///
    /// Default: false
    pub judge: Option<bool>,
    /// Lines of text events from the end of a run that the judge reads.
    ///
    /// Default: 200
    pub judge_tail_lines: Option<u32>,
    /// The ledger of runs, its samples and its throughput reports.
    pub ledger: Option<UnattendedLedgerSettingsContent>,
}

/// Settings for how an unattended run waits.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct UnattendedWaitSettingsContent {
    /// Seconds added after a stated reset time before trying again.
    ///
    /// Default: 60
    pub usage_margin_seconds: Option<u64>,
    /// Minutes between tries when no reset time is stated.
    ///
    /// Default: 15
    pub usage_retry_minutes: Option<u64>,
    /// Minutes a long usage wait is cut into.
    ///
    /// Default: 5
    pub usage_chunk_minutes: Option<u64>,
    /// Most times a run resumes after waits.
    ///
    /// Default: 12
    pub max_resumes: Option<u32>,
    /// Hours a usage wait may last before it asks for a person.
    ///
    /// Default: 24
    pub usage_ceiling_hours: Option<u64>,
    /// Minutes a held run waits before it gives up its hold.
    ///
    /// Default: 30
    pub hold_limit_minutes: Option<u64>,
    /// Tries made to clean up after a failed run.
    ///
    /// Default: 3
    pub cleanup_tries: Option<u32>,
    /// Hours after which a wait counts as long.
    ///
    /// Default: 6
    pub long_hours: Option<u64>,
    /// Seconds between checks of whether a wait has cleared.
    ///
    /// Default: 60
    pub recheck_seconds: Option<u64>,
}

/// Settings for routing steps to model tiers.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct UnattendedRoutingSettingsContent {
    /// The routing table, relative to the project.
    ///
    /// Default: "routing/routing.toml"
    #[schemars(extend("x-kind" = "file"))]
    pub table: Option<String>,
    /// The heaviest tier a step may use. Null means the heaviest declared tier.
    ///
    /// Default: null
    pub ceiling: Option<String>,
    /// Whether a failed step may be retried on a heavier tier.
    ///
    /// Default: true
    pub escalate: Option<bool>,
}

/// How strictly the run policy is applied.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct UnattendedPolicySettingsContent {
    /// `enforce` refuses what the policy forbids; other modes are named by the policy.
    ///
    /// Default: "enforce"
    pub mode: Option<String>,
}

/// Limits on what a run may do without a person.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct UnattendedLimitsSettingsContent {
    /// The name of the unattended policy.
    ///
    /// Default: "default"
    pub policy: Option<String>,
    /// Most files a run may delete.
    ///
    /// Default: 20
    pub max_deletions: Option<u32>,
    /// Most rounds of fixing a failed check.
    ///
    /// Default: 2
    pub max_fix_rounds: Option<u32>,
    /// Most questions a node may ask before the run waits for a person.
    ///
    /// Default: 5
    pub max_questions_per_node: Option<u32>,
    /// Most missing prerequisites one node may report; the next report cannot arrive.
    ///
    /// Default: 3
    pub max_prereq_reports: Option<u32>,
    /// Patterns that mark text as a secret, added to the project's own.
    ///
    /// Default: []
    pub secret_patterns: Option<Vec<String>>,
    /// What a run never decides alone, beyond the baked-in items.
    pub stop_list: Option<UnattendedStopListSettingsContent>,
}

/// A project's own stop list: items it adds and shipped items it drops.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct UnattendedStopListSettingsContent {
    /// Items added to the list, by id and text. An item with the id of a shipped editable item
    /// replaces its text.
    ///
    /// Default: []
    pub items: Option<Vec<UnattendedStopItemContent>>,
    /// Ids of shipped editable items to drop (`merge-unresolved`, `permission-no-route`). The
    /// baked-in items (`secret`, `fix-rounds`, `deletions`) are never dropped.
    ///
    /// Default: []
    pub drop: Option<Vec<String>>,
}

/// One item of a project's stop list.
#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct UnattendedStopItemContent {
    /// The item's id, such as `schema-change`.
    pub id: String,
    /// What the item stops, in plain words.
    pub text: String,
}

/// Settings for the ledger of unattended runs.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct UnattendedLedgerSettingsContent {
    /// Seconds between samples of the machine while a lane is live.
    ///
    /// Default: 60
    pub sample_seconds: Option<u64>,
    /// Days a sample is kept.
    ///
    /// Default: 30
    pub sample_retention_days: Option<u64>,
    /// Days a refusal is kept.
    ///
    /// Default: 90
    pub refusal_retention_days: Option<u64>,
    /// Minutes after a start before a throughput report is offered.
    ///
    /// Default: 30
    pub throughput_offer_minutes: Option<u64>,
    /// Work kinds a throughput report counts. Empty means all.
    ///
    /// Default: []
    pub throughput_kinds: Option<Vec<String>>,
    /// Scripts a project adds to each sample: the first line a script prints is the value (for
    /// example how many holders a pool has). A script is cut off after 10 seconds.
    ///
    /// Default: []
    pub samplers: Option<Vec<UnattendedSamplerContent>>,
}

/// One script that adds a value to every sample of the machine.
#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct UnattendedSamplerContent {
    /// The name the value is kept under.
    #[schemars(extend("x-kind" = "name"))]
    pub name: String,
    /// The shell command to run.
    #[schemars(extend("x-kind" = "command"))]
    pub run: String,
}

/// Settings for the wait graph.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct WaitGraphSettingsContent {
    /// Whether the wait graph is on.
    ///
    /// Default: true
    pub enabled: Option<bool>,
}

/// Settings for supervision.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct SupervisionSettingsContent {
    /// Whether supervision is on. While it is off, nothing is healed, watched or rolled. Healing
    /// stays off until `heal.enabled` is set.
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// How a failed run is healed.
    pub heal: Option<SupervisionHealSettingsContent>,
    /// How the lanes are watched.
    pub watch: Option<SupervisionWatchSettingsContent>,
    /// How an update is rolled out.
    pub roll: Option<SupervisionRollSettingsContent>,
}

/// Settings for healing a failed run.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct SupervisionHealSettingsContent {
    /// Whether failed runs are healed.
    ///
    /// Default: false
    pub enabled: Option<bool>,
    /// Most heals of one job.
    ///
    /// Default: 3
    pub max_per_job: Option<u32>,
    /// Most heals of one job for the same failure key.
    ///
    /// Default: 2
    pub same_key_limit: Option<u32>,
    /// Rounds a fix may take.
    ///
    /// Default: 2
    pub fix_rounds: Option<u32>,
    /// Minutes a heal may take.
    ///
    /// Default: 60
    pub timeout_minutes: Option<u32>,
    /// Whether the job is run again after a fix.
    ///
    /// Default: true
    pub rerun: Option<bool>,
    /// Percent of the context window a heal may fill.
    ///
    /// Default: 60
    #[schemars(range(min = 0, max = 100))]
    pub context_limit_percent: Option<u32>,
    /// The notes file of a workflow, relative to the project; `{workflow}` is the workflow's name.
    ///
    /// Default: "healing/{workflow}.md"
    #[schemars(extend("x-kind" = "template"))]
    pub notes_path: Option<String>,
    /// Most lines of a notes file.
    ///
    /// Default: 200
    pub notes_max_lines: Option<u32>,
    /// Runs a failure key must recur in to count as recurring.
    ///
    /// Default: 3
    pub recurrence_runs: Option<u32>,
    /// Days within which a failure key must recur.
    ///
    /// Default: 7
    pub recurrence_days: Option<u32>,
    /// The routing tier that triages a failure.
    ///
    /// Default: "light"
    pub triage_tier: Option<String>,
    /// The routing tier that fixes a failure.
    ///
    /// Default: "standard"
    pub fix_tier: Option<String>,
    /// Whether the heal coordinator may stop a try that overran by a wait or by silence. Off,
    /// an overrun is only reported and healed.
    ///
    /// Default: false
    pub overrun_cancel: Option<bool>,
    /// How a fix is reviewed.
    pub review: Option<SupervisionHealReviewSettingsContent>,
}

/// Settings for the review of a fix.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct SupervisionHealReviewSettingsContent {
    /// Rounds of review.
    ///
    /// Default: 2
    pub rounds: Option<u32>,
    /// The routing tier that reviews a fix.
    ///
    /// Default: "standard"
    pub tier: Option<String>,
}

/// Settings for watching the lanes.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct SupervisionWatchSettingsContent {
    /// Seconds between looks at the lanes.
    ///
    /// Default: 60
    #[schemars(extend("x-restart" = true))]
    pub interval_seconds: Option<u64>,
    /// Minutes without progress before a job counts as stalled.
    ///
    /// Default: 30
    pub stall_minutes: Option<u64>,
    /// Minutes between heartbeats.
    ///
    /// Default: 60
    pub heartbeat_minutes: Option<u64>,
    /// The free space below which a disk raises an alert.
    pub disk_floor: Option<SupervisionDiskFloorSettingsContent>,
    /// Percent of free space a disk must regain before its alert is raised again.
    ///
    /// Default: 10
    #[schemars(range(min = 0, max = 100))]
    pub disk_rearm_percent: Option<u32>,
    /// Minutes before an unanswered alert is repeated.
    ///
    /// Default: 30
    pub repeat_minutes: Option<u64>,
    /// Which alerts wake a person: "alerts", "jobs" (once per finished job) or "never".
    ///
    /// Default: "alerts"
    #[schemars(extend("enum" = ["alerts", "jobs", "never", null]))]
    pub wake: Option<String>,
    /// Seconds an alert waits for more to join it.
    ///
    /// Default: 30
    pub debounce_seconds: Option<u64>,
    /// Minutes the watch stays after the last lane ends.
    ///
    /// Default: 5
    pub linger_minutes: Option<u64>,
    /// Seconds a watch script may run.
    ///
    /// Default: 20
    pub script_seconds: Option<u64>,
    /// Most restarts of a host in an hour.
    ///
    /// Default: 3
    pub host_restarts_per_hour: Option<u32>,
    /// Days an alert is kept.
    ///
    /// Default: 30
    pub alert_retention_days: Option<u64>,
    /// Hours a stuck owner with no estimate keeps something others wait for before it is
    /// reported.
    ///
    /// Default: 4
    pub stuck_hold_hours: Option<u64>,
    /// Minutes something waits with nothing in front of it moving before it is reported as
    /// starved.
    ///
    /// Default: 60
    pub starved_minutes: Option<u64>,
    /// Earlier finished jobs an estimated duration is taken from.
    ///
    /// Default: 20
    pub estimate_history: Option<u64>,
    /// Fewest earlier jobs that give an estimate; with fewer there is none.
    ///
    /// Default: 3
    pub estimate_min_jobs: Option<u64>,
    /// Percent of the median an estimate's margin is at least.
    ///
    /// Default: 50
    pub estimate_margin_percent: Option<u64>,
    /// Minutes added to a run's overrun limit while none of its checks or builds has passed.
    ///
    /// Default: 10
    pub overrun_cold_minutes: Option<u64>,
    /// The factor of the limit a run's overrun deadline never moves past, however much progress
    /// the run makes.
    ///
    /// Default: 2
    pub overrun_extend_factor: Option<u64>,
    /// Times past its stated bound that a wait that does not count as progress is taken before
    /// the run is reported.
    ///
    /// Default: 2
    pub overrun_wait_extra: Option<u64>,
    /// Minutes of silence from a running node, its agent and its ledger before the run is
    /// reported as overrunning.
    ///
    /// Default: 45
    pub overrun_silence_minutes: Option<u64>,
    /// Minutes after which a snapshot is too old to judge silence from.
    ///
    /// Default: 15
    pub overrun_stale_minutes: Option<u64>,
    /// Minutes before a job's declared time limit within which silence is not reported.
    ///
    /// Default: 30
    pub overrun_limit_guard_minutes: Option<u64>,
}

/// The free space below which a disk raises an alert: either bound alone does.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct SupervisionDiskFloorSettingsContent {
    /// Bytes of free space.
    ///
    /// Default: 5368709120
    pub min_bytes: Option<u64>,
    /// Percent of the disk free.
    ///
    /// Default: 5
    #[schemars(range(min = 0, max = 100))]
    pub min_percent: Option<u32>,
}

/// Settings for rolling out an update.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct SupervisionRollSettingsContent {
    /// Jobs the new version runs alone before the rest follow.
    ///
    /// Default: 1
    pub canary_jobs: Option<u32>,
    /// Whether an update rolls out without asking.
    ///
    /// Default: true
    pub automatic: Option<bool>,
}

/// Settings for workflows.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct WorkflowsSettingsContent {
    /// Whether workflows are on. It is on by default, and enabling starts nothing by itself: no
    /// run starts, no process starts and nothing is written under `runs/` until you run a
    /// workflow. While it is off, bongos starts no run, loads no definition, and every workflow
    /// command is hidden and only says "Workflows are off (workflows.enabled)".
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// The directory that holds run and branch worktrees. Null means
    /// `<repo>/.bongos-worktrees/.runs/`.
    ///
    /// Default: null
    #[schemars(extend("x-kind" = "folder"))]
    pub worktrees_dir: Option<String>,
    /// The least free space, in MB, on the disk holding the run worktrees for a run to start.
    ///
    /// Default: 2048
    pub min_free_disk_mb: Option<u64>,
    /// Days after which `workflow: clear finished` offers to remove the worktrees and branches
    /// of succeeded and cancelled runs.
    ///
    /// Default: 14
    pub keep_finished_days: Option<u64>,
    /// Runs executing at once; the rest wait Queued, in start order.
    ///
    /// Default: 3
    pub max_concurrent_runs: Option<u32>,
    /// Agent sessions plus programs executing at once across all runs. Null means twice
    /// `max_concurrent_runs`.
    ///
    /// Default: null
    pub max_concurrent_sessions: Option<u32>,
    /// Fan-out branches of one run executing at once.
    ///
    /// Default: 3
    pub max_parallel_branches: Option<u32>,
    /// The widest per-item fan-out when a route sets no `width`.
    ///
    /// Default: 8
    pub fan_out_width: Option<u32>,
    /// Automatic retries of a node that sets none.
    ///
    /// Default: 2
    pub retries: Option<u32>,
    /// Minutes between the runs of a polling node whose `polls` sets no `interval_minutes`.
    ///
    /// Default: 5
    pub poll_interval_minutes: Option<u32>,
    /// Days after which a polling node whose `polls` sets no `give_up_days` fails "wait timed
    /// out".
    ///
    /// Default: 7
    pub wait_give_up_days: Option<u32>,
    /// Whether a workflow may write documents into the project repository and push queue items.
    ///
    /// Default: true
    pub project_writes: Option<bool>,
    /// Whether a workflow may append to and read the project's record logs.
    ///
    /// Default: true
    pub records: Option<bool>,
    /// The most bytes one record entry may hold. A value outside 1024 to 1048576 is clamped
    /// into that range.
    ///
    /// Default: 65536
    pub record_limit_bytes: Option<u64>,
    /// Whether a spread fan-out may name side nodes (`fan_out.beside`) that run beside its
    /// branches.
    ///
    /// Default: true
    pub fan_beside: Option<bool>,
    /// Whether a node may declare `files`, the files it collects from a fan-out's branches.
    ///
    /// Default: true
    pub branch_files: Option<bool>,
    /// Whether a run's merge and push steps use the narrowest token a repository declares for
    /// them (`tokens` of a code repository) instead of its one `token`.
    ///
    /// Default: true
    pub scoped_tokens: Option<bool>,
    /// The most a single run may cost, in US dollars. Null means no cap; a value at or below 0
    /// also means no cap.
    ///
    /// Default: null
    #[schemars(extend("x-label" = "Run cost cap (USD)"))]
    pub run_max_cost_usd: Option<f64>,
    /// Passes of a loop whose route sets no `max_passes`.
    ///
    /// Default: 5
    pub loop_bound: Option<u32>,
    /// The directory that holds workflow definitions. Null means `~/.bongos/workflows`.
    ///
    /// Default: null
    #[schemars(extend("x-kind" = "folder"))]
    pub definitions_dir: Option<String>,
    /// MCP servers that agent nodes never get, by name.
    ///
    /// Default: []
    pub mcp_exclude: Option<Vec<String>>,
    /// The caps an agent node falls back to when neither it nor its definition sets one.
    pub agents: Option<WorkflowAgentsSettingsContent>,
    /// The most a definition may declare; a definition above a ceiling is invalid.
    pub ceilings: Option<WorkflowCeilingsSettingsContent>,
    /// How program nodes run.
    pub programs: Option<WorkflowProgramsSettingsContent>,
}

/// The agent defaults of workflow nodes.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct WorkflowAgentsSettingsContent {
    /// Turns an agent node may take when it sets no `max_turns`.
    ///
    /// Default: 40
    pub max_turns: Option<u32>,
    /// Dollars an agent node may spend when it sets no `max_cost_usd`.
    ///
    /// Default: 5.0
    #[schemars(extend("x-label" = "Max cost (USD)"))]
    pub max_cost_usd: Option<f64>,
    /// Minutes an agent node may run when it sets no `max_minutes`.
    ///
    /// Default: 30
    pub max_minutes: Option<u32>,
    /// Settings for Claude agent nodes.
    pub claude: Option<WorkflowClaudeSettingsContent>,
}

/// Settings of Claude agent nodes.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct WorkflowClaudeSettingsContent {
    /// The model a Claude node uses when it sets none.
    ///
    /// Default: "sonnet"
    pub model: Option<String>,
}

/// The most a workflow definition may declare.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct WorkflowCeilingsSettingsContent {
    /// The most turns a node may declare.
    ///
    /// Default: 200
    pub max_turns: Option<u32>,
    /// The most dollars a node may declare.
    ///
    /// Default: 25.0
    #[schemars(extend("x-label" = "Max cost (USD)"))]
    pub max_cost_usd: Option<f64>,
    /// The most minutes a node may declare.
    ///
    /// Default: 240
    pub max_minutes: Option<u32>,
    /// The most passes a loop may declare.
    ///
    /// Default: 20
    pub max_passes: Option<u32>,
    /// The most retries a node may declare.
    ///
    /// Default: 5
    pub retries: Option<u32>,
    /// The most minutes a program node may declare.
    ///
    /// Default: 120
    pub program_max_minutes: Option<u32>,
    /// The most minutes a spread node may declare.
    ///
    /// Default: 360
    pub spread_max_minutes: Option<u32>,
    /// Whether a node may declare the bypassPermissions mode.
    ///
    /// Default: false
    pub allow_bypass_permissions: Option<bool>,
}

/// How workflow program nodes run.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct WorkflowProgramsSettingsContent {
    /// The Python interpreter, 3.8 or newer. Null looks up `python3`, then `python`, on `PATH`.
    ///
    /// Default: null
    #[schemars(extend("x-kind" = "command"))]
    pub python: Option<String>,
    /// Minutes a program node may run when it sets no `max_minutes`.
    ///
    /// Default: 10
    pub max_minutes: Option<u32>,
    /// MB of output (stdout and stderr together) a program may print; past it the output is
    /// dropped and the node fails "output cap hit".
    ///
    /// Default: 10
    pub max_output_mb: Option<u64>,
    /// Whether a program node may use the network.
    ///
    /// Default: true
    pub allow_network: Option<bool>,
    /// What a program node does when no OS sandbox is available: "ask" asks a person to approve
    /// the run once, "refuse" never runs it, "allow" runs it unsandboxed without asking. A project
    /// can only tighten this. The script's own audit checks are not a security boundary.
    ///
    /// Default: "ask"
    pub unsandboxed: Option<WorkflowUnsandboxed>,
}

/// What a program node does when no OS sandbox is available.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, JsonSchema, MergeFrom)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowUnsandboxed {
    /// Ask a person to approve the run once.
    #[default]
    Ask,
    /// Never run a program without a sandbox.
    Refuse,
    /// Run without a sandbox and without asking.
    Allow,
}

impl WorkflowUnsandboxed {
    /// The value a setting string names; an unknown one (a leftover "fallback" included) is `Ask`,
    /// the safe answer that still lets a person decide.
    pub fn from_setting(value: &str) -> Self {
        match value {
            "ask" => Self::Ask,
            "refuse" => Self::Refuse,
            "allow" => Self::Allow,
            other => {
                log::warn!(
                    "workflows.programs.unsandboxed: unknown value {other:?}, reading it as \"ask\""
                );
                Self::Ask
            }
        }
    }
}

// Hand-written: serde's derive rejects an unknown value, which would fail the whole settings
// file; an unknown string reads as `ask` with a warning instead.
impl<'de> Deserialize<'de> for WorkflowUnsandboxed {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(Self::from_setting(&value))
    }
}

/// Settings for task checks.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct TaskChecksSettingsContent {
    /// Whether task checks are on. It is on by default; set it to false and no check runs, no
    /// record is written and every task check command is hidden and only says "Task checks are
    /// off (task_checks.enabled)".
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// The directory that holds the output files of check runs. Null means the task's files
    /// folder, `checks/`.
    ///
    /// Default: null
    #[schemars(extend("x-kind" = "folder"))]
    pub output_dir: Option<String>,
    /// Days a run's output file is kept; the record stays after the file is deleted.
    ///
    /// Default: 30
    pub output_retention_days: Option<u32>,
    /// Most MB of output kept per run; past it the middle is cut and marked.
    ///
    /// Default: 256
    pub output_limit_mb: Option<u64>,
    /// The largest result file, in KB, a check may write.
    ///
    /// Default: 256
    pub result_file_limit_kb: Option<u64>,
    /// Minutes a check may run when it sets no `budget_minutes`. Null means no time budget.
    ///
    /// Default: null
    pub default_budget_minutes: Option<u32>,
    /// Times a run that gave no verdict is run again by itself.
    ///
    /// Default: 2
    pub no_verdict_reruns: Option<u32>,
    /// Minutes between a no-verdict run and its rerun.
    ///
    /// Default: 5
    pub no_verdict_rerun_minutes: Option<u32>,
    /// Hours a check waits for a pool slot before it gives no verdict.
    ///
    /// Default: 4
    pub pool_wait_limit_hours: Option<u32>,
    /// Seconds a stopped check has to end after its first signal before it is killed.
    ///
    /// Default: 5
    pub kill_grace_seconds: Option<u32>,
    /// The most parts of one check that run at the same time.
    ///
    /// Default: 4
    pub parallel_parts_max: Option<u32>,
    /// Where scratch trees for runs on a base tree are made. Null means
    /// `<data dir>/checks-scratch`.
    ///
    /// Default: null
    #[schemars(extend("x-kind" = "folder"))]
    pub scratch_dir: Option<String>,
    /// Milliseconds the tree key waits for edits to settle before it is computed again.
    ///
    /// Default: 2000
    pub tree_key_debounce_ms: Option<u32>,
    /// At most one live-state write per task per this many milliseconds.
    ///
    /// Default: 1000
    pub live_write_ms: Option<u32>,
    /// The flaky test registry (`definitions/checks/flaky.toml`). A project without the file
    /// behaves as if this were off.
    ///
    /// Default: true
    pub flaky_registry: Option<bool>,
    /// Whether the flaky test registry also covers parameterized tests.
    ///
    /// Default: true
    pub flaky_parameterized: Option<bool>,
    /// How many times the registry file's landing is tried again after master moved under it,
    /// before the registry writer gives up.
    ///
    /// Default: 3
    pub flaky_land_retries: Option<u32>,
    /// Lets a run with no task run checks nodes that name a check set.
    ///
    /// Default: true
    pub project_runs: Option<bool>,
    /// Whether a new failing test in a slice of a parameterized run is rerun alone and, when it
    /// passes, cleared with a note.
    ///
    /// Default: true
    pub flaky_slices: Option<bool>,
    /// Whether project-run passes of the same check and slice can close a flaky registry entry.
    ///
    /// Default: true
    pub flaky_project_close: Option<bool>,
}

/// Where the review panes sit.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum ReviewLayout {
    /// Beside the diff.
    #[default]
    Right,
    /// Under the diff.
    Bottom,
}

/// How the review file list shows the changed files.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum ReviewFileList {
    /// A flat list.
    #[default]
    List,
    /// A tree of folders.
    Tree,
}

/// Settings for Review mode (user level only).
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct ReviewSettingsContent {
    /// Whether Review mode is on. While false every review command is hidden and only says
    /// "Review mode is off (review.enabled)".
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// The GitHub command line program.
    ///
    /// Default: "gh"
    #[schemars(extend("x-kind" = "command"))]
    #[schemars(extend("x-label" = "GitHub command"))]
    pub gh_command: Option<String>,
    /// Seconds a `gh` call may run.
    ///
    /// Default: 30
    pub gh_timeout_seconds: Option<u32>,
    /// Where the review panes sit.
    ///
    /// Default: right
    pub layout: Option<ReviewLayout>,
    /// How the file list shows the changed files.
    ///
    /// Default: list
    pub file_list: Option<ReviewFileList>,
    /// Whether the artifacts strip is shown.
    ///
    /// Default: true
    pub show_artifacts_strip: Option<bool>,
    /// Seconds after which an open review refreshes itself.
    ///
    /// Default: 60
    pub refresh_after_seconds: Option<u32>,
    /// How many changed files are loaded ahead of being viewed.
    ///
    /// Default: 40
    pub eager_load_files: Option<u32>,
    /// A file with more changed lines than this starts collapsed.
    ///
    /// Default: 1500
    pub collapse_changed_lines: Option<u32>,
    /// A file with more bytes than this starts collapsed.
    ///
    /// Default: 1048576
    pub collapse_file_bytes: Option<u64>,
    /// Glob patterns of generated files, which start collapsed.
    ///
    /// Default: ["*.lock", "package-lock.json", "*.min.js", "*.snap"]
    pub generated_patterns: Option<Vec<String>>,
    /// Names of the workflows offered to run on a review.
    ///
    /// Default: ["explain PR", "PR risk findings", "full PR review", "explain and diagram PR"]
    pub workflows: Option<Vec<String>>,
    /// The folder holding the git mirrors of reviewed repositories. Null means the review
    /// folder under the data directory.
    ///
    /// Default: null
    #[schemars(extend("x-kind" = "folder"))]
    pub mirror_dir: Option<String>,
}

/// Which way a diagram flows.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum DiagramDirection {
    /// Left to right.
    #[default]
    Right,
    /// Top to bottom.
    Down,
}

/// What clicking a box of a diagram opens.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum DiagramReviewClickMode {
    /// The diff of the box's code.
    #[default]
    Diff,
    /// The code itself.
    Code,
    /// Ask which.
    Ask,
}

/// Settings for diagrams (user level only).
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct DiagramSettingsContent {
    /// Whether diagrams are on. While false every diagram command is hidden and only says
    /// "Diagrams are off (diagram.enabled)".
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// Which way a diagram flows.
    ///
    /// Default: right
    pub direction: Option<DiagramDirection>,
    /// Whether the minimap is shown.
    ///
    /// Default: false
    pub minimap: Option<bool>,
    /// What clicking a box in a review opens. The default of each task: `review: set node click`
    /// keeps a choice per task. Outside a review a click opens the code.
    ///
    /// Default: diff
    pub review_click_mode: Option<DiagramReviewClickMode>,
    /// Milliseconds to wait after a change before code bindings are looked up again.
    ///
    /// Default: 1000
    pub rebind_debounce_ms: Option<u32>,
    /// The most boxes a diagram shows.
    ///
    /// Default: 2000
    pub max_boxes: Option<u32>,
    /// The name of the workflow that generates a diagram.
    ///
    /// Default: "diagram code"
    pub generate_workflow: Option<String>,
    /// Whether freeform diagrams (sketches drawn by hand) are on. While false their commands are
    /// hidden and only say "Freeform diagrams are off (diagram.freeform)", and a freeform file opens
    /// read-only like a review diagram.
    ///
    /// Default: true
    pub freeform: Option<bool>,
    /// The snap grid of a freeform diagram, in diagram units.
    ///
    /// Default: 16
    pub grid_size: Option<u32>,
    /// Whether moving and resizing snap to the grid and to nearby boxes.
    ///
    /// Default: true
    pub snap: Option<bool>,
    /// Whether the tool palette shows on a freeform diagram.
    ///
    /// Default: true
    pub palette: Option<bool>,
    /// The prompt `diagram: send to chat` starts with on a freeform diagram.
    ///
    /// Default: "Build this system. Create services as Kotlin modules, keep to the groups and arrows, ask me about anything ambiguous."
    pub handoff_prompt: Option<String>,
    /// How many pixels a diagram unit is in a PNG export.
    ///
    /// Default: 2
    pub export_scale: Option<u32>,
    /// Whether publishing a diagram as a web page is on. While false the publish commands are
    /// hidden and only say "Diagram publishing is off (diagram.publish)".
    ///
    /// Default: true
    pub publish: Option<bool>,
    /// Whether a box bound to code links to its lines on GitHub, at the repository's HEAD, on a page.
    ///
    /// Default: false
    pub publish_permalinks: Option<bool>,
    /// The hosts a diagram may be published to.
    ///
    /// Default: ["claude.ai"]
    pub publish_hosts: Option<Vec<String>>,
    /// Seconds a publish may take before it gives up.
    ///
    /// Default: 600
    pub publish_timeout_secs: Option<u32>,
    /// Settings for diagram autocomplete suggestions.
    pub suggestions: Option<DiagramSuggestionsContent>,
}

/// Settings for diagram autocomplete suggestions (user level only).
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct DiagramSuggestionsContent {
    /// Whether suggestions are on.
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// The most model calls suggestions make.
    ///
    /// Default: 300
    pub call_cap: Option<u32>,
    /// The model that makes suggestions.
    ///
    /// Default: "claude-haiku-5-5"
    pub model: Option<String>,
    /// The address of a local model endpoint to use instead of the hosted model. Null uses the
    /// hosted model.
    ///
    /// Default: null
    pub local_endpoint: Option<String>,
    /// Milliseconds to wait after the last edit before asking for a suggestion.
    ///
    /// Default: 600
    pub idle_ms: Option<u32>,
    /// How many suggestions one model process answers before a new one starts.
    ///
    /// Default: 30
    pub turns_per_process: Option<u32>,
    /// How many suggestions are shown before suggestions go quiet when too few were accepted.
    ///
    /// Default: 20
    pub silence_after: Option<u32>,
    /// The fewest accepted suggestions among the last `silence_after` that keeps suggestions on.
    ///
    /// Default: 1
    pub silence_min_accepted: Option<u32>,
}

/// Settings for confining jobs to their job tree, scratch directory and declared directories.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct ConfinementSettingsContent {
    /// Run agent steps inside the sandbox (writes only to the job tree, scratch, declared
    /// directories and the agent CLI's own state paths). Off by default until the confined Claude
    /// Code CLI is verified with a logged-in session and user-scoped MCP servers.
    ///
    /// Default: false
    pub agent_steps: Option<bool>,
    /// Run task checks inside the sandbox.
    ///
    /// Default: true
    pub task_checks: Option<bool>,
    /// Paths each agent CLI must write to keep its session and login; `~` is the job's HOME.
    pub agent_state_paths: Option<ConfinementAgentStatePathsContent>,
}

/// Settings for signed, verifiable person approvals of changes.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct ApprovalIntegritySettingsContent {
    /// Removed: signed approvals are always enforced. A value here is ignored, with a warning in
    /// the log.
    pub enforce: Option<bool>,
}

/// Paths each agent CLI may write while confined.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct ConfinementAgentStatePathsContent {
    /// Paths the Claude Code CLI writes.
    ///
    /// The CLI runs with `CLAUDE_CONFIG_DIR` set to `~/.claude`, so it keeps its login and
    /// settings there.
    ///
    /// Default: ["~/.claude"]
    pub claude: Option<Vec<String>>,
}

/// Settings for chat sessions.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct ChatsSettingsContent {
    /// Whether chat sessions are on. While they are off, bongos neither indexes chat records nor
    /// seeds the session types, and the chat commands are hidden.
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// Default width of the Chats list window, in pixels.
    ///
    /// Default: 720
    #[schemars(range(min = 100.0, max = 2000.0))]
    pub default_width: Option<f32>,
    /// Whether a dual-layout chat shows the prompts pane beside its terminal.
    ///
    /// Default: true
    pub prompt_pane: Option<bool>,
    /// Seconds without output after which a running chat counts as idle. Applies to the fallback
    /// only: a chat without reports, or a turn that ended unreported.
    ///
    /// Default: 60
    pub idle_after_secs: Option<u64>,
    /// Milliseconds between pasting a prompt into a chat and submitting it. Applies to the
    /// fallback only: a chat without reports, or a turn that ended unreported.
    ///
    /// Default: 100
    pub submit_delay_ms: Option<u64>,
    /// The directory of session types. Null means `~/.bongos/chat-types`.
    ///
    /// Default: null
    #[schemars(extend("x-kind" = "folder"))]
    pub types_dir: Option<String>,
    /// Whether running chats report their state to bongos over a private local socket (agent
    /// hooks). Set to false to fall back to estimating it from terminal output.
    ///
    /// Default: true
    pub channels: Option<bool>,
    /// The agent command lines.
    pub agents: Option<ChatAgentsContent>,
}

/// The agent CLIs chats can run.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct ChatAgentsContent {
    /// Claude Code.
    pub claude: Option<ChatAgentContent>,
}

/// How to run one agent CLI.
#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct ChatAgentContent {
    /// The program to run, looked up on `PATH` unless it is a path.
    #[schemars(extend("x-kind" = "command"))]
    pub command: Option<String>,
    /// Arguments added to every launch of the agent.
    ///
    /// Default: []
    pub extra_args: Option<Vec<String>>,
}

/// A repository a Work task can belong to.
#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct WorkRepositoryContent {
    /// The name tasks and projects use to refer to the repository.
    #[schemars(extend("x-kind" = "name"))]
    pub name: String,
    /// The path of the repository's primary checkout, such as `~/src/invoicing`.
    #[schemars(extend("x-kind" = "folder"))]
    pub path: String,
    /// A command that prepares a fresh worktree of the repository (installing dependencies, for
    /// example).
    ///
    /// Default: null
    #[schemars(extend("x-kind" = "command"))]
    pub setup_command: Option<String>,
    /// Whether merging a task's PR completes its ships todo.
    ///
    /// Default: true
    #[schemars(extend("default" = true))]
    pub merge_is_ship: Option<bool>,
    /// Whether the repository has deployments. When false, a new task defaults to the `pr-merge`
    /// kind instead of `pr-ship`.
    ///
    /// Default: true
    #[schemars(extend("default" = true))]
    pub deployments: Option<bool>,
    /// The template of branch names. `{slug}` stands for the task's slug.
    ///
    /// Default: "{slug}"
    #[schemars(extend("x-kind" = "template"))]
    #[schemars(extend("default" = "{slug}"))]
    pub branch_template: Option<String>,
    /// Where the worktrees of this repository's tasks go, as a path template like
    /// `work.default_worktree_root`.
    ///
    /// Default: null, which uses `work.default_worktree_root`
    #[schemars(extend("x-kind" = "template"))]
    pub worktree_root: Option<String>,
}

// An ExtendingVec in the settings can only accumulate new values.
//
// This is useful for things like private files where you only want
// to allow new values to be added.
//
// Consider using a HashMap<String, bool> instead of this type
// (like auto_install_extensions) so that user settings files can both add
// and remove values from the set.
#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExtendingVec<T>(pub Vec<T>);

impl<T> Into<Vec<T>> for ExtendingVec<T> {
    fn into(self) -> Vec<T> {
        self.0
    }
}
impl<T> From<Vec<T>> for ExtendingVec<T> {
    fn from(vec: Vec<T>) -> Self {
        ExtendingVec(vec)
    }
}

impl<T: Clone> merge_from::MergeFrom for ExtendingVec<T> {
    fn merge_from(&mut self, other: &Self) {
        self.0.extend_from_slice(other.0.as_slice());
    }
}

// A SaturatingBool in the settings can only ever be set to true,
// later attempts to set it to false will be ignored.
//
// Used by `disable_ai`.
#[derive(Debug, Default, Copy, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SaturatingBool(pub bool);

impl From<bool> for SaturatingBool {
    fn from(value: bool) -> Self {
        SaturatingBool(value)
    }
}

impl From<SaturatingBool> for bool {
    fn from(value: SaturatingBool) -> bool {
        value.0
    }
}

impl merge_from::MergeFrom for SaturatingBool {
    fn merge_from(&mut self, other: &Self) {
        self.0 |= other.0
    }
}

#[derive(
    Copy,
    Clone,
    Default,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    MergeFrom,
    JsonSchema,
    derive_more::FromStr,
)]
#[serde(transparent)]
pub struct DelayMs(pub u64);

impl From<u64> for DelayMs {
    fn from(n: u64) -> Self {
        Self(n)
    }
}

impl std::fmt::Display for DelayMs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}ms", self.0)
    }
}

#[cfg(test)]
mod base_keymap_tests {
    use super::*;

    const RETIRED: [&str; 5] = ["JetBrains", "Atom", "SublimeText", "TextMate", "Cursor"];

    #[test]
    fn retired_values_deserialize_but_are_not_offered() {
        for name in RETIRED {
            let parsed: BaseKeymapContent = serde_json::from_str(&format!("\"{name}\"")).unwrap();
            assert!(parsed.is_retired(), "{name}");
        }
        let variants = <BaseKeymapContent as strum::VariantArray>::VARIANTS;
        assert!(variants.iter().all(|variant| !variant.is_retired()));
        let names = <BaseKeymapContent as strum::VariantNames>::VARIANTS;
        assert_eq!(variants.len(), names.len());
        for name in RETIRED {
            assert!(!names.contains(&name), "{name}");
        }
        // Every offered value is a name that deserializes back to the same variant.
        for (variant, name) in variants.iter().zip(names) {
            let parsed: BaseKeymapContent = serde_json::from_str(&format!("\"{name}\"")).unwrap();
            assert_eq!(parsed, *variant);
        }

        let schema = schemars::schema_for!(BaseKeymapContent)
            .to_value()
            .to_string();
        for name in RETIRED {
            assert!(!schema.contains(name), "{name} in {schema}");
        }
        for name in names {
            assert!(schema.contains(name), "{name} missing from {schema}");
        }
    }
}

#[cfg(test)]
mod setup_settings_tests {
    use super::SettingsContent;

    #[test]
    fn setup_enabled_parses_and_is_unset_when_absent() {
        let content: SettingsContent =
            serde_json::from_str(r#"{ "setup": { "enabled": true } }"#).unwrap();
        assert_eq!(content.setup.and_then(|setup| setup.enabled), Some(true));

        let content: SettingsContent = serde_json::from_str(r#"{ "setup": {} }"#).unwrap();
        assert_eq!(content.setup.and_then(|setup| setup.enabled), None);

        let content: SettingsContent = serde_json::from_str("{}").unwrap();
        assert!(content.setup.is_none());
        assert!(
            !content
                .setup
                .and_then(|setup| setup.enabled)
                .unwrap_or(false)
        );
    }
}

#[cfg(test)]
mod runners_settings_tests {
    use super::SettingsContent;

    #[test]
    fn runners_section_parses_with_omitted_keys_unset() {
        let content: SettingsContent = serde_json::from_str(
            r#"{ "runners": { "enabled": true, "window_minutes": 60, "fold_finished_groups": true } }"#,
        )
        .unwrap();
        let runners = content.runners.unwrap();
        assert_eq!(runners.enabled, Some(true));
        assert_eq!(runners.window_minutes, Some(60));
        assert_eq!(runners.keep_finished_minutes, None);
        assert_eq!(runners.skew_tolerance_seconds, None);
        assert_eq!(runners.fold_finished_groups, Some(true));

        let content: SettingsContent = serde_json::from_str("{}").unwrap();
        assert!(content.runners.is_none());
    }
}

#[cfg(test)]
mod base_keymap_variant_tests {
    use super::BaseKeymapContent;

    #[test]
    fn the_kept_variant_list_is_exactly_four_in_order() {
        use strum::VariantArray as _;
        assert_eq!(
            BaseKeymapContent::VARIANTS,
            &[
                BaseKeymapContent::Emacs,
                BaseKeymapContent::Vim,
                BaseKeymapContent::VSCode,
                BaseKeymapContent::None
            ]
        );
    }
}

#[cfg(test)]
mod removed_dock_keys_tests {
    use crate::{ParseStatus, SettingsContent, fallible_options};

    /// A settings file written when panels had docks still loads: every dock key is ignored and
    /// the keys that remain keep their values.
    #[test]
    fn removed_dock_keys_still_load() {
        let text = r#"{
            "bottom_dock_layout": "full",
            "resize_all_panels_in_dock": ["left", "bottom"],
            "confirm_quit": true,
            "agent": { "dock": "left", "enabled": false },
            "collaboration_panel": { "dock": "right", "button": false, "default_width": 250 },
            "debugger": { "dock": "bottom", "button": false, "timeout": 1234 },
            "terminal": { "dock": "bottom", "copy_on_select": true },
            "project_panel": { "dock": "left", "default_width": 311 }
        }"#;
        let (content, status) = fallible_options::parse_json::<SettingsContent>(text);
        assert!(matches!(status, ParseStatus::Success), "{status:?}");
        let content = content.unwrap();
        assert_eq!(content.workspace.confirm_quit, Some(true));
        let agent = content.agent.unwrap();
        assert_eq!(agent.enabled, Some(false));
        assert_eq!(content.debugger.unwrap().timeout, Some(1234));
        assert_eq!(content.terminal.unwrap().copy_on_select, Some(true));
        assert_eq!(content.project_panel.unwrap().default_width, Some(311.0));
    }

    /// No settings type is named after a dock position: the settings JSON schema has no
    /// definition for one, and none for the removed dock side and bottom dock layout types.
    #[test]
    fn settings_schema_names_no_dock_type() {
        let schema = schemars::schema_for!(SettingsContent);
        let text = serde_json::to_string(&schema).unwrap();
        let definitions: Vec<&str> = ["DockPosition", "DockSide", "BottomDockLayout"]
            .into_iter()
            .filter(|name| {
                text.contains(&format!("\"{name}\"")) || text.contains(&format!("/{name}\""))
            })
            .collect();
        assert!(
            definitions.is_empty(),
            "the settings schema still defines {definitions:?}"
        );
        assert!(
            !text.contains("DockPosition"),
            "a schema name contains DockPosition"
        );
        // The check sees a definition when there is one.
        assert!(text.contains("HideMouseMode"));
    }
}

#[cfg(test)]
mod removed_repl_settings_tests {
    use super::SettingsContent;

    #[test]
    fn the_settings_schema_has_no_jupyter_or_repl_key() {
        let schema = schemars::schema_for!(SettingsContent);
        let json = serde_json::to_value(&schema).unwrap();
        let properties = json["properties"].as_object().unwrap();
        assert!(!properties.contains_key("jupyter"));
        assert!(!properties.contains_key("repl"));
        let text = json.to_string();
        assert!(!text.contains("JupyterContent"));
        assert!(!text.contains("ReplSettingsContent"));
    }

    #[test]
    fn a_settings_file_with_jupyter_and_repl_keys_still_parses() {
        let parsed = serde_json::from_str::<SettingsContent>(
            r#"{ "jupyter": { "enabled": true }, "repl": { "max_lines": 10 }, "helix_mode": true }"#,
        )
        .unwrap();
        assert_eq!(parsed.helix_mode, Some(true));
    }
}
