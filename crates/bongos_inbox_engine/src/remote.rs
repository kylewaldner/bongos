//! The inbox under a remote authority (see [`bongos_inbox_model::remote`]). After each
//! successful refresh of a project's cache, [`RemoteInbox`] publishes the local items once per
//! handoff and delivers the remote items the refresh reported changed.
//!
//! Each local item is written to `inbox/<id>` expecting the record absent; when another machine
//! published that id first the swap is lost, read again, and this machine's copy is added to the
//! record as its note. Each item published is recorded in the marker `inbox-published` of the
//! authority's `kv` namespace (with the handoff number) right after its write, so a crash
//! between the two finds the record already holds this machine's copy and only marks it. A
//! failed publish leaves the item unmarked and the marker incomplete, so the next refresh tries
//! again. Once complete for the handoff, later refreshes publish nothing, unless the setting
//! `github_lanes.enabled` is on: then every refresh publishes the local items not in the
//! marker's set, which only grows.

use anyhow::{Context as _, Result, anyhow};
use bongos_authority::github::ExecutorRetryWaiter;
use bongos_inbox_model::maildir;
use bongos_inbox_model::remote::{self, PUBLISHED_MARKER, Publish, PublishMarker, RemoteItem};
use bongos_project_repo::{
    AUTHORITY_NAMESPACE, AfterRefresh, AuthorityDropped, Decision, ProjectHooks, ProjectRepo,
    RecordWrite, RefreshReport, RetryWaiter, SharedState, SharedWrites, StateWriter,
    swap_with_retry,
};
use bongos_project_repo_model::authority::{EngineId, RecordKey, RetryPolicy};
use futures::FutureExt as _;
use futures::future::Shared;
use gpui::{App, BackgroundExecutor, Global, Task};
use parking_lot::Mutex;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

/// What a [`RemoteInbox`] works on.
pub struct RemoteInboxConfig {
    /// The inbox maildir.
    pub root: PathBuf,
    /// The project this inbox publishes for; items of other projects stay local.
    pub project: String,
    pub state: Arc<dyn SharedState>,
    /// The project's state store, which keeps the publish marker.
    pub writer: Arc<StateWriter>,
    pub machine: EngineId,
    pub handoff: u64,
    pub retry: RetryPolicy,
    pub waiter: Arc<dyn RetryWaiter>,
    pub executor: BackgroundExecutor,
    /// Publish after every refresh the local items not in the marker's set, even once the marker
    /// is complete (the user setting `github_lanes.enabled`). Off: publish stops at `complete`.
    pub publish_after_complete: bool,
}

/// What one publish did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Published {
    /// The ids written now or found written by this machine, in order.
    pub published: Vec<String>,
    /// The ids whose publish failed; they are tried again at the next refresh.
    pub failed: Vec<String>,
    /// Every publishable item is published at this handoff.
    pub complete: bool,
}

/// The publish and delivery of one project's inbox, as an [`AfterRefresh`] hook of its cache.
pub struct RemoteInbox {
    config: Arc<RemoteInboxConfig>,
    /// The run started last; it waits for the one before it.
    last: Mutex<Option<Shared<Task<()>>>>,
    /// The remote items whose delivery failed (the read of the record, or the write into the
    /// maildir), tried again at each later refresh whether or not the record changed.
    undelivered: Arc<Mutex<HashSet<RecordKey>>>,
}

