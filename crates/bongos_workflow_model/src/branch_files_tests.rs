use crate::branch_files::{BranchRole, FileEntry, roles, size_text};
use crate::definition::parse;
use crate::record::{Event, NodeKey, replay};
use crate::validate::{Severity, ValidationContext, validate};

const VALID: &str = include_str!("../test-fixtures/valid.toml");

fn line_of(text: &str, needle: &str) -> usize {
    text.lines()
        .position(|line| line.contains(needle))
        .map(|index| index + 1)
        .unwrap_or_else(|| panic!("`{needle}` is not in the text"))
}

fn with_files(files: &str) -> String {
    VALID.replacen(
        "[nodes.implement_item]\nkind = \"agent\"\n",
        &format!("[nodes.implement_item]\nkind = \"agent\"\n{files}\n"),
        1,
    )
}

const FILES_TEXT: &str = "files = [\n  { name = \"notes\", path = \"out/notes.md\", optional = true, max_bytes = 4096, color = 1, extra = 2 },\n  { name = \"plan\", path = \"out/plan.md\" },\n]";

#[test]
fn a_node_with_files_parses_in_order_with_lines_and_unknown_keys() {
    let text = with_files(FILES_TEXT);
    let definition = parse(&text).unwrap();
    let node = definition.node("implement_item").unwrap();
    assert_eq!(node.files.len(), 2);
    let notes = &node.files[0];
    assert_eq!(notes.name, "notes");
    assert_eq!(notes.path, "out/notes.md");
    assert!(notes.optional);
    assert_eq!(notes.max_bytes, Some(4096));
    assert_eq!(notes.limit(), 4096);
    assert_eq!(notes.line, line_of(&text, "name = \"notes\""));
    assert_eq!(notes.unknown, ["color", "extra"]);
    let plan = &node.files[1];
    assert_eq!(plan.name, "plan");
    assert!(!plan.optional);
    assert_eq!(plan.limit(), crate::branch_files::FILE_BYTES_DEFAULT);
    assert_eq!(plan.line, line_of(&text, "name = \"plan\""));
    assert!(plan.unknown.is_empty());
    assert_eq!(node.files_line, Some(line_of(&text, "files = [")));
    assert!(definition.unknown_keys.is_empty());
}

#[test]
fn a_files_value_of_the_wrong_shape_still_loads() {
    for value in ["files = 3", "files = \"x\"", "files = { a = 1 }"] {
        let definition = parse(&with_files(value)).unwrap();
        let node = definition.node("implement_item").unwrap();
        assert!(node.files.is_empty(), "{value}");
        assert!(node.files_line.is_some(), "{value}");
    }
    let wrong = parse(&with_files("files = [3, { name = 4, optional = \"x\" }]")).unwrap();
    let files = &wrong.node("implement_item").unwrap().files;
    assert_eq!(files.len(), 2);
    assert!(files.iter().all(|file| file.name.is_empty()));
}

#[test]
fn the_gate_refuses_files_at_their_line_when_off() {
    let text = with_files(FILES_TEXT);
    let definition = parse(&text).unwrap();
    assert!(ValidationContext::default().branch_files);
    let off = ValidationContext {
        branch_files: false,
        ..ValidationContext::default()
    };
    let found = validate(&definition, &off);
    let want = line_of(&text, "files = [");
    assert!(
        found.iter().any(|d| d.severity == Severity::Error
            && d.line == want
            && d.node.as_deref() == Some("implement_item")
            && d.message == "files is not turned on (workflows.branch_files)"),
        "{found:?}"
    );
    let on = ValidationContext {
        branch_files: true,
        ..ValidationContext::default()
    };
    assert!(
        validate(&definition, &on)
            .iter()
            .all(|d| !d.message.contains("branch_files"))
    );
}

#[test]
fn a_definition_without_files_has_no_gate_diagnostic() {
    let definition = parse(VALID).unwrap();
    assert!(definition.nodes.iter().all(|node| node.files.is_empty()));
    let off = ValidationContext {
        branch_files: false,
        ..ValidationContext::default()
    };
    let on = ValidationContext::default();
    assert_eq!(validate(&definition, &off), validate(&definition, &on));
}

fn node(name: &str, routes: &str) -> String {
    format!(
        "[nodes.{name}]\nkind = \"agent\"\nprompt = \"{name}.md\"\noutput = {{ x = {{ type = \"text\" }} }}\nroutes = [{routes}]\n"
    )
}

