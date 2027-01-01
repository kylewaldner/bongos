use std::path::PathBuf;

use bongos_unattended_model::secrets::{self, PatternList};
use bongos_unattended_model::stop_list::StopList;
use bongos_workflow_model::unsandboxed::Mode;
use bongos_workflow_model::{Ceilings, Limits, SpreadLimit, ValidationContext};
use settings::{
    RegisterSetting, Settings, SettingsContent, UnattendedStopListSettingsContent,
    WorkflowUnsandboxed,
};

use crate::agent_confinement::AgentConfinementSettings;
use crate::reports::UnattendedRules;
use crate::runner_claude::AgentDefaults;
use crate::runner_program::ProgramSettings;

/// The `workflows` settings (user level only).
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct WorkflowsSettings {
    /// Whether workflows are on (the default). Enabling starts nothing by itself: no run starts,
    /// no process starts and nothing is written under `runs/` until a workflow is run. While
    /// false, bongos starts no run, loads no definition and every workflow command is hidden and
    /// only says "Workflows are off (workflows.enabled)".
    pub enabled: bool,
    /// The directory holding run and branch worktrees; `None` means
    /// `<repo>/.bongos-worktrees/.runs/`.
    pub worktrees_dir: Option<PathBuf>,
    /// The least free space, in MB, on the disk holding the run worktrees for a run to start.
    pub min_free_disk_mb: u64,
    /// Days after which finished runs are offered to `workflow: clear finished`.
    pub keep_finished_days: u64,
    /// The run, session and branch limits and the retry and width defaults.
    pub limits: Limits,
    /// How program nodes run and poll (`workflows.programs`, `workflows.poll_interval_minutes`,
    /// `workflows.wait_give_up_days`).
    pub programs: ProgramSettings,
    /// The caps an agent node falls back to (`workflows.agents`).
    pub agents: AgentDefaults,
    /// What a definition may declare at most (`workflows.ceilings`).
    pub ceilings: Ceilings,
    /// MCP servers agent nodes never get (`workflows.mcp_exclude`).
    pub mcp_exclude: Vec<String>,
    /// The directory holding workflow definitions; `None` means `~/.bongos/workflows`.
    pub definitions_dir: Option<PathBuf>,
    /// Whether agent steps run confined, and the state paths of each CLI (`confinement.*`).
    pub agent_confinement: AgentConfinementSettings,
    /// `unattended_runs.enabled`, read here for the engine's environment waits: while on, a
    /// node's environment failure waits instead of failing or being retried. On by default.
    pub env_waits: bool,
    /// `unattended_runs.usage_limit_patterns`: the wording of an agent's error result that marks
    /// a usage limit.
    pub usage_limit_patterns: Vec<String>,
    /// `unattended_runs.unattended.*`: the policy for an unattended run's questions, the bounds on
    /// questions, fix rounds and deletions, and the shipped stop list. Read only while
    /// `unattended_runs.enabled` is on.
    pub unattended_rules: UnattendedRules,
    /// The secret patterns the tool-call policy hook stops on: `project_repository.secret_patterns`
    /// and `unattended_runs.unattended.secret_patterns`, each named by its list.
    pub policy_secret_patterns: Vec<PatternList>,
    /// `github_lanes.fan_out_checks`: while on, validation lets a program node spread (the
    /// spread kinds and their limits are checked).
    pub fan_out_checks: bool,
    /// `workflows.project_writes`: whether workflows may write documents and push queue items
    /// (default true).
    pub project_writes: bool,
    /// `workflows.records`: whether workflows may append to and read the project's record logs
    /// (default true).
    pub records: bool,
    /// `workflows.record_limit_bytes`: the most bytes one record entry may hold, clamped to
    /// [`RECORD_LIMIT_BYTES_MIN`]..=[`RECORD_LIMIT_BYTES_MAX`] (default 65536).
    pub record_limit_bytes: u64,
    /// `workflows.fan_beside`: whether a spread fan-out may name side nodes that run beside its
    /// branches (default true).
    pub fan_beside: bool,
    /// `workflows.branch_files`: whether a node may declare `files` (default true).
    pub branch_files: bool,
    /// `workflows.scoped_tokens`: whether merge and push steps use the narrowest token a
    /// repository declares for them (default true).
    pub scoped_tokens: bool,
}

