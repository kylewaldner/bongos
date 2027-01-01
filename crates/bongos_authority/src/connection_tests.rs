use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bongos_core::time::{Clock as _, FakeClock, Timestamp};
use bongos_project_repo::{
    AUTHORITY_NAMESPACE, ActivitySource, AuthoritySettings, Git, Identity, Location, ProjectHooks,
    RefSwap, RetryWaiter, StateApplyHooks, StateError, StateStore, StateWriter,
};
use bongos_project_repo_model::authority::{EngineId, RecordKey, RetryPolicy, UnixSeconds};
use futures::FutureExt as _;
use futures::StreamExt as _;
use futures::channel::mpsc;
use futures::executor::block_on;
use futures::future::pending;
use gpui::{Task, TestAppContext};
use parking_lot::Mutex;
use tempfile::TempDir;

use crate::cache::{Cache, CacheConfig};
use crate::connection::{
    BudgetWaiter, Connection, ConnectionConfig, ConnectionControl, STOPPED_KEY,
};
use crate::store::{RecordFile, RemoteConfig, RemoteStore, write_record_commit};

const PROJECT: &str = "project-1";
const START: UnixSeconds = 1_000_000;
const HANDED_OVER: &str = "this project was handed over (handoff 2); this machine now follows it";

struct NoWait;

impl RetryWaiter for NoWait {
    fn jitter(&self) -> f64 {
        0.0
    }
    fn wait(&self, _delay: Duration) -> Task<()> {
        Task::ready(())
    }
}

/// Counts the holds and releases of new work, per project.
#[derive(Default)]
struct CountingSource {
    calls: Mutex<HashMap<String, (u32, u32)>>,
}

impl CountingSource {
    /// The holds and releases of [`PROJECT`].
    fn counts(&self) -> (u32, u32) {
        self.calls.lock().get(PROJECT).copied().unwrap_or_default()
    }
}

impl ActivitySource for CountingSource {
    fn name(&self) -> &str {
        "counting"
    }

    fn activity(&self, _project_id: &str) -> Vec<String> {
        Vec::new()
    }

    fn hold_new_work(&self, project_id: &str) {
        self.calls
            .lock()
            .entry(project_id.to_string())
            .or_default()
            .0 += 1;
    }

    fn release_new_work(&self, project_id: &str) {
        self.calls
            .lock()
            .entry(project_id.to_string())
            .or_default()
            .1 += 1;
    }
}

/// Panics whenever it is asked to hold or release.
struct PanickingSource;

impl ActivitySource for PanickingSource {
    fn name(&self) -> &str {
        "panicking"
    }

    fn activity(&self, _project_id: &str) -> Vec<String> {
        Vec::new()
    }

    fn hold_new_work(&self, _project_id: &str) {
        panic!("cannot hold");
    }

    fn release_new_work(&self, _project_id: &str) {
        panic!("cannot release");
    }
}

/// Reports each requested wait, and ends it only when the test ticks it, moving the clock on
/// by the wait.
struct FakeWaiter {
    executor: gpui::BackgroundExecutor,
    clock: Arc<FakeClock>,
    requested: mpsc::UnboundedSender<Duration>,
    ticks: Arc<futures::lock::Mutex<mpsc::UnboundedReceiver<()>>>,
}

impl BudgetWaiter for FakeWaiter {
    fn wait(&self, duration: Duration) -> Task<()> {
        self.requested.unbounded_send(duration).ok();
        let ticks = self.ticks.clone();
        let clock = self.clock.clone();
        self.executor.spawn(async move {
            if ticks.lock().await.next().await.is_none() {
                pending::<()>().await;
            }
            clock.advance(Duration::from_secs(duration.as_secs()));
        })
    }
}

/// A bare remote holding a meta record, the engine's repository and state store, a fake clock
/// and waiter, and a counting activity source, all in one fresh temporary folder.
struct Fixture {
    root: TempDir,
    git: Git,
    remote: PathBuf,
    writer: Arc<StateWriter>,
    clock: Arc<FakeClock>,
    source: Arc<CountingSource>,
    waiter: Arc<FakeWaiter>,
    requested: mpsc::UnboundedReceiver<Duration>,
    tick: mpsc::UnboundedSender<()>,
}

