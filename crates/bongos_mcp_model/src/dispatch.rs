//! The JSON-RPC 2.0 dispatcher of the MCP server: turns one request line into a reply line, or
//! into a validated tool call for the handlers. It is pure and keeps no connection state.

use serde_json::{Map, Value, json};

use crate::{Callers, SessionIdentity, TOOLS, ToolSpec};

/// The MCP protocol versions the server speaks, oldest first.
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 3] = ["2024-11-05", "2025-03-26", "2025-06-18"];

/// The version answered when the client asks for one the server does not speak.
pub const LATEST_PROTOCOL_VERSION: &str = "2025-06-18";

/// JSON-RPC error codes.
pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
/// A request other than `initialize` or `ping` arrived before `initialize`.
pub const NOT_INITIALIZED: i64 = -32002;

/// The connection state the dispatcher needs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DispatchFlags {
    /// The write toggle: when true every write tool is refused.
    pub writes_disabled: bool,
    /// `workflows.project_writes` is on: the project write tools are offered to steps.
    pub project_writes: bool,
    /// `workflows.records` is on: the record tools are offered to steps.
    pub records: bool,
    /// The connection already answered `initialize`, or it was resumed.
    pub initialized: bool,
}

/// What to do with one incoming line.
#[derive(Clone, Debug)]
pub enum Dispatch {
    /// Write this JSON-RPC response line back. It is a result (for `ping` and `tools/list`, and
    /// a tool error as an `isError` result) or a JSON-RPC error.
    Reply(String),
    /// Write this `initialize` result line back, and mark the connection initialized.
    Initialized(String),
    /// A notification: write nothing.
    Ignore,
    /// A tool call that passed every check; `input` is its validated arguments object. The
    /// handler answers it with [`tool_result_reply`] or [`tool_error_reply`].
    Call {
        id: Value,
        tool: &'static ToolSpec,
        input: Value,
    },
}

/// A server's tool catalog: the name it gives in `initialize` and the tools it offers, in listing
/// order.
#[derive(Clone, Copy, Debug)]
pub struct Catalog {
    pub server_name: &'static str,
    pub tools: &'static [ToolSpec],
}

/// The IDE MCP server's catalog.
pub static MCP_CATALOG: Catalog = Catalog {
    server_name: "bongos",
    tools: &TOOLS,
};

/// Handles one line read from a connection of the IDE MCP server.
pub fn dispatch(line: &str, identity: &SessionIdentity, flags: &DispatchFlags) -> Dispatch {
    dispatch_in(&MCP_CATALOG, line, identity, flags)
}

/// Handles one line read from a connection of the server whose catalog is `catalog`: only its
/// tools are listed and callable, and `initialize` names it `catalog.server_name`.
pub fn dispatch_in(
    catalog: &Catalog,
    line: &str,
    identity: &SessionIdentity,
    flags: &DispatchFlags,
) -> Dispatch {
    let message: Value = match serde_json::from_str(line) {
        Ok(message) => message,
        Err(error) => {
            return Dispatch::Reply(error_reply(
                &Value::Null,
                PARSE_ERROR,
                &format!("parse error: {error}"),
            ));
        }
    };
    let Value::Object(request) = message else {
        return Dispatch::Reply(error_reply(
            &Value::Null,
            INVALID_REQUEST,
            "invalid request: expected a JSON-RPC 2.0 request object",
        ));
    };
    let id = match request.get("id") {
        None => None,
        Some(id @ (Value::Number(_) | Value::String(_))) => Some(id.clone()),
        Some(_) => {
            return Dispatch::Reply(error_reply(
                &Value::Null,
                INVALID_REQUEST,
                "invalid request: `id` must be a number or a string",
            ));
        }
    };
    let reply_id = id.clone().unwrap_or(Value::Null);
    if request.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Dispatch::Reply(error_reply(
            &reply_id,
            INVALID_REQUEST,
            "invalid request: `jsonrpc` must be \"2.0\"",
        ));
    }
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        return Dispatch::Reply(error_reply(
            &reply_id,
            INVALID_REQUEST,
            "invalid request: `method` must be a string",
        ));
    };
    let Some(id) = id else {
        return Dispatch::Ignore;
    };
    let params = request.get("params");

    match method {
        "initialize" => Dispatch::Initialized(result_reply(
            &id,
            initialize_result(catalog.server_name, params),
        )),
        "ping" => Dispatch::Reply(result_reply(&id, json!({}))),
        _ if !flags.initialized => Dispatch::Reply(error_reply(
            &id,
            NOT_INITIALIZED,
            "the connection is not initialized; call initialize first",
        )),
        "tools/list" => Dispatch::Reply(result_reply(
            &id,
            tools_list_result(catalog.tools, identity, flags),
        )),
        "tools/call" => tools_call(catalog.tools, id, params, identity, flags),
        _ => Dispatch::Reply(error_reply(
            &id,
            METHOD_NOT_FOUND,
            &format!("method not found: `{method}`"),
        )),
    }
}

