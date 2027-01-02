//! The Claude runner (feature 20, D7): one headless `claude -p` process per agent node try, in the
//! node's worktree, with the rendered prompt on stdin and the task context in an appended system
//! file.
//!
//! Every limit the node declares is handed to the CLI or enforced here, and a node that cannot be
//! enforced does not start: [`ClaudeRunner::new`] refuses a CLI that is missing, logged out, not
//! checked yet, or lacks a flag the runner needs ("Claude Code 2.1.0 lacks --json-schema; update
//! it"). The result is the `structured_output` of the final `result` event, else the last fenced
//! json block of its text ([`extract`]), checked against the node's schema with [`schema::validate`]
//! and [`schema::check`]; prose is never read for a result. Each try ends with the typed result or
//! one failure:
//!
//! - `time cap hit`: the engine's own timer on `max_minutes` stopped the process;
//! - `mcp server unavailable: <server>`: a server the node allows reported `failed` at init;
//! - `agent not installed or logged out`: the program is gone or the CLI says nobody is logged in;
//! - `permission denied: <tool>[: <command or path>]`: the first entry of `permission_denials`
//!   (redacted and cut, plus how many more) when the try ended without a valid result;
//! - `turn cap hit`, `cost cap hit`: the CLI stopped at `--max-turns` or `--max-budget-usd` (or,
//!   when the CLI has no budget flag, the cost passed the cap by the end);
//! - `agent exited nonzero`;
//! - `node output invalid`: no result, no structured result, or one that fails the schema.
//!
//! The process environment is cleared, then given only `PATH`, `HOME`, `LANG` and `TMPDIR` from
//! the base environment, the run's own edits (a lane run's variables among them, none for any
//! other run) and the node's `BONGOS_*` names ([`ENV_NAMES`]); no secret is added.
//!
//! Recorded against Claude Code 2.1.322: `--max-turns` and `--append-system-prompt-file` work but
//! are missing from `--help` ([`HIDDEN_FLAGS`]); `--allowedTools` only pre-approves tools, so the
//! runner also passes `--permission-prompts none` when the CLI lists it, which denies whatever
//! would have asked.
//!
//! While `confinement.agent_steps` is on the node carries an [`AgentJob`] and the CLI runs
//! confined (see [`crate::agent_confinement`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bongos_chat::model::{Agent, Capabilities, HiddenFlag, version_at_least};
use bongos_chat::{AgentCommand, Health, HealthState, find_program, fix_logged_out, fix_not_found};
use bongos_unattended_model::enforcement::{self, PolicyStart, SETTINGS_FLAG};
use bongos_unattended_model::policy::Mode as PolicyMode;
use bongos_unattended_model::secrets::SecretPatterns;
use bongos_unattended_model::usage;
use bongos_workflow_model::definition::{AgentKind, Node, OutputField};
use bongos_workflow_model::result::extract;
use bongos_workflow_model::{Definition, EnvEdit, Failure, FailureReason, NodeKey, Tokens, schema};
use serde_json::{Map, Value};

use crate::agent_confinement::{self, AgentJob, Running};
use crate::launch_extras::{
    self, BONGOS_SERVER, MCP_ALLOW, MCP_CONFIG_FILE, MCP_CONFIG_FLAG, NodeLaunchExtras,
    NodeLaunchExtrasOutput, NodeLaunchInfo,
};
use crate::mcp;
use crate::process::{NodeProcess, ProcessRecord, group_alive, stop_all};
use crate::runner_program::{SandboxProbe, os_sandbox_probe};
use crate::runtime::{AgentEnd, Finish, LimitStop};
use crate::tool_policy::StepPolicy;

/// The variables taken from the base environment; everything else in it is dropped.
pub const PASSED_ENV: &[&str] = &["PATH", "HOME", "LANG", "TMPDIR"];

/// The variables the runner sets for a node (D7). Feature 21 knows a workflow caller by
/// `BONGOS_RUN_ID`. A program of a run in more than one repository gets one more per repository,
/// `BONGOS_WORKTREE_<REPO>` ([`crate::repo_trees::worktree_variable`]), its run's tree there;
/// `BONGOS_WORKTREE` stays the primary's.
pub const ENV_NAMES: &[&str] = &[
    "BONGOS_RUN_ID",
    "BONGOS_RUN_NODE",
    "BONGOS_TASK_ID",
    "BONGOS_TASK_DIR",
    "BONGOS_WORKTREE",
    "BONGOS_NODE_RESULT",
];

/// The flags every node needs; a CLI without one of them is refused.
pub const REQUIRED_FLAGS: &[&str] = &[
    "--print",
    "--output-format",
    "--verbose",
    "--model",
    "--permission-mode",
    "--allowedTools",
    "--max-turns",
    "--json-schema",
    "--append-system-prompt-file",
    "--session-id",
];

/// Flags Claude Code accepts but leaves out of `--help` (checked on 2.1.322).
pub const HIDDEN_FLAGS: &[HiddenFlag] = &[
    HiddenFlag {
        flag: "--append-system-prompt-file",
        min_version: "2.1.319",
    },
    HiddenFlag {
        flag: "--max-turns",
        min_version: "2.1.322",
    },
];

/// The files a try writes in its directory.
pub const PROMPT_FILE: &str = "prompt.md";
pub const SYSTEM_FILE: &str = "system.md";
pub const STREAM_FILE: &str = "stream.jsonl";
pub const STDERR_FILE: &str = "stderr.log";
pub const RESULT_FILE: &str = "result.json";
/// The CLI settings file of a try under a tool-call policy: its `PreToolUse` hook, passed with
/// `--settings`.
pub const SETTINGS_FILE: &str = "claude-settings.json";

/// The settings file of the try whose record directory is `try_dir`.
pub fn settings_file(try_dir: &Path) -> PathBuf {
    try_dir.join(SETTINGS_FILE)
}

/// The agent defaults a node falls back to after its own settings and the definition's
/// `[defaults]`; the values of `workflows.agents` in the settings design (D19).
#[derive(Debug, Clone, PartialEq)]
pub struct AgentDefaults {
    pub model: String,
    pub permission_mode: String,
    pub max_turns: u32,
    pub max_cost_usd: f64,
    pub max_minutes: u32,
}

impl Default for AgentDefaults {
    fn default() -> Self {
        Self {
            model: "sonnet".to_string(),
            permission_mode: "acceptEdits".to_string(),
            max_turns: 40,
            max_cost_usd: 5.0,
            max_minutes: 30,
        }
    }
}

/// What one node may do and spend: its settings over the definition's defaults over
/// [`AgentDefaults`].
#[derive(Debug, Clone, PartialEq)]
pub struct NodeCaps {
    pub model: String,
    pub permission_mode: String,
    pub allowed_tools: Vec<String>,
    pub max_turns: u32,
    pub max_cost_usd: f64,
    pub max_minutes: u32,
    /// The engine's timer. `max_minutes` unless a test shortens it.
    pub max_time: Duration,
    /// The effort a routed try asks for (`--effort`); `None` passes none.
    pub effort: Option<String>,
}

