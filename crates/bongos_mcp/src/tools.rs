//! The tool handlers of the IDE MCP server. A handler is a pure function over a snapshot of the
//! work store and the calling session; the server runs it on the foreground and answers with
//! [`reply`]. Each tool step appends its handlers to [`all`].

mod tasks_read;

use bongos_mcp_model::{
    ScopeTarget, SessionIdentity, ToolSpec, scope, tool_error_reply, tool_result_reply,
};
use bongos_work_model::store::WorkTree;
use serde_json::Value;

/// What a handler may read: the work store snapshot and the session that called.
pub struct ToolContext<'a> {
    pub tree: &'a WorkTree,
    pub identity: &'a SessionIdentity,
}

impl ToolContext<'_> {
    /// Refuses with the scope's message when the session may not act on `target`.
    pub fn check(&self, target: &ScopeTarget) -> Result<(), String> {
        scope::check(self.identity, target)
    }
}

/// A tool handler: the validated input in, the output value or a tool error message out.
pub type Handler = fn(&ToolContext, &Value) -> Result<Value, String>;

/// One registered tool.
#[derive(Clone, Copy)]
pub struct ToolHandler {
    /// The tool's name in the catalog.
    pub name: &'static str,
    pub run: Handler,
}

/// Every handler, keyed by tool name. Later tool steps append theirs.
pub fn all() -> Vec<ToolHandler> {
    vec![
        ToolHandler {
            name: "get_context",
            run: tasks_read::get_context,
        },
        ToolHandler {
            name: "list_tasks",
            run: tasks_read::list_tasks,
        },
    ]
}

/// Runs the handler of `tool` and builds the reply line for request `id`.
pub fn reply(
    handlers: &[ToolHandler],
    context: &ToolContext,
    id: &Value,
    tool: &ToolSpec,
    input: &Value,
) -> String {
    let Some(handler) = handlers.iter().find(|handler| handler.name == tool.name) else {
        return tool_error_reply(id, &format!("{} is not available yet", tool.name));
    };
    match (handler.run)(context, input) {
        Ok(output) => tool_result_reply(id, &output),
        Err(message) => tool_error_reply(id, &message),
    }
}

#[cfg(test)]
mod tasks_read_tests;
