//! The local cache of a remote authority's shared state: the project's `state.db`.
//!
//! [`Cache::refresh`] fetches every record ref through [`RemoteStore::fetch_all`], and imports
//! the namespaces whose records changed through each namespace's [`StateExporter::import`],
//! all in one SQLite transaction together with the `fetched` marks of the `authority`
//! namespace (written through [`bongos_project_repo::StateTx::authority_kv`]). Only once that
//! transaction commits do the [`AfterRefresh`] hooks run, once per successful refresh; a failed
//! refresh (a fetch that could not reach the remote, or an import that failed) changes nothing
//! and runs no hook.
//!
//! A namespace's `fetched` mark (key `fetched/<namespace>`) holds the handoff number it was
//! read under, the time it was read and the remote commit of each record of the namespace, so
//! the next refresh imports only namespaces whose records changed. A mark of another handoff
//! number is a leftover of an earlier authority and is discarded when the cache opens.
//!
//! [`Cache::provenance`] says where a namespace's values come from: `Remote { at }` while the
//! last refresh of this cache succeeded and is younger than `fresh_seconds`, otherwise
//! `Cache { at }` (`at` is `None` for a namespace never fetched). A cache is never `Live`.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use bongos_project_repo::{
    AfterRefresh, AfterRefreshHooks, AuthoritySettings, RefreshReport, StateExporter,
    StateExporters, StateWriter, Versioned,
};
use bongos_project_repo_model::authority::{Provenance, RecordKey, UnixSeconds};
use gpui::{BackgroundExecutor, Task};
use serde::{Deserialize, Serialize};
use util::rel_path::{RelPath, RelPathBuf};

use crate::store::RemoteStore;

/// The prefix of the `fetched` marks' keys in the `authority` namespace.
pub const FETCHED_PREFIX: &str = "fetched/";

/// The key of the `fetched` mark of `namespace`.
pub fn fetched_key(namespace: &str) -> String {
    format!("{FETCHED_PREFIX}{namespace}")
}

/// Tells the time. Injected so tests run on a fake clock.
pub trait CacheClock: Send + Sync + 'static {
    fn now(&self) -> UnixSeconds;
}

/// The wall clock.
pub struct SystemCacheClock;

impl CacheClock for SystemCacheClock {
    fn now(&self) -> UnixSeconds {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0)
    }
}

/// Waits between two automatic refreshes. Injected so tests drive the refreshes themselves.
pub trait RefreshTimer: Send + Sync + 'static {
    /// Resolves once `interval` has passed.
    fn wait(&self, interval: Duration) -> Task<()>;
}

/// The timer of an executor.
pub struct ExecutorTimer(pub BackgroundExecutor);

impl RefreshTimer for ExecutorTimer {
    fn wait(&self, interval: Duration) -> Task<()> {
        self.0.timer(interval)
    }
}

/// Which namespace of the cache a record is imported into, and as which file of that
/// namespace's snapshot.
pub trait RecordRoute: Send + Sync + 'static {
    /// Every namespace a record can be routed to.
    fn namespaces(&self) -> Vec<String>;

    /// The namespace and file of `key`; `None` for a record the cache does not keep.
    fn route(&self, key: &RecordKey) -> Option<(String, RelPathBuf)>;

    /// The text of the file `key` is imported as, from the record's `body`: the body itself
    /// unless the namespace's file layout wraps it.
    fn file_text(&self, _key: &RecordKey, body: &str) -> Result<String> {
        Ok(body.to_string())
    }
}

/// The default route, by the namespaces of the app's state exporters:
///
/// - a `queue` record is the file `queues/<name>.toml` of the `queues` exporter, its body as is;
/// - a `trigger` record is an entry of the one file `triggers.toml` of the `triggers.toml`
///   exporter: its body (a trigger's record) under `[trigger.<name>]`, without the marker of a
///   firing in flight, one file per record (the exporter reads them all);
/// - a `pool` or `inbox` record goes to the namespace of that kind's plural (`pools/<name>.toml`,
///   `inbox/<name>.toml`), kept only where an exporter of that namespace is registered.
///
/// Lane and task records are claims, which lanes read fresh from the remote and never from the
/// cache: the `lanes.toml` exporter keeps this machine's own owner and lane records, which a
/// claim cannot stand for, so neither is cached (a handoff to the local authority adopts the
/// claims, [`crate::handoff::hand_over_to_local`]). The meta, handoff and lock records are the
/// engine's own, and a ledger is a chain read with [`RemoteStore::read_ledger`], so none of those
/// is cached either.
pub struct KindRoute;

