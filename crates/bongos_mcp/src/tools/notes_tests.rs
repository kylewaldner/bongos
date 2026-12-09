//! `list_notes`, `add_note`, `list_chats`, `read_diagram` and `annotate_diagram_node` against a
//! real `WorkStore` over a temporary directory, with the harness of the write tool tests.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use bongos_mcp_model::{AnnotationRecord, DiagramNode, DiagramSummary, ReadDiagramOutput};
use bongos_notes_model::scan;
use bongos_work_model::layout;
use gpui::TestAppContext;
use parking_lot::Mutex;
use serde_json::json;

use super::tasks_write_tests::{call, chat, harness, project, step, write};
use super::{ChatLiveness, DiagramSource, DiagramSourceGlobal, NO_DIAGRAMS_TEXT};

fn t1_dir(root: &Path) -> std::path::PathBuf {
    layout::child_dir(&layout::project_dir(root, "alpha"), "backfill")
}

fn t2_dir(root: &Path) -> std::path::PathBuf {
    layout::child_dir(&layout::project_dir(root, "alpha"), "review")
}

fn chat_toml(id: &str, name: &str, last_active: &str, archived: bool) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\nagent = \"claude\"\ntype = \"work\"\nname = \"{name}\"\n\
         cwd = \"/w\"\ncreated = 2026-11-08T09:00:00Z\nlast_active = {last_active}\n\
         archived = {archived}\n"
    )
}

fn seed_chats(root: &Path) {
    let chats = t1_dir(root).join("chats");
    write(
        &chats.join("c-1.toml"),
        &chat_toml("c-1", "Running one", "2026-11-08T12:00:00Z", false),
    );
    write(
        &chats.join("c-2.toml"),
        &chat_toml("c-2", "Idle one", "2026-11-08T11:00:00Z", false),
    );
    write(
        &chats.join("c-3.toml"),
        &chat_toml("c-3", "Old one", "2026-11-07T11:00:00Z", true),
    );
}

struct Live(&'static str);

impl ChatLiveness for Live {
    fn is_live(&self, chat_id: &str) -> bool {
        chat_id == self.0
    }
}

#[gpui::test]
async fn list_notes_with_an_id_returns_the_exact_bytes(cx: &mut TestAppContext) {
    let text = "intro\r\n# Plan\n\ttabs  \n\n\n";
    let h = harness(cx, |root| {
        project(root);
        write(&t1_dir(root).join("notes/sub/plan.md"), text);
        write(&t1_dir(root).join("notes/other.md"), "# Other\n");
    })
    .await;
    let who = chat("a", Some("t-1"));
    let (listed, _) = call(cx, &h.host, &who, "list_notes", json!({})).await;
    let listed = listed.unwrap();
    assert_eq!(
        listed["notes"],
        json!([
            { "id": "other.md", "title": "Other" },
            { "id": "sub/plan.md", "title": "Plan" },
        ])
    );
    assert!(listed.get("text").is_none());
    let (read, _) = call(
        cx,
        &h.host,
        &who,
        "list_notes",
        json!({ "note": "sub/plan.md" }),
    )
    .await;
    assert_eq!(read.unwrap()["text"], text);
    let (escaped, _) = call(
        cx,
        &h.host,
        &who,
        "list_notes",
        json!({ "note": "../task.toml" }),
    )
    .await;
    assert!(escaped.unwrap_err().contains("unknown note"));
}

#[gpui::test]
async fn add_note_appears_in_the_scan(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let who = chat("a", Some("t-1"));
    let (added, _) = call(
        cx,
        &h.host,
        &who,
        "add_note",
        json!({ "title": "Findings", "body": "It works." }),
    )
    .await;
    let note = added.unwrap()["note"].clone();
    assert_eq!(note["title"], "Findings");
    assert_eq!(note["task"], "t-1");
    let listing = scan(&t1_dir(&h.root));
    let entry = listing
        .entries
        .iter()
        .find(|entry| entry.title == "Findings")
        .expect("the note is scanned");
    assert_eq!(
        entry.path,
        format!("notes/{}", note["id"].as_str().unwrap())
    );
    let text = fs::read_to_string(t1_dir(&h.root).join(&entry.path)).unwrap();
    assert_eq!(text, "# Findings\n\nIt works.\n");
    // The step's own project notes are in its scope, too.
    let (project_note, _) = call(
        cx,
        &h.host,
        &step("t-1"),
        "add_note",
        json!({ "title": "Shared", "body": "b", "project": true }),
    )
    .await;
    assert_eq!(project_note.unwrap()["note"]["task"], json!(null));
}

#[gpui::test]
async fn a_step_adding_a_note_to_another_task_is_refused(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let (refused, _) = call(
        cx,
        &h.host,
        &step("t-1"),
        "add_note",
        json!({ "title": "Nope", "body": "b", "task": "t-2" }),
    )
    .await;
    assert!(refused.unwrap_err().contains("outside this step's scope"));
    assert!(scan(&t2_dir(&h.root)).entries.is_empty());
    assert!(!t2_dir(&h.root).join("notes").exists());
}

#[gpui::test]
async fn chats_are_listed_with_their_state(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
        seed_chats(root);
    })
    .await;
    h.host.update(cx, |host, _| {
        host.set_chat_liveness(Some(Arc::new(Live("c-1"))));
    });
    let who = chat("a", Some("t-1"));
    let (listed, _) = call(cx, &h.host, &who, "list_chats", json!({})).await;
    let chats = listed.unwrap()["chats"].clone();
    let summary: Vec<_> = chats
        .as_array()
        .unwrap()
        .iter()
        .map(|chat| {
            (
                chat["id"].as_str().unwrap(),
                chat["state"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(summary, [("c-1", "running"), ("c-2", "open")]);
    assert_eq!(chats[0]["name"], "Running one");
    assert_eq!(chats[0]["last_active"], 1_794_139_200_000_i64);
}

#[gpui::test]
async fn nothing_is_running_without_a_liveness_source(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
        seed_chats(root);
    })
    .await;
    let (listed, _) = call(
        cx,
        &h.host,
        &chat("a", Some("t-1")),
        "list_chats",
        json!({}),
    )
    .await;
    let chats = listed.unwrap()["chats"].clone();
    assert!(
        chats
            .as_array()
            .unwrap()
            .iter()
            .all(|chat| chat["state"] == "open")
    );
}

#[gpui::test]
async fn the_archived_filter_adds_archived_chats(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
        seed_chats(root);
    })
    .await;
    let who = chat("a", Some("t-1"));
    let (open, _) = call(
        cx,
        &h.host,
        &who,
        "list_chats",
        json!({ "include_archived": false }),
    )
    .await;
    assert_eq!(open.unwrap()["chats"].as_array().unwrap().len(), 2);
    let (all, _) = call(
        cx,
        &h.host,
        &who,
        "list_chats",
        json!({ "include_archived": true }),
    )
    .await;
    let all = all.unwrap();
    let last = all["chats"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(all["chats"].as_array().unwrap().len(), 3);
    assert_eq!(
        (last["id"].as_str(), last["state"].as_str()),
        (Some("c-3"), Some("archived"))
    );
}