impl NodeCaps {
    pub fn resolve(definition: &Definition, node: &Node, defaults: &AgentDefaults) -> Self {
        let own = &node.settings;
        let shared = &definition.defaults;
        let max_minutes = own
            .max_minutes
            .or(shared.max_minutes)
            .unwrap_or(defaults.max_minutes);
        Self {
            model: own
                .model
                .clone()
                .or_else(|| shared.model.clone())
                .unwrap_or_else(|| defaults.model.clone()),
            permission_mode: own
                .permission_mode
                .clone()
                .or_else(|| shared.permission_mode.clone())
                .unwrap_or_else(|| defaults.permission_mode.clone()),
            allowed_tools: own
                .allowed_tools
                .clone()
                .or_else(|| shared.allowed_tools.clone())
                .unwrap_or_default(),
            max_turns: own
                .max_turns
                .or(shared.max_turns)
                .unwrap_or(defaults.max_turns),
            max_cost_usd: own
                .max_cost_usd
                .or(shared.max_cost_usd)
                .unwrap_or(defaults.max_cost_usd),
            max_minutes,
            max_time: Duration::from_secs(u64::from(max_minutes) * 60),
            effort: None,
        }
    }

    /// The MCP servers the allowed tools name (`mcp__<server>__<tool>` or `mcp__<server>__*`).
    pub fn mcp_servers(&self) -> Vec<String> {
        let mut servers: Vec<String> = self
            .allowed_tools
            .iter()
            .filter_map(|tool| tool.strip_prefix("mcp__"))
            .filter_map(|rest| rest.split_once("__").map(|(server, _)| server.to_string()))
            .collect();
        servers.sort();
        servers.dedup();
        servers
    }
}

/// Everything one try needs, prepared by the engine: the caps, the declared output, the rendered
/// prompt and system text, and where it runs and records.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeNode {
    /// The git credential for the repository token bound to the node, if any: the hosted clone's
    /// stored helper names the bound variable, which the cleared environment must carry.
    pub git_credential: Option<crate::repo_access::GitCredential>,
    pub caps: NodeCaps,
    pub output: Vec<OutputField>,
    /// The node's compiled schema; every result is checked against it.
    pub schema: std::sync::Arc<bongos_workflow_model::OutputSchema>,
    /// The text of the schema file of the run's current definition revision, handed to the CLI
    /// with `--json-schema`. It is never read back to validate.
    pub schema_text: String,
    /// Servers `workflows.mcp_exclude` removes (`--disallowedTools mcp__<name>__*`).
    pub mcp_exclude: Vec<String>,
    /// The MCP servers discovered for Claude (`mcp::discover`); a start that allows one that is not
    /// here, or that is excluded, is refused naming it.
    pub mcp_installed: BTreeSet<String>,
    pub prompt: String,
    /// The task context appended to the system prompt (D6).
    pub system: String,
    /// The node's worktree: the process's working directory.
    pub worktree: PathBuf,
    /// The try's record directory (`nodes/<node>/<branch>/<pass>-<try>/`).
    pub try_dir: PathBuf,
    /// The workflow's name, for the launch seam.
    pub workflow: String,
    /// The project's files folder, for a run on a project (the launch seam).
    pub project: Option<PathBuf>,
    /// Whether the node declares an `outcome_channel`, which needs the `bongos` MCP server.
    pub outcome_channel: bool,
    pub task_id: String,
    pub task_dir: PathBuf,
    /// The workflow's `mcp_scope`: how far the node's MCP tools reach (the launch seam).
    pub mcp_scope: bongos_workflow_model::McpScope,
    /// The workflow declares graph edits of scope `own-subtree` (the launch seam).
    pub own_subtree_edits: bool,
    /// `BONGOS_NODE_RESULT`.
    pub node_result: PathBuf,
    /// The session the try runs in: a new one (`--session-id`) or one it resumes (`--resume`).
    pub session: Session,
    /// `unattended_runs.usage_limit_patterns`: the wording of an error result that marks a
    /// usage limit ([`usage::limit_from_stream`]).
    pub usage_limit_patterns: Vec<String>,
    /// What the step may write while `confinement.agent_steps` is on; `None` while it is off.
    pub confinement: Option<AgentJob>,
    /// The run's edits to the environment ([`crate::runtime::RunSetup::env_edits`]).
    pub env: Vec<EnvEdit>,
    /// `result = "fenced"`: the CLI gets no `--json-schema` and the result is the last fenced
    /// block of the answer.
    pub fenced: bool,
    /// The tool-call policy the try runs under while `unattended_runs.enabled` is on: its
    /// `policy.json` and the settings file with the `PreToolUse` hook are written into the try
    /// directory and the CLI gets `--settings`. `None` runs no hook.
    pub policy: Option<StepPolicy>,
    /// Set for a leaf a lane works ahead of its parent: the settings file also runs the
    /// work-ahead hook ([`WorkAheadHook`]), with or without a policy. `None` adds nothing.
    pub work_ahead: Option<WorkAheadHook>,
}

/// The work-ahead hook of a try: the program the CLI settings file runs as
/// `<program> --work-ahead-hook <try dir>` before each tool call and when the agent stops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkAheadHook {
    pub program: PathBuf,
}

/// The session one try runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Session {
    /// A new session with this id (a UUID), passed with `--session-id`.
    New(String),
    /// The session with this id, resumed with `--resume` (never `--fork-session`, which would
    /// make a new id).
    Resume(String),
}

impl Session {
    pub fn id(&self) -> &str {
        match self {
            Session::New(id) | Session::Resume(id) => id,
        }
    }
}

/// The Claude CLI as the runner uses it: the configured command (04's `chats.agents.claude`), the
/// program it resolved to, and its capabilities.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeCli {
    pub command: String,
    pub program: PathBuf,
    pub extra_args: Vec<String>,
    pub caps: Capabilities,
}

impl ClaudeCli {
    /// The CLI for a start, or why none may start: not installed, logged out, not checked yet, or
    /// a required flag missing. Every refusal is `agent not installed or logged out` with the fix
    /// text as detail; nothing runs unenforced.
    pub fn check(
        command: &AgentCommand,
        health: &Health,
        env: &BTreeMap<String, String>,
    ) -> Result<Self, Failure> {
        let refuse = |detail: String| {
            Failure::new(FailureReason::AgentNotInstalledOrLoggedOut, None, detail)
        };
        match &health.state {
            HealthState::NotFound => {
                return Err(refuse(fix_not_found(Agent::Claude, &command.command)));
            }
            HealthState::LoggedOut => {
                return Err(refuse(fix_logged_out(Agent::Claude, &command.command)));
            }
            HealthState::Unchecked | HealthState::Waiting | HealthState::Ready { .. } => {}
        }
        let Some(caps) = health.caps.clone() else {
            return Err(refuse(format!(
                "Claude Code was not checked yet, so its flags are unknown; {}",
                if health.fix.is_empty() {
                    "wait for the check or fix chats.agents.claude.command"
                } else {
                    &health.fix
                }
            )));
        };
        if let Some(flag) = missing_flag(&caps, REQUIRED_FLAGS) {
            return Err(refuse(lacks(&caps, flag)));
        }
        let program = find_program(&command.command, env)
            .ok_or_else(|| refuse(fix_not_found(Agent::Claude, &command.command)))?;
        Ok(Self {
            command: command.command.clone(),
            program,
            extra_args: command.extra_args.clone(),
            caps,
        })
    }

