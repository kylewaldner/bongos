use serde_json::{Value, json};

use crate::*;

fn tool(name: &str) -> &'static ToolSpec {
    TOOLS
        .iter()
        .find(|tool| tool.name == name)
        .expect("the tool is in the catalog")
}

#[test]
fn inputs_reject_unknown_and_mistyped_fields() {
    // (tool, a field of its input, a valid object for it)
    let table: [(&str, Option<&str>); 14] = [
        ("get_context", None),
        ("list_tasks", Some("blocked")),
        ("create_task", Some("title")),
        ("update_task_stage", Some("stage")),
        ("add_note", Some("body")),
        ("list_notes", Some("note")),
        ("list_chats", Some("include_archived")),
        ("read_diagram", Some("diagram")),
        ("annotate_diagram_node", Some("text")),
        ("report_outcome", Some("kind")),
        ("propose_tasks", Some("why")),
        ("create_children", Some("group")),
        ("document_write", Some("folder")),
        ("queue_push", Some("fields")),
    ];
    for (name, field) in table {
        let spec = tool(name);
        let mut arguments = match name {
            "create_task" => json!({ "title": "t" }),
            "update_task_stage" => json!({ "stage": "plan" }),
            "add_note" => json!({ "title": "t", "body": "b" }),
            "annotate_diagram_node" => json!({ "diagram": "d", "node": "n", "text": "x" }),
            "report_outcome" => json!({ "kind": "none" }),
            "propose_tasks" => json!({ "root": { "label": "a", "goal": "g" } }),
            "create_children" => json!({ "children": [{ "ref": "a", "goal": "g" }] }),
            "document_write" => json!({ "path": "a.md", "text": "x" }),
            "queue_push" => json!({ "queue": "q" }),
            _ => json!({}),
        };
        assert_eq!(spec.validate_input(arguments.clone()), Ok(()), "{name}");

        let mut unknown = arguments.clone();
        unknown["surprise_field"] = json!(1);
        let error = spec
            .validate_input(unknown)
            .expect_err("an unknown field is rejected");
        assert!(error.contains("surprise_field"), "{name}: {error}");

        if let Some(field) = field {
            arguments[field] = json!({ "wrong": [] });
            let error = spec
                .validate_input(arguments)
                .expect_err("a wrong type is rejected");
            assert!(error.contains(field), "{name}: {error}");
        }
    }
}

#[test]
fn tools_are_sixteen_with_unique_names() {
    assert_eq!(TOOLS.len(), 16);
    let mut names: Vec<_> = TOOLS.iter().map(|tool| tool.name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), 16);
}

#[test]
fn only_report_outcome_is_for_steps() {
    for tool in &TOOLS {
        let expected = if tool.name == "report_outcome" {
            Callers::Step
        } else if tool.name == "create_children" {
            Callers::GroupStep
        } else if ["document_write", "queue_push"].contains(&tool.name) {
            Callers::ProjectStep
        } else if ["record_append", "record_read"].contains(&tool.name) {
            Callers::RecordsStep
        } else {
            Callers::Any
        };
        assert_eq!(tool.callers, expected, "{}", tool.name);
    }
}

#[test]
fn write_flags_match_the_catalog() {
    let writes = [
        "create_task",
        "update_task_stage",
        "add_note",
        "annotate_diagram_node",
        "report_outcome",
        "propose_tasks",
        "create_children",
        "document_write",
        "queue_push",
        "record_append",
    ];
    for tool in &TOOLS {
        assert_eq!(tool.write, writes.contains(&tool.name), "{}", tool.name);
    }
}

fn chat() -> SessionIdentity {
    SessionIdentity {
        id: "session-chat".into(),
        kind: SessionKind::Chat {
            chat_id: "chat-1".into(),
        },
        project: Some("proj-a".into()),
        task: Some("task-1".into()),
        label: "chat".into(),
    }
}

fn step(scope: Scope) -> SessionIdentity {
    SessionIdentity {
        id: "session-step".into(),
        kind: SessionKind::Step {
            run: "run-1".into(),
            node: "node-1".into(),
            workflow: "wf".into(),
            scope,
            own_subtree_edits: false,
        },
        project: Some("proj-a".into()),
        task: Some("task-1".into()),
        label: "step".into(),
    }
}

const READY: DispatchFlags = DispatchFlags {
    writes_disabled: false,
    initialized: true,
    project_writes: false,
    records: false,
};

fn call_line(id: u64, name: &str, arguments: Value) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    })
    .to_string()
}

