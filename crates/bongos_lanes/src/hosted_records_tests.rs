//! Record logs on a hosted job: the token gate, the scrub of fields, and what the job says.
//!
//! The authority is a fake that behaves as the project repository does for these seams: it
//! applies the write filter to the fields of an append as `bongos_graph::records::Records` does,
//! numbers lines in landing order, and can fail to land. The real sink is covered where it lives.

use std::sync::{Arc, Mutex};

use bongos_hosted::scrub::Scrub;
use bongos_project_repo_model::records::{LogName, Query, RecordLine};
use bongos_workflow::builtin_records::{
    AppendRequest, HOSTED_LOG, ReadRequest, RecordJob, append, handle, read,
};
use bongos_workflow::project_writes::{
    RECORDS_OFF, RecordAppend, RecordReceipt, RecordRefusal, RecordSink, RecordsSource,
    set_record_sink, set_records_source, write_filter,
};
use bongos_workflow_model::{Failure, NodeKey};
use chrono::{DateTime, TimeZone as _, Utc};
use futures::channel::oneshot;
use gpui::{App, Task, TestAppContext};
use serde_json::{Value, json};

use crate::hosted_write_filter::{RECORDS_NEED_TOKEN, install, install_without_token};

const TOKEN: &str = "ghp_4c1d-hosted-record-token";
const LOG: &str = "audit-trail";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2030, 3, 14, 12, 0, 0).unwrap()
}

fn scrub() -> Scrub {
    Scrub::for_project([TOKEN], None, &[], None)
}

fn records_setting(on: bool, cx: &mut TestAppContext) {
    use gpui::BorrowAppContext as _;
    use settings::SettingsStore;
    cx.update(|cx| {
        if !cx.has_global::<SettingsStore>() {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            <bongos_workflow::WorkflowsSettings as settings::Settings>::register(cx);
        }
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.workflows.get_or_insert_default().records = Some(on);
            });
        });
    });
}

/// How the fake authority's next appends end.
enum Landing {
    Lands,
    Fails(RecordRefusal),
}

/// A project repository's record logs: appends land in order, reads see what landed.
struct Authority {
    state: Arc<State>,
}

struct State {
    /// The requests exactly as the sink received them.
    received: Mutex<Vec<RecordAppend>>,
    /// The text of the log's one segment.
    segment: Mutex<String>,
    landing: Mutex<Landing>,
}

impl Authority {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(State {
                received: Mutex::default(),
                segment: Mutex::default(),
                landing: Mutex::new(Landing::Lands),
            }),
        })
    }

    fn fail_with(&self, refusal: RecordRefusal) {
        *self.state.landing.lock().unwrap() = Landing::Fails(refusal);
    }

    fn lines(&self) -> Vec<RecordLine> {
        self.state
            .segment
            .lock()
            .unwrap()
            .lines()
            .map(|line| RecordLine::decode(line).unwrap())
            .collect()
    }

    /// Everything the job handed the authority, as text.
    fn seen(&self) -> String {
        format!(
            "{:?}\n{}",
            self.state.received.lock().unwrap(),
            self.state.segment.lock().unwrap()
        )
    }

    fn install(self: &Arc<Self>, cx: &mut TestAppContext) {
        let (sink, source) = (self.clone(), self.clone());
        cx.update(|cx| {
            set_record_sink(sink as Arc<dyn RecordSink>, cx);
            set_records_source(source as Arc<dyn RecordsSource>, cx);
        });
    }
}

impl RecordSink for Authority {
    fn append(
        &self,
        request: RecordAppend,
        cx: &mut App,
    ) -> Task<Result<RecordReceipt, RecordRefusal>> {
        self.state.received.lock().unwrap().push(request.clone());
        // The sink scrubs again, as the real one does, whatever the caller did.
        let fields = match write_filter(cx) {
            Some(filter) => filter.record_fields(request.fields),
            None => request.fields,
        };
        let state = self.state.clone();
        let id = request.id;
        cx.spawn(async move |cx| {
            // Appends in flight at once land in whatever order they get the log.
            cx.background_executor().simulate_random_delay().await;
            if let Landing::Fails(refusal) = &*state.landing.lock().unwrap() {
                return Err(refusal.clone());
            }
            let mut segment = state.segment.lock().unwrap();
            let seq = segment.lines().count() as u64 + 1;
            let Value::Object(fields) = fields else {
                return Err(RecordRefusal::NotObject);
            };
            let line = RecordLine {
                seq,
                at: now(),
                id,
                fields,
            };
            segment.push_str(&line.encode());
            segment.push('\n');
            Ok(RecordReceipt { seq, at: now() })
        })
    }

    fn state(&self, _: &str, _: &mut App) -> Task<Option<RecordReceipt>> {
        Task::ready(None)
    }
}

