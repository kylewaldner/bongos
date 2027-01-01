//! The tool-call policy of agent steps: rules a project, a workflow and a node declare, the
//! built-in rules every agent step gets, and [`decide`], which the hook mode
//! ([`crate::hook`]) runs on each tool call.
//!
//! Rules live in `definitions/policy/*.toml` (the project default is `policy/default.toml`), in a
//! workflow's `[policy]` table (`use = ["<file stem>"]` naming files under `policy/`, plus inline
//! `[[policy.rules]]`) and in a node's `policy = { use = [..], rules = [..] }`. The effective set
//! of a node is the union of the project default, the workflow and the node: nothing below
//! removes a rule above, and when several rules match a call the strongest action wins
//! (`stop`, then `refuse`, then `ask_once`, then `count`).
//!
//! ```toml
//! [[rules]]
//! id = "no-recursive-grep"
//! match = { command = ["grep"], flags_any = ["-r", "-R", "--recursive"], operands = "not_all_files", skip_operands = 1 }
//! action = "refuse"
//! message = "search one named file, or use the project's search tool"
//! ```
//!
//! A command rule applies to every simple command of the Bash tool's command line (pipelines,
//! lists, subshells, command substitutions), split with the shell parser. A command line that
//! does not parse, is too long or nests too deep ([`MAX_COMMAND_BYTES`],
//! [`MAX_COMMAND_NESTING`]), or a simple command whose program is not a plain word (`$cmd`,
//! `r*`), is refused under any command rule. A user command rule checks only the program of each
//! simple command: it does not look inside wrappers (`env`, `xargs`, `sudo`, `bash -c`). The built-in `nested-agent` reads wider than the
//! others: see `agent_hit`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::edit_match::{self, EditHit, EditKeys};
use crate::secrets::{PatternList, SecretPatterns};

/// Refuses a shell command that names the runner's own command as a word (its program, after a
/// wrapper, or inside a `-c` line): a nested CLI session would escape the hook.
pub const NESTED_AGENT: &str = "nested-agent";
/// The id a built-in rule's refusal carries when the command line could not be parsed at all, so
/// the ledger does not blame a rule that names nothing in the command.
pub const UNPARSEABLE_COMMAND: &str = "unparseable-command";
/// Stops a Bash command or a written file that matches a secret pattern.
pub const SECRET_PATTERN: &str = "secret-pattern";
/// Refuses the Task tool where hooks are not known to reach Task-tool children.
pub const TASK_UNHOOKED: &str = "task-unhooked";
/// Refuses Claude's question tool in unattended runs.
pub const NO_ASK_TOOL: &str = "no-ask-tool";
/// The source of every built-in rule ([`Rule::source`]).
pub const BUILT_IN_SOURCE: &str = "built-in";
/// The ids of the built-in rules; no declared rule may take one.
pub const BUILT_IN_IDS: [&str; 4] = [NESTED_AGENT, SECRET_PATTERN, TASK_UNHOOKED, NO_ASK_TOOL];

/// Whether the installed Claude CLI was found to run `PreToolUse` hooks for Task-tool child
/// agents. Its binary names the child marker fields, but no recorded run has shown a hook
/// firing for a child, so it is not assumed and `task-unhooked` is added.
pub const HOOKS_REACH_TASK_CHILDREN: bool = false;

/// The Claude tool that runs shell commands; command rules apply to it.
pub const BASH_TOOL: &str = "Bash";
/// The Claude tool that writes a whole file.
pub const WRITE_TOOL: &str = "Write";
/// The Claude tool that edits part of a file.
pub const EDIT_TOOL: &str = "Edit";
/// The Claude tool that starts a child agent.
pub const TASK_TOOL: &str = "Task";
/// Every name the child-agent tool goes by: `Task`, and `Agent` in newer Claude CLIs.
pub const CHILD_AGENT_TOOLS: [&str; 2] = [TASK_TOOL, "Agent"];
/// The Claude tool that asks the person a question.
pub const ASK_TOOL: &str = "AskUserQuestion";

/// The folder under `definitions/` holding policy files.
pub const POLICY_FOLDER: &str = "policy";
/// The project default policy file, inside [`POLICY_FOLDER`].
pub const DEFAULT_FILE: &str = "default.toml";
/// The workflow table and the node key that declare rules.
pub const POLICY_KEY: &str = "policy";

/// What a matching rule does. Ordered by strength: a later variant wins over an earlier one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Count,
    AskOnce,
    Refuse,
    Stop,
}

impl Action {
    pub fn word(self) -> &'static str {
        match self {
            Action::Count => "count",
            Action::AskOnce => "ask_once",
            Action::Refuse => "refuse",
            Action::Stop => "stop",
        }
    }

    fn parse(word: &str) -> Option<Self> {
        Some(match word {
            "count" => Action::Count,
            "ask_once" => Action::AskOnce,
            "refuse" => Action::Refuse,
            "stop" => Action::Stop,
            _ => return None,
        })
    }
}

/// Which operands a command rule's simple command must have for the rule to apply, after
/// `skip_operands` (a pattern argument, say) are left out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operands {
    /// Any operands, or none.
    #[default]
    Any,
    /// None, or one that is not an existing regular file (a directory, a glob, a variable, a
    /// missing path): the command searches more than named files.
    NotAllFiles,
    /// No operand at all.
    None,
}

impl Operands {
    pub fn word(self) -> &'static str {
        match self {
            Operands::Any => "any",
            Operands::NotAllFiles => "not_all_files",
            Operands::None => "none",
        }
    }

    fn parse(word: &str) -> Option<Self> {
        Some(match word {
            "any" => Operands::Any,
            "not_all_files" => Operands::NotAllFiles,
            "none" => Operands::None,
            _ => return None,
        })
    }

    fn is_any(&self) -> bool {
        *self == Operands::Any
    }
}

/// `policy.mode`: `enforce` refuses and stops; `audit` logs what it would do and allows
/// everything, stops included.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Enforce,
    Audit,
}

impl Mode {
    pub fn word(self) -> &'static str {
        match self {
            Mode::Enforce => "enforce",
            Mode::Audit => "audit",
        }
    }

    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "enforce" => Some(Mode::Enforce),
            "audit" => Some(Mode::Audit),
            _ => None,
        }
    }

    /// The mode of the most specific layer that states one (workflow, then project, then the
    /// app setting); `enforce` when none does.
    pub fn layered(app: Option<Mode>, project: Option<Mode>, workflow: Option<Mode>) -> Mode {
        workflow.or(project).or(app).unwrap_or_default()
    }
}

/// What a rule matches: a tool by name or glob, or the simple commands of a shell command.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Match {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Program basenames.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flags_any: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flags_none: Vec<String>,
    #[serde(default, skip_serializing_if = "Operands::is_any")]
    pub operands: Operands,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skip_operands: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args_regex: Option<String>,
    /// Globs of the paths an edit tool writes ([`crate::edit_match`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edit_paths: Vec<String>,
    /// TOML keys an edit tool may not change in matching files ([`crate::edit_match`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edit_keys: Vec<EditKeys>,
    /// Directories an edit tool may write inside; an edit of any other path matches
    /// ([`crate::edit_match`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edit_outside: Vec<String>,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

impl Match {
    fn is_command(&self) -> bool {
        !self.command.is_empty()
    }

    /// Whether the match names an edit key, which applies it to the edit tools.
    pub fn is_edit(&self) -> bool {
        !self.edit_paths.is_empty() || !self.edit_keys.is_empty() || !self.edit_outside.is_empty()
    }
}

/// One rule.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    #[serde(rename = "match")]
    pub matcher: Match,
    pub action: Action,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
    /// Where it was declared: `built-in`, `project`, `workflow` or `node`, with the policy file
    /// it came from (`project policy/default.toml`). Shown, never matched.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
}

impl Rule {
    /// Whether the app adds this rule to every agent step, rather than a project, workflow or
    /// node declaring it.
    pub fn is_built_in(&self) -> bool {
        self.source == BUILT_IN_SOURCE
    }

    /// The rule without its source, to compare what two declarations ask for.
    fn body(&self) -> (&str, &Match, Action, &str) {
        (&self.id, &self.matcher, self.action, &self.message)
    }
}