/// The default of `workflows.record_limit_bytes`.
pub const RECORD_LIMIT_BYTES_DEFAULT: u64 = 65536;
/// The least `workflows.record_limit_bytes`.
pub const RECORD_LIMIT_BYTES_MIN: u64 = 1024;
/// The most `workflows.record_limit_bytes`.
pub const RECORD_LIMIT_BYTES_MAX: u64 = 1_048_576;

/// The `workflows.record_limit_bytes` value clamped into range, and whether it was clamped.
pub fn clamp_record_limit_bytes(value: u64) -> (u64, bool) {
    let clamped = value.clamp(RECORD_LIMIT_BYTES_MIN, RECORD_LIMIT_BYTES_MAX);
    (clamped, clamped != value)
}

/// The most bytes the `fields` of one record may hold right now: `workflows.record_limit_bytes`
/// read at the call (the default while the setting is absent), never above the most a landing
/// accepts ([`bongos_project_repo_model::records::FIELDS_LIMIT_BOUNDS`]).
pub fn record_fields_limit(cx: &gpui::App) -> usize {
    use settings::Settings as _;
    let bytes = WorkflowsSettings::try_get(cx).map_or(RECORD_LIMIT_BYTES_DEFAULT, |settings| {
        settings.record_limit_bytes
    });
    let (bytes, _) = clamp_record_limit_bytes(bytes);
    let most = *bongos_project_repo_model::records::FIELDS_LIMIT_BOUNDS.end();
    usize::try_from(bytes).map_or(most, |bytes| bytes.min(most))
}

fn record_limit_bytes_from(value: Option<u64>) -> u64 {
    let value = value.unwrap_or(RECORD_LIMIT_BYTES_DEFAULT);
    let (clamped, was_clamped) = clamp_record_limit_bytes(value);
    if was_clamped {
        log::warn!(
            "workflows.record_limit_bytes is {value}, outside {RECORD_LIMIT_BYTES_MIN} to {RECORD_LIMIT_BYTES_MAX}; using {clamped}"
        );
    }
    clamped
}

impl WorkflowsSettings {
    /// What validation needs from the settings: the ceilings, the widest fan-out and whether
    /// programs may use the network. The installed MCP servers, the shipped programs and the
    /// definition directory are the caller's to fill.
    pub fn validation_context(
        &self,
        wiring: &crate::extensions::EngineWiring,
    ) -> ValidationContext {
        self.validation_context_with(wiring.spread_limit())
    }

    /// [`Self::validation_context`] with the spread limit given rather than read.
    pub fn validation_context_with(&self, limit: Option<SpreadLimit>) -> ValidationContext {
        ValidationContext {
            spread_limit: limit,
            spread_kinds: self.fan_out_checks,
            fan_beside: self.fan_beside,
            branch_files: self.branch_files,
            ceilings: self.ceilings.clone(),
            fan_out_width: self.limits.fan_out_width,
            loop_bound: Some(self.limits.loop_bound),
            allow_network: self.programs.allow_network,
            ..ValidationContext::default()
        }
    }
}

/// The values of `default.json`, for an engine made before the settings are read.
impl Default for WorkflowsSettings {
    fn default() -> Self {
        Self {
            agents: AgentDefaults::default(),
            ceilings: Ceilings::default(),
            mcp_exclude: Vec::new(),
            definitions_dir: None,
            enabled: true,
            worktrees_dir: None,
            min_free_disk_mb: 2048,
            keep_finished_days: 14,
            limits: Limits::default(),
            programs: ProgramSettings::default(),
            agent_confinement: AgentConfinementSettings {
                agent_steps: false,
                claude_state_paths: vec!["~/.claude".to_string()],
            },
            env_waits: true,
            project_writes: true,
            records: true,
            record_limit_bytes: RECORD_LIMIT_BYTES_DEFAULT,
            fan_beside: true,
            branch_files: true,
            scoped_tokens: true,
            usage_limit_patterns: ["usage limit", "rate limit", "limit reached", "resets at"]
                .iter()
                .map(|pattern| pattern.to_string())
                .collect(),
            unattended_rules: UnattendedRules::default(),
            fan_out_checks: true,
            policy_secret_patterns: vec![
                PatternList::new(
                    secrets::PROJECT_LIST,
                    &bongos_project_repo::DEFAULT_SECRET_PATTERNS.map(str::to_string),
                ),
                PatternList::new(secrets::UNATTENDED_LIST, &[]),
            ],
        }
    }
}

