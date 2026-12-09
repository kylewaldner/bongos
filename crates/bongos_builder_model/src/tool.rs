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
use bongos_work_model::{Kind, TodoRole, UnblockPoint};

use crate::grammar::{LABEL_HELP, Node, Parsed, is_label};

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
