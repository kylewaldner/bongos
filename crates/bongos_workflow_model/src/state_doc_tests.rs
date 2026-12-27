use std::path::PathBuf;

use serde_json::{Value, json};

use crate::inputs::{Input, InputValue};
use crate::record::{Event, NodeKey, TodoRef, replay};
use crate::state_doc::{Paths, RunIdentity, StateDoc, build};

const TASK_DIR: &str = "/root/projects/p/tasks/leaf";
const RUN_DIR: &str = "/root/projects/p/tasks/leaf/runs/01928c4e-7b3a-7c2d-9e4f-0123456789ab";

fn finished(key: NodeKey, try_number: u32, result: Option<Value>) -> Event {
    Event::NodeFinished {
        key,
        try_number,
        failure: result.is_none().then(|| {
            crate::failure::Failure::new(
                crate::failure::FailureReason::AgentExitedNonzero,
                None,
                "",
            )
        }),
        result,
        cost_usd: 0.5,
        turns: None,
        elapsed_ms: 0,
        session_id: None,
        confinement_refusals: Vec::new(),
        tokens: None,
        stop: Default::default(),
    }
}

fn doc() -> StateDoc {
    let triage = NodeKey::new("triage", 1);
    let state = replay(&[
        Event::Created,
        finished(triage.clone(), 1, Some(json!({ "mode": "planned" }))),
        finished(
            NodeKey::new("write", 1).in_branch("plan", 0),
            1,
            Some(json!({ "n": 0 })),
        ),
        finished(NodeKey::new("write", 1).in_branch("plan", 1), 1, None),
        finished(
            NodeKey::new("write", 1).in_branch("plan", 1),
            2,
            Some(json!({ "n": 1 })),
        ),
        Event::RouteTaken {
            from: triage,
            to: "write".to_string(),
            pass: 1,
        },
    ]);
    let inputs = vec![
        Input {
            name: "goal".to_string(),
            value: Some(InputValue::Text("Ship it".to_string())),
            source: "task.goal".to_string(),
            missing: false,
        },
        Input {
            name: "pr".to_string(),
            value: None,
            source: "task.pr".to_string(),
            missing: false,
        },
    ];
    let settings: toml::Table = toml::from_str("command = \"cargo test\"\nretries = 2\n").unwrap();
    build(
        &inputs,
        &state,
        RunIdentity {
            id: "01928c4e-7b3a-7c2d-9e4f-0123456789ab".to_string(),
            workflow: "pr-ship".to_string(),
            todo: Some(TodoRef {
                index: 0,
                name: "implement".to_string(),
            }),
            task_id: "task-1".to_string(),
            task_dir: PathBuf::from(TASK_DIR),
            branch: "feature/parser".to_string(),
            run_branch: "run/feature/parser/1".to_string(),
        },
        &settings,
        Paths {
            worktree: PathBuf::from("/worktrees/run-1"),
            scratch: PathBuf::from("/scratch/node"),
            trees: Default::default(),
            files_dir: None,
        },
    )
}

#[test]
fn the_state_document_has_every_field() {
    let value: Value = serde_json::from_str(&doc().to_json()).unwrap();
    assert_eq!(
        value,
        json!({
            "inputs": { "goal": "Ship it", "pr": null },
            "results": {
                "triage": { "mode": "planned" },
                "write": [
                    { "branch": "plan-0", "pass": 1, "result": { "n": 0 } },
                    { "branch": "plan-1", "pass": 1, "result": { "n": 1 } }
                ]
            },
            "run": {
                "id": "01928c4e-7b3a-7c2d-9e4f-0123456789ab",
                "workflow": "pr-ship",
                "todo": { "index": 0, "name": "implement" },
                "task_id": "task-1",
                "task_dir": TASK_DIR,
                "branch": "feature/parser",
                "run_branch": "run/feature/parser/1",
                "passes": { "write": 1 },
                "cost_usd": 2.0
            },
            "settings": { "command": "cargo test", "retries": 2 },
            "paths": { "worktree": "/worktrees/run-1", "scratch": "/scratch/node", "trees": {} },
            "graph_edits": {}
        })
    );
}