/// The namespace of the queues exporter.
pub const QUEUES_NAMESPACE: &str = "queues";
/// The namespace of the triggers exporter, and its one file.
pub const TRIGGERS_NAMESPACE: &str = "triggers.toml";
/// The table of the triggers file that holds each trigger's record by name.
const TRIGGER_TABLE: &str = "trigger";

const KIND_NAMESPACES: &[&str] = &[QUEUES_NAMESPACE, "pools", TRIGGERS_NAMESPACE, "inbox"];

/// The text of the triggers file holding the record `body` of trigger `name` (a TOML table),
/// without its `firing` marker.
pub fn trigger_file_text(name: &str, body: &str) -> Result<String> {
    let mut record: toml::Table = body
        .parse()
        .with_context(|| format!("the record of trigger {name} is not a table"))?;
    record.remove("firing");
    let triggers = toml::Table::from_iter([(name.to_string(), toml::Value::Table(record))]);
    let file = toml::Table::from_iter([(TRIGGER_TABLE.to_string(), toml::Value::Table(triggers))]);
    toml::to_string(&file).context("writing the triggers file")
}

impl RecordRoute for KindRoute {
    fn namespaces(&self) -> Vec<String> {
        KIND_NAMESPACES
            .iter()
            .map(|name| name.to_string())
            .collect()
    }

    fn route(&self, key: &RecordKey) -> Option<(String, RelPathBuf)> {
        let (namespace, path) = match key {
            RecordKey::Queue(name) => (QUEUES_NAMESPACE, format!("{QUEUES_NAMESPACE}/{name}.toml")),
            RecordKey::Pool(name) => ("pools", format!("pools/{name}.toml")),
            RecordKey::Trigger(_) => (TRIGGERS_NAMESPACE, TRIGGERS_NAMESPACE.to_string()),
            RecordKey::Inbox(name) => ("inbox", format!("inbox/{name}.toml")),
            RecordKey::Meta
            | RecordKey::Task(_)
            | RecordKey::Lane { .. }
            | RecordKey::Ledger(_)
            | RecordKey::Handoff(_)
            | RecordKey::Lock(_) => return None,
        };
        let path = RelPath::unix(&path).ok()?.to_rel_path_buf();
        Some((namespace.to_string(), path))
    }

    fn file_text(&self, key: &RecordKey, body: &str) -> Result<String> {
        match key {
            RecordKey::Trigger(name) => trigger_file_text(name, body),
            _ => Ok(body.to_string()),
        }
    }
}

/// The `fetched` mark of one namespace.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchedMark {
    /// The handoff number the namespace was read under.
    pub handoff: u64,
    /// When the namespace was read from the remote.
    pub at: UnixSeconds,
    /// The remote commit of each record of the namespace, by ref name.
    pub records: BTreeMap<String, String>,
}

impl FetchedMark {
    fn to_value(&self) -> Result<toml::Value> {
        toml::Value::try_from(self).context("serializing a fetched mark")
    }

    fn from_value(value: toml::Value) -> Result<FetchedMark> {
        value.try_into().context("reading a fetched mark")
    }
}

/// What a successful refresh did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CacheRefresh {
    /// When the remote was read.
    pub at: UnixSeconds,
    /// The namespaces imported again because a record of theirs changed, sorted.
    pub namespaces: Vec<String>,
    /// The records added, changed or removed on the remote since the last refresh, sorted by
    /// ref name.
    pub changed: Vec<RecordKey>,
}

impl CacheRefresh {
    /// The report the [`AfterRefresh`] hooks get.
    pub fn report(&self) -> RefreshReport {
        RefreshReport {
            changed: self.changed.clone(),
            at: Some(self.at),
        }
    }
}