/// A problem with a declaration, on the line it names (1 when not known).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub line: usize,
    pub message: String,
}

// ---------------------------------------------------------------------------------------------
// Parsing and validation
// ---------------------------------------------------------------------------------------------

const RULE_KEYS: [&str; 4] = ["id", "match", "action", "message"];
const MATCH_KEYS: [&str; 10] = [
    "tool",
    "command",
    "flags_any",
    "flags_none",
    "operands",
    "skip_operands",
    "args_regex",
    "edit_paths",
    "edit_keys",
    "edit_outside",
];

/// Reads `edit_paths`, `edit_keys` and `edit_outside` into `matcher`.
fn parse_edit_keys(table: &toml::Table, matcher: &mut Match, problems: &mut Vec<String>) {
    let paths = |key: &str, problems: &mut Vec<String>| -> Vec<String> {
        let Some(value) = table.get(key) else {
            return Vec::new();
        };
        match string_list(value, key) {
            Ok(items) if items.is_empty() => {
                problems.push(format!("`{key}` names at least one path"));
                items
            }
            Ok(items) => items,
            Err(problem) => {
                problems.push(problem);
                Vec::new()
            }
        }
    };
    matcher.edit_paths = paths("edit_paths", problems);
    for glob in &matcher.edit_paths {
        if !edit_match::valid_glob(glob) {
            problems.push(format!("`edit_paths` holds an invalid glob `{glob}`"));
        }
    }
    matcher.edit_outside = paths("edit_outside", problems);
    for dir in &matcher.edit_outside {
        if !Path::new(dir).is_absolute() {
            problems.push(format!(
                "`edit_outside` holds absolute directories, not `{dir}`"
            ));
        }
    }
    let entries: Vec<&toml::Table> = match table.get("edit_keys") {
        None => Vec::new(),
        Some(toml::Value::Table(one)) => vec![one],
        Some(toml::Value::Array(items)) => {
            let tables: Vec<&toml::Table> =
                items.iter().filter_map(|item| item.as_table()).collect();
            if tables.len() != items.len() || tables.is_empty() {
                problems.push("`edit_keys` is a table or a list of tables".to_string());
            }
            tables
        }
        Some(_) => {
            problems.push("`edit_keys` is a table or a list of tables".to_string());
            Vec::new()
        }
    };
    for entry in entries {
        if let Some(unknown) = entry
            .keys()
            .find(|key| !matches!(key.as_str(), "files" | "keys" | "why"))
        {
            problems.push(format!("unknown key `{unknown}` in `edit_keys`"));
        }
        let list = |key: &str, problems: &mut Vec<String>| match entry.get(key) {
            Some(value) => match string_list(value, key) {
                Ok(items) if !items.is_empty() => items,
                Ok(_) => {
                    problems.push(format!("`edit_keys` names at least one of `{key}`"));
                    Vec::new()
                }
                Err(problem) => {
                    problems.push(problem);
                    Vec::new()
                }
            },
            None => {
                problems.push(format!("`edit_keys` needs `{key}`"));
                Vec::new()
            }
        };
        let files = list("files", problems);
        let keys = list("keys", problems);
        for glob in &files {
            if !edit_match::valid_glob(glob) {
                problems.push(format!("`edit_keys` holds an invalid glob `{glob}`"));
            }
        }
        for key in &keys {
            if key.split('.').any(|segment| segment.trim().is_empty()) {
                problems.push(format!("`edit_keys` key path `{key}` has an empty segment"));
            }
        }
        let why = entry
            .get("why")
            .and_then(toml::Value::as_str)
            .unwrap_or_default()
            .to_string();
        matcher.edit_keys.push(EditKeys { files, keys, why });
    }
}

fn string_list(value: &toml::Value, key: &str) -> Result<Vec<String>, String> {
    match value {
        toml::Value::String(one) => Ok(vec![one.clone()]),
        toml::Value::Array(items) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("`{key}` holds only strings"))
            })
            .collect(),
        _ => Err(format!("`{key}` is a string or a list of strings")),
    }
}

/// Reads one rule table; every problem found, in plain words.
pub fn parse_rule(table: &toml::Table) -> Result<Rule, Vec<String>> {
    let mut problems = Vec::new();
    for key in table.keys() {
        if !RULE_KEYS.contains(&key.as_str()) {
            problems.push(format!("unknown key `{key}` in a rule"));
        }
    }
    let id = match table.get("id") {
        Some(toml::Value::String(id)) => id.clone(),
        Some(_) => {
            problems.push("`id` is a string".to_string());
            String::new()
        }
        None => {
            problems.push("a rule needs an `id`".to_string());
            String::new()
        }
    };
    let named = |message: String| {
        if id.is_empty() {
            message
        } else {
            format!("rule `{id}`: {message}")
        }
    };
    if !id.is_empty() {
        if !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            problems.push(named(
                "an id holds only letters, digits, `-` and `_`".to_string(),
            ));
        }
        if BUILT_IN_IDS.contains(&id.as_str()) {
            problems.push(named("this id belongs to a built-in rule".to_string()));
        }
    }
    let action = match table.get("action") {
        Some(toml::Value::String(word)) => match Action::parse(word) {
            Some(action) => Some(action),
            None => {
                problems.push(named(format!(
                    "unknown action `{word}`; use refuse, count, ask_once or stop"
                )));
                None
            }
        },
        Some(_) => {
            problems.push(named("`action` is a string".to_string()));
            None
        }
        None => {
            problems.push(named("a rule needs an `action`".to_string()));
            None
        }
    };
    let message = match table.get("message") {
        Some(toml::Value::String(message)) => message.trim().to_string(),
        Some(_) => {
            problems.push(named("`message` is a string".to_string()));
            String::new()
        }
        None => String::new(),
    };
    if message.is_empty() && action.is_some_and(|action| action != Action::Count) {
        problems.push(named(
            "a rule that refuses, asks or stops needs a `message` naming the route to take instead"
                .to_string(),
        ));
    }
    let matcher = match table.get("match") {
        Some(toml::Value::Table(table)) => match parse_match(table) {
            Ok(matcher) => Some(matcher),
            Err(found) => {
                problems.extend(found.into_iter().map(&named));
                None
            }
        },
        Some(_) => {
            problems.push(named("`match` is a table".to_string()));
            None
        }
        None => {
            problems.push(named("a rule needs a `match`".to_string()));
            None
        }
    };
    match (matcher, action) {
        (Some(matcher), Some(action)) if problems.is_empty() => Ok(Rule {
            id,
            matcher,
            action,
            message,
            source: String::new(),
        }),
        _ => Err(problems),
    }
}

