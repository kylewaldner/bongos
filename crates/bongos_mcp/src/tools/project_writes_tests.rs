//! `document_write` and `queue_push` against a stand-in for the engine that records the calls the
//! tools make. Every worktree is a fresh temporary directory, and nothing waits on a timer.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use bongos_mcp_model::{Scope, SessionIdentity, SessionKind};
use bongos_project_repo_model::documents::DocumentFolder;
use bongos_workflow::WorkflowEngine;
use bongos_workflow::builtin_queue_push::PushOutcome;
use bongos_workflow::project_writes::{DocumentReceipt, QueuePushArgs};
use bongos_workflow::worktrees::branch_worktree_path;
use bongos_workflow_model::{Failure, FailureReason, NodeKey};
use gpui::{App, TestAppContext};
use serde_json::json;
use tempfile::TempDir;

use super::ProjectWriter;
use super::tasks_write_tests::{call, chat, harness, project};

const RUN: &str = "run-1";

#[derive(Debug, PartialEq)]
struct DocumentCall {
    run: String,
    node: NodeKey,
    path: String,
    folder: DocumentFolder,
    content: Vec<u8>,
}

#[derive(Debug, PartialEq)]
struct PushCall {
    run: String,
    node: NodeKey,
    args: QueuePushArgs,
}

struct FakeEngine {
    worktree: PathBuf,
    documents: RefCell<Vec<DocumentCall>>,
    pushes: RefCell<Vec<PushCall>>,
    /// Whether the queue already holds the item, so a push folds into it.
    queued: bool,
}

impl ProjectWriter for FakeEngine {
    fn worktree(&self, run: &str, node: &NodeKey) -> Result<PathBuf, String> {
        if run != RUN {
            return Err(format!("{run} is not a loaded run"));
        }
        match node.branch.last() {
            None => Ok(self.worktree.clone()),
            Some((fan, index)) => {
                let path = branch_worktree_path(&self.worktree.join("run-dir"), fan, *index);
                if path.is_dir() {
                    Ok(path)
                } else {
                    Err(format!("{}: missing", path.display()))
                }
            }
        }
    }

    fn write_document(
        &self,
        run: &str,
        node: &NodeKey,
        path: &str,
        folder: DocumentFolder,
        content: Vec<u8>,
        _cx: &mut App,
    ) -> gpui::Task<Result<DocumentReceipt, Failure>> {
        self.documents.borrow_mut().push(DocumentCall {
            run: run.to_string(),
            node: node.clone(),
            path: path.to_string(),
            folder,
            content,
        });
        gpui::Task::ready(Ok(DocumentReceipt {
            path: path.to_string(),
            commit: "abc123".to_string(),
            replaced: false,
        }))
    }

    fn push_queue_item(
        &self,
        run: &str,
        node: &NodeKey,
        args: QueuePushArgs,
        _cx: &mut App,
    ) -> gpui::Task<Result<PushOutcome, Failure>> {
        let queue = args.queue.clone();
        let refused = queue == "nope";
        self.pushes.borrow_mut().push(PushCall {
            run: run.to_string(),
            node: node.clone(),
            args,
        });
        gpui::Task::ready(if refused {
            Err(Failure::new(
                FailureReason::QueuePushRefused,
                Some(node.clone()),
                format!("{queue}: no such queue"),
            ))
        } else {
            Ok(PushOutcome {
                item: format!("{queue}#7"),
                duplicate: self.queued,
            })
        })
    }
}

fn fake(queued: bool) -> (TempDir, Rc<FakeEngine>) {
    let temp = TempDir::new().unwrap();
    let engine = Rc::new(FakeEngine {
        worktree: fs::canonicalize(temp.path()).unwrap(),
        documents: RefCell::default(),
        pushes: RefCell::default(),
        queued,
    });
    (temp, engine)
}

fn step_session() -> SessionIdentity {
    step_session_at("work#1")
}

fn step_session_at(node: &str) -> SessionIdentity {
    SessionIdentity {
        id: "s".into(),
        kind: SessionKind::Step {
            run: RUN.into(),
            node: node.into(),
            workflow: "w".into(),
            scope: Scope::Task,
            own_subtree_edits: false,
        },
        project: Some("proj-a".into()),
        task: Some("t-1".into()),
        label: "step".into(),
    }
}