fn initialize_result(server_name: &str, params: Option<&Value>) -> Value {
    let asked = params
        .and_then(|params| params.get("protocolVersion"))
        .and_then(Value::as_str);
    let version = asked
        .filter(|asked| SUPPORTED_PROTOCOL_VERSIONS.contains(asked))
        .unwrap_or(LATEST_PROTOCOL_VERSION);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": server_name, "version": env!("CARGO_PKG_VERSION") },
    })
}

fn tools_list_result(
    tools: &'static [ToolSpec],
    identity: &SessionIdentity,
    flags: &DispatchFlags,
) -> Value {
    let tools: Vec<Value> = tools
        .iter()
        // A step-only tool stays listed for every session; the group tool and the project write
        // tools are held back from sessions that may not call them.
        .filter(|tool| match tool.callers {
            Callers::GroupStep => tool.callers.allows(identity),
            Callers::ProjectStep => flags.project_writes && tool.callers.allows(identity),
            Callers::RecordsStep => flags.records && tool.callers.allows(identity),
            Callers::Any | Callers::Step => true,
        })
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "inputSchema": tool.input_schema(),
            })
        })
        .collect();
    json!({ "tools": tools })
}

fn tools_call(
    tools: &'static [ToolSpec],
    id: Value,
    params: Option<&Value>,
    identity: &SessionIdentity,
    flags: &DispatchFlags,
) -> Dispatch {
    let Some(Value::Object(params)) = params else {
        return Dispatch::Reply(error_reply(
            &id,
            INVALID_PARAMS,
            "invalid params: tools/call needs an object with `name` and `arguments`",
        ));
    };
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Dispatch::Reply(error_reply(
            &id,
            INVALID_PARAMS,
            "invalid params: `name` must be a string",
        ));
    };
    let Some(tool) = tools.iter().find(|tool| tool.name == name) else {
        return Dispatch::Reply(tool_error_reply(
            &id,
            &format!("unknown tool `{name}`; call tools/list"),
        ));
    };
    // A step tool called by another session is refused for that first; the group tool says first
    // that writes are off.
    if tool.callers != Callers::GroupStep && !tool.callers.allows(identity) {
        return Dispatch::Reply(tool_error_reply(
            &id,
            &format!("{} is for workflow steps", tool.name),
        ));
    }
    if tool.write && flags.writes_disabled {
        return Dispatch::Reply(tool_error_reply(
            &id,
            "writes are disabled (mcp: toggle write tools)",
        ));
    }
    if tool.callers == Callers::ProjectStep && !flags.project_writes {
        return Dispatch::Reply(tool_error_reply(
            &id,
            "project writes are off (workflows.project_writes)",
        ));
    }
    if tool.callers == Callers::RecordsStep && !flags.records {
        return Dispatch::Reply(tool_error_reply(&id, "records are off (workflows.records)"));
    }
    if !tool.callers.allows(identity) {
        return Dispatch::Reply(tool_error_reply(
            &id,
            &format!(
                "{} is offered only to a step of a workflow that declares graph edits of \
                 scope own-subtree",
                tool.name
            ),
        ));
    }
    let input = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    if let Err(error) = tool.validate_input(input.clone()) {
        return Dispatch::Reply(tool_error_reply(
            &id,
            &format!("invalid arguments for {}: {error}", tool.name),
        ));
    }
    Dispatch::Call { id, tool, input }
}

/// A JSON-RPC success response line.
pub fn result_reply(id: &Value, result: Value) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string()
}

/// A JSON-RPC error response line.
pub fn error_reply(id: &Value, code: i64, message: &str) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }).to_string()
}

/// A tool error: an `isError` result whose one line of text says what to do next.
pub fn tool_error_reply(id: &Value, message: &str) -> String {
    result_reply(
        id,
        json!({ "isError": true, "content": [{ "type": "text", "text": message }] }),
    )
}

/// A successful tool result carrying `output` as JSON text, and also as structured content when
/// it is an object.
pub fn tool_result_reply(id: &Value, output: &Value) -> String {
    let mut result = json!({
        "isError": false,
        "content": [{ "type": "text", "text": output.to_string() }],
    });
    if output.is_object() {
        result["structuredContent"] = output.clone();
    }
    result_reply(id, result)
}

/// A successful tool result made of MCP content items, such as [`image_content`] and
/// [`text_content`], in order.
pub fn tool_content_reply(id: &Value, content: Vec<Value>) -> String {
    result_reply(id, json!({ "isError": false, "content": content }))
}

/// An MCP `image` content item: base64 `data` of type `mime_type`.
pub fn image_content(data: &str, mime_type: &str) -> Value {
    json!({ "type": "image", "data": data, "mimeType": mime_type })
}

/// An MCP `text` content item.
pub fn text_content(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}
