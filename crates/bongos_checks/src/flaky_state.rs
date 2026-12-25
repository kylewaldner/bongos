//! The rows of the flaky test registry in the project's state store, as `kv` rows: the recent
//! outcomes of a test signature, the proof behind each registry change, the sightings and
//! changes still owed to the fix queue, and the repeat runs of an item that is closing. History,
//! proof and closing rows are exported with the rest of the checks state; pending rows stay
//! local.

use anyhow::{Context as _, Result};
use bongos_project_repo::{StateRead, StateTx};
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// The recent outcomes of a test signature, by signature.
pub const HISTORY_NAMESPACE: &str = "checks.flaky.history";
/// The proof behind a registry change, by `<signature>/<change kind>`.
pub const PROOF_NAMESPACE: &str = "checks.flaky.proof";
/// Sightings and registry changes still owed to the fix queue, by signature; never exported.
pub const PENDING_NAMESPACE: &str = "checks.flaky.pending";
/// The repeat runs of an item that is closing, by signature.
pub const CLOSING_NAMESPACE: &str = "checks.flaky.closing";
/// The project runs a fix item's test is watched through, by signature.
pub const WATCH_NAMESPACE: &str = "checks.flaky.watch";
/// The history entries appended since the store was seeded, in one row: kept only in a branch
/// job's throwaway store, whose seeding writes the row; a store without it keeps no journal.
pub const APPENDED_NAMESPACE: &str = "checks.flaky.appended";
const APPENDED_KEY: &str = "entries";

/// The history entries appended to a seeded store, in the order they were appended.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppendedRow {
    #[serde(default)]
    pub entries: Vec<bongos_checks_model::bundle::HistoryEntry>,
}

/// The outcomes of a signature, newest last; `true` means the test flaked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryRow {
    pub outcomes: Vec<bool>,
}

/// What a registry change does to a test's entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Add,
    Relink,
    Remove,
}

impl ChangeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ChangeKind::Add => "add",
            ChangeKind::Relink => "relink",
            ChangeKind::Remove => "remove",
        }
    }
}

/// The key of the proof of a change of `kind` to `signature`.
pub fn proof_key(signature: &str, kind: ChangeKind) -> String {
    format!("{signature}/{}", kind.as_str())
}

/// The records behind a registry change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProofRow {
    /// The change kind, as [`ChangeKind::as_str`].
    pub change: String,
    pub record_ids: Vec<String>,
    /// An RFC 3339 timestamp.
    pub at: String,
    /// The check and key of the entry the change is to, byte for byte.
    #[serde(default)]
    pub check: String,
    #[serde(default)]
    pub key: String,
    /// The fix queue item the entry names after the change (an add or a relink).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
}

/// The task and run of a sighting folded into a later row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EarlierLabel {
    pub task: String,
    pub run: Option<String>,
    pub run_name: Option<String>,
}

/// A sighting or a registry change that has not reached the fix queue yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingRow {
    /// `sighting`, `add`, `relink` or `remove`.
    pub kind: String,
    pub check: String,
    pub key: String,
    pub group: Option<String>,
    pub task: String,
    pub run: Option<String>,
    /// How the sighting names a project run's subject in place of a task name ("run r1 of
    /// workflow verify"); `None` for a task's record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_name: Option<String>,
    pub evidence: String,
    /// The evidence of earlier sightings of the signature folded into this row before their
    /// own were filed, oldest first; each is filed before `evidence`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier: Vec<String>,
    /// How each sighting of `earlier` names its task or run, by evidence id, so it is filed with
    /// its own label and not this row's.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub earlier_labels: BTreeMap<String, EarlierLabel>,
    pub first_time: bool,
    pub note: Option<String>,
    pub queue: Option<String>,
    /// Why the last attempt failed.
    pub error: Option<String>,
    /// The fix queue item the sighting was filed as, once it was; a retry then files nothing
    /// again and only finishes the registry change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// The change the registry change was sent as a pull request in, while that request is
    /// open; the row waits for it instead of sending another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent: Option<String>,
}

pub use bongos_checks_model::flaky::{SliceOf, WatchRow};

/// What the repeats behind a closing row were made of.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClosingSource {
    /// Repeat runs of a task's check.
    #[default]
    Tasks,
    /// Passes of project runs, counted by a watch row.
    ProjectRuns,
}