#[gpui::test]
async fn without_a_diagram_source_there_are_no_diagrams(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let who = chat("a", Some("t-1"));
    let (read, _) = call(cx, &h.host, &who, "read_diagram", json!({})).await;
    let read = read.unwrap();
    assert_eq!(read["message"], NO_DIAGRAMS_TEXT);
    assert_eq!(read["message"], "no diagrams in this project");
    assert_eq!(read["diagrams"], json!([]));
    let before = fs::read_dir(&h.root).unwrap().count();
    let (annotated, entry) = call(
        cx,
        &h.host,
        &who,
        "annotate_diagram_node",
        json!({ "diagram": "d", "node": "n", "text": "x" }),
    )
    .await;
    assert_eq!(annotated.unwrap_err(), "no diagrams in this project");
    assert!(entry.error.is_some());
    assert_eq!(fs::read_dir(&h.root).unwrap().count(), before);
}

#[derive(Default)]
struct FakeDiagrams {
    calls: Mutex<Vec<String>>,
}

impl DiagramSource for FakeDiagrams {
    fn read(&self, diagram: Option<&str>) -> Result<ReadDiagramOutput, String> {
        self.calls.lock().push(format!("read {diagram:?}"));
        Ok(ReadDiagramOutput {
            diagrams: vec![DiagramSummary {
                id: "d-1".into(),
                name: "Flow".into(),
            }],
            nodes: vec![DiagramNode {
                id: "n-1".into(),
                label: "Start".into(),
                annotations: vec!["first".into()],
            }],
        })
    }

    fn annotate(&self, diagram: &str, node: &str, text: &str) -> Result<AnnotationRecord, String> {
        self.calls
            .lock()
            .push(format!("annotate {diagram} {node} {text}"));
        Ok(AnnotationRecord {
            diagram: diagram.into(),
            node: node.into(),
            text: text.into(),
        })
    }
}

#[gpui::test]
async fn a_registered_diagram_source_answers(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let source = Arc::new(FakeDiagrams::default());
    cx.update(|cx| cx.set_global(DiagramSourceGlobal(source.clone())));
    let who = chat("a", Some("t-1"));
    let (read, _) = call(
        cx,
        &h.host,
        &who,
        "read_diagram",
        json!({ "diagram": "d-1" }),
    )
    .await;
    let read = read.unwrap();
    assert_eq!(read["diagrams"][0]["name"], "Flow");
    assert_eq!(read["nodes"][0]["annotations"], json!(["first"]));
    let (annotated, _) = call(
        cx,
        &h.host,
        &who,
        "annotate_diagram_node",
        json!({ "diagram": "d-1", "node": "n-1", "text": "check this" }),
    )
    .await;
    assert_eq!(
        annotated.unwrap()["annotation"],
        json!({ "diagram": "d-1", "node": "n-1", "text": "check this" })
    );
    assert_eq!(
        *source.calls.lock(),
        [
            "read Some(\"d-1\")".to_string(),
            "annotate d-1 n-1 check this".to_string()
        ]
    );
}
