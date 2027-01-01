//! The workflow definition format: one TOML file with `schema = 1`.
//!
//! [`parse`] reads the text into a [`Definition`] and records the line of every node, route, field
//! and gate so later checks can name them. Unknown top-level, node and end keys are kept in
//! [`Definition::unknown_keys`] and reported by [`Definition::warnings`]; they are never errors, so
//! keys added by later features load today.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use bongos_definition_reader::LineIndex;
use serde::{Deserialize, Serialize};
use toml::Spanned;

use crate::branch_files::FileDecl;
use crate::failure::{FailureClass, FailureWait};
use crate::schema::OutputSchema;

pub const SCHEMA_VERSION: u32 = 1;

const TOP_LEVEL_KEYS: &[&str] = &[
    "schema",
    "name",
    "description",
    "start",
    "token",
    "dispatcher",
    "instances",
    "inputs",
    "defaults",
    "nodes",
    "ends",
    "graph_edits",
    "mcp_scope",
    "failure_reasons",
    "result",
    "verify",
    "judge",
    "heal",
];
const HEAL_KEYS: &[&str] = &[
    "enabled",
    "max_per_job",
    "same_key_limit",
    "fix_rounds",
    "timeout_minutes",
    "rerun",
    "review",
];
const HEAL_REVIEW_KEYS: &[&str] = &["rounds", "tier"];
const NODE_KEYS: &[&str] = &[
    "kind",
    "purpose",
    "prompt",
    "output",
    "output_schema",
    "routes",
    "join",
    "script",
    "language",
    "permissions",
    "gate",
    "use",
    "token",
    "with",
    "polls",
    "agent",
    "model",
    "permission_mode",
    "allowed_tools",
    "max_turns",
    "max_cost_usd",
    "max_minutes",
    "retries",
    "needs",
    "outcome_channel",
    "tier",
    "step_kind",
    "risk",
    "files",
];
const FILE_KEYS: &[&str] = &["name", "path", "optional", "max_bytes"];
const END_KEYS: &[&str] = &["kind", "outcomes", "reason"];

/// The shipped program node that runs a task's checks, named by `use`.
pub const CHECKS_PROGRAM: &str = "checks";
/// The `verdict` values of a checks node's fixed output.
pub const CHECKS_VERDICTS: [&str; 3] = ["pass", "fail", "no_verdict"];
/// The verdict of a checks node that could not decide; unrouted, it holds the run.
pub const NO_VERDICT: &str = "no_verdict";

/// The optional field of a checks node's output: the tests flaky reruns cleared in a
/// parameterized run, each `<check>: <key> (<item>)`.
pub const CHECKS_CLEARED: &str = "cleared";

/// The optional field of a checks node's output: the failing tests, each `<check>: <test>` or
/// `<check>: <test> (<slice>)`.
pub const CHECKS_FAILING_TESTS: &str = "failing_tests";
/// The optional field of a checks node's output: how many failing tests `failing_tests` left out.
pub const CHECKS_FAILING_TESTS_MORE: &str = "failing_tests_more";

/// The optional field of a checks node's output: the bounded tail of the captured output of the
/// failed checks' failing parts, each under a header naming the check, part and log path. Only
/// a failed node has it.
pub const CHECKS_FAILING_OUTPUT: &str = "failing_output";
/// The optional field of a checks node's output: the path of a copy of `failing_output` inside
/// the run's worktree, which an agent node can read. Only a failed node in a worktree has it.
pub const CHECKS_FAILING_OUTPUT_FILE: &str = "failing_output_file";

/// The optional `failing_output` field of a checks node's output, on `line`.
pub fn checks_failing_output_field(line: usize) -> OutputField {
    OutputField {
        name: CHECKS_FAILING_OUTPUT.to_string(),
        line,
        field_type: FieldType::Text,
        optional: true,
        outcome: None,
    }
}

/// The optional `failing_output_file` field of a checks node's output, on `line`.
pub fn checks_failing_output_file_field(line: usize) -> OutputField {
    OutputField {
        name: CHECKS_FAILING_OUTPUT_FILE.to_string(),
        line,
        field_type: FieldType::Text,
        optional: true,
        outcome: None,
    }
}

/// The optional `failing_tests` field of a checks node's output, on `line`.
pub fn checks_failing_tests_field(line: usize) -> OutputField {
    OutputField {
        name: CHECKS_FAILING_TESTS.to_string(),
        line,
        field_type: FieldType::List(ItemType::Text),
        optional: true,
        outcome: None,
    }
}

/// The optional `failing_tests_more` field of a checks node's output, on `line`.
pub fn checks_failing_tests_more_field(line: usize) -> OutputField {
    OutputField {
        name: CHECKS_FAILING_TESTS_MORE.to_string(),
        line,
        field_type: FieldType::Number,
        optional: true,
        outcome: None,
    }
}

/// The optional `cleared` field of a checks node's output, on `line`.
pub fn checks_cleared_field(line: usize) -> OutputField {
    OutputField {
        name: CHECKS_CLEARED.to_string(),
        line,
        field_type: FieldType::List(ItemType::Text),
        optional: true,
        outcome: None,
    }
}

/// The fixed output of a checks node, every field on `line`: the five required fields and the
/// optional `cleared`, `failing_tests`, `failing_tests_more`, `failing_output` and
/// `failing_output_file`. A checks node that declares no `output` gets this one when parsed; a
/// declared one must equal it, or the five required fields alone, to which parsing adds
/// `cleared`.
pub fn checks_output(line: usize) -> Vec<OutputField> {
    let field = |name: &str, field_type: FieldType| OutputField {
        name: name.to_string(),
        line,
        field_type,
        optional: false,
        outcome: None,
    };
    vec![
        field(
            "verdict",
            FieldType::Choice(CHECKS_VERDICTS.map(String::from).to_vec()),
        ),
        field("failing", FieldType::List(ItemType::Text)),
        field("scope", FieldType::Text),
        field("evidence", FieldType::List(ItemType::Text)),
        field("summary", FieldType::Text),
        checks_cleared_field(line),
        checks_failing_tests_field(line),
        checks_failing_tests_more_field(line),
        checks_failing_output_field(line),
        checks_failing_output_file_field(line),
    ]
}

/// The shipped program node that reads messages from a Slack conversation, named by `use`.
pub const SLACK_READ_PROGRAM: &str = "slack-read";
/// The shipped program node that posts one message to Slack, named by `use`.
pub const SLACK_POST_PROGRAM: &str = "slack-post";
/// The values of a `slack-read` node's `has_older`.
pub const SLACK_HAS_OLDER: [&str; 2] = ["yes", "no"];

fn fixed_field(line: usize, name: &str, field_type: FieldType) -> OutputField {
    OutputField {
        name: name.to_string(),
        line,
        field_type,
        optional: false,
        outcome: None,
    }
}

