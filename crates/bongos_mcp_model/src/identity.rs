use serde::{Deserialize, Serialize};

/// How far a workflow step's tools reach.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    #[default]
    Task,
    Project,
}

/// What kind of agent session is connected.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    Chat {
        chat_id: String,
    },
    Step {
        run: String,
        node: String,
        workflow: String,
        #[serde(default)]
        scope: Scope,
        /// The step's workflow declares graph edits of scope `own-subtree` (a workflow-level
        /// declaration): every step of the workflow is offered `create_children`.
        #[serde(default)]
        own_subtree_edits: bool,
    },
    Manual,
}

/// Who is on the other end of a connection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionIdentity {
    pub id: String,
    pub kind: SessionKind,
    pub project: Option<String>,
    pub task: Option<String>,
    pub label: String,
}