    /// Whether the CLI offers `flag`, in `--help` or as a known hidden flag of its version.
    pub fn has_flag(&self, flag: &str) -> bool {
        has_flag(&self.caps, flag)
    }

    /// The arguments of one try (D7), after the program: `-p --output-format stream-json
    /// --verbose --model --permission-mode [--allowedTools] [--disallowedTools] --max-turns
    /// [--max-budget-usd] --json-schema --append-system-prompt-file (--session-id | --resume)
    /// [--permission-prompts none]`, then the configured extra arguments.
    pub fn args(&self, node: &ClaudeNode, system_file: &Path) -> Vec<String> {
        self.args_with(node, system_file, None)
    }

    /// [`ClaudeCli::args`] for a launch the seam answered: `--mcp-config <file>` and
    /// `mcp__bongos__*` among the allowed tools, and the seam's own arguments before the
    /// configured extra ones. With `None` neither is added.
    pub fn args_with(
        &self,
        node: &ClaudeNode,
        system_file: &Path,
        bongos: Option<(&Path, &[String])>,
    ) -> Vec<String> {
        let caps = &node.caps;
        let mut args: Vec<String> = [
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--model",
            &caps.model,
            "--permission-mode",
            &caps.permission_mode,
        ]
        .iter()
        .map(|arg| arg.to_string())
        .collect();
        // Variadic: each tool is its own argument, so a pattern holding a comma or a space stays
        // whole. A flag always follows. An empty list gets no flag: the CLI would take the next
        // flag (`--max-turns`) for a tool name.
        let allow_bongos = bongos.is_some() && !caps.allowed_tools.iter().any(|t| t == MCP_ALLOW);
        if !caps.allowed_tools.is_empty() || allow_bongos {
            args.push("--allowedTools".to_string());
            args.extend(caps.allowed_tools.iter().cloned());
            if allow_bongos {
                args.push(MCP_ALLOW.to_string());
            }
        }
        if let Some((config, _)) = bongos {
            args.push(MCP_CONFIG_FLAG.to_string());
            args.push(config.to_string_lossy().into_owned());
        }
        if !node.mcp_exclude.is_empty() {
            args.push("--disallowedTools".to_string());
            args.extend(
                node.mcp_exclude
                    .iter()
                    .map(|server| format!("mcp__{server}__*")),
            );
        }
        if let Some(effort) = caps.effort.as_ref().filter(|_| self.has_flag("--effort")) {
            args.push("--effort".to_string());
            args.push(effort.clone());
        }
        args.push("--max-turns".to_string());
        args.push(caps.max_turns.to_string());
        if self.has_flag("--max-budget-usd") {
            args.push("--max-budget-usd".to_string());
            args.push(caps.max_cost_usd.to_string());
        }
        if !node.fenced {
            args.push("--json-schema".to_string());
            args.push(node.schema_text.clone());
        }
        args.push("--append-system-prompt-file".to_string());
        args.push(system_file.to_string_lossy().into_owned());
        match &node.session {
            Session::New(id) => {
                args.push("--session-id".to_string());
                args.push(id.clone());
            }
            Session::Resume(id) => {
                args.push("--resume".to_string());
                args.push(id.clone());
            }
        }
        if self.has_flag("--permission-prompts") {
            args.push("--permission-prompts".to_string());
            args.push("none".to_string());
        }
        if self.runs_hook(node) {
            args.push(SETTINGS_FLAG.to_string());
            args.push(settings_file(&node.try_dir).to_string_lossy().into_owned());
        }
        if let Some((_, extra)) = bongos {
            args.extend(extra.iter().cloned());
        }
        args.extend(self.extra_args.iter().cloned());
        args
    }

    /// Whether a try of `node` runs hooks: it has a policy or a work-ahead hook and the CLI takes
    /// a settings file. A policy in `enforce` mode never starts without one
    /// ([`Self::policy_refusal`]); a CLI without the flag runs a work-ahead try with no hook.
    pub fn runs_hook(&self, node: &ClaudeNode) -> bool {
        (node.policy.is_some() || node.work_ahead.is_some()) && self.has_flag(SETTINGS_FLAG)
    }

    /// Why a try of `node` may not start under its policy (fail closed, `enforce` mode only): an
    /// extra argument that would turn the hook off while any rule is in force, a CLI that
    /// takes no settings file, or no program to run as the hook.
    pub fn policy_refusal(&self, node: &ClaudeNode) -> Option<String> {
        let policy = node.policy.as_ref()?;
        if policy.mode() != PolicyMode::Enforce {
            return None;
        }
        if let Some(detail) =
            enforcement::extra_arg_refusal(policy.rules(), policy.mode(), &self.extra_args)
        {
            return Some(detail);
        }
        if !self.has_flag(SETTINGS_FLAG) {
            return Some(format!(
                "{}, so the workflow policy cannot be enforced",
                lacks(&self.caps, SETTINGS_FLAG).trim_end_matches("; update it")
            ));
        }
        if policy.hook_program.is_none() {
            return Some("the program of the policy hook is unknown".to_string());
        }
        None
    }
}

fn has_flag(caps: &Capabilities, flag: &str) -> bool {
    caps.has_flag(flag)
        || HIDDEN_FLAGS.iter().any(|hidden| {
            hidden.flag == flag && version_at_least(caps.version(), hidden.min_version)
        })
}

fn missing_flag<'a>(caps: &Capabilities, flags: &[&'a str]) -> Option<&'a str> {
    flags.iter().copied().find(|flag| !has_flag(caps, flag))
}

fn lacks(caps: &Capabilities, flag: &str) -> String {
    let version = if caps.version().is_empty() {
        "(unknown version)"
    } else {
        caps.version()
    };
    format!("Claude Code {version} lacks {flag}; update it")
}

/// The environment of a try: `PATH`, `HOME`, `LANG` and `TMPDIR` from `base` when set, the run's
/// edits, and the node's [`ENV_NAMES`]. Nothing else.
pub fn launch_env(
    base: &BTreeMap<String, String>,
    run: &str,
    key: &NodeKey,
    node: &ClaudeNode,
) -> BTreeMap<String, String> {
    let mut env = node_env(
        base,
        run,
        key,
        &NodeEnv {
            task_id: &node.task_id,
            task_dir: &node.task_dir,
            worktree: &node.worktree,
            node_result: &node.node_result,
            edits: &node.env,
            trees: &[],
        },
    );
    if let Some(credential) = &node.git_credential {
        crate::repo_access::add_credential_config(&mut env, credential);
    }
    env
}

/// The environment of a confined try: `env` plus `CLAUDE_CONFIG_DIR` set to `<HOME>/.claude`, so
/// the CLI writes only under that directory (a bound `~/.claude.json` fails on its lock and
/// temporary files in a read-only home). Without a `HOME` the variable is left unset.
pub(crate) fn confined_env(mut env: BTreeMap<String, String>) -> BTreeMap<String, String> {
    if let Some(home) = env.get("HOME").filter(|home| !home.is_empty()) {
        let dir = Path::new(home).join(".claude");
        env.insert(
            "CLAUDE_CONFIG_DIR".to_string(),
            dir.to_string_lossy().into_owned(),
        );
    }
    env
}

