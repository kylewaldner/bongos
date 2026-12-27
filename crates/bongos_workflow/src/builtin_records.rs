//! The shipped `record-append` and `record-read` program nodes: append one line to a record log
//! of the project, and read lines back, through the record seams of [`crate::project_writes`].
//!
//! `record-append` takes `with.name` (the log) and exactly one of `fields` (a table: string values
//! are templates, other values are kept) or `json` (a template that must render to a JSON
//! object). Its result carries `record`, `{ seq, at }` of the line that landed.
//!
//! `record-read` takes `with.name` and at most one of `last` (the newest n lines) or `since` (an
//! RFC 3339 time; lines at or after it). Both is refused. Its result carries `records`, a list of
//! `{ seq, at, fields }` oldest first, and their `count`; an empty log gives an empty list and 0.
//!
//! Everything stays behind `workflows.records`: with the setting off, or no sink (source) set, the
//! node fails "records are off". A refusal of the sink fails the node `RecordRefused`, or
//! `RecordContended` for [`RecordRefusal::Contended`]; the log's name and the reason are in the
//! detail. On a hosted job (a write filter is set) the strings of the fields are scrubbed before
//! the sink sees them, and every failure detail names the log `<record log>`, never its fields,
//! except a too-large refusal, which names the log as the filter's `text` gives it. The size of
//! `fields` is checked against `workflows.record_limit_bytes`, read at each append.
//!
//! A line has an id ([`record_id`]) derived from the run, the node, the attempt and the log name,
//! which the sink uses to land it once. After a crash [`BuiltinNode::recover`] marks the node: its
//! next try asks the sink `state(id)` first and finishes with the receipt of a line that landed,
//! and appends once otherwise.
//!
//! [`append`] and [`read`] are the paths the built-ins and the engine's
//! [`WorkflowEngine::append_record`] and [`WorkflowEngine::read_records`] share.
//!
//! [`WorkflowEngine::append_record`]: crate::engine::WorkflowEngine::append_record
//! [`WorkflowEngine::read_records`]: crate::engine::WorkflowEngine::read_records

use std::sync::{Arc, Mutex, PoisonError};

use bongos_project_repo_model::records::{LogName, Query, RecordLine, check_size_with};
use bongos_workflow_model::{Failure, FailureReason, NodeKey};
use chrono::{DateTime, Utc};
use futures::StreamExt as _;
use futures::channel::oneshot;
use gpui::{App, AsyncApp, Task};
use serde_json::{Map, Value, json};
use settings::Settings as _;

use crate::builtin_document_write::attempt_of_dir;
use crate::builtin_nodes::{BuiltinNode, BuiltinNodes, BuiltinStart};
use crate::builtin_run::{Tries, binding, failure, invalid, node_with};
use crate::dispatch_program::expand_with;
use crate::project_writes::{
    RECORDS_OFF, RecordAppend, RecordReceipt, RecordRefusal, record_sink, records_source,
    replace_names, write_filter,
};
use crate::runtime::Finish;
use crate::settings::record_fields_limit;

/// The `use` name of the append node.
pub const RECORD_APPEND_USE: &str = bongos_workflow_model::validate::RECORD_APPEND;
/// The `use` name of the read node.
pub const RECORD_READ_USE: &str = bongos_workflow_model::validate::RECORD_READ;

/// What a hosted job's failure calls a record log.
pub const HOSTED_LOG: &str = "<record log>";

/// The id of the line `key` of `run` appends to the log `name` in `attempt`: a v5 uuid of the
/// four, stable across retries and restarts, so the sink lands the line once.
pub fn record_id(run: &str, key: &NodeKey, attempt: u32, name: &str) -> String {
    let mut bytes = Vec::new();
    for part in [run, &key.to_string(), &attempt.to_string(), name] {
        bytes.extend_from_slice(&(part.len() as u64).to_le_bytes());
        bytes.extend_from_slice(part.as_bytes());
    }
    uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, &bytes).to_string()
}