/// The text of a plain node's document, byte for byte as before branch documents existed.
#[test]
fn a_plain_document_is_byte_for_byte_unchanged() {
    let before = "{\n  \"inputs\": {\n    \"goal\": \"Ship it\",\n    \"pr\": null\n  },\n  \"results\": {\n    \"triage\": {\n      \"mode\": \"planned\"\n    },\n    \"write\": [\n      {\n        \"branch\": \"plan-0\",\n        \"pass\": 1,\n        \"result\": {\n          \"n\": 0\n        }\n      },\n      {\n        \"branch\": \"plan-1\",\n        \"pass\": 1,\n        \"result\": {\n          \"n\": 1\n        }\n      }\n    ]\n  },\n  \"run\": {\n    \"id\": \"01928c4e-7b3a-7c2d-9e4f-0123456789ab\",\n    \"workflow\": \"pr-ship\",\n    \"todo\": {\n      \"index\": 0,\n      \"name\": \"implement\"\n    },\n    \"task_id\": \"task-1\",\n    \"task_dir\": \"/root/projects/p/tasks/leaf\",\n    \"branch\": \"feature/parser\",\n    \"run_branch\": \"run/feature/parser/1\",\n    \"passes\": {\n      \"write\": 1\n    },\n    \"cost_usd\": 2.0\n  },\n  \"settings\": {\n    \"command\": \"cargo test\",\n    \"retries\": 2\n  },\n  \"paths\": {\n    \"worktree\": \"/worktrees/run-1\",\n    \"scratch\": \"/scratch/node\",\n    \"trees\": {}\n  },\n  \"graph_edits\": {}\n}";
    assert_eq!(doc().to_json(), before);
}

fn doc_of(events: &[Event]) -> Value {
    let state = replay(events);
    let settings = toml::Table::new();
    let doc = build(
        &[],
        &state,
        RunIdentity {
            id: "run".to_string(),
            workflow: "w".to_string(),
            todo: Some(TodoRef {
                index: 0,
                name: "implement".to_string(),
            }),
            task_id: "task-1".to_string(),
            task_dir: PathBuf::from(TASK_DIR),
            branch: "b".to_string(),
            run_branch: "rb".to_string(),
        },
        &settings,
        Paths {
            worktree: PathBuf::from("/worktrees/run-1"),
            scratch: PathBuf::from("/scratch/node"),
            trees: Default::default(),
            files_dir: None,
        },
    );
    serde_json::from_str(&doc.to_json()).unwrap()
}

#[test]
fn a_gate_edit_is_what_the_next_node_reads() {
    let key = NodeKey::new("work", 1);
    let close = |edit: Option<Value>, comment: Option<&str>| Event::GateClosed {
        key: key.clone(),
        by: "person".to_string(),
        edit,
        comment: comment.map(str::to_string),
    };
    let base = vec![
        Event::Created,
        finished(
            key.clone(),
            1,
            Some(json!({ "summary": "draft", "verdict": "hold" })),
        ),
    ];
    let with = |close: Event| {
        let mut events = base.clone();
        events.push(close);
        doc_of(&events)["results"]["work"].clone()
    };
    assert_eq!(
        with(close(Some(json!({ "verdict": "ship" })), None)),
        json!({ "summary": "draft", "verdict": "ship" })
    );
    assert_eq!(
        with(close(None, None)),
        json!({ "summary": "draft", "verdict": "hold" })
    );
    // A gate sent back carries no edit into the result.
    assert_eq!(
        with(close(Some(json!({ "verdict": "ship" })), Some("redo"))),
        json!({ "summary": "draft", "verdict": "hold" })
    );
}

/// The document has no run record field. The record's path is still derivable from `task_dir`
/// and the run id; what protects it is that it is never among the writable paths.
#[test]
fn the_state_document_has_no_run_record_field_and_never_makes_it_writable() {
    let doc = doc();
    let text = doc.to_json();
    for writable in [&doc.paths.worktree, &doc.paths.scratch] {
        // Neither inside the record nor containing it.
        assert!(!writable.starts_with(RUN_DIR));
        assert!(!std::path::Path::new(RUN_DIR).starts_with(writable));
    }
    assert!(!text.contains(RUN_DIR));
    assert!(!text.contains("/runs/"));
    assert!(!text.contains("events.jsonl"));
}

#[test]
fn write_readonly_leaves_a_read_only_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.json");
    let doc = doc();
    doc.write_readonly(&path).unwrap();
    // A second write replaces the read-only file.
    doc.write_readonly(&path).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), doc.to_json());
    let permissions = std::fs::metadata(&path).unwrap().permissions();
    assert!(permissions.readonly());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(permissions.mode() & 0o777, 0o444);
    }
}

