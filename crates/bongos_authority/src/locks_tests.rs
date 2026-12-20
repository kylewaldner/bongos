use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bongos_project_repo::{
    Location, SharedLocks, StateApplyHooks, StateError, StateStore, StateWriter,
};
use bongos_project_repo_model::authority::{
    EngineId, LockRecord, RecordKey, RetryPolicy, UnixSeconds,
};
use gpui::TestAppContext;

use crate::locks::{LockClock, LockView, RemoteLocks};
use crate::store::{RemoteConfig, RemoteStore};
use crate::store_tests::{Fixture, NoWait};

/// How long the locks these tests take last.
const EXPIRY: u64 = 600;
/// The start of every test clock; the tests move it by offsets from here.
const START: UnixSeconds = 1_000_000;
const LOCK: &str = "release";

struct TestClock(AtomicU64);

impl TestClock {
    fn advance(&self, seconds: u64) {
        self.0.fetch_add(seconds, Ordering::SeqCst);
    }
}

impl LockClock for TestClock {
    fn now(&self) -> UnixSeconds {
        self.0.load(Ordering::SeqCst)
    }
}

/// One bongos: its locks, its own clock and its own state store.
struct Engine {
    locks: RemoteLocks,
    clock: Arc<TestClock>,
    state: Arc<StateWriter>,
}

impl Engine {
    async fn views(&self) -> Vec<LockView> {
        self.locks.views().await.unwrap()
    }

    async fn view(&self) -> LockView {
        let views = self.views().await;
        assert_eq!(views.len(), 1, "{views:?}");
        views.into_iter().next().unwrap()
    }
}

fn state_writer(fixture: &Fixture, folder: &str) -> Arc<StateWriter> {
    let folder = fixture.root.path().join(folder);
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let location = Location {
        id: "locks-test".to_string(),
        folder: folder.clone(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        state,
        files: folder.join("files"),
        remote: None,
        converted_from: None,
    };
    Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap())
}

/// A bongos named `engine`, working in the folder `folder`, on `remote`.
fn engine_at(
    fixture: &Fixture,
    cx: &TestAppContext,
    folder: &str,
    engine: &str,
    remote: String,
) -> Engine {
    let directory = Fixture::repository(&fixture.git, fixture.root.path(), folder);
    let store = RemoteStore::new(
        RemoteConfig {
            git: fixture.git.clone(),
            directory,
            remote,
            engine: EngineId::new(engine).unwrap(),
            handoff: 1,
            retry: RetryPolicy {
                max: 3,
                base_delay: Duration::from_millis(1),
                max_delay: Duration::from_millis(1),
            },
        },
        Arc::new(NoWait),
        cx.executor(),
    );
    let clock = Arc::new(TestClock(AtomicU64::new(START)));
    let state = state_writer(fixture, &format!("{folder}-project"));
    Engine {
        locks: RemoteLocks::new(&store, state.clone(), clock.clone(), EXPIRY),
        clock,
        state,
    }
}

fn engine(fixture: &Fixture, cx: &TestAppContext, name: &str) -> Engine {
    engine_at(fixture, cx, name, name, fixture.url())
}

fn id(name: &str) -> EngineId {
    EngineId::new(name).unwrap()
}

fn lock_key() -> RecordKey {
    RecordKey::Lock(LOCK.to_string())
}

#[gpui::test]
async fn first_use_lists_no_locks_and_a_take_succeeds(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    let a = engine(&fixture, cx, "engine-a");

    assert!(a.locks.list().await.unwrap().is_empty());
    let taken = a.locks.take(LOCK, "cutting a release").await.unwrap();
    assert_eq!(
        taken,
        LockRecord {
            holder: id("engine-a"),
            purpose: "cutting a release".to_string(),
            taken_at: START,
            expiry_seconds: EXPIRY,
        }
    );
    let commit = fixture
        .remote_value(&lock_key())
        .expect("the lock ref exists");
    assert_eq!(lock_key().ref_name(), format!("refs/bongos/locks/{LOCK}"));
    assert_eq!(
        a.locks.list().await.unwrap(),
        [(LOCK.to_string(), taken.clone())]
    );
    let view = a.view().await;
    assert_eq!(view.commit, commit);
    assert_eq!(view.first_seen, START);
    assert_eq!(view.age_seconds, 0);
    assert!(!view.expired);
}

