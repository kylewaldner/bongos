//! Validation of a parsed definition: everything that can be known before a run starts.
//!
//! [`validate`] is pure. The caller gathers what lives outside the definition into a
//! [`ValidationContext`]: the setting ceilings, the MCP servers installed for each agent CLI, the
//! shipped program nodes and the files in the definition directory. Every [`Diagnostic`] names the
//! line it was found on and, when it belongs to one, the node or end. A definition with any
//! [`Severity::Error`] never starts.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::{Component, Path, PathBuf};

use crate::branch_files::{
    BranchRole, FILE_BYTES_MAX, FILES_PER_NODE_MAX, FileDecl, roles as branch_roles,
};
use crate::definition::{
    AgentKind, CHECKS_PROGRAM, Definition, EndKind, FanOut, FieldType, Located, NO_VERDICT, Node,
    NodeKind, Outcome, OutputField, OverLimit, Route, SLACK_POST_PROGRAM, SLACK_READ_PROGRAM,
    Scope, Target, Width, checks_output, slack_post_output, slack_read_output,
};
use crate::failure::{FailureClass, FailureReason};
use crate::template;

/// The program nodes bongos ships, named by `use`.
pub const SHIPPED_PROGRAMS: &[&str] = &[
    "merge",
    "wait",
    "publish",
    "land-group",
    CHECKS_PROGRAM,
    SLACK_READ_PROGRAM,
    SLACK_POST_PROGRAM,
    REBALANCE_ANALYZE,
    REBALANCE_VERIFY,
    HEAL_CHECK,
    GROUP_UPDATE,
    GROUP_GIVE_BACK,
    GROUP_FINISH_GUARD,
    DOCUMENT_WRITE,
    QUEUE_PUSH,
    RECORD_APPEND,
    RECORD_READ,
];

/// The built-in that writes a document into the project repository.
pub const DOCUMENT_WRITE: &str = "document-write";

/// The built-in that pushes an item onto a queue of the project.
pub const QUEUE_PUSH: &str = "queue-push";

/// The built-in that appends a record line to a log of the project.
pub const RECORD_APPEND: &str = "record-append";

/// The built-in that reads the latest lines of a log of the project.
pub const RECORD_READ: &str = "record-read";

/// The built-in a branch-owning group's finish runs before its pull request opens: every step of
/// the group is cancelled or landed in the group branch.
pub const GROUP_FINISH_GUARD: &str = "group-finish-guard";

/// The built-in that brings a branch-owning group's branch up to date with its default branch.
pub const GROUP_UPDATE: &str = "group-update";

/// The built-in that gives a group run's branch back to its group branch: a group run's merge
/// node.
pub const GROUP_GIVE_BACK: &str = "group-give-back";

/// The `with` keys a `slack-read` node takes.
const SLACK_READ_WITH_KEYS: &[&str] = &["channel", "count", "thread"];
/// The `with` keys a `slack-post` node takes.
const SLACK_POST_WITH_KEYS: &[&str] = &["channel", "text", "thread"];
/// The most messages one `slack-read` node reads.
pub const SLACK_READ_MAX_COUNT: i64 = 200;
/// How many messages a `slack-read` node reads when its `with` names no `count`.
pub const SLACK_READ_DEFAULT_COUNT: i64 = 50;

/// The built-in that analyzes a project's task graph for its rebalancer and writes the agent's
/// brief.
pub const REBALANCE_ANALYZE: &str = "rebalance-analyze";
/// The program of the shipped `heal` workflow that checks a change in its working copy.
pub const HEAL_CHECK: &str = "heal-check";
/// The built-in that checks a rebalancer's proposal against its bounds.
pub const REBALANCE_VERIFY: &str = "rebalance-verify";

/// The `with` keys a checks node takes.
const CHECKS_WITH_KEYS: &[&str] = &[
    "checks",
    "items",
    "items_from",
    "item",
    "repeat",
    "tree",
    "set",
];
/// The trees a checks node may run on.
const CHECKS_TREES: &[&str] = &["tip", "base"];

/// The message for a definition that names the retired `codex` agent kind.
pub const RETIRED_AGENT_TEXT: &str = "the codex agent kind was retired; use claude";

/// The permission modes an agent node may declare: the modes Claude Code accepts (checked on
/// 2.1.322, where `manual` replaced `default`) and `default`, which stays accepted.
pub const PERMISSION_MODES: &[&str] = &[
    "acceptEdits",
    "auto",
    "bypassPermissions",
    "default",
    "manual",
    "dontAsk",
    "plan",
];

const BYPASS_PERMISSIONS: &str = "bypassPermissions";
const ON_BOUND_FAIL: &str = "fail";
const PROGRAM_LANGUAGE: &str = "python";
/// The network entry that means the remote host, resolved when the program runs.
pub const REMOTE_HOST: &str = "@remote";
/// Above this many combinations of routed choice values, route coverage is checked value by value.
const MAX_COVERAGE_COMBINATIONS: usize = 1024;
/// At most this many "no route" errors are listed for one node.
const MAX_NO_ROUTE_ERRORS: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Diagnostic {
    /// The node or end the problem belongs to; `None` for the definition as a whole.
    pub node: Option<String>,
    pub line: usize,
    pub severity: Severity,
    pub message: String,
}

impl Diagnostic {
    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let severity = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        match &self.node {
            Some(node) => write!(
                formatter,
                "line {}: {severity} in '{node}': {}",
                self.line, self.message
            ),
            None => write!(
                formatter,
                "line {}: {severity}: {}",
                self.line, self.message
            ),
        }
    }
}

/// Whether any diagnostic is an error.
pub fn has_errors(diagnostics: &[Diagnostic]) -> bool {
    diagnostics.iter().any(Diagnostic::is_error)
}

/// `workflows.ceilings` (D19): what a definition may declare at most.
#[derive(Debug, Clone, PartialEq)]
pub struct Ceilings {
    pub max_turns: u32,
    pub max_cost_usd: f64,
    pub max_minutes: u32,
    pub max_passes: u32,
    pub retries: u32,
    pub program_max_minutes: u32,
    /// The most minutes a spread branch node may declare.
    pub spread_max_minutes: u32,
    pub allow_bypass_permissions: bool,
}

impl Default for Ceilings {
    fn default() -> Self {
        Self {
            max_turns: 200,
            max_cost_usd: 25.0,
            max_minutes: 240,
            max_passes: 20,
            retries: 5,
            program_max_minutes: 120,
            spread_max_minutes: 360,
            allow_bypass_permissions: false,
        }
    }
}

/// The check another crate adds for a node key it lets nodes carry: what it finds in one node.
pub type NodeKeyRule = std::sync::Arc<dyn Fn(&Node) -> Vec<Diagnostic> + Send + Sync>;

/// What validation needs from outside the definition.
#[derive(Clone)]
pub struct ValidationContext {
    pub ceilings: Ceilings,
    /// `workflows.fan_out_width`: the widest per-item fan-out a route may declare.
    pub fan_out_width: u32,
    /// `workflows.loop_bound`: when set, a cycle whose routes set no `max_passes` is bounded by it
    /// instead of being an error.
    pub loop_bound: Option<u32>,
    /// `workflows.programs.allow_network`.
    pub allow_network: bool,
    /// The MCP servers installed for each agent CLI, after `workflows.mcp_exclude` (D8).
    pub mcp_servers: BTreeMap<AgentKind, BTreeSet<String>>,
    /// The shipped program nodes a `use` may name.
    pub programs: BTreeSet<String>,
    /// Whether the definition directory exists.
    pub dir_exists: bool,
    /// The files in the definition directory, relative to it, with `/` separators.
    pub files: BTreeSet<String>,
    /// The widest spread fan-out a route may declare, when there is a limit.
    pub spread_limit: Option<SpreadLimit>,
    /// Whether a spread branch may be an agent, program or `checks` node.
    pub spread_kinds: bool,
    /// Whether a spread fan-out may name side nodes that run beside its branches
    /// (`workflows.fan_beside`); with it off, `fan_out.beside` is refused.
    pub fan_beside: bool,
    /// Whether a node may declare `files` (`workflows.branch_files`); with it off, `files`
    /// is refused.
    pub branch_files: bool,
    /// The directory the prompt files are read from, so `files.<node>.<name>` references inside a
    /// prompt's text are checked; with `None`, or a prompt that cannot be read, only the
    /// definition's own text is checked.
    pub prompt_dir: Option<PathBuf>,
    /// The rule for a node's `needs`, declared by whoever reads it (the pools feature, while
    /// `pools.enabled`). With `None`, every node that has `needs` is refused.
    pub needs: Option<NodeKeyRule>,
}

/// What validation needs that the definitions themselves decide: the ceilings, the program set and
/// the files of the definition.
#[derive(Clone)]
pub struct DefinitionsContext {
    pub ceilings: Ceilings,
    pub fan_out_width: u32,
    pub loop_bound: Option<u32>,
    pub allow_network: bool,
    pub programs: BTreeSet<String>,
    pub dir_exists: bool,
    pub files: BTreeSet<String>,
    pub spread_kinds: bool,
    pub fan_beside: bool,
    pub branch_files: bool,
    pub prompt_dir: Option<PathBuf>,
    pub needs: Option<NodeKeyRule>,
}

/// Whether two optional node key rules are the same rule (the same allocation) or both absent.
fn same_rule(left: &Option<NodeKeyRule>, right: &Option<NodeKeyRule>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => std::sync::Arc::ptr_eq(left, right),
        (None, None) => true,
        _ => false,
    }
}

impl PartialEq for DefinitionsContext {
    fn eq(&self, other: &Self) -> bool {
        self.ceilings == other.ceilings
            && self.fan_out_width == other.fan_out_width
            && self.loop_bound == other.loop_bound
            && self.allow_network == other.allow_network
            && self.programs == other.programs
            && self.dir_exists == other.dir_exists
            && self.files == other.files
            && self.spread_kinds == other.spread_kinds
            && self.fan_beside == other.fan_beside
            && self.branch_files == other.branch_files
            && self.prompt_dir == other.prompt_dir
            && same_rule(&self.needs, &other.needs)
    }
}

