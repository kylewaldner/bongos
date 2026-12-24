//! `report_outcome` against a stand-in for the engine's run. The stand-in validates a document
//! path with the engine's own `source_file`, refuses a finished run and keeps what it recorded;
//! every worktree is a fresh temporary directory, and nothing waits on a timer.

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use bongos_mcp_model::{Dispatch, DispatchFlags, Scope, SessionIdentity, SessionKind, dispatch};
use bongos_workflow::outcomes::{Delivered, RunOutcome, source_file};
use bongos_workflow_model::record::NodeKey;
use gpui::{App, TestAppContext};
use serde_json::json;
use tempfile::TempDir;

use super::OutcomeReporter;
use super::tasks_write_tests::{call, chat, harness, project};

const RUN: &str = "run-1";

/// One run: its worktree, whether it is over, the channel marks and the outcomes recorded.
struct FakeRun {
    worktree: PathBuf,
    finished: bool,
    marked: RefCell<Vec<NodeKey>>,
    recorded: RefCell<Vec<RunOutcome>>,
}

impl OutcomeReporter for FakeRun {
    fn report(
        &self,
        run: &str,
        key: &NodeKey,
        outcome: Option<RunOutcome>,
        _cx: &mut App,
    ) -> gpui::Task<Result<Option<Delivered>, String>> {
        let result = (|| {
            if run != RUN || self.finished {
                return Err(format!("Run {run} is not running."));
            }
            let delivered = match &outcome {
                None => None,
                Some(RunOutcome::Document { path }) => {
                    let source = source_file(&self.worktree, path)?;
                    let name = source.file_name().unwrap().to_string_lossy().into_owned();
                    Some(Delivered::Document { name })
                }
                Some(RunOutcome::Pr { url, .. }) => Some(Delivered::Pr { url: url.clone() }),
                Some(RunOutcome::Tasks { .. }) => return Err("not exercised".to_string()),
                Some(RunOutcome::MergedPr { .. }) => None,
            };
            self.marked.borrow_mut().push(key.clone());
            self.recorded.borrow_mut().extend(outcome);
            Ok(delivered)
        })();
        gpui::Task::ready(result)
    }
}

fn fake(finished: bool) -> (TempDir, Rc<FakeRun>) {
    let temp = TempDir::new().unwrap();
    let worktree = fs::canonicalize(temp.path()).unwrap();
    let run = Rc::new(FakeRun {
        worktree,
        finished,
        marked: RefCell::default(),
        recorded: RefCell::default(),
    });
    (temp, run)
}

fn step_session() -> SessionIdentity {
    SessionIdentity {
        id: "s".into(),
        kind: SessionKind::Step {
            run: RUN.into(),
            node: "work#1".into(),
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
async fn report_outcome_document_shows_on_the_run(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let (_temp, run) = fake(false);
    fs::write(run.worktree.join("report.md"), "reported\n").unwrap();
    h.host
        .update(cx, |host, _| host.set_outcome_reporter(Some(run.clone())));
    let (result, entry) = call(
        cx,
        &h.host,
        &step_session(),
        "report_outcome",
        json!({ "kind": "document", "path": "report.md" }),
    )
    .await;
    let output = result.unwrap();
    assert_eq!(output["acknowledged"], true);
    assert_eq!(
        output["outcome"],
        json!({ "kind": "document", "path": "report.md" })
    );
    assert_eq!(output["delivered"]["name"], "report.md");
    assert_eq!(
        *run.recorded.borrow(),
        vec![RunOutcome::Document {
            path: "report.md".into()
        }]
    );
    assert_eq!(*run.marked.borrow(), vec![NodeKey::new("work", 1)]);
    assert_eq!(entry.tool.as_deref(), Some("report_outcome"));
    assert!(entry.error.is_none());
}

#[gpui::test]
async fn report_outcome_none_is_acknowledged(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let (_temp, run) = fake(false);
    h.host
        .update(cx, |host, _| host.set_outcome_reporter(Some(run.clone())));
    let (result, _) = call(
        cx,
        &h.host,
        &step_session(),
        "report_outcome",
        json!({ "kind": "none", "note": "nothing to deliver" }),
    )
    .await;
    let output = result.unwrap();
    assert_eq!(output["acknowledged"], true);
    assert_eq!(output["outcome"], json!({ "kind": "none" }));
    assert_eq!(output["delivered"], json!(null));
    // The channel is marked, and no outcome is recorded.
    assert_eq!(*run.marked.borrow(), vec![NodeKey::new("work", 1)]);
    assert!(run.recorded.borrow().is_empty());
}

#[gpui::test]
async fn report_outcome_bad_path_is_the_validation_error(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let (_temp, run) = fake(false);
    h.host
        .update(cx, |host, _| host.set_outcome_reporter(Some(run.clone())));
    let escaping = source_file(&run.worktree, "../outside.md").unwrap_err();
    let (result, entry) = call(
        cx,
        &h.host,
        &step_session(),
        "report_outcome",
        json!({ "kind": "document", "path": "../outside.md" }),
    )
    .await;
    assert_eq!(result.unwrap_err(), escaping);
    assert_eq!(entry.error.as_deref(), Some(escaping.as_str()));
    assert!(run.marked.borrow().is_empty());
    assert!(run.recorded.borrow().is_empty());
}

#[gpui::test]
async fn report_outcome_on_a_finished_run_is_refused(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let (_temp, run) = fake(true);
    fs::write(run.worktree.join("report.md"), "late\n").unwrap();
    h.host
        .update(cx, |host, _| host.set_outcome_reporter(Some(run.clone())));
    let (result, _) = call(
        cx,
        &h.host,
        &step_session(),
        "report_outcome",
        json!({ "kind": "document", "path": "report.md" }),
    )
    .await;
    assert_eq!(result.unwrap_err(), "Run run-1 is not running.");
    assert!(run.marked.borrow().is_empty());
    assert!(run.recorded.borrow().is_empty());
}

#[test]
fn report_outcome_from_a_chat_is_refused_by_dispatch() {
    let line = json!({
        "jsonrpc": "2.0",
        "id": 9,
        "method": "tools/call",
        "params": { "name": "report_outcome", "arguments": { "kind": "none" } },
    })
    .to_string();
    let flags = DispatchFlags {
        writes_disabled: false,
        project_writes: false,
        records: false,
        initialized: true,
    };
    let Dispatch::Reply(reply) = dispatch(&line, &chat("a", Some("t-1")), &flags) else {
        panic!("a chat's report_outcome was served");
    };
    let reply: serde_json::Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(reply["result"]["isError"], true);
    assert_eq!(
        reply["result"]["content"][0]["text"],
        "report_outcome is for workflow steps"
    );
    assert!(matches!(
        dispatch(&line, &step_session(), &flags),
        Dispatch::Call { .. }
    ));
}