fn reply_of(dispatch: Dispatch) -> Value {
    match dispatch {
        Dispatch::Reply(line) | Dispatch::Initialized(line) => {
            serde_json::from_str(&line).expect("a reply is one JSON line")
        }
        other => panic!("expected a reply, got {other:?}"),
    }
}

fn tool_error_text(dispatch: Dispatch) -> String {
    let reply = reply_of(dispatch);
    assert_eq!(reply["result"]["isError"], json!(true), "{reply}");
    reply["result"]["content"][0]["text"]
        .as_str()
        .expect("a tool error has text")
        .to_string()
}

#[test]
fn tools_need_initialize_unless_resumed() {
    let line = call_line(1, "get_context", json!({}));
    let fresh = DispatchFlags {
        writes_disabled: false,
        initialized: false,
        project_writes: false,
        records: false,
    };
    let reply = reply_of(dispatch(&line, &chat(), &fresh));
    assert_eq!(reply["id"], json!(1));
    let message = reply["error"]["message"].as_str().expect("an error");
    assert!(message.contains("call initialize first"), "{message}");

    let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }).to_string();
    assert!(reply_of(dispatch(&list, &chat(), &fresh))["error"].is_object());

    // A resumed connection is built initialized and is served at once.
    assert!(matches!(
        dispatch(&line, &chat(), &READY),
        Dispatch::Call { tool, .. } if tool.name == "get_context"
    ));
}

#[test]
fn write_toggle_refuses_writes_before_parsing() {
    let flags = DispatchFlags {
        writes_disabled: true,
        initialized: true,
        project_writes: false,
        records: true,
    };
    let identity = step(Scope::Task);
    for tool in TOOLS.iter().filter(|tool| tool.write) {
        let line = call_line(7, tool.name, json!("garbage, not an object"));
        let text = tool_error_text(dispatch(&line, &identity, &flags));
        assert_eq!(
            text, "writes are disabled (mcp: toggle write tools)",
            "{}",
            tool.name
        );
    }
    for tool in TOOLS.iter().filter(|tool| !tool.write) {
        // A read tool with a required field gets one; the rest take an empty object.
        let arguments = if tool.name == "record_read" {
            json!({ "name": "log" })
        } else {
            json!({})
        };
        let line = call_line(7, tool.name, arguments.clone());
        match dispatch(&line, &identity, &flags) {
            Dispatch::Call {
                id,
                tool: called,
                input,
            } => {
                assert_eq!(id, json!(7));
                assert_eq!(called.name, tool.name);
                assert_eq!(input, arguments);
            }
            other => panic!("{} was not served: {other:?}", tool.name),
        }
    }
}

#[test]
fn chat_calling_report_outcome_is_refused() {
    let line = call_line(3, "report_outcome", json!({ "kind": "none" }));
    let text = tool_error_text(dispatch(&line, &chat(), &READY));
    assert_eq!(text, "report_outcome is for workflow steps");
    assert!(matches!(
        dispatch(&line, &step(Scope::Task), &READY),
        Dispatch::Call { .. }
    ));
}

#[test]
fn chat_calling_report_outcome_with_writes_off_is_told_it_is_for_steps() {
    let flags = DispatchFlags {
        writes_disabled: true,
        initialized: true,
        project_writes: false,
        records: false,
    };
    let line = call_line(3, "report_outcome", json!({ "kind": "none" }));
    let text = tool_error_text(dispatch(&line, &chat(), &flags));
    assert_eq!(text, "report_outcome is for workflow steps");
    // The group tool says first that writes are off, to every session.
    let line = call_line(4, "create_children", json!({ "children": [] }));
    let text = tool_error_text(dispatch(&line, &chat(), &flags));
    assert_eq!(text, "writes are disabled (mcp: toggle write tools)");
}