impl std::fmt::Debug for DefinitionsContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DefinitionsContext")
            .field("ceilings", &self.ceilings)
            .field("fan_out_width", &self.fan_out_width)
            .field("loop_bound", &self.loop_bound)
            .field("allow_network", &self.allow_network)
            .field("programs", &self.programs)
            .field("dir_exists", &self.dir_exists)
            .field("files", &self.files)
            .field("spread_kinds", &self.spread_kinds)
            .field("fan_beside", &self.fan_beside)
            .field("branch_files", &self.branch_files)
            .field("prompt_dir", &self.prompt_dir)
            .field("needs", &self.needs.is_some())
            .finish()
    }
}

impl PartialEq for ValidationContext {
    fn eq(&self, other: &Self) -> bool {
        self.definitions_part() == other.definitions_part()
            && self.machine_part() == other.machine_part()
    }
}

impl std::fmt::Debug for ValidationContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ValidationContext")
            .field("definitions", &self.definitions_part())
            .field("machine", &self.machine_part())
            .finish()
    }
}

impl Default for DefinitionsContext {
    fn default() -> Self {
        ValidationContext::default().definitions_part()
    }
}

/// What validation needs from the machine it runs on: the installed MCP servers and the spread
/// limit of the settings. A part that names no servers produces no MCP-server problem, as a
/// default [`ValidationContext`] does today.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MachineContext {
    /// The MCP servers installed for each agent CLI, after `workflows.mcp_exclude` (D8).
    pub mcp_servers: BTreeMap<AgentKind, BTreeSet<String>>,
    pub spread_limit: Option<SpreadLimit>,
}

impl ValidationContext {
    /// The definitions half of this context.
    pub fn definitions_part(&self) -> DefinitionsContext {
        DefinitionsContext {
            ceilings: self.ceilings.clone(),
            fan_out_width: self.fan_out_width,
            loop_bound: self.loop_bound,
            allow_network: self.allow_network,
            programs: self.programs.clone(),
            dir_exists: self.dir_exists,
            files: self.files.clone(),
            spread_kinds: self.spread_kinds,
            fan_beside: self.fan_beside,
            branch_files: self.branch_files,
            prompt_dir: self.prompt_dir.clone(),
            needs: self.needs.clone(),
        }
    }

    /// The machine half of this context.
    pub fn machine_part(&self) -> MachineContext {
        MachineContext {
            mcp_servers: self.mcp_servers.clone(),
            spread_limit: self.spread_limit.clone(),
        }
    }

    pub fn from_parts(definitions: DefinitionsContext, machine: MachineContext) -> Self {
        Self {
            ceilings: definitions.ceilings,
            fan_out_width: definitions.fan_out_width,
            loop_bound: definitions.loop_bound,
            allow_network: definitions.allow_network,
            mcp_servers: machine.mcp_servers,
            programs: definitions.programs,
            dir_exists: definitions.dir_exists,
            files: definitions.files,
            spread_limit: machine.spread_limit,
            spread_kinds: definitions.spread_kinds,
            fan_beside: definitions.fan_beside,
            branch_files: definitions.branch_files,
            prompt_dir: definitions.prompt_dir,
            needs: definitions.needs,
        }
    }

    /// This context with `needs` as the rule for a node's `needs`.
    pub fn with_needs(self, needs: Option<NodeKeyRule>) -> Self {
        Self { needs, ..self }
    }

    /// This context with its machine half replaced by `machine`.
    pub fn with_machine(self, machine: MachineContext) -> Self {
        Self::from_parts(self.definitions_part(), machine)
    }
}

/// The limit on a spread fan-out's declared width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpreadLimit {
    pub max_branches: u32,
    /// The minutes a spread branch node may run, and the setting that holds them.
    pub work_minutes: Option<(u32, String)>,
    /// The setting that holds the limit, named in the diagnostic.
    pub setting: String,
}

impl Default for ValidationContext {
    fn default() -> Self {
        Self {
            ceilings: Ceilings::default(),
            fan_out_width: 8,
            loop_bound: None,
            allow_network: true,
            mcp_servers: BTreeMap::new(),
            programs: SHIPPED_PROGRAMS
                .iter()
                .map(|name| name.to_string())
                .collect(),
            dir_exists: true,
            files: BTreeSet::new(),
            spread_limit: None,
            spread_kinds: true,
            fan_beside: true,
            branch_files: true,
            prompt_dir: None,
            needs: None,
        }
    }
}

/// Checks a definition against the format's rules and the context. Diagnostics are ordered by line.
pub fn validate(definition: &Definition, context: &ValidationContext) -> Vec<Diagnostic> {
    let mut validator = Validator {
        definition,
        context,
        files: context
            .files
            .iter()
            .filter_map(|file| normalize(file))
            .collect(),
        roles: if context.branch_files {
            branch_roles(definition)
        } else {
            BTreeMap::new()
        },
        out: Vec::new(),
    };
    validator.run();
    let mut diagnostics = validator.out;
    let mut seen = HashSet::new();
    diagnostics.retain(|diagnostic| {
        seen.insert((
            diagnostic.node.clone(),
            diagnostic.line,
            diagnostic.severity,
            diagnostic.message.clone(),
        ))
    });
    diagnostics.sort_by_key(|diagnostic| diagnostic.line);
    diagnostics
}

/// Every input of `definition` whose source reads a task or a todo (`task.*`, `todo.*`), which a
/// run with a project subject cannot resolve, as one error each, in declaration order.
pub fn project_subject_problems(definition: &Definition) -> Vec<Diagnostic> {
    definition
        .inputs
        .iter()
        .filter(|input| crate::inputs::reads_task(&input.from))
        .map(|input| Diagnostic {
            node: None,
            line: input.line,
            severity: Severity::Error,
            message: crate::inputs::no_task_message(&input.name, &input.from),
        })
        .collect()
}

pub(crate) fn outcome_name(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Pr => "pr",
        Outcome::Document => "document",
        Outcome::Tasks => "tasks",
        Outcome::MergedPr => "merged_pr",
    }
}

/// Whether a node name is safe in a git branch name and a directory name: lowercase ASCII
/// letters, digits, `-` and `_`, starting with a letter or digit.
fn is_safe_node_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn agent_name(agent: AgentKind) -> &'static str {
    match agent {
        AgentKind::Claude => "claude",
    }
}

/// A relative path inside the definition directory with `.` parts removed, or `None` when the path
/// is absolute, empty or climbs out with `..`.
fn normalize(path: &str) -> Option<String> {
    let mut parts = Vec::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?.to_string()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EdgeKind {
    /// `to = "<node>"`.
    To,
    /// One branch of `to = [...]` or `fan_out`.
    FanOut,
    /// `on_bound = "<node>"`.
    OnBound,
}

#[derive(Debug, Clone, Copy)]
struct Edge {
    to: usize,
    kind: EdgeKind,
    bounded: bool,
    line: usize,
}

struct Graph<'a> {
    index: HashMap<&'a str, usize>,
    edges: Vec<Vec<Edge>>,
    /// The ends each node routes to (including `on_bound`).
    ends: Vec<BTreeSet<&'a str>>,
}

struct Validator<'a> {
    definition: &'a Definition,
    context: &'a ValidationContext,
    files: BTreeSet<String>,
    /// The role of every node that runs inside a fan's branch; empty with `files` off.
    roles: BTreeMap<String, BranchRole>,
    out: Vec<Diagnostic>,
}

impl<'a> Validator<'a> {
    fn error(&mut self, node: Option<&str>, line: usize, message: impl Into<String>) {
        self.out.push(Diagnostic {
            node: node.map(str::to_string),
            line,
            severity: Severity::Error,
            message: message.into(),
        });
    }

    fn warning(&mut self, node: Option<&str>, line: usize, message: impl Into<String>) {
        self.out.push(Diagnostic {
            node: node.map(str::to_string),
            line,
            severity: Severity::Warning,
            message: message.into(),
        });
    }

    fn is_node(&self, name: &str) -> bool {
        self.definition.node(name).is_some()
    }

    fn is_end(&self, name: &str) -> bool {
        self.definition.end(name).is_some()
    }

