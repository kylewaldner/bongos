use super::*;

#[test]
fn args_use_stream_json_no_tools_and_no_persistence() {
    let args = claude_args("claude-haiku-5-5", "SYSTEM");
    let joined = args.join(" ");
    assert!(joined.starts_with(
        "-p --input-format stream-json --output-format stream-json --verbose --model claude-haiku-5-5"
    ));
    let tools = args.iter().position(|arg| arg == "--tools").unwrap();
    assert_eq!(args[tools + 1], "");
    assert!(args[tools + 2].starts_with("--"));
    assert!(args.contains(&"--no-session-persistence".to_string()));
    assert!(args.contains(&"--strict-mcp-config".to_string()));
    let system = args
        .iter()
        .position(|arg| arg == "--system-prompt")
        .unwrap();
    assert_eq!(args[system + 1], "SYSTEM");
}

#[test]
fn a_user_turn_is_one_line_carrying_its_id() {
    let line = user_turn_line(&turn_id(7), "two\nlines");
    assert!(!line.contains('\n'));
    let event: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(event["type"], "user");
    assert_eq!(event["uuid"], "00000000-0000-4000-8000-000000000007");
    assert_eq!(event["message"]["role"], "user");
    assert_eq!(event["message"]["content"], "two\nlines");
}

#[test]
fn garbage_and_other_events_are_not_results() {
    for line in [
        "",
        "not json",
        "{",
        "[1, 2]",
        "null",
        r#"{"type": "assistant", "message": {}}"#,
        r#"{"type": "system", "subtype": "init"}"#,
        r#"{"no_type": true}"#,
    ] {
        assert_eq!(parse_result_line(line), None, "{line:?}");
    }
}

#[test]
fn a_result_names_its_turns_and_cost() {
    let line = r#"{"type":"result","is_error":false,"result":"{}","total_cost_usd":0.25,"user_message_uuid":"a","user_message_uuids":["b","a"]}"#;
    let result = parse_result_line(line).unwrap();
    assert_eq!(result.turn_ids, vec!["b".to_string(), "a".to_string()]);
    assert_eq!(result.total_cost_usd, Some(0.25));
    assert_eq!(result.text.as_deref(), Some("{}"));
    assert!(result.answers("a") && result.answers("b"));
    assert!(!result.answers("c"));

    let unnamed = parse_result_line(r#"{"type":"result","is_error":true}"#).unwrap();
    assert!(unnamed.is_error);
    assert!(unnamed.answers("anything"));
}