/// The fixed output of a `slack-read` node, every field on `line`: `messages` (the array of
/// message rows, oldest first, as data), `quoted` (the messages quoted as data for a prompt),
/// `count` and `has_older`.
pub fn slack_read_output(line: usize) -> Vec<OutputField> {
    vec![
        fixed_field(line, "messages", FieldType::Data),
        fixed_field(line, "quoted", FieldType::Text),
        fixed_field(line, "count", FieldType::Number),
        fixed_field(
            line,
            "has_older",
            FieldType::Choice(SLACK_HAS_OLDER.map(String::from).to_vec()),
        ),
    ]
}

/// The fixed output of a `slack-post` node, every field on `line`: the posted message's `link`,
/// its `channel` id and its `ts`.
pub fn slack_post_output(line: usize) -> Vec<OutputField> {
    vec![
        fixed_field(line, "link", FieldType::Text),
        fixed_field(line, "channel", FieldType::Text),
        fixed_field(line, "ts", FieldType::Text),
    ]
}

/// The fixed output of a `document-write` node, on `line`: `document`, the table of the landed
/// document's `path`, `commit` and `replaced`, as data.
pub fn document_write_output(line: usize) -> Vec<OutputField> {
    vec![fixed_field(line, "document", FieldType::Data)]
}

/// The fixed output of a `queue-push` node, every field on `line`: the pushed `item`'s reference
/// and `duplicate` (whether the push folded into an item already queued), as data.
pub fn queue_push_output(line: usize) -> Vec<OutputField> {
    vec![
        fixed_field(line, "item", FieldType::Text),
        fixed_field(line, "duplicate", FieldType::Data),
    ]
}

/// The fixed output of a `record-append` node, on `line`: `record`, the appended line's `seq` and
/// `at`, as data.
pub fn record_append_output(line: usize) -> Vec<OutputField> {
    vec![fixed_field(line, "record", FieldType::Data)]
}

/// The fixed output of a `record-read` node, every field on `line`: `records`, the lines read as
/// data, and their `count`.
pub fn record_read_output(line: usize) -> Vec<OutputField> {
    vec![
        fixed_field(line, "records", FieldType::Data),
        fixed_field(line, "count", FieldType::Number),
    ]
}

/// The fixed output of the shipped program `program`, when it has one.
pub fn fixed_output(program: &str, line: usize) -> Option<Vec<OutputField>> {
    match program {
        CHECKS_PROGRAM => Some(checks_output(line)),
        SLACK_READ_PROGRAM => Some(slack_read_output(line)),
        SLACK_POST_PROGRAM => Some(slack_post_output(line)),
        crate::validate::DOCUMENT_WRITE => Some(document_write_output(line)),
        crate::validate::QUEUE_PUSH => Some(queue_push_output(line)),
        crate::validate::RECORD_APPEND => Some(record_append_output(line)),
        crate::validate::RECORD_READ => Some(record_read_output(line)),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("line {line}: {message}")]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

/// A value with the line it was written on.
#[derive(Debug, Clone, PartialEq)]
pub struct Located<T> {
    pub value: T,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Definition {
    pub schema: u32,
    pub name: String,
    pub description: Option<String>,
    /// The first node. Always set on a definition that is not a dispatcher (parse requires it);
    /// a dispatcher has none.
    pub start: Option<Located<String>>,
    /// The name of the token of the run's repository every node asks for unless it names its own;
    /// a node start chooses its token by it while `workflows.scoped_tokens` is on.
    pub token: Option<Located<String>>,
    /// A dispatcher definition: it declares no nodes or ends and is never driven by the scheduler.
    pub dispatcher: bool,
    /// How many runs of this definition may be active at once in a project; `None` is no limit.
    /// A dispatcher's is always 1 (a written 0 is kept so validation reports it).
    pub instances: Option<u32>,
    /// The line `instances` was written on.
    pub instances_line: Option<usize>,
    pub inputs: Vec<Input>,
    pub defaults: Settings,
    pub nodes: Vec<Node>,
    pub ends: Vec<End>,
    pub unknown_keys: Vec<UnknownKey>,
    /// The `[graph_edits]` table; `None` when absent, which means [`Scope::None`].
    pub graph_edits: Option<GraphEditsDecl>,
    /// `mcp_scope`: how far the IDE MCP server's tools reach for this workflow's sessions.
    pub mcp_scope: McpScope,
    /// The `[failure_reasons]` table: reasons this workflow adds, in line order.
    pub failure_reasons: Vec<FailureReasonDecl>,
    /// How a Claude agent node hands its result back (`result`).
    pub result: ResultMode,
    /// The `[verify]` table: what checks an unattended run's success end besides the engine's
    /// own checks; `None` when absent.
    pub verify: Option<VerifyDecl>,
    /// `judge = true | false`: whether a judge reads an unattended run's success end after its
    /// checks passed; `None` when unset (the user setting `unattended_runs.judge` decides).
    pub judge: Option<bool>,
    /// The `[heal]` table: bounds a definition sets for healing its runs; `None` when absent.
    pub heal: Option<HealDecl>,
}

/// The reach of the IDE MCP server for a workflow's sessions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum McpScope {
    /// The run's own task (the default).
    #[default]
    Task,
    /// The run's whole project.
    Project,
}

impl McpScope {
    pub fn as_str(self) -> &'static str {
        match self {
            McpScope::Task => "task",
            McpScope::Project => "project",
        }
    }
}

/// How a node reports its outcome to the engine, from `outcome_channel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutcomeChannel {
    /// The node's session calls the `report_outcome` tool; a try that ends without a report
    /// fails.
    ReportOutcome,
}

impl OutcomeChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            OutcomeChannel::ReportOutcome => "report_outcome",
        }
    }
}

/// The `[heal]` table of a workflow: every key optional, none defaulted here.
#[derive(Debug, Clone, PartialEq)]
pub struct HealDecl {
    pub enabled: Option<Located<bool>>,
    pub max_per_job: Option<Located<u32>>,
    pub same_key_limit: Option<Located<u32>>,
    pub fix_rounds: Option<Located<u32>>,
    pub timeout_minutes: Option<Located<u32>>,
    pub rerun: Option<Located<bool>>,
    /// The `[heal.review]` table, located at its header.
    pub review: Option<Located<HealReviewDecl>>,
}

/// The `[heal.review]` table: every key optional, none defaulted here.
#[derive(Debug, Clone, PartialEq)]
pub struct HealReviewDecl {
    pub rounds: Option<Located<u32>>,
    pub tier: Option<Located<String>>,
}

