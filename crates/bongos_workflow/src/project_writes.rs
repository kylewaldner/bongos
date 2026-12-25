//! The seams through which a workflow writes to the project: documents landed in a task's
//! folder, and items pushed onto a queue.
//!
//! The sinks are set as globals while `workflows.project_writes` is true. With no sink set, every
//! write is refused "project writes are off" and nothing is written. The filter scrubs what lands:
//! secrets in document content, and the text a write puts in logs and results.
//!
//! Record logs have their own seams: [`RecordSink`] appends a line and [`RecordsSource`] reads
//! logs and the project file at a commit. With no record sink set, an append is refused
//! [`RecordRefusal::Off`].

use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_project_repo_model::documents::{DocumentFolder, DocumentPath, TaskFolder};
use bongos_project_repo_model::records::LogName;
use bongos_workflow_model::NodeKey;
use chrono::{DateTime, Utc};
use gpui::{App, Global, Task};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Why a write is refused while no sink is set.
pub const PROJECT_WRITES_OFF: &str = "project writes are off";

/// Why a record append is refused while records are off.
pub const RECORDS_OFF: &str = "records are off (workflows.records)";

/// Why a queue push is refused on a hosted job whose project writes are on but whose pools are
/// off: the queues are served by the pools, which register nothing while `pools.enabled` is off.
pub const POOLS_OFF: &str =
    "queue pushes need the pools, which are off on this job (pools.enabled)";

/// One document a node writes.
#[derive(Debug, Clone, PartialEq)]
pub struct DocumentWrite {
    pub run: String,
    pub node: NodeKey,
    pub attempt: u32,
    pub path: DocumentPath,
    pub folder: DocumentFolder,
    pub task_folder: TaskFolder,
    /// The document's bytes: text, or an image.
    pub content: Vec<u8>,
    /// The commit the run read the document at; `None` for a new document.
    pub base_commit: Option<String>,
}

impl DocumentWrite {
    /// The id of the change this write lands as: [`change_id`] of its run, node and attempt.
    pub fn change_id(&self) -> String {
        change_id(&self.run, &self.node, self.attempt)
    }
}

/// The id of the change the document written by `key` of `run` in `attempt` lands as: `doc-` and
/// 32 hex digits of a hash of the three, so it is stable per run, node and attempt and uses only
/// letters, digits, `-` and `_` within 64 characters, as the project repository requires.
pub fn change_id(run: &str, key: &NodeKey, attempt: u32) -> String {
    use sha2::{Digest as _, Sha256};
    let mut hash = Sha256::new();
    for part in [run, &key.to_string(), &attempt.to_string()] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    let digest = hash.finalize();
    let hex: String = digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("doc-{hex}")
}

/// A document that landed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentReceipt {
    pub path: String,
    pub commit: String,
    /// Whether the write replaced an existing document.
    pub replaced: bool,
}

/// Why a document was not written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DocumentRefusal {
    Off,
    /// The path is not a valid document path.
    Path(String),
    TooLarge,
    Symlink,
    /// The document changed since the run read it.
    Conflict {
        path: String,
    },
    Other(String),
}

impl std::fmt::Display for DocumentRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Off => f.write_str(PROJECT_WRITES_OFF),
            Self::Path(reason) => write!(f, "invalid document path: {reason}"),
            Self::TooLarge => f.write_str("document too large"),
            Self::Symlink => f.write_str("document path is a symlink"),
            Self::Conflict { path } => write!(f, "document changed since it was read: {path}"),
            Self::Other(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for DocumentRefusal {}

/// Where a document change stands, for recovery after a crash.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentWriteState {
    Open,
    Landed,
    Abandoned,
    Unknown,
}

/// Lands documents through the project repository.
pub trait DocumentSink {
    /// The change must land under `request.change_id()`: the recovery `state()` query after a
    /// relaunch asks for that id.
    fn write(
        &self,
        request: DocumentWrite,
        cx: &mut App,
    ) -> Task<Result<DocumentReceipt, DocumentRefusal>>;

    /// Where the change `change_id` stands.
    fn state(&self, change_id: &str, cx: &mut App) -> Task<DocumentWriteState>;
}

/// The documents view a run was started with: the main commit its documents folders were read at,
/// and after each of the run's own writes the commit that write landed at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentsView {
    pub commit: String,
}

