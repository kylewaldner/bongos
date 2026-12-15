use serde_json::json;

use crate::{Draft, PathSegment, Problem, ProblemKind, RenderError, SettingPath, Staged, problems};

const HAND_WRITTEN: &str = r#"// my settings
{
  // the font
  "buffer_font_size": 15,
  "zeta_unknown_key": [1, 2,],
  "theme": "One Dark", // trailing comment
  "vim_mode": false,
}
"#;

fn keys(keys: &[&str]) -> SettingPath {
    SettingPath::keys(keys)
}

#[test]
fn set_keeps_everything_else_byte_for_byte() {
    let mut draft = Draft::new(HAND_WRITTEN.to_string());
    draft.stage(keys(&["theme"]), Staged::Set(json!("Ayu Light")));
    let expected = r#"// my settings
{
  // the font
  "buffer_font_size": 15,
  "zeta_unknown_key": [1, 2,],
  "theme": "Ayu Light", // trailing comment
  "vim_mode": false,
}
"#;
    assert_eq!(draft.render(), Ok(expected.to_string()));
}

#[test]
fn set_adds_a_missing_key_without_touching_the_others() {
    let mut draft = Draft::new(HAND_WRITTEN.to_string());
    draft.stage(keys(&["tab_size"]), Staged::Set(json!(4)));
    let rendered = draft.render().unwrap();
    let rendered_value: serde_json::Value = serde_json_lenient::from_str(&rendered).unwrap();
    assert_eq!(rendered_value["tab_size"], json!(4));
    assert_eq!(
        rendered.replace("\"tab_size\": 4,\n  ", ""),
        HAND_WRITTEN,
        "only the new key is added: {rendered}"
    );
}

#[test]
fn empty_draft_renders_the_base_unchanged() {
    for base in [HAND_WRITTEN, "{ broken", "", "   \n", "// only a comment\n"] {
        let draft = Draft::new(base.to_string());
        assert_eq!(draft.render(), Ok(base.to_string()));
    }
}

#[test]
fn draft_emptied_by_unstage_renders_a_broken_base_unchanged() {
    let mut draft = Draft::new("{ broken".to_string());
    draft.stage(keys(&["theme"]), Staged::Set(json!("Ayu Light")));
    draft.unstage(&keys(&["theme"]));
    assert_eq!(draft.render(), Ok("{ broken".to_string()));
}

#[test]
fn remove_deletes_only_that_key() {
    let mut draft = Draft::new(HAND_WRITTEN.to_string());
    draft.stage(keys(&["buffer_font_size"]), Staged::Remove);
    let expected = r#"// my settings
{
  // the font
  "zeta_unknown_key": [1, 2,],
  "theme": "One Dark", // trailing comment
  "vim_mode": false,
}
"#;
    assert_eq!(draft.render(), Ok(expected.to_string()));
}

#[test]
fn remove_of_a_missing_key_is_dropped() {
    let mut draft = Draft::new(HAND_WRITTEN.to_string());
    draft.stage(keys(&["tab_size"]), Staged::Remove);
    assert!(draft.staged.is_empty());
    assert_eq!(draft.render(), Ok(HAND_WRITTEN.to_string()));
}

#[test]
fn dotted_key_is_one_segment() {
    let base = r#"{
  "languages": {
    "a.b": { "tab_size": 2 },
    "a": { "b": { "tab_size": 8 } }
  }
}"#;
    let mut draft = Draft::new(base.to_string());
    draft.stage(
        keys(&["languages", "a.b", "tab_size"]),
        Staged::Set(json!(4)),
    );
    let expected = r#"{
  "languages": {
    "a.b": { "tab_size": 4 },
    "a": { "b": { "tab_size": 8 } }
  }
}"#;
    assert_eq!(draft.render(), Ok(expected.to_string()));
}

#[test]
fn nested_path_set_and_effective() {
    let base = r#"{
  "languages": {
    "a": { "b": { "tab_size": 8 } }
  }
}"#;
    let path = keys(&["languages", "a", "b", "tab_size"]);
    let mut draft = Draft::new(base.to_string());
    assert_eq!(draft.effective(&path, Some(&json!(2))), Some(json!(8)));
    draft.stage(path.clone(), Staged::Set(json!(3)));
    assert_eq!(draft.effective(&path, Some(&json!(2))), Some(json!(3)));
    let expected = r#"{
  "languages": {
    "a": { "b": { "tab_size": 3 } }
  }
}"#;
    assert_eq!(draft.render(), Ok(expected.to_string()));
    draft.stage(path.clone(), Staged::Remove);
    assert_eq!(draft.effective(&path, Some(&json!(2))), Some(json!(2)));
    assert_eq!(draft.effective(&keys(&["absent"]), None), None);
}

