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
//! again; once complete for the handoff, later refreshes publish nothing.

use anyhow::{Context as _, Result, anyhow};
use bongos_authority::github::ExecutorRetryWaiter;
use bongos_inbox_model::maildir;
use bongos_inbox_model::remote::{self, PUBLISHED_MARKER, Publish, PublishMarker, RemoteItem};
use bongos_project_repo::{
    AUTHORITY_NAMESPACE, AfterRefresh, AfterRefreshHooks, Decision, ProjectRepo, RecordWrite,
    RefreshReport, RetryWaiter, SharedState, SharedWrites, StateWriter, swap_with_retry,
};
use bongos_project_repo_model::authority::{EngineId, RecordKey, RetryPolicy};
use futures::FutureExt as _;
use futures::future::Shared;
use gpui::{BackgroundExecutor, Task};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

/// What a [`RemoteInbox`] works on.
pub struct RemoteInboxConfig {
    /// The inbox maildir.
    pub root: PathBuf,
    pub state: Arc<dyn SharedState>,
    /// The project's state store, which keeps the publish marker.
    pub writer: Arc<StateWriter>,
    pub machine: EngineId,
    pub handoff: u64,
    pub retry: RetryPolicy,
    pub waiter: Arc<dyn RetryWaiter>,
    pub executor: BackgroundExecutor,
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
}

impl RemoteInbox {
    pub fn new(config: RemoteInboxConfig) -> Self {
        RemoteInbox {
            config: Arc::new(config),
            last: Mutex::new(None),
        }
    }

    /// The inbox of `repo` in the maildir `root`, under the authority system opened for it;
    /// `None` when that system writes the shared state in the project's own transaction.
    pub fn for_project(
        repo: &ProjectRepo,
        root: PathBuf,
        executor: BackgroundExecutor,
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
            state,
            writer,
            machine: system.engine_id().clone(),
            handoff: system.record().handoff,
            retry: repo.retry_policy(&RetryPolicy::default()),
            waiter: Arc::new(ExecutorRetryWaiter(executor.clone())),
            executor,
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
        let changed = report.changed.clone();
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
            if let Err(error) = deliver(&config, &changed).await {
                log::warn!("project {project_id}: delivering remote inbox items: {error:#}");
            }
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
    if !marker.complete {
        for item in remote::local_items(&config.root)? {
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
        if done.failed.is_empty() {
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
    let known = remote::known_ids(&config.root)?;
    let wanted: Vec<RecordKey> = keys
        .iter()
        .filter(|key| matches!(key, RecordKey::Inbox(id) if !known.contains(id)))
        .cloned()
        .collect();
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let fresh = config.state.read_fresh(&wanted).await?;
    maildir::ensure_layout(&config.root)?;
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
        delivered.push(remote::deliver_remote(&config.root, id, &item)?);
    }
    Ok(delivered)
}

/// The remote inboxes of the projects opened under a remote authority, run by the one global
/// [`AfterRefresh`] hook [`init`] registers for the project each refresh names.
pub struct RemoteInboxes {
    root: Mutex<Option<PathBuf>>,
    inboxes: Mutex<BTreeMap<String, Arc<RemoteInbox>>>,
}

static GLOBAL_INBOXES: RemoteInboxes = RemoteInboxes {
    root: Mutex::new(None),
    inboxes: Mutex::new(BTreeMap::new()),
};

impl RemoteInboxes {
    pub fn global() -> &'static Self {
        &GLOBAL_INBOXES
    }

    /// Runs the inbox of `repo` after each refresh of its cache, while its authority writes the
    /// shared state on a remote. Answers whether it does.
    pub fn open(&self, repo: &ProjectRepo, executor: BackgroundExecutor) -> Result<bool> {
        let Some(root) = self.root.lock().clone() else {
            return Ok(false);
        };
        let Some(inbox) = RemoteInbox::for_project(repo, root, executor)? else {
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
}

struct GlobalHook;

impl AfterRefresh for GlobalHook {
    fn name(&self) -> &str {
        "publish and deliver inbox items"
    }

    fn after_refresh(&self, project_id: &str, report: &RefreshReport) {
        let inbox = RemoteInboxes::global()
            .inboxes
            .lock()
            .get(project_id)
            .cloned();
        if let Some(inbox) = inbox {
            inbox.after_refresh(project_id, report);
        }
    }
}

/// Registers the global hook running [`RemoteInboxes`] with the maildir `root`.
pub fn init(root: PathBuf) {
    let mut known = RemoteInboxes::global().root.lock();
    if known.replace(root).is_none() {
        AfterRefreshHooks::global().register(Arc::new(GlobalHook));
    }
}

#[cfg(test)]
#[path = "remote_tests.rs"]
mod tests;
