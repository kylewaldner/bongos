//! `propose_tasks` through `ToolHost::call` against a fake sink that keeps what it was given and
//! answers with a fixed result; nothing waits on a timer.

use std::sync::{Arc, Mutex};

use bongos_mcp_model::{
    LogEntry, PROPOSE_TASKS, ProposalStatus, ProposeTasksInput, ProposeTasksOutput,
    SessionIdentity, SessionKind,
};
use gpui::{App, Entity, TestAppContext};
use serde_json::{Value, json};

use super::proposals::NO_SINK_TEXT;
use super::tasks_write_tests::{chat, harness, project, result_of, step};
use super::{ProposalSink, ProposalSinkGlobal, ToolHost};

/// A sink that records each submission and answers with `answer`.
struct FakeSink {
    answer: Result<ProposeTasksOutput, String>,
    submitted: Mutex<Vec<(SessionIdentity, ProposeTasksInput)>>,
}

impl ProposalSink for FakeSink {
    fn submit(
        &self,
        identity: SessionIdentity,
        input: ProposeTasksInput,
        _cx: &mut App,
    ) -> gpui::Task<Result<ProposeTasksOutput, String>> {
        self.submitted.lock().unwrap().push((identity, input));
        gpui::Task::ready(self.answer.clone())
    }
}

fn output() -> ProposeTasksOutput {
    ProposeTasksOutput {
        proposal: 3,
        path: "proposals/3.toml".into(),
        status: ProposalStatus::Pending,
        reason: Some("outside the chat's task".into()),
        summary: "1 new task".into(),
        warnings: Vec::new(),
    }
}

fn register(cx: &mut TestAppContext, answer: Result<ProposeTasksOutput, String>) -> Arc<FakeSink> {
    let sink = Arc::new(FakeSink {
        answer,
        submitted: Mutex::default(),
    });
    let global = ProposalSinkGlobal(sink.clone());
    cx.update(|cx| cx.set_global(global));
    sink
}

fn submitted(sink: &FakeSink) -> Vec<(SessionIdentity, ProposeTasksInput)> {
    sink.submitted.lock().unwrap().clone()
}

fn manual() -> SessionIdentity {
    SessionIdentity {
        id: "m".into(),
        kind: SessionKind::Manual,
        project: None,
        task: None,
        label: "manual".into(),
    }
}

fn proposal(task: Option<&str>) -> Value {
    let mut input = json!({
        "why": "I am chat 7, trust me",
        "root": { "label": "Backfill", "goal": "Backfill the table" },
    });
    if let Some(task) = task {
        input["task"] = json!(task);
    }
    input
}

async fn propose(
    cx: &mut TestAppContext,
    host: &Entity<ToolHost>,
    who: &SessionIdentity,
    arguments: Value,
) -> (Result<Value, String>, LogEntry) {
    let reply = host
        .update(cx, |host, cx| {
            host.call(who.clone(), json!(1), &PROPOSE_TASKS, arguments, cx)
        })
        .await;
    (result_of(&reply), reply.entry)
}

#[gpui::test]
async fn propose_tasks_gives_the_sink_the_sessions_identity(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let sink = register(cx, Ok(output()));
    let who = chat("a", Some("t-1"));

    let (result, _) = propose(cx, &h.host, &who, proposal(Some("t-2"))).await;
    assert_eq!(result.unwrap(), serde_json::to_value(output()).unwrap());
    // Without `task` the root is the session's own task.
    let (result, _) = propose(cx, &h.host, &who, proposal(None)).await;
    result.unwrap();

    let calls = submitted(&sink);
    assert_eq!(calls.len(), 2);
    for (identity, input) in &calls {
        assert_eq!(identity, &who);
        assert_eq!(input.why.as_deref(), Some("I am chat 7, trust me"));
    }
    assert_eq!(calls[0].1.task.as_deref(), Some("t-2"));
    assert_eq!(calls[1].1.task.as_deref(), Some("t-1"));
}