type ExporterSource = Arc<dyn Fn() -> Vec<Arc<dyn StateExporter>> + Send + Sync>;
type HookSource = Arc<dyn Fn() -> Vec<Arc<dyn AfterRefresh>> + Send + Sync>;

/// What a [`Cache`] works on.
#[derive(Clone)]
pub struct CacheConfig {
    /// The project, as the hooks are told.
    pub project_id: String,
    pub store: RemoteStore,
    pub writer: Arc<StateWriter>,
    pub executor: BackgroundExecutor,
    pub clock: Arc<dyn CacheClock>,
    pub route: Arc<dyn RecordRoute>,
    /// How many seconds a fetch counts as read from the remote.
    pub fresh_seconds: u64,
    /// The time between two automatic refreshes.
    pub refresh_interval: Duration,
    exporters: ExporterSource,
    hooks: HookSource,
}

impl CacheConfig {
    /// A cache of `store` in `writer`'s store with the timings of `settings`, the wall clock,
    /// the [`KindRoute`], and the exporters and hooks registered globally (read at each
    /// refresh, so ones registered later are used).
    pub fn new(
        project_id: impl Into<String>,
        store: RemoteStore,
        writer: Arc<StateWriter>,
        settings: &AuthoritySettings,
        executor: BackgroundExecutor,
    ) -> Self {
        CacheConfig {
            project_id: project_id.into(),
            store,
            writer,
            executor,
            clock: Arc::new(SystemCacheClock),
            route: Arc::new(KindRoute),
            fresh_seconds: settings.fresh_seconds,
            refresh_interval: Duration::from_secs(settings.refresh_interval_seconds.max(1)),
            exporters: Arc::new(|| StateExporters::global().all()),
            hooks: Arc::new(|| AfterRefreshHooks::global().all()),
        }
    }

    pub fn with_clock(mut self, clock: Arc<dyn CacheClock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_route(mut self, route: Arc<dyn RecordRoute>) -> Self {
        self.route = route;
        self
    }

    /// Imports through `exporters` instead of the global registry.
    pub fn with_exporters(mut self, exporters: Vec<Arc<dyn StateExporter>>) -> Self {
        self.exporters = Arc::new(move || exporters.clone());
        self
    }

    /// Imports through the exporters `source` answers at each refresh.
    pub fn with_exporter_source(
        mut self,
        source: impl Fn() -> Vec<Arc<dyn StateExporter>> + Send + Sync + 'static,
    ) -> Self {
        self.exporters = Arc::new(source);
        self
    }

    /// Runs the hooks of `hooks` instead of the global registry's.
    pub fn with_hooks(mut self, hooks: &'static AfterRefreshHooks) -> Self {
        self.hooks = Arc::new(move || hooks.all());
        self
    }

    /// Runs `hook` too, after the hooks of the registry, at each successful refresh of this
    /// cache only: a hook of the cache's own project.
    pub fn with_added_hook(mut self, hook: Arc<dyn AfterRefresh>) -> Self {
        let source = self.hooks.clone();
        self.hooks = Arc::new(move || {
            let mut hooks = source();
            hooks.push(hook.clone());
            hooks
        });
        self
    }
}

/// The local cache of a remote authority's shared state. Cloning shares the cache.
#[derive(Clone)]
pub struct Cache {
    inner: Arc<Inner>,
}

struct Inner {
    config: CacheConfig,
    /// Held for the whole of a refresh, so two refreshes never interleave and the second
    /// starts from what the first committed.
    refreshing: futures::lock::Mutex<()>,
    view: parking_lot::Mutex<View>,
}

#[derive(Default)]
struct View {
    marks: HashMap<String, FetchedMark>,
    /// Whether the last refresh of this cache succeeded; false before the first one, so a
    /// mark read from disk on open is shown as cache until a refresh succeeds.
    last_succeeded: bool,
}

/// One namespace's records as fetched.
struct Fetched {
    exporter: Arc<dyn StateExporter>,
    records: BTreeMap<String, (RecordKey, RelPathBuf, Versioned)>,
}

impl Cache {
    /// Opens the cache: reads the `fetched` marks and discards every mark of another handoff
    /// number (or one that cannot be read), so a namespace last read under an earlier
    /// authority counts as never fetched and is imported whole by the next refresh.
    pub fn open(config: CacheConfig) -> Result<Cache> {
        let handoff = config.store.handoff();
        let marks = config.writer.transact(|tx| {
            let mut kept = HashMap::new();
            let found = tx.authority_kv().scan(FETCHED_PREFIX)?;
            for (key, value) in found {
                let namespace = key.strip_prefix(FETCHED_PREFIX).unwrap_or(&key).to_string();
                match FetchedMark::from_value(value) {
                    Ok(mark) if mark.handoff == handoff => {
                        kept.insert(namespace, mark);
                    }
                    Ok(mark) => {
                        log::info!(
                            "discarding the fetched mark of {namespace} from handoff {} (this is {handoff})",
                            mark.handoff
                        );
                        tx.authority_kv().delete(&key)?;
                    }
                    Err(error) => {
                        log::warn!("discarding the fetched mark of {namespace}: {error:#}");
                        tx.authority_kv().delete(&key)?;
                    }
                }
            }
            Ok(kept)
        })?;
        Ok(Cache {
            inner: Arc::new(Inner {
                config,
                refreshing: futures::lock::Mutex::new(()),
                view: parking_lot::Mutex::new(View {
                    marks,
                    last_succeeded: false,
                }),
            }),
        })
    }