/// One file of a documents folder: its path relative to the folder, and its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderFile {
    pub rel: String,
    pub content: Vec<u8>,
}

/// Reads documents folders of the project repository at its main commit.
pub trait DocumentsSource {
    /// The current main commit. An error is the message of a failed read.
    fn main_commit(&self) -> Result<String, String>;
    /// The files of `<folder>/documents/` at `commit`; empty when the folder has none yet.
    fn read_folder(&self, commit: &str, folder: &TaskFolder) -> Result<Vec<FolderFile>, String>;
}

/// One item a node pushes onto a queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepPush {
    pub queue: String,
    pub fields: BTreeMap<String, String>,
    pub before: Vec<String>,
    pub after: Vec<String>,
    /// Area tags the item's change touches, as given.
    #[serde(default)]
    pub areas: Vec<String>,
    /// Path globs or files the item's change touches, as given.
    #[serde(default)]
    pub paths: Vec<String>,
    pub unattended: bool,
    pub by: String,
}

/// What a step names to push: the queue, the fields and the lists, as given.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueuePushArgs {
    pub queue: String,
    pub fields: BTreeMap<String, String>,
    pub before: Vec<String>,
    pub after: Vec<String>,
    pub areas: Vec<String>,
    pub paths: Vec<String>,
}

/// What a push did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StepPushReceipt {
    /// A new item.
    Added { item: String },
    /// Folded into an item already on the queue.
    Folded { item: String },
}

/// Why an item was not pushed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StepPushRefusal {
    Off,
    Refused { reason: String },
}

impl StepPushRefusal {
    pub fn reason(&self) -> String {
        self.to_string()
    }
}

impl std::fmt::Display for StepPushRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Off => f.write_str(PROJECT_WRITES_OFF),
            Self::Refused { reason } => f.write_str(reason),
        }
    }
}

impl std::error::Error for StepPushRefusal {}

/// Pushes items onto queues.
pub trait QueuePushSink {
    fn push(
        &self,
        request: StepPush,
        cx: &mut App,
    ) -> Task<Result<StepPushReceipt, StepPushRefusal>>;
}

/// One line a node appends to a record log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordAppend {
    /// The log's name, as the workflow wrote it; the sink refuses an invalid one [`RecordRefusal::Name`].
    pub log: String,
    /// The line's fields: a JSON object (anything else is refused [`RecordRefusal::NotObject`]).
    pub fields: Value,
    /// The request id, stable across retries of one append so the line lands at most once.
    pub id: String,
}

/// A record line that landed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordReceipt {
    /// The line's position in its log, from 1.
    pub seq: u64,
    pub at: DateTime<Utc>,
}

/// Why a record was not appended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecordRefusal {
    /// `workflows.records` is off, or no record sink is set.
    Off,
    /// The log name is not valid; the text is the rule it broke.
    Name(String),
    /// The fields, the whole line or the log's day segment are over their size limits; the text
    /// is the whole message, naming the log and how far over (`record too large for "<log>":
    /// <n> bytes, limit <limit> (workflows.record_limit_bytes)`), and never a field value.
    TooLarge(String),
    /// The fields are not a JSON object.
    NotObject,
    /// The project already has the most logs it may have.
    TooManyLogs,
    /// The append lost more races to other writes than it tolerates; nothing landed.
    Contended,
    /// The project repository could not be reached; the text says why.
    Unreachable(String),
    Other(String),
}

