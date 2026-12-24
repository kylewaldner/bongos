//! `record_append` and `record_read` against a stand-in for the engine that records the calls the
//! tools make. Nothing waits on a timer.

use std::cell::RefCell;
use std::rc::Rc;

use bongos_mcp_model::{Scope, SessionIdentity, SessionKind};
use bongos_project_repo_model::records::{LogName, Query, RecordLine};
use bongos_workflow::builtin_records::refusal_text;
use bongos_workflow::project_writes::{RecordReceipt, RecordRefusal};
use chrono::{DateTime, Utc};
use gpui::{App, TestAppContext};
use serde_json::{Value, json};

use super::RecordKeeper;
use super::tasks_write_tests::{call, chat, harness, project};

fn at(second: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_700_000_000 + second, 0).unwrap()
}

struct FakeKeeper {
    appends: RefCell<Vec<(String, String, Value)>>,
    reads: RefCell<Vec<(String, Query)>>,
    /// The refusal an append of the log `refused` gets.
    refusal: RecordRefusal,
}

impl RecordKeeper for FakeKeeper {
    fn append(
        &self,
        id: String,
        name: String,
        fields: Value,
        _cx: &mut App,
    ) -> gpui::Task<Result<RecordReceipt, RecordRefusal>> {
        let refused = name == "refused";
        self.appends.borrow_mut().push((id, name, fields));
        gpui::Task::ready(if refused {
            Err(self.refusal.clone())
        } else {
            Ok(RecordReceipt { seq: 4, at: at(0) })
        })
    }

    fn read(
        &self,
        name: LogName,
        query: Query,
        _now: DateTime<Utc>,
        _cx: &mut App,
    ) -> gpui::Task<Result<Vec<RecordLine>, String>> {
        self.reads.borrow_mut().push((name.to_string(), query));
        let line = |seq: u64| RecordLine {
            seq,
            at: at(seq as i64),
            id: format!("id-{seq}"),
            fields: json!({ "n": seq }).as_object().unwrap().clone(),
        };
        gpui::Task::ready(Ok(vec![line(2), line(3)]))
    }
}

fn fake(refusal: RecordRefusal) -> Rc<FakeKeeper> {
    Rc::new(FakeKeeper {
        appends: RefCell::default(),
        reads: RefCell::default(),
        refusal,
    })
}

fn step_session() -> SessionIdentity {
    SessionIdentity {
        id: "s".into(),
        kind: SessionKind::Step {
            run: "run-1".into(),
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

async fn host_with(
    cx: &mut TestAppContext,
    keeper: &Rc<FakeKeeper>,
) -> super::tasks_write_tests::Harness {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let keeper = keeper.clone();
    h.host
        .update(cx, |host, _| host.set_record_keeper(Some(keeper)));
    h
}

#[gpui::test]
async fn record_tools_refuse_a_chat_session(cx: &mut TestAppContext) {
    let keeper = fake(RecordRefusal::Off);
    let h = host_with(cx, &keeper).await;
    let session = chat("a", Some("t-1"));
    let args = json!({ "name": "log", "fields": {} });
    let (result, _) = call(cx, &h.host, &session, "record_append", args).await;
    assert_eq!(result, Err("record_append is for workflow steps".into()));
    let (result, _) = call(
        cx,
        &h.host,
        &session,
        "record_read",
        json!({ "name": "log" }),
    )
    .await;
    assert_eq!(result, Err("record_read is for workflow steps".into()));
    assert!(keeper.appends.borrow().is_empty());
    assert!(keeper.reads.borrow().is_empty());
}

#[gpui::test]
async fn record_append_lands_through_the_engine_method(cx: &mut TestAppContext) {
    let keeper = fake(RecordRefusal::Off);
    let h = host_with(cx, &keeper).await;
    let args = json!({ "name": "audit", "fields": { "ok": true, "who": "me" } });
    let (result, entry) = call(cx, &h.host, &step_session(), "record_append", args).await;
    assert_eq!(result.unwrap(), json!({ "seq": 4, "at": at(0) }));
    assert_eq!(entry.tool.as_deref(), Some("record_append"));
    let appends = keeper.appends.borrow();
    assert_eq!(appends.len(), 1);
    assert_eq!(appends[0].1, "audit");
    assert_eq!(appends[0].2, json!({ "ok": true, "who": "me" }));
    assert!(uuid::Uuid::parse_str(&appends[0].0).is_ok());
}

#[gpui::test]
async fn a_refused_append_reads_as_the_built_in_refusal(cx: &mut TestAppContext) {
    for refusal in [
        RecordRefusal::Off,
        RecordRefusal::TooLarge("5000 bytes, limit 4096".into()),
    ] {
        let keeper = fake(refusal.clone());
        let h = host_with(cx, &keeper).await;
        let args = json!({ "name": "refused", "fields": {} });
        let (result, _) = call(cx, &h.host, &step_session(), "record_append", args).await;
        let expected = cx.update(|cx| refusal_text("refused", &refusal, cx));
        assert_eq!(result, Err(expected));
    }
    assert_eq!(
        cx.update(|cx| refusal_text("x", &RecordRefusal::Off, cx)),
        "records are off (workflows.records)"
    );
}

#[gpui::test]
async fn record_read_with_last_returns_the_lines(cx: &mut TestAppContext) {
    let keeper = fake(RecordRefusal::Off);
    let h = host_with(cx, &keeper).await;
    let args = json!({ "name": "audit", "last": 2 });
    let (result, _) = call(cx, &h.host, &step_session(), "record_read", args).await;
    let output = result.unwrap();
    assert_eq!(output["count"], 2);
    assert_eq!(
        output["records"][0],
        json!({ "seq": 2, "at": at(2), "fields": { "n": 2 } })
    );
    assert_eq!(
        *keeper.reads.borrow(),
        vec![("audit".to_string(), Query::Last(2))]
    );
    let both = json!({ "name": "audit", "last": 1, "since": "2024-01-01T00:00:00Z" });
    let (result, _) = call(cx, &h.host, &step_session(), "record_read", both).await;
    assert!(result.unwrap_err().contains("at most one"));
}
