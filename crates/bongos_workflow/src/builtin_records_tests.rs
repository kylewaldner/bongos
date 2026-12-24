//! Tests of the `record-append` and `record-read` built-ins: a fake record sink and a fake
//! records source, and the app's side of the built-ins driven by hand (no sleeps: every wait is on
//! a channel or on the try ending). Times are offsets from a pinned `NOW`.

use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};

use bongos_project_repo_model::records::{LogName, RecordLine};
use bongos_workflow_model::definition::parse;
use bongos_workflow_model::inputs::{Input, InputValue};
use bongos_workflow_model::record::FinishedNode;
use bongos_workflow_model::{Failure, FailureReason, NodeKey, RunState};
use chrono::{DateTime, Duration, TimeZone as _, Utc};
use gpui::{App, Task, TestAppContext};
use serde_json::{Value, json};

use crate::builtin_nodes::{BuiltinNode, BuiltinStart};
use crate::builtin_records::{RecordJob, RecordNode, handle, record_id};
use crate::project_writes::{
    RecordAppend, RecordReceipt, RecordRefusal, RecordSink, RecordsSource, clear_record_sink,
    set_record_sink, set_records_source,
};
use crate::runtime::{RunBinding, RunFacts, RunSetup};
use crate::worktrees::{RunWorktree, TaskCheckout};

const RUN: &str = "01890a5d-ac96-774b-bcce-b30200000077";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2030, 3, 14, 12, 0, 0).unwrap()
}

/// Records each append and answers `answer`; `landed` is what `state` reports.
struct FakeSink {
    requests: Mutex<Vec<RecordAppend>>,
    answer: Mutex<Result<RecordReceipt, RecordRefusal>>,
    landed: Mutex<Option<RecordReceipt>>,
    asked: Mutex<Vec<String>>,
}

impl RecordSink for FakeSink {
    fn append(
        &self,
        request: RecordAppend,
        _: &mut App,
    ) -> Task<Result<RecordReceipt, RecordRefusal>> {
        self.requests.lock().unwrap().push(request);
        Task::ready(self.answer.lock().unwrap().clone())
    }

    fn state(&self, id: &str, _: &mut App) -> Task<Option<RecordReceipt>> {
        self.asked.lock().unwrap().push(id.to_string());
        Task::ready(self.landed.lock().unwrap().clone())
    }
}

/// A log's segments, as the one source answers for every log.
struct FakeSource {
    segments: Mutex<Vec<String>>,
}

impl RecordsSource for FakeSource {
    fn main_commit(&self, _: &mut App) -> Task<Result<String, String>> {
        Task::ready(Ok("c1".to_string()))
    }

    fn read_log(&self, _: &str, _: &LogName, _: &mut App) -> Task<Result<Vec<String>, String>> {
        Task::ready(Ok(self.segments.lock().unwrap().clone()))
    }

    fn project_file(&self, _: &str, _: &mut App) -> Task<Result<Option<String>, String>> {
        Task::ready(Ok(None))
    }
}

fn receipt(seq: u64) -> RecordReceipt {
    RecordReceipt {
        seq,
        at: now() - Duration::minutes(1),
    }
}

struct World {
    appender: RecordNode,
    reader: RecordNode,
    jobs: Receiver<RecordJob>,
    sink: Arc<FakeSink>,
    source: Arc<FakeSource>,
}

impl World {
    fn new(cx: &mut TestAppContext) -> Self {
        let (sender, jobs) = std::sync::mpsc::channel::<RecordJob>();
        let sender = Arc::new(Mutex::new(sender));
        let submit: crate::builtin_records::Submit = Arc::new(move |job| {
            sender.lock().unwrap().send(job).ok();
        });
        let sink = Arc::new(FakeSink {
            requests: Mutex::default(),
            answer: Mutex::new(Ok(receipt(1))),
            landed: Mutex::new(None),
            asked: Mutex::default(),
        });
        let source = Arc::new(FakeSource {
            segments: Mutex::default(),
        });
        let (set_sink, set_source) = (sink.clone(), source.clone());
        set_records(true, cx);
        cx.update(|cx| {
            set_record_sink(set_sink as Arc<dyn RecordSink>, cx);
            set_records_source(set_source as Arc<dyn RecordsSource>, cx);
        });
        Self {
            appender: RecordNode::append(submit.clone()),
            reader: RecordNode::read(submit, Arc::new(now)),
            jobs,
            sink,
            source,
        }
    }

    fn answer(&self, answer: Result<RecordReceipt, RecordRefusal>) {
        *self.sink.answer.lock().unwrap() = answer;
    }