fn parse_match(table: &toml::Table) -> Result<Match, Vec<String>> {
    let mut problems = Vec::new();
    for key in table.keys() {
        if !MATCH_KEYS.contains(&key.as_str()) {
            problems.push(format!("unknown key `{key}` in `match`"));
        }
    }
    let mut matcher = Match::default();
    match table.get("tool") {
        Some(toml::Value::String(tool)) if !tool.trim().is_empty() => {
            matcher.tool = Some(tool.trim().to_string());
        }
        Some(_) => problems.push("`tool` is a tool name or glob".to_string()),
        None => {}
    }
    if let Some(value) = table.get("command") {
        match string_list(value, "command") {
            Ok(commands) => {
                for command in &commands {
                    if command.trim().is_empty() {
                        problems.push("`command` names a program".to_string());
                    } else if command.contains('/') {
                        problems.push(format!(
                            "`command` names program basenames, not paths: `{command}`"
                        ));
                    }
                }
                if commands.is_empty() {
                    problems.push("`command` names at least one program".to_string());
                }
                matcher.command = commands;
            }
            Err(problem) => problems.push(problem),
        }
    }
    parse_edit_keys(table, &mut matcher, &mut problems);
    let edit = ["edit_paths", "edit_keys", "edit_outside"]
        .iter()
        .any(|key| table.contains_key(*key));
    match (&matcher.tool, matcher.is_command()) {
        (Some(_), true) => {
            problems.push("`match` names a `tool` or a `command`, not both".to_string())
        }
        (None, false) if !table.contains_key("command") && !edit => {
            problems.push("`match` names a `tool` or a `command`".to_string())
        }
        _ => {}
    }
    if edit && table.contains_key("command") {
        problems.push("the edit keys apply to edit tools, not to a `command` match".to_string());
    }
    let command_only = |key: &str, problems: &mut Vec<String>| {
        if matcher.tool.is_some() || edit {
            problems.push(format!("`{key}` applies only to a `command` match"));
        }
    };
    for key in ["flags_any", "flags_none"] {
        let Some(value) = table.get(key) else {
            continue;
        };
        command_only(key, &mut problems);
        match string_list(value, key) {
            Ok(flags) => {
                for flag in &flags {
                    if !flag.starts_with('-') || flag == "-" || flag == "--" {
                        problems.push(format!("`{key}` holds flags such as `-r`, not `{flag}`"));
                    }
                }
                if key == "flags_any" {
                    matcher.flags_any = flags;
                } else {
                    matcher.flags_none = flags;
                }
            }
            Err(problem) => problems.push(problem),
        }
    }
    if let Some(value) = table.get("operands") {
        command_only("operands", &mut problems);
        match value.as_str().and_then(Operands::parse) {
            Some(operands) => matcher.operands = operands,
            None => {
                problems.push("`operands` is \"any\", \"not_all_files\" or \"none\"".to_string())
            }
        }
    }
    if let Some(value) = table.get("skip_operands") {
        command_only("skip_operands", &mut problems);
        match value.as_integer().and_then(|skip| u32::try_from(skip).ok()) {
            Some(skip) => matcher.skip_operands = skip,
            None => problems.push("`skip_operands` is a number from 0".to_string()),
        }
    }
    if let Some(value) = table.get("args_regex") {
        command_only("args_regex", &mut problems);
        match value.as_str() {
            Some(pattern) => match Regex::new(pattern) {
                Ok(_) => matcher.args_regex = Some(pattern.to_string()),
                Err(_) => {
                    problems.push("`args_regex` is not a valid regular expression".to_string())
                }
            },
            None => problems.push("`args_regex` is a string".to_string()),
        }
    }
    if problems.is_empty() {
        Ok(matcher)
    } else {
        Err(problems)
    }
}

/// A policy file under `policy/`: its rules and the mode it states.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PolicyFileDecl {
    pub mode: Option<Mode>,
    pub rules: Vec<Rule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    #[serde(default)]
    mode: Option<toml::Spanned<String>>,
    #[serde(default)]
    rules: Vec<toml::Spanned<toml::Table>>,
}

fn line_of(text: &str, offset: usize) -> usize {
    text[..offset.min(text.len())].matches('\n').count() + 1
}

/// Parses a policy file (`policy/<stem>.toml`): `mode` and `[[rules]]`. Every problem names its
/// line; two rules of one file may not share an id.
pub fn parse_policy_file(text: &str) -> Result<PolicyFileDecl, Vec<Problem>> {
    let raw: RawFile = toml::from_str(text).map_err(|error| {
        vec![Problem {
            line: error.span().map_or(1, |span| line_of(text, span.start)),
            message: error.message().to_string(),
        }]
    })?;
    let mut problems = Vec::new();
    let mut decl = PolicyFileDecl::default();
    if let Some(mode) = &raw.mode {
        match Mode::parse(mode.get_ref()) {
            Some(parsed) => decl.mode = Some(parsed),
            None => problems.push(Problem {
                line: line_of(text, mode.span().start),
                message: "`mode` is \"enforce\" or \"audit\"".to_string(),
            }),
        }
    }
    let mut seen = BTreeSet::new();
    for table in &raw.rules {
        let line = line_of(text, table.span().start);
        if let Some(id) = table.get_ref().get("id").and_then(toml::Value::as_str)
            && !seen.insert(id.to_string())
        {
            problems.push(Problem {
                line,
                message: format!("rule `{id}` is declared twice"),
            });
        }
        match parse_rule(table.get_ref()) {
            Ok(rule) => decl.rules.push(rule),
            Err(found) => {
                problems.extend(found.into_iter().map(|message| Problem { line, message }))
            }
        }
    }
    if problems.is_empty() {
        Ok(decl)
    } else {
        Err(problems)
    }
}

/// A workflow's `[policy]` table or a node's `policy` key: files it uses, its own rules and,
/// for a workflow, the mode.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LayerDecl {
    pub uses: Vec<String>,
    pub rules: Vec<Rule>,
    pub mode: Option<Mode>,
}

/// Reads a workflow's `[policy]` (`workflow` true: `use`, `rules`, `mode`) or a node's `policy`
/// (`use`, `rules`).
pub fn parse_layer(value: &toml::Value, workflow: bool) -> Result<LayerDecl, Vec<String>> {
    let Some(table) = value.as_table() else {
        return Err(vec!["`policy` is a table".to_string()]);
    };
    let mut problems = Vec::new();
    let mut decl = LayerDecl::default();
    for key in table.keys() {
        let known = matches!(key.as_str(), "use" | "rules") || (workflow && key == "mode");
        if !known {
            problems.push(format!("unknown key `{key}` in `policy`"));
        }
    }
    if let Some(value) = table.get("use") {
        match string_list(value, "use") {
            Ok(uses) => decl.uses = uses,
            Err(problem) => problems.push(problem),
        }
    }
    if let Some(mode) = table.get("mode") {
        match mode.as_str().and_then(Mode::parse) {
            Some(mode) => decl.mode = Some(mode),
            None => problems.push("`mode` is \"enforce\" or \"audit\"".to_string()),
        }
    }
    let mut seen = BTreeSet::new();
    match table.get("rules") {
        None => {}
        Some(toml::Value::Array(items)) => {
            for item in items {
                let Some(rule_table) = item.as_table() else {
                    problems.push("`rules` holds rule tables".to_string());
                    continue;
                };
                if let Some(id) = rule_table.get("id").and_then(toml::Value::as_str)
                    && !seen.insert(id.to_string())
                {
                    problems.push(format!("rule `{id}` is declared twice"));
                }
                match parse_rule(rule_table) {
                    Ok(rule) => decl.rules.push(rule),
                    Err(found) => problems.extend(found),
                }
            }
        }
        Some(_) => problems.push("`rules` is a list of rule tables".to_string()),
    }
    if problems.is_empty() {
        Ok(decl)
    } else {
        Err(problems)
    }
}

/// The parsed files of a project's `policy/` folder, by file stem.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PolicyFolder {
    pub files: BTreeMap<String, PolicyFileDecl>,
}

impl PolicyFolder {
    /// The project default (`policy/default.toml`); empty when there is none.
    pub fn default_file(&self) -> PolicyFileDecl {
        self.files
            .get(DEFAULT_FILE.trim_end_matches(".toml"))
            .cloned()
            .unwrap_or_default()
    }

    /// The rules of the files `uses` names, each marked with `source`; an unknown stem is an
    /// error.
    pub fn used(&self, uses: &[String], source: &str) -> Result<Vec<Rule>, String> {
        let mut rules = Vec::new();
        for stem in uses {
            let Some(file) = self.files.get(stem) else {
                return Err(format!(
                    "policy `{stem}` is not a file under `{POLICY_FOLDER}/`"
                ));
            };
            rules.extend(file.rules.iter().cloned().map(|mut rule| {
                rule.source = format!("{source} {POLICY_FOLDER}/{stem}.toml");
                rule
            }));
        }
        Ok(rules)
    }
}

// ---------------------------------------------------------------------------------------------
// The effective set
// ---------------------------------------------------------------------------------------------

/// What the built-in rules depend on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Builtins {
    /// The runner's own program basename (`claude`); `nested-agent` refuses it.
    pub runner_command: Option<String>,
    /// An unattended run: `no-ask-tool` is added and `ask_once` acts as `refuse`.
    pub unattended: bool,
    /// Whether hooks reach Task-tool children ([`HOOKS_REACH_TASK_CHILDREN`]).
    pub hooks_reach_task_children: bool,
}

impl Default for Builtins {
    fn default() -> Self {
        Self {
            runner_command: None,
            unattended: false,
            hooks_reach_task_children: HOOKS_REACH_TASK_CHILDREN,
        }
    }
}

fn built_in(id: &str, matcher: Match, action: Action, message: &str) -> Rule {
    Rule {
        id: id.to_string(),
        matcher,
        action,
        message: message.to_string(),
        source: BUILT_IN_SOURCE.to_string(),
    }
}