impl RemoteInbox {
    pub fn new(config: RemoteInboxConfig) -> Self {
        RemoteInbox {
            config: Arc::new(config),
            last: Mutex::new(None),
            undelivered: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// The remote items whose delivery failed and waits for the next refresh.
    pub fn undelivered(&self) -> Vec<RecordKey> {
        self.undelivered.lock().iter().cloned().collect()
    }

    /// The inbox of `repo` in the maildir `root`, under the authority system opened for it;
    /// `None` when that system writes the shared state in the project's own transaction.
    pub fn for_project(
        repo: &ProjectRepo,
        root: PathBuf,
        executor: BackgroundExecutor,
        publish_after_complete: bool,
    ) -> Result<Option<RemoteInbox>> {
        let system = repo
            .opened_authority()
            .ok_or_else(|| anyhow!("no authority system is open for {}", repo.location().id))?;
        let SharedWrites::Remote(state) = system.shared() else {
            return Ok(None);
        };
        let writer = repo
            .state()
            .and_then(|state| state.writer())
            .cloned()
            .ok_or_else(|| anyhow!("this project is open in another bongos process"))?;
        Ok(Some(RemoteInbox::new(RemoteInboxConfig {
            root,
            project: repo.location().id.clone(),
            state,
            writer,
            machine: system.engine_id().clone(),
            handoff: system.record().handoff,
            retry: repo.retry_policy(&RetryPolicy::default()),
            waiter: Arc::new(ExecutorRetryWaiter(executor.clone())),
            executor,
            publish_after_complete,
        })))
    }

    /// The publish marker of this handoff.
    pub fn marker(&self) -> Result<PublishMarker> {
        read_marker(&self.config)
    }

    /// Publishes the local items not published yet at this handoff.
    pub async fn publish(&self) -> Result<Published> {
        publish(&self.config).await
    }

    /// Delivers the remote items among `keys` that the maildir does not hold yet.
    pub async fn deliver(&self, keys: &[RecordKey]) -> Result<Vec<PathBuf>> {
        deliver(&self.config, keys).await
    }

    /// Resolves once every run started so far has ended.
    pub async fn settled(&self) {
        let last = self.last.lock().clone();
        if let Some(last) = last {
            last.await;
        }
    }
}

impl AfterRefresh for RemoteInbox {
    fn name(&self) -> &str {
        "publish and deliver inbox items"
    }

    fn after_refresh(&self, project_id: &str, report: &RefreshReport) {
        let config = self.config.clone();
        let project_id = project_id.to_string();
        let mut wanted = report.changed.clone();
        let undelivered = self.undelivered.clone();
        for key in undelivered.lock().iter() {
            if !wanted.contains(key) {
                wanted.push(key.clone());
            }
        }
        let mut last = self.last.lock();
        let previous = last.take();
        let task = self.config.executor.spawn(async move {
            if let Some(previous) = previous {
                previous.await;
            }
            match publish(&config).await {
                Ok(published) if !published.failed.is_empty() => log::warn!(
                    "project {project_id}: {} inbox items were not published; retrying at the next refresh",
                    published.failed.len()
                ),
                Ok(_) => {}
                Err(error) => {
                    log::warn!("project {project_id}: publishing the inbox: {error:#}")
                }
            }
            let mut failed = Vec::new();
            if let Err(error) = deliver_tracked(&config, &wanted, &mut failed).await {
                log::warn!(
                    "project {project_id}: delivering remote inbox items: {error:#}; retrying at the next refresh"
                );
            }
            let mut undelivered = undelivered.lock();
            for key in &wanted {
                undelivered.remove(key);
            }
            undelivered.extend(failed);
        });
        *last = Some(task.shared());
    }
}

fn read_marker(config: &RemoteInboxConfig) -> Result<PublishMarker> {
    let stored = config
        .writer
        .read(|read| read.kv(AUTHORITY_NAMESPACE).get(PUBLISHED_MARKER))?
        .map(|value| value.try_into::<PublishMarker>())
        .transpose()
        .unwrap_or_else(|error| {
            log::warn!("ignoring an unreadable inbox publish marker: {error}");
            None
        });
    Ok(PublishMarker::for_handoff(stored, config.handoff))
}

fn write_marker(config: &RemoteInboxConfig, marker: &PublishMarker) -> Result<()> {
    let value = toml::Value::try_from(marker).context("serializing the inbox publish marker")?;
    config
        .writer
        .transact(|tx| tx.authority_kv().put(PUBLISHED_MARKER, value))
}

async fn publish(config: &RemoteInboxConfig) -> Result<Published> {
    let mut marker = read_marker(config)?;
    let mut done = Published::default();
    if !marker.complete || config.publish_after_complete {
        for item in remote::local_items(&config.root, &config.project)? {
            if item.machine_only || marker.items.contains(&item.id) {
                continue;
            }
            let Ok(key) = RecordKey::Inbox(item.id.clone()).validated() else {
                log::warn!(
                    "inbox item {} stays local: its name is not a record name",
                    item.id
                );
                continue;
            };
            match publish_one(config, &key, &item).await {
                Ok(()) => {
                    marker.items.insert(item.id.clone());
                    write_marker(config, &marker)?;
                    done.published.push(item.id);
                }
                Err(error) => {
                    log::warn!("publishing inbox item {}: {error:#}", item.id);
                    done.failed.push(item.id);
                }
            }
        }
        if done.failed.is_empty() && !marker.complete {
            marker.complete = true;
            write_marker(config, &marker)?;
        }
    }
    done.complete = marker.complete;
    Ok(done)
}

async fn publish_one(
    config: &RemoteInboxConfig,
    key: &RecordKey,
    item: &remote::LocalItem,
) -> Result<()> {
    let mut refused = None;
    swap_with_retry(
        config.state.as_ref(),
        std::slice::from_ref(key),
        |fresh| {
            let found = fresh.get(key).map(|record| record.body.as_str());
            match remote::publish(config.machine.as_str(), item, found) {
                Ok(Publish::Write(body)) => Decision::Writes(vec![RecordWrite {
                    key: key.clone(),
                    expected: fresh.version(key),
                    body: Some(body),
                }]),
                Ok(Publish::Done) => Decision::GiveUp,
                Err(error) => {
                    refused = Some(error);
                    Decision::GiveUp
                }
            }
        },
        config.retry,
        config.waiter.as_ref(),
    )
    .await?;
    match refused {
        Some(error) => Err(anyhow!(error)),
        None => Ok(()),
    }
}

async fn deliver(config: &RemoteInboxConfig, keys: &[RecordKey]) -> Result<Vec<PathBuf>> {
    deliver_tracked(config, keys, &mut Vec::new()).await
}

/// [`deliver`], adding to `failed` each wanted key whose delivery did not happen because of an
/// error: all of them when the records cannot be read, the one whose write failed otherwise (the
/// others are still delivered, and the first error is returned).
async fn deliver_tracked(
    config: &RemoteInboxConfig,
    keys: &[RecordKey],
    failed: &mut Vec<RecordKey>,
) -> Result<Vec<PathBuf>> {
    let known = match remote::known_ids(&config.root) {
        Ok(known) => known,
        Err(error) => {
            failed.extend(
                keys.iter()
                    .filter(|key| matches!(key, RecordKey::Inbox(_)))
                    .cloned(),
            );
            return Err(error.into());
        }
    };
    let wanted: Vec<RecordKey> = keys
        .iter()
        .filter(|key| matches!(key, RecordKey::Inbox(id) if !known.contains(id)))
        .cloned()
        .collect();
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let fresh = match config.state.read_fresh(&wanted).await {
        Ok(fresh) => fresh,
        Err(error) => {
            failed.extend(wanted);
            return Err(error);
        }
    };
    if let Err(error) = maildir::ensure_layout(&config.root) {
        failed.extend(wanted);
        return Err(error.into());
    }
    let mut first_error = None;
    let mut delivered = Vec::new();
    for key in &wanted {
        let (RecordKey::Inbox(id), Some(record)) = (key, fresh.get(key)) else {
            continue;
        };
        let item = match RemoteItem::parse(&record.body) {
            Ok(item) => item,
            Err(error) => {
                log::warn!("remote inbox item {id} is not delivered: {error}");
                continue;
            }
        };
        if item.origin == config.machine.as_str() {
            continue;
        }
        match remote::deliver_remote(&config.root, id, &item) {
            Ok(path) => delivered.push(path),
            Err(error) => {
                failed.push(key.clone());
                first_error.get_or_insert(anyhow::Error::from(error));
            }
        }
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(delivered),
    }
}

/// The remote inboxes of the projects opened under a remote authority, run by the one global
/// [`AfterRefresh`] hook [`init`] registers for the project each refresh names.
pub struct RemoteInboxes {
    root: Mutex<Option<PathBuf>>,
    inboxes: Mutex<BTreeMap<String, Arc<RemoteInbox>>>,
}

impl RemoteInboxes {
    fn empty() -> Self {
        Self {
            root: Mutex::new(None),
            inboxes: Mutex::new(BTreeMap::new()),
        }
    }

    /// The remote inboxes of this app, set by [`install`]; `None` before it.
    pub fn global(cx: &App) -> Option<Arc<Self>> {
        cx.try_global::<AppRemoteInboxes>()
            .map(|inboxes| inboxes.0.clone())
    }

    /// Runs the inbox of `repo` after each refresh of its cache, while its authority writes the
    /// shared state on a remote. Answers whether it does.
    ///
    /// `publish_after_complete` is the user setting `github_lanes.enabled`, read by the caller.
    pub fn open(
        &self,
        repo: &ProjectRepo,
        executor: BackgroundExecutor,
        publish_after_complete: bool,
    ) -> Result<bool> {
        let Some(root) = self.root.lock().clone() else {
            return Ok(false);
        };
        let Some(inbox) = RemoteInbox::for_project(repo, root, executor, publish_after_complete)?
        else {
            self.inboxes.lock().remove(&repo.location().id);
            return Ok(false);
        };
        self.inboxes
            .lock()
            .insert(repo.location().id.clone(), Arc::new(inbox));
        Ok(true)
    }

    pub fn close(&self, project_id: &str) {
        self.inboxes.lock().remove(project_id);
    }

    /// Whether an inbox runs for the project `project_id`.
    pub fn is_open(&self, project_id: &str) -> bool {
        self.inboxes.lock().contains_key(project_id)
    }
}

/// The remote inboxes of one app, held by its context.
struct AppRemoteInboxes(Arc<RemoteInboxes>);

impl Global for AppRemoteInboxes {}

/// The hook that runs the inbox of the project each refresh names, in one [`RemoteInboxes`].
struct GlobalHook(Arc<RemoteInboxes>);

impl AfterRefresh for GlobalHook {
    fn name(&self) -> &str {
        "publish and deliver inbox items"
    }

    fn after_refresh(&self, project_id: &str, report: &RefreshReport) {
        let inbox = self.0.inboxes.lock().get(project_id).cloned();
        if let Some(inbox) = inbox {
            inbox.after_refresh(project_id, report);
        }
    }
}

/// Closes the inbox of a project whose authority system is dropped.
struct CloseOnDrop(Arc<RemoteInboxes>);

impl AuthorityDropped for CloseOnDrop {
    fn authority_dropped(&self, project_id: &str) {
        self.0.close(project_id);
    }
}

/// Makes new [`RemoteInboxes`] with the maildir `root`, and registers in `hooks` the hook running
/// them and the hook that closes a project's inbox when its authority system is dropped.
pub fn init(root: PathBuf, hooks: &ProjectHooks) -> Arc<RemoteInboxes> {
    let inboxes = Arc::new(RemoteInboxes::empty());
    *inboxes.root.lock() = Some(root);
    hooks
        .after_refresh
        .push(Arc::new(GlobalHook(inboxes.clone())));
    hooks
        .authority_dropped
        .push(Arc::new(CloseOnDrop(inboxes.clone())));
    inboxes
}

/// [`init`] for this app, once: a second call only replaces the maildir root.
pub fn install(root: PathBuf, hooks: &ProjectHooks, cx: &mut App) {
    if let Some(inboxes) = RemoteInboxes::global(cx) {
        *inboxes.root.lock() = Some(root);
        return;
    }
    let inboxes = init(root, hooks);
    cx.set_global(AppRemoteInboxes(inboxes));
}

#[cfg(test)]
#[path = "remote_tests.rs"]
mod tests;
