use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use bongos_project_repo_model::DefinitionTree;
use bongos_project_repo_model::authority::{
    EngineId, LOCAL, Provenance, RecordKey, RecordKind, RetryPolicy,
};
use bongos_work_model::ProjectFile;
use gpui::{Task, TestAppContext};
use parking_lot::Mutex;
use tempfile::TempDir;

use crate::snapshot_tests::{project, writer};
use crate::{
    AUTHORITY_NAMESPACE, AuthorityOpen, AuthoritySettings, AuthoritySystem, AuthoritySystems,
    Decision, EngineEnvironment, Fresh, LandingRoute, LedgerAppend, LedgerRead, LocalAuthority,
    ProjectRepo, RecordWrite, RetryWaiter, SharedState, SharedWrites, StateError, SwapOutcome,
    Swapped, Versioned, local_record_key, swap_with_retry,
};

fn engine() -> EngineId {
    EngineId::new("laptop").unwrap()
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

/// Gives the project's `project.toml` the `[authority]` table `table`.
fn authority_table(repo: &ProjectRepo, table: toml::Table) {
    let mut project = ProjectFile::new("Invoicing");
    project
        .extra
        .insert(AUTHORITY_NAMESPACE.to_string(), toml::Value::Table(table));
    writer(repo).set_definitions(Arc::new(DefinitionTree {
        project: Some(project),
        ..DefinitionTree::default()
    }));
}

#[gpui::test]
async fn the_local_system_writes_in_the_transaction_and_lands_through_the_queue(
    _cx: &mut TestAppContext,
) {
    let root = TempDir::new().unwrap();
    let repo = project(&root);
    let system = repo
        .authority_with(engine(), &settings(), &AuthoritySystems::new())
        .unwrap();

    assert_eq!(system.engine_id(), &engine());
    assert_eq!(system.record().system, LOCAL);
    assert!(!system.sentence().is_empty());
    assert!(matches!(system.shared(), SharedWrites::InTransaction));
    let landing = system.landing();
    assert!(matches!(landing, LandingRoute::LocalQueue));
    assert!(landing.remote_main().is_none());
    assert!(system.locks().is_none());
    assert_eq!(system.provenance("tasks"), Provenance::Live);
    assert!(system.approvals_here());
    assert!(
        system
            .readiness(&EngineEnvironment::default())
            .await
            .is_empty()
    );
    let report = system.refresh().await.unwrap();
    assert!(report.changed.is_empty());
    assert_eq!(report.at, None);
    let bundle = system.handoff().export().await.unwrap();
    assert!(bundle.records.is_empty());
}

#[test]
fn an_unknown_authority_system_is_refused() {
    let root = TempDir::new().unwrap();
    let repo = project(&root);
    authority_table(&repo, toml::toml! { system = "gitlab" });
    let error = repo
        .authority_with(engine(), &settings(), &AuthoritySystems::new())
        .err()
        .expect("an unknown system is refused");
    assert_eq!(
        error.to_string(),
        "this project's authority system `gitlab` is not known to this bongos"
    );
}

#[test]
fn a_registered_system_opens_with_the_settings_and_the_project_retry_policy() {
    let root = TempDir::new().unwrap();
    let repo = project(&root);
    authority_table(
        &repo,
        toml::toml! {
            system = "remote"
            handoff = 2
        },
    );
    let systems = AuthoritySystems::new();
    let opened: Arc<Mutex<Option<(AuthoritySettings, RetryPolicy, u64)>>> = Arc::default();
    let seen = opened.clone();
    systems.register(
        "remote",
        Arc::new(
            move |open: AuthorityOpen| -> Result<Arc<dyn AuthoritySystem>> {
                *seen.lock() = Some((open.settings.clone(), open.retry, open.record.handoff));
                Ok(Arc::new(LocalAuthority::new(open.engine, open.record)))
            },
        ),
    );
    let system = repo
        .authority_with(engine(), &settings(), &systems)
        .unwrap();
    assert_eq!(system.record().system, "remote");
    let (seen_settings, retry, handoff) = opened.lock().clone().unwrap();
    assert_eq!(seen_settings, settings());
    assert_eq!(retry, RetryPolicy::default());
    assert_eq!(handoff, 2);
}

#[test]
fn authority_kv_round_trips_and_opens_only_the_authority_namespace() {
    let root = TempDir::new().unwrap();
    let repo = project(&root);
    let writer = writer(&repo);
    writer
        .transact(|tx| tx.authority_kv().put("handoff", toml::Value::Integer(3)))
        .unwrap();
    writer
        .read(|read| {
            assert_eq!(
                read.kv(AUTHORITY_NAMESPACE).get("handoff")?,
                Some(toml::Value::Integer(3))
            );
            assert_eq!(read.kv("checks").get("handoff")?, None);
            Ok(())
        })
        .unwrap();

    let refused = writer
        .transact(|tx| {
            tx.kv(AUTHORITY_NAMESPACE)
                .put("handoff", toml::Value::Integer(4))
        })
        .unwrap_err();
    assert!(
        refused.to_string().contains("written only by the engine"),
        "{refused}"
    );
    writer
        .transact(|tx| {
            let kv = tx.authority_kv();
            assert_eq!(kv.get("handoff")?, Some(toml::Value::Integer(3)));
            Ok(())
        })
        .unwrap();
}

/// A shared state that loses the first `losses` swaps and gives each read a new version. The
/// first `read_losses` reads meet a ref another writer holds locked (contention).
struct FakeState {
    losses: Mutex<u32>,
    read_losses: Mutex<u32>,
    reads: Mutex<u32>,
    swaps: Mutex<Vec<Vec<RecordWrite>>>,
}

impl FakeState {
    fn losing(losses: u32) -> Self {
        Self {
            losses: Mutex::new(losses),
            read_losses: Mutex::new(0),
            reads: Mutex::new(0),
            swaps: Mutex::new(Vec::new()),
        }
    }
}

impl SharedState for FakeState {
    fn read_fresh(&self, keys: &[RecordKey]) -> Task<Result<Fresh>> {
        let mut read_losses = self.read_losses.lock();
        if *read_losses > 0 {
            *read_losses -= 1;
            return Task::ready(Err(StateError::Contention { attempts: 1 }.into()));
        }
        drop(read_losses);
        let mut reads = self.reads.lock();
        *reads += 1;
        let version = format!("v{reads}");
        let records = keys
            .iter()
            .map(|key| {
                (
                    key.clone(),
                    Versioned {
                        version: version.clone(),
                        body: format!("body {version}"),
                    },
                )
            })
            .collect();
        Task::ready(Ok(Fresh { records }))
    }

    fn swap(&self, writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>> {
        self.swaps.lock().push(writes.clone());
        let mut losses = self.losses.lock();
        if *losses > 0 {
            *losses -= 1;
            return Task::ready(Err(StateError::Contention { attempts: 1 }));
        }
        Task::ready(Ok(Swapped {
            versions: writes
                .into_iter()
                .map(|write| (write.key, Some("won".to_string())))
                .collect(),
        }))
    }

    fn append(&self, _append: LedgerAppend) -> Task<Result<(), StateError>> {
        Task::ready(Ok(()))
    }
}

#[test]
fn a_state_that_keeps_no_ledgers_reads_them_empty() {
    let state = FakeState::losing(0);
    let read = futures::executor::block_on(state.read_ledgers(0)).unwrap();
    assert_eq!(read, LedgerRead::default());
    assert!(read.engines.is_empty());
    assert_eq!(read.at, None);
    assert_eq!(read.newest_commit, None);
}

/// Records each delay and never sleeps.
#[derive(Default)]
struct RecordingWaiter {
    delays: Mutex<Vec<Duration>>,
}

impl RetryWaiter for RecordingWaiter {
    fn jitter(&self) -> f64 {
        1.0
    }

    fn wait(&self, delay: Duration) -> Task<()> {
        self.delays.lock().push(delay);
        Task::ready(())
    }
}

fn policy(max: u32) -> RetryPolicy {
    RetryPolicy {
        max,
        base_delay: Duration::from_millis(10),
        max_delay: Duration::from_millis(25),
    }
}

fn task_key() -> RecordKey {
    RecordKey::Task("t1".to_string())
}

/// Writes the task over the version it read, and remembers each version it saw.
fn overwrite(seen: &Mutex<Vec<String>>) -> impl FnMut(&Fresh) -> Decision + '_ {
    move |fresh: &Fresh| {
        let version = fresh.version(&task_key());
        seen.lock().extend(version.clone());
        Decision::Writes(vec![RecordWrite {
            key: task_key(),
            expected: version,
            body: Some("done".to_string()),
        }])
    }
}

#[gpui::test]
async fn a_swap_lost_twice_then_won_re_decides_from_each_fresh_read(_cx: &mut TestAppContext) {
    let state = FakeState::losing(2);
    let waiter = RecordingWaiter::default();
    let seen = Mutex::new(Vec::new());
    let outcome = swap_with_retry(&state, &[task_key()], overwrite(&seen), policy(5), &waiter)
        .await
        .unwrap();

    assert!(matches!(outcome, SwapOutcome::Written(_)));
    assert_eq!(*seen.lock(), ["v1", "v2", "v3"]);
    let expected: Vec<Option<String>> = state
        .swaps
        .lock()
        .iter()
        .map(|writes| writes[0].expected.clone())
        .collect();
    assert_eq!(
        expected,
        [Some("v1".into()), Some("v2".into()), Some("v3".into())]
    );
    assert_eq!(
        *waiter.delays.lock(),
        [Duration::from_millis(10), Duration::from_millis(20)]
    );
}

#[gpui::test]
async fn a_swap_that_keeps_losing_gives_contention_at_the_bound(_cx: &mut TestAppContext) {
    let state = FakeState::losing(u32::MAX);
    let waiter = RecordingWaiter::default();
    let seen = Mutex::new(Vec::new());
    let error = swap_with_retry(&state, &[task_key()], overwrite(&seen), policy(3), &waiter)
        .await
        .unwrap_err();

    assert_eq!(error, StateError::Contention { attempts: 4 });
    assert_eq!(*seen.lock(), ["v1", "v2", "v3", "v4"]);
    // Doubling from the base delay, capped at the max delay.
    assert_eq!(
        *waiter.delays.lock(),
        [
            Duration::from_millis(10),
            Duration::from_millis(20),
            Duration::from_millis(25)
        ]
    );
}

#[gpui::test]
async fn a_read_that_meets_a_locked_ref_is_retried_like_a_lost_swap(_cx: &mut TestAppContext) {
    let state = FakeState::losing(1);
    *state.read_losses.lock() = 2;
    let waiter = RecordingWaiter::default();
    let seen = Mutex::new(Vec::new());
    let outcome = swap_with_retry(&state, &[task_key()], overwrite(&seen), policy(5), &waiter)
        .await
        .unwrap();

    assert!(matches!(outcome, SwapOutcome::Written(_)));
    // Two contended reads, a lost swap, then a won one: each try waits, and decides only from
    // a read that succeeded.
    assert_eq!(*seen.lock(), ["v1", "v2"]);
    assert_eq!(state.swaps.lock().len(), 2);
    assert_eq!(waiter.delays.lock().len(), 3);
}

#[gpui::test]
async fn reads_that_keep_meeting_a_locked_ref_give_contention_at_the_bound(
    _cx: &mut TestAppContext,
) {
    let state = FakeState::losing(0);
    *state.read_losses.lock() = u32::MAX;
    let waiter = RecordingWaiter::default();
    let seen = Mutex::new(Vec::new());
    let error = swap_with_retry(&state, &[task_key()], overwrite(&seen), policy(3), &waiter)
        .await
        .unwrap_err();

    assert_eq!(error, StateError::Contention { attempts: 4 });
    assert!(seen.lock().is_empty());
    assert!(state.swaps.lock().is_empty());
}

#[gpui::test]
async fn giving_up_writes_nothing(_cx: &mut TestAppContext) {
    let state = FakeState::losing(0);
    let waiter = RecordingWaiter::default();
    let outcome = swap_with_retry(
        &state,
        &[task_key()],
        |_fresh: &Fresh| Decision::GiveUp,
        policy(3),
        &waiter,
    )
    .await
    .unwrap();
    assert_eq!(outcome, SwapOutcome::GaveUp);
    assert!(state.swaps.lock().is_empty());
}

#[test]
fn state_errors_say_what_happened() {
    assert_eq!(
        StateError::SchemaTooNew { found: 3, known: 2 }.to_string(),
        "the project's state was written by a newer bongos (schema 3; this bongos knows schema 2); install a newer release"
    );
    assert!(
        StateError::Contention { attempts: 4 }
            .to_string()
            .contains("after 4 tries")
    );
}

/// A system that writes the shared state on a remote, `state`; the rest is the local system's.
struct RemoteShared {
    local: LocalAuthority,
    state: Arc<FakeState>,
}

impl AuthoritySystem for RemoteShared {
    fn engine_id(&self) -> &EngineId {
        self.local.engine_id()
    }

    fn record(&self) -> &bongos_project_repo_model::authority::AuthorityRecord {
        self.local.record()
    }

    fn sentence(&self) -> String {
        "kept on a remote".to_string()
    }

    fn shared(&self) -> SharedWrites {
        SharedWrites::Remote(self.state.clone())
    }

    fn landing(&self) -> LandingRoute {
        self.local.landing()
    }

    fn locks(&self) -> Option<Arc<dyn crate::SharedLocks>> {
        None
    }

    fn provenance(&self, namespace: &str) -> Provenance {
        self.local.provenance(namespace)
    }

    fn approvals_here(&self) -> bool {
        false
    }

    fn readiness(&self, env: &EngineEnvironment) -> Task<Vec<crate::Missing>> {
        self.local.readiness(env)
    }

    fn refresh(&self) -> Task<Result<crate::RefreshReport>> {
        self.local.refresh()
    }

    fn handoff(&self) -> Arc<dyn crate::HandoffSide> {
        self.local.handoff()
    }
}

#[gpui::test]
async fn read_fresh_under_a_remote_authority_reads_the_remote_not_the_store(
    _cx: &mut TestAppContext,
) {
    let root = TempDir::new().unwrap();
    let repo = project(&root);
    // A stale copy in the store must not be what a fresh read answers.
    writer(&repo)
        .transact(|tx| {
            tx.authority_kv().put(
                &local_record_key(&task_key()),
                toml::Value::String("stale".to_string()),
            )
        })
        .unwrap();
    let state = Arc::new(FakeState::losing(0));
    repo.use_authority(Arc::new(RemoteShared {
        local: LocalAuthority::new(engine(), Default::default()),
        state: state.clone(),
    }));

    let fresh = repo.read_fresh(&[task_key()]).await.unwrap();

    assert_eq!(*state.reads.lock(), 1);
    assert_eq!(
        fresh.get(&task_key()),
        Some(&Versioned {
            version: "v1".to_string(),
            body: "body v1".to_string(),
        })
    );
}

#[gpui::test]
async fn read_fresh_under_the_local_authority_reads_the_state_store(_cx: &mut TestAppContext) {
    let root = TempDir::new().unwrap();
    let repo = project(&root);
    let absent = RecordKey::Task("t2".to_string());
    writer(&repo)
        .transact(|tx| {
            tx.authority_kv().put(
                &local_record_key(&task_key()),
                toml::Value::String("claimed".to_string()),
            )
        })
        .unwrap();
    let generation = writer(&repo).generation().unwrap().to_string();

    // Before any system is opened, a local project reads its store.
    let before = repo
        .read_fresh(&[task_key(), absent.clone()])
        .await
        .unwrap();
    repo.authority_with(engine(), &settings(), &AuthoritySystems::new())
        .unwrap();
    let opened = repo
        .read_fresh(&[task_key(), absent.clone()])
        .await
        .unwrap();

    for fresh in [before, opened] {
        assert_eq!(
            fresh.get(&task_key()),
            Some(&Versioned {
                version: generation.clone(),
                body: "claimed".to_string(),
            })
        );
        assert_eq!(fresh.get(&absent), None);
    }
}

#[gpui::test]
async fn read_fresh_refuses_a_remote_authority_that_is_not_open(_cx: &mut TestAppContext) {
    let root = TempDir::new().unwrap();
    let repo = project(&root);
    authority_table(&repo, toml::toml! { system = "remote" });

    let error = repo.read_fresh(&[task_key()]).await.unwrap_err();

    assert!(
        error.to_string().contains("`remote` is not open"),
        "{error}"
    );
}

/// A remote system that says where its values come from and whether its connection is down.
struct Noted {
    inner: RemoteShared,
    provenance: Provenance,
    down: Option<Option<u64>>,
}

impl Noted {
    fn open(root: &TempDir, provenance: Provenance, down: Option<Option<u64>>) -> ProjectRepo {
        let repo = project(root);
        repo.use_authority(Arc::new(Noted {
            inner: RemoteShared {
                local: LocalAuthority::new(engine(), Default::default()),
                state: Arc::new(FakeState::losing(0)),
            },
            provenance,
            down,
        }));
        repo
    }
}

impl AuthoritySystem for Noted {
    fn engine_id(&self) -> &EngineId {
        self.inner.engine_id()
    }

    fn record(&self) -> &bongos_project_repo_model::authority::AuthorityRecord {
        self.inner.record()
    }

    fn sentence(&self) -> String {
        self.inner.sentence()
    }

    fn shared(&self) -> SharedWrites {
        self.inner.shared()
    }

    fn landing(&self) -> LandingRoute {
        self.inner.landing()
    }

    fn locks(&self) -> Option<Arc<dyn crate::SharedLocks>> {
        None
    }

    fn provenance(&self, _namespace: &str) -> Provenance {
        self.provenance
    }

    fn remote_unreachable(&self) -> Option<Option<u64>> {
        self.down
    }

    fn approvals_here(&self) -> bool {
        false
    }

    fn readiness(&self, env: &EngineEnvironment) -> Task<Vec<crate::Missing>> {
        self.inner.readiness(env)
    }

    fn refresh(&self) -> Task<Result<crate::RefreshReport>> {
        self.inner.refresh()
    }

    fn handoff(&self) -> Arc<dyn crate::HandoffSide> {
        self.inner.handoff()
    }
}

#[test]
fn a_project_says_where_its_run_state_comes_from_under_a_remote_authority() {
    let root = TempDir::new().unwrap();
    // The clock is the number handed in; nothing reads the wall clock.
    let now = 1_000_000;
    let repo = Noted::open(&root, Provenance::Remote { at: now - 4 }, None);
    assert_eq!(
        repo.source_note(now),
        Some(Provenance::Remote { at: now - 4 }.label(now))
    );
}

#[test]
fn a_project_whose_remote_is_down_words_it_with_the_age_of_the_cache() {
    let root = TempDir::new().unwrap();
    let now = 1_000_000;
    let repo = Noted::open(
        &root,
        Provenance::Cache {
            at: Some(now - 180),
        },
        Some(Some(now - 180)),
    );
    assert_eq!(
        repo.source_note(now).as_deref(),
        Some("remote unreachable, showing cache from 3m ago")
    );
    let root = TempDir::new().unwrap();
    let repo = Noted::open(&root, Provenance::Cache { at: None }, Some(None));
    assert_eq!(
        repo.source_note(now).as_deref(),
        Some("remote unreachable, no fetch succeeded yet")
    );
}

#[test]
fn a_project_adds_nothing_under_local_authority_or_before_a_system_is_open() {
    let root = TempDir::new().unwrap();
    let repo = project(&root);
    assert_eq!(repo.source_note(1_000_000), None);
    repo.use_authority(Arc::new(LocalAuthority::new(engine(), Default::default())));
    assert_eq!(repo.source_note(1_000_000), None);
}

/// A window of another process on `host`'s project: it holds no writer and opens no system.
fn client_window(host: &ProjectRepo) -> ProjectRepo {
    let reader = crate::StateStore::open_reader(host.location()).unwrap();
    ProjectRepo::new(host.location().clone(), host.git().clone())
        .with_state(crate::StateHandle::Reader(Arc::new(reader)))
}

#[test]
fn a_client_window_shows_the_provenance_the_engine_host_published() {
    let root = TempDir::new().unwrap();
    let now = 1_000_000;
    let host = Noted::open(&root, Provenance::Remote { at: now - 4 }, None);
    let client = client_window(&host);
    assert!(client.opened_authority().is_none());
    // Nothing is published yet.
    assert_eq!(client.source_note(now), None);

    assert!(host.publish_source_facts().unwrap());
    assert_eq!(client.source_note(now).as_deref(), Some("remote, 4 s ago"));
    assert_eq!(
        client.source_note(now + 60).as_deref(),
        Some("remote, 1 min ago")
    );
    // The same facts are not written again.
    assert!(!host.publish_source_facts().unwrap());

    let root = TempDir::new().unwrap();
    let host = Noted::open(
        &root,
        Provenance::Cache {
            at: Some(now - 300),
        },
        None,
    );
    let client = client_window(&host);
    host.publish_source_facts().unwrap();
    assert_eq!(client.source_note(now).as_deref(), Some("cache, 5 min ago"));
}

#[test]
fn a_client_window_says_the_remote_is_unreachable_when_the_engine_host_does() {
    let root = TempDir::new().unwrap();
    let now = 1_000_000;
    let host = Noted::open(
        &root,
        Provenance::Cache {
            at: Some(now - 180),
        },
        Some(Some(now - 180)),
    );
    let client = client_window(&host);
    host.publish_source_facts().unwrap();
    assert_eq!(
        client.source_note(now).as_deref(),
        Some("remote unreachable, showing cache from 3m ago")
    );

    let root = TempDir::new().unwrap();
    let host = Noted::open(&root, Provenance::Cache { at: None }, Some(None));
    let client = client_window(&host);
    host.publish_source_facts().unwrap();
    assert_eq!(
        client.source_note(now).as_deref(),
        Some("remote unreachable, no fetch succeeded yet")
    );
}

#[test]
fn a_client_window_shows_nothing_once_the_engine_host_is_under_local_authority() {
    let root = TempDir::new().unwrap();
    let now = 1_000_000;
    let host = Noted::open(&root, Provenance::Remote { at: now - 4 }, None);
    let client = client_window(&host);
    host.publish_source_facts().unwrap();
    assert!(client.source_note(now).is_some());

    host.use_authority(Arc::new(LocalAuthority::new(engine(), Default::default())));
    assert!(host.publish_source_facts().unwrap());
    assert_eq!(client.source_note(now), None);
    // The host itself never reads the published facts.
    assert_eq!(host.source_note(now), None);
}

#[gpui::test]
async fn a_shared_state_lists_no_hosted_records_and_cedes_nothing_by_default(
    _cx: &mut TestAppContext,
) {
    let state = FakeState::losing(0);
    assert_eq!(state.list(RecordKind::Hosted).await.unwrap(), Vec::new());
    let error = state
        .cede(vec![RecordWrite {
            key: RecordKey::Lane {
                engine: EngineId::new("hosted-1").unwrap(),
                lane: "l1".to_string(),
            },
            expected: Some("v1".to_string()),
            body: None,
        }])
        .await
        .unwrap_err();
    assert!(matches!(error, StateError::Denied(_)), "{error:?}");
    assert!(state.swaps.lock().is_empty());
}
