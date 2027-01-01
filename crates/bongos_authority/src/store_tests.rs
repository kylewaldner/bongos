use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bongos_core::time::{FakeClock, Timestamp};
use bongos_project_repo::{
    Decision, Fresh, Git, Identity, LedgerAppend, RecordWrite, RefSwap, RetryWaiter, SharedState,
    StateError, SwapOutcome, swap_with_retry,
};
use bongos_project_repo_model::authority::{
    EngineId, RecordKey, RecordKind, RetryPolicy, STATE_SCHEMA, UnixSeconds,
};
use futures::executor::block_on;
use futures::future::pending;
use gpui::{Task, TestAppContext};
use tempfile::TempDir;

use crate::store::{RecordFile, RemoteConfig, RemoteStore, write_record_commit};

pub(crate) struct NoWait;

impl RetryWaiter for NoWait {
    fn jitter(&self) -> f64 {
        0.0
    }
    fn wait(&self, _delay: Duration) -> Task<()> {
        Task::ready(())
    }
}

pub(crate) fn git() -> Git {
    Git::locate().expect("git is installed").isolated()
}

/// A bare remote and a seeding repository in one fresh temporary folder.
pub(crate) struct Fixture {
    pub(crate) root: TempDir,
    pub(crate) git: Git,
    pub(crate) remote: PathBuf,
    pub(crate) seed: PathBuf,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        let root = TempDir::new().unwrap();
        let git = git();
        let remote = root.path().join("remote.git");
        std::fs::create_dir(&remote).unwrap();
        block_on(git.run(&remote, &["init", "--bare", "-q", "."])).unwrap();
        let seed = Self::repository(&git, root.path(), "seed");
        Fixture {
            root,
            git,
            remote,
            seed,
        }
    }

    pub(crate) fn repository(git: &Git, root: &Path, name: &str) -> PathBuf {
        let directory = root.join(name);
        std::fs::create_dir(&directory).unwrap();
        block_on(git.init_repo(&directory, "main")).unwrap();
        directory
    }

    pub(crate) fn url(&self) -> String {
        self.remote.to_string_lossy().to_string()
    }

    fn store(&self, cx: &TestAppContext, name: &str, handoff: u64) -> RemoteStore {
        self.store_at(cx, name, handoff, self.url())
    }

    fn store_at(
        &self,
        cx: &TestAppContext,
        name: &str,
        handoff: u64,
        remote: String,
    ) -> RemoteStore {
        let directory = Self::repository(&self.git, self.root.path(), name);
        RemoteStore::new(
            RemoteConfig {
                git: self.git.clone(),
                directory,
                remote,
                engine: EngineId::new(name).unwrap(),
                handoff,
                retry: RetryPolicy {
                    max: 3,
                    base_delay: Duration::from_millis(1),
                    max_delay: Duration::from_millis(1),
                },
            },
            Arc::new(NoWait),
            cx.executor(),
        )
    }

    /// The commit `key` holds on the remote.
    pub(crate) fn remote_value(&self, key: &RecordKey) -> Option<String> {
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

    /// Sets `key` on the remote to `record`, whatever it held.
    pub(crate) fn put(&self, key: &RecordKey, record: RecordFile) -> String {
        let commit = block_on(write_record_commit(
            &self.git,
            &self.seed,
            &Identity::default(),
            &record,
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

    /// Deletes `key` on the remote, whatever it held.
    fn delete(&self, key: &RecordKey) {
        let swap = RefSwap {
            reference: key.ref_name(),
            new: None,
            expected: self.remote_value(key),
        };
        block_on(
            self.git
                .push_cas(&self.seed, &self.url(), &[swap], pending()),
        )
        .unwrap();
    }

    pub(crate) fn put_meta(&self, handoff: u64) -> String {
        self.put(&RecordKey::Meta, RecordFile::new(handoff, "meta"))
    }
}

fn task(name: &str) -> RecordKey {
    RecordKey::Task(name.to_string())
}

fn create(key: RecordKey, body: &str) -> RecordWrite {
    RecordWrite {
        key,
        expected: None,
        body: Some(body.to_string()),
    }
}

fn replace(key: RecordKey, expected: &str, body: &str) -> RecordWrite {
    RecordWrite {
        key,
        expected: Some(expected.to_string()),
        body: Some(body.to_string()),
    }
}

async fn body(store: &RemoteStore, key: &RecordKey) -> Option<String> {
    store
        .read_fresh(std::slice::from_ref(key))
        .await
        .unwrap()
        .get(key)
        .map(|record| record.body.clone())
}

#[gpui::test]
async fn first_use_with_no_meta_refuses_writes(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    let store = fixture.store(cx, "engine-a", 0);
    let error = store
        .swap(vec![create(task("t1"), "one")])
        .await
        .unwrap_err();
    assert_eq!(error, StateError::NoRemoteState);
    assert_eq!(
        error.to_string(),
        "the project has no remote state at this handoff"
    );
    let error = store
        .append(LedgerAppend {
            engine: EngineId::new("engine-a").unwrap(),
            entries: vec!["first".to_string()],
        })
        .await
        .unwrap_err();
    assert_eq!(error, StateError::NoRemoteState);
    assert_eq!(fixture.remote_value(&task("t1")), None);
}

#[gpui::test]
async fn an_unreachable_remote_leaves_local_state_untouched(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    let missing = fixture.root.path().join("no-such-remote.git");
    let store = fixture.store_at(cx, "engine-a", 1, missing.to_string_lossy().to_string());
    let local = fixture.root.path().join("engine-a");
    let refs_before = block_on(fixture.git.run(&local, &["for-each-ref"])).unwrap();
    let objects_before = block_on(fixture.git.run(&local, &["count-objects"])).unwrap();

    let error = store
        .swap(vec![create(task("t1"), "one")])
        .await
        .unwrap_err();
    assert!(
        matches!(error, StateError::RemoteUnreachable(_)),
        "{error:?}"
    );
    let error = store
        .append(LedgerAppend {
            engine: EngineId::new("engine-a").unwrap(),
            entries: vec!["first".to_string()],
        })
        .await
        .unwrap_err();
    assert!(
        matches!(error, StateError::RemoteUnreachable(_)),
        "{error:?}"
    );
    let error = store.read_fresh(&[task("t1")]).await.unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<StateError>(),
            Some(StateError::RemoteUnreachable(_))
        ),
        "{error:?}"
    );

    assert_eq!(
        block_on(fixture.git.run(&local, &["for-each-ref"])).unwrap(),
        refs_before
    );
    assert_eq!(
        block_on(fixture.git.run(&local, &["count-objects"])).unwrap(),
        objects_before
    );
}

#[gpui::test]
async fn a_multi_record_change_is_one_atomic_push(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    let a = fixture.store(cx, "engine-a", 1);
    let b = fixture.store(cx, "engine-b", 1);

    let swapped = a
        .swap(vec![create(task("t1"), "a1"), create(task("t2"), "b1")])
        .await
        .unwrap();
    assert_eq!(swapped.versions.len(), 2);
    let fresh = a.read_fresh(&[task("t1"), task("t2")]).await.unwrap();
    let t1 = fresh.version(&task("t1")).unwrap();
    let t2 = fresh.version(&task("t2")).unwrap();
    assert_eq!(fixture.remote_value(&task("t1")), Some(t1.clone()));
    assert_eq!(fixture.remote_value(&task("t2")), Some(t2.clone()));

    // Another engine moves t2, so a's lease on it is stale.
    b.swap(vec![replace(task("t2"), &t2, "b2")]).await.unwrap();
    let moved = fixture.remote_value(&task("t2"));

    let error = a
        .swap(vec![
            replace(task("t1"), &t1, "a2"),
            replace(task("t2"), &t2, "a2"),
        ])
        .await
        .unwrap_err();
    assert_eq!(error, StateError::Contention { attempts: 1 });
    // Nothing of the change landed.
    assert_eq!(fixture.remote_value(&task("t1")), Some(t1));
    assert_eq!(fixture.remote_value(&task("t2")), moved);
    assert_eq!(body(&a, &task("t1")).await.as_deref(), Some("a1"));
    assert_eq!(body(&a, &task("t2")).await.as_deref(), Some("b2"));
}

#[gpui::test]
async fn records_of_another_handoff_are_dropped_by_readers(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    fixture.put(&task("retained"), RecordFile::new(2, "newer marker"));
    fixture.put(&task("old"), RecordFile::new(0, "older"));
    fixture.put(&task("current"), RecordFile::new(1, "current"));
    let store = fixture.store(cx, "engine-a", 1);

    let fresh = store
        .read_fresh(&[
            task("retained"),
            task("old"),
            task("current"),
            task("absent"),
        ])
        .await
        .unwrap();
    assert_eq!(fresh.records.len(), 1);
    assert_eq!(fresh.get(&task("current")).unwrap().body, "current");
}

#[gpui::test]
async fn a_record_of_an_older_handoff_is_replaced_by_a_create(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    let old = fixture.put(&task("t1"), RecordFile::new(0, "older"));
    let store = fixture.store(cx, "engine-a", 1);
    assert_eq!(body(&store, &task("t1")).await, None);

    let swapped = store
        .swap(vec![create(task("t1"), "current")])
        .await
        .unwrap();
    let written = swapped.versions[0].1.clone().unwrap();
    assert_ne!(written, old);
    assert_eq!(fixture.remote_value(&task("t1")), Some(written));
    let reader = fixture.store(cx, "engine-b", 1);
    assert_eq!(body(&reader, &task("t1")).await.as_deref(), Some("current"));
}

#[gpui::test]
async fn two_swaps_on_one_task_one_wins_and_the_loser_re_reads(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    let a = fixture.store(cx, "engine-a", 1);
    let b = fixture.store(cx, "engine-b", 1);

    let (from_a, from_b) = futures::join!(
        a.swap(vec![create(task("t1"), "from a")]),
        b.swap(vec![create(task("t1"), "from b")]),
    );
    let (winner, loser, loser_body) = match (&from_a, &from_b) {
        (Ok(_), Err(error)) => {
            assert_eq!(*error, StateError::Contention { attempts: 1 });
            ("from a", &b, "from b")
        }
        (Err(error), Ok(_)) => {
            assert_eq!(*error, StateError::Contention { attempts: 1 });
            ("from b", &a, "from a")
        }
        other => panic!("exactly one swap must win: {other:?}"),
    };
    assert_eq!(body(loser, &task("t1")).await.as_deref(), Some(winner));

    let mut seen = Vec::new();
    let outcome = swap_with_retry(
        loser,
        &[task("t1")],
        |fresh: &Fresh| {
            let record = fresh.get(&task("t1"));
            seen.push(record.map(|record| record.body.clone()));
            Decision::Writes(vec![RecordWrite {
                key: task("t1"),
                expected: fresh.version(&task("t1")),
                body: Some(loser_body.to_string()),
            }])
        },
        RetryPolicy::default(),
        &NoWait,
    )
    .await
    .unwrap();
    assert!(matches!(outcome, SwapOutcome::Written(_)));
    assert_eq!(seen, [Some(winner.to_string())]);
    assert_eq!(body(loser, &task("t1")).await.as_deref(), Some(loser_body));
}

#[gpui::test]
async fn a_write_after_the_meta_moved_is_handed_over(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    let store = fixture.store(cx, "engine-a", 1);
    store.swap(vec![create(task("t1"), "one")]).await.unwrap();
    let version = store
        .read_fresh(&[task("t1")])
        .await
        .unwrap()
        .version(&task("t1"))
        .unwrap();

    fixture.put_meta(2);
    let error = store
        .swap(vec![replace(task("t1"), &version, "two")])
        .await
        .unwrap_err();
    assert_eq!(error, StateError::HandedOver { ours: 1, theirs: 2 });
    let error = store
        .append(LedgerAppend {
            engine: EngineId::new("engine-a").unwrap(),
            entries: vec!["late".to_string()],
        })
        .await
        .unwrap_err();
    assert_eq!(error, StateError::HandedOver { ours: 1, theirs: 2 });
    assert_eq!(fixture.remote_value(&task("t1")), Some(version));
}

// Edge (D13 close marker alone): a meta record still at this engine's handoff 1 but closed at
// handoff 2 (`closed = 2`) refuses every write of the engine as handed over to 2, though the
// meta record's own handoff number never moved; a marker at or below 1 closes nothing.
#[gpui::test]
async fn a_meta_record_closed_at_a_higher_handoff_refuses_writes_at_its_own_number(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put(&RecordKey::Meta, RecordFile::new(1, "closed = 1\n"));
    let store = fixture.store(cx, "engine-a", 1);
    store.swap(vec![create(task("t1"), "one")]).await.unwrap();
    let version = fixture.remote_value(&task("t1")).unwrap();

    fixture.put(&RecordKey::Meta, RecordFile::new(1, "closed = 2\n"));
    let error = store
        .swap(vec![replace(task("t1"), &version, "two")])
        .await
        .unwrap_err();
    assert_eq!(error, StateError::HandedOver { ours: 1, theirs: 2 });
    let error = store
        .append(LedgerAppend {
            engine: EngineId::new("engine-a").unwrap(),
            entries: vec!["late".to_string()],
        })
        .await
        .unwrap_err();
    assert_eq!(error, StateError::HandedOver { ours: 1, theirs: 2 });
    assert_eq!(fixture.remote_value(&task("t1")), Some(version));
}

#[gpui::test]
async fn a_record_of_a_newer_schema_is_never_written_over(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    let newer = fixture.put(
        &task("t1"),
        RecordFile {
            schema: STATE_SCHEMA + 1,
            handoff: 1,
            body: "from the future".to_string(),
        },
    );
    fixture.put(
        &task("t0"),
        RecordFile {
            schema: STATE_SCHEMA - 1,
            handoff: 1,
            body: "from the past".to_string(),
        },
    );
    let store = fixture.store(cx, "engine-a", 1);

    let error = store
        .swap(vec![replace(task("t1"), &newer, "mine")])
        .await
        .unwrap_err();
    assert_eq!(
        error,
        StateError::SchemaTooNew {
            found: STATE_SCHEMA + 1,
            known: STATE_SCHEMA
        }
    );
    assert_eq!(
        error.to_string(),
        format!(
            "the project's state was written by a newer bongos (schema {}; this bongos knows schema {}); install a newer release",
            STATE_SCHEMA + 1,
            STATE_SCHEMA
        )
    );
    assert_eq!(fixture.remote_value(&task("t1")), Some(newer));
    // An older record is read and upgraded in memory.
    assert_eq!(
        body(&store, &task("t0")).await.as_deref(),
        Some("from the past")
    );
}

#[gpui::test]
async fn an_append_of_three_entries_is_one_push_of_three_commits_in_order(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    let store = fixture.store(cx, "engine-a", 1);
    let engine = EngineId::new("engine-a").unwrap();
    assert_eq!(
        fixture.remote_value(&RecordKey::Ledger(engine.clone())),
        None
    );
    store
        .append(LedgerAppend {
            engine: engine.clone(),
            entries: vec![
                "first".to_string(),
                "second".to_string(),
                "third".to_string(),
            ],
        })
        .await
        .unwrap();
    assert_eq!(
        store.read_ledger(engine.clone()).await.unwrap(),
        ["first", "second", "third"]
    );

    // The one push moved the ref from nothing to a chain of three first-parent commits.
    let local = fixture.root.path().join("engine-a");
    let mut commit = fixture
        .remote_value(&RecordKey::Ledger(engine.clone()))
        .unwrap();
    let mut length = 1;
    while let Some(parent) = block_on(fixture.git.parents_of(&local, &commit))
        .unwrap()
        .into_iter()
        .next()
    {
        commit = parent;
        length += 1;
    }
    assert_eq!(length, 3);
}

/// Rows appended to one engine's ledger by the growth tests.
const LEDGER_GROWTH_ROWS: usize = 5000;
/// Rows per append in the growth tests (the ledger writer's own batch limit is 50).
const LEDGER_GROWTH_BATCH: usize = 50;
/// The most commits the remote ledger chain may hold after `LEDGER_GROWTH_ROWS` rows.
const LEDGER_CHAIN_BOUND: usize = 4100;

/// Appends `LEDGER_GROWTH_ROWS` rows named `row-<n>` in batches.
async fn append_growth_rows(store: &RemoteStore, engine: &EngineId) {
    for batch in 0..LEDGER_GROWTH_ROWS / LEDGER_GROWTH_BATCH {
        let entries = (0..LEDGER_GROWTH_BATCH)
            .map(|offset| format!("row-{}", batch * LEDGER_GROWTH_BATCH + offset))
            .collect();
        store
            .append(LedgerAppend {
                engine: engine.clone(),
                entries,
            })
            .await
            .unwrap();
    }
}

#[gpui::test]
async fn ledger_chain_stays_bounded_after_many_rows(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    let store = fixture.store(cx, "engine-a", 1);
    let engine = EngineId::new("engine-a").unwrap();
    append_growth_rows(&store, &engine).await;

    let reference = RecordKey::Ledger(engine.clone()).ref_name();
    let count = block_on(fixture.git.run(
        &fixture.remote,
        &["rev-list", "--first-parent", "--count", &reference],
    ))
    .unwrap();
    let count: usize = count.trim().parse().unwrap();
    assert!(
        count <= LEDGER_CHAIN_BOUND,
        "the ledger chain holds {count} commits after {LEDGER_GROWTH_ROWS} rows"
    );
}

#[gpui::test]
async fn ledger_rows_appended_after_rotation_are_readable(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    let store = fixture.store(cx, "engine-a", 1);
    let engine = EngineId::new("engine-a").unwrap();
    append_growth_rows(&store, &engine).await;
    store
        .append(LedgerAppend {
            engine: engine.clone(),
            entries: vec!["final-row".to_string()],
        })
        .await
        .unwrap();

    let entries = store.read_ledger(engine.clone()).await.unwrap();
    let last = LEDGER_GROWTH_ROWS - 1;
    let tail: Vec<&str> = entries
        .iter()
        .rev()
        .take(4)
        .rev()
        .map(String::as_str)
        .collect();
    assert_eq!(
        tail,
        [
            format!("row-{}", last - 2).as_str(),
            format!("row-{}", last - 1).as_str(),
            format!("row-{last}").as_str(),
            "final-row"
        ]
    );
}

#[gpui::test]
async fn ledger_appends_form_a_first_parent_chain(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    let store = fixture.store(cx, "engine-a", 1);
    let engine = EngineId::new("engine-a").unwrap();
    for entry in ["first", "second", "third"] {
        store
            .append(LedgerAppend {
                engine: engine.clone(),
                entries: vec![entry.to_string()],
            })
            .await
            .unwrap();
    }
    assert_eq!(
        store.read_ledger(engine.clone()).await.unwrap(),
        ["first", "second", "third"]
    );

    // Each entry's first parent is the entry before it; the first has none.
    let local = fixture.root.path().join("engine-a");
    let mut commit = fixture
        .remote_value(&RecordKey::Ledger(engine.clone()))
        .unwrap();
    let mut length = 1;
    loop {
        let parents = block_on(fixture.git.parents_of(&local, &commit)).unwrap();
        assert!(parents.len() <= 1, "{parents:?}");
        match parents.into_iter().next() {
            Some(parent) => {
                commit = parent;
                length += 1;
            }
            None => break,
        }
    }
    assert_eq!(length, 3);

    // Another engine's ledger and lanes are never written by this one.
    let other = EngineId::new("engine-b").unwrap();
    let error = store
        .append(LedgerAppend {
            engine: other.clone(),
            entries: vec!["not mine".to_string()],
        })
        .await
        .unwrap_err();
    assert!(matches!(error, StateError::Denied(_)), "{error:?}");
    let error = store
        .swap(vec![create(
            RecordKey::Lane {
                engine: other.clone(),
                lane: "l1".to_string(),
            },
            "not mine",
        )])
        .await
        .unwrap_err();
    assert!(matches!(error, StateError::Denied(_)), "{error:?}");
    assert_eq!(fixture.remote_value(&RecordKey::Ledger(other)), None);
}

fn hosted(name: &str) -> RecordKey {
    RecordKey::Hosted(name.to_string())
}

fn lane(engine: &str, lane: &str) -> RecordKey {
    RecordKey::Lane {
        engine: EngineId::new(engine).unwrap(),
        lane: lane.to_string(),
    }
}

fn delete(key: RecordKey, expected: &str) -> RecordWrite {
    RecordWrite {
        key,
        expected: Some(expected.to_string()),
        body: None,
    }
}

#[gpui::test]
async fn hosted_records_are_listed_as_the_last_fetch_mirrored(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    let store = fixture.store(cx, "engine-a", 1);
    // First use: nothing was ever fetched, nothing is listed.
    assert_eq!(store.list(RecordKind::Hosted).await.unwrap(), Vec::new());

    fixture.put_meta(1);
    fixture.put(&hosted("pass"), RecordFile::new(1, "pass"));
    fixture.put(&hosted("cancel-77"), RecordFile::new(1, "cancel"));
    fixture.put(&task("t1"), RecordFile::new(1, "task"));
    // Not fetched yet.
    assert_eq!(store.list(RecordKind::Hosted).await.unwrap(), Vec::new());

    store.fetch_all().await.unwrap();
    assert_eq!(
        store.list(RecordKind::Hosted).await.unwrap(),
        [hosted("cancel-77"), hosted("pass")]
    );

    // A ref written only on this machine is never listed.
    let local = fixture.root.path().join("engine-a");
    let meta = fixture.remote_value(&RecordKey::Meta).unwrap();
    block_on(
        fixture
            .git
            .run(&local, &["update-ref", &hosted("local").ref_name(), &meta]),
    )
    .unwrap();
    assert_eq!(
        store.list(RecordKind::Hosted).await.unwrap(),
        [hosted("cancel-77"), hosted("pass")]
    );

    // A record deleted on the remote is gone after the next fetch.
    fixture.delete(&hosted("pass"));
    store.fetch_all().await.unwrap();
    assert_eq!(
        store.list(RecordKind::Hosted).await.unwrap(),
        [hosted("cancel-77")]
    );
}

/// A remote at handoff 1 where `engine`'s lane `l1` holds task `t1`, and a task `t2` held by
/// nobody; answers the versions of the lane, `t1` and `t2`.
fn held(fixture: &Fixture, engine: &str) -> (String, String, String) {
    fixture.put_meta(1);
    let lane = fixture.put(&lane(engine, "l1"), RecordFile::new(1, "task = \"t1\"\n"));
    let t1 = fixture.put(&task("t1"), RecordFile::new(1, "held by l1"));
    let t2 = fixture.put(&task("t2"), RecordFile::new(1, "free"));
    (lane, t1, t2)
}

#[gpui::test]
async fn a_hosted_lane_is_ceded_with_its_task_in_one_push(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    let (lane_version, t1, _) = held(&fixture, "hosted-r1");
    let store = fixture.store(cx, "engine-a", 1);

    let swapped = store
        .cede(vec![
            delete(lane("hosted-r1", "l1"), &lane_version),
            replace(task("t1"), &t1, "taken over"),
        ])
        .await
        .unwrap();
    assert_eq!(swapped.versions.len(), 2);
    assert_eq!(fixture.remote_value(&lane("hosted-r1", "l1")), None);
    let written = fixture.remote_value(&task("t1")).unwrap();
    assert_ne!(written, t1);
    assert_eq!(swapped.versions[1], (task("t1"), Some(written)));
    assert_eq!(
        body(&store, &task("t1")).await.as_deref(),
        Some("taken over")
    );
}

#[gpui::test]
async fn a_cede_is_refused_unless_it_is_a_hosted_lane_with_its_own_task(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    let (hosted_lane, t1, t2) = held(&fixture, "hosted-r1");
    let pc_lane = fixture.put(
        &lane("engine-b", "l1"),
        RecordFile::new(1, "task = \"t1\"\n"),
    );
    let store = fixture.store(cx, "engine-a", 1);
    let unchanged = |fixture: &Fixture| {
        assert_eq!(
            fixture.remote_value(&lane("hosted-r1", "l1")),
            Some(hosted_lane.clone())
        );
        assert_eq!(
            fixture.remote_value(&lane("engine-b", "l1")),
            Some(pc_lane.clone())
        );
        assert_eq!(fixture.remote_value(&task("t1")), Some(t1.clone()));
        assert_eq!(fixture.remote_value(&task("t2")), Some(t2.clone()));
    };

    let refused = [
        // A PC engine's lane.
        vec![
            delete(lane("engine-b", "l1"), &pc_lane),
            replace(task("t1"), &t1, "mine"),
        ],
        // A lane alone.
        vec![delete(lane("hosted-r1", "l1"), &hosted_lane)],
        // The rewrite of a task the lane does not hold.
        vec![
            delete(lane("hosted-r1", "l1"), &hosted_lane),
            replace(task("t2"), &t2, "mine"),
        ],
        // A rewrite of the hosted lane instead of a delete.
        vec![
            replace(lane("hosted-r1", "l1"), &hosted_lane, "task = \"t1\"\n"),
            replace(task("t1"), &t1, "mine"),
        ],
        // Nothing to cede.
        vec![replace(task("t1"), &t1, "mine")],
    ];
    for writes in refused {
        let error = store.cede(writes.clone()).await.unwrap_err();
        assert!(
            matches!(error, StateError::Denied(_)),
            "{writes:?}: {error:?}"
        );
        unchanged(&fixture);
    }

    // A stale version of the lane, then of the task.
    let stale = [
        vec![
            delete(lane("hosted-r1", "l1"), &t2),
            replace(task("t1"), &t1, "mine"),
        ],
        vec![
            delete(lane("hosted-r1", "l1"), &hosted_lane),
            replace(task("t1"), &t2, "mine"),
        ],
    ];
    for writes in stale {
        let error = store.cede(writes.clone()).await.unwrap_err();
        assert_eq!(error, StateError::Contention { attempts: 1 }, "{writes:?}");
        unchanged(&fixture);
    }

    // A swap never writes another engine's lane, hosted or not.
    for (key, version) in [
        (lane("hosted-r1", "l1"), &hosted_lane),
        (lane("engine-b", "l1"), &pc_lane),
    ] {
        let error = store
            .swap(vec![delete(key, version), replace(task("t1"), &t1, "mine")])
            .await
            .unwrap_err();
        assert!(matches!(error, StateError::Denied(_)), "{error:?}");
        unchanged(&fixture);
    }
}

#[gpui::test]
async fn a_failed_hosted_cede_push_changes_neither_ref(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    let (lane_version, t1, _) = held(&fixture, "hosted-r1");
    // The remote refuses any change of the task ref and would accept the lane ref's delete on
    // its own, so only an atomic push leaves the lane ref in place too.
    let hook = fixture.remote.join("hooks").join("update");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\nif [ \"$1\" = '{}' ]; then exit 1; fi\nexit 0\n",
            task("t1").ref_name()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let store = fixture.store(cx, "engine-a", 1);

    let result = store
        .cede(vec![
            delete(lane("hosted-r1", "l1"), &lane_version),
            replace(task("t1"), &t1, "taken over"),
        ])
        .await;
    assert!(result.is_err(), "{result:?}");
    assert_eq!(
        fixture.remote_value(&lane("hosted-r1", "l1")),
        Some(lane_version)
    );
    assert_eq!(fixture.remote_value(&task("t1")), Some(t1));
    assert_ne!(
        body(&store, &task("t1")).await.as_deref(),
        Some("taken over")
    );
    assert!(
        body(&store, &lane("hosted-r1", "l1")).await.is_some(),
        "the store still sees the lane"
    );
}

#[gpui::test]
async fn a_hosted_cede_racing_the_owners_release_has_one_winner(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    let (lane_version, t1, _) = held(&fixture, "hosted-r1");
    let owner = fixture.store(cx, "hosted-r1", 1);
    let ceder = fixture.store(cx, "engine-a", 1);

    let (released, ceded) = futures::join!(
        owner.swap(vec![
            delete(lane("hosted-r1", "l1"), &lane_version),
            replace(task("t1"), &t1, "released"),
        ]),
        ceder.cede(vec![
            delete(lane("hosted-r1", "l1"), &lane_version),
            replace(task("t1"), &t1, "taken over"),
        ]),
    );
    let winner = match (&released, &ceded) {
        (Ok(_), Err(error)) => {
            assert_eq!(*error, StateError::Contention { attempts: 1 });
            "released"
        }
        (Err(error), Ok(_)) => {
            assert_eq!(*error, StateError::Contention { attempts: 1 });
            "taken over"
        }
        other => panic!("exactly one write must win: {other:?}"),
    };
    assert_eq!(fixture.remote_value(&lane("hosted-r1", "l1")), None);
    assert_eq!(body(&ceder, &task("t1")).await.as_deref(), Some(winner));
}

#[gpui::test]
async fn a_work_ahead_lane_is_ceded_only_with_a_rewrite_of_its_work_ahead_record(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    let lane_version = fixture.put(
        &lane("hosted-r1", "l1"),
        RecordFile::new(1, "task = \"c1\"\nwork_ahead = true\n"),
    );
    let ahead = RecordKey::WorkAhead("c1".to_string());
    let record = fixture.put(&ahead, RecordFile::new(1, "held by l1"));
    // The top-level task's own record, and a task record named like the leaf.
    let top = fixture.put(&task("t1"), RecordFile::new(1, "owned elsewhere"));
    let leaf_task = fixture.put(&task("c1"), RecordFile::new(1, "a task record"));
    let store = fixture.store(cx, "engine-a", 1);

    let refused = [
        // The lane alone.
        vec![delete(lane("hosted-r1", "l1"), &lane_version)],
        // A rewrite of the task record the lane's leaf names, not of its work-ahead record.
        vec![
            delete(lane("hosted-r1", "l1"), &lane_version),
            replace(task("c1"), &leaf_task, "released"),
        ],
        // A rewrite of the top-level task's record.
        vec![
            delete(lane("hosted-r1", "l1"), &lane_version),
            replace(task("t1"), &top, "released"),
        ],
    ];
    for writes in refused {
        let error = store.cede(writes.clone()).await.unwrap_err();
        assert!(
            matches!(error, StateError::Denied(_)),
            "{writes:?}: {error:?}"
        );
        assert_eq!(
            fixture.remote_value(&lane("hosted-r1", "l1")),
            Some(lane_version.clone())
        );
        assert_eq!(fixture.remote_value(&ahead), Some(record.clone()));
        assert_eq!(fixture.remote_value(&task("t1")), Some(top.clone()));
        assert_eq!(fixture.remote_value(&task("c1")), Some(leaf_task.clone()));
    }

    store
        .cede(vec![
            delete(lane("hosted-r1", "l1"), &lane_version),
            replace(ahead.clone(), &record, "released"),
        ])
        .await
        .unwrap();
    assert_eq!(fixture.remote_value(&lane("hosted-r1", "l1")), None);
    assert_eq!(body(&store, &ahead).await.as_deref(), Some("released"));
    assert_eq!(fixture.remote_value(&task("t1")), Some(top));
}

/// The time the reading stores' fixed clock says.
const READ_AT: UnixSeconds = 5_000;

impl Fixture {
    /// Sets `engine`'s ledger on the remote to a first-parent chain of `entries` (oldest first),
    /// each committed at its own pinned time, written under `handoff`.
    fn put_ledger(&self, engine: &str, handoff: u64, entries: &[(&str, i64)]) {
        let unused_index = self.seed.join("bongos-authority-unused.index");
        let mut parent: Option<String> = None;
        for (entry, time) in entries {
            let record = block_on(write_record_commit(
                &self.git,
                &self.seed,
                &Identity::default(),
                &RecordFile::new(handoff, *entry),
                &[],
                "seed entry",
            ))
            .unwrap();
            let tree = block_on(
                self.git
                    .run(&self.seed, &["rev-parse", &format!("{record}^{{tree}}")]),
            )
            .unwrap();
            let mut object = format!("tree {tree}\n");
            if let Some(parent) = &parent {
                object.push_str(&format!("parent {parent}\n"));
            }
            object.push_str(&format!(
                "author seed <seed@example.com> {time} +0000\n\
                 committer seed <seed@example.com> {time} +0000\n\nledger entry\n"
            ));
            let commit = block_on(self.git.run_on_index(
                &self.seed,
                &unused_index,
                &["hash-object", "-t", "commit", "-w", "--stdin"],
                Some(object.into_bytes()),
            ))
            .unwrap();
            parent = Some(String::from_utf8_lossy(&commit).trim().to_string());
        }
        let key = RecordKey::Ledger(EngineId::new(engine).unwrap());
        let swap = RefSwap {
            reference: key.ref_name(),
            new: parent,
            expected: self.remote_value(&key),
        };
        block_on(
            self.git
                .push_cas(&self.seed, &self.url(), &[swap], pending()),
        )
        .unwrap();
    }

    fn reader(&self, cx: &TestAppContext, handoff: u64) -> RemoteStore {
        self.store(cx, "reader", handoff)
            .with_clock(Arc::new(FakeClock::starting_at(
                Timestamp::from_unix_seconds(READ_AT as i64),
            )))
    }
}

fn engine(name: &str) -> EngineId {
    EngineId::new(name).unwrap()
}

fn lines(entries: &[&str]) -> Vec<String> {
    entries.iter().map(|entry| entry.to_string()).collect()
}

#[gpui::test]
async fn read_ledgers_reads_every_engines_ledger_in_one_call(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    fixture.put_ledger("hosted-b", 1, &[("b1", 150), ("b2", 250)]);
    fixture.put_ledger("hosted-a", 1, &[("a1", 100), ("a2", 200), ("a3", 300)]);
    let store = fixture.reader(cx, 1);

    let read = store.read_ledgers(0).await.unwrap();
    assert_eq!(
        read.engines,
        vec![
            (engine("hosted-a"), lines(&["a1", "a2", "a3"])),
            (engine("hosted-b"), lines(&["b1", "b2"])),
        ]
    );
    assert_eq!(read.at, Some(READ_AT));
    assert_eq!(read.newest_commit, Some(300));
    // Through the trait the same read answers.
    let shared: Arc<dyn SharedState> = Arc::new(store.clone());
    assert_eq!(shared.read_ledgers(0).await.unwrap(), read);
}

#[gpui::test]
async fn read_ledgers_stops_at_the_first_commit_older_than_since(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    // `a2` is newer than `since`, but the walk stops at `a3`, the first older one.
    fixture.put_ledger(
        "hosted-a",
        1,
        &[
            ("a1", 100),
            ("a2", 300),
            ("a3", 150),
            ("a4", 400),
            ("a5", 500),
        ],
    );
    // A ledger whose newest entry is older than `since` reads no entries.
    fixture.put_ledger("hosted-b", 1, &[("b1", 120), ("b2", 180)]);
    let store = fixture.reader(cx, 1);

    let read = store.read_ledgers(200).await.unwrap();
    assert_eq!(
        read.engines,
        vec![
            (engine("hosted-a"), lines(&["a4", "a5"])),
            (engine("hosted-b"), Vec::new()),
        ]
    );
    assert_eq!(read.newest_commit, Some(500));
    // An entry exactly at `since` is read.
    let read = store.read_ledgers(400).await.unwrap();
    assert_eq!(read.engines[0], (engine("hosted-a"), lines(&["a4", "a5"])));
}

#[gpui::test]
async fn read_ledgers_leaves_out_entries_of_another_handoff(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(2);
    fixture.put_ledger("hosted-a", 1, &[("old", 100)]);
    let store = fixture.reader(cx, 2);
    let read = store.read_ledgers(0).await.unwrap();
    assert_eq!(read.engines, vec![(engine("hosted-a"), Vec::new())]);
}

#[gpui::test]
async fn a_remote_without_ledgers_reads_empty_with_the_read_time(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put_meta(1);
    fixture.put(&task("t1"), RecordFile::new(1, "a task"));
    let store = fixture.reader(cx, 1);
    let remote_before = block_on(fixture.git.run(&fixture.remote, &["for-each-ref"])).unwrap();

    let read = store.read_ledgers(0).await.unwrap();
    assert!(read.engines.is_empty(), "{read:?}");
    assert_eq!(read.at, Some(READ_AT));
    assert_eq!(read.newest_commit, None);
    // Reading wrote nothing to the remote.
    assert_eq!(
        block_on(fixture.git.run(&fixture.remote, &["for-each-ref"])).unwrap(),
        remote_before
    );
}

#[gpui::test]
async fn read_ledgers_of_an_unreachable_remote_fails_and_writes_nothing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    let missing = fixture.root.path().join("no-such-remote.git");
    let store = fixture
        .store_at(cx, "reader", 1, missing.to_string_lossy().to_string())
        .with_clock(Arc::new(FakeClock::starting_at(
            Timestamp::from_unix_seconds(READ_AT as i64),
        )));
    let local = fixture.root.path().join("reader");
    let refs_before = block_on(fixture.git.run(&local, &["for-each-ref"])).unwrap();
    let objects_before = block_on(fixture.git.run(&local, &["count-objects"])).unwrap();

    let error = store.read_ledgers(0).await.unwrap_err();
    assert!(
        matches!(error, StateError::RemoteUnreachable(_)),
        "{error:?}"
    );
    assert_eq!(
        block_on(fixture.git.run(&local, &["for-each-ref"])).unwrap(),
        refs_before
    );
    assert_eq!(
        block_on(fixture.git.run(&local, &["count-objects"])).unwrap(),
        objects_before
    );
}

#[test]
fn fetches_into_one_repository_take_one_lock_and_other_repositories_their_own() {
    let root = TempDir::new().unwrap();
    let one = root.path().join("one");
    let other = root.path().join("other");
    let held = crate::store::fetch_lock(&one);
    let _fetching = held.try_lock().expect("nobody fetches yet");
    // A second fetch into the same repository waits for the one in flight.
    assert!(Arc::ptr_eq(&held, &crate::store::fetch_lock(&one)));
    assert!(crate::store::fetch_lock(&one).try_lock().is_none());
    // A fetch into another repository does not.
    assert!(crate::store::fetch_lock(&other).try_lock().is_some());
}