#[gpui::test]
async fn an_unreachable_remote_takes_nothing_and_an_unreleased_lock_expires(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    let missing = fixture.root.path().join("no-such-remote.git");
    let offline = engine_at(
        &fixture,
        cx,
        "engine-a-offline",
        "engine-a",
        missing.to_string_lossy().to_string(),
    );

    let error = offline.locks.take(LOCK, "deploy").await.unwrap_err();
    assert!(
        matches!(error, StateError::RemoteUnreachable(_)),
        "{error:?}"
    );
    assert_eq!(fixture.remote_value(&lock_key()), None);
    let error = offline.locks.list().await.unwrap_err();
    assert!(
        matches!(error, StateError::RemoteUnreachable(_)),
        "{error:?}"
    );

    // The same engine takes the lock while reachable, then cannot reach the remote to release.
    let a = engine(&fixture, cx, "engine-a");
    a.locks.take(LOCK, "deploy").await.unwrap();
    let commit = fixture.remote_value(&lock_key());
    let error = offline.locks.release(LOCK).await.unwrap_err();
    assert!(
        matches!(error, StateError::RemoteUnreachable(_)),
        "{error:?}"
    );
    assert_eq!(fixture.remote_value(&lock_key()), commit);

    let b = engine(&fixture, cx, "engine-b");
    assert!(!b.view().await.expired);
    b.clock.advance(EXPIRY);
    assert!(b.view().await.expired);
}

#[gpui::test]
async fn a_dead_holders_lock_expires_from_first_sight_not_before(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    let a = engine(&fixture, cx, "engine-a");
    let b = engine(&fixture, cx, "engine-b");
    // The holder's clock is far behind the reader's; only the reader's clock counts.
    b.clock.advance(100 * EXPIRY);
    let taken = a.locks.take(LOCK, "migration").await.unwrap();
    drop(a);

    let first = b.view().await;
    assert_eq!(first.record, taken);
    assert_eq!(first.first_seen, START + 100 * EXPIRY);
    assert!(!first.expired);
    b.clock.advance(EXPIRY - 1);
    let view = b.view().await;
    assert!(!view.expired);
    assert_eq!(view.age_seconds, EXPIRY - 1);
    assert_eq!(view.first_seen, first.first_seen);
    b.clock.advance(1);
    assert!(b.view().await.expired);

    // The first sighting is kept in the store, so a reopened bongos still sees it expired.
    let reopened = Engine {
        locks: RemoteLocks::new(
            &RemoteStore::new(
                RemoteConfig {
                    git: fixture.git.clone(),
                    directory: Fixture::repository(&fixture.git, fixture.root.path(), "reopened"),
                    remote: fixture.url(),
                    engine: id("engine-b"),
                    handoff: 1,
                    retry: RetryPolicy::default(),
                },
                Arc::new(NoWait),
                cx.executor(),
            ),
            b.state.clone(),
            b.clock.clone(),
            EXPIRY,
        ),
        clock: b.clock.clone(),
        state: b.state.clone(),
    };
    assert!(reopened.view().await.expired);

    // Another reader counts from its own first sight.
    let c = engine(&fixture, cx, "engine-c");
    c.clock.advance(200 * EXPIRY);
    assert!(!c.view().await.expired);

    // An expired lock of another engine is still reported held, and nothing is written.
    let commit = fixture.remote_value(&lock_key());
    assert_eq!(b.locks.take(LOCK, "mine now").await.unwrap(), taken);
    assert_eq!(fixture.remote_value(&lock_key()), commit);
}