#[derive(Deserialize)]
struct RawHeal {
    #[serde(default)]
    enabled: Option<Spanned<bool>>,
    #[serde(default)]
    max_per_job: Option<Spanned<u32>>,
    #[serde(default)]
    same_key_limit: Option<Spanned<u32>>,
    #[serde(default)]
    fix_rounds: Option<Spanned<u32>>,
    #[serde(default)]
    timeout_minutes: Option<Spanned<u32>>,
    #[serde(default)]
    rerun: Option<Spanned<bool>>,
    #[serde(default)]
    review: Option<Spanned<RawHealReview>>,
}

#[derive(Deserialize)]
struct RawHealReview {
    #[serde(default)]
    rounds: Option<Spanned<u32>>,
    #[serde(default)]
    tier: Option<Spanned<String>>,
}

fn convert_heal(decl: Spanned<RawHeal>, lines: &LineIndex) -> HealDecl {
    let raw = decl.into_inner();
    HealDecl {
        enabled: raw.enabled.map(|value| located(value, lines)),
        max_per_job: raw.max_per_job.map(|value| located(value, lines)),
        same_key_limit: raw.same_key_limit.map(|value| located(value, lines)),
        fix_rounds: raw.fix_rounds.map(|value| located(value, lines)),
        timeout_minutes: raw.timeout_minutes.map(|value| located(value, lines)),
        rerun: raw.rerun.map(|value| located(value, lines)),
        review: raw.review.map(|review| {
            let line = lines.line_of(&review);
            let review = review.into_inner();
            Located {
                value: HealReviewDecl {
                    rounds: review.rounds.map(|value| located(value, lines)),
                    tier: review.tier.map(|value| located(value, lines)),
                },
                line,
            }
        }),
    }
}

/// The `[verify]` table of a workflow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyDecl {
    /// `program = "<script>"`: a Python script, relative to the workflow's directory, run at a
    /// success end as a program step whose result names its `verdict` (`pass`, `fail` or
    /// `no_verdict`) and may give a `summary`.
    pub program: Option<String>,
    pub line: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawVerify {
    #[serde(default)]
    program: Option<String>,
}

/// How an agent's result reaches the engine (`result`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ResultMode {
    /// The CLI's structured output (`--json-schema`); the default.
    #[default]
    Structured,
    /// No `--json-schema`: the prompt ends with the schema and asks for one fenced json block.
    Fenced,
}

/// One reason declared in `[failure_reasons]`.
#[derive(Debug, Clone, PartialEq)]
pub struct FailureReasonDecl {
    pub name: String,
    pub line: usize,
    pub class: FailureClass,
    /// What an environment failure of this reason does; only valid with the environment class.
    pub wait: Option<FailureWait>,
}

/// Which tasks a workflow's graph edits may touch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// No graph edits (the default).
    None,
    /// The run's task and its descendants.
    OwnSubtree,
    /// Every task of the run's project.
    OwnProject,
    /// Exactly the projects listed in `projects`.
    Projects,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::None => "none",
            Scope::OwnSubtree => "own-subtree",
            Scope::OwnProject => "own-project",
            Scope::Projects => "projects",
        }
    }
}

/// When a node's graph edits land.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LandAt {
    /// At the end of each node (the default).
    Step,
    /// Once, when the run reaches a success end.
    RunEnd,
}

impl LandAt {
    pub fn as_str(self) -> &'static str {
        match self {
            LandAt::Step => "step",
            LandAt::RunEnd => "run-end",
        }
    }
}

/// The parsed `[graph_edits]` table.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphEditsDecl {
    /// The line of the `[graph_edits]` header.
    pub line: usize,
    pub scope: Located<Scope>,
    pub projects: Vec<Located<String>>,
    pub land_at: LandAt,
}

impl GraphEditsDecl {
    /// The sha256 (lowercase hex) of the table's canonical text, which does not depend on
    /// spacing, comments or key order in the file.
    pub fn digest(&self) -> String {
        use sha2::{Digest, Sha256};
        use std::fmt::Write;

        let mut text = format!("[graph_edits]\nscope = {:?}\n", self.scope.value.as_str());
        if !self.projects.is_empty() {
            let projects = self
                .projects
                .iter()
                .map(|project| format!("{:?}", project.value))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(text, "projects = [{projects}]");
        }
        let _ = writeln!(text, "land_at = {:?}", self.land_at.as_str());
        Sha256::digest(text.as_bytes())
            .iter()
            .fold(String::new(), |mut hex, byte| {
                let _ = write!(hex, "{byte:02x}");
                hex
            })
    }
}

impl Definition {
    pub fn node(&self, name: &str) -> Option<&Node> {
        self.nodes.iter().find(|node| node.name == name)
    }

    pub fn end(&self, name: &str) -> Option<&End> {
        self.ends.iter().find(|end| end.name == name)
    }

    /// The name of the first node; empty for a dispatcher.
    pub fn start_node(&self) -> &str {
        self.start.as_ref().map_or("", |start| start.value.as_str())
    }

    /// The line `start` was written on; 1 when there is none.
    pub fn start_line(&self) -> usize {
        self.start.as_ref().map_or(1, |start| start.line)
    }

