use std::fs;

use serde_json::json;
use tempfile::TempDir;

use super::*;

fn project() -> TempDir {
    let dir = TempDir::new().expect("temp dir");
    fs::create_dir_all(dir.path().join("src")).expect("src dir");
    fs::write(
        dir.path().join("src/lib.rs"),
        "line one\nline two\nline three\nline four\nline five\n",
    )
    .expect("write file");
    dir
}

fn pr_files() -> PrFiles {
    PrFiles {
        pr: json!({ "owner": "o", "repo": "r", "number": 7 }),
        head: "abc123".to_string(),
        hunks: vec![HunkRef {
            path: "src/lib.rs".to_string(),
            side: "RIGHT".to_string(),
            new_start: 2,
            new_len: 3,
            extra: Extra::new(),
        }],
    }
}

fn draft_from(boxes: &str, edges: &str) -> Draft {
    let text = format!(
        r#"{{"schema":"bongos-diagram-draft/1","title":"Review","boxes":{boxes},"edges":{edges}}}"#
    );
    parse_draft(&text).expect("draft parses")
}

fn refused(draft: &Draft, root: &Path) -> Vec<DraftError> {
    validate(draft, root, Some(&pr_files()), 200).expect_err("draft is refused")
}

fn has(errors: &[DraftError], kind: DraftErrorKind, needle: &str) -> bool {
    errors
        .iter()
        .any(|error| error.kind == kind && error.message.contains(needle))
}

#[test]
fn valid_draft_becomes_a_diagram_with_snippets() {
    let dir = project();
    let draft = draft_from(
        r#"[
            {"id":"outer","title":"Outer","kind":"class"},
            {"id":"inner","title":"Inner","kind":"function","parent":"outer",
             "code":{"path":"src/lib.rs","start_line":2,"end_line":3,"symbol":"inner"},
             "hunks":[{"path":"src/lib.rs","new_start":2,"new_len":3}]},
            {"id":"other","title":"Other"}
        ]"#,
        r#"[{"from":"inner","to":"other","label":"calls","style":"call"},
            {"from":"other","to":"inner","style":"data"}]"#,
    );
    let diagram = validate(&draft, dir.path(), Some(&pr_files()), 200).expect("valid");

    let ids: Vec<&str> = diagram.nodes.iter().map(|node| node.id.as_str()).collect();
    assert_eq!(ids, ["outer", "inner", "other"]);
    assert_eq!(diagram.nodes[0].node_type, NodeType::Group);
    assert_eq!(diagram.nodes[0].label.as_deref(), Some("Outer"));
    assert_eq!(diagram.nodes[1].node_type, NodeType::Text);
    assert_eq!(diagram.nodes[1].text.as_deref(), Some("# Inner"));
    assert_eq!(diagram.nodes[1].title(), "Inner");

    let meta = diagram.nodes[1].bongos.as_ref().expect("meta");
    assert_eq!(meta.kind, Some(Kind::Function));
    assert_eq!(meta.parent.as_deref(), Some("outer"));
    let code = meta.code.as_ref().expect("code");
    assert_eq!(code.snippet(), ["line two", "line three"]);
    assert_eq!(code.state(), BindingState::Ok);
    assert_eq!(code.symbol.as_deref(), Some("inner"));
    let hunks = meta.hunks.as_ref().expect("hunks");
    assert_eq!(hunks.head, "abc123");
    assert_eq!(hunks.pr["number"], 7);
    assert_eq!(hunks.hunks()[0].side, "RIGHT");

    assert_eq!(diagram.edges.len(), 2);
    assert_eq!(diagram.edges[0].id, "e1");
    assert_eq!(diagram.edges[0].from_node, "inner");
    assert_eq!(diagram.edges[0].to_node, "other");
    assert_eq!(diagram.edges[0].label_text(), "calls");
    assert_eq!(diagram.edges[1].id, "e2");
    assert_eq!(
        diagram.edges[1]
            .bongos
            .as_ref()
            .and_then(|meta| meta.style.clone()),
        Some(EdgeStyle::Data)
    );

    let top = diagram.bongos.as_ref().expect("diagram meta");
    assert_eq!(top.kind, Some(DiagramKind::Review));
    assert_eq!(top.title.as_deref(), Some("Review"));
}

#[test]
fn malformed_json_is_one_error() {
    let errors = parse_draft("{ not json").expect_err("refused");
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].kind, DraftErrorKind::Malformed);
}

#[test]
fn wrong_schema_and_empty_title_are_refused() {
    let dir = project();
    let mut draft = draft_from("[]", "[]");
    draft.schema = "bongos-diagram-draft/2".to_string();
    draft.title = "  ".to_string();
    let errors = refused(&draft, dir.path());
    assert!(has(
        &errors,
        DraftErrorKind::Schema,
        "bongos-diagram-draft/2"
    ));
    assert!(has(&errors, DraftErrorKind::EmptyTitle, "empty"));
}

