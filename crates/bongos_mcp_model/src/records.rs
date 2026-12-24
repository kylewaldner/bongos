//! The `record_append` and `record_read` tools: a workflow step appends to and reads the record
//! logs of the project, as its `record-append` and `record-read` built-ins do. Offered only to a
//! step, and only while `workflows.records` is on ([`Callers::RecordsStep`]).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::tools::{Callers, ToolSpec, tool};

/// The `record_append` tool.
pub static RECORD_APPEND: ToolSpec = tool::<RecordAppendInput>(
    "record_append",
    "Append one line to a record log of the project. The result is the line's `seq` and `at`.",
    Callers::RecordsStep,
    true,
);

/// The `record_read` tool.
pub static RECORD_READ: ToolSpec = tool::<RecordReadInput>(
    "record_read",
    "Read lines of a record log of the project, oldest first: the newest `last` lines, or the \
     lines at or after `since`. Give at most one of the two.",
    Callers::RecordsStep,
    false,
);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordAppendInput {
    /// The name of the record log.
    pub name: String,
    /// The line's fields, a JSON object.
    pub fields: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordReadInput {
    /// The name of the record log.
    pub name: String,
    /// Read the newest this many lines.
    #[serde(default)]
    pub last: Option<usize>,
    /// Read the lines at or after this RFC 3339 time.
    #[serde(default)]
    pub since: Option<String>,
}