    pub fn warnings(&self) -> Vec<Warning> {
        self.unknown_keys
            .iter()
            .map(|unknown| Warning {
                node: unknown.node.clone(),
                line: unknown.line,
                message: match &unknown.node {
                    Some(node) => format!("unknown key '{}' in '{node}'", unknown.key),
                    None => format!("unknown key '{}'", unknown.key),
                },
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Warning {
    pub node: Option<String>,
    pub line: usize,
    pub message: String,
}

/// A key this version does not know, kept with its value.
#[derive(Debug, Clone, PartialEq)]
pub struct UnknownKey {
    /// The node or end the key sits in; `None` for a top-level key.
    pub node: Option<String>,
    pub key: String,
    pub line: usize,
    pub value: toml::Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Input {
    pub name: String,
    pub line: usize,
    pub kind: InputType,
    pub from: String,
    pub required: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InputType {
    Text,
    Path,
    Number,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentKind {
    Claude,
}

/// What a step does, which model routing reads (`step_kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    Triage,
    EditDocs,
    EditCode,
    Review,
    Judge,
    Heal,
}

impl StepKind {
    pub fn as_str(self) -> &'static str {
        match self {
            StepKind::Triage => "triage",
            StepKind::EditDocs => "edit_docs",
            StepKind::EditCode => "edit_code",
            StepKind::Review => "review",
            StepKind::Judge => "judge",
            StepKind::Heal => "heal",
        }
    }
}

/// How much a step's mistakes cost, which model routing reads (`risk`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    Low,
    Normal,
    High,
}

impl Risk {
    pub fn as_str(self) -> &'static str {
        match self {
            Risk::Low => "low",
            Risk::Normal => "normal",
            Risk::High => "high",
        }
    }
}

/// The keys a node may set and `[defaults]` supplies to every node.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settings {
    pub agent: Option<AgentKind>,
    /// The definition names the retired `codex` agent kind; `agent` stays `None`.
    pub retired_agent: bool,
    pub model: Option<String>,
    pub permission_mode: Option<String>,
    pub allowed_tools: Option<Vec<String>>,
    pub max_turns: Option<u32>,
    pub max_cost_usd: Option<f64>,
    pub max_minutes: Option<u32>,
    pub retries: Option<u32>,
    /// The line each key was written on, for diagnostics.
    pub lines: SettingLines,
}

/// The line of each key of [`Settings`] that was set; `allowed_tools` has one line per entry.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SettingLines {
    pub agent: Option<usize>,
    pub model: Option<usize>,
    pub permission_mode: Option<usize>,
    pub allowed_tools: Vec<usize>,
    pub max_turns: Option<usize>,
    pub max_cost_usd: Option<usize>,
    pub max_minutes: Option<usize>,
    pub retries: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeKind {
    Agent,
    Program,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub name: String,
    pub line: usize,
    pub kind: Located<NodeKind>,
    pub purpose: Option<String>,
    pub prompt: Option<Located<String>>,
    pub script: Option<Located<String>>,
    pub language: Option<String>,
    /// The shipped program node named by `use`.
    pub use_node: Option<Located<String>>,
    /// The name of the token of the run's repository this node asks for, over the workflow's
    /// `token`; its start chooses the token by it while `workflows.scoped_tokens` is on.
    pub token: Option<Located<String>>,
    pub with: toml::Table,
    pub permissions: Option<Permissions>,
    pub output: Vec<OutputField>,
    /// `output_schema`: a schema file in the definition directory, instead of `output`.
    pub output_schema: Option<Located<String>>,
    /// The node's one result schema document, compiled at load. A node with `output_schema` holds
    /// an empty placeholder until the loader reads the file ([`crate::schema::document`]).
    pub schema: Arc<OutputSchema>,
    pub routes: Vec<Route>,
    pub join: Option<Join>,
    pub gate: Option<Gate>,
    pub polls: Option<Polls>,
    /// `needs`: the pools the node's try waits for before it starts, as written (a pool name, a
    /// `{ pool, mode, count }` table, or an array of them). The pools feature reads it; without
    /// it, validation refuses a node that has it, so it is never silently ignored.
    pub needs: Option<Located<toml::Value>>,
    /// `outcome_channel`: how the node reports its outcome; `None` when not declared.
    pub outcome_channel: Option<Located<OutcomeChannel>>,
    /// `tier`: a tier name of the routing table, or `auto` to let the rules choose.
    pub tier: Option<Located<String>>,
    /// `step_kind`: what the step does, for model routing.
    pub step_kind: Option<Located<StepKind>>,
    /// `risk`: how much the step's mistakes cost, for model routing.
    pub risk: Option<Located<Risk>>,
    /// `files`: the files the node collects from a fan-out's branches, in declared order. Empty
    /// when the key is absent or not an array of tables.
    pub files: Vec<FileDecl>,
    /// The line `files` was written on, when it was written (even when it holds nothing).
    pub files_line: Option<usize>,
    pub settings: Settings,
}

impl Node {
    /// Whether this is a program node running the shipped checks program.
    pub fn is_checks(&self) -> bool {
        self.kind.value == NodeKind::Program
            && self
                .use_node
                .as_ref()
                .is_some_and(|use_node| use_node.value == CHECKS_PROGRAM)
    }

    /// The program this node runs by `use`, when it is a program node with one.
    pub fn program(&self) -> Option<&str> {
        if self.kind.value != NodeKind::Program {
            return None;
        }
        self.use_node
            .as_ref()
            .map(|use_node| use_node.value.as_str())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Permissions {
    pub commands: Vec<String>,
    pub network: Vec<String>,
    pub mcp: Vec<String>,
    /// The line `permissions` was written on.
    #[serde(skip)]
    pub line: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Join {
    pub wait: JoinWait,
    /// The line `join` was written on.
    #[serde(skip)]
    pub line: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JoinWait {
    #[default]
    All,
    Any,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Gate {
    pub line: usize,
    pub when: GateWhen,
    pub question: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GateWhen {
    Before,
    After,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Polls {
    pub value: String,
    pub interval_minutes: Option<u32>,
    pub give_up_days: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OutputField {
    pub name: String,
    pub line: usize,
    pub field_type: FieldType,
    pub optional: bool,
    pub outcome: Option<Outcome>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FieldType {
    Choice(Vec<String>),
    Text,
    Path,
    Number,
    List(ItemType),
    /// Any other value of a file schema, kept as JSON in `result.json`: never routable, never an
    /// outcome and not editable. It cannot be declared in `output`.
    Data,
    /// A batch of graph operations (`{ "project"?, "ops": [...] }`), kept as JSON. It is never
    /// routable, an outcome or editable.
    GraphEdits,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemType {
    Text,
    Path,
    Number,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Pr,
    Document,
    Tasks,
    /// A pull request the run claims is merged: a success end checks it is (`gh pr view`).
    #[serde(rename = "merged_pr")]
    MergedPr,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Route {
    pub line: usize,
    pub when: Vec<Condition>,
    pub default: bool,
    pub to: Option<Target>,
    pub fan_out: Option<FanOut>,
    /// Runs each target of a `to` list as a spread of one node, instead of a branch. Only a
    /// list `to` takes it.
    pub spread: bool,
    pub max_passes: Option<u32>,
    pub on_bound: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Condition {
    pub field: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum Target {
    One(String),
    Many(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FanOut {
    pub over: String,
    pub to: String,
    pub width: Option<Width>,
    /// The narrowest an `auto` width may be chosen (1 when not set).
    #[serde(default)]
    pub min_width: Option<u32>,
    /// The widest an `auto` width may be chosen; required with `auto`.
    #[serde(default)]
    pub max_width: Option<u32>,
    /// Runs the branch's one node for every item as a spread, instead of a branch per item.
    #[serde(default)]
    pub spread: bool,
    /// What a spread does when its width is above the spread limit.
    #[serde(default)]
    pub over_limit: OverLimit,
    /// An output field of the fan's source node (a number or a list) that sizes an `auto` width.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    /// The fewest items per branch when sizing by `size`; needs `size`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_per_branch: Option<u32>,
    /// Side nodes that run once beside a spread fan, each joining the fan's join.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub beside: Vec<String>,
}

/// The width of a fan-out: a number, or the string "auto" for a width chosen at run time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Width {
    Fixed(u32),
    Auto,
}

impl Width {
    /// The number of a fixed width; `None` for `auto`.
    pub fn fixed(self) -> Option<u32> {
        match self {
            Width::Fixed(width) => Some(width),
            Width::Auto => None,
        }
    }
}

impl<'de> Deserialize<'de> for Width {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Number(u32),
            Text(String),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Number(width) => Ok(Width::Fixed(width)),
            Raw::Text(text) if text == "auto" => Ok(Width::Auto),
            Raw::Text(text) => Err(serde::de::Error::custom(format!(
                "fan_out.width must be a number or \"auto\", not \"{text}\""
            ))),
        }
    }
}

impl Serialize for Width {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Width::Fixed(width) => serializer.serialize_u32(*width),
            Width::Auto => serializer.serialize_str("auto"),
        }
    }
}

/// What a spread fan-out does when its declared width is above the spread limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OverLimit {
    /// Validation refuses the definition.
    #[default]
    Refuse,
    /// The definition validates; the excess items run inside the limit.
    Inside,
}

#[derive(Debug, Clone, PartialEq)]
pub struct End {
    pub name: String,
    pub line: usize,
    pub kind: EndKind,
    pub outcomes: Vec<Outcome>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EndKind {
    Success,
    Failure,
    /// The job hands itself back to the queue instead of failing.
    #[serde(rename = "give_back")]
    GiveBack,
}

#[derive(Deserialize)]
struct RawDefinition {
    schema: Spanned<u32>,
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    start: Option<Spanned<String>>,
    #[serde(default)]
    token: Option<Spanned<String>>,
    #[serde(default)]
    dispatcher: bool,
    #[serde(default)]
    instances: Option<Spanned<u32>>,
    #[serde(default)]
    inputs: HashMap<String, Spanned<RawInput>>,
    #[serde(default)]
    defaults: RawSettings,
    #[serde(default)]
    nodes: HashMap<String, Spanned<RawNode>>,
    #[serde(default)]
    ends: HashMap<String, Spanned<RawEnd>>,
    #[serde(default)]
    graph_edits: Option<Spanned<RawGraphEdits>>,
    #[serde(default)]
    mcp_scope: Option<Spanned<String>>,
    #[serde(default)]
    failure_reasons: HashMap<String, Spanned<RawFailureReason>>,
    #[serde(default)]
    result: Option<Spanned<String>>,
    #[serde(default)]
    verify: Option<Spanned<RawVerify>>,
    #[serde(default)]
    judge: Option<bool>,
    #[serde(default)]
    heal: Option<Spanned<RawHeal>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFailureReason {
    class: String,
    #[serde(default)]
    wait: Option<String>,
}

#[derive(Deserialize)]
struct RawGraphEdits {
    #[serde(default)]
    scope: Option<Spanned<String>>,
    #[serde(default)]
    projects: Option<Vec<Spanned<String>>>,
    #[serde(default)]
    land_at: Option<Spanned<String>>,
}

#[derive(Deserialize)]
struct RawInput {
    #[serde(rename = "type")]
    kind: InputType,
    from: String,
    #[serde(default = "default_true")]
    required: bool,
}

fn default_true() -> bool {
    true
}

/// The `agent` key as written: `claude`, or the retired `codex` (parsed so validation can say so).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum RawAgent {
    Claude,
    #[serde(rename = "codex")]
    Retired,
}

#[derive(Default, Deserialize)]
struct RawSettings {
    agent: Option<Spanned<RawAgent>>,
    model: Option<Spanned<String>>,
    permission_mode: Option<Spanned<String>>,
    allowed_tools: Option<Vec<Spanned<String>>>,
    max_turns: Option<Spanned<u32>>,
    max_cost_usd: Option<Spanned<f64>>,
    max_minutes: Option<Spanned<u32>>,
    retries: Option<Spanned<u32>>,
}

impl RawSettings {
    fn convert(self, lines: &LineIndex) -> Settings {
        fn split<T>(value: Option<Spanned<T>>, lines: &LineIndex) -> (Option<T>, Option<usize>) {
            match value {
                Some(value) => {
                    let line = lines.line_of(&value);
                    (Some(value.into_inner()), Some(line))
                }
                None => (None, None),
            }
        }
        let (raw_agent, agent_line) = split(self.agent, lines);
        let agent = match raw_agent {
            Some(RawAgent::Claude) => Some(AgentKind::Claude),
            Some(RawAgent::Retired) | None => None,
        };
        let retired_agent = raw_agent == Some(RawAgent::Retired);
        let (model, model_line) = split(self.model, lines);
        let (permission_mode, permission_mode_line) = split(self.permission_mode, lines);
        let (max_turns, max_turns_line) = split(self.max_turns, lines);
        let (max_cost_usd, max_cost_usd_line) = split(self.max_cost_usd, lines);
        let (max_minutes, max_minutes_line) = split(self.max_minutes, lines);
        let (retries, retries_line) = split(self.retries, lines);
        let tool_lines = self
            .allowed_tools
            .iter()
            .flatten()
            .map(|tool| lines.line_of(tool))
            .collect();
        let allowed_tools = self
            .allowed_tools
            .map(|tools| tools.into_iter().map(Spanned::into_inner).collect());
        Settings {
            agent,
            retired_agent,
            model,
            permission_mode,
            allowed_tools,
            max_turns,
            max_cost_usd,
            max_minutes,
            retries,
            lines: SettingLines {
                agent: agent_line,
                model: model_line,
                permission_mode: permission_mode_line,
                allowed_tools: tool_lines,
                max_turns: max_turns_line,
                max_cost_usd: max_cost_usd_line,
                max_minutes: max_minutes_line,
                retries: retries_line,
            },
        }
    }
}

#[derive(Deserialize)]
struct RawNode {
    kind: Spanned<NodeKind>,
    purpose: Option<String>,
    prompt: Option<Spanned<String>>,
    script: Option<Spanned<String>>,
    language: Option<String>,
    #[serde(rename = "use")]
    use_node: Option<Spanned<String>>,
    token: Option<Spanned<String>>,
    #[serde(default)]
    with: toml::Table,
    permissions: Option<Spanned<Permissions>>,
    #[serde(default)]
    output: HashMap<String, Spanned<RawField>>,
    output_schema: Option<Spanned<String>>,
    #[serde(default)]
    routes: Vec<Spanned<RawRoute>>,
    join: Option<Spanned<Join>>,
    gate: Option<Spanned<RawGate>>,
    polls: Option<Polls>,
    needs: Option<Spanned<toml::Value>>,
    outcome_channel: Option<Spanned<String>>,
    tier: Option<Spanned<String>>,
    step_kind: Option<Spanned<StepKind>>,
    risk: Option<Spanned<Risk>>,
    files: Option<Spanned<RawFiles>>,
    agent: Option<Spanned<RawAgent>>,
    model: Option<Spanned<String>>,
    permission_mode: Option<Spanned<String>>,
    allowed_tools: Option<Vec<Spanned<String>>>,
    max_turns: Option<Spanned<u32>>,
    max_cost_usd: Option<Spanned<f64>>,
    max_minutes: Option<Spanned<u32>>,
    retries: Option<Spanned<u32>>,
}

/// The `files` value of a node. Any shape loads: a value that is not an array keeps no entries.
#[derive(Default)]
struct RawFiles(Vec<Spanned<toml::Value>>);

impl<'de> Deserialize<'de> for RawFiles {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};

        struct FilesVisitor;

        impl<'de> Visitor<'de> for FilesVisitor {
            type Value = RawFiles;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("any value")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<RawFiles, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = seq.next_element::<Spanned<toml::Value>>()? {
                    entries.push(entry);
                }
                Ok(RawFiles(entries))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<RawFiles, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(RawFiles::default())
            }

            fn visit_str<E>(self, _: &str) -> Result<RawFiles, E> {
                Ok(RawFiles::default())
            }

            fn visit_i64<E>(self, _: i64) -> Result<RawFiles, E> {
                Ok(RawFiles::default())
            }

            fn visit_u64<E>(self, _: u64) -> Result<RawFiles, E> {
                Ok(RawFiles::default())
            }

            fn visit_f64<E>(self, _: f64) -> Result<RawFiles, E> {
                Ok(RawFiles::default())
            }

            fn visit_bool<E>(self, _: bool) -> Result<RawFiles, E> {
                Ok(RawFiles::default())
            }
        }

        deserializer.deserialize_any(FilesVisitor)
    }
}

fn convert_files(raw: RawFiles, lines: &LineIndex) -> Vec<FileDecl> {
    raw.0
        .into_iter()
        .map(|entry| {
            let line = lines.line_of(&entry);
            let toml::Value::Table(table) = entry.into_inner() else {
                return FileDecl {
                    line,
                    ..FileDecl::default()
                };
            };
            let text = |key: &str| {
                table
                    .get(key)
                    .and_then(toml::Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            FileDecl {
                name: text("name"),
                path: text("path"),
                optional: table
                    .get("optional")
                    .and_then(toml::Value::as_bool)
                    .unwrap_or(false),
                max_bytes: table
                    .get("max_bytes")
                    .and_then(toml::Value::as_integer)
                    .and_then(|bytes| u64::try_from(bytes).ok()),
                line,
                unknown: table
                    .keys()
                    .filter(|key| !FILE_KEYS.contains(&key.as_str()))
                    .cloned()
                    .collect(),
            }
        })
        .collect()
}

#[derive(Deserialize)]
struct RawGate {
    when: GateWhen,
    question: String,
}

#[derive(Deserialize)]
struct RawField {
    #[serde(rename = "type")]
    field_type: RawFieldType,
    values: Option<Vec<String>>,
    of: Option<ItemType>,
    #[serde(default)]
    optional: bool,
    outcome: Option<Outcome>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum RawFieldType {
    #[serde(rename = "graph_edits")]
    GraphEdits,
    Choice,
    Text,
    Path,
    Number,
    List,
}

#[derive(Deserialize)]
struct RawRoute {
    #[serde(default)]
    when: BTreeMap<String, String>,
    #[serde(default)]
    default: bool,
    to: Option<Target>,
    fan_out: Option<FanOut>,
    #[serde(default)]
    spread: bool,
    max_passes: Option<u32>,
    on_bound: Option<String>,
}

#[derive(Deserialize)]
struct RawEnd {
    kind: EndKind,
    #[serde(default)]
    outcomes: Vec<Outcome>,
    reason: Option<String>,
}

fn parse_error(
    lines: &LineIndex,
    span: Option<std::ops::Range<usize>>,
    message: impl Into<String>,
) -> ParseError {
    ParseError {
        line: lines.of(span),
        message: message.into(),
    }
}

/// Parses a definition file. Errors name the line they were found on.
pub fn parse(text: &str) -> Result<Definition, ParseError> {
    let lines = LineIndex::new(text);
    let raw: RawDefinition =
        toml::from_str(text).map_err(|error| parse_error(&lines, error.span(), error.message()))?;

    if raw.schema.get_ref() != &SCHEMA_VERSION {
        return Err(parse_error(
            &lines,
            Some(raw.schema.span()),
            format!(
                "unsupported schema {}; this version reads schema {SCHEMA_VERSION}",
                raw.schema.get_ref()
            ),
        ));
    }

    let table: toml::Table =
        toml::from_str(text).map_err(|error| parse_error(&lines, error.span(), error.message()))?;
    let unknown_keys = unknown_keys(text, &table, &lines)?;

    let mut inputs = raw
        .inputs
        .into_iter()
        .map(|(name, input)| {
            let line = lines.line_of(&input);
            (
                input.span().start,
                Input {
                    name,
                    line,
                    kind: input.get_ref().kind,
                    from: input.get_ref().from.clone(),
                    required: input.get_ref().required,
                },
            )
        })
        .collect::<Vec<_>>();
    inputs.sort_by_key(|(start, _)| *start);

    let mut nodes = Vec::new();
    for (name, node) in raw.nodes {
        let start = node.span().start;
        nodes.push((start, convert_node(name, node, &lines)?));
    }
    nodes.sort_by_key(|(start, _)| *start);

    let mut ends = raw
        .ends
        .into_iter()
        .map(|(name, end)| {
            let line = lines.line_of(&end);
            let start = end.span().start;
            let end = end.into_inner();
            (
                start,
                End {
                    name,
                    line,
                    kind: end.kind,
                    outcomes: end.outcomes,
                    reason: end.reason,
                },
            )
        })
        .collect::<Vec<_>>();
    ends.sort_by_key(|(start, _)| *start);

    if raw.start.is_none() && !raw.dispatcher {
        return Err(parse_error(&lines, None, "missing field `start`"));
    }
    let instances_line = raw.instances.as_ref().map(|value| lines.line_of(value));
    let mut instances = raw.instances.map(Spanned::into_inner);
    // "A lane-using workflow is limited to one": a dispatcher's limit is 1 whatever is written,
    // but a written 0 stays so validation reports it.
    if raw.dispatcher && instances != Some(0) {
        instances = Some(1);
    }

    let graph_edits = raw
        .graph_edits
        .map(|decl| convert_graph_edits(decl, &lines))
        .transpose()?;

    let mcp_scope = match raw.mcp_scope {
        None => McpScope::Task,
        Some(scope) => {
            let scope = located(scope, &lines);
            match scope.value.as_str() {
                "task" => McpScope::Task,
                "project" => McpScope::Project,
                other => {
                    return Err(ParseError {
                        line: scope.line,
                        message: format!("unknown mcp_scope '{other}'; use task or project"),
                    });
                }
            }
        }
    };

    let mut failure_reasons = raw
        .failure_reasons
        .into_iter()
        .map(|(name, decl)| convert_failure_reason(name, decl, &lines))
        .collect::<Result<Vec<_>, _>>()?;
    failure_reasons.sort_by_key(|decl| (decl.line, decl.name.clone()));

    let result = match raw.result.as_ref().map(|mode| mode.get_ref().as_str()) {
        None | Some("structured") => ResultMode::Structured,
        Some("fenced") => ResultMode::Fenced,
        Some(other) => {
            let line = raw.result.as_ref().map_or(1, |mode| lines.line_of(mode));
            return Err(ParseError {
                line,
                message: format!("unknown result '{other}'; use structured or fenced"),
            });
        }
    };

    let verify = raw.verify.map(|decl| {
        let line = lines.line_of(&decl);
        VerifyDecl {
            program: decl
                .into_inner()
                .program
                .filter(|program| !program.trim().is_empty()),
            line,
        }
    });

    Ok(Definition {
        schema: *raw.schema.get_ref(),
        name: raw.name,
        description: raw.description,
        start: raw.start.map(|start| located(start, &lines)),
        token: raw.token.map(|token| located(token, &lines)),
        dispatcher: raw.dispatcher,
        instances,
        instances_line,
        inputs: inputs.into_iter().map(|(_, input)| input).collect(),
        defaults: raw.defaults.convert(&lines),
        nodes: nodes.into_iter().map(|(_, node)| node).collect(),
        ends: ends.into_iter().map(|(_, end)| end).collect(),
        unknown_keys,
        graph_edits,
        mcp_scope,
        failure_reasons,
        result,
        verify,
        judge: raw.judge,
        heal: raw.heal.map(|decl| convert_heal(decl, &lines)),
    })
}

fn convert_failure_reason(
    name: String,
    decl: Spanned<RawFailureReason>,
    lines: &LineIndex,
) -> Result<FailureReasonDecl, ParseError> {
    let line = lines.line_of(&decl);
    let raw = decl.into_inner();
    let class = match raw.class.as_str() {
        "task" => FailureClass::Task,
        "environment" => FailureClass::Environment,
        "definition" => FailureClass::Definition,
        other => {
            return Err(ParseError {
                line,
                message: format!(
                    "failure reason '{name}': unknown class '{other}'; use task, environment or \
                     definition"
                ),
            });
        }
    };
    let wait = match raw.wait.as_deref() {
        None => None,
        Some("wait") => Some(FailureWait::Wait),
        Some("cleanup") => Some(FailureWait::Cleanup),
        Some("ask") => Some(FailureWait::Ask),
        Some(other) => {
            return Err(ParseError {
                line,
                message: format!(
                    "failure reason '{name}': unknown wait '{other}'; use wait, cleanup or ask"
                ),
            });
        }
    };
    Ok(FailureReasonDecl {
        name,
        line,
        class,
        wait,
    })
}

fn convert_graph_edits(
    decl: Spanned<RawGraphEdits>,
    lines: &LineIndex,
) -> Result<GraphEditsDecl, ParseError> {
    let line = lines.line_of(&decl);
    let raw = decl.into_inner();
    let scope = match raw.scope {
        None => Located {
            value: Scope::None,
            line,
        },
        Some(scope) => {
            let scope = located(scope, lines);
            let value = match scope.value.as_str() {
                "none" => Scope::None,
                "own-subtree" => Scope::OwnSubtree,
                "own-project" => Scope::OwnProject,
                "projects" => Scope::Projects,
                other => {
                    return Err(ParseError {
                        line: scope.line,
                        message: format!(
                            "unknown graph_edits scope '{other}'; use none, own-subtree, \
                             own-project or projects"
                        ),
                    });
                }
            };
            Located {
                value,
                line: scope.line,
            }
        }
    };
    let land_at = match raw.land_at {
        None => LandAt::Step,
        Some(land_at) => {
            let land_at = located(land_at, lines);
            match land_at.value.as_str() {
                "step" => LandAt::Step,
                "run-end" => LandAt::RunEnd,
                other => {
                    return Err(ParseError {
                        line: land_at.line,
                        message: format!(
                            "unknown graph_edits land_at '{other}'; use step or run-end"
                        ),
                    });
                }
            }
        }
    };
    let projects_written = raw.projects.is_some();
    let projects = raw
        .projects
        .unwrap_or_default()
        .into_iter()
        .map(|project| located(project, lines))
        .collect::<Vec<_>>();
    if projects_written && scope.value != Scope::Projects {
        return Err(ParseError {
            line: projects.first().map_or(line, |project| project.line),
            message: format!(
                "graph_edits `projects` needs scope = \"projects\", not \"{}\"",
                scope.value.as_str()
            ),
        });
    }
    if scope.value == Scope::Projects && projects.is_empty() {
        return Err(ParseError {
            line: scope.line,
            message: "graph_edits scope = \"projects\" needs a non-empty `projects` list"
                .to_string(),
        });
    }
    Ok(GraphEditsDecl {
        line,
        scope,
        projects,
        land_at,
    })
}

fn located<T>(spanned: Spanned<T>, lines: &LineIndex) -> Located<T> {
    Located {
        line: lines.line_of(&spanned),
        value: spanned.into_inner(),
    }
}

fn convert_node(
    name: String,
    node: Spanned<RawNode>,
    lines: &LineIndex,
) -> Result<Node, ParseError> {
    let line = lines.line_of(&node);
    let raw = node.into_inner();

    let mut output = raw
        .output
        .into_iter()
        .map(|(field, spec)| {
            let start = spec.span().start;
            convert_field(field, spec, lines).map(|field| (start, field))
        })
        .collect::<Result<Vec<_>, _>>()?;
    output.sort_by_key(|(start, _)| *start);

    let routes = raw
        .routes
        .into_iter()
        .map(|route| {
            let line = lines.line_of(&route);
            let route = route.into_inner();
            Route {
                line,
                when: route
                    .when
                    .into_iter()
                    .map(|(field, value)| Condition { field, value })
                    .collect(),
                default: route.default,
                to: route.to,
                fan_out: route.fan_out,
                spread: route.spread,
                max_passes: route.max_passes,
                on_bound: route.on_bound,
            }
        })
        .collect();

    let mut output: Vec<OutputField> = output.into_iter().map(|(_, field)| field).collect();
    let program = raw
        .use_node
        .as_ref()
        .filter(|_| raw.kind.get_ref() == &NodeKind::Program)
        .map(|use_node| use_node.get_ref().as_str());
    let fixed = program.and_then(|program| fixed_output(program, line));
    if let Some(fixed) = fixed
        && output.is_empty()
    {
        output = fixed;
    } else if program == Some(CHECKS_PROGRAM) {
        // A checks node declaring its five required fields still reports the optional ones.
        let missing = |output: &[OutputField], name: &str| !output.iter().any(|f| f.name == name);
        if missing(&output, CHECKS_CLEARED) {
            output.push(checks_cleared_field(line));
        }
        if missing(&output, CHECKS_FAILING_TESTS) {
            output.push(checks_failing_tests_field(line));
        }
        if missing(&output, CHECKS_FAILING_TESTS_MORE) {
            output.push(checks_failing_tests_more_field(line));
        }
        if missing(&output, CHECKS_FAILING_OUTPUT) {
            output.push(checks_failing_output_field(line));
        }
        if missing(&output, CHECKS_FAILING_OUTPUT_FILE) {
            output.push(checks_failing_output_file_field(line));
        }
    }

    let outcome_channel = raw
        .outcome_channel
        .map(|channel| {
            let channel = located(channel, lines);
            match channel.value.as_str() {
                "report_outcome" => Ok(Located {
                    value: OutcomeChannel::ReportOutcome,
                    line: channel.line,
                }),
                other => Err(ParseError {
                    line: channel.line,
                    message: format!(
                        "node '{name}': unknown outcome_channel '{other}'; use report_outcome"
                    ),
                }),
            }
        })
        .transpose()?;

    let schema = OutputSchema::from_fields(&output).map_err(|message| ParseError {
        line,
        message: format!("node '{name}': {message}"),
    })?;

    Ok(Node {
        name,
        line,
        kind: located(raw.kind, lines),
        purpose: raw.purpose,
        prompt: raw.prompt.map(|prompt| located(prompt, lines)),
        script: raw.script.map(|script| located(script, lines)),
        language: raw.language,
        use_node: raw.use_node.map(|use_node| located(use_node, lines)),
        token: raw.token.map(|token| located(token, lines)),
        with: raw.with,
        permissions: raw.permissions.map(|permissions| {
            let line = lines.line_of(&permissions);
            Permissions {
                line,
                ..permissions.into_inner()
            }
        }),
        output,
        output_schema: raw.output_schema.map(|file| located(file, lines)),
        schema: Arc::new(schema),
        routes,
        join: raw.join.map(|join| {
            let line = lines.line_of(&join);
            Join {
                line,
                ..join.into_inner()
            }
        }),
        gate: raw.gate.map(|gate| {
            let line = lines.line_of(&gate);
            let gate = gate.into_inner();
            Gate {
                line,
                when: gate.when,
                question: gate.question,
            }
        }),
        polls: raw.polls,
        needs: raw.needs.map(|needs| located(needs, lines)),
        outcome_channel,
        tier: raw.tier.map(|tier| located(tier, lines)),
        step_kind: raw.step_kind.map(|kind| located(kind, lines)),
        risk: raw.risk.map(|risk| located(risk, lines)),
        files_line: raw.files.as_ref().map(|files| lines.line_of(files)),
        files: raw
            .files
            .map(|files| convert_files(files.into_inner(), lines))
            .unwrap_or_default(),
        settings: RawSettings {
            agent: raw.agent,
            model: raw.model,
            permission_mode: raw.permission_mode,
            allowed_tools: raw.allowed_tools,
            max_turns: raw.max_turns,
            max_cost_usd: raw.max_cost_usd,
            max_minutes: raw.max_minutes,
            retries: raw.retries,
        }
        .convert(lines),
    })
}

fn convert_field(
    name: String,
    spec: Spanned<RawField>,
    lines: &LineIndex,
) -> Result<OutputField, ParseError> {
    let line = lines.line_of(&spec);
    let spec = spec.into_inner();
    let field_type = match spec.field_type {
        RawFieldType::Choice => match spec.values {
            Some(values) if !values.is_empty() => FieldType::Choice(values),
            _ => {
                return Err(ParseError {
                    line,
                    message: format!("choice field '{name}' needs a non-empty `values`"),
                });
            }
        },
        RawFieldType::Text => FieldType::Text,
        RawFieldType::Path => FieldType::Path,
        RawFieldType::Number => FieldType::Number,
        RawFieldType::GraphEdits => FieldType::GraphEdits,
        RawFieldType::List => match spec.of {
            Some(item) => FieldType::List(item),
            None => {
                return Err(ParseError {
                    line,
                    message: format!("list field '{name}' needs `of`"),
                });
            }
        },
    };
    Ok(OutputField {
        name,
        line,
        field_type,
        optional: spec.optional,
        outcome: spec.outcome,
    })
}

fn unknown_keys(
    text: &str,
    values: &toml::Table,
    lines: &LineIndex,
) -> Result<Vec<UnknownKey>, ParseError> {
    let document = toml_edit::ImDocument::parse(text)
        .map_err(|error| parse_error(&lines, error.span(), error.message()))?;
    let root = document.as_table();

    let mut unknown = Vec::new();
    collect_unknown(
        root,
        TOP_LEVEL_KEYS,
        None,
        Some(values),
        lines,
        &mut unknown,
    );
    for (section, known) in [("nodes", NODE_KEYS), ("ends", END_KEYS)] {
        let Some(members) = root.get(section).and_then(toml_edit::Item::as_table_like) else {
            continue;
        };
        for (name, item) in members.iter() {
            let Some(member) = item.as_table_like() else {
                continue;
            };
            let member_values = values
                .get(section)
                .and_then(|section| section.get(name))
                .and_then(toml::Value::as_table);
            collect_unknown(
                member,
                known,
                Some(name),
                member_values,
                lines,
                &mut unknown,
            );
        }
    }
    if let Some(heal) = root.get("heal").and_then(toml_edit::Item::as_table_like) {
        let heal_values = values.get("heal").and_then(toml::Value::as_table);
        collect_unknown(
            heal,
            HEAL_KEYS,
            Some("heal"),
            heal_values,
            lines,
            &mut unknown,
        );
        if let Some(review) = heal.get("review").and_then(toml_edit::Item::as_table_like) {
            let review_values = heal_values
                .and_then(|heal| heal.get("review"))
                .and_then(toml::Value::as_table);
            collect_unknown(
                review,
                HEAL_REVIEW_KEYS,
                Some("heal.review"),
                review_values,
                lines,
                &mut unknown,
            );
        }
    }
    unknown.sort_by_key(|key| key.line);
    Ok(unknown)
}

fn collect_unknown(
    table: &dyn toml_edit::TableLike,
    known: &[&str],
    node: Option<&str>,
    values: Option<&toml::Table>,
    lines: &LineIndex,
    out: &mut Vec<UnknownKey>,
) {
    for (key, item) in table.iter() {
        if known.contains(&key) {
            continue;
        }
        let span = table
            .get_key_value(key)
            .and_then(|(key, _)| key.span())
            .or_else(|| item.span());
        let value = values
            .and_then(|values| values.get(key))
            .cloned()
            .unwrap_or_else(|| toml::Value::String(item.to_string().trim().to_string()));
        out.push(UnknownKey {
            node: node.map(str::to_string),
            key: key.to_string(),
            line: span.map_or(1, |span| lines.line(span.start)),
            value,
        });
    }
}