    /// The log holds one record per `(seq, minutes before NOW)`.
    fn log(&self, lines: &[(u64, i64)]) {
        let text: String = lines
            .iter()
            .map(|(seq, minutes)| {
                let line = RecordLine {
                    seq: *seq,
                    at: now() - Duration::minutes(*minutes),
                    id: format!("id-{seq}"),
                    fields: json!({ "n": seq }).as_object().unwrap().clone(),
                };
                format!("{}\n", line.encode())
            })
            .collect();
        *self.source.segments.lock().unwrap() = if text.is_empty() { vec![] } else { vec![text] };
    }

    fn binding() -> RunBinding {
        let dir = PathBuf::from("/nonexistent-run");
        RunBinding {
            workflow: "triage".to_string(),
            task_id: "b".to_string(),
            task_dir: dir.join("task"),
            run_dir: dir.clone(),
            attempt_dir: dir.join("attempts").join("1"),
            worktree: RunWorktree {
                run_dir: dir.clone(),
                path: dir.join("tree"),
                branch: "run-1".to_string(),
                git_dir: dir.join("tree/.git"),
            },
            checkout: TaskCheckout {
                slug: "b".to_string(),
                worktree: None,
                branch: None,
            },
            inputs: vec![Input {
                name: "title".to_string(),
                value: Some(InputValue::Text("fix the bell".to_string())),
                source: "task".to_string(),
                missing: false,
            }],
            setup: RunSetup::default(),
        }
    }

    fn state() -> RunState {
        let mut state = RunState::default();
        state.finished.push(FinishedNode {
            key: NodeKey::new("scan", 1),
            try_number: 1,
            result: Some(json!({ "ref": "src/bell.rs" })),
            failure: None,
            cost_usd: 0.0,
            turns: None,
            elapsed_ms: 0,
            session_id: None,
            tokens: None,
            stop: Default::default(),
            had_start: true,
        });
        state
    }

    fn start_node(node: &RecordNode, program: &str, with: &str) -> Result<(), Failure> {
        let text = format!(
            r#"
schema = 1
name = "t"
start = "rec"

[nodes.rec]
kind = "program"
use = "{program}"
with = {{ {with} }}
routes = [{{ to = "done" }}]

[ends.done]
kind = "success"
"#
        );
        let definition = parse(&text).unwrap();
        let state = Self::state();
        let key = NodeKey::new("rec", 1);
        let binding = Self::binding();
        node.start(BuiltinStart {
            run: RUN,
            definition: &definition,
            state: &state,
            key: &key,
            try_number: 1,
            binding: Some(&binding),
            facts: RunFacts::default(),
            permit: Default::default(),
            mode: Default::default(),
            unattended_approvals: false,
        })
    }

    fn start_append(&self, with: &str) -> Result<(), Failure> {
        Self::start_node(&self.appender, "record-append", with)
    }

    fn start_read(&self, with: &str) -> Result<(), Failure> {
        Self::start_node(&self.reader, "record-read", with)
    }

    /// Runs the app's side of the next job, then returns the try's end.
    fn run(&self, node: &RecordNode, cx: &mut TestAppContext) -> Result<Value, Failure> {
        let job = self.jobs.recv().expect("the try submitted a job");
        cx.update(|cx| handle(job, cx).detach());
        cx.run_until_parked();
        node.wait_finished(1).remove(0).outcome
    }

    fn append(&self, with: &str, cx: &mut TestAppContext) -> Result<Value, Failure> {
        self.start_append(with).unwrap();
        self.run(&self.appender, cx)
    }

    fn read(&self, with: &str, cx: &mut TestAppContext) -> Result<Value, Failure> {
        self.start_read(with).unwrap();
        self.run(&self.reader, cx)
    }

    fn only_request(&self) -> RecordAppend {
        let requests = self.sink.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        requests[0].clone()
    }
}

fn set_records(on: bool, cx: &mut TestAppContext) {
    use gpui::BorrowAppContext as _;
    use settings::SettingsStore;
    cx.update(|cx| {
        if !cx.has_global::<SettingsStore>() {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            <crate::WorkflowsSettings as settings::Settings>::register(cx);
        }
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.workflows.get_or_insert_default().records = Some(on);
            });
        });
    });
}

#[gpui::test]
async fn a_fields_table_is_rendered_from_the_inputs_and_earlier_results(cx: &mut TestAppContext) {
    let world = World::new(cx);
    let result = world
        .append(
            r#"name = "audit", fields = { title = "{{inputs.title}}", file = "{{nodes.scan.ref}}", count = 3, ok = true, nested = { a = "{{inputs.title}}" } }"#,
            cx,
        )
        .expect("appends");
    let request = world.only_request();
    assert_eq!(request.log, "audit");
    assert_eq!(
        request.fields,
        json!({
            "title": "fix the bell",
            "file": "src/bell.rs",
            "count": 3,
            "ok": true,
            "nested": { "a": "fix the bell" },
        })
    );
    assert_eq!(
        request.id,
        record_id(RUN, &NodeKey::new("rec", 1), 1, "audit")
    );
    assert_eq!(result["record"]["seq"], 1);
    assert_eq!(result["record"]["at"], json!(now() - Duration::minutes(1)));
}