impl std::fmt::Display for RecordRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Off => f.write_str(RECORDS_OFF),
            Self::Name(rule) => f.write_str(rule),
            Self::TooLarge(message) => f.write_str(message),
            Self::NotObject => f.write_str("record fields are not an object"),
            Self::TooManyLogs => write!(f, "too many record logs (at most 100)"),
            Self::Contended => f.write_str("record log is contended, nothing was appended"),
            Self::Unreachable(cause) => write!(f, "project repository unreachable: {cause}"),
            Self::Other(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for RecordRefusal {}

/// Appends record lines through the project repository.
pub trait RecordSink {
    /// The line must land at most once per `request.id`: a retry of the same id returns the
    /// receipt of the line already landed.
    fn append(
        &self,
        request: RecordAppend,
        cx: &mut App,
    ) -> Task<Result<RecordReceipt, RecordRefusal>>;

    /// The receipt of the line that landed for the request id `id`, or `None` when none did.
    fn state(&self, id: &str, cx: &mut App) -> Task<Option<RecordReceipt>>;
}

/// Reads record logs and the project file of the project repository.
pub trait RecordsSource {
    /// The current main commit. An error is the message of a failed read.
    fn main_commit(&self, cx: &mut App) -> Task<Result<String, String>>;
    /// The texts of the segments of the log `name` at `commit`, oldest segment first; empty when
    /// the log has none.
    fn read_log(
        &self,
        commit: &str,
        name: &LogName,
        cx: &mut App,
    ) -> Task<Result<Vec<String>, String>>;
    /// The text of the project file at `commit`, or `None` when the commit has none.
    fn project_file(&self, commit: &str, cx: &mut App) -> Task<Result<Option<String>, String>>;
}

/// Scrubs what a write lands or logs.
pub trait HostedWriteFilter {
    /// `content` with its secrets removed, before it lands.
    fn document_content(&self, content: String) -> String;
    /// `text` with its secrets removed, for a log or a result.
    fn text(&self, text: &str) -> String;
    /// The label of the document at `index` in text a person reads: `<document N>`.
    fn document_label(&self, index: usize) -> String {
        format!("<document {index}>")
    }
    /// `fields` with every string, object keys and values at any depth, passed through
    /// [`Self::text`].
    fn record_fields(&self, fields: Value) -> Value {
        match fields {
            Value::String(text) => Value::String(self.text(&text)),
            Value::Array(items) => Value::Array(
                items
                    .into_iter()
                    .map(|item| self.record_fields(item))
                    .collect(),
            ),
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .map(|(key, value)| (self.text(&key), self.record_fields(value)))
                    .collect(),
            ),
            other => other,
        }
    }
}

/// `text` with every whole occurrence of each name of `names` (`(name, label)`) replaced by its
/// label, longest name first, left to right; a replacement is never matched again. An occurrence
/// counts only where the characters on either side are not ASCII letters, digits, `-` or `_`,
/// so the task folder `a` never touches "abandoned". Empty names are skipped.
pub fn replace_names(text: &str, names: &[(String, String)]) -> String {
    let mut names: Vec<&(String, String)> =
        names.iter().filter(|(name, _)| !name.is_empty()).collect();
    names.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.0.cmp(&b.0)));
    let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while at < text.len() {
        let found = names.iter().find(|(name, _)| {
            text[at..].starts_with(name.as_str())
                && !text[..at].chars().next_back().is_some_and(word)
                && !text[at + name.len()..].chars().next().is_some_and(word)
        });
        match found {
            Some((name, label)) => {
                out.push_str(label);
                at += name.len();
            }
            None => {
                let next = text[at..].chars().next().map_or(1, char::len_utf8);
                out.push_str(&text[at..at + next]);
                at += next;
            }
        }
    }
    out
}

#[derive(Default)]
struct ProjectWrites {
    documents: Option<Arc<dyn DocumentSink>>,
    queue: Option<Arc<dyn QueuePushSink>>,
    view_source: Option<Arc<dyn DocumentsSource>>,
    filter: Option<Arc<dyn HostedWriteFilter>>,
    records: Option<Arc<dyn RecordSink>>,
    records_source: Option<Arc<dyn RecordsSource>>,
}

impl Global for ProjectWrites {}

/// Lands documents through `sink` from now on.
pub fn set_document_sink(sink: Arc<dyn DocumentSink>, cx: &mut App) {
    cx.default_global::<ProjectWrites>().documents = Some(sink);
}

/// No sink: a document write is refused [`PROJECT_WRITES_OFF`].
pub fn clear_document_sink(cx: &mut App) {
    if cx.has_global::<ProjectWrites>() {
        cx.global_mut::<ProjectWrites>().documents = None;
    }
}

pub fn document_sink(cx: &App) -> Option<Arc<dyn DocumentSink>> {
    cx.try_global::<ProjectWrites>()
        .and_then(|writes| writes.documents.clone())
}

/// Reads documents views through `source` from now on.
pub fn set_documents_source(source: Arc<dyn DocumentsSource>, cx: &mut App) {
    cx.default_global::<ProjectWrites>().view_source = Some(source);
}