/// The effective rules of a node: the built-in rules, then the project's, the workflow's and
/// the node's (each list as declared, its rules marked with their source). It is their union:
/// a rule below never replaces or removes one above (two rules with one id both stay, and the
/// stronger action wins on a call), and only an exact repeat of a rule is kept once.
/// `task-unhooked` is added when hooks do not reach Task-tool children and the set has a rule
/// that refuses, asks or stops (the built-in `secret-pattern` among them).
pub fn effective(
    project: &[Rule],
    workflow: &[Rule],
    node: &[Rule],
    builtins: &Builtins,
) -> Vec<Rule> {
    let mut rules = Vec::new();
    if let Some(command) = builtins
        .runner_command
        .as_deref()
        .map(basename)
        .filter(|command| !command.is_empty())
    {
        rules.push(built_in(
            NESTED_AGENT,
            Match {
                command: vec![command.to_string()],
                ..Match::default()
            },
            Action::Refuse,
            "use the Task or Agent tool for child agents",
        ));
    }
    rules.push(built_in(
        SECRET_PATTERN,
        Match::default(),
        Action::Stop,
        "a secret pattern matched; a secret is never written or run",
    ));
    if builtins.unattended {
        rules.push(built_in(
            NO_ASK_TOOL,
            Match {
                tool: Some(ASK_TOOL.to_string()),
                ..Match::default()
            },
            Action::Refuse,
            "this run is unattended: take the recommended default and list it in `bongos_decisions`",
        ));
    }
    let mut seen: BTreeSet<(String, Match, Action, String)> = BTreeSet::new();
    for (layer, declared) in [("project", project), ("workflow", workflow), ("node", node)] {
        for rule in declared {
            let (id, matcher, action, message) = rule.body();
            if !seen.insert((id.to_string(), matcher.clone(), action, message.to_string())) {
                continue;
            }
            let mut rule = rule.clone();
            if rule.source.is_empty() {
                rule.source = layer.to_string();
            }
            rules.push(rule);
        }
    }
    let strict = rules.iter().any(|rule| rule.action != Action::Count);
    if !builtins.hooks_reach_task_children && strict {
        for tool in CHILD_AGENT_TOOLS {
            rules.push(built_in(
                TASK_UNHOOKED,
                Match {
                    tool: Some(tool.to_string()),
                    ..Match::default()
                },
                Action::Refuse,
                "child agents are not covered by this policy on this runner",
            ));
        }
    }
    rules
}

impl PartialOrd for Match {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Match {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let key = |m: &Match| {
            (
                m.tool.clone(),
                m.command.clone(),
                m.flags_any.clone(),
                m.flags_none.clone(),
                m.operands.word(),
                m.skip_operands,
                m.args_regex.clone(),
                m.edit_paths.clone(),
                m.edit_keys.clone(),
                m.edit_outside.clone(),
            )
        };
        key(self).cmp(&key(other))
    }
}

// ---------------------------------------------------------------------------------------------
// policy.json
// ---------------------------------------------------------------------------------------------

/// The file the runner writes for one try (`<try dir>/policy.json`) and the hook reads on each
/// call: the effective rules, the mode, whether the run is unattended, the rules a person
/// consented to for this run, and the secret patterns.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyFile {
    #[serde(default)]
    pub mode: Mode,
    #[serde(default)]
    pub unattended: bool,
    pub rules: Vec<Rule>,
    /// Ids of the `ask_once` rules a person allowed for this run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub consent: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_patterns: Vec<PatternList>,
    /// Where the hook appends its lines; `policy.jsonl` beside this file when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<PathBuf>,
}

impl PolicyFile {
    /// The compiled rules [`decide`] reads.
    pub fn rules(&self) -> Rules {
        Rules::new(
            &self.rules,
            SecretPatterns::compile(&self.secret_patterns),
            self.consent.iter().cloned().collect(),
            self.unattended,
        )
    }
}

// ---------------------------------------------------------------------------------------------
// Deciding
// ---------------------------------------------------------------------------------------------

/// One tool call as the hook reads it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolCall {
    pub tool_name: String,
    pub tool_input: Value,
    /// The agent's working directory, which relative operands are read against.
    pub cwd: Option<PathBuf>,
}

impl ToolCall {
    pub fn bash(command: &str) -> Self {
        Self {
            tool_name: BASH_TOOL.to_string(),
            tool_input: serde_json::json!({ "command": command }),
            cwd: None,
        }
    }

    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    fn input_text(&self, field: &str) -> Option<&str> {
        self.tool_input.get(field).and_then(Value::as_str)
    }

    /// The text a secret pattern is checked against: a Bash command, the content a `Write`
    /// writes, the new text of an `Edit`, of each edit of a `MultiEdit` and of a `NotebookEdit`.
    pub fn checked_texts(&self) -> Vec<&str> {
        let fields: &[&str] = match self.tool_name.as_str() {
            BASH_TOOL => &["command"],
            WRITE_TOOL => &["content"],
            EDIT_TOOL => &["new_string"],
            "NotebookEdit" => &["new_source"],
            _ => &[],
        };
        let mut texts: Vec<&str> = fields
            .iter()
            .filter_map(|field| self.input_text(field))
            .collect();
        if self.tool_name == "MultiEdit"
            && let Some(edits) = self.tool_input.get("edits").and_then(Value::as_array)
        {
            texts.extend(
                edits
                    .iter()
                    .filter_map(|edit| edit.get("new_string").and_then(Value::as_str)),
            );
        }
        texts
    }

    /// What a log line shows of the call before redaction: a Bash command, the path a
    /// `Write` or `Edit` writes (never its content), else the tool's input.
    pub fn shown(&self) -> String {
        match self.tool_name.as_str() {
            BASH_TOOL => self.input_text("command").unwrap_or_default().to_string(),
            WRITE_TOOL | EDIT_TOOL => self.input_text("file_path").unwrap_or_default().to_string(),
            _ => self.tool_input.to_string(),
        }
    }
}

/// What the hook does with a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Allowed and counted under `rule`.
    Count {
        rule: String,
    },
    /// Refused: the agent sees "Refused by workflow policy `<rule>`: <message>".
    Refuse {
        rule: String,
        message: String,
    },
    /// An `ask_once` rule in an attended run with no consent yet: refused, and the agent is told
    /// to ask.
    AskOnce {
        rule: String,
        message: String,
    },
    /// The step stops on the stop-list item `item` ("secret pattern 2 (<list>)"), never a
    /// matched value.
    Stop {
        rule: String,
        item: String,
    },
}

impl Decision {
    pub fn word(&self) -> &'static str {
        match self {
            Decision::Allow => "allow",
            Decision::Count { .. } => "count",
            Decision::Refuse { .. } => "refuse",
            Decision::AskOnce { .. } => "ask_once",
            Decision::Stop { .. } => "stop",
        }
    }

    pub fn rule(&self) -> Option<&str> {
        match self {
            Decision::Allow => None,
            Decision::Count { rule }
            | Decision::Refuse { rule, .. }
            | Decision::AskOnce { rule, .. }
            | Decision::Stop { rule, .. } => Some(rule),
        }
    }

    fn strength(&self) -> u8 {
        match self {
            Decision::Allow => 0,
            Decision::Count { .. } => 1,
            Decision::AskOnce { .. } => 2,
            Decision::Refuse { .. } => 3,
            Decision::Stop { .. } => 4,
        }
    }
}

/// The text of a refusal for a command line the shell parser cannot split.
pub fn unparseable_message(id: &str) -> String {
    format!(
        "could not parse the command for policy `{id}`; split it into simple commands (an arithmetic command `(( expr ))` is refused too: use `[ ]` or `test`, or `$(( expr ))` in a word)"
    )
}

/// The text of the `unparseable-command` refusal, for a command line no built-in rule could read.
pub fn unparseable_command_message() -> String {
    "could not parse the command, so it cannot be checked; quote any word with shell syntax in it (for example a `%(refname)` format: `'%(refname)'`) or split it into simple commands (an arithmetic command `(( expr ))` is refused too: use `[ ]` or `test`, or `$(( expr ))` in a word)".to_string()
}

