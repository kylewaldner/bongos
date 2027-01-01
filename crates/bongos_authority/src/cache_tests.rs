use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use bongos_core::time::{FakeClock, Timestamp};
use bongos_project_repo::{
    AUTHORITY_NAMESPACE, AfterRefresh, AuthoritySettings, Git, Identity, Location, ProjectHooks,
    RefSwap, RefreshReport, RetryWaiter, StateApplyHooks, StateError, StateExporter, StateRead,
    StateStore, StateTx, StateWriter,
};
use bongos_project_repo_model::authority::{
    EngineId, Provenance, RecordKey, RetryPolicy, UnixSeconds,
};
use futures::StreamExt as _;
use futures::channel::mpsc;
use futures::executor::block_on;
use futures::future::pending;
use gpui::{Task, TestAppContext};
use parking_lot::Mutex;
use tempfile::TempDir;
use util::rel_path::RelPathBuf;

use crate::cache::{Cache, CacheConfig, FetchedMark, RefreshTimer, fetched_key};
use crate::store::{RecordFile, RemoteConfig, RemoteStore, write_record_commit};

const PROJECT: &str = "project-1";
const START: UnixSeconds = 1_000_000;

struct NoWait;

impl RetryWaiter for NoWait {
    fn jitter(&self) -> f64 {
        0.0
    }
    fn wait(&self, _delay: Duration) -> Task<()> {
        Task::ready(())
    }
}

/// Keeps each file of an import as a `kv` entry of its namespace (file path to body), after
/// clearing the namespace, or fails without writing when `fail`.
struct RecordingExporter {
    namespace: String,
    fail: bool,
    imports: Mutex<Vec<Vec<String>>>,
}

impl RecordingExporter {
    fn new(namespace: &str, fail: bool) -> Arc<Self> {
        Arc::new(RecordingExporter {
            namespace: namespace.to_string(),
            fail,
            imports: Mutex::new(Vec::new()),
        })
    }
}

impl StateExporter for RecordingExporter {
    fn namespace(&self) -> &str {
        &self.namespace
    }

    fn export(&self, _read: &StateRead) -> Result<Vec<(RelPathBuf, String)>> {
        Ok(Vec::new())
    }

    fn import(&self, tx: &mut StateTx, files: &[(RelPathBuf, String)]) -> Result<()> {
        if self.fail {
            bail!("the {} files cannot be read", self.namespace);
        }
        self.imports.lock().push(
            files
                .iter()
                .map(|(path, _)| path.as_unix_str().to_string())
                .collect(),
        );
        tx.kv(&self.namespace).clear()?;
        for (path, body) in files {
            tx.kv(&self.namespace)
                .put(path.as_unix_str(), toml::Value::String(body.clone()))?;
        }
        Ok(())
    }
}

/// Counts its runs and sends each report.
struct RecordingHook {
    runs: Mutex<Vec<(String, RefreshReport)>>,
    sender: mpsc::UnboundedSender<RefreshReport>,
}

impl AfterRefresh for RecordingHook {
    fn name(&self) -> &str {
        "recording"
    }

    fn after_refresh(&self, project_id: &str, report: &RefreshReport) {
        self.runs
            .lock()
            .push((project_id.to_string(), report.clone()));
        self.sender.unbounded_send(report.clone()).ok();
    }
}

/// A timer whose waits end only when the test ticks it.
struct FakeTimer {
    executor: gpui::BackgroundExecutor,
    ticks: Arc<futures::lock::Mutex<mpsc::UnboundedReceiver<()>>>,
    intervals: Mutex<Vec<Duration>>,
}

impl RefreshTimer for FakeTimer {
    fn wait(&self, interval: Duration) -> Task<()> {
        self.intervals.lock().push(interval);
        let ticks = self.ticks.clone();
        self.executor.spawn(async move {
            if ticks.lock().await.next().await.is_none() {
                pending::<()>().await;
            }
        })
    }
}

