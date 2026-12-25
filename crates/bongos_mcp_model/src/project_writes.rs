//! The `document_write` and `queue_push` tools: a workflow step writes to the project, as its
//! `document-write` and `queue-push` built-ins do. Offered only to a step, and only while
//! `workflows.project_writes` is on ([`Callers::ProjectStep`]).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::tools::{Callers, ToolSpec, tool};

/// The `document_write` tool.
pub static DOCUMENT_WRITE: ToolSpec = tool::<DocumentWriteInput>(
    "document_write",
    "Write a document into the project repository, in the task's documents folder or its \
     group's. Give exactly one of `text` (the content) or `file` (a file of this step's \
     worktree to copy).",
    Callers::ProjectStep,
    true,
);

/// The `queue_push` tool.
pub static QUEUE_PUSH: ToolSpec = tool::<QueuePushInput>(
    "queue_push",
    "Push an item onto a queue of the project. The result says whether the item was added or \
     folded into an item already queued.",
    Callers::ProjectStep,
    true,
);

/// Which documents folder a document goes to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DocumentFolderInput {
    /// The run's task folder.
    #[default]
    Task,
    /// The folder of the task's group.
    Group,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DocumentWriteInput {
    /// A path relative to the folder's `documents/`.
    pub path: String,
    #[serde(default)]
    pub folder: DocumentFolderInput,
    /// The content of the document.
    #[serde(default)]
    pub text: Option<String>,
    /// A file inside this step's worktree whose content is the document.
    #[serde(default)]
    pub file: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueuePushInput {
    /// The name of the queue.
    pub queue: String,
    /// The item's fields, as text.
    #[serde(default)]
    pub fields: BTreeMap<String, String>,
    /// `queue#seq` links to items the new one precedes.
    #[serde(default)]
    pub before: Vec<String>,
    /// `queue#seq` links to items the new one follows.
    #[serde(default)]
    pub after: Vec<String>,
    /// Area tags the item's change touches.
    #[serde(default)]
    pub areas: Vec<String>,
    /// Path globs or files the item's change touches.
    #[serde(default)]
    pub paths: Vec<String>,
}
