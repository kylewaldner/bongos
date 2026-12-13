use serde_json::json;

use crate::definition::OutputField;
use crate::result::{ExtractError, extract};
use crate::schema::{OutputSchema, format_errors, validate};

fn fields() -> Vec<OutputField> {
    let text = "schema = 1\nname = \"s\"\nstart = \"a\"\n[nodes.a]\nkind = \"agent\"\noutput = { verdict = { type = \"choice\", values = [\"approve\", \"changes\"] } }\n";
    crate::definition::parse(text).unwrap().nodes[0]
        .output
        .clone()
}

#[test]
fn structured_output_wins_over_the_text() {
    let structured = json!({ "verdict": "approve" });
    let text = "```json\n{\"verdict\": \"changes\"}\n```";
    assert_eq!(extract(Some(&structured), text), Ok(structured));
}

#[test]
fn a_fenced_block_after_prose_parses() {
    let text = "I looked at it and it is fine.\n\n```json\n{\"verdict\": \"approve\"}\n```\n";
    assert_eq!(extract(None, text), Ok(json!({ "verdict": "approve" })));
}

#[test]
fn the_last_json_block_is_taken() {
    let text = "```json\n{\"verdict\": \"changes\"}\n```\nno, wait\n```json\n{\"verdict\": \"approve\"}\n```";
    assert_eq!(extract(None, text), Ok(json!({ "verdict": "approve" })));
}

#[test]
fn an_untagged_block_counts_only_when_it_is_an_object() {
    let text = "```\n{\"verdict\": \"approve\"}\n```\n```\nnot json\n```\n```\n[1, 2]\n```";
    assert_eq!(extract(None, text), Ok(json!({ "verdict": "approve" })));
}

#[test]
fn prose_is_never_a_result() {
    assert_eq!(
        extract(None, "{\"verdict\": \"approve\"}"),
        Err(ExtractError::NoResult)
    );
    assert_eq!(
        extract(Some(&serde_json::Value::Null), "all done"),
        Err(ExtractError::NoResult)
    );
}

#[test]
fn a_broken_json_block_is_reported() {
    let result = extract(None, "```json\n{oops\n```");
    assert!(
        matches!(result, Err(ExtractError::NotJson(_))),
        "{result:?}"
    );
}

#[test]
fn an_invalid_value_is_rejected_naming_the_path_and_the_value() {
    let schema = OutputSchema::from_fields(&fields()).unwrap();
    let value = extract(None, "done\n```json\n{\"verdict\": \"maybe\"}\n```").unwrap();
    let errors = validate(&schema, &value).unwrap_err();
    assert_eq!(errors[0].path, "/verdict");
    assert_eq!(errors[0].value, Some(json!("maybe")));
    let text = format_errors(&errors);
    assert!(
        text.contains("/verdict") && text.contains("\"maybe\""),
        "{text}"
    );
}