fn settings() -> AuthoritySettings {
    AuthoritySettings {
        enabled: true,
        retry_default: RetryPolicy::default(),
        fresh_seconds: 10,
        refresh_interval_seconds: 60,
        max_writes_per_minute: 6,
    }
}

/// A bare remote, a seeding repository, the engine's local repository and its state store,
/// all in one fresh temporary folder.
struct Fixture {
    root: TempDir,
    git: Git,
    remote: PathBuf,
    seed: PathBuf,
    writer: Arc<StateWriter>,
    clock: Arc<FakeClock>,
    hook: Arc<RecordingHook>,
    hooks: Arc<ProjectHooks>,
    reports: mpsc::UnboundedReceiver<RefreshReport>,
    queues: Arc<RecordingExporter>,
    triggers: Arc<RecordingExporter>,
}

impl Fixture {
    fn new() -> Self {
        Self::with_failing_triggers(false)
    }

    fn with_failing_triggers(fail: bool) -> Self {
        let root = TempDir::new().unwrap();
        let git = Git::locate().expect("git is installed").isolated();
        let remote = root.path().join("remote.git");
        std::fs::create_dir(&remote).unwrap();
        block_on(git.run(&remote, &["init", "--bare", "-q", "."])).unwrap();
        let seed = Self::repository(&git, root.path(), "seed");
        let folder = root.path().join("project");
        let state = folder.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let location = Location {
            id: PROJECT.to_string(),
            repository: folder.join("repository"),
            working_copies: folder.join("working-copies"),
            files: folder.join("files"),
            state,
            folder,
            remote: None,
            converted_from: None,
        };
        let writer = Arc::new(
            StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap(),
        );
        let (sender, reports) = mpsc::unbounded();
        let hook = Arc::new(RecordingHook {
            runs: Mutex::new(Vec::new()),
            sender,
        });
        let hooks = Arc::new(ProjectHooks::new());
        hooks.after_refresh.push(hook.clone());
        Fixture {
            root,
            git,
            remote,
            seed,
            writer,
            clock: Arc::new(FakeClock::starting_at(Timestamp::from_unix_seconds(
                START as i64,
            ))),
            hook,
            hooks,
            reports,
            queues: RecordingExporter::new("queues", false),
            triggers: RecordingExporter::new("triggers", fail),
        }
    }

    fn repository(git: &Git, root: &Path, name: &str) -> PathBuf {
        let directory = root.join(name);
        std::fs::create_dir(&directory).unwrap();
        block_on(git.init_repo(&directory, "main")).unwrap();
        directory
    }

    fn url(&self) -> String {
        self.remote.to_string_lossy().to_string()
    }

    fn store(&self, cx: &TestAppContext, handoff: u64) -> RemoteStore {
        let directory = self.root.path().join("engine");
        if !directory.exists() {
            Self::repository(&self.git, self.root.path(), "engine");
        }
        RemoteStore::new(
            RemoteConfig {
                git: self.git.clone(),
                directory,
                remote: self.url(),
                engine: EngineId::new("engine-a").unwrap(),
                handoff,
                retry: RetryPolicy::default(),
            },
            Arc::new(NoWait),
            cx.executor(),
        )
    }

    fn config(&self, cx: &TestAppContext, handoff: u64) -> CacheConfig {
        let exporters: Vec<Arc<dyn StateExporter>> =
            vec![self.queues.clone(), self.triggers.clone()];
        CacheConfig::new(
            PROJECT,
            self.store(cx, handoff),
            self.writer.clone(),
            &settings(),
            self.hooks.clone(),
            cx.executor(),
        )
        .with_clock(self.clock.clone())
        .with_exporters(exporters)
    }

    fn cache(&self, cx: &TestAppContext) -> Cache {
        Cache::open(self.config(cx, 1)).unwrap()
    }

    fn remote_value(&self, key: &RecordKey) -> Option<String> {
        let reference = key.ref_name();
        block_on(
            self.git
                .list_remote_refs(&self.seed, &self.url(), &[&reference], pending()),
        )
        .unwrap()
        .into_iter()
        .find(|(name, _)| *name == reference)
        .map(|(_, oid)| oid)
    }