#[gpui::test]
async fn project_write_tools_refuse_a_chat_session(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let (_temp, engine) = fake(false);
    h.host
        .update(cx, |host, _| host.set_project_writer(Some(engine.clone())));
    let session = chat("a", Some("t-1"));
    let (result, _) = call(
        cx,
        &h.host,
        &session,
        "document_write",
        json!({ "path": "a.md", "text": "x" }),
    )
    .await;
    assert_eq!(result, Err("document_write is for workflow steps".into()));
    let (result, _) = call(cx, &h.host, &session, "queue_push", json!({ "queue": "q" })).await;
    assert_eq!(result, Err("queue_push is for workflow steps".into()));
    assert!(engine.documents.borrow().is_empty());
    assert!(engine.pushes.borrow().is_empty());
}

#[gpui::test]
async fn document_write_lands_through_the_engine_method(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let (_temp, engine) = fake(false);
    fs::write(engine.worktree.join("notes.md"), "from a file\n").unwrap();
    h.host
        .update(cx, |host, _| host.set_project_writer(Some(engine.clone())));
    let (result, entry) = call(
        cx,
        &h.host,
        &step_session(),
        "document_write",
        json!({ "path": "a/b.md", "folder": "group", "text": "hello" }),
    )
    .await;
    let output = result.unwrap();
    assert_eq!(output["document"]["path"], "a/b.md");
    assert_eq!(output["document"]["commit"], "abc123");
    assert_eq!(entry.tool.as_deref(), Some("document_write"));
    let (result, _) = call(
        cx,
        &h.host,
        &step_session(),
        "document_write",
        json!({ "path": "c.md", "file": "notes.md" }),
    )
    .await;
    result.unwrap();
    assert_eq!(
        *engine.documents.borrow(),
        vec![
            DocumentCall {
                run: RUN.into(),
                node: NodeKey::new("work", 1),
                path: "a/b.md".into(),
                folder: DocumentFolder::Group,
                content: "hello".into(),
            },
            DocumentCall {
                run: RUN.into(),
                node: NodeKey::new("work", 1),
                path: "c.md".into(),
                folder: DocumentFolder::Task,
                content: "from a file\n".into(),
            },
        ]
    );
}

#[gpui::test]
async fn document_write_needs_exactly_one_of_text_and_file(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let (_temp, engine) = fake(false);
    h.host
        .update(cx, |host, _| host.set_project_writer(Some(engine.clone())));
    for input in [
        json!({ "path": "a.md" }),
        json!({ "path": "a.md", "text": "x", "file": "f" }),
    ] {
        let (result, _) = call(cx, &h.host, &step_session(), "document_write", input).await;
        let error = result.unwrap_err();
        assert!(error.contains("exactly one of"), "{error}");
    }
    assert!(engine.documents.borrow().is_empty());
}

#[gpui::test]
async fn document_write_refuses_a_file_outside_the_worktree(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let (_temp, engine) = fake(false);
    let outside = TempDir::new().unwrap();
    fs::write(outside.path().join("secret.md"), "secret").unwrap();
    std::os::unix::fs::symlink(outside.path(), engine.worktree.join("link")).unwrap();
    h.host
        .update(cx, |host, _| host.set_project_writer(Some(engine.clone())));
    for file in ["../secret.md", "link/secret.md"] {
        let (result, _) = call(
            cx,
            &h.host,
            &step_session(),
            "document_write",
            json!({ "path": "a.md", "file": file }),
        )
        .await;
        let error = result.unwrap_err();
        assert!(error.contains(file), "{error}");
    }
    assert!(engine.documents.borrow().is_empty());
}

const BRANCH_NODE: &str = "work[fan=2]#1";

fn branch_tree(engine: &FakeEngine) -> PathBuf {
    let path = branch_worktree_path(&engine.worktree.join("run-dir"), "fan", 2);
    fs::create_dir_all(&path).unwrap();
    fs::canonicalize(path).unwrap()
}

#[gpui::test]
async fn document_write_reads_a_file_from_the_fan_out_branch_worktree(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let (_temp, engine) = fake(false);
    fs::write(branch_tree(&engine).join("only.md"), "branch copy\n").unwrap();
    h.host
        .update(cx, |host, _| host.set_project_writer(Some(engine.clone())));
    let (result, _) = call(
        cx,
        &h.host,
        &step_session_at(BRANCH_NODE),
        "document_write",
        json!({ "path": "c.md", "file": "only.md" }),
    )
    .await;
    result.unwrap();
    assert_eq!(engine.documents.borrow()[0].content, b"branch copy\n");
    let (result, _) = call(
        cx,
        &h.host,
        &step_session_at("work[fan=3]#1"),
        "document_write",
        json!({ "path": "c.md", "file": "only.md" }),
    )
    .await;
    assert!(result.unwrap_err().contains("missing"));
    assert_eq!(engine.documents.borrow().len(), 1);
}