impl Fixture {
    fn new(cx: &TestAppContext) -> Self {
        let root = TempDir::new().unwrap();
        let git = Git::locate().expect("git is installed").isolated();
        let remote = root.path().join("remote.git");
        std::fs::create_dir(&remote).unwrap();
        block_on(git.run(&remote, &["init", "--bare", "-q", "."])).unwrap();
        let seed = Self::repository(&git, root.path(), "seed");
        let commit = block_on(write_record_commit(
            &git,
            &seed,
            &Identity::default(),
            &RecordFile::new(1, "meta"),
            &[],
            "seed meta",
        ))
        .unwrap();
        let swap = RefSwap {
            reference: RecordKey::Meta.ref_name(),
            new: Some(commit),
            expected: None,
        };
        block_on(git.push_cas(&seed, &remote.to_string_lossy(), &[swap], pending())).unwrap();
        Self::repository(&git, root.path(), "engine");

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
        let clock = Arc::new(FakeClock::starting_at(Timestamp::from_unix_seconds(
            START as i64,
        )));
        let (requested_sender, requested) = mpsc::unbounded();
        let (tick, ticks) = mpsc::unbounded();
        let waiter = Arc::new(FakeWaiter {
            executor: cx.executor(),
            clock: clock.clone(),
            requested: requested_sender,
            ticks: Arc::new(futures::lock::Mutex::new(ticks)),
        });
        Fixture {
            root,
            git,
            remote,
            writer,
            clock,
            source: Arc::new(CountingSource::default()),
            waiter,
            requested,
            tick,
        }
    }

    fn repository(git: &Git, root: &Path, name: &str) -> PathBuf {
        let directory = root.join(name);
        std::fs::create_dir(&directory).unwrap();
        block_on(git.init_repo(&directory, "main")).unwrap();
        directory
    }

    fn cache(&self, cx: &TestAppContext) -> Cache {
        let store = RemoteStore::new(
            RemoteConfig {
                git: self.git.clone(),
                directory: self.root.path().join("engine"),
                remote: self.remote.to_string_lossy().to_string(),
                engine: EngineId::new("engine-a").unwrap(),
                handoff: 1,
                retry: RetryPolicy::default(),
            },
            Arc::new(NoWait),
            cx.executor(),
        );
        let settings = AuthoritySettings {
            enabled: true,
            retry_default: RetryPolicy::default(),
            fresh_seconds: 10,
            refresh_interval_seconds: 60,
            max_writes_per_minute: 6,
        };
        Cache::open(
            CacheConfig::new(
                PROJECT,
                store,
                self.writer.clone(),
                &settings,
                Arc::new(ProjectHooks::new()),
                cx.executor(),
            )
            .with_clock(self.clock.clone())
            .with_exporters(Vec::new()),
        )
        .unwrap()
    }

    fn config(
        &self,
        cx: &TestAppContext,
        sources: Vec<Arc<dyn ActivitySource>>,
    ) -> ConnectionConfig {
        let mut config = ConnectionConfig::new(
            PROJECT,
            1,
            self.writer.clone(),
            Arc::new(ProjectHooks::new()),
            cx.executor(),
        );
        config.sources = sources;
        config.clock = self.clock.clone();
        config.waiter = self.waiter.clone();
        config.max_writes_per_minute = 6;
        config
    }