    fn run(&mut self) {
        let definition = self.definition;
        for warning in definition.warnings() {
            self.warning(warning.node.as_deref(), warning.line, warning.message);
        }

        if let Some(token) = &definition.token {
            self.check_token_name(None, token);
        }

        if !self.context.dir_exists {
            self.error(None, 1, "the definition directory is missing");
        }

        for decl in &definition.failure_reasons {
            let built_in = FailureReason::ALL.iter().any(|reason| {
                decl.name == reason.label()
                    || serde_json::to_value(reason)
                        .ok()
                        .and_then(|value| value.as_str().map(|name| name == decl.name))
                        .unwrap_or(false)
            });
            if built_in {
                self.error(
                    None,
                    decl.line,
                    format!(
                        "failure reason '{}': reclassifying a built-in reason is not allowed",
                        decl.name
                    ),
                );
            }
            if decl.wait.is_some() && decl.class != FailureClass::Environment {
                self.error(
                    None,
                    decl.line,
                    format!(
                        "failure reason '{}': `wait` is only valid for the environment class",
                        decl.name
                    ),
                );
            }
        }

        for node in &definition.nodes {
            for field in &node.output {
                if field.name.starts_with(crate::schema::ENGINE_FIELD_PREFIX) {
                    self.error(
                        Some(&node.name),
                        field.line,
                        format!(
                            "output field '{}': names starting with `{}` belong to the engine",
                            field.name,
                            crate::schema::ENGINE_FIELD_PREFIX
                        ),
                    );
                }
            }
        }

        // A `[defaults]` naming the retired agent kind is reported once on its own when every
        // agent node overrides it; a node that inherits it reports the problem itself.
        if definition.defaults.retired_agent
            && !definition.nodes.iter().any(|node| {
                node.kind.value == NodeKind::Agent
                    && node.settings.agent.is_none()
                    && !node.settings.retired_agent
            })
        {
            self.error(
                None,
                definition.defaults.lines.agent.unwrap_or(1),
                format!("defaults: {RETIRED_AGENT_TEXT}"),
            );
        }

        if definition.instances == Some(0) {
            self.error(
                None,
                definition.instances_line.unwrap_or(1),
                "instances must be at least 1",
            );
        }

        if let Some(heal) = &definition.heal {
            let review = heal.review.as_ref().map(|review| &review.value);
            for (name, bound) in [
                ("max_per_job", heal.max_per_job.as_ref()),
                ("same_key_limit", heal.same_key_limit.as_ref()),
                ("fix_rounds", heal.fix_rounds.as_ref()),
                ("timeout_minutes", heal.timeout_minutes.as_ref()),
                ("review.rounds", review.and_then(|r| r.rounds.as_ref())),
            ] {
                if let Some(bound) = bound.filter(|bound| bound.value == 0) {
                    self.error(None, bound.line, format!("heal {name} must be at least 1"));
                }
            }
        }

        if definition.dispatcher {
            self.check_dispatcher();
            return;
        }

        for end in &definition.ends {
            if self.is_node(&end.name) {
                self.error(
                    Some(&end.name),
                    end.line,
                    format!("'{}' is both a node and an end", end.name),
                );
            }
            if end.kind == EndKind::GiveBack {
                if end
                    .reason
                    .as_deref()
                    .is_none_or(|reason| reason.trim().is_empty())
                {
                    self.error(
                        Some(&end.name),
                        end.line,
                        format!("give_back end '{}' needs a non-empty reason", end.name),
                    );
                }
                if !end.outcomes.is_empty() {
                    self.error(
                        Some(&end.name),
                        end.line,
                        format!("give_back end '{}' cannot declare outcomes", end.name),
                    );
                }
            }
        }

        let start = definition.start_node();
        let start_line = definition.start_line();
        if definition.start.is_none() {
            self.error(None, start_line, "start is missing; name the first node");
        } else if self.is_end(start) && !self.is_node(start) {
            self.error(
                None,
                start_line,
                format!("start must be a node, not end '{start}'"),
            );
        } else if !self.is_node(start) {
            self.error(
                None,
                start_line,
                format!("start names unknown node '{start}'"),
            );
        }

        if !definition
            .ends
            .iter()
            .any(|end| end.kind == EndKind::Success)
        {
            self.error(
                None,
                start_line,
                "no success end; add an end with kind = \"success\"",
            );
        }

        for node in &definition.nodes {
            self.check_node(node);
        }

        let graph = self.graph();
        self.check_graph(&graph);
        for node in &definition.nodes {
            if node.is_checks() {
                self.check_items_from(node, &graph);
            }
        }
        if self.context.branch_files {
            self.check_file_references(&graph);
        }
    }

    /// A dispatcher is not driven by the scheduler: it declares no nodes and no ends.
    fn check_dispatcher(&mut self) {
        let definition = self.definition;
        for node in &definition.nodes {
            self.error(
                Some(&node.name),
                node.line,
                format!(
                    "a dispatcher declares no nodes; remove node '{}'",
                    node.name
                ),
            );
        }
        for end in &definition.ends {
            self.error(
                Some(&end.name),
                end.line,
                format!("a dispatcher declares no ends; remove end '{}'", end.name),
            );
        }
    }

    fn check_token_name(&mut self, node: Option<&str>, token: &Located<String>) {
        let name = token.value.as_str();
        let valid = name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
        if !valid {
            self.error(
                node,
                token.line,
                format!(
                    "token name '{name}' is not valid; use lowercase letters, digits, '-' and \
                     '_', starting with a letter"
                ),
            );
        }
    }

    fn check_node(&mut self, node: &'a Node) {
        let name = node.name.as_str();
        if !is_safe_node_name(name) {
            self.error(
                Some(name),
                node.line,
                format!(
                    "node name '{name}' may use only lowercase letters, digits, '-' and '_', \
                     starting with a letter or digit (it names branches and directories)"
                ),
            );
        }
        if let Some(token) = &node.token {
            self.check_token_name(Some(name), token);
        }
        match node.kind.value {
            NodeKind::Agent => self.check_agent(node),
            NodeKind::Program => self.check_program(node),
        }

        if let Some(line) = node.files_line
            && !self.context.branch_files
        {
            self.error(
                Some(name),
                line,
                "files is not turned on (workflows.branch_files)",
            );
        } else {
            self.check_files(node);
        }

        if let Some(file) = &node.output_schema
            && !node.output.is_empty()
        {
            self.error(
                Some(name),
                file.line,
                "set either `output` or `output_schema`, not both",
            );
        }

        for field in &node.output {
            if field.field_type == FieldType::GraphEdits
                && self
                    .definition
                    .graph_edits
                    .as_ref()
                    .is_none_or(|decl| decl.scope.value == Scope::None)
            {
                self.error(
                    Some(name),
                    field.line,
                    format!(
                        "node {name}: output {} is graph_edits but the workflow declares no \
                         graph edits",
                        field.name
                    ),
                );
            }
            if let FieldType::Choice(values) = &field.field_type {
                let mut seen = HashSet::new();
                for value in values {
                    if !seen.insert(value) {
                        self.error(
                            Some(name),
                            field.line,
                            format!("choice field '{}' repeats the value '{value}'", field.name),
                        );
                    }
                }
            }
        }

        if let Some(gate) = &node.gate
            && gate.question.trim().is_empty()
        {
            self.error(Some(name), gate.line, "the gate has an empty question");
        }

        let retries = node
            .settings
            .retries
            .map(|value| (value, node.settings.lines.retries, false))
            .or_else(|| {
                let defaults = &self.definition.defaults;
                defaults
                    .retries
                    .map(|value| (value, defaults.lines.retries, true))
            });
        if let Some((retries, line, inherited)) = retries {
            let ceiling = self.context.ceilings.retries;
            if retries > ceiling {
                self.error(
                    Some(name),
                    line.unwrap_or(node.line),
                    format!(
                        "retries {retries}{} is above the ceiling {ceiling} \
                         (workflows.ceilings.retries)",
                        from_defaults(inherited)
                    ),
                );
            }
        }

        for route in &node.routes {
            self.check_route(node, route);
        }
        self.check_coverage(node);
    }

    fn check_file(&mut self, node: &str, what: &str, path: &str, line: usize) {
        match normalize(path) {
            None => self.error(
                Some(node),
                line,
                format!(
                    "{what} file '{path}' must be a relative path inside the definition directory"
                ),
            ),
            Some(path) => {
                if self.context.dir_exists && !self.files.contains(&path) {
                    self.error(Some(node), line, format!("{what} file '{path}' is missing"));
                }
            }
        }
    }

    fn check_agent(&mut self, node: &'a Node) {
        let name = node.name.as_str();
        match &node.prompt {
            Some(prompt) => self.check_file(name, "prompt", &prompt.value, prompt.line),
            None => self.error(Some(name), node.line, "an agent node needs a `prompt`"),
        }
        if let Some(script) = &node.script {
            self.error(
                Some(name),
                script.line,
                "`script` is for program nodes; an agent node takes a `prompt`",
            );
        }
        if let Some(use_node) = &node.use_node {
            self.error(
                Some(name),
                use_node.line,
                "`use` is for program nodes; an agent node takes a `prompt`",
            );
        }
        if let Some(permissions) = &node.permissions {
            self.error(
                Some(name),
                permissions.line,
                "`permissions` is for program nodes; an agent node is bounded by \
                 `allowed_tools` and `permission_mode`",
            );
        }

        let definition: &'a Definition = self.definition;
        let context: &'a ValidationContext = self.context;
        let defaults = &definition.defaults;
        let own = &node.settings;
        let ceilings = &context.ceilings;

        if own.retired_agent {
            self.error(
                Some(name),
                own.lines.agent.unwrap_or(node.line),
                RETIRED_AGENT_TEXT,
            );
        } else if own.agent.is_none() && defaults.retired_agent {
            self.error(
                Some(name),
                defaults.lines.agent.unwrap_or(node.line),
                RETIRED_AGENT_TEXT,
            );
        }

        if let Some((mode, line, inherited)) = pick(
            own.permission_mode.as_ref(),
            own.lines.permission_mode,
            defaults.permission_mode.as_ref(),
            defaults.lines.permission_mode,
        ) {
            let line = line.unwrap_or(node.line);
            if !PERMISSION_MODES.contains(&mode.as_str()) {
                self.error(
                    Some(name),
                    line,
                    format!(
                        "unknown permission mode '{mode}'{}; expected one of {}",
                        from_defaults(inherited),
                        PERMISSION_MODES.join(", ")
                    ),
                );
            } else if mode == BYPASS_PERMISSIONS && !ceilings.allow_bypass_permissions {
                self.error(
                    Some(name),
                    line,
                    format!(
                        "permission mode '{mode}'{} is not allowed: \
                         workflows.ceilings.allow_bypass_permissions is false",
                        from_defaults(inherited)
                    ),
                );
            }
        }

        let turns = pick(
            own.max_turns.as_ref(),
            own.lines.max_turns,
            defaults.max_turns.as_ref(),
            defaults.lines.max_turns,
        )
        .map(|(value, line, inherited)| (f64::from(*value), line, inherited));
        let cost = pick(
            own.max_cost_usd.as_ref(),
            own.lines.max_cost_usd,
            defaults.max_cost_usd.as_ref(),
            defaults.lines.max_cost_usd,
        )
        .map(|(value, line, inherited)| (*value, line, inherited));
        let minutes = pick(
            own.max_minutes.as_ref(),
            own.lines.max_minutes,
            defaults.max_minutes.as_ref(),
            defaults.lines.max_minutes,
        )
        .map(|(value, line, inherited)| (f64::from(*value), line, inherited));
        let caps = [
            ("max_turns", turns, f64::from(ceilings.max_turns)),
            ("max_cost_usd", cost, ceilings.max_cost_usd),
            ("max_minutes", minutes, f64::from(ceilings.max_minutes)),
        ];
        let spread = self.is_spread_branch(name);
        for (key, value, ceiling) in caps {
            if let Some((value, line, inherited)) = value {
                let (ceiling, ceiling_name) = if value_spread(key, inherited, spread) {
                    let (minutes, setting) = self.spread_ceiling();
                    (f64::from(minutes), setting)
                } else {
                    (ceiling, format!("workflows.ceilings.{key}"))
                };
                let cap = Cap {
                    key,
                    value,
                    inherited,
                    ceiling,
                    ceiling_name,
                };
                self.check_cap(name, line.unwrap_or(node.line), cap);
            }
        }

        let agent = own.agent.or(defaults.agent).unwrap_or(AgentKind::Claude);
        let (tools, lines) = match &own.allowed_tools {
            Some(tools) => (tools, &own.lines.allowed_tools),
            None => match &defaults.allowed_tools {
                Some(tools) => (tools, &defaults.lines.allowed_tools),
                None => return,
            },
        };
        let inherited = own.allowed_tools.is_none();
        for (index, tool) in tools.iter().enumerate() {
            let line = lines.get(index).copied().unwrap_or(node.line);
            self.check_tool(name, agent, tool, line, inherited);
        }
    }