    /// Fetches the remote state and imports what changed (see the module docs). Two calls at
    /// once run one after the other; the second fetches again and sees the first's import, so
    /// it reports only what changed since. An error changes nothing local and runs no hook.
    pub async fn refresh(&self) -> Result<CacheRefresh> {
        self.refresh_with(false).await
    }

    /// A refresh that imports every namespace whole, whatever its marks say: the restore of a
    /// remote authority (the state is the remote's records, so every record is imported, not
    /// only the changed ones). The report names every record of the remote the cache keeps,
    /// and every record the marks knew that the remote no longer has.
    pub async fn refresh_whole(&self) -> Result<CacheRefresh> {
        self.refresh_with(true).await
    }

    async fn refresh_with(&self, whole: bool) -> Result<CacheRefresh> {
        let _refreshing = self.inner.refreshing.lock().await;
        match self.inner.refresh(whole).await {
            Ok(refreshed) => {
                self.inner.view.lock().last_succeeded = true;
                let report = refreshed.report();
                for hook in (self.inner.config.hooks)() {
                    hook.after_refresh(&self.inner.config.project_id, &report);
                }
                Ok(refreshed)
            }
            Err(error) => {
                self.inner.view.lock().last_succeeded = false;
                Err(error)
            }
        }
    }

    /// Where the values of `namespace` shown at `now` come from.
    pub fn provenance(&self, namespace: &str, now: UnixSeconds) -> Provenance {
        let view = self.inner.view.lock();
        match view.marks.get(namespace) {
            None => Provenance::Cache { at: None },
            Some(mark)
                if view.last_succeeded
                    && now.saturating_sub(mark.at) < self.inner.config.fresh_seconds =>
            {
                Provenance::Remote { at: mark.at }
            }
            Some(mark) => Provenance::Cache { at: Some(mark.at) },
        }
    }

    /// The `fetched` mark of `namespace`, `None` while it was never fetched at this handoff.
    pub fn fetched(&self, namespace: &str) -> Option<FetchedMark> {
        self.inner.view.lock().marks.get(namespace).cloned()
    }