#[test]
fn landed_graph_edits_are_in_the_state_document_by_node() {
    let plan = NodeKey::new("plan", 1);
    let value = doc_of(&[
        Event::Created,
        Event::GraphEditsLanded {
            key: plan.clone(),
            project: "p-1".to_string(),
            change_id: "c-1".to_string(),
            commit: "commit-1".to_string(),
            created: [("api".to_string(), "t-1".to_string())].into(),
        },
        finished(plan, 1, Some(json!({ "summary": "ok" }))),
    ]);
    assert_eq!(
        value["graph_edits"],
        json!({ "plan": { "project": "p-1", "commit": "commit-1", "created": { "api": "t-1" } } })
    );
}

const FILES_DIR: &str = "/root/projects/p/tasks/leaf/runs/r/attempts/1/files";

fn entry(name: &str, branch: Option<u32>, missing: bool) -> crate::branch_files::FileEntry {
    crate::branch_files::FileEntry {
        name: name.to_string(),
        path: format!("out/{name}.md"),
        bytes: if missing { 0 } else { 5 },
        missing,
        sha256: if missing {
            String::new()
        } else {
            "ab".repeat(32)
        },
        branch,
    }
}

fn landed(
    key: &NodeKey,
    try_number: u32,
    round: u32,
    files: Vec<crate::branch_files::FileEntry>,
) -> Event {
    Event::FilesLanded {
        key: key.clone(),
        try_number,
        round,
        files,
    }
}

fn files_doc_of(events: &[Event]) -> Value {
    let state = replay(events);
    let doc = build(
        &[],
        &state,
        RunIdentity {
            id: "run".to_string(),
            workflow: "w".to_string(),
            todo: None,
            task_id: "task-1".to_string(),
            task_dir: PathBuf::from(TASK_DIR),
            branch: "b".to_string(),
            run_branch: "rb".to_string(),
        },
        &toml::Table::new(),
        Paths {
            worktree: PathBuf::from("/worktrees/run-1"),
            scratch: PathBuf::from("/scratch/node"),
            trees: Default::default(),
            files_dir: (!state.files_landed.is_empty()).then(|| PathBuf::from(FILES_DIR)),
        },
    );
    serde_json::from_str(&doc.to_json()).unwrap()
}

#[test]
fn landed_files_carry_branch_round_and_missing_with_absolute_paths() {
    let first = NodeKey::new("shard", 1).in_branch("plan", 0);
    let second = NodeKey::new("shard", 1).in_branch("plan", 1);
    let beside = NodeKey::new("summary", 1).in_branch("plan", 0);
    let value = files_doc_of(&[
        Event::Created,
        landed(&second, 1, 1, vec![entry("notes", Some(1), true)]),
        finished(second.clone(), 1, Some(json!({}))),
        landed(&first, 1, 1, vec![entry("notes", Some(0), false)]),
        finished(first.clone(), 1, Some(json!({}))),
        landed(&beside, 1, 1, vec![entry("report", None, false)]),
        finished(beside.clone(), 1, Some(json!({}))),
    ]);
    assert_eq!(
        value["files"],
        json!({
            "shard": [
                {
                    "branch": 0, "round": 1, "name": "notes",
                    "path": format!("{FILES_DIR}/shard/0/notes"), "bytes": 5, "missing": false
                },
                {
                    "branch": 1, "round": 1, "name": "notes",
                    "path": format!("{FILES_DIR}/shard/1/notes"), "bytes": 0, "missing": true
                }
            ],
            "summary": [
                {
                    "branch": null, "round": 1, "name": "report",
                    "path": format!("{FILES_DIR}/summary/report"), "bytes": 5, "missing": false
                }
            ]
        })
    );
    assert_eq!(value["paths"]["files_dir"], json!(FILES_DIR));
}