    /// Whether `name` is the branch of a spread route, with the spread kinds on.
    fn is_spread_branch(&self, name: &str) -> bool {
        self.context.spread_kinds
            && self.definition.nodes.iter().any(|node| {
                node.routes.iter().any(|route| {
                    let per_item = route
                        .fan_out
                        .as_ref()
                        .is_some_and(|fan_out| fan_out.spread && fan_out.to == name);
                    let listed = route.spread
                        && matches!(&route.to, Some(Target::Many(targets))
                            if targets.iter().any(|target| target == name));
                    per_item || listed
                })
            })
    }

    /// The most minutes a spread branch may declare, and the setting that holds it: the smaller
    /// of the user ceiling and the work limit.
    fn spread_ceiling(&self) -> (u32, String) {
        let user = self.context.ceilings.spread_max_minutes;
        match &self.context.spread_limit {
            Some(SpreadLimit {
                work_minutes: Some((minutes, setting)),
                ..
            }) if *minutes < user => (*minutes, setting.clone()),
            _ => (user, "workflows.ceilings.spread_max_minutes".to_string()),
        }
    }

    fn check_cap(&mut self, node: &str, line: usize, cap: Cap<'_>) {
        let Cap {
            key,
            value,
            inherited,
            ceiling,
            ceiling_name,
        } = cap;
        if !value.is_finite() || value <= 0.0 {
            self.error(
                Some(node),
                line,
                format!("{key}{} must be above zero", from_defaults(inherited)),
            );
        } else if value > ceiling {
            self.error(
                Some(node),
                line,
                format!(
                    "{key} {value}{} is above the ceiling {ceiling} \
                     ({ceiling_name})",
                    from_defaults(inherited)
                ),
            );
        }
    }

    fn check_tool(
        &mut self,
        node: &str,
        agent: AgentKind,
        tool: &str,
        line: usize,
        inherited: bool,
    ) {
        let source = from_defaults(inherited);
        let Some(rest) = tool.strip_prefix("mcp__") else {
            return;
        };
        let (server, tool_name) = rest.split_once("__").unwrap_or((rest, ""));
        if server.is_empty() {
            self.error(
                Some(node),
                line,
                format!(
                    "allowed tool '{tool}'{source} names no MCP server; \
                     use mcp__<server>__<tool> or mcp__<server>__*"
                ),
            );
            return;
        }
        if tool_name.is_empty() {
            self.error(
                Some(node),
                line,
                format!(
                    "allowed tool '{tool}'{source} names a server, not a tool; \
                     use mcp__{server}__<tool> or mcp__{server}__*"
                ),
            );
            return;
        }
        let installed = self
            .context
            .mcp_servers
            .get(&agent)
            .is_some_and(|servers| servers.contains(server));
        if !installed {
            let cli = agent_name(agent);
            self.error(
                Some(node),
                line,
                format!(
                    "MCP server '{server}'{source} is not installed for {cli}; install it with \
                     `{cli} mcp add`, or remove it from allowed_tools"
                ),
            );
        }
    }

    fn check_program(&mut self, node: &'a Node) {
        let name = node.name.as_str();
        if let Some(prompt) = &node.prompt {
            self.error(
                Some(name),
                prompt.line,
                "`prompt` is for agent nodes; a program node takes `script` or `use`",
            );
        }
        match (&node.script, &node.use_node) {
            (Some(_), Some(use_node)) => self.error(
                Some(name),
                use_node.line,
                "a program node takes `script` or `use`, not both",
            ),
            (None, None) => self.error(
                Some(name),
                node.line,
                "a program node needs `script` or `use`",
            ),
            _ => {}
        }
        if let Some(script) = &node.script {
            self.check_file(name, "script", &script.value, script.line);
        }
        if let Some(use_node) = &node.use_node
            && !self.context.programs.contains(&use_node.value)
        {
            let known = self
                .context
                .programs
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            self.error(
                Some(name),
                use_node.line,
                format!(
                    "'{}' is not a shipped program node (shipped: {known})",
                    use_node.value
                ),
            );
        }
        if node.is_checks() {
            self.check_checks_node(node);
        }
        if let Some(program @ (SLACK_READ_PROGRAM | SLACK_POST_PROGRAM)) = node.program() {
            self.check_slack_node(node, program);
        }
        if let Some(language) = &node.language
            && language != PROGRAM_LANGUAGE
        {
            let line = node.script.as_ref().map_or(node.line, |script| script.line);
            self.error(
                Some(name),
                line,
                format!("unsupported language '{language}'; program nodes are {PROGRAM_LANGUAGE}"),
            );
        }
        if let Some(permissions) = &node.permissions {
            if !permissions.network.is_empty() && !self.context.allow_network {
                self.error(
                    Some(name),
                    permissions.line,
                    format!(
                        "network permission ({}) is not allowed: \
                         workflows.programs.allow_network is false",
                        permissions.network.join(", ")
                    ),
                );
            }
            for entry in &permissions.network {
                if entry.starts_with('@') && entry != REMOTE_HOST {
                    self.error(
                        Some(name),
                        permissions.line,
                        format!(
                            "network entry '{entry}' is not known; the only placeholder is \
                             {REMOTE_HOST} (the remote host, resolved at runtime)"
                        ),
                    );
                }
            }
            if !permissions.mcp.is_empty() {
                self.error(
                    Some(name),
                    permissions.line,
                    "MCP from program nodes needs the bongos MCP server (feature 21)",
                );
            }
        }
        if let Some(minutes) = node.settings.max_minutes {
            let line = node.settings.lines.max_minutes.unwrap_or(node.line);
            let (ceiling, ceiling_name) = if self.is_spread_branch(name) {
                let (minutes, setting) = self.spread_ceiling();
                (f64::from(minutes), setting)
            } else {
                (
                    f64::from(self.context.ceilings.program_max_minutes),
                    "workflows.ceilings.program_max_minutes".to_string(),
                )
            };
            let cap = Cap {
                key: "max_minutes",
                value: f64::from(minutes),
                inherited: false,
                ceiling,
                ceiling_name,
            };
            self.check_cap(name, line, cap);
        }
    }

    /// A checks node's output is fixed (parsing gives it to a node that declares none) and its
    /// `with` takes only the keys the checks program reads, each of its type.
    fn check_checks_node(&mut self, node: &'a Node) {
        let name = node.name.as_str();
        if !same_output(&node.output, &checks_output(node.line)) {
            let line = node.output.first().map_or(node.line, |field| field.line);
            self.error(
                Some(name),
                line,
                "a checks node's output is fixed: verdict (choice: pass, fail, no_verdict), \
                 failing (list of text), scope (text), evidence (list of text), summary (text), \
                 and the optional cleared (list of text), failing_tests (list of text) and \
                 failing_tests_more (number), failing_output (text) and failing_output_file \
                 (text); leave `output` out or declare exactly \
                 these fields",
            );
        }
        let line = node
            .use_node
            .as_ref()
            .map_or(node.line, |use_node| use_node.line);
        for (key, value) in &node.with {
            let problem = match key.as_str() {
                "checks" => (!is_text_list(value)).then_some("must be a list of check names"),
                "items" => (!is_text_list(value)).then_some("must be a list of text"),
                "items_from" => match value.as_str() {
                    Some(reference) if reference.split_once('.').is_some() => None,
                    _ => Some("must be \"<node>.<list field>\""),
                },
                "item" => (!value.is_str()).then_some("must be text"),
                "set" => (!value.is_str()).then_some("must be text"),
                "repeat" => match value.as_integer() {
                    Some(count) if count >= 1 => None,
                    _ => Some("must be a positive integer"),
                },
                "tree" => match value.as_str() {
                    Some(tree) if CHECKS_TREES.contains(&tree) => None,
                    _ => Some("must be \"tip\" or \"base\""),
                },
                _ => {
                    self.error(
                        Some(name),
                        line,
                        format!(
                            "unknown `with` key '{key}' for a checks node (allowed: {})",
                            CHECKS_WITH_KEYS.join(", ")
                        ),
                    );
                    continue;
                }
            };
            if let Some(problem) = problem {
                self.error(Some(name), line, format!("`with.{key}` {problem}"));
            }
        }
        if node.with.contains_key("items") && node.with.contains_key("items_from") {
            self.error(
                Some(name),
                line,
                "a checks node takes `with.items` or `with.items_from`, not both",
            );
        }
    }

    /// A Slack node's output is fixed (parsing gives it to a node that declares none) and its
    /// `with` takes only the keys its program reads: `channel` (and for a post `text`) as text,
    /// templates allowed, `thread` as text, and for a read `count` from 1 to 200.
    fn check_slack_node(&mut self, node: &'a Node, program: &str) {
        let name = node.name.as_str();
        let post = program == SLACK_POST_PROGRAM;
        let (fixed, described, keys) = if post {
            (
                slack_post_output(node.line),
                "link (text), channel (text), ts (text)",
                SLACK_POST_WITH_KEYS,
            )
        } else {
            (
                slack_read_output(node.line),
                "messages (data), quoted (text), count (number), has_older (choice: yes, no)",
                SLACK_READ_WITH_KEYS,
            )
        };
        if !same_output(&node.output, &fixed) {
            let line = node.output.first().map_or(node.line, |field| field.line);
            self.error(
                Some(name),
                line,
                format!(
                    "a {program} node's output is fixed: {described}; leave `output` out or \
                     declare exactly these fields"
                ),
            );
        }
        let line = node
            .use_node
            .as_ref()
            .map_or(node.line, |use_node| use_node.line);
        let required: &[&str] = if post {
            &["channel", "text"]
        } else {
            &["channel"]
        };
        for key in required {
            if !node.with.contains_key(*key) {
                self.error(
                    Some(name),
                    line,
                    format!("a {program} node needs `with.{key}`"),
                );
            }
        }
        for (key, value) in &node.with {
            let problem = match key.as_str() {
                "channel" | "text" | "thread" if keys.contains(&key.as_str()) => {
                    match value.as_str() {
                        None => Some("must be text".to_string()),
                        Some(text) if key != "thread" && text.trim().is_empty() => {
                            Some("must not be empty".to_string())
                        }
                        Some(text) => template::references(text)
                            .err()
                            .map(|error| format!("is not a valid template: {error}")),
                    }
                }
                "count" if !post => match value.as_integer() {
                    Some(count) if (1..=SLACK_READ_MAX_COUNT).contains(&count) => None,
                    _ => Some(format!(
                        "must be a whole number from 1 to {SLACK_READ_MAX_COUNT}"
                    )),
                },
                _ => {
                    self.error(
                        Some(name),
                        line,
                        format!(
                            "unknown `with` key '{key}' for a {program} node (allowed: {})",
                            keys.join(", ")
                        ),
                    );
                    continue;
                }
            };
            if let Some(problem) = problem {
                self.error(Some(name), line, format!("`with.{key}` {problem}"));
            }
        }
    }

