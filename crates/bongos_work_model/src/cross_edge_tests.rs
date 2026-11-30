//! Cross-task dependency keys (`depends_on`, `not_a_dependency`) kept in a file's `extra`.

use crate::{CrossEdge, EdgeScope, TaskFile, UnblockPoint, parse_task, serialize_task};

const WITH_EDGES: &str = r#"
schema = 1
id = "0196f1c2-aaaa-7bbb-8ccc-ddddeeeeffff"
goal = "Ship it"
kind = "pr-ship"
status = "open"
created = 2026-11-08T10:00:00Z
not_a_dependency = ["0196f1c2-5555-7000-8000-000000000005"]
future_key = "kept"
depends_on = [
    { id = "0196f1c2-1111-7000-8000-000000000001", unblock = "review" },
    { id = "0196f1c2-2222-7000-8000-000000000002" },
    { id = "0196f1c2-3333-7000-8000-000000000003", unblock = "implemented", note = "why" },
]

[[todos]]
name = "implement"
state = "open"
not_a_dependency = ["0196f1c2-4444-7000-8000-000000000004"]
"#;

const WITHOUT_EDGES: &str = r#"schema = 1
id = "0196f1c2-aaaa-7bbb-8ccc-ddddeeeeffff"
goal = "Ship it"
kind = "pr-ship"
status = "open"
created = 2026-11-08T10:00:00Z
default_visibility = "shared"
future_key = "kept"

[[todos]]
name = "implement"
state = "open"
"#;

fn edge(id: &str, unblock: UnblockPoint) -> CrossEdge {
    CrossEdge {
        id: id.to_string(),
        unblock,
        extra: toml::Table::new(),
    }
}

fn assert_values(file: &TaskFile) {
    let edges = file.depends_on();
    assert_eq!(edges.len(), 3);
    assert_eq!(edges[0].id, "0196f1c2-1111-7000-8000-000000000001");
    assert_eq!(edges[0].unblock, UnblockPoint::Review);
    assert_eq!(
        edges[1].unblock,
        UnblockPoint::Merged,
        "absent unblock is merged"
    );
    assert_eq!(edges[2].unblock, UnblockPoint::Implemented);
    assert_eq!(
        edges[2].extra.get("note").and_then(|v| v.as_str()),
        Some("why")
    );
    assert_eq!(
        file.not_a_dependency(),
        vec!["0196f1c2-5555-7000-8000-000000000005".to_string()]
    );
    assert_eq!(
        file.todos[0].not_a_dependency(),
        vec!["0196f1c2-4444-7000-8000-000000000004".to_string()]
    );
    assert_eq!(
        file.extra.get("future_key").and_then(|v| v.as_str()),
        Some("kept")
    );
}

#[test]
fn cross_edges_round_trip_through_parse_and_write() {
    let file = parse_task(WITH_EDGES).unwrap();
    assert_values(&file);
    let written = serialize_task(&file).unwrap();
    let again = parse_task(&written).unwrap();
    assert_eq!(again, file);
    assert_values(&again);
}

#[test]
fn a_file_without_the_keys_is_byte_identical_and_reads_empty() {
    let file = parse_task(WITHOUT_EDGES).unwrap();
    assert!(file.depends_on().is_empty());
    assert!(file.not_a_dependency().is_empty());
    assert!(file.todos[0].not_a_dependency().is_empty());
    assert_eq!(serialize_task(&file).unwrap(), WITHOUT_EDGES);
}

#[test]
fn setting_an_empty_list_removes_the_key() {
    let mut file = parse_task(WITH_EDGES).unwrap();
    file.set_depends_on(&[]);
    file.set_not_a_dependency(&[]);
    file.todos[0].set_not_a_dependency(&[]);
    assert!(!file.extra.contains_key("depends_on"));
    assert!(!file.extra.contains_key("not_a_dependency"));
    assert!(!file.todos[0].extra.contains_key("not_a_dependency"));
    assert_eq!(
        file.extra.get("future_key").and_then(|v| v.as_str()),
        Some("kept")
    );
}

#[test]
fn setters_write_the_typed_form() {
    let mut file = parse_task(WITHOUT_EDGES).unwrap();
    let edges = [
        edge("a", UnblockPoint::Review),
        edge("b", UnblockPoint::Merged),
    ];
    file.set_depends_on(&edges);
    file.set_not_a_dependency(&["c".to_string()]);
    file.todos[0].set_not_a_dependency(&["d".to_string()]);

    let written = serialize_task(&file).unwrap();
    let again = parse_task(&written).unwrap();
    assert_eq!(again.depends_on(), edges);
    assert_eq!(again.not_a_dependency(), vec!["c".to_string()]);
    assert_eq!(again.todos[0].not_a_dependency(), vec!["d".to_string()]);
    let raw = again.extra.get("depends_on").unwrap().as_array().unwrap();
    assert_eq!(raw[0].get("id").and_then(|v| v.as_str()), Some("a"));
    assert_eq!(
        raw[0].get("unblock").and_then(|v| v.as_str()),
        Some("review")
    );
}

#[test]
fn malformed_entries_are_skipped_on_read_and_kept_until_a_setter_runs() {
    let text = WITHOUT_EDGES.replace(
        "future_key",
        "depends_on = [{ id = 5 }, \"x\", { id = \"ok\" }]\nnot_a_dependency = [\"t\", 7]\nfuture_key",
    );
    let mut file = parse_task(&text).unwrap();
    assert_eq!(file.depends_on(), vec![edge("ok", UnblockPoint::Merged)]);
    assert_eq!(file.not_a_dependency(), vec!["t".to_string()]);

    // Reading and writing the file back leaves the raw keys alone.
    let again = parse_task(&serialize_task(&file).unwrap()).unwrap();
    assert_eq!(
        again
            .extra
            .get("depends_on")
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        again
            .extra
            .get("not_a_dependency")
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // A setter replaces the whole key: the unreadable entries are gone.
    file.set_depends_on(&file.depends_on());
    assert_eq!(
        file.extra
            .get("depends_on")
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn edge_scope_defaults_to_siblings() {
    assert_eq!(EdgeScope::default(), EdgeScope::Siblings);
}