#[test]
fn duplicate_ids_are_refused_once_per_id() {
    let dir = project();
    let draft = draft_from(
        r#"[{"id":"a","title":"A"},{"id":"a","title":"A2"},{"id":"a","title":"A3"}]"#,
        "[]",
    );
    let errors = refused(&draft, dir.path());
    let duplicates: Vec<_> = errors
        .iter()
        .filter(|error| error.kind == DraftErrorKind::DuplicateId)
        .collect();
    assert_eq!(duplicates.len(), 1);
    assert!(duplicates[0].message.contains("`a`"));
}

#[test]
fn bad_id_characters_are_refused() {
    let dir = project();
    let long = "a".repeat(65);
    let draft = draft_from(
        &format!(
            r#"[{{"id":"Bad_Id","title":"A"}},{{"id":"","title":"B"}},{{"id":"{long}","title":"C"}}]"#
        ),
        "[]",
    );
    let errors = refused(&draft, dir.path());
    let bad = errors
        .iter()
        .filter(|error| error.kind == DraftErrorKind::InvalidId)
        .count();
    assert_eq!(bad, 3);
}

#[test]
fn dangling_edge_names_the_missing_box() {
    let dir = project();
    let draft = draft_from(
        r#"[{"id":"a","title":"A"}]"#,
        r#"[{"from":"a","to":"ghost","style":"call"}]"#,
    );
    let errors = refused(&draft, dir.path());
    assert!(has(&errors, DraftErrorKind::DanglingEdge, "ghost"));
}

#[test]
fn unknown_edge_style_is_refused() {
    let dir = project();
    let draft = draft_from(
        r#"[{"id":"a","title":"A"}]"#,
        r#"[{"from":"a","to":"a","style":"teleport"}]"#,
    );
    let errors = refused(&draft, dir.path());
    assert!(has(&errors, DraftErrorKind::UnknownStyle, "teleport"));
}

#[test]
fn unknown_parent_is_refused() {
    let dir = project();
    let draft = draft_from(r#"[{"id":"a","title":"A","parent":"nope"}]"#, "[]");
    let errors = refused(&draft, dir.path());
    assert!(has(&errors, DraftErrorKind::UnknownParent, "nope"));
}

#[test]
fn parent_cycle_is_reported_once_with_its_members() {
    let dir = project();
    let draft = draft_from(
        r#"[{"id":"a","title":"A","parent":"b"},{"id":"b","title":"B","parent":"a"}]"#,
        "[]",
    );
    let errors = refused(&draft, dir.path());
    let cycles: Vec<_> = errors
        .iter()
        .filter(|error| error.kind == DraftErrorKind::ParentCycle)
        .collect();
    assert_eq!(cycles.len(), 1);
    assert!(cycles[0].message.contains('a') && cycles[0].message.contains('b'));
}

#[test]
fn nesting_of_four_is_allowed_and_five_is_refused() {
    let dir = project();
    let four = draft_from(
        r#"[{"id":"a","title":"A"},{"id":"b","title":"B","parent":"a"},
            {"id":"c","title":"C","parent":"b"},{"id":"d","title":"D","parent":"c"}]"#,
        "[]",
    );
    assert!(validate(&four, dir.path(), None, 200).is_ok());

    let five = draft_from(
        r#"[{"id":"a","title":"A"},{"id":"b","title":"B","parent":"a"},
            {"id":"c","title":"C","parent":"b"},{"id":"d","title":"D","parent":"c"},
            {"id":"e","title":"E","parent":"d"}]"#,
        "[]",
    );
    let errors = refused(&five, dir.path());
    assert!(has(&errors, DraftErrorKind::TooDeep, "5 deep"));
}

#[test]
fn too_many_boxes_is_refused_with_count_and_limit() {
    let dir = project();
    let draft = draft_from(
        r#"[{"id":"a","title":"A"},{"id":"b","title":"B"},{"id":"c","title":"C"}]"#,
        "[]",
    );
    let errors = validate(&draft, dir.path(), None, 2).expect_err("refused");
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].kind, DraftErrorKind::TooManyBoxes);
    assert!(errors[0].message.contains('3') && errors[0].message.contains('2'));
}

fn code_box(path: &str, start: u32, end: u32) -> Draft {
    let path = serde_json::to_string(path).expect("path");
    draft_from(
        &format!(
            r#"[{{"id":"a","title":"A","code":{{"path":{path},"start_line":{start},"end_line":{end}}}}}]"#
        ),
        "[]",
    )
}

#[test]
fn path_with_parent_component_is_refused() {
    let dir = project();
    let errors = refused(&code_box("src/../src/lib.rs", 1, 1), dir.path());
    assert!(has(&errors, DraftErrorKind::BadPath, ".."));
}

#[test]
fn absolute_and_windows_paths_are_refused() {
    let dir = project();
    for path in ["/etc/passwd", "\\windows\\system", "C:\\x", "C:/x", ""] {
        let errors = refused(&code_box(path, 1, 1), dir.path());
        assert!(
            errors
                .iter()
                .any(|error| error.kind == DraftErrorKind::BadPath),
            "{path:?} should be a bad path"
        );
    }
}

#[test]
fn missing_file_is_refused() {
    let dir = project();
    let errors = refused(&code_box("src/missing.rs", 1, 1), dir.path());
    assert!(has(&errors, DraftErrorKind::UnreadableFile, "missing.rs"));
}