impl Settings for WorkflowsSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let workflows = content
            .workflows
            .clone()
            .expect("default.json defines `workflows`");
        let defaults = Limits::default();
        let program_defaults = ProgramSettings::default();
        let programs = workflows.programs.clone().unwrap_or_default();
        let agents = workflows.agents.clone().unwrap_or_default();
        let agent_defaults = AgentDefaults::default();
        let ceilings = workflows.ceilings.clone().unwrap_or_default();
        let ceiling_defaults = Ceilings::default();
        let confinement = content.confinement.clone().unwrap_or_default();
        let state_paths = confinement.agent_state_paths.unwrap_or_default();
        let rule_defaults = UnattendedRules::default();
        let limits = content
            .unattended_runs
            .as_ref()
            .and_then(|unattended| unattended.unattended.clone())
            .unwrap_or_default();
        let project_patterns = content
            .project_repository
            .as_ref()
            .and_then(|project| project.secret_patterns.clone())
            .unwrap_or_default();
        let unattended_patterns = limits.secret_patterns.clone().unwrap_or_default();
        Self {
            fan_out_checks: content
                .github_lanes
                .as_ref()
                .and_then(|lanes| lanes.fan_out_checks)
                .unwrap_or(true),
            project_writes: workflows.project_writes.unwrap_or(true),
            records: workflows.records.unwrap_or(true),
            fan_beside: workflows.fan_beside.unwrap_or(true),
            branch_files: workflows.branch_files.unwrap_or(true),
            scoped_tokens: workflows.scoped_tokens.unwrap_or(true),
            record_limit_bytes: record_limit_bytes_from(workflows.record_limit_bytes),
            policy_secret_patterns: vec![
                PatternList::new(secrets::PROJECT_LIST, &project_patterns),
                PatternList::new(secrets::UNATTENDED_LIST, &unattended_patterns),
            ],
            unattended_rules: UnattendedRules {
                ask: limits.policy.as_deref().map(str::trim) == Some("ask"),
                max_questions_per_node: limits
                    .max_questions_per_node
                    .unwrap_or(rule_defaults.max_questions_per_node),
                max_fix_rounds: limits
                    .max_fix_rounds
                    .unwrap_or(rule_defaults.max_fix_rounds),
                max_deletions: limits.max_deletions.unwrap_or(rule_defaults.max_deletions),
                stop_list: limits
                    .stop_list
                    .map(project_stop_list)
                    .unwrap_or(rule_defaults.stop_list),
            },
            env_waits: content
                .unattended_runs
                .as_ref()
                .and_then(|unattended| unattended.enabled)
                .unwrap_or(true),
            usage_limit_patterns: content
                .unattended_runs
                .as_ref()
                .and_then(|unattended| unattended.usage_limit_patterns.clone())
                .unwrap_or_default(),
            agent_confinement: AgentConfinementSettings {
                agent_steps: confinement.agent_steps.unwrap_or(false),
                claude_state_paths: state_paths.claude.unwrap_or_default(),
            },
            agents: AgentDefaults {
                model: agents
                    .claude
                    .and_then(|claude| claude.model)
                    .filter(|model| !model.trim().is_empty())
                    .unwrap_or(agent_defaults.model),
                permission_mode: agent_defaults.permission_mode,
                max_turns: agents.max_turns.unwrap_or(agent_defaults.max_turns).max(1),
                max_cost_usd: agents.max_cost_usd.unwrap_or(agent_defaults.max_cost_usd),
                max_minutes: agents
                    .max_minutes
                    .unwrap_or(agent_defaults.max_minutes)
                    .max(1),
            },
            ceilings: Ceilings {
                max_turns: ceilings.max_turns.unwrap_or(ceiling_defaults.max_turns),
                max_cost_usd: ceilings
                    .max_cost_usd
                    .unwrap_or(ceiling_defaults.max_cost_usd),
                max_minutes: ceilings.max_minutes.unwrap_or(ceiling_defaults.max_minutes),
                max_passes: ceilings.max_passes.unwrap_or(ceiling_defaults.max_passes),
                retries: ceilings.retries.unwrap_or(ceiling_defaults.retries),
                program_max_minutes: ceilings
                    .program_max_minutes
                    .unwrap_or(ceiling_defaults.program_max_minutes),
                spread_max_minutes: ceilings
                    .spread_max_minutes
                    .unwrap_or(ceiling_defaults.spread_max_minutes),
                allow_bypass_permissions: ceilings
                    .allow_bypass_permissions
                    .unwrap_or(ceiling_defaults.allow_bypass_permissions),
            },
            mcp_exclude: workflows.mcp_exclude.clone().unwrap_or_default(),
            definitions_dir: workflows
                .definitions_dir
                .clone()
                .filter(|dir| !dir.trim().is_empty())
                .map(PathBuf::from),
            enabled: workflows
                .enabled
                .expect("default.json defines `workflows.enabled`"),
            worktrees_dir: workflows
                .worktrees_dir
                .filter(|dir| !dir.trim().is_empty())
                .map(PathBuf::from),
            min_free_disk_mb: workflows
                .min_free_disk_mb
                .expect("default.json defines `workflows.min_free_disk_mb`"),
            keep_finished_days: workflows
                .keep_finished_days
                .expect("default.json defines `workflows.keep_finished_days`"),
            limits: Limits {
                max_concurrent_runs: workflows
                    .max_concurrent_runs
                    .unwrap_or(defaults.max_concurrent_runs)
                    .max(1),
                max_concurrent_sessions: workflows
                    .max_concurrent_sessions
                    .map(|sessions| sessions.max(1)),
                max_parallel_branches: workflows
                    .max_parallel_branches
                    .unwrap_or(defaults.max_parallel_branches)
                    .max(1),
                fan_out_width: workflows
                    .fan_out_width
                    .unwrap_or(defaults.fan_out_width)
                    .max(1),
                retries: workflows.retries.unwrap_or(defaults.retries),
                loop_bound: workflows.loop_bound.unwrap_or(defaults.loop_bound),
                run_max_cost_usd: workflows.run_max_cost_usd.filter(|cap| *cap > 0.0),
                place_spread: false,
            },
            programs: ProgramSettings {
                allow_network: programs
                    .allow_network
                    .unwrap_or(program_defaults.allow_network),
                python: programs.python.filter(|python| !python.trim().is_empty()),
                max_minutes: programs
                    .max_minutes
                    .unwrap_or(program_defaults.max_minutes)
                    .max(1),
                max_output_mb: programs
                    .max_output_mb
                    .unwrap_or(program_defaults.max_output_mb)
                    .max(1),
                poll_interval_minutes: workflows
                    .poll_interval_minutes
                    .unwrap_or(program_defaults.poll_interval_minutes)
                    .max(1),
                wait_give_up_days: workflows
                    .wait_give_up_days
                    .unwrap_or(program_defaults.wait_give_up_days),
                unsandboxed: programs
                    .unsandboxed
                    .map(unsandboxed_mode)
                    .unwrap_or(program_defaults.unsandboxed),
            },
        }
    }
}