#[gpui::test]
async fn a_retained_lock_is_held_and_a_renewed_lock_survives_a_stale_break(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    let a = engine(&fixture, cx, "engine-a");
    let b = engine(&fixture, cx, "engine-b");
    let taken = a.locks.take(LOCK, "index rebuild").await.unwrap();

    let seen = b.view().await;
    assert!(!seen.expired);
    let held = b.locks.take(LOCK, "something else").await.unwrap();
    assert_eq!(held, taken);
    assert_eq!(held.holder, id("engine-a"));
    assert_eq!(fixture.remote_value(&lock_key()), Some(seen.commit.clone()));

    a.locks.renew(LOCK).await.unwrap();
    let renewed = fixture.remote_value(&lock_key()).unwrap();
    assert_ne!(renewed, seen.commit);

    let error = b.locks.break_lock(LOCK, &seen.record).await.unwrap_err();
    assert_eq!(error, StateError::Contention { attempts: 1 });
    assert_eq!(fixture.remote_value(&lock_key()), Some(renewed.clone()));

    // A renewed lock is a new commit, so its expiry counts from when it was first seen.
    b.clock.advance(EXPIRY);
    let fresh = b.view().await;
    assert_eq!(fresh.commit, renewed);
    assert!(!fresh.expired);
    b.locks.break_lock(LOCK, &fresh.record).await.unwrap();
    assert_eq!(fixture.remote_value(&lock_key()), None);
    assert!(b.views().await.is_empty());
}

#[gpui::test]
async fn a_lock_taken_again_in_the_same_second_survives_a_break_from_a_stale_view(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    let a = engine(&fixture, cx, "engine-a");
    let c = engine(&fixture, cx, "engine-c");
    let first = a.locks.take(LOCK, "deploy").await.unwrap();
    let stale = c.view().await;
    assert_eq!(stale.record, first);

    // Released and taken again with the same purpose at the same clock value.
    a.locks.release(LOCK).await.unwrap();
    let again = a.locks.take(LOCK, "deploy").await.unwrap();
    assert_ne!(again, first);
    assert!(again.taken_at > first.taken_at);
    let live = fixture.remote_value(&lock_key()).unwrap();
    assert_ne!(live, stale.commit);

    let error = c.locks.break_lock(LOCK, &stale.record).await.unwrap_err();
    assert_eq!(error, StateError::Contention { attempts: 1 });
    assert_eq!(fixture.remote_value(&lock_key()), Some(live));
    assert_eq!(a.view().await.record, again);
}

#[gpui::test]
async fn a_lock_taken_again_does_not_inherit_the_old_first_sighting(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    let a = engine(&fixture, cx, "engine-a");
    let c = engine(&fixture, cx, "engine-c");
    a.locks.take(LOCK, "deploy").await.unwrap();
    let old = c.view().await;
    assert_eq!(old.first_seen, START);

    // The old lock would be expired for the reader by now.
    c.clock.advance(EXPIRY);
    a.locks.release(LOCK).await.unwrap();
    a.locks.take(LOCK, "deploy").await.unwrap();

    let fresh = c.view().await;
    assert_ne!(fresh.commit, old.commit);
    assert_ne!(fresh.record, old.record);
    assert_eq!(fresh.first_seen, START + EXPIRY);
    assert_eq!(fresh.age_seconds, 0);
    assert!(!fresh.expired);
}

#[gpui::test]
async fn two_takers_race_and_exactly_one_wins(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    let a = engine(&fixture, cx, "engine-a");
    let b = engine(&fixture, cx, "engine-b");

    let (from_a, from_b) =
        futures::join!(a.locks.take(LOCK, "from a"), b.locks.take(LOCK, "from b"));
    let (from_a, from_b) = (from_a.unwrap(), from_b.unwrap());
    // Each answers the lock as it stands; both name the one winner.
    assert_eq!(from_a, from_b);
    let winner = from_a.holder.clone();
    assert!(
        winner == id("engine-a") || winner == id("engine-b"),
        "{winner}"
    );

    let c = engine(&fixture, cx, "engine-c");
    assert_eq!(c.view().await.record, from_a);
}