#[test]
fn binary_file_is_refused() {
    let dir = project();
    fs::write(dir.path().join("blob.bin"), [0xff_u8, 0xfe, 0x00]).expect("write");
    let errors = refused(&code_box("blob.bin", 1, 1), dir.path());
    assert!(has(
        &errors,
        DraftErrorKind::UnreadableFile,
        "not readable text"
    ));
}

#[test]
fn range_past_the_end_of_file_is_refused() {
    let dir = project();
    let errors = refused(&code_box("src/lib.rs", 4, 9), dir.path());
    assert!(has(&errors, DraftErrorKind::BadRange, "past the end"));
    assert!(has(&errors, DraftErrorKind::BadRange, "5 lines"));
}

#[test]
fn zero_start_and_reversed_ranges_are_refused() {
    let dir = project();
    assert!(has(
        &refused(&code_box("src/lib.rs", 0, 2), dir.path()),
        DraftErrorKind::BadRange,
        "start"
    ));
    assert!(has(
        &refused(&code_box("src/lib.rs", 3, 2), dir.path()),
        DraftErrorKind::BadRange,
        "start"
    ));
}

#[test]
fn last_line_of_file_can_be_bound() {
    let dir = project();
    let diagram = validate(&code_box("src/lib.rs", 5, 5), dir.path(), None, 200).expect("valid");
    let code = diagram.nodes[0]
        .bongos
        .as_ref()
        .and_then(|meta| meta.code.as_ref());
    assert_eq!(code.expect("code").snippet(), ["line five"]);
}

#[test]
fn unknown_hunk_is_refused_naming_it() {
    let dir = project();
    let draft = draft_from(
        r#"[{"id":"a","title":"A","hunks":[
            {"path":"src/lib.rs","new_start":2,"new_len":3},
            {"path":"src/lib.rs","new_start":9,"new_len":1},
            {"path":"src/lib.rs","side":"LEFT","new_start":2,"new_len":3}]}]"#,
        "[]",
    );
    let errors = refused(&draft, dir.path());
    let unknown: Vec<_> = errors
        .iter()
        .filter(|error| error.kind == DraftErrorKind::UnknownHunk)
        .collect();
    assert_eq!(unknown.len(), 2);
    assert!(unknown[0].message.contains("src/lib.rs 9+1"));
}

#[test]
fn hunk_without_a_pull_request_is_refused() {
    let dir = project();
    let draft = draft_from(
        r#"[{"id":"a","title":"A","hunks":[{"path":"src/lib.rs","new_start":2,"new_len":3}]}]"#,
        "[]",
    );
    let errors = validate(&draft, dir.path(), None, 200).expect_err("refused");
    assert!(has(&errors, DraftErrorKind::UnknownHunk, "no pull request"));
}

#[test]
fn refusal_lists_every_error_at_once() {
    let dir = project();
    let draft = parse_draft(
        r#"{"schema":"wrong","title":"","boxes":[
            {"id":"A!","title":"A"},
            {"id":"b","title":"B","parent":"c"},
            {"id":"c","title":"C","parent":"b"},
            {"id":"b","title":"B again"},
            {"id":"d","title":"D","code":{"path":"../x","start_line":1,"end_line":1}},
            {"id":"e","title":"E","code":{"path":"src/lib.rs","start_line":1,"end_line":99}},
            {"id":"f","title":"F","hunks":[{"path":"nope","new_start":1,"new_len":1}]}],
          "edges":[{"from":"b","to":"ghost","style":"warp"}]}"#,
    )
    .expect("parses");
    let errors = refused(&draft, dir.path());
    for kind in [
        DraftErrorKind::Schema,
        DraftErrorKind::EmptyTitle,
        DraftErrorKind::InvalidId,
        DraftErrorKind::DuplicateId,
        DraftErrorKind::ParentCycle,
        DraftErrorKind::BadPath,
        DraftErrorKind::BadRange,
        DraftErrorKind::UnknownHunk,
        DraftErrorKind::DanglingEdge,
        DraftErrorKind::UnknownStyle,
    ] {
        assert!(
            errors.iter().any(|error| error.kind == kind),
            "missing {kind:?} in {errors:?}"
        );
    }
}

#[test]
fn error_display_names_the_box() {
    let error = DraftError::new(Some("a"), DraftErrorKind::BadRange, "oops".to_string());
    assert_eq!(error.to_string(), "box `a`: oops");
}

#[cfg(unix)]
#[test]
fn symlink_escaping_the_root_is_refused() {
    let dir = project();
    let outside = TempDir::new().expect("outside dir");
    fs::write(outside.path().join("secret.txt"), "secret\n").expect("write");
    std::os::unix::fs::symlink(
        outside.path().join("secret.txt"),
        dir.path().join("link.txt"),
    )
    .expect("symlink");
    let errors = refused(&code_box("link.txt", 1, 1), dir.path());
    assert!(has(
        &errors,
        DraftErrorKind::UnreadableFile,
        "outside the project root"
    ));
}