/// The stop list of `unattended_runs.unattended.stop_list`: the shipped list with the project's
/// items added and its dropped editable items removed (a baked-in item is never dropped).
pub fn project_stop_list(setting: UnattendedStopListSettingsContent) -> StopList {
    let items = setting
        .items
        .unwrap_or_default()
        .into_iter()
        .map(|item| (item.id.trim().to_string(), item.text.trim().to_string()))
        .filter(|(id, _)| !id.is_empty());
    let dropped: Vec<String> = setting
        .drop
        .unwrap_or_default()
        .iter()
        .map(|id| id.trim().to_string())
        .collect();
    StopList::for_project(items, &dropped)
}

/// The model's mode for the `workflows.programs.unsandboxed` setting.
pub fn unsandboxed_mode(setting: WorkflowUnsandboxed) -> Mode {
    match setting {
        WorkflowUnsandboxed::Ask => Mode::Ask,
        WorkflowUnsandboxed::Refuse => Mode::Refuse,
        WorkflowUnsandboxed::Allow => Mode::Allow,
    }
}

#[cfg(test)]
mod spread_ceiling_tests {
    use super::*;
    use settings::RootUserSettings as _;

    fn from_default_json(spread: Option<u32>) -> WorkflowsSettings {
        let mut content =
            SettingsContent::parse_json_with_comments(&settings::default_settings()).unwrap();
        let ceilings = content
            .workflows
            .as_mut()
            .unwrap()
            .ceilings
            .get_or_insert_with(Default::default);
        ceilings.spread_max_minutes = spread;
        WorkflowsSettings::from_settings(&content)
    }