/// Whether `workflows.records` is on.
fn records_on(cx: &App) -> bool {
    crate::WorkflowsSettings::try_get(cx).is_some_and(|settings| settings.records)
}

/// Appends one line to the log `log` through the sink as the request `id`. With `check_landed`
/// the sink is asked first whether a line of that id already landed, and its receipt is the
/// answer when so (the retry of an append a crash interrupted).
///
/// On a hosted job the strings of `fields` are scrubbed first. Refused [`RecordRefusal::Off`]
/// with the setting off or no sink, and [`RecordRefusal::NotObject`] for fields that are not a
/// JSON object, before the sink is asked.
pub fn append(
    id: String,
    log: String,
    fields: Value,
    check_landed: bool,
    cx: &mut App,
) -> Task<Result<RecordReceipt, RecordRefusal>> {
    let sink = match (records_on(cx), record_sink(cx)) {
        (true, Some(sink)) => sink,
        _ => return Task::ready(Err(RecordRefusal::Off)),
    };
    if !fields.is_object() {
        return Task::ready(Err(RecordRefusal::NotObject));
    }
    let filter = write_filter(cx);
    // Measured on the fields as given, before any scrubbing, so a local and a hosted job refuse
    // alike, against `workflows.record_limit_bytes` as it is now. A log name that does not parse
    // is the sink's to refuse.
    if let Ok(name) = LogName::parse(&log)
        && let Err(message) = check_size_with(&name, &fields, record_fields_limit(cx))
    {
        // The message names the log and the size, never a field; a hosted job scrubs it.
        let message = match &filter {
            Some(filter) => filter.text(&message),
            None => message,
        };
        return Task::ready(Err(RecordRefusal::TooLarge(message)));
    }
    let fields = match filter {
        Some(filter) => filter.record_fields(fields),
        None => fields,
    };
    cx.spawn(async move |cx| {
        if check_landed && let Some(receipt) = cx.update(|cx| sink.state(&id, cx)).await {
            return Ok(receipt);
        }
        cx.update(|cx| sink.append(RecordAppend { log, fields, id }, cx))
            .await
    })
}

/// The lines of the log `name` that `query` selects at `now`, oldest first. An error is why they
/// could not be read, naming the log; with the setting off or no source set it is
/// [`RECORDS_OFF`].
pub async fn read(
    name: &LogName,
    query: Query,
    now: DateTime<Utc>,
    cx: &AsyncApp,
) -> Result<Vec<RecordLine>, String> {
    let source = cx.update(|cx| {
        if records_on(cx) {
            records_source(cx)
        } else {
            None
        }
    });
    let Some(source) = source else {
        return Err(RECORDS_OFF.to_string());
    };
    crate::records_read::read(source.as_ref(), name, query, now, cx).await
}

/// `{ seq, at, fields }` of each line, as a result carries them.
pub fn lines_value(lines: &[RecordLine]) -> Value {
    Value::Array(
        lines
            .iter()
            .map(|line| {
                json!({
                    "seq": line.seq,
                    "at": line.at,
                    "fields": line.fields,
                })
            })
            .collect(),
    )
}

/// What a person reads of a failure: with a write filter set (a hosted job) the log's name reads
/// `<record log>` and the text is scrubbed; with none, as it is.
fn shown(cx: &App, name: &str, detail: String) -> String {
    match write_filter(cx) {
        Some(filter) => filter.text(&replace_names(
            &detail,
            &[(name.to_string(), HOSTED_LOG.to_string())],
        )),
        None => detail,
    }
}

/// What a refusal of an append reads as, for the built-in's failure and the agent tool alike.
pub fn refusal_text(name: &str, refusal: &RecordRefusal, cx: &App) -> String {
    let detail = match refusal {
        RecordRefusal::Off => refusal.to_string(),
        // The message names the log itself (scrubbed on a hosted job, never relabeled) and the
        // sizes, never a field.
        RecordRefusal::TooLarge(message) => {
            return match write_filter(cx) {
                Some(filter) => filter.text(message),
                None => message.clone(),
            };
        }
        other => format!("{name}: {other}"),
    };
    shown(cx, name, detail)
}