/// The text an `ask_once` refusal gives in an attended run.
pub fn ask_once_message(id: &str) -> String {
    format!("needs consent for this run (`{id}`): end your turn with `bongos_question`")
}

struct CompiledRule {
    rule: Rule,
    /// `Some(None)`: an `args_regex` that does not compile, which matches every command
    /// (fail closed).
    args_regex: Option<Option<Regex>>,
}

/// The compiled effective rules of a try, as [`decide`] reads them.
pub struct Rules {
    rules: Vec<CompiledRule>,
    secrets: SecretPatterns,
    consent: BTreeSet<String>,
    unattended: bool,
}

impl Rules {
    pub fn new(
        rules: &[Rule],
        secrets: SecretPatterns,
        consent: BTreeSet<String>,
        unattended: bool,
    ) -> Self {
        Self {
            rules: rules
                .iter()
                .map(|rule| CompiledRule {
                    rule: rule.clone(),
                    args_regex: rule
                        .matcher
                        .args_regex
                        .as_ref()
                        .map(|pattern| Regex::new(pattern).ok()),
                })
                .collect(),
            secrets,
            consent,
            unattended,
        }
    }

    /// `rules` with no secret patterns, no consent, attended.
    pub fn plain(rules: &[Rule]) -> Self {
        Self::new(rules, SecretPatterns::default(), BTreeSet::new(), false)
    }

    pub fn secrets(&self) -> &SecretPatterns {
        &self.secrets
    }
}

fn basename(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_redirect(words: &[String]) -> bool {
    let [only] = words else {
        return false;
    };
    let rest = only.trim_start_matches(|c: char| c.is_ascii_digit());
    rest.starts_with('>') || rest.starts_with('<') || rest.starts_with("&>")
}

/// A program word the shell would expand at run time, so its name is not known here (`[`
/// itself is the test command).
fn is_dynamic(program: &str) -> bool {
    program != "[" && program.contains(['$', '`', '*', '?', '[', '{'])
}

/// The longest Bash command line a command rule reads; a longer one is refused as unparseable,
/// so a huge input never reaches the shell parser.
pub const MAX_COMMAND_BYTES: usize = 256 * 1024;
/// The deepest nesting a command rule reads: subshells, groups, `$(..)`, `${..}` and backticks,
/// and the compound commands `if`, `while`, `until`, `for`, `select`, `case`, `[[`, plus `elif`
/// chains and `!` chains. A deeper line is refused as unparseable, so the recursive shell parser
/// never runs out of stack on it.
pub const MAX_COMMAND_NESTING: usize = 32;
/// How many `-c` (or `eval`) command lines `nested-agent` opens inside one another; one nested
/// deeper is refused as unparseable.
pub const MAX_NESTED_SHELLS: usize = 4;

/// What [`nesting_depth`] keeps open while it reads a command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Frame {
    Paren,
    Brace,
    Backtick,
    If,
    Elif,
    Loop,
    Case,
    Test,
    Bang,
    /// Inside double quotes: only `$(`, `${` and backticks open anything.
    Quote,
    /// The body of a here-document that expands: as inside double quotes, but `"` is plain text.
    Text,
}

impl Frame {
    /// Whether the frame is a level of the parser's recursion (quotes and texts are not).
    fn nests(self) -> bool {
        !matches!(self, Frame::Quote | Frame::Text)
    }
}

/// A here-document whose body starts after the next newline.
struct PendingHeredoc {
    delimiter: Vec<u8>,
    strip_tabs: bool,
    expands: bool,
}

/// A reader of one command line (or here-document body) for [`nesting_depth`].
struct NestingScan<'a> {
    bytes: &'a [u8],
    stack: Vec<Frame>,
    depth: usize,
    deepest: usize,
    /// The word being read, and whether it held a quote, an escape or a bracket (so it is no
    /// reserved word).
    word: Vec<u8>,
    word_quoted: bool,
    /// Whether the next word is where a command starts, so a reserved word counts.
    at_command_start: bool,
    heredocs: Vec<PendingHeredoc>,
}

impl<'a> NestingScan<'a> {
    fn new(bytes: &'a [u8], text: bool, base: usize) -> Self {
        Self {
            bytes,
            stack: if text { vec![Frame::Text] } else { Vec::new() },
            depth: base,
            deepest: base,
            word: Vec::new(),
            word_quoted: false,
            at_command_start: true,
            heredocs: Vec::new(),
        }
    }

    fn push(&mut self, frame: Frame) {
        self.stack.push(frame);
        if frame.nests() {
            self.depth += 1;
            self.deepest = self.deepest.max(self.depth);
        }
    }

    fn pop_top(&mut self) {
        if let Some(frame) = self.stack.pop()
            && frame.nests()
        {
            self.depth -= 1;
        }
    }

    fn pop_bangs(&mut self) {
        while self.stack.last() == Some(&Frame::Bang) {
            self.pop_top();
        }
    }

    /// Closes `frame` when it is the innermost one (after any `!`); a closer that does not
    /// match leaves the count as it is, so the count never drops below the real nesting.
    fn close(&mut self, frame: Frame) {
        self.pop_bangs();
        if frame == Frame::If {
            while self.stack.last() == Some(&Frame::Elif) {
                self.pop_top();
            }
        }
        if self.stack.last() == Some(&frame) {
            self.pop_top();
        }
    }

    /// Whether the innermost of the frames that set how bytes are read is a quote or a text.
    fn in_text(&self) -> bool {
        self.stack
            .iter()
            .rev()
            .find(|frame| {
                matches!(
                    frame,
                    Frame::Paren | Frame::Backtick | Frame::Quote | Frame::Text
                )
            })
            .is_some_and(|frame| matches!(frame, Frame::Quote | Frame::Text))
    }

    fn word_started(&self) -> bool {
        !self.word.is_empty() || self.word_quoted
    }

    fn flush_word(&mut self) {
        if !self.word_started() {
            return;
        }
        let word = std::mem::take(&mut self.word);
        let quoted = std::mem::replace(&mut self.word_quoted, false);
        let keyword = !quoted && self.at_command_start;
        self.at_command_start = false;
        if quoted {
            return;
        }
        match word.as_slice() {
            b"]]" => self.close(Frame::Test),
            _ if !keyword => return,
            b"if" => self.push(Frame::If),
            b"elif" => self.push(Frame::Elif),
            b"while" | b"until" | b"for" | b"select" => self.push(Frame::Loop),
            b"case" => self.push(Frame::Case),
            b"[[" => self.push(Frame::Test),
            b"!" => self.push(Frame::Bang),
            b"fi" => self.close(Frame::If),
            b"done" => self.close(Frame::Loop),
            b"esac" => self.close(Frame::Case),
            b"then" | b"else" | b"do" | b"time" | b"coproc" | b"function" => {}
            _ => return,
        }
        self.at_command_start = true;
    }

    /// The index of the byte that ends a quote opened at `open` (`ansi`: `$'..'`, where a
    /// backslash escapes).
    fn single_quote_end(&self, open: usize, ansi: bool) -> usize {
        let mut i = open + 1;
        while i < self.bytes.len() && self.bytes[i] != b'\'' {
            i += if ansi && self.bytes[i] == b'\\' { 2 } else { 1 };
        }
        i
    }

    /// Reads the delimiter of a here-document whose `<<` ends before `i`; returns where it ends.
    fn read_heredoc(&mut self, mut i: usize) -> usize {
        let bytes = self.bytes;
        let strip_tabs = bytes.get(i) == Some(&b'-');
        if strip_tabs {
            i += 1;
        }
        while matches!(bytes.get(i), Some(b' ' | b'\t')) {
            i += 1;
        }
        let (mut delimiter, mut quoted) = (Vec::new(), false);
        while let Some(&byte) = bytes.get(i) {
            match byte {
                b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>' => break,
                b'\'' | b'"' => {
                    quoted = true;
                    let end = bytes[i + 1..]
                        .iter()
                        .position(|b| *b == byte)
                        .map_or(bytes.len(), |at| i + 1 + at);
                    delimiter.extend_from_slice(&bytes[i + 1..end]);
                    i = end + 1;
                }
                b'\\' => {
                    quoted = true;
                    delimiter.extend(bytes.get(i + 1));
                    i += 2;
                }
                _ => {
                    delimiter.push(byte);
                    i += 1;
                }
            }
        }
        self.heredocs.push(PendingHeredoc {
            delimiter,
            strip_tabs,
            expands: !quoted,
        });
        i
    }

