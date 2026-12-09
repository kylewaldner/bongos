//! The `propose_tasks` tool's JSON shape as proposal text, and back. [`render`] writes the input
//! in the grammar of [`crate::parse`], so the parser stays the one reading of the format, and
//! records which input field every output line came from. [`to_input`] turns a parsed proposal,
//! such as a printed task subtree, back into the tool's shape.

use std::fmt;

use bongos_mcp_model::propose::{
    ProposeTasksInput, ProposedEdge, ProposedKind, ProposedRole, ProposedTask, ProposedTodo,
    ProposedUnblock,
};
use bongos_work_model::rules::EdgeKind;
use bongos_work_model::store::WorkTree;
use bongos_work_model::{Kind, TodoRole, UnblockPoint};

use crate::grammar::{LABEL_HELP, Node, Parsed, Severity, is_label};
use crate::parse::parse;
use crate::validate::{Checks, validate};

/// Who called `propose_tasks`, for the one comment line of the header. The file has no `by`
/// line: the caller is recorded with the proposal, not read from the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Caller {
    Chat { name: String, id: String },
    Workflow(String),
    ManualSession,
}

impl Caller {
    /// The header comment, as in `# proposed by chat <name> (<id>) with propose_tasks`.
    pub fn comment(&self) -> String {
        let who = match self {
            Caller::Chat { name, id } => format!("chat {} ({})", one_line(name), one_line(id)),
            Caller::Workflow(name) => format!("workflow {}", one_line(name)),
            Caller::ManualSession => "the manual MCP session".to_string(),
        };
        format!("# proposed by {who} with propose_tasks")
    }
}

/// Input text the grammar cannot hold, named by its field path, as in `root.children[1].goal`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolError {
    pub path: String,
    pub message: String,
}

impl fmt::Display for ToolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.path, self.message)
    }
}

impl std::error::Error for ToolError {}

/// A rendered proposal. `lines[n]` is the field path line `n + 1` of `text` came from (`root`,
/// `root.children[1].after[0]`, `why`, `task` for the `for` line), or empty for a line that
/// comes from no field (the comment, `proposal N`, the blank line).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rendered {
    pub text: String,
    pub lines: Vec<String>,
}

/// Writes `input` as proposal `number` for the task `root_id` (the input's `task`, or the
/// caller's own task when it has none). The header is the caller's comment, `proposal N`,
/// `for <root_id>` and `why` when the input has one. A root without an id gets `root_id`, since
/// the root of a proposal is the task it is for. Every edge writes its unblock point when the
/// input names one, and `keeps_work` and `drop` are written only when true.
///
/// Text the grammar cannot hold is refused before anything is written: a newline in any text, a
/// ` | ` in a goal, result, todo name or workflow name, a bad label, an id or check set name with
/// spaces.
pub fn render(
    input: &ProposeTasksInput,
    number: u32,
    root_id: &str,
    caller: &Caller,
) -> Result<Rendered, ToolError> {
    check_word("task", root_id, "an id")?;
    if let Some(why) = &input.why {
        check_text("why", why, false)?;
    }
    check_task("root", &input.root)?;
    let mut writer = Writer::default();
    writer.push(caller.comment(), "");
    writer.push(format!("proposal {number}"), "");
    writer.push(format!("for {root_id}"), "task");
    if let Some(why) = &input.why {
        let line = if why.is_empty() {
            "why".to_string()
        } else {
            format!("why {why}")
        };
        writer.push(line, "why");
    }
    writer.push(String::new(), "");
    writer.task(&input.root, "root", 0, Some(root_id));
    let mut text = writer.lines.join("\n");
    text.push('\n');
    Ok(Rendered {
        text,
        lines: writer.paths,
    })
}

/// What checking a rendered proposal found. A proposal is rejected only when it has an error;
/// warnings travel with the saved proposal and never reject.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Explained {
    /// One sentence per error: `<field path> (task '<label>'): <what is wrong>. Fix: <hint>.`
    pub errors: Vec<String>,
    /// One sentence per warning, in the same form without a hint.
    pub warnings: Vec<String>,
}

