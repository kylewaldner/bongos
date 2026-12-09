use serde_json::json;
use tempfile::TempDir;

use super::*;
use bongos_diagram_model::NodeMeta;

struct Fixture {
    root: TempDir,
    task: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        std::fs::create_dir_all(root.path().join("src")).unwrap();
        let lines: Vec<String> = (1..=40).map(|n| format!("line {n}")).collect();
        std::fs::write(root.path().join("src/a.rs"), lines.join("\n")).unwrap();
        Self {
            root,
            task: TempDir::new().unwrap(),
        }
    }

    fn generation(&self) -> Generation {
        Generation {
            task_id: "t1".into(),
            task_dir: self.task.path().to_path_buf(),
            root: self.root.path().to_path_buf(),
            slug: "flow".into(),
            prompt: DEFAULT_PROMPT.into(),
            scope: "src/a.rs:1-40".into(),
        }
    }

    fn canvas(&self) -> PathBuf {
        disk::canvas_path(self.task.path(), "flow")
    }

    fn diagrams_dir(&self) -> PathBuf {
        disk::diagrams_dir(self.task.path())
    }
}

fn draft(boxes: &[(&str, &str, u32, u32)]) -> String {
    let boxes: Vec<_> = boxes
        .iter()
        .map(|(id, title, start, end)| {
            json!({"id": id, "title": title, "kind": "function",
                "code": {"path": "src/a.rs", "start_line": start, "end_line": end}})
        })
        .collect();
    let edges: Vec<_> = boxes
        .windows(2)
        .map(|pair| json!({"from": pair[0]["id"], "to": pair[1]["id"], "style": "async"}))
        .collect();
    json!({"schema": "bongos-diagram-draft/1", "title": "Flow", "boxes": boxes, "edges": edges})
        .to_string()
}

fn load(fixture: &Fixture) -> Diagram {
    disk::load(&fixture.canvas()).unwrap().unwrap()
}

fn meta_of<'a>(diagram: &'a Diagram, id: &str) -> Option<&'a NodeMeta> {
    diagram.nodes.iter().find(|n| n.id == id)?.bongos.as_ref()
}

#[test]
fn a_valid_draft_is_laid_out_written_and_remembers_its_origin() {
    let fixture = Fixture::new();
    let text = draft(&[("a", "A", 1, 5), ("b", "B", 10, 20)]);
    let diagram = complete(&fixture.generation(), "run-1", &text).unwrap();
    assert_eq!(diagram.nodes.len(), 2);
    let on_disk = load(&fixture);
    assert_eq!(on_disk, diagram);
    let (first, second) = (&on_disk.nodes[0], &on_disk.nodes[1]);
    assert_ne!((&first.x, &first.y), (&second.x, &second.y));
    assert_eq!(
        origin_of(&on_disk),
        Some((DEFAULT_PROMPT.to_string(), "src/a.rs:1-40".to_string()))
    );
    let generated = on_disk.bongos.unwrap().generated_from.unwrap();
    assert_eq!(generated.workflow.as_deref(), Some(WORKFLOW));
    assert_eq!(generated.run.as_deref(), Some("run-1"));
}

#[test]
fn an_unresolvable_binding_writes_nothing_and_says_why() {
    let fixture = Fixture::new();
    let text = draft(&[("a", "A", 1, 99)]);
    let reasons = complete(&fixture.generation(), "run-1", &text).unwrap_err();
    assert!(
        reasons.iter().any(|r| r.contains("past the end")),
        "{reasons:?}"
    );
    assert!(!fixture.diagrams_dir().exists());
    assert!(failure_text(&reasons).contains("past the end"));
}

#[test]
fn a_failed_generation_leaves_the_old_diagram_unchanged() {
    let fixture = Fixture::new();
    complete(&fixture.generation(), "run-1", &draft(&[("a", "A", 1, 5)])).unwrap();
    let before = std::fs::read(fixture.canvas()).unwrap();
    assert!(complete(&fixture.generation(), "run-2", &draft(&[("a", "A", 1, 99)])).is_err());
    assert!(complete(&fixture.generation(), "run-3", "{ nope").is_err());
    assert_eq!(std::fs::read(fixture.canvas()).unwrap(), before);
}