    fn control(&self, cx: &TestAppContext) -> ConnectionControl {
        ConnectionControl::open(self.config(cx, vec![self.source.clone()])).unwrap()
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

    fn stored_marker(&self) -> Option<toml::Value> {
        self.writer
            .read(|read| read.kv(AUTHORITY_NAMESPACE).get(STOPPED_KEY))
            .unwrap()
    }
}

/// A write op that records its call as `index` in `calls` and succeeds.
fn recorded(
    calls: &Arc<Mutex<Vec<usize>>>,
    index: usize,
) -> impl FnOnce() -> futures::future::Ready<Result<usize, StateError>> + use<> {
    let calls = calls.clone();
    move || {
        calls.lock().push(index);
        futures::future::ready(Ok(index))
    }
}

fn is_unreachable<T: std::fmt::Debug>(result: &Result<T, StateError>) -> bool {
    matches!(result, Err(StateError::RemoteUnreachable(_)))
}

#[gpui::test]
async fn first_use_starts_unreachable_holds_once_and_fails_writes_fast(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(cx);
    let control = ConnectionControl::open(
        fixture.config(cx, vec![Arc::new(PanickingSource), fixture.source.clone()]),
    )
    .unwrap();

    assert_eq!(
        control.state(),
        Connection::Unreachable {
            since: START,
            last_good: None
        }
    );
    // The panicking source did not keep the next one from holding.
    assert_eq!(fixture.source.counts(), (1, 0));
    assert_eq!(
        control.status_text(START + 5).as_deref(),
        Some("remote unreachable, no fetch succeeded yet")
    );

    let calls = Arc::new(Mutex::new(Vec::new()));
    let result = control.write(recorded(&calls, 0)).await;
    assert_eq!(
        result,
        Err(StateError::RemoteUnreachable("remote unreachable".into()))
    );
    assert!(calls.lock().is_empty());
    assert_eq!(fixture.source.counts(), (1, 0));
}

#[gpui::test]
async fn a_source_registered_in_the_handle_after_the_config_is_held_and_released(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(cx);
    let config = fixture.config(cx, Vec::new());
    config.hooks.activity_sources.push(fixture.source.clone());
    let hooks = config.hooks.clone();
    let control = ConnectionControl::open(config).unwrap();
    assert_eq!(fixture.source.counts(), (1, 0));
    // A source registered while the hold lasts is not asked to release what it never held.
    hooks.activity_sources.push(Arc::new(PanickingSource));
    drop(control);
    assert_eq!(fixture.source.counts(), (1, 1));
}

#[gpui::test]
async fn a_dropped_controller_never_ends_the_hold_of_another(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(cx);
    let cache = fixture.cache(cx);

    // Two controllers of the project at once, as when a replaced one lingers: one hold.
    let old = fixture.control(cx);
    let new = fixture.control(cx);
    assert_eq!(fixture.source.counts(), (1, 0));

    // The old one reaches the remote and lets go; the new one still holds.
    old.refresh(&cache, || Some(1)).await.unwrap();
    assert!(!old.holding_new_work());
    assert!(new.holding_new_work());
    assert_eq!(fixture.source.counts(), (1, 0));

    // The old one goes unreachable again and is dropped while holding: the new one's hold stays.
    fixture.set_reachable(false);
    old.refresh(&cache, || Some(1)).await.unwrap_err();
    assert!(old.holding_new_work());
    drop(old);
    assert_eq!(fixture.source.counts(), (1, 0));

    // The new one's own good fetch ends the hold, once.
    fixture.set_reachable(true);
    new.refresh(&cache, || Some(1)).await.unwrap();
    assert_eq!(fixture.source.counts(), (1, 1));

    // A held controller dropped last releases.
    fixture.set_reachable(false);
    new.refresh(&cache, || Some(1)).await.unwrap_err();
    assert_eq!(fixture.source.counts(), (2, 1));
    drop(new);
    assert_eq!(fixture.source.counts(), (2, 2));
}

#[gpui::test]
async fn a_changed_budget_reaches_an_open_controller(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut fixture = Fixture::new(cx);
    let cache = fixture.cache(cx);
    let mut config = fixture.config(cx, vec![fixture.source.clone()]);
    config.max_writes_per_minute = 1;
    let control = ConnectionControl::open(config).unwrap();
    control.refresh(&cache, || Some(1)).await.unwrap();

    // A budget of 1 raised to 2: the second write of the minute starts without a wait.
    control.set_max_writes_per_minute(2);
    let calls = Arc::new(Mutex::new(Vec::new()));
    assert_eq!(control.write(recorded(&calls, 0)).await, Ok(0));
    assert_eq!(control.write(recorded(&calls, 1)).await, Ok(1));
    assert_eq!(*calls.lock(), [0, 1]);
    assert!(fixture.requested.try_recv().is_err());
}

#[gpui::test]
async fn a_failed_fetch_holds_once_and_the_next_good_fetch_releases_once(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(cx);
    let cache = fixture.cache(cx);
    let control = fixture.control(cx);

    control.refresh(&cache, || Some(1)).await.unwrap();
    assert_eq!(control.state(), Connection::Reachable);
    assert_eq!(control.status_text(START), None);
    assert_eq!(fixture.source.counts(), (1, 1));

    fixture.set_reachable(false);
    fixture
        .clock
        .set(Timestamp::from_unix_seconds((START + 10) as i64));
    let error = control.refresh(&cache, || Some(1)).await.unwrap_err();
    assert!(error.downcast_ref::<StateError>().is_some(), "{error:#}");
    let unreachable = Connection::Unreachable {
        since: START + 10,
        last_good: Some(START),
    };
    assert_eq!(control.state(), unreachable);
    assert_eq!(fixture.source.counts(), (2, 1));

    // Failing again keeps when it began and holds nothing more.
    fixture
        .clock
        .set(Timestamp::from_unix_seconds((START + 240) as i64));
    control.refresh(&cache, || Some(1)).await.unwrap_err();
    assert_eq!(control.state(), unreachable);
    assert_eq!(fixture.source.counts(), (2, 1));
    assert_eq!(
        control.status_text(START + 240).as_deref(),
        Some("remote unreachable, showing cache from 4 min ago")
    );

    fixture.set_reachable(true);
    control.refresh(&cache, || Some(1)).await.unwrap();
    assert_eq!(control.state(), Connection::Reachable);
    assert_eq!(fixture.source.counts(), (2, 2));
    control.refresh(&cache, || Some(1)).await.unwrap();
    assert_eq!(fixture.source.counts(), (2, 2));
}

#[gpui::test]
async fn a_higher_handoff_stops_until_the_definitions_agree_again(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(cx);
    let cache = fixture.cache(cx);
    let control = fixture.control(cx);

    control.refresh(&cache, || Some(2)).await.unwrap();
    let stopped = Connection::Stopped {
        reason: HANDED_OVER.to_string(),
    };
    assert_eq!(control.state(), stopped);
    assert_eq!(control.status_text(START).as_deref(), Some(HANDED_OVER));
    // Held since the start and never released.
    assert_eq!(fixture.source.counts(), (1, 0));
    assert!(fixture.stored_marker().is_some());
    let calls = Arc::new(Mutex::new(Vec::new()));
    assert_eq!(
        control.write(recorded(&calls, 0)).await,
        Err(StateError::HandedOver { ours: 1, theirs: 2 })
    );
    assert!(calls.lock().is_empty());

    // Neither a failed nor a good refresh ends the stop.
    fixture.set_reachable(false);
    control.refresh(&cache, || Some(2)).await.unwrap_err();
    assert_eq!(control.state(), stopped);
    fixture.set_reachable(true);
    control.refresh(&cache, || Some(2)).await.unwrap();
    assert_eq!(control.state(), stopped);
    assert_eq!(fixture.source.counts(), (1, 0));

    // The stop survives a restart, and the new controller holds too.
    drop(control);
    assert_eq!(fixture.source.counts(), (1, 1));
    let reopened = fixture.control(cx);
    assert_eq!(reopened.state(), stopped);
    assert_eq!(fixture.source.counts(), (2, 1));
    reopened.refresh(&cache, || Some(2)).await.unwrap();
    assert_eq!(reopened.state(), stopped);
    assert_eq!(fixture.source.counts(), (2, 1));

    // Definitions naming this engine's handoff again clear it.
    reopened.refresh(&cache, || Some(1)).await.unwrap();
    assert_eq!(reopened.state(), Connection::Reachable);
    assert_eq!(fixture.source.counts(), (2, 2));
    assert_eq!(fixture.stored_marker(), None);
    let again = fixture.control(cx);
    assert!(matches!(again.state(), Connection::Unreachable { .. }));
}

#[gpui::test]
async fn a_write_over_the_budget_waits_and_is_written_once(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut fixture = Fixture::new(cx);
    let cache = fixture.cache(cx);
    let control = fixture.control(cx);
    control.refresh(&cache, || Some(1)).await.unwrap();

    let calls = Arc::new(Mutex::new(Vec::new()));
    for index in 0..6 {
        assert_eq!(control.write(recorded(&calls, index)).await, Ok(index));
    }
    let seventh = cx.executor().spawn({
        let control = control.clone();
        let op = recorded(&calls, 6);
        async move { control.write(op).await }
    });
    assert_eq!(
        fixture.requested.next().await,
        Some(Duration::from_secs(60))
    );
    assert_eq!(
        control.status_text(START).as_deref(),
        Some("write budget reached, waiting")
    );
    assert_eq!(*calls.lock(), [0, 1, 2, 3, 4, 5]);

    fixture.tick.unbounded_send(()).unwrap();
    assert_eq!(seventh.await, Ok(6));
    assert_eq!(*calls.lock(), [0, 1, 2, 3, 4, 5, 6]);
    assert_eq!(fixture.clock.now().unix_seconds(), START as i64 + 60);
    assert_eq!(control.status_text(START + 60), None);
}

#[gpui::test]
async fn the_budget_is_spent_once_the_minutes_writes_are_taken(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(cx);
    let cache = fixture.cache(cx);
    let control = fixture.control(cx);
    control.refresh(&cache, || Some(1)).await.unwrap();

    let calls = Arc::new(Mutex::new(Vec::new()));
    for index in 0..5 {
        assert_eq!(control.write(recorded(&calls, index)).await, Ok(index));
        assert!(!control.budget_spent());
    }
    assert_eq!(control.write(recorded(&calls, 5)).await, Ok(5));
    assert!(control.budget_spent());
    // Asking takes no slot and starts no write.
    assert!(control.budget_spent());
    assert_eq!(*calls.lock(), [0, 1, 2, 3, 4, 5]);
}

#[gpui::test]
async fn a_write_that_cannot_reach_the_remote_makes_it_unreachable(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new(cx);
    let cache = fixture.cache(cx);
    let control = fixture.control(cx);
    control.refresh(&cache, || Some(1)).await.unwrap();
    fixture
        .clock
        .set(Timestamp::from_unix_seconds((START + 3) as i64));

    let result = control
        .write(|| {
            futures::future::ready(Err::<(), _>(StateError::RemoteUnreachable("gone".into())))
        })
        .await;
    assert_eq!(result, Err(StateError::RemoteUnreachable("gone".into())));
    assert_eq!(
        control.state(),
        Connection::Unreachable {
            since: START + 3,
            last_good: Some(START)
        }
    );
    assert_eq!(fixture.source.counts(), (2, 1));

    let calls = Arc::new(Mutex::new(Vec::new()));
    assert!(is_unreachable(&control.write(recorded(&calls, 0)).await));
    assert!(calls.lock().is_empty());
}

#[gpui::test]
async fn a_write_waiting_for_the_budget_fails_when_the_remote_became_unreachable(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let mut fixture = Fixture::new(cx);
    let cache = fixture.cache(cx);
    let control = fixture.control(cx);
    control.refresh(&cache, || Some(1)).await.unwrap();

    let calls = Arc::new(Mutex::new(Vec::new()));
    for index in 0..6 {
        control.write(recorded(&calls, index)).await.unwrap();
    }
    let seventh = cx.executor().spawn({
        let control = control.clone();
        let op = recorded(&calls, 6);
        async move { control.write(op).await }
    });
    fixture.requested.next().await.unwrap();

    // The failed refresh alone ends the wait: the timer is never ticked.
    fixture.set_reachable(false);
    control.refresh(&cache, || Some(1)).await.unwrap_err();
    assert!(is_unreachable(&seventh.await));
    assert_eq!(calls.lock().len(), 6);
    assert_eq!(fixture.source.counts(), (2, 1));
    assert!(fixture.requested.try_recv().is_err());
}

#[gpui::test]
async fn progress_writes_leave_headroom_so_a_priority_write_runs_at_once(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut fixture = Fixture::new(cx);
    let cache = fixture.cache(cx);
    let control = fixture.control(cx);
    control.refresh(&cache, || Some(1)).await.unwrap();

    let calls = Arc::new(Mutex::new(Vec::new()));
    for index in 0..5 {
        assert_eq!(
            control.write_progress(recorded(&calls, index)).await,
            Ok(index)
        );
    }
    // The sixth slot is kept for a priority write: another progress write waits for the budget.
    assert!(
        control
            .write_progress(recorded(&calls, 100))
            .now_or_never()
            .is_none()
    );
    assert_eq!(
        fixture.requested.try_recv().ok(),
        Some(Duration::from_secs(60))
    );
    assert_eq!(*calls.lock(), [0, 1, 2, 3, 4]);

    // A priority write takes the kept slot without waiting.
    assert_eq!(control.write(recorded(&calls, 5)).await, Ok(5));
    assert_eq!(*calls.lock(), [0, 1, 2, 3, 4, 5]);
}

#[gpui::test]
async fn a_priority_write_arriving_while_a_progress_write_waits_gets_the_freed_slot_first(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let mut fixture = Fixture::new(cx);
    let cache = fixture.cache(cx);
    let control = fixture.control(cx);
    control.refresh(&cache, || Some(1)).await.unwrap();

    let calls = Arc::new(Mutex::new(Vec::new()));
    for index in 0..6 {
        control.write(recorded(&calls, index)).await.unwrap();
    }
    let progress = cx.executor().spawn({
        let control = control.clone();
        let op = recorded(&calls, 100);
        async move { control.write_progress(op).await }
    });
    fixture.requested.next().await.unwrap();
    let priority = cx.executor().spawn({
        let control = control.clone();
        let op = recorded(&calls, 200);
        async move { control.write(op).await }
    });
    fixture.requested.next().await.unwrap();

    // Both waits end; the minute's slots are free, and the priority write takes the first.
    fixture.tick.unbounded_send(()).unwrap();
    fixture.tick.unbounded_send(()).unwrap();
    assert_eq!(priority.await, Ok(200));
    assert_eq!(progress.await, Ok(100));
    assert_eq!(*calls.lock(), [0, 1, 2, 3, 4, 5, 200, 100]);
}

#[gpui::test]
async fn a_progress_write_waiting_for_the_budget_fails_when_the_remote_became_unreachable(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let mut fixture = Fixture::new(cx);
    let cache = fixture.cache(cx);
    let control = fixture.control(cx);
    control.refresh(&cache, || Some(1)).await.unwrap();

    let calls = Arc::new(Mutex::new(Vec::new()));
    for index in 0..6 {
        control.write(recorded(&calls, index)).await.unwrap();
    }
    let progress = cx.executor().spawn({
        let control = control.clone();
        let op = recorded(&calls, 6);
        async move { control.write_progress(op).await }
    });
    fixture.requested.next().await.unwrap();

    // The failed refresh alone ends the wait: the timer is never ticked.
    fixture.set_reachable(false);
    control.refresh(&cache, || Some(1)).await.unwrap_err();
    assert!(is_unreachable(&progress.await));
    assert_eq!(calls.lock().len(), 6);
    assert!(is_unreachable(
        &control.write_progress(recorded(&calls, 7)).await
    ));
    assert!(fixture.requested.try_recv().is_err());
}

#[gpui::test]
async fn a_stop_wakes_the_write_waiting_for_the_budget_and_fails_later_writes_at_once(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let mut fixture = Fixture::new(cx);
    let cache = fixture.cache(cx);
    let control = fixture.control(cx);
    control.refresh(&cache, || Some(1)).await.unwrap();

    let calls = Arc::new(Mutex::new(Vec::new()));
    for index in 0..6 {
        control.write(recorded(&calls, index)).await.unwrap();
    }
    let seventh = cx.executor().spawn({
        let control = control.clone();
        let op = recorded(&calls, 6);
        async move { control.write(op).await }
    });
    assert_eq!(
        fixture.requested.next().await,
        Some(Duration::from_secs(60))
    );
    // Queued behind the seventh while the connection is still reachable.
    let eighth = cx.executor().spawn({
        let control = control.clone();
        let op = recorded(&calls, 7);
        async move { control.write(op).await }
    });

    // The stop lands half way through the minute; the timer is never ticked.
    fixture
        .clock
        .set(Timestamp::from_unix_seconds((START + 30) as i64));
    control.observe_handoff(2);
    let handed_over = || Err(StateError::HandedOver { ours: 1, theirs: 2 });
    assert_eq!(seventh.await, handed_over());
    assert_eq!(eighth.await, handed_over());
    // A write after the stop fails in its first poll.
    assert_eq!(
        control.write(recorded(&calls, 8)).now_or_never(),
        Some(handed_over())
    );
    assert_eq!(*calls.lock(), [0, 1, 2, 3, 4, 5]);
    assert!(fixture.requested.try_recv().is_err());

    // No rejected write took a slot: once the first six age out, six writes go through
    // without waiting.
    control.observe_handoff(1);
    assert_eq!(control.state(), Connection::Reachable);
    fixture
        .clock
        .set(Timestamp::from_unix_seconds((START + 60) as i64));
    for index in 10..16 {
        assert_eq!(
            control.write(recorded(&calls, index)).now_or_never(),
            Some(Ok(index))
        );
    }
    assert!(fixture.requested.try_recv().is_err());
    assert_eq!(control.status_text(START + 60), None);
}