#[test]
fn step_outside_its_scope_is_refused_and_project_scope_widens() {
    let target = |project: &str, chain: &[&str]| ScopeTarget {
        project: Some(project.into()),
        task: chain.first().map(|task| task.to_string()),
        task_ancestors: chain.iter().map(|task| task.to_string()).collect(),
    };
    let own = target("proj-a", &["task-1"]);
    let child = target("proj-a", &["task-1a", "task-1"]);
    let project_notes = target("proj-a", &[]);
    let sibling = target("proj-a", &["task-2"]);
    let elsewhere = target("proj-b", &["task-9"]);

    let narrow = step(Scope::Task);
    for allowed in [&own, &child, &project_notes] {
        assert_eq!(scope::check(&narrow, allowed), Ok(()), "{allowed:?}");
    }
    for refused in [&sibling, &elsewhere, &target("proj-b", &[])] {
        let error = scope::check(&narrow, refused).expect_err("outside the task scope");
        assert!(error.contains("task scope"), "{error}");
        assert!(error.contains("`task-1`"), "{error}");
        assert!(error.contains("mcp_scope = \"project\""), "{error}");
    }

    let wide = step(Scope::Project);
    assert_eq!(scope::check(&wide, &sibling), Ok(()));
    let error = scope::check(&wide, &elsewhere).expect_err("another project");
    assert!(error.contains("project scope"), "{error}");
    assert!(error.contains("`proj-a`"), "{error}");

    assert_eq!(scope::check(&chat(), &elsewhere), Ok(()));
    let mut unbound = step(Scope::Task);
    unbound.task = None;
    unbound.project = None;
    assert!(scope::check(&unbound, &own).is_err());
}

#[test]
fn unknown_field_names_it_and_makes_no_call() {
    let line = call_line(4, "list_tasks", json!({ "surprise_field": 1 }));
    let text = tool_error_text(dispatch(&line, &chat(), &READY));
    assert!(text.contains("surprise_field"), "{text}");
}

#[test]
fn wrong_type_missing_field_and_unknown_tool_are_named() {
    let wrong = call_line(5, "list_tasks", json!({ "blocked": "yes" }));
    let text = tool_error_text(dispatch(&wrong, &chat(), &READY));
    assert!(text.contains("blocked"), "{text}");

    let missing = json!({
        "jsonrpc": "2.0",
        "id": 6,
        "method": "tools/call",
        "params": { "name": "create_task" },
    })
    .to_string();
    let text = tool_error_text(dispatch(&missing, &chat(), &READY));
    assert!(text.contains("title"), "{text}");

    let unknown = call_line(7, "launch_rockets", json!({}));
    let text = tool_error_text(dispatch(&unknown, &chat(), &READY));
    assert_eq!(text, "unknown tool `launch_rockets`; call tools/list");
}

#[test]
fn malformed_line_is_a_parse_error_and_the_connection_goes_on() {
    let reply = reply_of(dispatch(
        "{\"jsonrpc\": \"2.0\", \"id\": 1,",
        &chat(),
        &READY,
    ));
    assert_eq!(reply["id"], Value::Null);
    assert_eq!(reply["error"]["code"], json!(PARSE_ERROR));

    let ping = json!({ "jsonrpc": "2.0", "id": "p-1", "method": "ping" }).to_string();
    let reply = reply_of(dispatch(&ping, &chat(), &READY));
    assert_eq!(reply["id"], json!("p-1"));
    assert_eq!(reply["result"], json!({}));
}

#[test]
fn initialize_ping_and_tools_list_answer() {
    let fresh = DispatchFlags::default();
    let initialize = |version: &str| {
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": version, "capabilities": {} },
        })
        .to_string()
    };
    for version in SUPPORTED_PROTOCOL_VERSIONS {
        let answer = dispatch(&initialize(version), &chat(), &fresh);
        assert!(matches!(answer, Dispatch::Initialized(_)));
        let reply = reply_of(answer);
        assert_eq!(reply["result"]["protocolVersion"], json!(version));
        assert_eq!(reply["result"]["capabilities"], json!({ "tools": {} }));
        assert_eq!(reply["result"]["serverInfo"]["name"], json!("bongos"));
    }
    let reply = reply_of(dispatch(&initialize("1999-01-01"), &chat(), &fresh));
    assert_eq!(reply["result"]["protocolVersion"], json!("2025-06-18"));

    let initialized = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    assert!(matches!(
        dispatch(&initialized.to_string(), &chat(), &fresh),
        Dispatch::Ignore
    ));

    let ping = json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }).to_string();
    assert_eq!(
        reply_of(dispatch(&ping, &chat(), &fresh))["result"],
        json!({})
    );

    let list = json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }).to_string();
    let reply = reply_of(dispatch(&list, &chat(), &READY));
    let listed = reply["result"]["tools"].as_array().expect("a tool list");
    // A chat is not offered the group tool or the project write tools.
    let offered: Vec<_> = TOOLS
        .iter()
        .filter(|tool| tool.callers == Callers::Any || tool.callers == Callers::Step)
        .collect();
    assert_eq!(listed.len(), offered.len());
    for (entry, tool) in listed.iter().zip(offered) {
        assert_eq!(entry["name"], json!(tool.name));
        assert_eq!(entry["description"], json!(tool.description));
        assert_eq!(entry["inputSchema"], tool.input_schema());
    }

    let unknown = json!({ "jsonrpc": "2.0", "id": 4, "method": "resources/list" }).to_string();
    assert_eq!(
        reply_of(dispatch(&unknown, &chat(), &READY))["error"]["code"],
        json!(METHOD_NOT_FOUND)
    );
}