impl Explained {
    pub fn rejected(&self) -> bool {
        !self.errors.is_empty()
    }

    /// The whole refusal for the caller, or `None` when there is no error.
    pub fn rejection(&self) -> Option<String> {
        self.rejected()
            .then(|| format!("{}\n{REJECTION_ENDING}", self.errors.join("\n")))
    }
}

const REJECTION_ENDING: &str = "Nothing was saved; call propose_tasks again with the fix.";

/// The hint for a message no table entry knows, or one that was reworded.
pub(crate) const FALLBACK_HINT: &str = "change the named field so the proposal follows the format";

/// Parses and validates `rendered` against `tree`, and says in tool-field terms what is wrong:
/// each problem names the input field it came from (through `Rendered::lines`, never a line
/// number) and the task, and each error carries a hint.
pub fn explain(rendered: &Rendered, tree: &WorkTree, checks: &Checks) -> Explained {
    let parsed = parse(&rendered.text);
    let mut problems = parsed.problems.clone();
    problems.extend(validate(&parsed, tree, checks));
    let source: Vec<&str> = rendered.text.lines().collect();
    let mut explained = Explained::default();
    for problem in &problems {
        let path = problem
            .line
            .checked_sub(1)
            .and_then(|index| rendered.lines.get(index))
            .filter(|path| !path.is_empty())
            .map_or("proposal", String::as_str);
        let label = task_label(&source, problem.line);
        let place = match label {
            Some(label) => format!("{path} (task '{label}')"),
            None => path.to_string(),
        };
        let message = scrub_lines(&problem.message);
        let message = message.trim_end_matches('.');
        match problem.severity {
            Severity::Error => {
                let hint = hint(path, message).unwrap_or(FALLBACK_HINT);
                explained
                    .errors
                    .push(scrub_lines(&format!("{place}: {message}. Fix: {hint}.")));
            }
            Severity::Warning => explained
                .warnings
                .push(scrub_lines(&format!("{place}: {message}."))),
        }
    }
    explained
}

/// The label of the task a problem on `line` (1-based) belongs to: the nearest `task` line at or
/// above it.
fn task_label(source: &[&str], line: usize) -> Option<String> {
    let upto = line.min(source.len());
    source[..upto].iter().rev().find_map(|text| {
        let rest = text.trim_start().strip_prefix("task ")?;
        Some(rest.split(':').next()?.to_string())
    })
}

