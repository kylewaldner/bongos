//! The history of quick project search queries. The history ring holds each input; the whole
//! [`QuickQuery`] it was run with is kept beside it in the `project_search_quick` namespace of the
//! key-value store, keyed by the input, for as many inputs as the ring keeps. The storage is
//! generic over the stored type, and find in files keeps its flags with it.

use bongos_minibuffer::HistoryStore;
use bongos_minibuffer_model::HistoryRing;
use bongos_navigation_model::quick::QuickQuery;
use db::kvp::KeyValueStore;
use gpui::{App, AppContext as _, Task, Window};
use serde::{Serialize, de::DeserializeOwned};
use util::ResultExt as _;

use crate::quick::session::QuickSession;

/// The scoped namespace of the key-value store that holds the queries.
pub const NAMESPACE: &str = "project_search_quick";
/// The key of the inputs that have a stored value, newest first. No input is empty, so no input
/// is it.
const INDEX_KEY: &str = "";

/// The value kept for `input` in `namespace`, if there is one.
pub fn read_in<T: DeserializeOwned>(
    kvp: &KeyValueStore,
    namespace: &str,
    input: &str,
) -> Option<T> {
    let json = kvp.scoped(namespace).read(input).log_err().flatten()?;
    serde_json::from_str(&json).log_err()
}

/// Keeps `value` for `input` in `namespace` in the background, and forgets the value of the input
/// the ring of [`bongos_minibuffer_model::HISTORY_CAPACITY`] inputs drops for it. The returned
/// task ends when the write is done; dropping it does not cancel the write.
pub fn write_in<T: Serialize>(
    kvp: &KeyValueStore,
    namespace: &'static str,
    input: &str,
    value: &T,
    cx: &App,
) -> Option<Task<()>> {
    if input.is_empty() {
        return None;
    }
    let kvp = kvp.clone();
    let input = input.to_string();
    let json = serde_json::to_string(value).log_err()?;
    Some(cx.background_spawn(async move {
        let scoped = kvp.scoped(namespace);
        let mut index = scoped
            .read(INDEX_KEY)
            .log_err()
            .flatten()
            .map(|json| HistoryRing::from_json(&json))
            .unwrap_or_default();
        let before = index.entries().to_vec();
        index.push(input.clone());
        for gone in before.iter().filter(|old| !index.entries().contains(old)) {
            scoped.delete(gone.clone()).await.log_err();
        }
        scoped.write(input, json).await.log_err();
        scoped
            .write(INDEX_KEY.to_string(), index.to_json())
            .await
            .log_err();
    }))
}

/// The query `input` was run with, if it was kept.
pub fn read(kvp: &KeyValueStore, input: &str) -> Option<QuickQuery> {
    read_in(kvp, NAMESPACE, input)
}

/// Keeps `query` under its input text, on a confirm. An empty input records nothing. Step 10
/// (quick to buffer) and the replace step call it too.
pub fn record(kvp: &KeyValueStore, query: &QuickQuery, cx: &App) {
    if let Some(task) = write_in(kvp, NAMESPACE, &query.text, query, cx) {
        task.detach();
    }
}

/// Runs when M-p or M-n restores the history entry `entry` into the input of `session`: applies
/// the query kept for it, or leaves the state as it is when none was kept.
pub fn on_entry(session: &QuickSession, entry: &str, window: &mut Window, cx: &mut App) {
    let kvp = HistoryStore::global(cx).kvp().clone();
    if let Some(query) = read(&kvp, entry) {
        session.set_query(query, window, cx);
    }
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;