    /// Sets `key` on the remote to `body` at handoff 1, whatever it held.
    fn put(&self, key: &RecordKey, body: &str) -> String {
        let commit = block_on(write_record_commit(
            &self.git,
            &self.seed,
            &Identity::default(),
            &RecordFile::new(1, body),
            &[],
            &format!("seed {}", key.ref_name()),
        ))
        .unwrap();
        let swap = RefSwap {
            reference: key.ref_name(),
            new: Some(commit.clone()),
            expected: self.remote_value(key),
        };
        block_on(
            self.git
                .push_cas(&self.seed, &self.url(), &[swap], pending()),
        )
        .unwrap();
        commit
    }

    fn kv(&self, namespace: &str, key: &str) -> Option<toml::Value> {
        self.writer
            .read(|read| read.kv(namespace).get(key))
            .unwrap()
    }

    fn stored_marks(&self) -> Vec<String> {
        self.writer
            .read(|read| read.kv(AUTHORITY_NAMESPACE).scan("fetched/"))
            .unwrap()
            .into_iter()
            .map(|(key, _)| key)
            .collect()
    }

    fn hook_runs(&self) -> usize {
        self.hook.runs.lock().len()
    }

    /// Moves the remote away, so fetches fail as unreachable, or back.
    fn set_reachable(&self, reachable: bool) {
        let moved = self.root.path().join("moved.git");
        if reachable {
            std::fs::rename(&moved, &self.remote).unwrap();
        } else {
            std::fs::rename(&self.remote, &moved).unwrap();
        }
    }
}

fn queue(name: &str) -> RecordKey {
    RecordKey::Queue(name.to_string())
}

fn trigger(name: &str) -> RecordKey {
    RecordKey::Trigger(name.to_string())
}

fn text(body: &str) -> Option<toml::Value> {
    Some(toml::Value::String(body.to_string()))
}

#[gpui::test]
async fn first_use_an_empty_cache_is_never_fetched_and_never_remote(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put(&RecordKey::Meta, "meta");
    let cache = fixture.cache(cx);

    for now in [START, START + 1, START + 1_000] {
        let provenance = cache.provenance("queues", now);
        assert_eq!(provenance, Provenance::Cache { at: None });
        assert_eq!(provenance.label(now), "cache, never fetched");
    }
    assert_eq!(cache.fetched("queues"), None);
    assert!(fixture.stored_marks().is_empty());
}

#[gpui::test]
async fn a_refresh_uses_what_the_hooks_handle_gained_after_the_config_was_made(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let mut fixture = Fixture::new();
    fixture.put(&RecordKey::Meta, "meta");
    fixture.put(&queue("q1"), "first");
    let handle = Arc::new(ProjectHooks::new());
    let config = CacheConfig::new(
        PROJECT,
        fixture.store(cx, 1),
        fixture.writer.clone(),
        &settings(),
        handle.clone(),
        cx.executor(),
    )
    .with_clock(fixture.clock.clone());
    let cache = Cache::open(config).unwrap();
    handle.state_exporters.push(fixture.queues.clone());
    handle.after_refresh.push(fixture.hook.clone());

    let refreshed = cache.refresh().await.unwrap();
    assert_eq!(refreshed.namespaces, ["queues"]);
    assert_eq!(fixture.kv("queues", "queues/q1.toml"), text("first"));
    assert_eq!(fixture.hook_runs(), 1);
    assert_eq!(fixture.reports.next().await.unwrap(), refreshed.report());
}

#[gpui::test]
async fn a_hook_added_late_runs_on_the_next_refresh_and_not_before(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut fixture = Fixture::new();
    fixture.put(&RecordKey::Meta, "meta");
    fixture.put(&queue("q1"), "first");
    let cache = fixture.cache(cx);
    // Added after the cache was made and opened, to the handle the config reads.
    let (sender, mut late_reports) = mpsc::unbounded();
    let late = Arc::new(RecordingHook {
        runs: Mutex::new(Vec::new()),
        sender,
    });
    assert_eq!(late.runs.lock().len(), 0);
    fixture.hooks.after_refresh.push(late.clone());

    let refreshed = cache.refresh().await.unwrap();
    // The refresh's own task ran the hook: its report arrives, and the earlier hook ran too.
    assert_eq!(late_reports.next().await.unwrap(), refreshed.report());
    assert_eq!(late.runs.lock().len(), 1);
    assert_eq!(fixture.reports.next().await.unwrap(), refreshed.report());
    assert_eq!(fixture.hook_runs(), 1);
}