    /// Refreshes every `refresh_interval` of the config, waiting through `timer` before each
    /// refresh. A failed refresh is logged and the next one runs on time. Dropping the task
    /// stops it.
    pub fn spawn_auto_refresh(&self, timer: Arc<dyn RefreshTimer>) -> Task<()> {
        let cache = self.clone();
        let interval = self.inner.config.refresh_interval;
        self.inner.config.executor.spawn(async move {
            loop {
                timer.wait(interval).await;
                if let Err(error) = cache.refresh().await {
                    log::warn!(
                        "refreshing the cache of project {} failed: {error:#}",
                        cache.inner.config.project_id
                    );
                }
            }
        })
    }
}

impl Inner {
    async fn refresh(&self, whole: bool) -> Result<CacheRefresh> {
        let config = &self.config;
        let records = config
            .store
            .fetch_all()
            .await
            .map_err(anyhow::Error::from)?;
        let at = config.clock.now();
        let handoff = config.store.handoff();

        // The namespaces this cache keeps: the route's, for which an exporter is registered.
        let exporters = (config.exporters)();
        let mut fetched: BTreeMap<String, Fetched> = BTreeMap::new();
        for namespace in config.route.namespaces() {
            let Some(exporter) = exporters
                .iter()
                .find(|exporter| exporter.namespace() == namespace)
            else {
                continue;
            };
            fetched.insert(
                namespace,
                Fetched {
                    exporter: exporter.clone(),
                    records: BTreeMap::new(),
                },
            );
        }
        for (key, mut record) in records {
            let Some((namespace, path)) = config.route.route(&key) else {
                continue;
            };
            if let Some(entry) = fetched.get_mut(&namespace) {
                record.body = config
                    .route
                    .file_text(&key, &record.body)
                    .with_context(|| format!("importing {} into the cache", key.ref_name()))?;
                entry.records.insert(key.ref_name(), (key, path, record));
            }
        }

        let previous = self.view.lock().marks.clone();
        let mut imports = Vec::new();
        let mut marks = HashMap::new();
        let mut changed = BTreeMap::new();
        for (namespace, entry) in &fetched {
            let now: BTreeMap<String, String> = entry
                .records
                .iter()
                .map(|(name, (_, _, record))| (name.clone(), record.version.clone()))
                .collect();
            // A namespace with no mark (never fetched, or its mark was from another handoff) is
            // imported whole even when the remote has no records for it, which clears whatever
            // local state an earlier handoff left behind.
            let unmarked = whole || !previous.contains_key(namespace);
            let before = previous
                .get(namespace)
                .map(|mark| mark.records.clone())
                .unwrap_or_default();
            let moved: Vec<&String> = now
                .iter()
                .filter(|(name, version)| whole || before.get(*name) != Some(*version))
                .map(|(name, _)| name)
                .chain(before.keys().filter(|name| !now.contains_key(*name)))
                .collect();
            if unmarked || !moved.is_empty() {
                for name in moved {
                    // A name read back from a stored mark may not parse; it still counts as
                    // moved (so the namespace is imported), but cannot be reported as a key.
                    match RecordKey::parse_ref(name) {
                        Some(key) => {
                            changed.insert(name.clone(), key);
                        }
                        None => log::warn!(
                            "{name} in the {namespace} mark is not a record of the shared state"
                        ),
                    }
                }
                // An import replaces the namespace's state, so it gets every record, not only
                // the changed ones.
                let files: Vec<(RelPathBuf, String)> = entry
                    .records
                    .values()
                    .map(|(_, path, record)| (path.clone(), record.body.clone()))
                    .collect();
                imports.push((namespace.clone(), entry.exporter.clone(), files));
            }
            marks.insert(
                namespace.clone(),
                FetchedMark {
                    handoff,
                    at,
                    records: now,
                },
            );
        }

        // The import and the marks are one transaction: a failed import writes no mark.
        config.writer.transact(|tx| {
            for (namespace, exporter, files) in &imports {
                exporter
                    .import(tx, files)
                    .with_context(|| format!("importing the remote {namespace} into the cache"))?;
            }
            for (namespace, mark) in &marks {
                tx.authority_kv()
                    .put(&fetched_key(namespace), mark.to_value()?)?;
            }
            Ok(())
        })?;

        self.view.lock().marks.extend(marks);
        Ok(CacheRefresh {
            at,
            namespaces: imports
                .into_iter()
                .map(|(namespace, _, _)| namespace)
                .collect(),
            changed: changed.into_values().collect(),
        })
    }
}
