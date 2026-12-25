//! The write filter of a hosted job: what a workflow's writes to the project land and log, scrubbed
//! with the job's [`Scrub`] (its secrets and private repository names), the same scrub its
//! evidence is built with.
//!
//! `github prepare` sets it ([`install`]), so it is set on the hosted job only: on the desktop no
//! filter is set and a write lands and reads as it is. A document's content keeps its text but
//! never a secret (`<secret>` in its place); the text of logs, results and refusals is scrubbed
//! of secrets and private repository names too, so none reaches the public workflow host.
//!
//! A record's fields land in the project repository like a document, so they are scrubbed of
//! secrets only: a string key or value at any depth reads `<secret>` in place of a secret, and a
//! repository name in it stays as written (the stored line is project data, and a read gives it
//! back the same). What the job says about the record (a refusal, a failure, a log line) goes
//! through [`HostedWriteFilter::text`] and loses private repository names too.
//!
//! A hosted job with no project token has nothing to land records in or read them from:
//! [`install_without_token`] sets a sink and a source that refuse [`RECORDS_NEED_TOKEN`].

use std::rc::Rc;
use std::sync::{Arc, Mutex};

use bongos_hosted::scrub::Scrub;
use bongos_pools_model::ItemScrub;
use bongos_project_repo_model::records::LogName;
use bongos_workflow::project_writes::{
    HostedWriteFilter, RecordAppend, RecordReceipt, RecordRefusal, RecordSink, RecordsSource,
    set_record_sink, set_records_source, set_write_filter,
};
use gpui::{App, Global, Task};
use serde_json::Value;

/// Why a record append or read is refused on a hosted job with no project token.
pub const RECORDS_NEED_TOKEN: &str = "records need the project token";

/// Scrubs a hosted job's writes with the job's scrub.
pub struct ScrubWriteFilter {
    scrub: Scrub,
}

impl ScrubWriteFilter {
    pub fn new(scrub: Scrub) -> Self {
        Self { scrub }
    }
}

impl HostedWriteFilter for ScrubWriteFilter {
    fn document_content(&self, content: String) -> String {
        self.scrub.secrets(&content)
    }

    fn text(&self, text: &str) -> String {
        self.scrub.text(text)
    }

    fn record_fields(&self, fields: Value) -> Value {
        match fields {
            Value::String(text) => Value::String(self.scrub.secrets(&text)),
            Value::Array(items) => Value::Array(
                items
                    .into_iter()
                    .map(|item| self.record_fields(item))
                    .collect(),
            ),
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .map(|(key, value)| (self.scrub.secrets(&key), self.record_fields(value)))
                    .collect(),
            ),
            other => other,
        }
    }
}

/// The record sink and source of a hosted job with no project token: every append and read is
/// refused [`RECORDS_NEED_TOKEN`], and nothing is written or fetched.
struct NoTokenRecords;

impl RecordSink for NoTokenRecords {
    fn append(&self, _: RecordAppend, _: &mut App) -> Task<Result<RecordReceipt, RecordRefusal>> {
        Task::ready(Err(RecordRefusal::Other(RECORDS_NEED_TOKEN.to_string())))
    }

    fn state(&self, _: &str, _: &mut App) -> Task<Option<RecordReceipt>> {
        Task::ready(None)
    }
}

impl RecordsSource for NoTokenRecords {
    fn main_commit(&self, _: &mut App) -> Task<Result<String, String>> {
        Task::ready(Err(RECORDS_NEED_TOKEN.to_string()))
    }

    fn read_log(&self, _: &str, _: &LogName, _: &mut App) -> Task<Result<Vec<String>, String>> {
        Task::ready(Err(RECORDS_NEED_TOKEN.to_string()))
    }

    fn project_file(&self, _: &str, _: &mut App) -> Task<Result<Option<String>, String>> {
        Task::ready(Err(RECORDS_NEED_TOKEN.to_string()))
    }
}

/// Refuses record appends and reads [`RECORDS_NEED_TOKEN`] from now on. With `workflows.records`
/// off they are still refused as off.
pub fn install_without_token(cx: &mut App) {
    set_record_sink(Arc::new(NoTokenRecords), cx);
    set_records_source(Arc::new(NoTokenRecords), cx);
}

/// Scrubs this process's writes with `scrub` from now on. The text of a queue item is scrubbed
/// of secrets too (through [`item_scrub`]); each observer of [`on_item_scrub`] is told after the
/// slot holds it.
pub fn install(scrub: Scrub, cx: &mut App) {
    let item_scrub: Arc<dyn ItemScrub> = Arc::new(SecretsItemScrub(scrub.clone()));
    set_write_filter(Arc::new(ScrubWriteFilter::new(scrub)), cx);
    let slot = item_scrub_slot(cx);
    slot.set(Some(item_scrub.clone()));
    let observers = std::mem::take(&mut cx.default_global::<ItemScrubObservers>().0);
    let mut kept = Vec::with_capacity(observers.len());
    for observer in observers {
        if observer(&item_scrub, cx) {
            kept.push(observer);
        }
    }
    // Observers added while these ran follow the kept ones; the ones that answered false go.
    let added = std::mem::take(&mut cx.default_global::<ItemScrubObservers>().0);
    kept.extend(added);
    cx.default_global::<ItemScrubObservers>().0 = kept;
}

/// Scrubs the text of a queue item of the hosted job of secrets only: a repository name in a
/// field stays as written, as in a record's fields.
struct SecretsItemScrub(Scrub);

impl ItemScrub for SecretsItemScrub {
    fn text(&self, s: &str) -> String {
        self.0.secrets(s)
    }
}

/// Where this process keeps the scrub of queue items: empty until [`install`], and on the desktop
/// always. Clones share the one slot, so a reader made before `install` sees what it sets.
#[derive(Clone, Default)]
pub struct ItemScrubSlot(Arc<Mutex<Option<Arc<dyn ItemScrub>>>>);

impl Global for ItemScrubSlot {}

impl ItemScrubSlot {
    fn set(&self, scrub: Option<Arc<dyn ItemScrub>>) {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = scrub;
    }

    /// The scrub now, if one is set.
    pub fn get(&self) -> Option<Arc<dyn ItemScrub>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// The slot of this process, made when first asked for.
pub fn item_scrub_slot(cx: &mut App) -> ItemScrubSlot {
    cx.default_global::<ItemScrubSlot>().clone()
}

/// The scrub of queue items now: `None` on the desktop, and on a hosted job before [`install`].
pub fn item_scrub(cx: &App) -> Option<Arc<dyn ItemScrub>> {
    cx.try_global::<ItemScrubSlot>()?.get()
}

/// What is told the item scrub when [`install`] sets it; answers whether to be told again (a
/// `false` drops it, for an observer whose store is gone).
pub type ItemScrubObserver = Rc<dyn Fn(&Arc<dyn ItemScrub>, &mut App) -> bool>;

#[derive(Default)]
struct ItemScrubObservers(Vec<ItemScrubObserver>);

impl Global for ItemScrubObservers {}

/// Tells `observer` the item scrub each time [`install`] sets it (not the scrub already set: read
/// that with [`item_scrub`]).
pub fn on_item_scrub(observer: ItemScrubObserver, cx: &mut App) {
    cx.default_global::<ItemScrubObservers>().0.push(observer);
}