#[gpui::test]
async fn a_refresh_imports_what_changed_and_shows_its_age(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut fixture = Fixture::new();
    fixture.put(&RecordKey::Meta, "meta");
    let q1 = fixture.put(&queue("q1"), "first");
    fixture.put(&trigger("t1"), "fired");
    let cache = fixture.cache(cx);

    let refreshed = cache.refresh().await.unwrap();
    assert_eq!(refreshed.at, START);
    assert_eq!(refreshed.namespaces, ["queues", "triggers"]);
    assert_eq!(refreshed.changed, [queue("q1"), trigger("t1")]);
    assert_eq!(fixture.kv("queues", "queues/q1.toml"), text("first"));
    assert_eq!(fixture.kv("triggers", "triggers/t1.toml"), text("fired"));
    let mark = cache.fetched("queues").unwrap();
    assert_eq!(mark.handoff, 1);
    assert_eq!(mark.at, START);
    assert_eq!(
        mark.records.into_iter().collect::<Vec<_>>(),
        [(queue("q1").ref_name(), q1)]
    );
    assert_eq!(
        fixture.stored_marks(),
        [fetched_key("queues"), fetched_key("triggers")]
    );
    // The hooks ran once, after the import, with what changed.
    assert_eq!(
        fixture.reports.next().await.unwrap(),
        RefreshReport {
            changed: vec![queue("q1"), trigger("t1")],
            at: Some(START),
        }
    );
    assert_eq!(fixture.hook.runs.lock()[0].0, PROJECT);
    assert_eq!(fixture.hook_runs(), 1);

    let provenance = cache.provenance("queues", START + 4);
    assert_eq!(provenance, Provenance::Remote { at: START });
    assert_eq!(provenance.label(START + 4), "remote, 4 s ago");
    let provenance = cache.provenance("queues", START + 240);
    assert_eq!(provenance, Provenance::Cache { at: Some(START) });
    assert_eq!(provenance.label(START + 240), "cache, 4 min ago");
    // A namespace this cache does not keep was never fetched.
    assert_eq!(
        cache.provenance("checks", START + 4),
        Provenance::Cache { at: None }
    );

    // Nothing changed: nothing is imported, the marks move on, and the hooks run again.
    fixture
        .clock
        .set(Timestamp::from_unix_seconds((START + 100) as i64));
    let refreshed = cache.refresh().await.unwrap();
    assert!(refreshed.namespaces.is_empty());
    assert!(refreshed.changed.is_empty());
    assert_eq!(fixture.queues.imports.lock().len(), 1);
    assert_eq!(cache.fetched("queues").unwrap().at, START + 100);
    assert_eq!(fixture.hook_runs(), 2);

    // One queue changes and another appears: only the queues are imported, all of them.
    fixture.put(&queue("q1"), "second");
    fixture.put(&queue("q2"), "new");
    let refreshed = cache.refresh().await.unwrap();
    assert_eq!(refreshed.namespaces, ["queues"]);
    assert_eq!(refreshed.changed, [queue("q1"), queue("q2")]);
    assert_eq!(
        fixture.queues.imports.lock().last().unwrap(),
        &["queues/q1.toml", "queues/q2.toml"]
    );
    assert_eq!(fixture.triggers.imports.lock().len(), 1);
    assert_eq!(fixture.kv("queues", "queues/q1.toml"), text("second"));
    assert_eq!(fixture.hook_runs(), 3);
}