/// No source: runs start with no documents view.
pub fn clear_documents_source(cx: &mut App) {
    if cx.has_global::<ProjectWrites>() {
        cx.global_mut::<ProjectWrites>().view_source = None;
    }
}

pub fn documents_source(cx: &App) -> Option<Arc<dyn DocumentsSource>> {
    cx.try_global::<ProjectWrites>()
        .and_then(|writes| writes.view_source.clone())
}

/// Pushes queue items through `sink` from now on.
pub fn set_queue_push_sink(sink: Arc<dyn QueuePushSink>, cx: &mut App) {
    cx.default_global::<ProjectWrites>().queue = Some(sink);
}

/// No sink: a queue push is refused [`PROJECT_WRITES_OFF`].
pub fn clear_queue_push_sink(cx: &mut App) {
    if cx.has_global::<ProjectWrites>() {
        cx.global_mut::<ProjectWrites>().queue = None;
    }
}

pub fn queue_push_sink(cx: &App) -> Option<Arc<dyn QueuePushSink>> {
    cx.try_global::<ProjectWrites>()
        .and_then(|writes| writes.queue.clone())
}

/// Appends record lines through `sink` from now on.
pub fn set_record_sink(sink: Arc<dyn RecordSink>, cx: &mut App) {
    cx.default_global::<ProjectWrites>().records = Some(sink);
}

/// No sink: a record append is refused [`RECORDS_OFF`].
pub fn clear_record_sink(cx: &mut App) {
    if cx.has_global::<ProjectWrites>() {
        cx.global_mut::<ProjectWrites>().records = None;
    }
}

pub fn record_sink(cx: &App) -> Option<Arc<dyn RecordSink>> {
    cx.try_global::<ProjectWrites>()
        .and_then(|writes| writes.records.clone())
}

/// Reads record logs through `source` from now on.
pub fn set_records_source(source: Arc<dyn RecordsSource>, cx: &mut App) {
    cx.default_global::<ProjectWrites>().records_source = Some(source);
}

/// No source: record logs cannot be read.
pub fn clear_records_source(cx: &mut App) {
    if cx.has_global::<ProjectWrites>() {
        cx.global_mut::<ProjectWrites>().records_source = None;
    }
}

pub fn records_source(cx: &App) -> Option<Arc<dyn RecordsSource>> {
    cx.try_global::<ProjectWrites>()
        .and_then(|writes| writes.records_source.clone())
}

/// Scrubs what writes land and log through `filter` from now on.
pub fn set_write_filter(filter: Arc<dyn HostedWriteFilter>, cx: &mut App) {
    cx.default_global::<ProjectWrites>().filter = Some(filter);
}

pub fn clear_write_filter(cx: &mut App) {
    if cx.has_global::<ProjectWrites>() {
        cx.global_mut::<ProjectWrites>().filter = None;
    }
}

pub fn write_filter(cx: &App) -> Option<Arc<dyn HostedWriteFilter>> {
    cx.try_global::<ProjectWrites>()
        .and_then(|writes| writes.filter.clone())
}

/// Writes a document through the sink, or refuses it while none is set.
pub fn write_document(
    request: DocumentWrite,
    cx: &mut App,
) -> Task<Result<DocumentReceipt, DocumentRefusal>> {
    match document_sink(cx) {
        Some(sink) => sink.write(request, cx),
        None => Task::ready(Err(DocumentRefusal::Off)),
    }
}

/// Pushes a queue item through the sink, or refuses it while none is set.
pub fn push_queue_item(
    request: StepPush,
    cx: &mut App,
) -> Task<Result<StepPushReceipt, StepPushRefusal>> {
    match queue_push_sink(cx) {
        Some(sink) => sink.push(request, cx),
        None => Task::ready(Err(StepPushRefusal::Off)),
    }
}

/// Appends a record line through the sink, or refuses it while none is set.
pub fn append_record(
    request: RecordAppend,
    cx: &mut App,
) -> Task<Result<RecordReceipt, RecordRefusal>> {
    match record_sink(cx) {
        Some(sink) => sink.append(request, cx),
        None => Task::ready(Err(RecordRefusal::Off)),
    }
}