#[test]
fn value_equal_to_the_file_is_dropped() {
    let mut draft = Draft::new(HAND_WRITTEN.to_string());
    draft.stage(keys(&["theme"]), Staged::Set(json!("Ayu Light")));
    assert_eq!(draft.staged.len(), 1);
    draft.stage(keys(&["theme"]), Staged::Set(json!("One Dark")));
    assert!(draft.staged.is_empty());
    assert_eq!(draft.render(), Ok(HAND_WRITTEN.to_string()));
}

#[test]
fn broken_base_refuses_to_render() {
    let mut draft = Draft::new("{ \"theme\": ".to_string());
    draft.stage(keys(&["theme"]), Staged::Set(json!("Ayu Light")));
    assert_eq!(draft.staged.len(), 1);
    assert_eq!(draft.render(), Err(RenderError::UnparseableBase));
}

#[test]
fn duplicated_key_refuses_to_render() {
    let mut draft = Draft::new("{ \"theme\": \"a\", \"theme\": \"b\" }".to_string());
    draft.stage(keys(&["theme"]), Staged::Set(json!("c")));
    assert_eq!(
        draft.render(),
        Err(RenderError::DuplicatedKey(keys(&["theme"])))
    );
}

#[test]
fn set_under_a_value_that_is_not_an_object_refuses_to_render() {
    let mut draft = Draft::new(r#"{ "a": 5 }"#.to_string());
    draft.stage(keys(&["a", "b"]), Staged::Set(json!(1)));
    assert_eq!(
        draft.render(),
        Err(RenderError::NotAnObject(keys(&["a", "b"])))
    );
}

#[test]
fn list_item_path_refuses_to_render() {
    let mut draft = Draft::new("{}".to_string());
    let path = SettingPath(vec![PathSegment::Key("list".into()), PathSegment::Item]);
    draft.stage(path.clone(), Staged::Set(json!(1)));
    assert_eq!(draft.render(), Err(RenderError::UnsupportedSegment(path)));
}

#[test]
fn empty_base_renders_from_an_empty_object() {
    for base in ["", "  \n"] {
        let mut draft = Draft::new(base.to_string());
        draft.stage(keys(&["theme"]), Staged::Set(json!("Ayu Light")));
        let rendered = draft.render().unwrap();
        let value: serde_json::Value = serde_json_lenient::from_str(&rendered).unwrap();
        assert_eq!(value, json!({ "theme": "Ayu Light" }), "{rendered:?}");
    }
}

#[test]
fn list_index_shaped_key_after_the_first_refuses_to_render() {
    let base = r##"{"a": {"#0": 1, "keep": 2}}"##;
    let mut draft = Draft::new(base.to_string());
    let path = keys(&["a", "#0"]);
    draft.stage(path.clone(), Staged::Set(json!(5)));
    assert_eq!(draft.render(), Err(RenderError::UnsupportedSegment(path)));
}

fn assert_renders(base: &str, path: &[&str], value: serde_json::Value, expected: &str) {
    let mut draft = Draft::new(base.to_string());
    draft.stage(keys(path), Staged::Set(value));
    let rendered = draft.render().unwrap();
    assert_eq!(rendered, expected);
    serde_json_lenient::from_str::<serde_json::Value>(&rendered).unwrap();
}

#[test]
fn set_in_a_top_level_object_of_only_comments_keeps_every_comment() {
    assert_renders(
        "// header\n/* block */\n{\n  // inner\n}\n// footer\n",
        &["theme"],
        json!("x"),
        "// header\n/* block */\n{\n  // inner\n  \"theme\": \"x\"\n}\n// footer\n",
    );
}

#[test]
fn set_in_a_one_line_empty_object_keeps_its_block_comment() {
    assert_renders(
        "{ /* keep me */ }",
        &["theme"],
        json!("x"),
        "{ /* keep me */\n  \"theme\": \"x\"\n}",
    );
}

#[test]
fn set_in_a_nested_empty_object_keeps_its_comment() {
    assert_renders(
        "{\n  \"a\": { /* keep */ }\n}",
        &["a", "x", "y"],
        json!(1),
        "{\n  \"a\": { /* keep */\n    \"x\": {\n      \"y\": 1\n    }\n  }\n}",
    );
}

#[test]
fn escaped_key_refuses_to_render() {
    // The key is `a` written as a unicode escape: backslash, `u0061`.
    let base = format!("{{ \"{}u0061\": {{ \"b\": 1 }} }}", '\\');
    let mut draft = Draft::new(base);
    let path = keys(&["a", "c"]);
    draft.stage(path.clone(), Staged::Set(json!(2)));
    assert_eq!(draft.render(), Err(RenderError::EscapedKey(path)));
}

#[test]
fn empty_base_drops_a_remove() {
    let mut draft = Draft::new(String::new());
    draft.stage(keys(&["theme"]), Staged::Remove);
    assert!(draft.staged.is_empty());
    assert_eq!(draft.render(), Ok(String::new()));
}

#[test]
fn rebase_keeps_staged_keys_and_counts_them() {
    let mut draft = Draft::new(HAND_WRITTEN.to_string());
    draft.stage(keys(&["theme"]), Staged::Set(json!("Ayu Light")));
    draft.stage(keys(&["vim_mode"]), Staged::Set(json!(true)));
    draft.stage(keys(&["buffer_font_size"]), Staged::Remove);
    let new_base = HAND_WRITTEN.replace("\"vim_mode\": false", "\"vim_mode\": true");
    assert_eq!(draft.rebase(new_base.clone()), 2);
    assert_eq!(draft.base, new_base);
    assert_eq!(
        draft.staged.keys().cloned().collect::<Vec<_>>(),
        vec![keys(&["buffer_font_size"]), keys(&["theme"])]
    );
    assert_eq!(draft.rebase("{}".to_string()), 1);
}

fn schema() -> serde_json::Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "vim_mode": { "type": "boolean" },
            "theme_mode": { "enum": ["light", "dark", "system"] },
            "cursor_shape": {
                "oneOf": [{ "const": "bar" }, { "const": "block" }]
            },
            "buffer_font_size": { "type": "number", "minimum": 6, "maximum": 100 },
            "languages": {
                "type": "object",
                "additionalProperties": {
                    "type": "object",
                    "properties": { "tab_size": { "type": "integer", "minimum": 1 } }
                }
            }
        }
    })
}