#[gpui::test]
async fn a_failed_fetch_keeps_the_cache_and_its_time_and_runs_no_hook(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put(&RecordKey::Meta, "meta");
    fixture.put(&queue("q1"), "first");
    let cache = fixture.cache(cx);
    cache.refresh().await.unwrap();
    assert_eq!(fixture.hook_runs(), 1);

    fixture.set_reachable(false);
    fixture
        .clock
        .set(Timestamp::from_unix_seconds((START + 2) as i64));
    let error = cache.refresh().await.unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<StateError>(),
            Some(StateError::RemoteUnreachable(_))
        ),
        "{error:?}"
    );
    assert_eq!(fixture.hook_runs(), 1);
    assert_eq!(fixture.kv("queues", "queues/q1.toml"), text("first"));
    assert_eq!(cache.fetched("queues").unwrap().at, START);
    // Within the fresh seconds of the last good fetch, yet shown as cache.
    let provenance = cache.provenance("queues", START + 3);
    assert_eq!(provenance, Provenance::Cache { at: Some(START) });
    assert_eq!(provenance.label(START + 3), "cache, 3 s ago");

    fixture.set_reachable(true);
    fixture
        .clock
        .set(Timestamp::from_unix_seconds((START + 5) as i64));
    cache.refresh().await.unwrap();
    assert_eq!(fixture.hook_runs(), 2);
    assert_eq!(
        cache.provenance("queues", START + 6),
        Provenance::Remote { at: START + 5 }
    );
}

#[gpui::test]
async fn a_failed_refresh_keeps_its_error_and_time_until_a_good_refresh(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put(&RecordKey::Meta, "meta");
    fixture.put(&queue("q1"), "first");
    let cache = fixture.cache(cx);
    assert_eq!(cache.last_refresh_error(), None);
    cache.refresh().await.unwrap();
    assert_eq!(cache.last_refresh_error(), None);

    fixture.set_reachable(false);
    fixture
        .clock
        .set(Timestamp::from_unix_seconds((START + 2) as i64));
    cache.refresh().await.unwrap_err();
    let (at, reason) = cache.last_refresh_error().expect("the failure is kept");
    assert_eq!(at, START + 2);
    assert!(!reason.is_empty());

    fixture.set_reachable(true);
    fixture
        .clock
        .set(Timestamp::from_unix_seconds((START + 5) as i64));
    cache.refresh().await.unwrap();
    assert_eq!(cache.last_refresh_error(), None);
}

#[gpui::test]
async fn a_failed_import_writes_no_mark_imports_nothing_and_runs_no_hook(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::with_failing_triggers(true);
    fixture.put(&RecordKey::Meta, "meta");
    fixture.put(&queue("q1"), "first");
    fixture.put(&trigger("t1"), "fired");
    fixture
        .writer
        .transact(|tx| tx.kv("queues").put("before", toml::Value::Integer(1)))
        .unwrap();
    let cache = fixture.cache(cx);

    let error = cache.refresh().await.unwrap_err();
    assert!(
        format!("{error:#}").contains("the triggers files cannot be read"),
        "{error:#}"
    );
    // The queues were imported first in the same transaction, and rolled back with it.
    assert_eq!(fixture.queues.imports.lock().len(), 1);
    assert_eq!(fixture.kv("queues", "queues/q1.toml"), None);
    assert_eq!(
        fixture.kv("queues", "before"),
        Some(toml::Value::Integer(1))
    );
    assert!(fixture.stored_marks().is_empty());
    assert_eq!(cache.fetched("queues"), None);
    assert_eq!(
        cache.provenance("queues", START),
        Provenance::Cache { at: None }
    );
    assert_eq!(fixture.hook_runs(), 0);
}