#[test]
fn config_renders_the_client_entry() {
    let config = McpConfig {
        socket: "/run/bongos/mcp.sock".into(),
        token: "secret-token".into(),
        exe: "/opt/bongos/bin/bongos".into(),
    };
    let value: Value = serde_json::from_str(&config.render()).expect("the output is JSON");
    let server = &value["mcpServers"]["bongos"];
    assert_eq!(server["command"], "/opt/bongos/bin/bongos");
    assert_eq!(server["args"], json!(["--mcp-bridge"]));
    assert_eq!(server["env"]["BONGOS_MCP_SOCKET"], "/run/bongos/mcp.sock");
    assert_eq!(server["env"]["BONGOS_MCP_TOKEN"], "secret-token");
}

fn proposal(root: Value) -> Value {
    json!({ "root": root })
}

#[test]
fn propose_input_refuses_bad_fields_naming_the_path() {
    let child = |extra: Value| {
        let mut child = json!({ "label": "a", "goal": "do a" });
        child
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        child
    };
    let root = |child: Value| proposal(json!({ "label": "r", "goal": "g", "children": [child] }));

    let ok = parse_input::<ProposeTasksInput>(root(child(json!({}))));
    assert!(ok.is_ok(), "{ok:?}");

    let unknown = parse_input::<ProposeTasksInput>(root(child(json!({ "surprise": 1 }))));
    assert!(unknown.unwrap_err().contains("surprise"));

    let wrong = parse_input::<ProposeTasksInput>(root(child(json!({ "keeps_work": "yes" }))));
    assert!(wrong.unwrap_err().contains("root.children[0].keeps_work"));

    let missing = parse_input::<ProposeTasksInput>(root(json!({ "label": "a" })));
    let error = missing.unwrap_err();
    assert!(
        error.contains("root.children[0]") && error.contains("`goal`"),
        "{error}"
    );
}

#[test]
fn propose_result_must_be_one_string() {
    let arguments = proposal(json!({ "label": "r", "goal": "g", "result": ["a", "b"] }));
    let error = parse_input::<ProposeTasksInput>(arguments).unwrap_err();
    assert!(error.contains("root.result"), "{error}");
}

#[test]
fn propose_schema_serializes_with_a_recursive_children_ref() {
    let schema = PROPOSE_TASKS.input_schema();
    let text = serde_json::to_string(&schema).unwrap();
    let task = &schema["$defs"]["ProposedTask"];
    assert_eq!(
        task["properties"]["children"]["items"]["$ref"], "#/$defs/ProposedTask",
        "{text}"
    );
}

#[test]
fn propose_tasks_is_a_write_tool_for_any_caller_and_the_last_of_the_catalog() {
    assert_eq!(PROPOSE_TASKS.name, "propose_tasks");
    assert!(PROPOSE_TASKS.write);
    assert_eq!(PROPOSE_TASKS.callers, Callers::Any);
    assert_eq!(TOOLS.len(), 16);
    assert_eq!(TOOLS[10].name, PROPOSE_TASKS.name);
}

#[test]
fn tools_list_includes_propose_tasks_with_its_recursive_schema() {
    let list = json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/list" }).to_string();
    let reply = reply_of(dispatch(&list, &chat(), &READY));
    let listed = reply["result"]["tools"].as_array().expect("a tool list");
    let entry = listed
        .iter()
        .find(|entry| entry["name"] == "propose_tasks")
        .expect("propose_tasks is listed");
    let schema = &entry["inputSchema"];
    assert_eq!(schema["required"], json!(["root"]));
    assert_eq!(
        schema["$defs"]["ProposedTask"]["properties"]["children"]["items"]["$ref"],
        "#/$defs/ProposedTask",
        "{schema}"
    );
}