    /// Reads the bodies of the pending here-documents, which start at `start`; returns where the
    /// command line goes on. An expanding body is read as text at the current depth.
    fn read_heredoc_bodies(&mut self, start: usize) -> usize {
        let bytes = self.bytes;
        let mut at = start;
        for heredoc in std::mem::take(&mut self.heredocs) {
            let body_start = at;
            let mut body_end = bytes.len();
            while at < bytes.len() {
                let end = bytes[at..]
                    .iter()
                    .position(|b| *b == b'\n')
                    .map_or(bytes.len(), |offset| at + offset);
                let mut line = &bytes[at..end];
                if heredoc.strip_tabs {
                    while let [b'\t', rest @ ..] = line {
                        line = rest;
                    }
                }
                let line_start = at;
                at = end + 1;
                if line == heredoc.delimiter.as_slice() {
                    body_end = line_start;
                    break;
                }
            }
            if heredoc.expands && body_start < body_end {
                let inner = NestingScan::new(&bytes[body_start..body_end], true, self.depth).run();
                self.deepest = self.deepest.max(inner);
            }
        }
        at
    }

    fn run(mut self) -> usize {
        let bytes = self.bytes;
        let mut i = 0;
        while i < bytes.len() && self.deepest <= MAX_COMMAND_NESTING {
            let byte = bytes[i];
            let next = bytes.get(i + 1).copied();
            if self.in_text() {
                match byte {
                    b'\\' => i += 1,
                    b'"' if self.stack.last() == Some(&Frame::Quote) => self.pop_top(),
                    b'$' if next == Some(b'(') => {
                        self.push(Frame::Paren);
                        self.at_command_start = true;
                        i += 1;
                    }
                    b'$' if next == Some(b'{') => {
                        self.push(Frame::Brace);
                        i += 1;
                    }
                    b'`' => {
                        self.push(Frame::Backtick);
                        self.at_command_start = true;
                    }
                    b'}' if self.stack.last() == Some(&Frame::Brace) => self.pop_top(),
                    _ => {}
                }
                i += 1;
                continue;
            }
            match byte {
                b'\'' => {
                    let ansi = self.word.last() == Some(&b'$');
                    self.word_quoted = true;
                    i = self.single_quote_end(i, ansi);
                }
                b'"' => {
                    self.word_quoted = true;
                    self.push(Frame::Quote);
                }
                b'\\' => {
                    self.word_quoted = true;
                    i += 1;
                }
                b'#' if !self.word_started() => {
                    while i + 1 < bytes.len() && bytes[i + 1] != b'\n' {
                        i += 1;
                    }
                }
                b' ' | b'\t' => self.flush_word(),
                b'\n' | b';' | b'&' | b'|' => {
                    self.flush_word();
                    self.pop_bangs();
                    self.at_command_start = true;
                    if byte == b'\n' && !self.heredocs.is_empty() {
                        i = self.read_heredoc_bodies(i + 1);
                        continue;
                    }
                }
                b'<' if next == Some(b'<') && bytes.get(i + 2) == Some(&b'<') => {
                    self.flush_word();
                    i += 2;
                }
                b'<' if next == Some(b'<') => {
                    self.flush_word();
                    i = self.read_heredoc(i + 2);
                    continue;
                }
                b'<' | b'>' => self.flush_word(),
                b'(' => {
                    self.flush_word();
                    self.push(Frame::Paren);
                    self.at_command_start = true;
                }
                b')' => {
                    self.flush_word();
                    self.close(Frame::Paren);
                    self.at_command_start = true;
                }
                b'`' => {
                    self.flush_word();
                    let in_backtick = self
                        .stack
                        .iter()
                        .rev()
                        .find(|frame| matches!(frame, Frame::Paren | Frame::Backtick))
                        == Some(&Frame::Backtick);
                    if in_backtick {
                        self.close(Frame::Backtick);
                    } else {
                        self.push(Frame::Backtick);
                        self.at_command_start = true;
                    }
                }
                b'{' => {
                    let alone =
                        !self.word_started() && next.is_none_or(|b| b.is_ascii_whitespace());
                    self.push(Frame::Brace);
                    if alone {
                        self.at_command_start = true;
                    } else {
                        self.word_quoted = true;
                    }
                }
                b'}' => {
                    if self.word_started() {
                        self.word_quoted = true;
                    }
                    self.close(Frame::Brace);
                }
                _ => self.word.push(byte),
            }
            i += 1;
        }
        self.flush_word();
        self.deepest
    }
}

/// An upper bound on how deep the shell parser nests on `command` (see
/// [`MAX_COMMAND_NESTING`]). Brackets and reserved words open a level; a closer only closes the
/// innermost level when it matches, and only outside quotes, comments and here-document bodies,
/// so no text can lower the count below the real nesting. Reading stops once the count passes
/// the cap.
fn nesting_depth(command: &str) -> usize {
    NestingScan::new(command.as_bytes(), false, 0).run()
}

/// The simple commands of a Bash command line as argument lists (program first), assignments
/// and redirects left out; `None` when it does not parse, is longer than [`MAX_COMMAND_BYTES`],
/// nests deeper than [`MAX_COMMAND_NESTING`], or a program is not a plain word.
pub fn simple_commands(command: &str) -> Option<Vec<Vec<String>>> {
    if command.len() > MAX_COMMAND_BYTES || nesting_depth(command) > MAX_COMMAND_NESTING {
        return None;
    }
    let mut out = Vec::new();
    for words in shell_command_parser::extract_command_words_strict(command)? {
        if is_redirect(&words) {
            continue;
        }
        let argv: Vec<String> = words
            .into_iter()
            .skip_while(|word| is_assignment(word))
            .collect();
        let Some(program) = argv.first() else {
            continue;
        };
        if is_dynamic(program) {
            return None;
        }
        out.push(argv);
    }
    Some(out)
}