    /// `with.items_from = "<node>.<field>"` names a list field of a node that runs before this one.
    fn check_items_from(&mut self, node: &'a Node, graph: &Graph<'a>) {
        let Some((source, field)) = node
            .with
            .get("items_from")
            .and_then(|value| value.as_str())
            .and_then(|reference| reference.split_once('.'))
        else {
            return;
        };
        let name = node.name.as_str();
        let line = node
            .use_node
            .as_ref()
            .map_or(node.line, |use_node| use_node.line);
        let Some(source_node) = self.definition.node(source) else {
            self.error(
                Some(name),
                line,
                format!("`with.items_from` names unknown node '{source}'"),
            );
            return;
        };
        match source_node
            .output
            .iter()
            .find(|output| output.name == field)
        {
            None => self.error(
                Some(name),
                line,
                format!("`with.items_from` names undeclared field '{field}' of '{source}'"),
            ),
            Some(output) if !matches!(output.field_type, FieldType::List(_)) => self.error(
                Some(name),
                line,
                format!("`with.items_from` field '{field}' of '{source}' is not a list"),
            ),
            Some(_) => {}
        }
        let (Some(&from), Some(&to)) = (graph.index.get(source), graph.index.get(name)) else {
            return;
        };
        let mut seen = vec![false; graph.edges.len()];
        let mut queue = VecDeque::from([from]);
        let mut runs_before = false;
        while let Some(at) = queue.pop_front() {
            for edge in &graph.edges[at] {
                if edge.to == to {
                    runs_before = true;
                }
                if !seen[edge.to] {
                    seen[edge.to] = true;
                    queue.push_back(edge.to);
                }
            }
        }
        if !runs_before || from == to {
            self.error(
                Some(name),
                line,
                format!("`with.items_from` names '{source}', which does not run before '{name}'"),
            );
        }
    }

    fn check_target(&mut self, node: &str, line: usize, what: &str, target: &str) {
        if !self.is_node(target) && !self.is_end(target) {
            self.error(
                Some(node),
                line,
                format!("{what} names unknown node or end '{target}'"),
            );
        }
    }

    fn check_auto_width(&mut self, name: &str, line: usize, fan_out: &FanOut) {
        if !fan_out.spread {
            self.error(Some(name), line, "width = \"auto\" needs spread = true");
        }
        if fan_out.min_per_branch.is_some() && fan_out.size.is_none() {
            self.error(
                Some(name),
                line,
                "fan_out.min_per_branch needs fan_out.size",
            );
        }
        if fan_out.min_per_branch == Some(0) {
            self.error(
                Some(name),
                line,
                "fan_out.min_per_branch must be at least 1",
            );
        }
        let min = fan_out.min_width.unwrap_or(1);
        if min == 0 {
            self.error(Some(name), line, "fan_out.min_width must be at least 1");
        }
        let Some(max) = fan_out.max_width else {
            self.error(Some(name), line, "width = \"auto\" needs fan_out.max_width");
            return;
        };
        if max == 0 {
            self.error(Some(name), line, "fan_out.max_width must be at least 1");
        } else if min > max {
            self.error(
                Some(name),
                line,
                format!("fan_out.min_width {min} is above fan_out.max_width {max}"),
            );
        }
        if fan_out.spread
            && let Some(limit) = &self.context.spread_limit
            && max > limit.max_branches
            && fan_out.over_limit != OverLimit::Inside
        {
            let (limit_max, setting) = (limit.max_branches, limit.setting.clone());
            self.error(
                Some(name),
                line,
                format!("spread: max_width {max} is above the limit {limit_max} ({setting})"),
            );
        }
    }

    fn check_beside_targets(&mut self, name: &str, line: usize, fan_out: &FanOut) {
        if fan_out.beside.is_empty() {
            return;
        }
        if !self.context.fan_beside {
            self.error(
                Some(name),
                line,
                "fan_out.beside is not turned on (workflows.fan_beside)",
            );
            return;
        }
        if !fan_out.spread {
            self.error(Some(name), line, "fan_out.beside needs a spread fan");
        }
        let mut seen = BTreeSet::new();
        for side in &fan_out.beside {
            if !seen.insert(side.as_str()) {
                self.error(
                    Some(name),
                    line,
                    format!("fan_out.beside lists '{side}' more than once"),
                );
                continue;
            }
            if *side == fan_out.to {
                self.error(
                    Some(name),
                    line,
                    format!("fan_out.beside '{side}' is the fan's own `to`"),
                );
                continue;
            }
            self.check_branch_target(name, line, "fan_out.beside", side);
            if self
                .definition
                .nodes
                .iter()
                .any(|node| node.name == *side && node.join.is_some())
            {
                self.error(
                    Some(name),
                    line,
                    format!("fan_out.beside '{side}' is a join, not a branch"),
                );
            }
        }
    }

    /// The joins a node's routes go to straight from it.
    fn joins_of(&self, graph: &Graph<'a>, node: usize) -> BTreeSet<usize> {
        graph.edges[node]
            .iter()
            .map(|edge| edge.to)
            .filter(|&to| self.definition.nodes[to].join.is_some())
            .collect()
    }

    fn check_branch_target(&mut self, node: &str, line: usize, what: &str, target: &str) {
        if self.is_node(target) {
            return;
        }
        if self.is_end(target) {
            self.error(
                Some(node),
                line,
                format!("{what} '{target}' is an end; a fan-out branch must start at a node"),
            );
        } else {
            self.error(
                Some(node),
                line,
                format!("{what} names unknown node '{target}'"),
            );
        }
    }

    fn check_route(&mut self, node: &'a Node, route: &'a Route) {
        let name = node.name.as_str();
        let line = route.line;

        match (&route.to, &route.fan_out) {
            (None, None) => self.error(Some(name), line, "a route needs `to` or `fan_out`"),
            (Some(_), Some(_)) => self.error(
                Some(name),
                line,
                "a route takes `to` or `fan_out`, not both",
            ),
            _ => {}
        }
        if route.default && !route.when.is_empty() {
            self.error(Some(name), line, "a default route takes no `when`");
        }

        if route.spread {
            if route.fan_out.is_some() {
                self.error(
                    Some(name),
                    line,
                    "a route takes `spread` with a `to` list, not with `fan_out`",
                );
            } else if !matches!(route.to, Some(Target::Many(_))) {
                self.error(
                    Some(name),
                    line,
                    "`spread` on a route needs a `to` list; a fan_out takes its own `spread`",
                );
            } else if !self.context.spread_kinds {
                self.error(
                    Some(name),
                    line,
                    "spread: a route with a `to` list cannot spread; spread kinds are off",
                );
            }
        }

        match &route.to {
            Some(Target::One(target)) => self.check_target(name, line, "route", target),
            Some(Target::Many(targets)) => {
                if targets.is_empty() {
                    self.error(Some(name), line, "a fan-out `to` list is empty");
                }
                for target in targets {
                    self.check_branch_target(name, line, "fan-out branch", target);
                }
            }
            None => {}
        }

        if let Some(fan_out) = &route.fan_out {
            self.check_branch_target(name, line, "fan_out.to", &fan_out.to);
            self.check_beside_targets(name, line, fan_out);
            match node.output.iter().find(|field| field.name == fan_out.over) {
                None => self.error(
                    Some(name),
                    line,
                    format!("fan_out.over names undeclared field '{}'", fan_out.over),
                ),
                Some(field) if !matches!(field.field_type, FieldType::List(_)) => self.error(
                    Some(name),
                    line,
                    format!("fan_out.over field '{}' is not a list", fan_out.over),
                ),
                Some(_) => {}
            }
            if let Some(width) = fan_out.width.and_then(Width::fixed) {
                let limit = self.context.fan_out_width;
                if width == 0 {
                    self.error(Some(name), line, "fan_out.width must be at least 1");
                } else if width > limit {
                    self.error(
                        Some(name),
                        line,
                        format!(
                            "fan_out.width {width} is above the limit {limit} \
                             (workflows.fan_out_width)"
                        ),
                    );
                }
            }
            if let Some(size) = &fan_out.size {
                match node.output.iter().find(|field| &field.name == size) {
                    None => self.error(
                        Some(name),
                        line,
                        format!("fan_out.size names undeclared field '{size}'"),
                    ),
                    Some(field)
                        if !matches!(field.field_type, FieldType::Number | FieldType::List(_)) =>
                    {
                        self.error(
                            Some(name),
                            line,
                            format!("fan_out.size field '{size}' is not a number or a list"),
                        )
                    }
                    Some(_) => {}
                }
                if fan_out.width != Some(Width::Auto) {
                    self.error(Some(name), line, "fan_out.size needs width = \"auto\"");
                }
            }
            if fan_out.width == Some(Width::Auto) {
                self.check_auto_width(name, line, fan_out);
            } else if fan_out.min_width.is_some() || fan_out.max_width.is_some() {
                self.error(
                    Some(name),
                    line,
                    "fan_out.min_width and fan_out.max_width mean nothing without width = \"auto\"",
                );
            }
            if fan_out.over_limit == OverLimit::Inside && !fan_out.spread {
                self.error(Some(name), line, "over_limit needs spread = true");
            }
            if fan_out.spread
                && let Some(width) = fan_out.width.and_then(Width::fixed)
                && let Some(limit) = &self.context.spread_limit
                && width > limit.max_branches
                && fan_out.over_limit != OverLimit::Inside
            {
                let (max, setting) = (limit.max_branches, limit.setting.clone());
                self.error(
                    Some(name),
                    line,
                    format!("spread: width {width} is above the limit {max} ({setting})"),
                );
            }
        }

        for condition in &route.when {
            match node
                .output
                .iter()
                .find(|field| field.name == condition.field)
            {
                None => self.error(
                    Some(name),
                    line,
                    format!("route on undeclared field '{}'", condition.field),
                ),
                Some(field) => match &field.field_type {
                    FieldType::Choice(values) => {
                        if !values.contains(&condition.value) {
                            self.error(
                                Some(name),
                                line,
                                format!(
                                    "'{}' is not a value of choice field '{}' ({})",
                                    condition.value,
                                    condition.field,
                                    values.join(", ")
                                ),
                            );
                        }
                    }
                    FieldType::List(_) => self.error(
                        Some(name),
                        line,
                        format!("route on list field '{}'", condition.field),
                    ),
                    FieldType::Data | FieldType::GraphEdits => self.error(
                        Some(name),
                        line,
                        format!("route on data field '{}'", condition.field),
                    ),
                    FieldType::Text | FieldType::Path | FieldType::Number => {}
                },
            }
        }

        match route.max_passes {
            Some(0) => self.error(Some(name), line, "max_passes must be at least 1"),
            Some(passes) => {
                let ceiling = self.context.ceilings.max_passes;
                if passes > ceiling {
                    self.error(
                        Some(name),
                        line,
                        format!(
                            "max_passes {passes} is above the ceiling {ceiling} \
                             (workflows.ceilings.max_passes)"
                        ),
                    );
                }
            }
            None => {}
        }
        if let Some(on_bound) = &route.on_bound {
            if route.max_passes.is_none() {
                self.error(
                    Some(name),
                    line,
                    "`on_bound` needs `max_passes` on the route",
                );
            }
            if on_bound != ON_BOUND_FAIL {
                self.check_target(name, line, "on_bound", on_bound);
            }
        }
    }