fn joined(name: &str) -> String {
    format!(
        "[nodes.{name}]\nkind = \"program\"\nscript = \"s.py\"\nlanguage = \"python\"\njoin = {{ wait = \"all\" }}\noutput = {{ x = {{ type = \"text\" }} }}\nroutes = [{{ to = \"done\" }}]\n"
    )
}

fn definition(nodes: &[String]) -> crate::definition::Definition {
    let text = format!(
        "schema = 1\nname = \"t\"\nstart = \"plan\"\n\n{}\n[ends.done]\nkind = \"success\"\n",
        nodes.join("\n")
    );
    parse(&text).unwrap()
}

#[test]
fn roles_for_an_item_fan() {
    let found = roles(&parse(VALID).unwrap());
    assert_eq!(
        found.get("implement_item"),
        Some(&BranchRole::Item {
            fan: "plan".to_string()
        })
    );
    assert_eq!(found.len(), 1, "{found:?}");
}

#[test]
fn roles_for_a_list_fan_and_beside() {
    let list = definition(&[
        node("plan", "{ to = [\"a\", \"b\"] }"),
        node("a", "{ to = \"a2\" }"),
        node("a2", "{ to = \"j\" }"),
        node("b", "{ to = \"j\" }"),
        joined("j"),
    ]);
    let found = roles(&list);
    let once = |fan: &str| BranchRole::Once {
        fan: fan.to_string(),
    };
    assert_eq!(found.get("a"), Some(&once("plan")));
    assert_eq!(found.get("a2"), Some(&once("plan")));
    assert_eq!(found.get("b"), Some(&once("plan")));
    assert!(!found.contains_key("j"));

    let beside = definition(&[
        node(
            "plan",
            "{ fan_out = { over = \"x\", to = \"item\", spread = true, beside = [\"side\"] } }",
        ),
        node("item", "{ to = \"j\" }"),
        node("side", "{ to = \"j\" }"),
        joined("j"),
    ]);
    let found = roles(&beside);
    assert_eq!(
        found.get("item"),
        Some(&BranchRole::Item {
            fan: "plan".to_string()
        })
    );
    assert_eq!(found.get("side"), Some(&once("plan")));
}

#[test]
fn a_node_reached_by_two_fans_has_no_role() {
    let both = definition(&[
        node(
            "plan",
            "{ fan_out = { over = \"x\", to = \"one\" } }, { fan_out = { over = \"y\", to = \"two\" } }",
        ),
        node("one", "{ to = \"shared\" }"),
        node("two", "{ to = \"shared\" }"),
        node("shared", "{ to = \"j\" }"),
        joined("j"),
    ]);
    let found = roles(&both);
    assert!(!found.contains_key("shared"), "{found:?}");
    assert!(found.contains_key("one") && found.contains_key("two"));
}

#[test]
fn size_text_cases() {
    assert_eq!(size_text(0), "0 bytes");
    assert_eq!(size_text(1023), "1023 bytes");
    assert_eq!(size_text(1024), "1.0 KiB");
    assert_eq!(size_text(1536), "1.5 KiB");
    assert_eq!(size_text(1_048_576), "1.0 MiB");
    assert_eq!(size_text(1_363_149), "1.3 MiB");
}

fn landed() -> Event {
    Event::FilesLanded {
        key: NodeKey::new("implement_item", 1),
        try_number: 1,
        round: 1,
        files: vec![FileEntry {
            name: "notes".to_string(),
            path: "out/notes.md".to_string(),
            bytes: 12,
            missing: false,
            sha256: "ab".to_string(),
            branch: Some(2),
        }],
    }
}

#[test]
fn files_landed_round_trips_and_only_adds_its_record_to_the_state() {
    let event = landed();
    let line = serde_json::to_string(&event).unwrap();
    assert_eq!(serde_json::from_str::<Event>(&line).unwrap(), event);

    let base = [Event::Created, Event::Queued];
    let mut with = base.to_vec();
    with.push(event.clone());
    let mut replayed = replay(&with);
    assert_eq!(replayed.files_landed.len(), 1);
    assert_eq!(replayed.files_landed[0].files[0].branch, Some(2));
    replayed.files_landed.clear();
    assert_eq!(replay(&base), replayed);
    with.push(Event::Cancelled);
    with.push(event);
    let ended = replay(&with);
    assert_eq!(ended.ignored_after_end, 0);
    assert_eq!(ended.files_landed.len(), 2);
}