impl ClosingSource {
    fn is_tasks(&self) -> bool {
        *self == ClosingSource::Tasks
    }
}

/// The repeat runs of a closing item.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClosingRow {
    pub record_ids: Vec<String>,
    /// The attempts of the item when the repeats started.
    pub attempts: u32,
    /// The fix queue item the repeats close.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// The change the entry's removal was sent as a pull request in, while that request is
    /// open; the closer waits for it instead of sending another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent: Option<String>,
    /// What the records are of; a row written before project runs counted reads as `Tasks`.
    #[serde(default, skip_serializing_if = "ClosingSource::is_tasks")]
    pub source: ClosingSource,
}

fn encode<T: Serialize>(namespace: &str, key: &str, row: &T) -> Result<toml::Value> {
    toml::Value::try_from(row).with_context(|| format!("serializing the row {key} of {namespace}"))
}

fn decode<T: DeserializeOwned>(namespace: &str, key: &str, value: toml::Value) -> Result<T> {
    value
        .try_into()
        .with_context(|| format!("reading the row {key} of {namespace}"))
}

fn put<T: Serialize>(tx: &mut StateTx, namespace: &str, key: &str, row: &T) -> Result<()> {
    let value = encode(namespace, key, row)?;
    tx.kv(namespace).put(key, value)
}

fn get<T: DeserializeOwned>(read: &StateRead, namespace: &str, key: &str) -> Result<Option<T>> {
    read.kv(namespace)
        .get(key)?
        .map(|value| decode(namespace, key, value))
        .transpose()
}

fn get_in<T: DeserializeOwned>(tx: &mut StateTx, namespace: &str, key: &str) -> Result<Option<T>> {
    tx.kv(namespace)
        .get(key)?
        .map(|value| decode(namespace, key, value))
        .transpose()
}

fn scan<T: DeserializeOwned>(read: &StateRead, namespace: &str) -> Result<Vec<(String, T)>> {
    read.kv(namespace)
        .scan("")?
        .into_iter()
        .map(|(key, value)| Ok((key.clone(), decode(namespace, &key, value)?)))
        .collect()
}

fn scan_in<T: DeserializeOwned>(tx: &mut StateTx, namespace: &str) -> Result<Vec<(String, T)>> {
    tx.kv(namespace)
        .scan("")?
        .into_iter()
        .map(|(key, value)| Ok((key.clone(), decode(namespace, &key, value)?)))
        .collect()
}

/// Writes the history of `signature`.
pub fn put_history(tx: &mut StateTx, signature: &str, row: &HistoryRow) -> Result<()> {
    put(tx, HISTORY_NAMESPACE, signature, row)
}

pub fn get_history(read: &StateRead, signature: &str) -> Result<Option<HistoryRow>> {
    get(read, HISTORY_NAMESPACE, signature)
}

pub fn get_history_in(tx: &mut StateTx, signature: &str) -> Result<Option<HistoryRow>> {
    get_in(tx, HISTORY_NAMESPACE, signature)
}

pub fn delete_history(tx: &mut StateTx, signature: &str) -> Result<()> {
    tx.kv(HISTORY_NAMESPACE).delete(signature)
}

pub fn scan_history(read: &StateRead) -> Result<Vec<(String, HistoryRow)>> {
    scan(read, HISTORY_NAMESPACE)
}

pub fn scan_history_in(tx: &mut StateTx) -> Result<Vec<(String, HistoryRow)>> {
    scan_in(tx, HISTORY_NAMESPACE)
}

/// Writes the proof of a change of `kind` to `signature`.
pub fn put_proof(
    tx: &mut StateTx,
    signature: &str,
    kind: ChangeKind,
    row: &ProofRow,
) -> Result<()> {
    put(tx, PROOF_NAMESPACE, &proof_key(signature, kind), row)
}

pub fn get_proof(read: &StateRead, signature: &str, kind: ChangeKind) -> Result<Option<ProofRow>> {
    get(read, PROOF_NAMESPACE, &proof_key(signature, kind))
}

pub fn get_proof_in(
    tx: &mut StateTx,
    signature: &str,
    kind: ChangeKind,
) -> Result<Option<ProofRow>> {
    get_in(tx, PROOF_NAMESPACE, &proof_key(signature, kind))
}