#[test]
fn a_malformed_draft_writes_nothing_and_says_why() {
    let fixture = Fixture::new();
    let reasons = complete(&fixture.generation(), "run-1", "{ not json").unwrap_err();
    assert!(
        reasons.iter().any(|r| r.contains("not valid")),
        "{reasons:?}"
    );
    assert!(!fixture.diagrams_dir().exists());
}

#[test]
fn regenerate_keeps_notes_of_matched_boxes_and_lists_the_rest() {
    let fixture = Fixture::new();
    let notes = fixture.task.path().join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    for name in ["a.md", "b.md"] {
        std::fs::write(notes.join(name), "my note").unwrap();
    }
    complete(
        &fixture.generation(),
        "run-1",
        &draft(&[("a", "A", 1, 5), ("b", "B", 10, 20)]),
    )
    .unwrap();
    let mut old = load(&fixture);
    for node in &mut old.nodes {
        let note = format!("notes/{}.md", node.id);
        node.bongos.get_or_insert_with(Default::default).note = Some(note);
    }
    std::fs::write(fixture.canvas(), render(&old)).unwrap();

    let merged = complete(
        &fixture.generation(),
        "run-2",
        &draft(&[("a", "A", 1, 5), ("c", "C", 21, 30)]),
    )
    .unwrap();
    assert_eq!(
        meta_of(&merged, "a").and_then(|m| m.note.as_deref()),
        Some("notes/a.md")
    );
    assert_eq!(merged.nodes.len(), 2);
    let unattached = merged.bongos.as_ref().unwrap().extra.get("unattached");
    assert_eq!(unattached, Some(&json!(["notes/b.md"])));
    assert_eq!(load(&fixture), merged);
    for name in ["a.md", "b.md"] {
        assert!(notes.join(name).is_file());
    }
}

#[test]
fn the_second_generation_merges_into_the_newest_file() {
    let fixture = Fixture::new();
    complete(&fixture.generation(), "run-1", &draft(&[("a", "A", 1, 5)])).unwrap();
    let mut edited = load(&fixture);
    edited.nodes[0]
        .bongos
        .get_or_insert_with(Default::default)
        .note = Some("notes/a.md".into());
    std::fs::write(fixture.canvas(), render(&edited)).unwrap();
    let merged = complete(&fixture.generation(), "run-2", &draft(&[("a", "A", 1, 5)])).unwrap();
    assert_eq!(
        meta_of(&merged, "a").and_then(|m| m.note.as_deref()),
        Some("notes/a.md")
    );
}

#[test]
fn c_u_asks_for_the_prompt_starting_from_the_default() {
    let plan = prompt_for(true);
    assert!(plan.ask);
    assert_eq!(plan.initial, "Diagram the async flow of the selection");
    assert!(!prompt_for(false).ask);
}

#[test]
fn scopes_and_slugs() {
    assert_eq!(selection_scope("src/a.rs", 0, 4, 3), "src/a.rs:1-5");
    assert_eq!(selection_scope("src/a.rs", 0, 5, 0), "src/a.rs:1-5");
    assert_eq!(slug_for("src/a.rs:1-5"), "diagram-src-a-rs-1-5");
}

#[test]
fn the_newest_draft_is_found() {
    let fixture = Fixture::new();
    for name in [
        "diagram-draft-flow.json",
        "diagram-draft-flow-2.json",
        "other.json",
    ] {
        std::fs::write(fixture.task.path().join(name), "{}").unwrap();
    }
    assert_eq!(
        find_draft(fixture.task.path(), "flow")
            .unwrap()
            .file_name()
            .unwrap(),
        "diagram-draft-flow-2.json"
    );
    assert!(find_draft(fixture.task.path(), "none").is_none());
}

#[test]
fn a_refused_start_shows_its_fix() {
    assert_eq!(
        refusal_text("The agent is not installed.", "Install it."),
        "The agent is not installed. Install it."
    );
    assert_eq!(refusal_text("Nope.", ""), "Nope.");
}

#[test]
fn the_workflow_is_shipped_as_files_but_not_yet_a_template() {
    assert!(
        !bongos_workflow::shipped::TEMPLATES
            .iter()
            .any(|template| template.name == WORKFLOW)
    );
    let manifest = include_str!("../../bongos_workflow/shipped/diagram-code/workflow.toml");
    assert!(manifest.contains("name = \"diagram code\""));
    assert!(manifest.contains("allowed_tools = [\"Read\", \"Glob\", \"Grep\", \"Write\"]"));
    assert!(!manifest.contains("kind = \"program\""));
}