    /// A closed choice that routes needs a route for every value, or a default.
    fn check_coverage(&mut self, node: &'a Node) {
        let name = node.name.as_str();
        if node.routes.is_empty()
            || node
                .routes
                .iter()
                .any(|route| route.default || route.when.is_empty())
        {
            return;
        }

        // A checks node's `no_verdict` needs no route: unrouted, it holds the run.
        let checks = node.is_checks();
        let mut fields: Vec<(&str, Vec<&str>, usize)> = Vec::new();
        for field in &node.output {
            if let FieldType::Choice(values) = &field.field_type
                && node.routes.iter().any(|route| {
                    route
                        .when
                        .iter()
                        .any(|condition| condition.field == field.name)
                })
            {
                let values = values
                    .iter()
                    .map(String::as_str)
                    .filter(|value| !(checks && field.name == "verdict" && *value == NO_VERDICT))
                    .collect();
                fields.push((field.name.as_str(), values, field.line));
            }
        }
        if fields.is_empty() {
            return;
        }

        // A route is sure to match only when every condition names a routed choice field.
        let routes =
            node.routes
                .iter()
                .filter(|route| {
                    route.when.iter().all(|condition| {
                        fields.iter().any(|(field, _, _)| *field == condition.field)
                    })
                })
                .collect::<Vec<_>>();

        let combinations = fields.iter().try_fold(1usize, |total, (_, values, _)| {
            total.checked_mul(values.len())
        });
        let line = fields[0].2;
        let mut uncovered = Vec::new();
        match combinations {
            Some(count) if count <= MAX_COVERAGE_COMBINATIONS => {
                let mut choice = vec![0; fields.len()];
                'combinations: loop {
                    let covered = routes.iter().any(|route| {
                        route.when.iter().all(|condition| {
                            fields
                                .iter()
                                .zip(&choice)
                                .any(|((field, values, _), index)| {
                                    *field == condition.field && values[*index] == condition.value
                                })
                        })
                    });
                    if !covered {
                        uncovered.push(if fields.len() == 1 {
                            format!(
                                "no route for '{}' (field '{}') and no default route",
                                fields[0].1[choice[0]], fields[0].0
                            )
                        } else {
                            let values = fields
                                .iter()
                                .zip(&choice)
                                .map(|((field, values, _), index)| {
                                    format!("{field} = '{}'", values[*index])
                                })
                                .collect::<Vec<_>>()
                                .join(", ");
                            format!("no route for {values} and no default route")
                        });
                    }
                    let mut position = 0;
                    loop {
                        if position == choice.len() {
                            break 'combinations;
                        }
                        choice[position] += 1;
                        if choice[position] < fields[position].1.len() {
                            break;
                        }
                        choice[position] = 0;
                        position += 1;
                    }
                }
            }
            _ => {
                for (field, values, _) in &fields {
                    for value in values.iter() {
                        let mentioned = routes.iter().any(|route| {
                            route.when.iter().any(|condition| {
                                condition.field == *field && condition.value == *value
                            })
                        });
                        if !mentioned {
                            uncovered.push(format!(
                                "no route for '{value}' (field '{field}') and no default route"
                            ));
                        }
                    }
                }
            }
        }