#[gpui::test]
async fn document_write_refuses_an_escape_from_the_fan_out_branch_worktree(
    cx: &mut TestAppContext,
) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let (_temp, engine) = fake(false);
    branch_tree(&engine);
    fs::write(engine.worktree.join("run-dir").join("sibling.md"), "no").unwrap();
    h.host
        .update(cx, |host, _| host.set_project_writer(Some(engine.clone())));
    let (result, _) = call(
        cx,
        &h.host,
        &step_session_at(BRANCH_NODE),
        "document_write",
        json!({ "path": "c.md", "file": "../sibling.md" }),
    )
    .await;
    let error = result.unwrap_err();
    assert!(error.contains("../sibling.md"), "{error}");
    assert!(engine.documents.borrow().is_empty());
}

#[gpui::test]
async fn document_write_without_a_writer_reports_an_unloaded_run(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    cx.update(|cx| cx.set_global(WorkflowEngine::new(Default::default())));
    let (result, _) = call(
        cx,
        &h.host,
        &step_session(),
        "document_write",
        json!({ "path": "c.md", "file": "x.md" }),
    )
    .await;
    let error = result.unwrap_err();
    assert!(error.contains("run-1 is not a loaded run"), "{error}");
}

#[gpui::test]
async fn queue_push_surfaces_a_folded_duplicate(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let (_temp, engine) = fake(true);
    h.host
        .update(cx, |host, _| host.set_project_writer(Some(engine.clone())));
    let (result, _) = call(
        cx,
        &h.host,
        &step_session(),
        "queue_push",
        json!({
            "queue": "work",
            "fields": { "goal": "g" },
            "before": ["work#1"],
            "after": ["work#2"],
        }),
    )
    .await;
    let output = result.unwrap();
    assert_eq!(output["item"], "work#7");
    assert_eq!(output["duplicate"], true);
    assert_eq!(output["added"], false);
    assert_eq!(
        *engine.pushes.borrow(),
        vec![PushCall {
            run: RUN.into(),
            node: NodeKey::new("work", 1),
            args: QueuePushArgs {
                queue: "work".into(),
                fields: BTreeMap::from([("goal".to_string(), "g".to_string())]),
                before: vec!["work#1".into()],
                after: vec!["work#2".into()],
                ..Default::default()
            },
        }]
    );
}

#[gpui::test]
async fn queue_push_takes_areas_and_paths_and_still_refuses_an_unknown_key(
    cx: &mut TestAppContext,
) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let (_temp, engine) = fake(false);
    h.host
        .update(cx, |host, _| host.set_project_writer(Some(engine.clone())));
    let (result, _) = call(
        cx,
        &h.host,
        &step_session(),
        "queue_push",
        json!({
            "queue": "work",
            "areas": ["editor", "pools"],
            "paths": ["crates/a/**"],
        }),
    )
    .await;
    assert_eq!(result.unwrap()["added"], true);
    assert_eq!(
        engine.pushes.borrow()[0].args,
        QueuePushArgs {
            queue: "work".into(),
            areas: vec!["editor".into(), "pools".into()],
            paths: vec!["crates/a/**".into()],
            ..Default::default()
        }
    );
    let (result, _) = call(
        cx,
        &h.host,
        &step_session(),
        "queue_push",
        json!({ "queue": "work", "areaz": ["x"] }),
    )
    .await;
    assert!(result.is_err());
    assert_eq!(engine.pushes.borrow().len(), 1);
}

#[gpui::test]
async fn queue_push_refusal_is_the_tool_error(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let (_temp, engine) = fake(false);
    h.host
        .update(cx, |host, _| host.set_project_writer(Some(engine.clone())));
    let (result, _) = call(
        cx,
        &h.host,
        &step_session(),
        "queue_push",
        json!({ "queue": "nope" }),
    )
    .await;
    assert_eq!(result, Err("nope: no such queue".into()));
    let (result, _) = call(
        cx,
        &h.host,
        &step_session(),
        "queue_push",
        json!({ "queue": "work" }),
    )
    .await;
    assert_eq!(result.unwrap()["added"], true);
}
