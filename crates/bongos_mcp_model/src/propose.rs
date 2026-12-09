//! The input and output of `propose_tasks`: a proposal for a task's subtree as a JSON tree.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::tools::{Callers, ToolSpec, tool};

/// The `propose_tasks` tool. It is outside [`crate::TOOLS`], so it is neither listed nor routed
/// until the catalog takes it in.
pub static PROPOSE_TASKS: ToolSpec = tool::<ProposeTasksInput>(
    "propose_tasks",
    "Propose tasks for a task's subtree: new tasks, changes, splits and dependencies. Any chat or \
     workflow step may call it; changes inside the calling chat's own task apply at once, \
     anything else waits for Kyle.",
    Callers::Any,
    true,
);

/// The kind of a proposed task.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ProposedKind {
    PrShip,
    PrMerge,
    Document,
    Spike,
    Babysit,
    Review,
    Other,
}

/// What a todo is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ProposedRole {
    ProducesBranch,
    Ships,
    Plans,
}

/// The point at which a dependency unblocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProposedUnblock {
    Implemented,
    Review,
    Merged,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProposeTasksInput {
    /// The id of the task the proposal is for; absent means the calling session's own task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// Why the proposal is made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// The root of the proposed subtree.
    pub root: ProposedTask,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProposedTask {
    pub label: String,
    pub goal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ProposedKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keeps_work: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drop: Option<bool>,
    /// The one result of the task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub todos: Vec<ProposedTodo>,
    /// Edges to siblings this task waits for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<ProposedEdge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stacked_on: Option<ProposedEdge>,
    /// Named check sets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<ProposedTask>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProposedTodo {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<ProposedRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProposedEdge {
    /// A sibling label or, with cross-task edges on, a slug path.
    pub task: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unblock: Option<ProposedUnblock>,
}

/// Whether a proposal was applied at once or waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProposalStatus {
    Applied,
    Pending,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProposeTasksOutput {
    pub proposal: u32,
    /// The saved proposal file.
    pub path: String,
    pub status: ProposalStatus,
    /// Why the proposal waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub warnings: Vec<String>,
}