        let total = uncovered.len();
        for message in uncovered.into_iter().take(MAX_NO_ROUTE_ERRORS) {
            self.error(Some(name), line, message);
        }
        if total > MAX_NO_ROUTE_ERRORS {
            self.error(
                Some(name),
                line,
                format!(
                    "{} more combinations of values have no route",
                    total - MAX_NO_ROUTE_ERRORS
                ),
            );
        }
    }

    fn graph(&self) -> Graph<'a> {
        let definition = self.definition;
        let index = definition
            .nodes
            .iter()
            .enumerate()
            .map(|(position, node)| (node.name.as_str(), position))
            .collect::<HashMap<_, _>>();
        let mut edges = vec![Vec::new(); definition.nodes.len()];
        let mut ends = vec![BTreeSet::new(); definition.nodes.len()];

        for (from, node) in definition.nodes.iter().enumerate() {
            for route in &node.routes {
                let bounded = route.max_passes.is_some();
                let mut add = |target: &'a str, kind: EdgeKind, bounded: bool| {
                    if let Some(&to) = index.get(target) {
                        edges[from].push(Edge {
                            to,
                            kind,
                            bounded,
                            line: route.line,
                        });
                    } else if definition.end(target).is_some() {
                        ends[from].insert(target);
                    }
                };
                match &route.to {
                    Some(Target::One(target)) => add(target, EdgeKind::To, bounded),
                    Some(Target::Many(targets)) => {
                        for target in targets {
                            add(target, EdgeKind::FanOut, bounded);
                        }
                    }
                    None => {}
                }
                if let Some(fan_out) = &route.fan_out {
                    add(&fan_out.to, EdgeKind::FanOut, bounded);
                    for side in &fan_out.beside {
                        add(side, EdgeKind::FanOut, bounded);
                    }
                }
                if bounded
                    && let Some(on_bound) = &route.on_bound
                    && on_bound != ON_BOUND_FAIL
                {
                    add(on_bound, EdgeKind::OnBound, false);
                }
            }
        }

        Graph { index, edges, ends }
    }

    fn check_graph(&mut self, graph: &Graph<'a>) {
        let definition = self.definition;
        let nodes = &definition.nodes;
        let count = nodes.len();

        // Reachability from start.
        let start = graph.index.get(definition.start_node()).copied();
        let mut reached = vec![false; count];
        if let Some(start) = start {
            let mut queue = VecDeque::from([start]);
            reached[start] = true;
            while let Some(node) = queue.pop_front() {
                for edge in &graph.edges[node] {
                    if !reached[edge.to] {
                        reached[edge.to] = true;
                        queue.push_back(edge.to);
                    }
                }
            }
            for (position, node) in nodes.iter().enumerate() {
                if !reached[position] {
                    self.error(
                        Some(&node.name),
                        node.line,
                        format!(
                            "node '{}' is unreachable from start '{}'",
                            node.name,
                            definition.start_node()
                        ),
                    );
                }
            }
        }

        // Nodes that can reach an end.
        let reaches_end = reverse_reach(graph, |node| !graph.ends[node].is_empty());
        for (position, node) in nodes.iter().enumerate() {
            if !reaches_end[position] {
                self.error(
                    Some(&node.name),
                    node.line,
                    format!("node '{}' cannot reach any end", node.name),
                );
            }
        }

        // Success ends and their promised outcomes.
        if start.is_some() {
            let mut any_success_reached = false;
            for end in definition
                .ends
                .iter()
                .filter(|end| end.kind == EndKind::Success)
            {
                let before_end =
                    reverse_reach(graph, |node| graph.ends[node].contains(end.name.as_str()));
                let on_path = (0..count)
                    .filter(|&node| reached[node] && before_end[node])
                    .collect::<Vec<_>>();
                if on_path.is_empty() {
                    continue;
                }
                any_success_reached = true;
                for &outcome in &end.outcomes {
                    let declared = on_path.iter().any(|&node| {
                        nodes[node]
                            .output
                            .iter()
                            .any(|field| field.outcome == Some(outcome))
                    });
                    if !declared {
                        let outcome = outcome_name(outcome);
                        self.error(
                            Some(&end.name),
                            end.line,
                            format!(
                                "end '{}' promises outcome '{outcome}' but no node on a path to \
                                 it declares a field with outcome = \"{outcome}\"",
                                end.name
                            ),
                        );
                    }
                }
            }
            let has_success = definition
                .ends
                .iter()
                .any(|end| end.kind == EndKind::Success);
            if has_success && !any_success_reached {
                self.error(
                    None,
                    definition.start_line(),
                    "no success end is reachable from start",
                );
            }
        }

        // Cycles: with bounded edges removed, the rest must be acyclic.
        let unbounded = graph
            .edges
            .iter()
            .map(|edges| {
                edges
                    .iter()
                    .filter(|edge| !edge.bounded)
                    .map(|edge| edge.to)
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let components = if self.context.loop_bound.is_some() {
            Vec::new()
        } else {
            strongly_connected(&unbounded)
        };
        for component in components {
            let is_cycle = component.len() > 1 || unbounded[component[0]].contains(&component[0]);
            if !is_cycle {
                continue;
            }
            let mut members = component.clone();
            members.sort_unstable();
            let first = members[0];
            let line = graph.edges[first]
                .iter()
                .find(|edge| !edge.bounded && members.contains(&edge.to))
                .map_or(nodes[first].line, |edge| edge.line);
            let names = members
                .iter()
                .map(|&node| nodes[node].name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            self.error(
                Some(&nodes[first].name),
                line,
                format!(
                    "cycle with no bounded edge through {names}; give one of its routes max_passes"
                ),
            );
        }

        self.check_fan_outs(graph);
    }

    /// A spread branch is exactly one node whose every route goes to the join.
    fn check_spread_branch(
        &mut self,
        graph: &Graph<'a>,
        source: &'a Node,
        route: &'a Route,
        target: &str,
    ) {
        let nodes = &self.definition.nodes;
        let Some(&branch) = graph.index.get(target) else {
            return;
        };
        let (name, line) = (source.name.as_str(), route.line);
        let node = &nodes[branch];
        if node.join.is_some() {
            return;
        }
        let label = node.name.as_str();
        let refuse = |this: &mut Self, why: &str| {
            this.error(Some(name), line, format!("spread: branch '{label}' {why}"));
        };

        let mut region = BTreeSet::from([branch]);
        let mut stack = vec![branch];
        while let Some(at) = stack.pop() {
            for edge in &graph.edges[at] {
                if nodes[edge.to].join.is_none() && region.insert(edge.to) {
                    stack.push(edge.to);
                }
            }
        }
        if region.len() > 1 {
            refuse(self, "has more than one node");
        }
        if node.routes.len() > 1 {
            refuse(self, "has more than one route out");
        }
        if node.gate.is_some() {
            refuse(self, "is a gate");
        }
        if self.context.spread_kinds {
            if node.use_node.is_some() && !node.is_checks() {
                let builtin = node
                    .use_node
                    .as_ref()
                    .map_or("", |used| used.value.as_str());
                refuse(
                    self,
                    &format!(
                        "is the builtin '{builtin}', which cannot write to the project in a \
                         spread branch"
                    ),
                );
            }
        } else if node.is_checks() {
            refuse(self, "is a checks node");
        } else if node.use_node.is_some() {
            refuse(self, "is a builtin node");
        }
        if self.definition.dispatcher {
            refuse(self, "is a dispatcher");
        }
        for out in &node.routes {
            if out.fan_out.is_some() || matches!(out.to, Some(Target::Many(_))) {
                refuse(self, "has a fan-out of its own");
            }
            if out.max_passes.is_some() {
                refuse(self, "has a route with max_passes");
            }
            if let Some(Target::One(target)) = &out.to
                && graph
                    .index
                    .get(target.as_str())
                    .is_none_or(|&to| nodes[to].join.is_none())
                && region.len() == 1
            {
                refuse(self, "has a route that does not go to the join");
            }
        }
    }

    /// Each side node is a spread branch that reaches the same join as the fan's `to`.
    fn check_beside_branches(
        &mut self,
        graph: &Graph<'a>,
        source: &'a Node,
        route: &'a Route,
        fan_out: &'a FanOut,
    ) {
        let nodes = &self.definition.nodes;
        let Some(&main) = graph.index.get(fan_out.to.as_str()) else {
            return;
        };
        let main_joins = self.joins_of(graph, main);
        let mut checked = BTreeSet::new();
        for side in &fan_out.beside {
            let Some(&at) = graph.index.get(side.as_str()) else {
                continue;
            };
            if side == &fan_out.to || nodes[at].join.is_some() || !checked.insert(at) {
                continue;
            }
            self.check_spread_branch(graph, source, route, side);
            let side_joins = self.joins_of(graph, at);
            if !side_joins.is_empty() && !main_joins.is_empty() && side_joins != main_joins {
                let name = |joins: &BTreeSet<usize>| {
                    joins
                        .iter()
                        .map(|&join| self.definition.nodes[join].name.as_str())
                        .collect::<Vec<_>>()
                        .join("', '")
                };
                let (side_join, main_join) = (name(&side_joins), name(&main_joins));
                self.error(
                    Some(&source.name),
                    route.line,
                    format!("side node '{side}' joins '{side_join}', the fan joins '{main_join}'"),
                );
            }
        }
    }

    /// The declarations of a node's `files`: where it may declare them and the shape of each.
    fn check_files(&mut self, node: &Node) {
        let (name, Some(line)) = (node.name.as_str(), node.files_line) else {
            return;
        };
        if node.kind.value == NodeKind::Agent {
            self.error(
                Some(name),
                line,
                "files: an agent node cannot declare files; an agent returns its work by committing",
            );
            return;
        }
        if !self.roles.contains_key(name) {
            self.error(
                Some(name),
                line,
                format!("files: node '{name}' is not in a fan branch"),
            );
            return;
        }
        if node.files.len() > FILES_PER_NODE_MAX {
            self.error(
                Some(name),
                line,
                format!(
                    "files: {} entries; a node declares at most {FILES_PER_NODE_MAX}",
                    node.files.len()
                ),
            );
        }
        let mut seen = BTreeSet::new();
        for file in &node.files {
            self.check_file_decl(name, file, &mut seen);
        }
    }

    fn check_file_decl<'f>(
        &mut self,
        node: &str,
        file: &'f FileDecl,
        seen: &mut BTreeSet<&'f str>,
    ) {
        let line = file.line;
        if file.name.is_empty() {
            self.error(Some(node), line, "files: an entry needs a `name` (text)");
        } else if !file
            .name
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
        {
            self.error(
                Some(node),
                line,
                format!(
                    "files: name '{}' may use only lowercase letters, digits, '-' and '_'",
                    file.name
                ),
            );
        } else if !seen.insert(file.name.as_str()) {
            self.error(
                Some(node),
                line,
                format!("files: name '{}' is declared more than once", file.name),
            );
        }
        if file.path.is_empty() {
            self.error(Some(node), line, "files: an entry needs a `path` (text)");
        } else if file.path.starts_with(['/', '\\']) || Path::new(&file.path).is_absolute() {
            self.error(
                Some(node),
                line,
                format!("files: path '{}' must be relative", file.path),
            );
        } else if file.path.split(['/', '\\']).any(|part| part == "..") {
            self.error(
                Some(node),
                line,
                format!("files: path '{}' must not contain `..`", file.path),
            );
        }
        if let Some(max) = file.max_bytes
            && !(1..=FILE_BYTES_MAX).contains(&max)
        {
            self.error(
                Some(node),
                line,
                format!("files: max_bytes {max} must be from 1 to {FILE_BYTES_MAX}"),
            );
        }
        for key in &file.unknown {
            self.error(
                Some(node),
                line,
                format!("files: unknown key '{key}' in an entry"),
            );
        }
    }

    /// The joins a fan's branches lead to, following the edges `check_fan_outs` follows.
    fn fan_joins(&self, graph: &Graph<'a>, fan: usize) -> BTreeSet<usize> {
        let nodes = &self.definition.nodes;
        let mut joins = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut stack = Vec::new();
        for edge in graph.edges[fan]
            .iter()
            .filter(|edge| edge.kind == EdgeKind::FanOut)
        {
            stack.push(edge.to);
        }
        while let Some(node) = stack.pop() {
            if nodes[node].join.is_some() {
                joins.insert(node);
            } else if seen.insert(node) {
                stack.extend(
                    graph.edges[node]
                        .iter()
                        .filter(|edge| edge.kind != EdgeKind::FanOut && !edge.bounded)
                        .map(|edge| edge.to),
                );
            }
        }
        joins
    }

    /// Every node reachable from `from` by any edge, `from` included.
    fn reachable_from(graph: &Graph<'a>, from: &BTreeSet<usize>) -> BTreeSet<usize> {
        let mut seen = from.clone();
        let mut stack: Vec<usize> = from.iter().copied().collect();
        while let Some(node) = stack.pop() {
            for edge in &graph.edges[node] {
                if seen.insert(edge.to) {
                    stack.push(edge.to);
                }
            }
        }
        seen
    }

    /// The `files.<node>.<name>` references in agent prompts and `with` strings.
    fn check_file_references(&mut self, graph: &Graph<'a>) {
        let definition = self.definition;
        for reader in &definition.nodes {
            let mut texts: Vec<(&str, usize)> = Vec::new();
            // The prompt file's text, read the way a run renders it; the path itself when there
            // is no reader or the file cannot be read.
            let prompt_text = reader
                .prompt
                .as_ref()
                .filter(|_| reader.kind.value == NodeKind::Agent)
                .and_then(|prompt| {
                    let dir = self.context.prompt_dir.as_ref()?;
                    normalize(&prompt.value)?;
                    std::fs::read_to_string(dir.join(&prompt.value)).ok()
                });
            if reader.kind.value == NodeKind::Agent
                && let Some(prompt) = &reader.prompt
            {
                texts.push((
                    prompt_text.as_deref().unwrap_or(prompt.value.as_str()),
                    prompt.line,
                ));
            }
            for value in reader.with.values() {
                collect_strings(value, reader.line, &mut texts);
            }
            for (text, line) in texts {
                let Ok(found) = template::references(text) else {
                    continue;
                };
                for reference in found {
                    if let Some(rest) = reference.name.strip_prefix("files.") {
                        self.check_file_reference(graph, reader, line, rest);
                    }
                }
            }
        }
    }

    fn check_file_reference(&mut self, graph: &Graph<'a>, reader: &Node, line: usize, rest: &str) {
        let definition = self.definition;
        let reference = format!("files.{rest}");
        let reader_name = Some(reader.name.as_str());
        let Some((node_name, file_name)) = rest.split_once('.') else {
            self.error(
                reader_name,
                line,
                format!("'{{{{{reference}}}}}' must be files.<node>.<name>"),
            );
            return;
        };
        let Some(target) = definition.node(node_name) else {
            self.error(
                reader_name,
                line,
                format!("'{{{{{reference}}}}}' names undeclared node '{node_name}'"),
            );
            return;
        };
        let Some(file) = target.files.iter().find(|file| file.name == file_name) else {
            self.error(
                reader_name,
                line,
                format!("'{{{{{reference}}}}}': node '{node_name}' declares no file '{file_name}'"),
            );
            return;
        };
        let Some(role) = self.roles.get(node_name) else {
            return;
        };
        let BranchRole::Once { fan } = role else {
            self.error(
                reader_name,
                line,
                format!(
                    "'{{{{{reference}}}}}': node '{node_name}' runs once per item; read the \
                     state document instead"
                ),
            );
            return;
        };
        if file.optional {
            self.error(
                reader_name,
                line,
                format!("'{{{{{reference}}}}}': file '{file_name}' is optional and may be missing"),
            );
            return;
        }
        let (Some(&fan), Some(&at)) = (
            graph.index.get(fan.as_str()),
            graph.index.get(reader.name.as_str()),
        ) else {
            return;
        };
        let after = Self::reachable_from(graph, &self.fan_joins(graph, fan));
        if !after.contains(&at) {
            self.error(
                reader_name,
                line,
                format!(
                    "'{{{{{reference}}}}}': node '{}' does not run after the join of fan '{}'",
                    reader.name, definition.nodes[fan].name
                ),
            );
        }
    }

    fn check_fan_outs(&mut self, graph: &Graph<'a>) {
        let nodes = &self.definition.nodes;
        let is_join = |node: usize| nodes[node].join.is_some();
        let mut fed_joins = BTreeSet::new();

        for (source, source_node) in nodes.iter().enumerate() {
            let branches = graph.edges[source]
                .iter()
                .filter(|edge| edge.kind == EdgeKind::FanOut)
                .map(|edge| edge.to)
                .collect::<BTreeSet<_>>();
            for branch in branches {
                if is_join(branch) {
                    fed_joins.insert(branch);
                    continue;
                }

                // The branch: every node reached before a join, following unbounded edges.
                let mut region = BTreeSet::from([branch]);
                let mut stack = vec![branch];
                let mut nested = BTreeSet::new();
                while let Some(node) = stack.pop() {
                    for edge in &graph.edges[node] {
                        if edge.kind == EdgeKind::FanOut {
                            nested.insert((node, edge.line));
                            continue;
                        }
                        if edge.bounded {
                            continue;
                        }
                        if is_join(edge.to) {
                            fed_joins.insert(edge.to);
                        } else if region.insert(edge.to) {
                            stack.push(edge.to);
                        }
                    }
                }

                for &(node, line) in &nested {
                    self.error(
                        Some(&nodes[node].name),
                        line,
                        format!(
                            "a fan-out inside a branch of fan-out '{}' is not supported in v1",
                            source_node.name
                        ),
                    );
                }

                for &node in &region {
                    for edge in &graph.edges[node] {
                        if edge.bounded && !region.contains(&edge.to) && !is_join(edge.to) {
                            self.error(
                                Some(&nodes[node].name),
                                edge.line,
                                format!(
                                    "a bounded edge from a branch of fan-out '{}' to '{}' \
                                     outside it is not supported in v1",
                                    source_node.name, nodes[edge.to].name
                                ),
                            );
                        }
                    }
                }

                // Every node of the branch must lead to a join or an end inside the branch.
                let mut done = region
                    .iter()
                    .filter(|&&node| {
                        !graph.ends[node].is_empty()
                            || nested.iter().any(|(nested, _)| *nested == node)
                            || graph.edges[node]
                                .iter()
                                .any(|edge| !edge.bounded && is_join(edge.to))
                    })
                    .copied()
                    .collect::<BTreeSet<_>>();
                loop {
                    let more = region
                        .iter()
                        .filter(|node| !done.contains(node))
                        .filter(|&&node| {
                            graph.edges[node]
                                .iter()
                                .any(|edge| region.contains(&edge.to) && done.contains(&edge.to))
                        })
                        .copied()
                        .collect::<Vec<_>>();
                    if more.is_empty() {
                        break;
                    }
                    done.extend(more);
                }
                for &node in &region {
                    if !done.contains(&node) {
                        self.error(
                            Some(&nodes[node].name),
                            nodes[node].line,
                            format!(
                                "in a branch of fan-out '{}', node '{}' reaches no join or end",
                                source_node.name, nodes[node].name
                            ),
                        );
                    }
                }
            }
        }

        for source_node in nodes {
            for route in &source_node.routes {
                if let Some(fan_out) = &route.fan_out
                    && fan_out.spread
                {
                    self.check_spread_branch(graph, source_node, route, &fan_out.to);
                    if self.context.fan_beside {
                        self.check_beside_branches(graph, source_node, route, fan_out);
                    }
                }
                if route.spread
                    && self.context.spread_kinds
                    && let Some(Target::Many(targets)) = &route.to
                    && route.fan_out.is_none()
                {
                    for target in targets {
                        let is_join = graph
                            .index
                            .get(target.as_str())
                            .is_some_and(|&at| nodes[at].join.is_some());
                        if is_join || self.definition.ends.iter().any(|end| end.name == *target) {
                            // A join or an end gets no branch key, so the scheduler would run
                            // the route as a plain fan.
                            self.error(
                                Some(&source_node.name),
                                route.line,
                                format!("spread: target '{target}' is a join/end, not a branch"),
                            );
                            continue;
                        }
                        self.check_spread_branch(graph, source_node, route, target);
                    }
                }
            }
        }

        for (position, node) in nodes.iter().enumerate() {
            if let Some(join) = &node.join
                && !fed_joins.contains(&position)
            {
                self.error(
                    Some(&node.name),
                    join.line,
                    format!("the join on '{}' is fed by no fan-out", node.name),
                );
            }
        }
    }
}

/// Every string of a `with` value, nested ones too, with the line to report it on.
fn collect_strings<'v>(value: &'v toml::Value, line: usize, out: &mut Vec<(&'v str, usize)>) {
    match value {
        toml::Value::String(text) => out.push((text, line)),
        toml::Value::Array(items) => items
            .iter()
            .for_each(|item| collect_strings(item, line, out)),
        toml::Value::Table(table) => table
            .values()
            .for_each(|item| collect_strings(item, line, out)),
        _ => {}
    }
}

/// Whether two outputs declare the same fields, in any order and on any line.
fn same_output(declared: &[OutputField], fixed: &[OutputField]) -> bool {
    declared.len() == fixed.len()
        && fixed.iter().all(|want| {
            declared.iter().any(|field| {
                field.name == want.name
                    && field.field_type == want.field_type
                    && field.optional == want.optional
                    && field.outcome == want.outcome
            })
        })
}

/// Whether a `with` value is a list of strings.
fn is_text_list(value: &toml::Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().all(toml::Value::is_str))
}