/// What a log name that does not parse reads as.
pub fn name_error_text(name: &str, error: &str, cx: &App) -> String {
    shown(cx, name, format!("{name}: {error}"))
}

/// What an error of [`read`] reads as: it names the log.
pub fn read_error_text(name: &str, error: String, cx: &App) -> String {
    let detail = if error == RECORDS_OFF || error.contains(name) {
        error
    } else {
        format!("{name}: {error}")
    };
    shown(cx, name, detail)
}

fn refusal_failure(key: &NodeKey, name: &str, refusal: &RecordRefusal, cx: &App) -> Failure {
    let reason = match refusal {
        RecordRefusal::Contended => FailureReason::RecordContended,
        _ => FailureReason::RecordRefused,
    };
    failure(reason, key, refusal_text(name, refusal, cx))
}

/// One line a try asks to append.
pub struct AppendRequest {
    pub key: NodeKey,
    pub id: String,
    pub name: String,
    pub fields: Value,
    pub check_landed: bool,
}

/// One read a try asks for.
pub struct ReadRequest {
    pub key: NodeKey,
    pub name: String,
    pub query: Query,
    pub now: DateTime<Utc>,
}

/// What the built-ins ask the app to do.
pub enum RecordJob {
    Append {
        request: AppendRequest,
        reply: oneshot::Sender<Result<Value, Failure>>,
    },
    Read {
        request: ReadRequest,
        reply: oneshot::Sender<Result<Value, Failure>>,
    },
}

/// Hands a job to whoever runs it on the app's thread.
pub type Submit = Arc<dyn Fn(RecordJob) + Send + Sync>;

/// Where the built-ins read the time.
pub type Now = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// Registers the `record-append` and `record-read` built-ins. Their jobs run on the app's thread,
/// in order.
pub fn register(cx: &mut App) {
    let (sender, mut receiver) = futures::channel::mpsc::unbounded::<RecordJob>();
    let submit: Submit = Arc::new(move |job| {
        sender.unbounded_send(job).ok();
    });
    let now: Now = Arc::new(Utc::now);
    for kind in [Kind::Append, Kind::Read] {
        BuiltinNodes::register(
            kind.use_name(),
            Arc::new(RecordNode::new(kind, submit.clone(), now.clone())),
            cx,
        );
    }
    cx.spawn(async move |cx| {
        while let Some(job) = receiver.next().await {
            let task = cx.update(|cx| handle(job, cx));
            task.await;
        }
    })
    .detach();
}