#[gpui::test]
async fn a_fetched_mark_of_an_earlier_handoff_is_discarded_on_open(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put(&RecordKey::Meta, "meta");
    let q1 = fixture.put(&queue("q1"), "first");
    // The queues mark names the remote's current commit, but under handoff 0.
    let stale = FetchedMark {
        handoff: 0,
        at: START - 50,
        records: [(queue("q1").ref_name(), q1)].into_iter().collect(),
    };
    let current = FetchedMark {
        handoff: 1,
        at: START - 20,
        records: Default::default(),
    };
    fixture
        .writer
        .transact(|tx| {
            tx.authority_kv()
                .put(&fetched_key("queues"), toml::Value::try_from(&stale)?)?;
            tx.authority_kv()
                .put(&fetched_key("triggers"), toml::Value::try_from(&current)?)?;
            Ok(())
        })
        .unwrap();

    let cache = fixture.cache(cx);
    assert_eq!(cache.fetched("queues"), None);
    assert_eq!(cache.fetched("triggers"), Some(current));
    assert_eq!(fixture.stored_marks(), [fetched_key("triggers")]);
    assert_eq!(
        cache.provenance("queues", START),
        Provenance::Cache { at: None }
    );
    // A mark read on open is never shown as remote before this cache fetched.
    assert_eq!(
        cache.provenance("triggers", START - 19),
        Provenance::Cache {
            at: Some(START - 20)
        }
    );

    // The discarded mark does not hide the queue: it is imported.
    let refreshed = cache.refresh().await.unwrap();
    assert_eq!(refreshed.namespaces, ["queues"]);
    assert_eq!(fixture.kv("queues", "queues/q1.toml"), text("first"));
}

#[gpui::test]
async fn a_namespace_with_no_mark_and_no_remote_records_is_cleared(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put(&RecordKey::Meta, "meta");
    // An earlier handoff left a queues mark and a queue the remote no longer has.
    let stale = FetchedMark {
        handoff: 0,
        at: START - 50,
        records: [(queue("old").ref_name(), "0".repeat(40))]
            .into_iter()
            .collect(),
    };
    fixture
        .writer
        .transact(|tx| {
            tx.authority_kv()
                .put(&fetched_key("queues"), toml::Value::try_from(&stale)?)?;
            tx.kv("queues")
                .put("queues/old.toml", toml::Value::String("left over".into()))?;
            Ok(())
        })
        .unwrap();

    let cache = fixture.cache(cx);
    assert_eq!(cache.fetched("queues"), None);
    let refreshed = cache.refresh().await.unwrap();
    assert_eq!(refreshed.namespaces, ["queues", "triggers"]);
    assert!(refreshed.changed.is_empty());
    assert_eq!(fixture.kv("queues", "queues/old.toml"), None);
    assert_eq!(
        fixture.queues.imports.lock().as_slice(),
        [Vec::<String>::new()]
    );
    assert!(cache.fetched("queues").unwrap().records.is_empty());
}

#[gpui::test]
async fn an_unparseable_name_in_a_mark_counts_as_moved_and_does_not_fail(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put(&RecordKey::Meta, "meta");
    fixture.put(&queue("q1"), "first");
    let mark = FetchedMark {
        handoff: 1,
        at: START - 20,
        records: [("not a record".to_string(), "0".repeat(40))]
            .into_iter()
            .collect(),
    };
    fixture
        .writer
        .transact(|tx| {
            tx.authority_kv()
                .put(&fetched_key("queues"), toml::Value::try_from(&mark)?)?;
            Ok(())
        })
        .unwrap();

    let cache = fixture.cache(cx);
    let refreshed = cache.refresh().await.unwrap();
    assert_eq!(refreshed.namespaces, ["queues", "triggers"]);
    assert_eq!(refreshed.changed, [queue("q1")]);
    assert_eq!(fixture.kv("queues", "queues/q1.toml"), text("first"));
    // The next refresh reads back a clean mark and imports nothing.
    let refreshed = cache.refresh().await.unwrap();
    assert!(refreshed.namespaces.is_empty());
}

#[gpui::test]
async fn two_refreshes_at_once_are_serialized_and_the_second_sees_the_first(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put(&RecordKey::Meta, "meta");
    fixture.put(&queue("q1"), "first");
    let cache = fixture.cache(cx);

    let (a, b) = futures::join!(cache.refresh(), cache.refresh());
    let (a, b) = (a.unwrap(), b.unwrap());
    let mut changed = [a.changed, b.changed];
    changed.sort_by_key(Vec::len);
    assert_eq!(changed, [vec![], vec![queue("q1")]]);
    assert_eq!(fixture.queues.imports.lock().len(), 1);
    assert_eq!(fixture.hook_runs(), 2);
}