#[test]
fn write_toggle_refuses_propose_tasks_without_parsing_it() {
    let flags = DispatchFlags {
        writes_disabled: true,
        initialized: true,
        project_writes: false,
        records: false,
    };
    for identity in [chat(), step(Scope::Task)] {
        let line = call_line(
            8,
            "propose_tasks",
            json!({ "root": { "label": "a", "goal": "g" } }),
        );
        let text = tool_error_text(dispatch(&line, &identity, &flags));
        assert_eq!(text, "writes are disabled (mcp: toggle write tools)");
    }
}

#[test]
fn dispatch_routes_propose_tasks_to_its_handler_for_chats_and_steps() {
    let arguments = json!({ "why": "split", "root": { "label": "a", "goal": "g" } });
    for identity in [chat(), step(Scope::Task)] {
        let line = call_line(9, "propose_tasks", arguments.clone());
        match dispatch(&line, &identity, &READY) {
            Dispatch::Call { id, tool, input } => {
                assert_eq!(id, json!(9));
                assert_eq!(tool.name, "propose_tasks");
                assert_eq!(input, arguments);
            }
            other => panic!("expected a call, got {other:?}"),
        }
    }
    let bad = call_line(10, "propose_tasks", json!({ "root": { "label": "a" } }));
    let text = tool_error_text(dispatch(&bad, &chat(), &READY));
    assert!(text.contains("root") && text.contains("`goal`"), "{text}");
}

fn group_step(own_subtree_edits: bool) -> SessionIdentity {
    let mut identity = step(Scope::Task);
    if let SessionKind::Step {
        own_subtree_edits: offered,
        ..
    } = &mut identity.kind
    {
        *offered = own_subtree_edits;
    }
    identity
}

fn listed(identity: &SessionIdentity) -> Vec<String> {
    let line = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }).to_string();
    reply_of(dispatch(&line, identity, &READY))["result"]["tools"]
        .as_array()
        .expect("a tool list")
        .iter()
        .map(|tool| tool["name"].as_str().expect("a name").to_string())
        .collect()
}

#[test]
fn create_children_is_offered_only_to_a_step_declaring_own_subtree_edits() {
    assert!(listed(&group_step(true)).contains(&"create_children".to_string()));
    for identity in [group_step(false), chat()] {
        assert!(!listed(&identity).contains(&"create_children".to_string()));
        let line = call_line(4, "create_children", json!({ "children": [] }));
        let text = tool_error_text(dispatch(&line, &identity, &READY));
        assert!(text.contains("own-subtree"), "{text}");
    }
    let line = call_line(4, "create_children", json!({ "children": [] }));
    assert!(matches!(
        dispatch(&line, &group_step(true), &READY),
        Dispatch::Call { tool, .. } if tool.name == "create_children"
    ));
}

#[test]
fn create_children_input_parses_every_child_field_and_rejects_unknown_ones() {
    let spec = tool("create_children");
    let full = json!({
        "group": "t-1",
        "children": [{
            "ref": "a", "goal": "g", "body": "b", "plans": ["p.md"], "work_kind": "feature",
            "areas": ["ui"], "size": 3, "todos": [{ "name": "implement", "workflow": "ship" }],
        }],
        "edges": [{ "from": "a", "to": "b", "unblock": "implemented" }],
    });
    assert_eq!(spec.validate_input(full.clone()), Ok(()));
    let schema = spec.input_schema().to_string();
    assert!(
        schema.contains("\"ref\"") && schema.contains("unblock"),
        "{schema}"
    );

    let mut bad = full.clone();
    bad["children"][0]["colour"] = json!("red");
    assert!(spec.validate_input(bad).unwrap_err().contains("colour"));
    let mut bad = full;
    bad["edges"][0]["unblock"] = json!("whenever");
    assert!(spec.validate_input(bad).unwrap_err().contains("unblock"));
    assert!(spec.validate_input(json!({ "edges": [] })).is_err());
}

const WRITES_ON: DispatchFlags = DispatchFlags {
    writes_disabled: false,
    initialized: true,
    project_writes: true,
    records: false,
};

fn listed_with(identity: &SessionIdentity, flags: &DispatchFlags) -> Vec<String> {
    let line = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }).to_string();
    reply_of(dispatch(&line, identity, flags))["result"]["tools"]
        .as_array()
        .expect("a tool list")
        .iter()
        .map(|tool| tool["name"].as_str().expect("a name").to_string())
        .collect()
}

#[test]
fn project_write_tools_are_listed_only_to_a_step_while_project_writes_are_on() {
    let both = ["document_write".to_string(), "queue_push".to_string()];
    for name in &both {
        assert!(listed_with(&step(Scope::Task), &WRITES_ON).contains(name));
        assert!(!listed_with(&step(Scope::Task), &READY).contains(name));
        assert!(!listed_with(&chat(), &WRITES_ON).contains(name));
        assert!(!listed_with(&chat(), &READY).contains(name));
    }
}