#[test]
fn problems_reports_an_unknown_key() {
    let base = "{\n  // hi\n  \"vim_mode\": true,\n  \"mystery\": [1, 2],\n}";
    assert_eq!(
        problems(base, &schema()),
        vec![Problem {
            path: keys(&["mystery"]),
            kind: ProblemKind::UnknownKey,
            raw: "[1,2]".to_string(),
        }]
    );
}

#[test]
fn problems_reports_a_wrong_type() {
    assert_eq!(
        problems(r#"{ "vim_mode": "yes" }"#, &schema()),
        vec![Problem {
            path: keys(&["vim_mode"]),
            kind: ProblemKind::WrongType,
            raw: "\"yes\"".to_string(),
        }]
    );
}

#[test]
fn problems_reports_a_bad_choice() {
    assert_eq!(
        problems(
            r#"{ "theme_mode": "dim", "cursor_shape": "underline" }"#,
            &schema()
        ),
        vec![
            Problem {
                path: keys(&["cursor_shape"]),
                kind: ProblemKind::NotAChoice,
                raw: "\"underline\"".to_string(),
            },
            Problem {
                path: keys(&["theme_mode"]),
                kind: ProblemKind::NotAChoice,
                raw: "\"dim\"".to_string(),
            },
        ]
    );
}

#[test]
fn problems_reports_an_out_of_range_number() {
    assert_eq!(
        problems(
            r#"{ "buffer_font_size": 500, "languages": { "a.b": { "tab_size": 0 } } }"#,
            &schema()
        ),
        vec![
            Problem {
                path: keys(&["buffer_font_size"]),
                kind: ProblemKind::OutOfRange,
                raw: "500".to_string(),
            },
            Problem {
                path: keys(&["languages", "a.b", "tab_size"]),
                kind: ProblemKind::OutOfRange,
                raw: "0".to_string(),
            },
        ]
    );
}

#[test]
fn problems_of_a_broken_or_clean_file_are_empty() {
    assert_eq!(problems("{ broken", &schema()), Vec::new());
    assert_eq!(problems(r#"{ "vim_mode": true }"#, &schema()), Vec::new());
}

#[test]
fn effective_in_reads_like_effective_over_the_file_parsed_once() {
    let base = r#"{ "a": { "b": 1, "c": 2 }, "d": true }"#;
    let mut draft = Draft::new(base.to_string());
    draft.stage(keys(&["a", "b"]), Staged::Set(json!(5)));
    draft.stage(keys(&["d"]), Staged::Remove);
    let parsed = draft.parsed_base();
    for path in [
        keys(&["a", "b"]),
        keys(&["a", "c"]),
        keys(&["d"]),
        keys(&["e"]),
    ] {
        for default in [None, Some(json!(9))] {
            assert_eq!(
                draft.effective_in(parsed.as_ref(), &path, default.as_ref()),
                draft.effective(&path, default.as_ref()),
                "{path}"
            );
        }
    }
    assert_eq!(Draft::new("{ not json".to_string()).parsed_base(), None);
}

const HAND_WRITTEN_WITH_BAD_VALUE: &str = r#"// my settings
{
  // the font
  "buffer_font_size": "huge", /* wrong type */
  "zeta_unknown_key": [1, 2,],
  "theme": "One Dark", // trailing comment
  "vim_mode": false,
}
"#;

#[test]
fn set_keeps_a_wrong_typed_value_and_everything_else_byte_for_byte() {
    let mut draft = Draft::new(HAND_WRITTEN_WITH_BAD_VALUE.to_string());
    draft.stage(keys(&["vim_mode"]), Staged::Set(json!(true)));
    assert_eq!(
        draft.render(),
        Ok(HAND_WRITTEN_WITH_BAD_VALUE.replace("\"vim_mode\": false", "\"vim_mode\": true"))
    );
}