#[gpui::test]
async fn the_auto_refresh_refreshes_on_each_tick_of_its_timer(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut fixture = Fixture::new();
    fixture.put(&RecordKey::Meta, "meta");
    fixture.put(&queue("q1"), "first");
    let cache = fixture.cache(cx);
    let (tick, ticks) = mpsc::unbounded();
    let timer = Arc::new(FakeTimer {
        executor: cx.executor(),
        ticks: Arc::new(futures::lock::Mutex::new(ticks)),
        intervals: Mutex::new(Vec::new()),
    });
    let _auto = cache.spawn_auto_refresh(timer.clone());

    tick.unbounded_send(()).unwrap();
    let report = fixture.reports.next().await.unwrap();
    assert_eq!(report.changed, [queue("q1")]);
    assert_eq!(fixture.kv("queues", "queues/q1.toml"), text("first"));

    fixture.put(&queue("q1"), "second");
    tick.unbounded_send(()).unwrap();
    let report = fixture.reports.next().await.unwrap();
    assert_eq!(report.changed, [queue("q1")]);
    assert_eq!(fixture.kv("queues", "queues/q1.toml"), text("second"));
    assert_eq!(fixture.hook_runs(), 2);
    assert!(
        timer
            .intervals
            .lock()
            .iter()
            .all(|interval| *interval == Duration::from_secs(60))
    );
}

// Retained (the mapping of the cache): under github only the handoff to github writes
// the remote trigger records, so a refresh never imports them into the app's triggers exporter
// (namespace `triggers.toml`), whose records stay this machine's own (a `last_slot` and a firing
// in flight are never rolled back); the lane and task claims are not cached either.
#[gpui::test]
async fn trigger_records_never_reach_the_triggers_exporter_and_claims_are_not_cached(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put(&RecordKey::Meta, "meta");
    fixture.put(&queue("q1"), "first");
    fixture.put(&trigger("nightly"), "last_slot = \"slot-1\"\n");
    let lane = RecordKey::Lane {
        engine: EngineId::new("engine-b").unwrap(),
        lane: "build-1".to_string(),
    };
    fixture.put(&lane, "task = \"l1\"\n");
    fixture.put(
        &RecordKey::Task("l1".to_string()),
        "engine = \"engine-b\"\n",
    );
    let triggers = RecordingExporter::new("triggers.toml", false);
    let lanes = RecordingExporter::new("lanes.toml", false);
    fixture
        .writer
        .transact(|tx| {
            tx.kv("triggers.toml")
                .put("nightly", toml::Value::String("slot-7, firing".into()))
        })
        .unwrap();
    let exporters: Vec<Arc<dyn StateExporter>> =
        vec![fixture.queues.clone(), triggers.clone(), lanes.clone()];
    let cache = Cache::open(fixture.config(cx, 1).with_exporters(exporters)).unwrap();

    for _ in 0..2 {
        let refreshed = cache.refresh().await.unwrap();
        assert!(
            !refreshed
                .namespaces
                .iter()
                .any(|namespace| namespace == "triggers.toml"
                    || namespace == "lanes.toml"
                    || namespace == "lanes"),
            "{:?}",
            refreshed.namespaces
        );
    }
    assert!(triggers.imports.lock().is_empty());
    assert!(lanes.imports.lock().is_empty());
    assert_eq!(
        fixture.kv("triggers.toml", "nightly"),
        text("slot-7, firing"),
        "this machine's trigger record is kept"
    );
    assert_eq!(fixture.kv("queues", "queues/q1.toml"), text("first"));
    assert_eq!(cache.fetched("triggers.toml"), None);
    assert_eq!(cache.fetched("lanes.toml"), None);
    assert_eq!(cache.fetched("lanes"), None);
}
