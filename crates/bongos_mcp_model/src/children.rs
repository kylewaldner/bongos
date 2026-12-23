//! The input of `create_children`: the children of a branch group and the order between them, as
//! one call.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::propose::ProposedUnblock;
use crate::tools::{Callers, ToolSpec, tool};

/// The `create_children` tool. Offered only to a workflow step whose workflow declares graph
/// edits of scope `own-subtree` ([`Callers::GroupStep`]).
pub static CREATE_CHILDREN: ToolSpec = tool::<CreateChildrenInput>(
    "create_children",
    "Create the children of the branch group this run is on, with the order between them, as one \
     change: the children and their edges appear together or not at all. Each child has a ref \
     that the edges use.",
    Callers::GroupStep,
    true,
);

/// One todo of a new child.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChildTodoInput {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
}

/// One child to create.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChildInput {
    /// The name the edges use for this child; unique in the call.
    #[serde(rename = "ref")]
    pub reference: String,
    pub goal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Paths of plan files the child works from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plans: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub areas: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub todos: Vec<ChildTodoInput>,
}

/// `from` goes after `to`; both are refs of the call's children.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChildEdgeInput {
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unblock: Option<ProposedUnblock>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateChildrenInput {
    /// The id of the group; absent means the run's own task. Any other group is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub children: Vec<ChildInput>,
    #[serde(default)]
    pub edges: Vec<ChildEdgeInput>,
}