/// Runs one job and replies with its outcome.
pub fn handle(job: RecordJob, cx: &mut App) -> Task<()> {
    match job {
        RecordJob::Append { request, reply } => {
            let AppendRequest {
                key,
                id,
                name,
                fields,
                check_landed,
            } = request;
            let appending = append(id, name.clone(), fields, check_landed, cx);
            cx.spawn(async move |cx| {
                let outcome = match appending.await {
                    Ok(receipt) => Ok(json!({
                        "record": { "seq": receipt.seq, "at": receipt.at }
                    })),
                    Err(refusal) => Err(cx.update(|cx| refusal_failure(&key, &name, &refusal, cx))),
                };
                reply.send(outcome).ok();
            })
        }
        RecordJob::Read { request, reply } => {
            let ReadRequest {
                key,
                name,
                query,
                now,
            } = request;
            cx.spawn(async move |cx| {
                let outcome = match LogName::parse(&name) {
                    Err(error) => Err(cx.update(|cx| {
                        let text = name_error_text(&name, &error.to_string(), cx);
                        failure(FailureReason::RecordRefused, &key, text)
                    })),
                    Ok(log) => match read(&log, query, now, cx).await {
                        Ok(lines) => Ok(json!({
                            "records": lines_value(&lines),
                            "count": lines.len(),
                        })),
                        Err(error) => Err(cx.update(|cx| {
                            let text = read_error_text(&name, error, cx);
                            failure(FailureReason::RecordRefused, &key, text)
                        })),
                    },
                };
                reply.send(outcome).ok();
            })
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Append,
    Read,
}

impl Kind {
    fn use_name(self) -> &'static str {
        match self {
            Kind::Append => RECORD_APPEND_USE,
            Kind::Read => RECORD_READ_USE,
        }
    }
}

/// The `record-append` and `record-read` built-ins.
pub struct RecordNode {
    kind: Kind,
    submit: Submit,
    now: Now,
    tries: Tries,
    /// The nodes an earlier process left unfinished: their next append asks the sink first.
    recovering: Arc<Mutex<Vec<(String, NodeKey)>>>,
}

impl RecordNode {
    /// The `record-append` built-in.
    pub fn append(submit: Submit) -> Self {
        Self::new(Kind::Append, submit, Arc::new(Utc::now))
    }

    /// The `record-read` built-in, which reads the time from `now`.
    pub fn read(submit: Submit, now: Now) -> Self {
        Self::new(Kind::Read, submit, now)
    }

    fn new(kind: Kind, submit: Submit, now: Now) -> Self {
        Self {
            kind,
            submit,
            now,
            tries: Tries::default(),
            recovering: Arc::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn wait_finished(&self, count: usize) -> Vec<Finish> {
        self.tries.wait_for(count)
    }

    fn expanded(start: &BuiltinStart<'_>) -> Result<toml::Table, Failure> {
        let binding = binding(start)?;
        let mut scope = crate::task_link::prompt_scope(&binding.inputs);
        crate::dispatch_agent::add_results(
            &mut scope,
            start.state,
            start.binding.map(|binding| binding.attempt_dir.as_path()),
        );
        expand_with(node_with(start)?, &scope, true)
            .map_err(|error| invalid(start.key, format!("`with` cannot be expanded: {error}")))
    }

    fn name(key: &NodeKey, with: &toml::Table) -> Result<String, Failure> {
        with.get("name")
            .ok_or_else(|| invalid(key, "`with.name` is required"))?
            .as_str()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .ok_or_else(|| invalid(key, "`with.name` must be the name of a record log"))
    }

    fn plan_append(&self, start: &BuiltinStart<'_>) -> Result<AppendRequest, Failure> {
        let key = start.key;
        let with = Self::expanded(start)?;
        let name = Self::name(key, &with)?;
        let fields = match (with.get("fields"), with.get("json")) {
            (Some(toml::Value::Table(table)), None) => {
                let map: Map<String, Value> = table
                    .iter()
                    .map(|(field, value)| (field.clone(), json_of(value)))
                    .collect();
                Value::Object(map)
            }
            (Some(_), None) => return Err(invalid(key, "`with.fields` must be a table")),
            // Text that is not JSON is no object: the append refuses it NotObject.
            (None, Some(toml::Value::String(text))) => {
                serde_json::from_str(text).unwrap_or(Value::Null)
            }
            (None, Some(_)) => return Err(invalid(key, "`with.json` must be text")),
            _ => {
                return Err(invalid(
                    key,
                    "a record-append node takes exactly one of `with.fields` and `with.json`",
                ));
            }
        };
        let attempt = attempt_of_dir(&binding(start)?.attempt_dir);
        let id = record_id(start.run, key, attempt, &name);
        let check_landed = {
            let mut recovering = self
                .recovering
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let before = recovering.len();
            recovering.retain(|(run, node)| !(run == start.run && node == key));
            recovering.len() != before
        };
        Ok(AppendRequest {
            key: key.clone(),
            id,
            name,
            fields,
            check_landed,
        })
    }
    fn plan_read(&self, start: &BuiltinStart<'_>) -> Result<ReadRequest, Failure> {
        let key = start.key;
        let with = Self::expanded(start)?;
        let name = Self::name(key, &with)?;
        let last = match with.get("last") {
            None => None,
            Some(toml::Value::Integer(n)) => Some(
                usize::try_from(*n)
                    .map_err(|_| invalid(key, "`with.last` must be a whole number"))?,
            ),
            Some(toml::Value::String(text)) => Some(
                text.trim()
                    .parse::<usize>()
                    .map_err(|_| invalid(key, "`with.last` must be a whole number"))?,
            ),
            Some(_) => return Err(invalid(key, "`with.last` must be a whole number")),
        };
        let since = match with.get("since") {
            None => None,
            Some(toml::Value::String(text)) => Some(
                DateTime::parse_from_rfc3339(text.trim())
                    .map_err(|error| {
                        invalid(
                            key,
                            format!("`with.since` must be an RFC 3339 time: {error}"),
                        )
                    })?
                    .with_timezone(&Utc),
            ),
            Some(_) => return Err(invalid(key, "`with.since` must be an RFC 3339 time")),
        };
        let query = match (last, since) {
            (Some(_), Some(_)) => {
                return Err(invalid(
                    key,
                    "a record-read node takes at most one of `with.last` and `with.since`",
                ));
            }
            (Some(n), None) => Query::last(n).map_err(|error| invalid(key, error))?,
            (None, Some(since)) => Query::Since(since),
            (None, None) => Query::default(),
        };
        Ok(ReadRequest {
            key: key.clone(),
            name,
            query,
            now: (self.now)(),
        })
    }
}

/// A `with` value as JSON: text and everything else as it is, a date as its text.
fn json_of(value: &toml::Value) -> Value {
    match value {
        toml::Value::String(text) => Value::String(text.clone()),
        toml::Value::Integer(n) => json!(n),
        toml::Value::Float(n) => json!(n),
        toml::Value::Boolean(b) => json!(b),
        toml::Value::Datetime(at) => Value::String(at.to_string()),
        toml::Value::Array(items) => Value::Array(items.iter().map(json_of).collect()),
        toml::Value::Table(table) => Value::Object(
            table
                .iter()
                .map(|(key, item)| (key.clone(), json_of(item)))
                .collect(),
        ),
    }
}

impl BuiltinNode for RecordNode {
    fn start(&self, start: BuiltinStart<'_>) -> Result<(), Failure> {
        let id = (start.run.to_string(), start.key.clone(), start.try_number);
        let submit = self.submit.clone();
        let handed = |key: &NodeKey| {
            failure(
                FailureReason::ServiceUnavailable,
                key,
                "the record could not be handed to the app",
            )
        };
        match self.kind {
            Kind::Append => {
                let request = self.plan_append(&start)?;
                self.tries.spawn(id, move |_, _| {
                    let key = request.key.clone();
                    let (reply, answer) = oneshot::channel();
                    submit(RecordJob::Append { request, reply });
                    futures::executor::block_on(answer).map_err(|_| handed(&key))?
                })
            }
            Kind::Read => {
                let request = self.plan_read(&start)?;
                self.tries.spawn(id, move |_, _| {
                    let key = request.key.clone();
                    let (reply, answer) = oneshot::channel();
                    submit(RecordJob::Read { request, reply });
                    futures::executor::block_on(answer).map_err(|_| handed(&key))?
                })
            }
        }
    }

    fn poll(&self) -> Vec<Finish> {
        self.tries.poll()
    }

    fn stop(&self, tries: &[(String, NodeKey)]) {
        self.tries.stop(tries);
    }

    fn recover(&self, run: &str, keys: &[NodeKey]) {
        if self.kind != Kind::Append {
            return;
        }
        let mut recovering = self
            .recovering
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for key in keys {
            recovering.push((run.to_string(), key.clone()));
        }
    }
}