#[test]
fn project_write_tools_are_refused_when_called_while_hidden() {
    let document = json!({ "path": "a.md", "text": "x" });
    let line = call_line(5, "document_write", document);
    let text = tool_error_text(dispatch(&line, &chat(), &WRITES_ON));
    assert_eq!(text, "document_write is for workflow steps");
    let text = tool_error_text(dispatch(&line, &step(Scope::Task), &READY));
    assert!(text.contains("project writes are off"), "{text}");
    let line = call_line(6, "queue_push", json!({ "queue": "q" }));
    let text = tool_error_text(dispatch(&line, &step(Scope::Task), &READY));
    assert!(text.contains("project writes are off"), "{text}");
    assert!(matches!(
        dispatch(&line, &step(Scope::Task), &WRITES_ON),
        Dispatch::Call { tool, .. } if tool.name == "queue_push"
    ));
}

#[test]
fn record_tools_are_listed_only_to_a_step_while_records_are_on() {
    let on = DispatchFlags {
        records: true,
        ..READY
    };
    for name in ["record_append", "record_read"] {
        assert!(
            listed_with(&step(Scope::Task), &on)
                .iter()
                .any(|n| n == name)
        );
        assert!(
            !listed_with(&step(Scope::Task), &READY)
                .iter()
                .any(|n| n == name)
        );
        assert!(!listed_with(&chat(), &on).iter().any(|n| n == name));
    }
    let line = call_line(7, "record_read", json!({ "name": "log" }));
    let text = tool_error_text(dispatch(&line, &step(Scope::Task), &READY));
    assert!(text.contains("records are off"), "{text}");
}

#[test]
fn tool_content_reply_carries_image_and_text_items_in_order() {
    let line = tool_content_reply(
        &json!(9),
        vec![
            image_content("QUJD", "image/png"),
            text_content("{\"w\":1}"),
        ],
    );
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        reply,
        json!({
            "jsonrpc": "2.0",
            "id": 9,
            "result": {
                "isError": false,
                "content": [
                    { "type": "image", "data": "QUJD", "mimeType": "image/png" },
                    { "type": "text", "text": "{\"w\":1}" },
                ],
            },
        })
    );
}

/// A catalog of one tool, standing for another server's.
static OTHER_TOOLS: [ToolSpec; 1] = [crate::tool::<GetContextInput>(
    "other_tool",
    "Another server's tool.",
    Callers::Any,
    false,
)];
static OTHER_CATALOG: Catalog = Catalog {
    server_name: "other",
    tools: &OTHER_TOOLS,
};

#[test]
fn dispatch_in_serves_only_the_given_catalog() {
    let initialize = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": LATEST_PROTOCOL_VERSION },
    })
    .to_string();
    let fresh = DispatchFlags::default();
    let reply = reply_of(dispatch_in(&OTHER_CATALOG, &initialize, &chat(), &fresh));
    assert_eq!(reply["result"]["serverInfo"]["name"], json!("other"));
    let reply = reply_of(dispatch(&initialize, &chat(), &fresh));
    assert_eq!(reply["result"]["serverInfo"]["name"], json!("bongos"));

    let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }).to_string();
    let names: Vec<Value> = reply_of(dispatch_in(&OTHER_CATALOG, &list, &chat(), &READY))["result"]
        ["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].clone())
        .collect();
    assert_eq!(names, vec![json!("other_tool")]);
    let text = tool_error_text(dispatch_in(
        &OTHER_CATALOG,
        &call_line(3, "get_context", json!({})),
        &chat(),
        &READY,
    ));
    assert!(text.contains("unknown tool `get_context`"), "{text}");
    match dispatch_in(
        &OTHER_CATALOG,
        &call_line(4, "other_tool", json!({})),
        &chat(),
        &READY,
    ) {
        Dispatch::Call { tool, .. } => assert_eq!(tool.name, "other_tool"),
        other => panic!("expected a call, got {other:?}"),
    }
    let text = tool_error_text(dispatch(
        &call_line(5, "other_tool", json!({})),
        &chat(),
        &READY,
    ));
    assert!(text.contains("unknown tool `other_tool`"), "{text}");
    assert_eq!(MCP_CATALOG.tools.len(), TOOLS.len());
}