/// The per-node values behind [`ENV_NAMES`]; shared with the other runners.
pub(crate) struct NodeEnv<'a> {
    pub task_id: &'a str,
    pub task_dir: &'a Path,
    pub worktree: &'a Path,
    pub node_result: &'a Path,
    /// The run's edits, applied after the passed variables and before [`ENV_NAMES`], which no
    /// edit changes.
    pub edits: &'a [EnvEdit],
    /// The run's tree of each repository, by name, each set as its
    /// [`crate::repo_trees::worktree_variable`]; empty for a run in one repository.
    pub trees: &'a [(String, PathBuf)],
}

pub(crate) fn node_env(
    base: &BTreeMap<String, String>,
    run: &str,
    key: &NodeKey,
    node: &NodeEnv<'_>,
) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = base
        .iter()
        .filter(|(name, _)| PASSED_ENV.contains(&name.as_str()))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    apply_env_edits(&mut env, node.edits);
    let path = |path: &Path| path.to_string_lossy().into_owned();
    for (name, value) in [
        ("BONGOS_RUN_ID", run.to_string()),
        ("BONGOS_RUN_NODE", key.to_string()),
        ("BONGOS_TASK_ID", node.task_id.to_string()),
        ("BONGOS_TASK_DIR", path(node.task_dir)),
        ("BONGOS_WORKTREE", path(node.worktree)),
        ("BONGOS_NODE_RESULT", path(node.node_result)),
    ] {
        env.insert(name.to_string(), value);
    }
    for (repo, tree) in node.trees {
        env.insert(crate::repo_trees::worktree_variable(repo), path(tree));
    }
    // With sccache in use, hash paths relative to this node's tree, so trees at different
    // paths share cache entries. A value already set wins. Needs a recent sccache (0.12+,
    // unverified on runners).
    bongos_workflow_model::sccache::set_base_dirs(&mut env, node.worktree);
    env
}

/// Applies `edits` to `env` in order: `Set` replaces a variable, `Unset` removes it and
/// `PrependPath` puts its directories before the current `PATH`.
pub fn apply_env_edits(env: &mut BTreeMap<String, String>, edits: &[EnvEdit]) {
    for edit in edits {
        match edit {
            EnvEdit::Set { name, value } => {
                env.insert(name.clone(), value.clone());
            }
            // A secret read back from a record has no value: the variable is left as it is.
            EnvEdit::SetSecret { name, value, .. } => {
                if let Some(value) = value.get() {
                    env.insert(name.clone(), value.to_string());
                }
            }
            EnvEdit::Refused { .. } => {}
            EnvEdit::Unset { name } => {
                env.remove(name);
            }
            EnvEdit::PrependPath { dirs } => {
                let current = env.get("PATH").cloned().unwrap_or_default();
                let mut paths: Vec<PathBuf> = dirs.clone();
                // An empty entry would put the working directory on `PATH`.
                paths.extend(
                    std::env::split_paths(&current).filter(|path| !path.as_os_str().is_empty()),
                );
                if let Ok(joined) = std::env::join_paths(paths) {
                    env.insert("PATH".to_string(), joined.to_string_lossy().into_owned());
                }
            }
        }
    }
}

/// How one try ended, read from its stream: the typed result or the failure, with what it cost.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub outcome: Result<Value, Failure>,
    pub cost_usd: f64,
    pub turns: Option<u32>,
    pub session_id: Option<String>,
    /// The tokens of the result's `usage`.
    pub tokens: Option<Tokens>,
    /// The usage limit the try stopped at; its failure is then `UsageLimit`.
    pub limit: Option<LimitStop>,
    /// The session the try resumed could not be found or loaded, with what the CLI said.
    pub session_lost: Option<String>,
    /// The tools the agent was refused in a try that still ended with a valid result: recorded,
    /// not failed. Empty for any other try.
    pub recovered_denials: Vec<String>,
}

/// How a recovered denial is recorded among a finish's refusals, before the tool's name.
pub const RECOVERED_DENIAL: &str = "permission denied, recovered: ";

/// The most characters of a refused call's input (its command or path) a record keeps.
pub(crate) const MAX_DENIAL_CHARS: usize = bongos_unattended_model::secrets::MAX_LOGGED_CHARS;

/// What follows a refused call's input that was cut to [`MAX_DENIAL_CHARS`].
pub(crate) const DENIAL_CUT: &str = "… [cut]";

/// One entry of the result's `permission_denials` as it is recorded: the tool, then what the CLI
/// reported it was called with (a Bash `command`, a file tool's `file_path` or `path`), redacted
/// with the try's secret patterns as the policy hook's log lines are, and cut to
/// [`MAX_DENIAL_CHARS`]. The tool alone when the CLI reported no such input.
fn denial_text(denial: &Value, secrets: &SecretPatterns) -> String {
    let tool = denial
        .get("tool_name")
        .and_then(Value::as_str)
        .unwrap_or("unknown tool");
    let input = denial.get("tool_input");
    let called = ["command", "file_path", "path"]
        .iter()
        .find_map(|field| {
            input
                .and_then(|input| input.get(*field))
                .and_then(Value::as_str)
        })
        .filter(|called| !called.trim().is_empty());
    let Some(called) = called else {
        return tool.to_string();
    };
    let redacted = bongos_unattended_model::secrets::redact(called, secrets);
    let shown = if redacted.chars().count() > MAX_DENIAL_CHARS {
        let cut: String = redacted.chars().take(MAX_DENIAL_CHARS).collect();
        format!("{cut}{DENIAL_CUT}")
    } else {
        redacted
    };
    format!("{tool}: {shown}")
}

/// A finish's refusals: the sandbox's, then each recovered denial under [`RECOVERED_DENIAL`].
pub(crate) fn finish_refusals(sandbox: Vec<String>, recovered: &[String]) -> Vec<String> {
    sandbox
        .into_iter()
        .chain(
            recovered
                .iter()
                .map(|denial| format!("{RECOVERED_DENIAL}{denial}")),
        )
        .collect()
}

/// The runner name a Claude usage limit is recorded under.
pub const RUNNER_NAME: &str = "claude";

/// What the CLI says when the session it was asked to resume cannot be found or loaded.
const LOST_SESSION_WORDS: &[&str] = &[
    "no conversation found",
    "session not found",
    "could not find session",
    "failed to resume",
    "could not load session",
];

/// What [`classify`] needs to know about how the process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The process exited with this code.
    Code(i32),
    /// Killed by a signal, or its status could not be read.
    Abnormal,
    /// The engine's timer stopped it.
    TimedOut,
}