fn glob_matches(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((star_p, star_t)) = star {
            p = star_p + 1;
            t = star_t + 1;
            star = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

/// Whether `token` (a flag) is `flag`: the same word, the long form with a value
/// (`--recursive=yes`), or, when `clusters`, a short flag inside a cluster (`-rn` holds `-r`).
fn flag_is(token: &str, flag: &str, clusters: bool) -> bool {
    if token == flag {
        return true;
    }
    if flag.starts_with("--") {
        return token
            .strip_prefix(flag)
            .is_some_and(|rest| rest.starts_with('='));
    }
    let short = flag.len() == 2 && flag.starts_with('-');
    clusters
        && short
        && token.starts_with('-')
        && !token.starts_with("--")
        && token[1..].contains(&flag[1..])
}

fn command_fires(rule: &CompiledRule, argv: &[String], cwd: Option<&Path>) -> bool {
    let matcher = &rule.rule.matcher;
    let Some(program) = argv.first() else {
        return false;
    };
    let program = basename(program);
    if !matcher.command.iter().any(|name| name == program) {
        return false;
    }
    let args = &argv[1..];
    let mut flags = Vec::new();
    let mut operands = Vec::new();
    let mut after_dashes = false;
    for arg in args {
        if after_dashes {
            operands.push(arg.as_str());
        } else if arg == "--" {
            after_dashes = true;
        } else if arg.starts_with('-') && arg != "-" {
            flags.push(arg.as_str());
        } else {
            operands.push(arg.as_str());
        }
    }
    if !matcher.flags_any.is_empty()
        && !flags.iter().any(|token| {
            matcher
                .flags_any
                .iter()
                .any(|flag| flag_is(token, flag, true))
        })
    {
        return false;
    }
    if flags.iter().any(|token| {
        matcher
            .flags_none
            .iter()
            .any(|flag| flag_is(token, flag, false))
    }) {
        return false;
    }
    let rest: Vec<&str> = operands
        .into_iter()
        .skip(matcher.skip_operands as usize)
        .collect();
    let operands_fire = match matcher.operands {
        Operands::Any => true,
        Operands::None => rest.is_empty(),
        Operands::NotAllFiles => {
            rest.is_empty() || rest.iter().any(|operand| !is_named_file(operand, cwd))
        }
    };
    if !operands_fire {
        return false;
    }
    match &rule.args_regex {
        None => true,
        Some(None) => true,
        Some(Some(regex)) => {
            let joined =
                shlex::try_join(args.iter().map(String::as_str)).unwrap_or_else(|_| args.join(" "));
            regex.is_match(&joined)
        }
    }
}

/// Where `nested-agent` found the agent CLI's name in a command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgentHit {
    Absent,
    /// As the program of a top-level simple command.
    Program,
    /// Anywhere else: an argument (`env claude`, `timeout 600 claude`, `xargs claude`,
    /// `rg claude src/`) or inside a `-c` or `eval` line (`bash -c 'claude -p x'`).
    Word,
}

/// The programs whose `-c` flag (or `--command`) takes a shell command line: the shells, and
/// `su`, `runuser`, `script` and `flock`, which hand it to one. Any other program's `-c`
/// (`python3 -c`, `psql -c`, `grep -c`, `gcc -c`) is left alone.
const LINE_RUNNERS: &[&str] = &[
    "sh", "bash", "rbash", "zsh", "dash", "ksh", "mksh", "pdksh", "oksh", "ash", "yash", "posh",
    "fish", "csh", "tcsh", "su", "runuser", "script", "flock",
];

/// Whether `word` is a short flag cluster holding `-c` (`-c`, `-lc`, `-xc`).
fn is_c_cluster(word: &str) -> bool {
    word.strip_prefix('-').is_some_and(|flags| {
        !flags.is_empty() && flags.chars().all(|c| c.is_ascii_alphabetic()) && flags.contains('c')
    })
}

/// The words after a `-c` cluster that may be its command line: every option word (`-x`, `+e`,
/// `-o pipefail`, `--`) up to and including the first operand, since a shell takes the first
/// operand after its options as the line (`bash -c -- 'claude -p x'`, `bash -c -x '..'`) while
/// `su` and `script` take the next word. Reading them all as lines is the safe side.
fn c_line_words(words: &[String]) -> &[String] {
    let mut takes_value = false;
    for (index, word) in words.iter().enumerate() {
        if std::mem::take(&mut takes_value) {
            continue;
        }
        if word == "--" {
            return &words[..(index + 2).min(words.len())];
        }
        let is_option = word.len() > 1 && (word.starts_with('-') || word.starts_with('+'));
        if !is_option {
            return &words[..=index];
        }
        takes_value = !word.starts_with("--") && word.ends_with(['o', 'O']);
    }
    words
}

/// The lines a simple command runs as nested shell command lines: the arguments of `eval`, and,
/// after a word naming one of [`LINE_RUNNERS`] (as the program or behind a wrapper such as
/// `sudo`, `env` or `xargs`), the line of each `-c` flag (alone or in a short cluster such as
/// `-lc`) or `--command`.
fn nested_lines(argv: &[String]) -> Vec<String> {
    let mut lines = Vec::new();
    if argv
        .first()
        .is_some_and(|program| basename(program) == "eval")
        && argv.len() > 1
    {
        lines.push(argv[1..].join(" "));
    }
    let Some(runner) = argv
        .iter()
        .position(|word| LINE_RUNNERS.contains(&basename(word)))
    else {
        return lines;
    };
    let words = &argv[runner + 1..];
    for (index, word) in words.iter().enumerate() {
        if let Some(line) = word.strip_prefix("--command=") {
            lines.push(line.to_string());
        } else if word == "--command" || is_c_cluster(word) {
            lines.extend(c_line_words(&words[index + 1..]).iter().cloned());
        }
    }
    lines
}

/// How `nested-agent` reads a command line, which is wider than other command rules: a word
/// whose path basename is one of `names` fires in any position of a simple command, not just
/// as its program, so wrappers (`env`, `command`, `exec`, `nohup`, `timeout 600`, `xargs`) do
/// not hide it, and the line after a `-c` flag or of `eval` is split and read the same way, at
/// most [`MAX_NESTED_SHELLS`] deep. The cost is that a plain argument naming the CLI
/// (`rg claude src/`, `echo claude`) is refused too; the refusal says so. `None` when a nested
/// line does not parse or nests too deep (refused, fail closed).
///
/// Out of reach: a command line a shell reads from standard input (a here-document or a pipe
/// into `bash`), a script file it runs, and a word the shell expands at run time (`env $AGENT`).
/// So are wrappers that take the whole line as one string argument with no `-c` flag (`watch
/// 'claude -p x'`, `tmux new 'claude -p x'`, `screen`, `ssh host 'claude -p x'`): that word is
/// not the CLI's name, and it is not opened as a line. `watch claude -p x` (separate words) is
/// still refused.
fn agent_hit(names: &[String], commands: &[Vec<String>], depth: usize) -> Option<AgentHit> {
    let named = |word: &String| names.iter().any(|name| name == basename(word));
    let mut hit = AgentHit::Absent;
    for argv in commands {
        if depth == 0 && argv.first().is_some_and(named) {
            return Some(AgentHit::Program);
        }
        if argv.iter().any(named) {
            hit = AgentHit::Word;
            continue;
        }
        for line in nested_lines(argv) {
            if depth >= MAX_NESTED_SHELLS {
                return None;
            }
            let inner = simple_commands(&line)?;
            if agent_hit(names, &inner, depth + 1)? != AgentHit::Absent {
                hit = AgentHit::Word;
            }
        }
    }
    Some(hit)
}

/// What a `nested-agent` refusal adds when the CLI's name was found as a word other than a
/// command's program.
pub const NESTED_AGENT_WORD_NOTE: &str = "; a word naming the agent CLI is refused anywhere in a command line (after a wrapper such as `env` or `timeout`, in a `-c` line, or as a plain argument): if this is not a nested session, rewrite the command so no word is the CLI's name";

/// Whether `operand` is an existing regular file (read against `cwd` when relative).
fn is_named_file(operand: &str, cwd: Option<&Path>) -> bool {
    let path = Path::new(operand);
    let path = match cwd {
        Some(cwd) if path.is_relative() => cwd.join(path),
        _ => path.to_path_buf(),
    };
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
}

/// What the effective `rules` do with `call`: the strongest action of the rules that match it
/// (the first such rule on a tie). A secret pattern in the call's command or written text
/// stops it; a Bash command line that does not parse is refused under the first command rule.
pub fn decide(rules: &Rules, call: &ToolCall) -> Decision {
    let has = |id: &str| rules.rules.iter().any(|rule| rule.rule.id == id);
    if has(SECRET_PATTERN) {
        let texts = call.checked_texts();
        if !texts.is_empty() {
            if let Some(name) = rules.secrets.invalid().first() {
                return Decision::Refuse {
                    rule: SECRET_PATTERN.to_string(),
                    message: format!(
                        "{name} does not compile, so this call cannot be checked; fix the setting"
                    ),
                };
            }
            if let Some(hit) = texts.iter().find_map(|text| rules.secrets.first_hit(text)) {
                return Decision::Stop {
                    rule: SECRET_PATTERN.to_string(),
                    item: hit.name(),
                };
            }
        }
    }
    let is_bash = call.tool_name == BASH_TOOL;
    let commands = if is_bash {
        call.input_text("command").and_then(simple_commands)
    } else {
        None
    };
    let mut best = Decision::Allow;
    let consider = |decision: Decision, best: &mut Decision| {
        if decision.strength() > best.strength() {
            *best = decision;
        }
    };
    for compiled in &rules.rules {
        let rule = &compiled.rule;
        let mut message = rule.message.clone();
        let fires = if rule.matcher.is_edit() {
            let tool_fits = rule
                .matcher
                .tool
                .as_ref()
                .is_none_or(|tool| glob_matches(tool, &call.tool_name));
            tool_fits
                && match edit_match::edit_hit(
                    &rule.matcher.edit_paths,
                    &rule.matcher.edit_keys,
                    &rule.matcher.edit_outside,
                    &call.tool_name,
                    &call.tool_input,
                    call.cwd.as_deref(),
                ) {
                    EditHit::None => false,
                    EditHit::Matched => true,
                    EditHit::Unchecked(why) => {
                        message = why;
                        true
                    }
                }
        } else if let Some(tool) = &rule.matcher.tool {
            glob_matches(tool, &call.tool_name)
        } else if rule.matcher.is_command() {
            if !is_bash {
                false
            } else {
                match &commands {
                    None => {
                        // A built-in rule names nothing here; a declared rule keeps its own id.
                        // `nested-agent` keeps the id when the text mentions the CLI's name, as the
                        // unread part may be the nested session.
                        let text = call.input_text("command").unwrap_or_default();
                        let names_agent =
                            rule.matcher.command.iter().any(|name| text.contains(name));
                        let refusal = if rule.id == NESTED_AGENT && !names_agent {
                            Decision::Refuse {
                                rule: UNPARSEABLE_COMMAND.to_string(),
                                message: unparseable_command_message(),
                            }
                        } else {
                            Decision::Refuse {
                                rule: rule.id.clone(),
                                message: unparseable_message(&rule.id),
                            }
                        };
                        consider(refusal, &mut best);
                        continue;
                    }
                    Some(commands) if rule.id == NESTED_AGENT => {
                        match agent_hit(&rule.matcher.command, commands, 0) {
                            None => {
                                consider(
                                    Decision::Refuse {
                                        rule: rule.id.clone(),
                                        message: unparseable_message(&rule.id),
                                    },
                                    &mut best,
                                );
                                continue;
                            }
                            Some(AgentHit::Absent) => false,
                            Some(AgentHit::Program) => true,
                            Some(AgentHit::Word) => {
                                message.push_str(NESTED_AGENT_WORD_NOTE);
                                true
                            }
                        }
                    }
                    Some(commands) => commands
                        .iter()
                        .any(|argv| command_fires(compiled, argv, call.cwd.as_deref())),
                }
            }
        } else {
            false
        };
        if !fires {
            continue;
        }
        let decision = match rule.action {
            Action::Count => Decision::Count {
                rule: rule.id.clone(),
            },
            Action::Refuse => Decision::Refuse {
                rule: rule.id.clone(),
                message,
            },
            Action::Stop => Decision::Stop {
                rule: rule.id.clone(),
                item: format!("policy `{}`: {}", rule.id, message),
            },
            Action::AskOnce if rules.consent.contains(&rule.id) => continue,
            Action::AskOnce if rules.unattended => Decision::Refuse {
                rule: rule.id.clone(),
                message,
            },
            Action::AskOnce => Decision::AskOnce {
                rule: rule.id.clone(),
                message: ask_once_message(&rule.id),
            },
        };
        consider(decision, &mut best);
    }
    best
}

// ---------------------------------------------------------------------------------------------
// Landing: loosening and the change summary line
// ---------------------------------------------------------------------------------------------

/// The rules of one place (a policy file, a workflow's `[policy]`, a node's `policy`) and the
/// mode it states, as two versions of it are compared.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PolicySet {
    pub mode: Option<Mode>,
    pub rules: Vec<Rule>,
}