#[gpui::test]
async fn two_breakers_race_and_exactly_one_wins(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    let a = engine(&fixture, cx, "engine-a");
    let b = engine(&fixture, cx, "engine-b");
    let c = engine(&fixture, cx, "engine-c");
    a.locks.take(LOCK, "stuck").await.unwrap();
    let seen_b = b.view().await.record;
    let seen_c = c.view().await.record;

    let (from_b, from_c) = futures::join!(
        b.locks.break_lock(LOCK, &seen_b),
        c.locks.break_lock(LOCK, &seen_c)
    );
    match (&from_b, &from_c) {
        (Ok(()), Err(error)) | (Err(error), Ok(())) => {
            assert_eq!(*error, StateError::Contention { attempts: 1 });
        }
        other => panic!("exactly one break must win: {other:?}"),
    }
    assert_eq!(fixture.remote_value(&lock_key()), None);
}

#[gpui::test]
async fn an_own_leftover_lock_is_taken_again_and_others_cannot_release_it(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    let a = engine(&fixture, cx, "engine-a");
    let b = engine(&fixture, cx, "engine-b");
    let first = a.locks.take(LOCK, "build").await.unwrap();
    let leftover = fixture.remote_value(&lock_key()).unwrap();

    // The same engine after a restart takes its own leftover lock again.
    let restarted = engine_at(
        &fixture,
        cx,
        "engine-a-restarted",
        "engine-a",
        fixture.url(),
    );
    let again = restarted.locks.take(LOCK, "build again").await.unwrap();
    assert_eq!(again.holder, id("engine-a"));
    assert_eq!(again.purpose, "build again");
    assert!(again.taken_at > first.taken_at);
    let retaken = fixture.remote_value(&lock_key()).unwrap();
    assert_ne!(retaken, leftover);

    let error = b.locks.release(LOCK).await.unwrap_err();
    assert!(matches!(error, StateError::Denied(_)), "{error:?}");
    let error = b.locks.renew(LOCK).await.unwrap_err();
    assert!(matches!(error, StateError::Denied(_)), "{error:?}");
    assert_eq!(fixture.remote_value(&lock_key()), Some(retaken));

    a.locks.release(LOCK).await.unwrap();
    assert_eq!(fixture.remote_value(&lock_key()), None);
    // Releasing a lock that is gone changes nothing.
    a.locks.release(LOCK).await.unwrap();
    let error = a.locks.renew(LOCK).await.unwrap_err();
    assert!(matches!(error, StateError::Denied(_)), "{error:?}");

    let error = a.locks.take("../escape", "bad name").await.unwrap_err();
    assert!(matches!(error, StateError::Denied(_)), "{error:?}");
}

#[gpui::test]
async fn expired_lists_only_the_locks_expired_by_this_readers_first_sight(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    let a = engine(&fixture, cx, "engine-a");
    let b = engine(&fixture, cx, "engine-b");
    let taken = a.locks.take(LOCK, "migration").await.unwrap();
    drop(a);

    assert_eq!(
        b.locks.expired().await.unwrap(),
        Vec::new(),
        "first seen now"
    );
    b.clock.advance(EXPIRY - 1);
    assert_eq!(b.locks.expired().await.unwrap(), Vec::new());
    b.clock.advance(1);
    assert_eq!(
        b.locks.expired().await.unwrap(),
        vec![(LOCK.to_string(), taken.clone())]
    );
    // A break with the record seen in that answer removes it.
    b.locks.break_lock(LOCK, &taken).await.unwrap();
    assert!(b.locks.expired().await.unwrap().is_empty());
    assert!(b.views().await.is_empty());
}