impl RecordsSource for Authority {
    fn main_commit(&self, _: &mut App) -> Task<Result<String, String>> {
        Task::ready(Ok("c1".to_string()))
    }

    fn read_log(&self, _: &str, _: &LogName, _: &mut App) -> Task<Result<Vec<String>, String>> {
        Task::ready(Ok(vec![self.state.segment.lock().unwrap().clone()]))
    }

    fn project_file(&self, _: &str, _: &mut App) -> Task<Result<Option<String>, String>> {
        Task::ready(Ok(None))
    }
}

fn request(id: &str, log: &str, fields: Value) -> AppendRequest {
    AppendRequest {
        key: NodeKey::new("rec", 1),
        id: id.to_string(),
        name: log.to_string(),
        fields,
        check_landed: false,
    }
}

/// The built-in `record-append`'s outcome for one line.
async fn built_in_append(
    cx: &mut TestAppContext,
    id: &str,
    log: &str,
    fields: Value,
) -> Result<Value, Failure> {
    let (reply, answer) = oneshot::channel();
    let job = RecordJob::Append {
        request: request(id, log, fields),
        reply,
    };
    cx.update(|cx| handle(job, cx)).await;
    answer.await.unwrap()
}

/// The built-in `record-read`'s outcome for the log.
async fn built_in_read(cx: &mut TestAppContext, log: &str) -> Result<Value, Failure> {
    let (reply, answer) = oneshot::channel();
    let job = RecordJob::Read {
        request: ReadRequest {
            key: NodeKey::new("rec", 1),
            name: log.to_string(),
            query: Query::default(),
            now: now(),
        },
        reply,
    };
    cx.update(|cx| handle(job, cx)).await;
    answer.await.unwrap()
}

async fn lines_read(cx: &mut TestAppContext) -> Result<Vec<RecordLine>, String> {
    let name = LogName::parse(LOG).unwrap();
    cx.update(|cx| cx.spawn(async move |cx| read(&name, Query::default(), now(), cx).await))
        .await
}

#[gpui::test]
async fn a_job_with_no_project_token_refuses_records(cx: &mut TestAppContext) {
    records_setting(true, cx);
    cx.update(|cx| {
        install(scrub(), cx);
        install_without_token(cx);
    });

    let appended = built_in_append(cx, "r1", LOG, json!({"a": 1}))
        .await
        .unwrap_err();
    let read = built_in_read(cx, LOG).await.unwrap_err();
    let direct = cx
        .update(|cx| append("r2".into(), LOG.into(), json!({}), false, cx))
        .await
        .unwrap_err();

    assert_eq!(direct, RecordRefusal::Other(RECORDS_NEED_TOKEN.to_string()));
    assert_eq!(
        appended.detail,
        format!("{HOSTED_LOG}: {RECORDS_NEED_TOKEN}")
    );
    assert!(read.detail.contains(RECORDS_NEED_TOKEN), "{}", read.detail);
    assert!(read.detail.contains(HOSTED_LOG), "{}", read.detail);
    assert!(!read.detail.contains(LOG), "{}", read.detail);
    assert_eq!(RECORDS_NEED_TOKEN, "records need the project token");
}

#[gpui::test]
async fn records_off_is_still_refused_as_off_without_a_token(cx: &mut TestAppContext) {
    records_setting(false, cx);
    cx.update(|cx| {
        install(scrub(), cx);
        install_without_token(cx);
    });

    let appended = built_in_append(cx, "r1", LOG, json!({})).await.unwrap_err();
    let read = built_in_read(cx, LOG).await.unwrap_err();

    assert_eq!(appended.detail, RECORDS_OFF);
    assert_eq!(read.detail, RECORDS_OFF);
}

#[gpui::test]
async fn a_hosted_job_without_the_filter_set_off_still_says_off(cx: &mut TestAppContext) {
    // Records off, nothing installed: the setting alone decides, filter or none.
    records_setting(false, cx);
    let authority = Authority::new();
    authority.install(cx);
    cx.update(|cx| install(scrub(), cx));

    let appended = built_in_append(cx, "r1", LOG, json!({})).await.unwrap_err();

    assert_eq!(appended.detail, RECORDS_OFF);
    assert!(authority.state.received.lock().unwrap().is_empty());
}