/// How to fix an error, keyed by the start or a distinctive part of 26's message. The field
/// path tells a group's result from a group's todo.
pub(crate) fn hint(path: &str, message: &str) -> Option<&'static str> {
    let has = |part: &str| message.contains(part);
    Some(if has("cycle:") {
        "remove one edge of the chain, so the tasks no longer wait for each other"
    } else if has("cross-level")
        || has("joins siblings only")
        || has("are nested")
        || has("a path names a task")
    {
        "edges join siblings under the same parent only; name a sibling's label, with no path"
    } else if has("unknown task") {
        "name a sibling's label, exactly as written in its own label field"
    } else if has("a group cannot be stacked") {
        "remove the stacked_on edge, or make both tasks leaves"
    } else if has("is already stacked on") {
        "keep one stacked_on edge per task and remove the other"
    } else if has("stacked on needs both tasks stackable") {
        "give both tasks a produces-branch todo and a ships todo, or use after instead"
    } else if has("stacked on needs both tasks in one repository") {
        "stack tasks of one repository, or use after instead"
    } else if has("cannot have an edge to itself") {
        "point the edge at a different sibling"
    } else if has("already has an edge to") {
        "list each target once per task"
    } else if has("is a sibling; write") {
        "name the sibling by its label alone"
    } else if has("a group has no todos or result") {
        if path.ends_with(".result") {
            "remove the result from this task, or remove its children; a result belongs on a leaf"
        } else {
            "remove the todos from this task, or remove its children; todos belong on a leaf"
        }
    } else if has("two results") {
        "keep one result, or split the task into two"
    } else if has("duplicate label") {
        "give every sibling its own label"
    } else if has("duplicate id") {
        "use each id once in the proposal"
    } else if has("unknown id") {
        "use the id of an existing task under the root, or leave id out for a new task"
    } else if has("keeps work") {
        "set keeps_work on one child of an existing leaf being split, and on no other task"
    } else if has("unknown kind") {
        "use one of the kinds the message lists"
    } else if has("unknown workflow") {
        "name a registered workflow, or leave workflow out"
    } else if has("unknown check set") {
        "name a known check set, or leave checks out"
    } else if has("unknown role") {
        "use one of the roles the message lists"
    } else if has("already has a") && has("todo (") {
        "give each role to one todo of the task only"
    } else if has("the root task needs") || has("the root's id") {
        "leave the root's id out; it is the task this proposal is for"
    } else if has("does not match the file name") || has("is not the task this file belongs to") {
        "leave task out, or give the task this proposal is for"
    } else if has("bad label") {
        "write the label as the message says"
    } else if has("bad id") {
        "write the id as one word with no spaces"
    } else if has("has no goal") {
        "write a goal for the task"
    } else {
        return None;
    })
}