/// Reads a finished try's stream (`stream.jsonl`) and stderr into its outcome. Pure. Lines that
/// are not JSON are skipped. `budget_enforced` says whether the CLI got `--max-budget-usd`;
/// without it the cost cap is checked here, after the fact.
pub fn classify(
    key: &NodeKey,
    node: &ClaudeNode,
    command: &str,
    budget_enforced: bool,
    stream: &str,
    stderr: &str,
    exit: Exit,
) -> Outcome {
    let events: Vec<Value> = stream
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect();
    let init = events.iter().find(|event| {
        event.get("type").and_then(Value::as_str) == Some("system")
            && event.get("subtype").and_then(Value::as_str) == Some("init")
    });
    let result = events
        .iter()
        .rev()
        .find(|event| event.get("type").and_then(Value::as_str) == Some("result"));

    let session_id = result
        .or(init)
        .and_then(|event| event.get("session_id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let cost_usd = result
        .and_then(|result| result.get("total_cost_usd"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let turns = result
        .and_then(|result| result.get("num_turns"))
        .and_then(Value::as_u64)
        .map(|turns| turns as u32);
    let tokens = result
        .and_then(|result| result.get("usage"))
        .and_then(usage::tokens_of)
        .map(|(input, output, cache_read, cache_write)| Tokens {
            input,
            output,
            cache_read,
            cache_write,
        });
    let done = |outcome: Result<Value, Failure>| Outcome {
        outcome,
        cost_usd,
        turns,
        session_id: session_id.clone(),
        tokens,
        limit: None,
        session_lost: None,
        recovered_denials: Vec::new(),
    };
    let fail = |reason: FailureReason, detail: String| {
        done(Err(Failure::new(reason, Some(key.clone()), detail)))
    };

    // A usage limit first: the try waits for the reset instead of failing (D7).
    let exit_code = match exit {
        Exit::Code(code) => Some(code),
        Exit::Abnormal | Exit::TimedOut => None,
    };
    if let Some(limit) =
        usage::limit_from_stream(&events, stderr, exit_code, &node.usage_limit_patterns)
    {
        let resets_at = limit.resets_at.map(usage::rfc3339);
        let detail = match &resets_at {
            Some(reset) => format!("resets at {reset}"),
            None => "no reset time given".to_string(),
        };
        return Outcome {
            limit: Some(LimitStop {
                runner: RUNNER_NAME.to_string(),
                resets_at,
            }),
            ..fail(FailureReason::UsageLimit, detail)
        };
    }
    if let Session::Resume(id) = &node.session
        && let Some(said) = lost_session(result, stderr)
    {
        return Outcome {
            session_lost: Some(said.clone()),
            ..fail(
                FailureReason::AgentExitedNonzero,
                format!("session {id} could not be resumed: {said}"),
            )
        };
    }

    if exit == Exit::TimedOut {
        return fail(
            FailureReason::TimeCapHit,
            format!("stopped after {}", minutes(node.caps.max_time)),
        );
    }
    if let Some(server) = init.and_then(|init| unavailable_server(init, &node.caps)) {
        return fail(FailureReason::McpServerUnavailable, server);
    }

    // An overloaded or unreachable API is the environment's, not the task's: the run waits on
    // the network probe instead of counting a try.
    let errored = result.is_none_or(|result| {
        result
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    });
    if errored
        && exit != Exit::TimedOut
        && let Some(said) = api_outage(result, stderr)
    {
        return fail(FailureReason::NetworkUnavailable, said);
    }

    let Some(result) = result else {
        if says_logged_out(stderr) {
            return fail(
                FailureReason::AgentNotInstalledOrLoggedOut,
                fix_logged_out(Agent::Claude, command),
            );
        }
        if exit != Exit::Code(0) {
            return fail(FailureReason::AgentExitedNonzero, exit_detail(exit, stderr));
        }
        // A crash with no result is a task failure, not a fault of the definition.
        return fail(
            FailureReason::AgentExitedNonzero,
            "the agent ended without a result".to_string(),
        );
    };

    let is_error = result
        .get("is_error")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let text = result.get("result").and_then(Value::as_str).unwrap_or("");
    if is_error && (says_logged_out(text) || says_logged_out(stderr)) {
        return fail(
            FailureReason::AgentNotInstalledOrLoggedOut,
            fix_logged_out(Agent::Claude, command),
        );
    }
    // A denial fails a try that ends without a valid result, ahead of the reason it would
    // otherwise fail with; a valid result the agent reached anyway is kept, with the denials.
    let secrets = node
        .policy
        .as_ref()
        .map(|policy| SecretPatterns::compile(&policy.file.secret_patterns))
        .unwrap_or_default();
    let denied: Vec<String> = result
        .get("permission_denials")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|denial| denial_text(denial, &secrets))
        .collect();
    let fail = |reason: FailureReason, detail: String| match denied.as_slice() {
        [] => fail(reason, detail),
        [only] => fail(FailureReason::PermissionDenied, only.clone()),
        [first, rest @ ..] => fail(
            FailureReason::PermissionDenied,
            format!(
                "{first} (and {} more refused call{})",
                rest.len(),
                if rest.len() == 1 { "" } else { "s" }
            ),
        ),
    };
    let done = |value: Value| Outcome {
        recovered_denials: denied.clone(),
        ..done(Ok(value))
    };
    let subtype = result.get("subtype").and_then(Value::as_str).unwrap_or("");
    let terminal = result
        .get("terminal_reason")
        .and_then(Value::as_str)
        .unwrap_or("");
    if subtype == "error_max_turns" || terminal == "max_turns" {
        return fail(
            FailureReason::TurnCapHit,
            format!("max_turns {}", node.caps.max_turns),
        );
    }
    if subtype == "error_max_budget_usd"
        || terminal == "budget_exhausted"
        || (!budget_enforced && cost_usd > node.caps.max_cost_usd)
    {
        return fail(
            FailureReason::CostCapHit,
            format!(
                "spent ${cost_usd:.2} of max_cost_usd {}",
                node.caps.max_cost_usd
            ),
        );
    }
    if exit != Exit::Code(0) {
        return fail(FailureReason::AgentExitedNonzero, exit_detail(exit, stderr));
    }
    if is_error || subtype != "success" {
        let errors = result
            .get("errors")
            .and_then(Value::as_array)
            .map(|errors| {
                errors
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .unwrap_or_default();
        return fail(
            FailureReason::NodeOutputInvalid,
            format!("the agent ended with {subtype} {errors}")
                .trim()
                .to_string(),
        );
    }
    // The structured result, else the last fenced block of the answer (never its prose), checked
    // strictly against the schema. The engine-owned fields are kept beside the typed ones.
    let value = match extract(result.get("structured_output"), text) {
        Ok(value) => value,
        Err(error) => return fail(FailureReason::NodeOutputInvalid, error.to_string()),
    };
    if let Err(errors) = schema::validate(&node.schema, &value) {
        return fail(
            FailureReason::NodeOutputInvalid,
            schema::format_errors(&errors),
        );
    }
    // A result that reports a prerequisite owes no declared field: it is kept as given, and the
    // step parks until its rerun gives them.
    if schema::reports_prerequisite(&node.schema, &value) {
        let kept: Map<String, Value> = value
            .as_object()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, value)| !value.is_null())
            .collect();
        return done(Value::Object(kept));
    }
    let (engine, declared): (Map<String, Value>, Map<String, Value>) = value
        .as_object()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .partition(|(name, _)| name.starts_with(schema::ENGINE_FIELD_PREFIX));
    match schema::check(&node.schema, &Value::Object(declared)) {
        Ok(typed) => {
            let mut merged = typed.to_json();
            if let Value::Object(fields) = &mut merged {
                fields.extend(engine.into_iter().filter(|(_, value)| !value.is_null()));
            }
            done(merged)
        }
        Err(problems) => fail(FailureReason::NodeOutputInvalid, problems),
    }
}

/// The first server the node allows that the init event reports unusable.
fn unavailable_server(init: &Value, caps: &NodeCaps) -> Option<String> {
    let allowed = caps.mcp_servers();
    init.get("mcp_servers")?
        .as_array()?
        .iter()
        .filter(|server| {
            matches!(
                server.get("status").and_then(Value::as_str),
                Some("failed" | "needs-auth")
            )
        })
        .filter_map(|server| server.get("name").and_then(Value::as_str))
        .find(|name| allowed.iter().any(|allowed| allowed == name))
        .map(str::to_string)
}

/// What the CLI said when the session it was asked to resume could not be found or loaded:
/// the line of an error result or of stderr naming it; `None` for any other end.
fn lost_session(result: Option<&Value>, stderr: &str) -> Option<String> {
    if let Some(result) = result {
        let is_error = result
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let subtype = result.get("subtype").and_then(Value::as_str).unwrap_or("");
        if !is_error && subtype == "success" {
            return None;
        }
    }
    let text = result
        .and_then(|result| result.get("result"))
        .and_then(Value::as_str)
        .unwrap_or("");
    text.lines()
        .chain(stderr.lines())
        .map(str::trim)
        .find(|line| {
            let line = line.to_lowercase();
            LOST_SESSION_WORDS.iter().any(|words| line.contains(words))
        })
        .map(str::to_string)
}

/// The line of the result text or stderr that says the API was overloaded (529) or unreachable.
fn api_outage(result: Option<&Value>, stderr: &str) -> Option<String> {
    let text = result
        .and_then(|result| result.get("result"))
        .and_then(Value::as_str)
        .unwrap_or("");
    text.lines()
        .chain(stderr.lines())
        .map(str::trim)
        .find(|line| {
            let line = line.to_lowercase();
            line.contains("overloaded")
                || line.contains("api error: 529")
                || line.contains("cant reach the api")
                || line.contains("can't reach the api")
                || line.contains("cannot reach the api")
                || line.contains("eai_again")
        })
        .map(str::to_string)
}

/// Whether the CLI's text says it is logged out: not logged in, its key or token refused
/// (`authentication_error`, an HTTP 401 named as such or beside an auth word), or its OAuth
/// token expired or revoked.
pub(crate) fn says_logged_out(text: &str) -> bool {
    let text = text.to_lowercase();
    let http_401 = text.lines().any(line_says_401_refused);
    let oauth_dead = text.contains("oauth token")
        && ["expired", "revoked"]
            .iter()
            .any(|word| text.contains(word));
    text.contains("not logged in")
        || text.contains("invalid api key")
        || text.contains("please run /login")
        || text.contains("authentication_error")
        || http_401
        || oauth_dead
}

/// Whether one lowercased line has a standalone `401` (no letter or digit beside it) named as an
/// HTTP error (`http 401`, `status 401`, `error 401`, `error: 401`, `401 unauthorized`) or
/// beside an auth word.
fn line_says_401_refused(line: &str) -> bool {
    let bytes = line.as_bytes();
    line.match_indices("401").any(|(at, _)| {
        let before_ok = at == 0 || !bytes[at - 1].is_ascii_alphanumeric();
        let after_ok = bytes
            .get(at + 3)
            .is_none_or(|byte| !byte.is_ascii_alphanumeric());
        if !(before_ok && after_ok) {
            return false;
        }
        let head = &line[..at];
        ["http ", "status ", "error ", "error: "]
            .iter()
            .any(|prefix| head.ends_with(prefix))
            || line[at + 3..].trim_start().starts_with("unauthorized")
            || ["unauthorized", "authenticat", "invalid token", "api key"]
                .iter()
                .any(|word| line.contains(word))
    })
}

fn exit_detail(exit: Exit, stderr: &str) -> String {
    let status = match exit {
        Exit::Code(code) => format!("exit code {code}"),
        Exit::Abnormal | Exit::TimedOut => "killed".to_string(),
    };
    match stderr.lines().rev().find(|line| !line.trim().is_empty()) {
        Some(line) => format!("{status}: {}", line.trim()),
        None => status,
    }
}

/// How much of the end of stderr [`classify`] gets.
pub(crate) const STDERR_TAIL: u64 = 64 * 1024;

/// Reads a stream file line by line and keeps only what [`classify`] looks at: the first init
/// event, the last rate limit event and the last one that was not allowed, and the last result
/// event, so a long stream is never held in memory.
pub(crate) fn read_stream(path: &Path) -> String {
    let Ok(file) = File::open(path) else {
        return String::new();
    };
    let mut reader = std::io::BufReader::new(file);
    let (mut init, mut result): (Option<String>, Option<String>) = (None, None);
    let (mut limit, mut refused): (Option<String>, Option<String>) = (None, None);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match reader.read_until(b'\n', &mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let line = String::from_utf8_lossy(&buffer);
        let line = line.trim_end();
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match event.get("type").and_then(Value::as_str) {
            Some("result") => result = Some(line.to_string()),
            Some("rate_limit_event") => {
                let allowed = event
                    .get("rate_limit_info")
                    .and_then(|info| info.get("status"))
                    .and_then(Value::as_str)
                    .is_some_and(|status| usage::ALLOWED_STATUSES.contains(&status));
                if !allowed {
                    refused = Some(line.to_string());
                }
                limit = Some(line.to_string());
            }
            Some("system")
                if init.is_none()
                    && event.get("subtype").and_then(Value::as_str) == Some("init") =>
            {
                init = Some(line.to_string());
            }
            _ => {}
        }
    }
    let limits = match (refused, limit) {
        (Some(refused), Some(limit)) if refused != limit => vec![refused, limit],
        (refused, limit) => limit.or(refused).into_iter().collect(),
    };
    init.into_iter()
        .chain(limits)
        .chain(result)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The last `limit` bytes of a file (lossy UTF-8), or nothing when it cannot be read.
pub(crate) fn read_tail(path: &Path, limit: u64) -> String {
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let length = file.metadata().map_or(0, |metadata| metadata.len());
    if file
        .seek(SeekFrom::Start(length.saturating_sub(limit)))
        .is_err()
    {
        return String::new();
    }
    let mut bytes = Vec::new();
    if file.take(limit).read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

pub(crate) fn minutes(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds >= 60 && seconds.is_multiple_of(60) {
        format!("{} min", seconds / 60)
    } else {
        format!("{} s", duration.as_secs_f64())
    }
}

struct Try {
    run: String,
    key: NodeKey,
    try_number: u32,
    node: ClaudeNode,
    started: Instant,
    /// The confinement of a confined try, settled once its process group is gone.
    confined: Option<Running>,
    /// What the launch seam gave this try, kept while its process runs.
    _guard: Option<Box<dyn std::any::Any + Send>>,
    /// The policy it started under with the hook, for the proof at its end.
    policy: Option<PolicyStart>,
}

/// Runs Claude node tries: [`ClaudeRunner::start`], [`ClaudeRunner::poll`] and
/// [`ClaudeRunner::stop`] have the shape of the engine's [`Runner`](crate::runtime::Runner), which
/// dispatches agent nodes here.
pub struct ClaudeRunner {
    cli: ClaudeCli,
    base_env: BTreeMap<String, String>,
    probe: SandboxProbe,
    /// The launch seam of this runner; the wiring's
    /// ([`crate::extensions::EngineWiring::set_node_launch_extras`]) when `None`.
    extras: Option<Arc<dyn NodeLaunchExtras>>,
    /// Where the launch seam is read from when `extras` is `None`.
    wiring: Arc<crate::extensions::EngineWiring>,
    tries: Vec<(Try, NodeProcess)>,
}

impl ClaudeRunner {
    /// A runner for `cli`, whose processes get [`PASSED_ENV`] from `base_env`, with the real
    /// sandbox probe for confined tries.
    pub fn new(cli: ClaudeCli, base_env: BTreeMap<String, String>) -> Self {
        Self {
            cli,
            base_env,
            probe: os_sandbox_probe(),
            extras: None,
            wiring: Arc::default(),
            tries: Vec::new(),
        }
    }

    pub fn with_sandbox_probe(mut self, probe: SandboxProbe) -> Self {
        self.probe = probe;
        self
    }

    /// Reads the launch seam from `wiring`.
    pub fn with_wiring(mut self, wiring: Arc<crate::extensions::EngineWiring>) -> Self {
        self.wiring = wiring;
        self
    }

    /// Uses `extras` as the launch seam instead of the wiring's.
    pub fn with_launch_extras(mut self, extras: Arc<dyn NodeLaunchExtras>) -> Self {
        self.extras = Some(extras);
        self
    }

    /// What the launch seam answers for `node`: `None` when `workflows.mcp_exclude` names
    /// `bongos` (the seam is not asked), else the output or why the server is unavailable. A
    /// CLI without `--mcp-config` answers without asking the seam. Nothing is cached.
    fn ask_seam(
        &self,
        run: &str,
        key: &NodeKey,
        node: &ClaudeNode,
    ) -> Option<Result<NodeLaunchExtrasOutput, String>> {
        if node.mcp_exclude.iter().any(|name| name == BONGOS_SERVER) {
            return None;
        }
        if !self.cli.has_flag(MCP_CONFIG_FLAG) {
            return Some(Err(format!("claude lacks {MCP_CONFIG_FLAG}")));
        }
        let Some(seam) = self
            .extras
            .clone()
            .or_else(|| self.wiring.node_launch_extras())
        else {
            return Some(Err(launch_extras::NOT_REGISTERED.to_string()));
        };
        Some(seam.prepare(&NodeLaunchInfo {
            run: run.to_string(),
            node: key.clone(),
            workflow: node.workflow.clone(),
            task: node.task_id.clone(),
            project: node.project.clone(),
            mcp_scope: node.task_dir.clone(),
            scope: node.mcp_scope,
            own_subtree_edits: node.own_subtree_edits,
            try_dir: node.try_dir.clone(),
        }))
    }

    pub fn cli(&self) -> &ClaudeCli {
        &self.cli
    }

    /// Starts try `try_number` of `key`: writes the prompt and system files into the try
    /// directory, then spawns the CLI in the worktree with the prompt on stdin and its output
    /// captured in `stream.jsonl` and `stderr.log`. A confined try is wrapped in its sandbox
    /// first, and its system file gets the line naming what it may write.
    pub fn start(
        &mut self,
        run: &str,
        key: &NodeKey,
        try_number: u32,
        node: ClaudeNode,
    ) -> Result<ProcessRecord, Failure> {
        let refuse =
            |reason: FailureReason, detail: String| Failure::new(reason, Some(key.clone()), detail);
        let mut answer = self.ask_seam(run, key, &node);
        let availability = answer
            .as_ref()
            .map(|answer| answer.as_ref().map(|_| ()).map_err(String::clone));
        if node.outcome_channel
            && let Some(Err(reason)) = &availability
        {
            return Err(refuse(
                FailureReason::McpServerUnavailable,
                format!("needs the bongos MCP server: {reason}"),
            ));
        }
        if node.outcome_channel && availability.is_none() {
            return Err(refuse(
                FailureReason::McpServerUnavailable,
                "needs the bongos MCP server: excluded by workflows.mcp_exclude".to_string(),
            ));
        }
        mcp::check_start_with_seam(
            AgentKind::Claude,
            Some(key),
            &node.caps.allowed_tools,
            &node.mcp_installed,
            &node.mcp_exclude,
            availability.as_ref(),
        )?;
        if let Some(Err(reason)) = &availability {
            log::warn!(
                "workflows: {} starts without the bongos MCP server: {reason}",
                key.node
            );
        }
        if !node.mcp_exclude.is_empty() && !self.cli.has_flag("--disallowedTools") {
            return Err(refuse(
                FailureReason::AgentNotInstalledOrLoggedOut,
                lacks(&self.cli.caps, "--disallowedTools"),
            ));
        }
        if let Some(detail) = self.cli.policy_refusal(&node) {
            return Err(refuse(FailureReason::PolicyUnenforced, detail));
        }
        let io = |error: std::io::Error| {
            refuse(
                FailureReason::WorktreeUnavailable,
                format!("{}: {error}", node.try_dir.display()),
            )
        };
        fs::create_dir_all(&node.try_dir).map_err(io)?;
        let work_ahead = node.work_ahead.as_ref().map(|hook| hook.program.as_path());
        let policy_start = match &node.policy {
            Some(policy) if self.cli.runs_hook(&node) => {
                let Some(program) = &policy.hook_program else {
                    return Err(refuse(
                        FailureReason::PolicyUnenforced,
                        "the program of the policy hook is unknown".to_string(),
                    ));
                };
                Some(
                    enforcement::write_policy_files(
                        &node.try_dir,
                        &policy.file,
                        program,
                        work_ahead,
                        &settings_file(&node.try_dir),
                    )
                    .map_err(io)?,
                )
            }
            Some(_) => {
                log::warn!(
                    "workflows: {key} runs without its audit-mode policy hook: {}",
                    lacks(&self.cli.caps, SETTINGS_FLAG)
                );
                None
            }
            None => {
                if let Some(program) = work_ahead.filter(|_| self.cli.runs_hook(&node)) {
                    enforcement::write_work_ahead_settings(
                        &node.try_dir,
                        program,
                        &settings_file(&node.try_dir),
                    )
                    .map_err(io)?;
                }
                None
            }
        };
        let prompt_file = node.try_dir.join(PROMPT_FILE);
        let system_file = node.try_dir.join(SYSTEM_FILE);
        fs::write(&prompt_file, &node.prompt).map_err(io)?;
        let stdin = File::open(&prompt_file).map_err(io)?;
        let stdout = File::create(node.try_dir.join(STREAM_FILE)).map_err(io)?;
        let stderr = File::create(node.try_dir.join(STDERR_FILE)).map_err(io)?;

        let mut guard = None;
        let mut seam_env = Vec::new();
        let args = match answer.take() {
            Some(Ok(output)) => {
                // Private to the user, in the record directory: the node reads it, and it is
                // never a writable root of a confined node.
                let config = node.try_dir.join(MCP_CONFIG_FILE);
                write_private(&config, &output.config).map_err(io)?;
                guard = output.guard;
                seam_env = output.env;
                self.cli
                    .args_with(&node, &system_file, Some((&config, &output.args)))
            }
            _ => self.cli.args(&node, &system_file),
        };
        let mut env = launch_env(&self.base_env, run, key, &node);
        env.extend(seam_env);
        let (command, mut confined) = match &node.confinement {
            None => {
                fs::write(&system_file, &node.system).map_err(io)?;
                let mut command = Command::new(&self.cli.program);
                command
                    .args(args)
                    .current_dir(&node.worktree)
                    .env_clear()
                    .envs(env);
                (command, None)
            }
            Some(job) => {
                let env = confined_env(env);
                let prepared = agent_confinement::prepare(
                    job,
                    key,
                    &node.worktree,
                    &node.try_dir,
                    &self.probe,
                    self.cli.program.to_string_lossy().into_owned(),
                    args,
                    env,
                )?;
                let system = with_line(&node.system, &prepared.prompt_line);
                if let Err(error) = fs::write(&system_file, system) {
                    prepared.abandon();
                    return Err(io(error));
                }
                let command = prepared.command();
                (command, Some(prepared.start(key)?))
            }
        };
        let process = NodeProcess::spawn(
            command,
            Stdio::from(stdin),
            Stdio::from(stdout),
            Stdio::from(stderr),
        )
        .map_err(|error| {
            if let Some(confined) = confined.take() {
                confined.abandon();
            }
            let not_found = error
                .chain()
                .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
                .any(|error| error.kind() == std::io::ErrorKind::NotFound);
            if not_found && !node.worktree.is_dir() {
                refuse(
                    FailureReason::WorktreeUnavailable,
                    format!("{} is missing", node.worktree.display()),
                )
            } else if not_found {
                refuse(
                    FailureReason::AgentNotInstalledOrLoggedOut,
                    fix_not_found(Agent::Claude, &self.cli.command),
                )
            } else {
                refuse(FailureReason::AgentExitedNonzero, format!("{error:#}"))
            }
        })?;
        let record = process.record();
        self.tries.push((
            Try {
                run: run.to_string(),
                key: key.clone(),
                try_number,
                node,
                started: Instant::now(),
                confined,
                _guard: guard,
                policy: policy_start,
            },
            process,
        ));
        Ok(record)
    }

    /// The tries that ended since the last call, and those the time cap stopped.
    pub fn poll(&mut self) -> Vec<Finish> {
        let mut ended: Vec<(Try, NodeProcess, Exit)> = Vec::new();
        let mut index = 0;
        while index < self.tries.len() {
            let (entry, process) = &mut self.tries[index];
            let timed_out = entry.started.elapsed() >= entry.node.caps.max_time;
            if !process.has_exited() && !timed_out {
                index += 1;
                continue;
            }
            let (entry, mut process) = self.tries.remove(index);
            let exit = if process.has_exited() {
                match process.child().try_status() {
                    Ok(Some(status)) => status.code().map_or(Exit::Abnormal, Exit::Code),
                    _ => Exit::Abnormal,
                }
            } else {
                Exit::TimedOut
            };
            ended.push((entry, process, exit));
        }
        // One shared stop for the timed-out tries and for the exited ones whose group still has a
        // live member (background children must not outlive the node). A group with no live
        // member is left alone: its id may be reused.
        let mut stopping: Vec<NodeProcess> = Vec::new();
        let mut done: Vec<(Try, Exit)> = Vec::new();
        for (entry, process, exit) in ended {
            if exit == Exit::TimedOut || group_alive(process.record().pid) {
                stopping.push(process);
            }
            done.push((entry, exit));
        }
        stop_all(&mut stopping);
        done.into_iter()
            .map(|(entry, exit)| self.finish(entry, exit))
            .collect()
    }

    /// Stops these tries (one shared grace period); they are never reported by
    /// [`ClaudeRunner::poll`].
    pub fn stop(&mut self, tries: &[(String, NodeKey)]) {
        let (stopped, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.tries)
            .into_iter()
            .partition(|(entry, _)| {
                tries
                    .iter()
                    .any(|(run, key)| *run == entry.run && *key == entry.key)
            });
        self.tries = kept;
        let mut processes: Vec<NodeProcess> = Vec::new();
        let mut confined = Vec::new();
        for (entry, process) in stopped {
            processes.push(process);
            confined.extend(
                entry
                    .confined
                    .map(|running| (entry.key, entry.node.try_dir, running)),
            );
        }
        stop_all(&mut processes);
        // The process groups are gone: the work of each stopped try is imported all the same.
        for (key, try_dir, running) in confined {
            let settled = running.settle(&key, &output_files(&try_dir));
            if let Some(failure) = settled.failure {
                log::error!(
                    "workflows: the git of a stopped agent step: {}",
                    failure.detail
                );
            }
        }
    }

    /// The tries in flight, as `(run, key)`.
    pub fn in_flight(&self) -> Vec<(String, NodeKey)> {
        self.tries
            .iter()
            .map(|(entry, _)| (entry.run.clone(), entry.key.clone()))
            .collect()
    }

    fn finish(&self, mut entry: Try, exit: Exit) -> Finish {
        let settled = entry
            .confined
            .take()
            .map(|running| running.settle(&entry.key, &output_files(&entry.node.try_dir)))
            .unwrap_or_default();
        let mut classified = classify(
            &entry.key,
            &entry.node,
            &self.cli.command,
            self.cli.has_flag("--max-budget-usd"),
            &read_stream(&entry.node.try_dir.join(STREAM_FILE)),
            &read_tail(&entry.node.try_dir.join(STDERR_FILE), STDERR_TAIL),
            exit,
        );
        if let Some(failure) = settled.failure {
            classified.outcome = Err(failure);
        }
        if let Ok(result) = &classified.outcome {
            let path = entry.node.try_dir.join(RESULT_FILE);
            let text = serde_json::to_string_pretty(result).unwrap_or_default();
            if let Err(error) = fs::write(&path, text) {
                log::error!("workflows: could not write {}: {error}", path.display());
            }
        }
        Finish {
            run: entry.run,
            key: entry.key,
            try_number: entry.try_number,
            outcome: classified.outcome,
            cost_usd: classified.cost_usd,
            turns: classified.turns,
            elapsed_ms: entry.started.elapsed().as_millis() as u64,
            session_id: classified
                .session_id
                .or_else(|| Some(entry.node.session.id().to_string())),
            // The tools refused in a try that still ended well are recorded beside the
            // sandbox's refusals, so the run's log names them.
            confinement_refusals: finish_refusals(settled.refusals, &classified.recovered_denials),
            agent: AgentEnd {
                tokens: classified.tokens,
                limit: classified.limit,
                session_lost: classified.session_lost,
                policy: entry.policy,
            },
        }
    }
}

/// Writes `text` to `path` with mode 0600, replacing a file left by an earlier try.
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt as _;
    fs::remove_file(path).or_else(|error| match error.kind() {
        std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(error),
    })?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    options.open(path)?.write_all(text.as_bytes())
}

/// `system` with `line` appended on a line of its own.
pub(crate) fn with_line(system: &str, line: &str) -> String {
    if system.is_empty() {
        format!("{line}\n")
    } else if system.ends_with('\n') {
        format!("{system}{line}\n")
    } else {
        format!("{system}\n{line}\n")
    }
}

/// The files a try's CLI writes its output to, read for refused writes.
pub(crate) fn output_files(try_dir: &Path) -> Vec<PathBuf> {
    vec![try_dir.join(STREAM_FILE), try_dir.join(STDERR_FILE)]
}