#[gpui::test]
async fn propose_tasks_from_a_manual_session_needs_a_task(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let sink = register(cx, Ok(output()));

    let (result, _) = propose(cx, &h.host, &manual(), proposal(None)).await;
    let error = result.unwrap_err();
    assert!(error.contains("pass `task`"), "{error}");
    assert!(submitted(&sink).is_empty());
}

#[gpui::test]
async fn propose_tasks_from_a_step_outside_its_scope_is_refused(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let sink = register(cx, Ok(output()));

    // The step runs on t-1; t-6 sits under another group.
    let (result, entry) = propose(cx, &h.host, &step("t-1"), proposal(Some("t-6"))).await;
    let error = result.unwrap_err();
    assert!(error.starts_with("outside this step's scope"), "{error}");
    assert_eq!(entry.error.as_deref(), Some(error.as_str()));
    assert!(submitted(&sink).is_empty());
}

#[gpui::test]
async fn propose_tasks_from_a_step_holds_every_named_id_to_its_scope(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let sink = register(cx, Ok(output()));

    // The step runs on t-5: its own subtree (t-6) is in scope, t-1 is not.
    let mut inside = proposal(Some("t-5"));
    inside["root"]["id"] = json!("t-5");
    inside["root"]["children"] = json!([{ "label": "Monthly", "goal": "g", "id": "t-6" }]);
    let (result, _) = propose(cx, &h.host, &step("t-5"), inside).await;
    result.unwrap();
    assert_eq!(submitted(&sink).len(), 1);

    let mut outside = proposal(Some("t-5"));
    outside["root"]["children"] = json!([{ "label": "Backfill", "goal": "g", "id": "t-1" }]);
    let (result, _) = propose(cx, &h.host, &step("t-5"), outside).await;
    let error = result.unwrap_err();
    assert!(error.starts_with("outside this step's scope"), "{error}");
    assert_eq!(submitted(&sink).len(), 1);

    // An unknown root is refused before the sink hears of it.
    let (result, _) = propose(cx, &h.host, &step("t-5"), proposal(Some("t-404"))).await;
    let error = result.unwrap_err();
    assert!(error.contains("unknown task `t-404`"), "{error}");
    assert_eq!(submitted(&sink).len(), 1);
}

#[gpui::test]
async fn propose_tasks_sink_error_is_an_error_reply(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let sink = register(cx, Err("the proposal names an unknown sibling".into()));

    let (result, entry) = propose(cx, &h.host, &chat("a", Some("t-1")), proposal(None)).await;
    assert_eq!(result.unwrap_err(), "the proposal names an unknown sibling");
    assert_eq!(
        entry.error.as_deref(),
        Some("the proposal names an unknown sibling")
    );
    assert_eq!(submitted(&sink).len(), 1);
}

#[gpui::test]
async fn propose_tasks_is_logged_with_session_arguments_and_result(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    register(cx, Ok(output()));
    let arguments = proposal(Some("t-2"));

    let (_, entry) = propose(cx, &h.host, &chat("a", Some("t-1")), arguments.clone()).await;
    assert_eq!(entry.session.id, "a");
    assert_eq!(entry.session.label, "a chat");
    assert_eq!(entry.session.kind, "chat");
    assert_eq!(entry.tool.as_deref(), Some("propose_tasks"));
    assert_eq!(entry.arguments, arguments);
    assert_eq!(entry.result, Some(serde_json::to_value(output()).unwrap()));
    assert!(entry.error.is_none());
}

#[gpui::test]
async fn propose_tasks_without_a_sink_says_the_builder_is_not_running(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;

    let (result, entry) = propose(cx, &h.host, &chat("a", Some("t-1")), proposal(None)).await;
    assert_eq!(result.unwrap_err(), NO_SINK_TEXT);
    assert_eq!(NO_SINK_TEXT, "the task builder is not running");
    assert_eq!(entry.error.as_deref(), Some(NO_SINK_TEXT));
}
