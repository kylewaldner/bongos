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
    let table: [(&str, Option<&str>); 10] = [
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
    ];
    for (name, field) in table {
        let spec = tool(name);
        let mut arguments = match name {
            "create_task" => json!({ "title": "t" }),
            "update_task_stage" => json!({ "stage": "plan" }),
            "add_note" => json!({ "title": "t", "body": "b" }),
            "annotate_diagram_node" => json!({ "diagram": "d", "node": "n", "text": "x" }),
            "report_outcome" => json!({ "kind": "none" }),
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
fn tools_are_ten_with_unique_names() {
    assert_eq!(TOOLS.len(), 10);
    let mut names: Vec<_> = TOOLS.iter().map(|tool| tool.name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), 10);
}

#[test]
fn only_report_outcome_is_for_steps() {
    for tool in &TOOLS {
        let expected = if tool.name == "report_outcome" {
            Callers::Step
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
    ];
    for tool in &TOOLS {
        assert_eq!(tool.write, writes.contains(&tool.name), "{}", tool.name);
    }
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