pub fn delete_proof(tx: &mut StateTx, signature: &str, kind: ChangeKind) -> Result<()> {
    tx.kv(PROOF_NAMESPACE).delete(&proof_key(signature, kind))
}

/// Every proof row, by its `<signature>/<change kind>` key.
pub fn scan_proof(read: &StateRead) -> Result<Vec<(String, ProofRow)>> {
    scan(read, PROOF_NAMESPACE)
}

pub fn scan_proof_in(tx: &mut StateTx) -> Result<Vec<(String, ProofRow)>> {
    scan_in(tx, PROOF_NAMESPACE)
}

/// Writes the pending row of `signature`.
pub fn put_pending(tx: &mut StateTx, signature: &str, row: &PendingRow) -> Result<()> {
    put(tx, PENDING_NAMESPACE, signature, row)
}

pub fn get_pending(read: &StateRead, signature: &str) -> Result<Option<PendingRow>> {
    get(read, PENDING_NAMESPACE, signature)
}

pub fn get_pending_in(tx: &mut StateTx, signature: &str) -> Result<Option<PendingRow>> {
    get_in(tx, PENDING_NAMESPACE, signature)
}

pub fn delete_pending(tx: &mut StateTx, signature: &str) -> Result<()> {
    tx.kv(PENDING_NAMESPACE).delete(signature)
}

pub fn scan_pending(read: &StateRead) -> Result<Vec<(String, PendingRow)>> {
    scan(read, PENDING_NAMESPACE)
}

pub fn scan_pending_in(tx: &mut StateTx) -> Result<Vec<(String, PendingRow)>> {
    scan_in(tx, PENDING_NAMESPACE)
}

/// Writes the closing row of `signature`.
pub fn put_closing(tx: &mut StateTx, signature: &str, row: &ClosingRow) -> Result<()> {
    put(tx, CLOSING_NAMESPACE, signature, row)
}

pub fn get_closing(read: &StateRead, signature: &str) -> Result<Option<ClosingRow>> {
    get(read, CLOSING_NAMESPACE, signature)
}

pub fn get_closing_in(tx: &mut StateTx, signature: &str) -> Result<Option<ClosingRow>> {
    get_in(tx, CLOSING_NAMESPACE, signature)
}

pub fn delete_closing(tx: &mut StateTx, signature: &str) -> Result<()> {
    tx.kv(CLOSING_NAMESPACE).delete(signature)
}

pub fn scan_closing(read: &StateRead) -> Result<Vec<(String, ClosingRow)>> {
    scan(read, CLOSING_NAMESPACE)
}

pub fn scan_closing_in(tx: &mut StateTx) -> Result<Vec<(String, ClosingRow)>> {
    scan_in(tx, CLOSING_NAMESPACE)
}

/// Writes the watch row of `signature`.
pub fn put_watch(tx: &mut StateTx, signature: &str, row: &WatchRow) -> Result<()> {
    put(tx, WATCH_NAMESPACE, signature, row)
}

pub fn get_watch(read: &StateRead, signature: &str) -> Result<Option<WatchRow>> {
    get(read, WATCH_NAMESPACE, signature)
}

pub fn delete_watch(tx: &mut StateTx, signature: &str) -> Result<()> {
    tx.kv(WATCH_NAMESPACE).delete(signature)
}

pub fn scan_watch(read: &StateRead) -> Result<Vec<(String, WatchRow)>> {
    scan(read, WATCH_NAMESPACE)
}

pub fn scan_watch_in(tx: &mut StateTx) -> Result<Vec<(String, WatchRow)>> {
    scan_in(tx, WATCH_NAMESPACE)
}

/// Writes the journal of appended history entries; once written, every append is journaled.
pub fn put_appended(tx: &mut StateTx, row: &AppendedRow) -> Result<()> {
    put(tx, APPENDED_NAMESPACE, APPENDED_KEY, row)
}

/// The journal of appended history entries; `None` in a store that keeps none.
pub fn get_appended(read: &StateRead) -> Result<Option<AppendedRow>> {
    get(read, APPENDED_NAMESPACE, APPENDED_KEY)
}

pub fn get_appended_in(tx: &mut StateTx) -> Result<Option<AppendedRow>> {
    get_in(tx, APPENDED_NAMESPACE, APPENDED_KEY)
}