#[test]
fn an_earlier_round_of_landed_files_never_shows() {
    let first = NodeKey::new("shard", 1).in_branch("plan", 0);
    let again = NodeKey::new("shard", 2).in_branch("plan", 0);
    let value = files_doc_of(&[
        Event::Created,
        landed(&first, 1, 1, vec![entry("old", Some(0), false)]),
        finished(first, 1, Some(json!({}))),
        landed(&again, 1, 2, vec![entry("new", Some(0), false)]),
        finished(again, 1, Some(json!({}))),
    ]);
    let names: Vec<(&str, u64)> = value["files"]["shard"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| {
            (
                file["name"].as_str().unwrap(),
                file["round"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(names, vec![("new", 2)]);
}

#[test]
fn a_second_try_that_landed_no_files_shows_none() {
    let key = NodeKey::new("summary", 1).in_branch("plan", 0);
    let value = files_doc_of(&[
        Event::Created,
        landed(&key, 1, 1, vec![entry("report", None, false)]),
        finished(key.clone(), 1, Some(json!({}))),
        finished(key, 2, Some(json!({}))),
    ]);
    assert!(value.get("files").is_none());
}

#[test]
fn a_failed_later_try_keeps_the_files_of_the_last_successful_one() {
    let key = NodeKey::new("summary", 1).in_branch("plan", 0);
    let value = files_doc_of(&[
        Event::Created,
        landed(&key, 1, 1, vec![entry("report", None, false)]),
        finished(key.clone(), 1, Some(json!({}))),
        finished(key, 2, None),
    ]);
    assert_eq!(value["files"]["summary"][0]["name"], json!("report"));
}

fn fan_events(rounds: &[(u32, u32)]) -> Vec<Event> {
    // Each round: the plan node finishes at that pass, then one passing work result per branch.
    let mut events = vec![Event::Created];
    for (round, width) in rounds {
        events.push(finished(
            NodeKey::new("plan", *round),
            1,
            Some(json!({ "items": width })),
        ));
        for index in 0..*width {
            events.push(finished(
                NodeKey::new("work", 1).in_branch("plan", index),
                1,
                Some(json!({ "round": round, "n": index })),
            ));
        }
    }
    events
}

#[test]
fn a_narrower_fan_round_drops_the_results_of_the_wider_round() {
    let mut events = vec![
        Event::Created,
        finished(NodeKey::new("plan", 1), 1, Some(json!({ "items": 3 }))),
        finished(
            NodeKey::new("work", 1).in_branch("plan", 0),
            1,
            Some(json!({ "ok": 0 })),
        ),
        finished(
            NodeKey::new("work", 1).in_branch("plan", 1),
            1,
            Some(json!({ "ok": 1 })),
        ),
        finished(NodeKey::new("work", 1).in_branch("plan", 2), 1, None),
        finished(NodeKey::new("gather", 1), 1, Some(json!({}))),
        finished(NodeKey::new("plan", 2), 1, Some(json!({ "items": 1 }))),
    ];
    // Before any round-2 branch finishes, the round-1 results are already stale.
    assert!(doc_of(&events)["results"]["work"].is_null());
    events.push(finished(
        NodeKey::new("work", 1).in_branch("plan", 0),
        1,
        Some(json!({ "ok": "again" })),
    ));
    assert_eq!(doc_of(&events)["results"]["work"], json!({ "ok": "again" }));
}

#[test]
fn only_the_latest_fan_round_is_listed_after_each_round() {
    let one = |round: u32, n: u32| json!({ "branch": format!("plan-{n}"), "pass": 1, "result": { "round": round, "n": n } });
    let wide = fan_events(&[(1, 4)]);
    assert_eq!(
        doc_of(&wide)["results"]["work"],
        json!([one(1, 0), one(1, 1), one(1, 2), one(1, 3)])
    );
    let narrow = fan_events(&[(1, 4), (2, 2)]);
    assert_eq!(
        doc_of(&narrow)["results"]["work"],
        json!([one(2, 0), one(2, 1)])
    );
    let wider = fan_events(&[(1, 4), (2, 2), (3, 3)]);
    assert_eq!(
        doc_of(&wider)["results"]["work"],
        json!([one(3, 0), one(3, 1), one(3, 2)])
    );
}

#[test]
fn a_root_loop_node_keeps_every_pass() {
    let events = vec![
        Event::Created,
        finished(NodeKey::new("loop", 1), 1, Some(json!({ "a": 1 }))),
        finished(NodeKey::new("loop", 2), 1, Some(json!({ "a": 2 }))),
    ];
    assert_eq!(
        doc_of(&events)["results"]["loop"],
        json!([
            { "branch": "root", "pass": 1, "result": { "a": 1 } },
            { "branch": "root", "pass": 2, "result": { "a": 2 } }
        ])
    );
}