#[gpui::test]
async fn a_secret_field_lands_as_secret_and_never_reaches_the_authority(cx: &mut TestAppContext) {
    records_setting(true, cx);
    let authority = Authority::new();
    authority.install(cx);
    cx.update(|cx| install(scrub(), cx));

    let result = built_in_append(
        cx,
        "r1",
        LOG,
        json!({
            "note": format!("token {TOKEN} used"),
            TOKEN: "key",
            "nested": [{"deep": TOKEN}],
        }),
    )
    .await
    .unwrap();

    let lines = authority.lines();
    assert_eq!(lines.len(), 1);
    assert_eq!(
        Value::Object(lines[0].fields.clone()),
        json!({
            "note": "token <secret> used",
            "<secret>": "key",
            "nested": [{"deep": "<secret>"}],
        })
    );
    assert!(!authority.seen().contains(TOKEN), "{}", authority.seen());
    assert!(!result.to_string().contains(TOKEN), "{result}");
    // The job's read gives the stored line back, without the secret.
    let read = built_in_read(cx, LOG).await.unwrap();
    assert!(!read.to_string().contains(TOKEN), "{read}");
    assert_eq!(read["count"], 1);
}

#[gpui::test]
async fn five_concurrent_hosted_appends_land_in_order(cx: &mut TestAppContext) {
    records_setting(true, cx);
    let authority = Authority::new();
    authority.install(cx);
    cx.update(|cx| install(scrub(), cx));

    let appends: Vec<_> = (1..=5)
        .map(|n| {
            cx.update(|cx| {
                append(
                    format!("w{n}"),
                    LOG.to_string(),
                    json!({ "writer": n }),
                    false,
                    cx,
                )
            })
        })
        .collect();
    let mut receipts = Vec::new();
    for append in appends {
        receipts.push(append.await.unwrap());
    }

    let lines = authority.lines();
    assert_eq!(
        lines.iter().map(|line| line.seq).collect::<Vec<_>>(),
        [1, 2, 3, 4, 5]
    );
    // Each append's receipt is the line of its own id.
    for (n, receipt) in receipts.iter().enumerate() {
        let line = lines.iter().find(|line| line.seq == receipt.seq).unwrap();
        assert_eq!(line.id, format!("w{}", n + 1));
        assert_eq!(line.fields["writer"], json!(n + 1));
    }
}

#[gpui::test]
async fn an_unreachable_authority_fails_with_a_scrubbed_cause_and_no_log_name(
    cx: &mut TestAppContext,
) {
    records_setting(true, cx);
    let authority = Authority::new();
    authority.install(cx);
    cx.update(|cx| install(scrub(), cx));
    authority.fail_with(RecordRefusal::Unreachable(format!(
        "pushing {LOG} with {TOKEN} failed: the remote main could not be written"
    )));

    let failure = built_in_append(cx, "r1", LOG, json!({"x": "field value"}))
        .await
        .unwrap_err();

    assert!(
        failure.detail.starts_with(&format!(
            "{HOSTED_LOG}: project repository unreachable: pushing {HOSTED_LOG} with <secret> failed"
        )),
        "{}",
        failure.detail
    );
    assert!(
        failure
            .detail
            .contains("the remote main could not be written"),
        "{}",
        failure.detail
    );
    assert!(!failure.detail.contains(TOKEN), "{}", failure.detail);
    assert!(!failure.detail.contains(LOG), "{}", failure.detail);
    assert!(
        !failure.detail.contains("field value"),
        "{}",
        failure.detail
    );
    assert!(authority.lines().is_empty());
}

#[gpui::test]
async fn a_local_job_without_a_filter_stores_fields_as_given(cx: &mut TestAppContext) {
    records_setting(true, cx);
    let authority = Authority::new();
    authority.install(cx);
    assert!(cx.update(|cx| write_filter(cx)).is_none());

    built_in_append(cx, "r1", LOG, json!({"note": TOKEN, TOKEN: [TOKEN]}))
        .await
        .unwrap();

    assert_eq!(
        Value::Object(authority.lines()[0].fields.clone()),
        json!({"note": TOKEN, TOKEN: [TOKEN]})
    );
}

#[gpui::test]
async fn a_failure_on_a_local_job_names_the_log(cx: &mut TestAppContext) {
    records_setting(true, cx);
    let authority = Authority::new();
    authority.install(cx);
    authority.fail_with(RecordRefusal::Unreachable("offline".to_string()));

    let failure = built_in_append(cx, "r1", LOG, json!({})).await.unwrap_err();

    assert_eq!(
        failure.detail,
        format!("{LOG}: project repository unreachable: offline")
    );
}

#[gpui::test]
async fn a_hosted_read_equals_a_local_read_on_fields_without_secrets(cx: &mut TestAppContext) {
    records_setting(true, cx);
    let authority = Authority::new();
    authority.install(cx);
    for n in 1..=3 {
        built_in_append(
            cx,
            &format!("r{n}"),
            LOG,
            json!({"n": n, "text": "plain", "list": ["a", {"b": true}]}),
        )
        .await
        .unwrap();
    }

    let local = lines_read(cx).await.unwrap();
    cx.update(|cx| install(scrub(), cx));
    let hosted = lines_read(cx).await.unwrap();

    assert_eq!(local.len(), 3);
    assert_eq!(local, hosted);
}