#[gpui::test]
async fn a_json_template_renders_to_the_fields(cx: &mut TestAppContext) {
    let world = World::new(cx);
    world
        .append(
            r#"name = "audit", json = '{"title": "{{inputs.title}}", "n": [1, 2]}'"#,
            cx,
        )
        .expect("appends");
    assert_eq!(
        world.only_request().fields,
        json!({ "title": "fix the bell", "n": [1, 2] })
    );
}

#[gpui::test]
async fn invalid_inputs_never_reach_the_sink(cx: &mut TestAppContext) {
    let world = World::new(cx);
    for with in [
        r#"fields = { a = "b" }"#,
        r#"name = "audit""#,
        r#"name = "audit", fields = { a = "b" }, json = '{}'"#,
        r#"name = "audit", fields = "text""#,
        r#"name = "audit", json = 3"#,
    ] {
        let failure = world.start_append(with).expect_err(with);
        assert_eq!(
            failure.reason,
            FailureReason::ProgramResultInvalid,
            "{with}"
        );
    }
    assert!(world.sink.requests.lock().unwrap().is_empty());
}

#[gpui::test]
async fn json_that_is_not_an_object_is_refused(cx: &mut TestAppContext) {
    let world = World::new(cx);
    for json in ["[1, 2]", "\"text\"", "not json"] {
        let failure = world
            .append(&format!(r#"name = "audit", json = '{json}'"#), cx)
            .expect_err(json);
        assert_eq!(failure.reason, FailureReason::RecordRefused, "{json}");
        assert!(failure.detail.contains("audit"), "{failure:?}");
        assert!(failure.detail.contains("not an object"), "{failure:?}");
    }
    assert!(world.sink.requests.lock().unwrap().is_empty());
}

#[gpui::test]
async fn a_refusal_names_the_log_and_contention_has_its_own_reason(cx: &mut TestAppContext) {
    let world = World::new(cx);
    world.answer(Err(RecordRefusal::TooLarge(
        "5000 bytes, limit 4096".into(),
    )));
    let failure = world
        .append(r#"name = "audit", fields = { a = "b" }"#, cx)
        .expect_err("refused");
    assert_eq!(failure.reason, FailureReason::RecordRefused);
    assert!(failure.detail.contains("audit"), "{failure:?}");
    assert!(
        failure
            .detail
            .contains("record too large: 5000 bytes, limit 4096"),
        "{failure:?}"
    );

    world.answer(Err(RecordRefusal::Contended));
    let failure = world
        .append(r#"name = "audit", fields = { a = "b" }"#, cx)
        .expect_err("contended");
    assert_eq!(failure.reason, FailureReason::RecordContended);
    assert!(failure.detail.contains("audit"), "{failure:?}");
}

#[gpui::test]
async fn last_and_since_select_lines(cx: &mut TestAppContext) {
    let world = World::new(cx);
    // Oldest first: seq 1 is 50 minutes old, seq 4 is 5.
    world.log(&[(1, 50), (2, 30), (3, 10), (4, 5)]);

    let last = world
        .read(r#"name = "audit", last = 2"#, cx)
        .expect("reads");
    assert_eq!(last["count"], 2);
    assert_eq!(last["records"][0]["seq"], 3);
    assert_eq!(last["records"][1]["seq"], 4);
    assert_eq!(last["records"][1]["fields"], json!({ "n": 4 }));
    assert_eq!(
        last["records"][1]["at"],
        json!(now() - Duration::minutes(5))
    );

    let since = format!(
        r#"name = "audit", since = "{}""#,
        (now() - Duration::minutes(30)).to_rfc3339()
    );
    let since = world.read(&since, cx).expect("reads");
    let seqs: Vec<_> = since["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| record["seq"].clone())
        .collect();
    assert_eq!(seqs, [json!(2), json!(3), json!(4)]);
    assert_eq!(since["count"], 3);

    // With neither, the newest lines up to the default come back.
    let all = world.read(r#"name = "audit""#, cx).expect("reads");
    assert_eq!(all["count"], 4);
}

#[gpui::test]
async fn last_and_since_together_are_refused(cx: &mut TestAppContext) {
    let world = World::new(cx);
    let failure = world
        .start_read(r#"name = "audit", last = 2, since = "2030-03-14T11:00:00Z""#)
        .expect_err("both");
    assert_eq!(failure.reason, FailureReason::ProgramResultInvalid);
    assert!(failure.detail.contains("at most one"), "{failure:?}");
    for with in [
        r#"name = "audit", last = 0"#,
        r#"name = "audit", since = "yesterday""#,
    ] {
        world.start_read(with).expect_err(with);
    }
}

#[gpui::test]
async fn an_empty_log_reads_as_no_records(cx: &mut TestAppContext) {
    let world = World::new(cx);
    world.log(&[]);
    let result = world
        .read(r#"name = "audit", last = 5"#, cx)
        .expect("reads");
    assert_eq!(result["records"], json!([]));
    assert_eq!(result["count"], 0);
}

#[gpui::test]
async fn after_a_restart_a_landed_line_is_not_appended_again(cx: &mut TestAppContext) {
    let world = World::new(cx);
    let key = NodeKey::new("rec", 1);
    *world.sink.landed.lock().unwrap() = Some(receipt(7));
    world.appender.recover(RUN, std::slice::from_ref(&key));
    let result = world
        .append(r#"name = "audit", fields = { a = "b" }"#, cx)
        .expect("finishes");
    assert_eq!(result["record"]["seq"], 7);
    assert!(world.sink.requests.lock().unwrap().is_empty());
    assert_eq!(
        *world.sink.asked.lock().unwrap(),
        [record_id(RUN, &key, 1, "audit")]
    );
}

#[gpui::test]
async fn after_a_restart_a_line_that_did_not_land_is_appended_once(cx: &mut TestAppContext) {
    let world = World::new(cx);
    let key = NodeKey::new("rec", 1);
    world.appender.recover(RUN, std::slice::from_ref(&key));
    let result = world
        .append(r#"name = "audit", fields = { a = "b" }"#, cx)
        .expect("appends");
    assert_eq!(result["record"]["seq"], 1);
    let request = world.only_request();
    assert_eq!(request.id, record_id(RUN, &key, 1, "audit"));

    // The mark is spent: a later try appends without asking.
    world
        .append(r#"name = "audit", fields = { a = "b" }"#, cx)
        .unwrap();
    assert_eq!(world.sink.asked.lock().unwrap().len(), 1);
}

#[gpui::test]
async fn with_records_off_every_node_fails_records_are_off(cx: &mut TestAppContext) {
    let world = World::new(cx);
    world.log(&[(1, 5)]);

    set_records(false, cx);
    let failure = world
        .append(r#"name = "audit", fields = { a = "b" }"#, cx)
        .expect_err("off");
    assert_eq!(failure.reason, FailureReason::RecordRefused);
    assert!(failure.detail.contains("records are off"), "{failure:?}");
    let failure = world.read(r#"name = "audit""#, cx).expect_err("off");
    assert!(failure.detail.contains("records are off"), "{failure:?}");
    assert!(world.sink.requests.lock().unwrap().is_empty());

    set_records(true, cx);
    cx.update(|cx| clear_record_sink(cx));
    let failure = world
        .append(r#"name = "audit", fields = { a = "b" }"#, cx)
        .expect_err("no sink");
    assert!(failure.detail.contains("records are off"), "{failure:?}");
    cx.update(|cx| crate::project_writes::clear_records_source(cx));
    let failure = world.read(r#"name = "audit""#, cx).expect_err("no source");
    assert!(failure.detail.contains("records are off"), "{failure:?}");
}

/// A hosted job's filter: `<secret>` for `TOKEN`.
struct HostedFilter;

const TOKEN: &str = "tok-91c2-record-secret";

impl crate::project_writes::HostedWriteFilter for HostedFilter {
    fn document_content(&self, content: String) -> String {
        content.replace(TOKEN, "<secret>")
    }

    fn text(&self, text: &str) -> String {
        text.replace(TOKEN, "<secret>")
    }
}

#[gpui::test]
async fn a_hosted_filter_scrubs_the_fields_before_the_sink_sees_them(cx: &mut TestAppContext) {
    let world = World::new(cx);
    cx.update(|cx| crate::project_writes::set_write_filter(Arc::new(HostedFilter), cx));
    world
        .append(
            &format!(
                r#"name = "audit", fields = {{ note = "key {TOKEN}", "{TOKEN}" = "x", list = ["{TOKEN}"], n = 1 }}"#
            ),
            cx,
        )
        .expect("appends");
    let request = world.only_request();
    assert_eq!(
        request.fields,
        json!({ "note": "key <secret>", "<secret>": "x", "list": ["<secret>"], "n": 1 })
    );

    // A hosted failure names the log `<record log>` and never the fields.
    world.answer(Err(RecordRefusal::Other(format!("bad line with {TOKEN}"))));
    let failure = world
        .append(
            &format!(r#"name = "audit", fields = {{ note = "{TOKEN}" }}"#),
            cx,
        )
        .expect_err("refused");
    assert_eq!(failure.reason, FailureReason::RecordRefused);
    assert!(failure.detail.contains("<record log>"), "{failure:?}");
    assert!(!failure.detail.contains("audit"), "{failure:?}");
    assert!(!failure.detail.contains(TOKEN), "{failure:?}");
}