/// The caller never sees the proposal's text, so no message may point at a line of it. Clauses
/// that name another line are dropped and a stray word `line` is reworded.
fn scrub_lines(text: &str) -> String {
    let mut text = text.to_string();
    for (lead, replacement) in [
        (": also on line ", ""),
        (", marked on line ", ""),
        ("new task on line ", "a new task"),
    ] {
        while let Some(start) = text.find(lead) {
            let digits = text[start + lead.len()..]
                .chars()
                .take_while(char::is_ascii_digit)
                .count();
            if digits == 0 {
                break;
            }
            text.replace_range(start..start + lead.len() + digits, replacement);
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    for character in text.chars().chain(std::iter::once('\n')) {
        if character.is_alphanumeric() {
            word.push(character);
            continue;
        }
        out.push_str(match word.to_lowercase().as_str() {
            "line" => "entry",
            "lines" => "entries",
            _ => &word,
        });
        word.clear();
        out.push(character);
    }
    out.pop();
    out
}

/// The tool's shape of a parsed proposal: `task` is the `for` line, `why` the `why` line, and the
/// tree is the root task. What the tool cannot say is left out: `state`, todo marks and
/// `started`, which are printed for reading only, and `edges across`. A task with more than one
/// `result` or `stacked on` line, which validation refuses, keeps the first.
pub fn to_input(parsed: &Parsed) -> ProposeTasksInput {
    ProposeTasksInput {
        task: parsed
            .header
            .for_task
            .as_ref()
            .map(|located| located.value.clone()),
        why: parsed
            .header
            .why
            .as_ref()
            .map(|located| located.value.clone()),
        root: to_task(&parsed.root),
    }
}

fn to_task(node: &Node) -> ProposedTask {
    let attributes = &node.attributes;
    let edge = |edge: &crate::grammar::Edge| ProposedEdge {
        task: edge.target.join("/"),
        unblock: edge.unblock.map(proposed_unblock),
    };
    ProposedTask {
        label: node.label.clone(),
        goal: node.goal.clone(),
        id: attributes.id.clone(),
        kind: attributes.kind.map(proposed_kind),
        keeps_work: attributes.keeps_work.then_some(true),
        drop: attributes.drop.then_some(true),
        result: node.results.first().map(|located| located.value.clone()),
        todos: node
            .todos
            .iter()
            .map(|todo| ProposedTodo {
                name: todo.name.clone(),
                role: todo.role.map(proposed_role),
                workflow: todo.workflow.clone(),
            })
            .collect(),
        after: node
            .edges
            .iter()
            .filter(|candidate| candidate.kind == EdgeKind::After)
            .map(edge)
            .collect(),
        stacked_on: node
            .edges
            .iter()
            .find(|candidate| candidate.kind == EdgeKind::StackedOn)
            .map(edge),
        checks: attributes.checks.clone().unwrap_or_default(),
        children: node.children.iter().map(to_task).collect(),
    }
}

#[derive(Default)]
struct Writer {
    lines: Vec<String>,
    paths: Vec<String>,
}

impl Writer {
    fn push(&mut self, line: String, path: &str) {
        self.lines.push(line);
        self.paths.push(path.to_string());
    }

    fn task(&mut self, task: &ProposedTask, path: &str, depth: usize, default_id: Option<&str>) {
        let indent = "  ".repeat(depth);
        let inner = "  ".repeat(depth + 1);
        let mut line = format!("{indent}task {}: {}", task.label, task.goal);
        if let Some(id) = task.id.as_deref().or(default_id) {
            line.push_str(&format!(" | id {id}"));
        }
        if let Some(kind) = task.kind {
            line.push_str(&format!(" | kind {}", kind_word(kind)));
        }
        if !task.checks.is_empty() {
            line.push_str(&format!(" | checks {}", task.checks.join(", ")));
        }
        if task.keeps_work == Some(true) {
            line.push_str(" | keeps work");
        }
        if task.drop == Some(true) {
            line.push_str(" | drop");
        }
        self.push(line, path);
        for (index, edge) in task.after.iter().enumerate() {
            self.push(
                edge_line(&inner, "after", edge),
                &format!("{path}.after[{index}]"),
            );
        }
        if let Some(edge) = &task.stacked_on {
            self.push(
                edge_line(&inner, "stacked on", edge),
                &format!("{path}.stacked_on"),
            );
        }
        if let Some(result) = &task.result {
            self.push(format!("{inner}result {result}"), &format!("{path}.result"));
        }
        for (index, todo) in task.todos.iter().enumerate() {
            let mut line = format!("{inner}todo {}", todo.name);
            if let Some(role) = todo.role {
                line.push_str(&format!(" | role {}", role_word(role)));
            }
            if let Some(workflow) = &todo.workflow {
                line.push_str(&format!(" | workflow {workflow}"));
            }
            self.push(line, &format!("{path}.todos[{index}]"));
        }
        for (index, child) in task.children.iter().enumerate() {
            self.task(child, &format!("{path}.children[{index}]"), depth + 1, None);
        }
    }
}

fn edge_line(indent: &str, phrase: &str, edge: &ProposedEdge) -> String {
    let mut line = format!("{indent}{phrase} {}", edge.task);
    if let Some(unblock) = edge.unblock {
        line.push_str(&format!(" | unblock {}", unblock_word(unblock)));
    }
    line
}

fn check_task(path: &str, task: &ProposedTask) -> Result<(), ToolError> {
    if !is_label(&task.label) {
        return Err(error(
            format!("{path}.label"),
            format!("bad label '{}': {LABEL_HELP}", task.label),
        ));
    }
    check_text(&format!("{path}.goal"), &task.goal, true)?;
    if let Some(id) = &task.id {
        check_word(&format!("{path}.id"), id, "an id")?;
    }
    if let Some(result) = &task.result {
        check_text(&format!("{path}.result"), result, true)?;
    }
    for (index, set) in task.checks.iter().enumerate() {
        let set_path = format!("{path}.checks[{index}]");
        check_word(&set_path, set, "a check set name")?;
        if set.contains(',') {
            return Err(error(set_path, "a check set name has no comma"));
        }
    }
    for (index, todo) in task.todos.iter().enumerate() {
        let todo_path = format!("{path}.todos[{index}]");
        check_text(&format!("{todo_path}.name"), &todo.name, true)?;
        if let Some(workflow) = &todo.workflow {
            check_text(&format!("{todo_path}.workflow"), workflow, true)?;
        }
    }
    for (index, edge) in task.after.iter().enumerate() {
        check_target(&format!("{path}.after[{index}].task"), &edge.task)?;
    }
    if let Some(edge) = &task.stacked_on {
        check_target(&format!("{path}.stacked_on.task"), &edge.task)?;
    }
    for (index, child) in task.children.iter().enumerate() {
        check_task(&format!("{path}.children[{index}]"), child)?;
    }
    Ok(())
}

/// A line of free text. `segment` text is followed by ` | ` attributes on its line, so it must
/// not hold the separator itself, at its ends either, and must not be empty.
fn check_text(path: &str, text: &str, segment: bool) -> Result<(), ToolError> {
    if text.contains(['\n', '\r']) {
        return Err(error(path, "a newline: the text must be one line"));
    }
    if segment {
        if text.trim().is_empty() {
            return Err(error(path, "empty: write some text"));
        }
        if format!(" {text} ").contains(" | ") {
            return Err(error(
                path,
                "' | ' separates attributes in the proposal format: reword without it",
            ));
        }
    }
    Ok(())
}

fn check_word(path: &str, word: &str, what: &str) -> Result<(), ToolError> {
    if word.is_empty() || word.contains(char::is_whitespace) || word.contains('|') {
        return Err(error(
            path,
            format!("bad {what} '{word}': it is one word with no spaces"),
        ));
    }
    Ok(())
}

fn check_target(path: &str, target: &str) -> Result<(), ToolError> {
    match target.split('/').find(|label| !is_label(label)) {
        Some(bad) => Err(error(path, format!("bad label '{bad}': {LABEL_HELP}"))),
        None => Ok(()),
    }
}

fn error(path: impl Into<String>, message: impl Into<String>) -> ToolError {
    ToolError {
        path: path.into(),
        message: message.into(),
    }
}

fn one_line(text: &str) -> String {
    text.split(['\r', '\n']).collect::<Vec<_>>().join(" ")
}

fn kind_word(kind: ProposedKind) -> &'static str {
    match kind {
        ProposedKind::PrShip => "pr-ship",
        ProposedKind::PrMerge => "pr-merge",
        ProposedKind::Document => "document",
        ProposedKind::Spike => "spike",
        ProposedKind::Babysit => "babysit",
        ProposedKind::Review => "review",
        ProposedKind::Other => "other",
    }
}

fn proposed_kind(kind: Kind) -> ProposedKind {
    match kind {
        Kind::PrShip => ProposedKind::PrShip,
        Kind::PrMerge => ProposedKind::PrMerge,
        Kind::Document => ProposedKind::Document,
        Kind::Spike => ProposedKind::Spike,
        Kind::Babysit => ProposedKind::Babysit,
        Kind::Review => ProposedKind::Review,
        Kind::Other => ProposedKind::Other,
    }
}

fn role_word(role: ProposedRole) -> &'static str {
    match role {
        ProposedRole::ProducesBranch => "produces-branch",
        ProposedRole::Ships => "ships",
        ProposedRole::Plans => "plans",
    }
}

fn proposed_role(role: TodoRole) -> ProposedRole {
    match role {
        TodoRole::ProducesBranch => ProposedRole::ProducesBranch,
        TodoRole::Ships => ProposedRole::Ships,
        TodoRole::Plans => ProposedRole::Plans,
    }
}

fn unblock_word(unblock: ProposedUnblock) -> &'static str {
    match unblock {
        ProposedUnblock::Implemented => "implemented",
        ProposedUnblock::Review => "review",
        ProposedUnblock::Merged => "merged",
    }
}

fn proposed_unblock(point: UnblockPoint) -> ProposedUnblock {
    match point {
        UnblockPoint::Implemented => ProposedUnblock::Implemented,
        UnblockPoint::Review => ProposedUnblock::Review,
        UnblockPoint::Merged => ProposedUnblock::Merged,
    }
}