impl From<PolicyFileDecl> for PolicySet {
    fn from(file: PolicyFileDecl) -> Self {
        Self {
            mode: file.mode,
            rules: file.rules,
        }
    }
}

fn removed<'a>(old: &'a [String], new: &[String]) -> Vec<&'a str> {
    old.iter()
        .filter(|item| !new.contains(item))
        .map(String::as_str)
        .collect()
}

fn ticked(items: &[&str]) -> String {
    items
        .iter()
        .map(|item| format!("`{item}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// How `new` may allow what `old` refused, counted, asked or stopped, one line each: a rule
/// removed, an action weakened, a match narrowed (commands or flags dropped from what it
/// matches, flags that exempt added, operands or skipped operands changed, a tool or args
/// pattern changed), a message dropped, or the mode turned to audit. A change that only adds
/// rules or widens a match says nothing.
pub fn loosening(old: &PolicySet, new: &PolicySet) -> Vec<String> {
    let mut out = Vec::new();
    if old.mode != Some(Mode::Audit) && new.mode == Some(Mode::Audit) {
        out.push("turns the mode to audit: nothing is refused or stopped".to_string());
    }
    for rule in &old.rules {
        let same_id: Vec<&Rule> = new
            .rules
            .iter()
            .filter(|other| other.id == rule.id)
            .collect();
        if same_id.iter().any(|other| other.body() == rule.body()) {
            continue;
        }
        let Some(other) = same_id.first() else {
            out.push(format!("removes rule `{}`", rule.id));
            continue;
        };
        let id = &rule.id;
        if other.action < rule.action {
            out.push(format!(
                "rule `{id}` weakens its action from {} to {}",
                rule.action.word(),
                other.action.word()
            ));
        }
        let (before, after) = (&rule.matcher, &other.matcher);
        if before.tool != after.tool {
            out.push(format!(
                "rule `{id}` matches tool `{}` instead of `{}`",
                after.tool.as_deref().unwrap_or("none"),
                before.tool.as_deref().unwrap_or("none")
            ));
        }
        let dropped = removed(&before.command, &after.command);
        if !dropped.is_empty() {
            out.push(format!(
                "rule `{id}` no longer matches {}",
                ticked(&dropped)
            ));
        }
        let dropped = removed(&before.flags_any, &after.flags_any);
        if !dropped.is_empty() || (before.flags_any.is_empty() && !after.flags_any.is_empty()) {
            out.push(format!("rule `{id}` matches fewer flags"));
        }
        let added = removed(&after.flags_none, &before.flags_none);
        if !added.is_empty() {
            out.push(format!("rule `{id}` is skipped with {}", ticked(&added)));
        }
        if before.operands != after.operands {
            out.push(format!(
                "rule `{id}` operands change from {} to {}",
                before.operands.word(),
                after.operands.word()
            ));
        }
        if after.skip_operands > before.skip_operands {
            out.push(format!(
                "rule `{id}` skips {} operands instead of {}",
                after.skip_operands, before.skip_operands
            ));
        }
        if before.args_regex != after.args_regex {
            out.push(format!("rule `{id}` changes its args pattern"));
        }
        if before.edit_paths != after.edit_paths
            || before.edit_keys != after.edit_keys
            || before.edit_outside != after.edit_outside
        {
            out.push(format!("rule `{id}` changes the edits it matches"));
        }
    }
    out
}

/// The change summary line of a change to one policy place, `None` when nothing changed:
/// "<place>: adds rule `a`; removes rule `b`; changes rule `c`; loosens: <what>".
pub fn summary_line(place: &str, old: &PolicySet, new: &PolicySet) -> Option<String> {
    let ids = |set: &PolicySet| -> BTreeSet<String> {
        set.rules.iter().map(|rule| rule.id.clone()).collect()
    };
    let (old_ids, new_ids) = (ids(old), ids(new));
    let added: Vec<&str> = new_ids.difference(&old_ids).map(String::as_str).collect();
    let gone: Vec<&str> = old_ids.difference(&new_ids).map(String::as_str).collect();
    let changed: Vec<&str> = old_ids
        .intersection(&new_ids)
        .filter(|id| {
            let bodies = |set: &PolicySet| -> BTreeSet<(Match, Action, String)> {
                set.rules
                    .iter()
                    .filter(|rule| rule.id == **id)
                    .map(|rule| (rule.matcher.clone(), rule.action, rule.message.clone()))
                    .collect()
            };
            bodies(old) != bodies(new)
        })
        .map(String::as_str)
        .collect();
    let mut parts = Vec::new();
    let mut group = |verb: &str, ids: &[&str]| {
        if !ids.is_empty() {
            let noun = if ids.len() == 1 { "rule" } else { "rules" };
            parts.push(format!("{verb} {noun} {}", ticked(ids)));
        }
    };
    group("adds", &added);
    group("removes", &gone);
    group("changes", &changed);
    let (old_mode, new_mode) = (old.mode.unwrap_or_default(), new.mode.unwrap_or_default());
    if old_mode != new_mode {
        parts.push(format!("mode {} to {}", old_mode.word(), new_mode.word()));
    }
    if parts.is_empty() {
        return None;
    }
    let loosens = loosening(old, new);
    if !loosens.is_empty() {
        parts.push(format!("loosens: {}", loosens.join(", ")));
    }
    Some(format!("{place}: {}", parts.join("; ")))
}