/// A declared cap and the ceiling it must stay within.
struct Cap<'k> {
    key: &'k str,
    value: f64,
    inherited: bool,
    ceiling: f64,
    /// The setting that holds the ceiling, named in the diagnostic.
    ceiling_name: String,
}

/// Whether a cap takes the spread ceiling: a minutes cap a spread branch sets itself.
fn value_spread(key: &str, inherited: bool, spread: bool) -> bool {
    spread && key == "max_minutes" && !inherited
}

fn from_defaults(inherited: bool) -> &'static str {
    if inherited { " (from [defaults])" } else { "" }
}

/// The node's own value, else the default, with its line and whether it came from `[defaults]`.
fn pick<'v, T>(
    own: Option<&'v T>,
    own_line: Option<usize>,
    default: Option<&'v T>,
    default_line: Option<usize>,
) -> Option<(&'v T, Option<usize>, bool)> {
    match own {
        Some(value) => Some((value, own_line, false)),
        None => default.map(|value| (value, default_line, true)),
    }
}

/// The nodes from which some node matching `target` can be reached (the targets included).
fn reverse_reach(graph: &Graph<'_>, target: impl Fn(usize) -> bool) -> Vec<bool> {
    let count = graph.edges.len();
    let mut predecessors = vec![Vec::new(); count];
    for (from, edges) in graph.edges.iter().enumerate() {
        for edge in edges {
            predecessors[edge.to].push(from);
        }
    }
    let mut marked = (0..count).map(&target).collect::<Vec<_>>();
    let mut queue = (0..count)
        .filter(|&node| marked[node])
        .collect::<VecDeque<_>>();
    while let Some(node) = queue.pop_front() {
        for &from in &predecessors[node] {
            if !marked[from] {
                marked[from] = true;
                queue.push_back(from);
            }
        }
    }
    marked
}

/// Tarjan's strongly connected components.
pub(crate) fn strongly_connected(adjacency: &[Vec<usize>]) -> Vec<Vec<usize>> {
    struct State<'g> {
        adjacency: &'g [Vec<usize>],
        next: usize,
        index: Vec<Option<usize>>,
        low: Vec<usize>,
        on_stack: Vec<bool>,
        stack: Vec<usize>,
        components: Vec<Vec<usize>>,
    }

    fn visit(state: &mut State<'_>, node: usize) {
        state.index[node] = Some(state.next);
        state.low[node] = state.next;
        state.next += 1;
        state.stack.push(node);
        state.on_stack[node] = true;
        for &next in &state.adjacency[node] {
            match state.index[next] {
                None => {
                    visit(state, next);
                    state.low[node] = state.low[node].min(state.low[next]);
                }
                Some(index) if state.on_stack[next] => {
                    state.low[node] = state.low[node].min(index);
                }
                Some(_) => {}
            }
        }
        if Some(state.low[node]) == state.index[node] {
            let mut component = Vec::new();
            while let Some(member) = state.stack.pop() {
                state.on_stack[member] = false;
                component.push(member);
                if member == node {
                    break;
                }
            }
            state.components.push(component);
        }
    }

    let count = adjacency.len();
    let mut state = State {
        adjacency,
        next: 0,
        index: vec![None; count],
        low: vec![0; count],
        on_stack: vec![false; count],
        stack: Vec::new(),
        components: Vec::new(),
    };
    for node in 0..count {
        if state.index[node].is_none() {
            visit(&mut state, node);
        }
    }
    state.components
}