    #[test]
    fn spread_max_minutes_defaults_to_360() {
        assert_eq!(from_default_json(None).ceilings.spread_max_minutes, 360);
        let content =
            SettingsContent::parse_json_with_comments(&settings::default_settings()).unwrap();
        let declared = content.workflows.unwrap().ceilings.unwrap();
        assert_eq!(declared.spread_max_minutes, Some(360));
    }

    #[test]
    fn spread_max_minutes_override_applies() {
        assert_eq!(from_default_json(Some(45)).ceilings.spread_max_minutes, 45);
    }

    fn with_record_limit(limit: Option<u64>) -> WorkflowsSettings {
        let mut content =
            SettingsContent::parse_json_with_comments(&settings::default_settings()).unwrap();
        content.workflows.as_mut().unwrap().record_limit_bytes = limit;
        WorkflowsSettings::from_settings(&content)
    }

    #[test]
    fn record_limit_bytes_defaults_to_65536() {
        assert_eq!(with_record_limit(None).record_limit_bytes, 65536);
        let content =
            SettingsContent::parse_json_with_comments(&settings::default_settings()).unwrap();
        assert_eq!(content.workflows.unwrap().record_limit_bytes, Some(65536));
        assert_eq!(WorkflowsSettings::default().record_limit_bytes, 65536);
    }

    #[test]
    fn record_limit_bytes_override_applies() {
        assert_eq!(with_record_limit(Some(8192)).record_limit_bytes, 8192);
    }

    #[test]
    fn test_a_stray_codex_key_in_user_settings_is_ignored() {
        let mut content =
            SettingsContent::parse_json_with_comments(&settings::default_settings()).unwrap();
        let user = SettingsContent::parse_json_with_comments(
            r#"{
                "chats": { "agents": { "codex": { "command": "codex", "extra_args": [] } } },
                "confinement": { "agent_state_paths": {
                    "codex": ["/x/codex"],
                    "claude": ["/x/claude"]
                } }
            }"#,
        )
        .unwrap();
        settings::merge_from::MergeFrom::merge_from(&mut content, &user);
        let loaded = WorkflowsSettings::from_settings(&content);
        assert_eq!(
            loaded.agent_confinement.claude_state_paths,
            vec!["/x/claude".to_string()]
        );
    }

    #[test]
    fn record_limit_bytes_is_clamped_to_both_bounds() {
        assert_eq!(clamp_record_limit_bytes(10), (1024, true));
        assert_eq!(clamp_record_limit_bytes(1024), (1024, false));
        assert_eq!(clamp_record_limit_bytes(1_048_576), (1_048_576, false));
        assert_eq!(clamp_record_limit_bytes(5_000_000), (1_048_576, true));
        assert_eq!(with_record_limit(Some(0)).record_limit_bytes, 1024);
        assert_eq!(
            with_record_limit(Some(u64::MAX)).record_limit_bytes,
            1_048_576
        );
    }
}
