use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use bongos_project_repo::{
    Fresh, LedgerAppend, Location, RecordWrite, RetryWaiter, SharedState, StateApplyHooks,
    StateError, StateExporter as _, StateStore, StateWriter, Swapped, Versioned,
};
use bongos_project_repo_model::authority::{RecordKey, RetryPolicy};
use bongos_work_model::groups::{
    self, GroupJob, GroupRecord, GroupRefusal, GroupRunId, Phase, PhaseEnd,
};
use gpui::Task;
use tempfile::TempDir;

use super::{GroupStore, GroupsExporter, group_record_key};

const GROUP: &str = "01890a5d-0000-7000-8000-000000000001";

fn run(id: &str) -> GroupRunId {
    GroupRunId(id.to_string())
}

fn writer(root: &TempDir) -> Arc<StateWriter> {
    let folder = root.path().join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let location = Location {
        id: "project-1".to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    };
    Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap())
}

type Hook = Box<dyn FnOnce() + Send>;

/// A remote shared state kept in memory: a swap applies only when every record still has the
/// version its write names.
#[derive(Default)]
struct FakeRemote {
    records: Mutex<HashMap<RecordKey, Versioned>>,
    next_version: Mutex<u64>,
    /// Every swap fails as if the remote could not be reached (reads still answer).
    swaps_unreachable: Mutex<bool>,
    /// Runs as the next swap arrives, before it is checked: another engine's write that lands
    /// between this engine's read and its swap.
    before_next_swap: Mutex<Option<Hook>>,
    /// Every key read or written, in order.
    touched: Mutex<Vec<RecordKey>>,
    lost_swaps: Mutex<u32>,
}

impl FakeRemote {
    fn put(&self, key: RecordKey, body: &str) {
        let mut next = self.next_version.lock().unwrap();
        *next += 1;
        self.records.lock().unwrap().insert(
            key,
            Versioned {
                version: format!("v{next}"),
                body: body.to_string(),
            },
        );
    }

    fn get(&self, key: &RecordKey) -> Option<Versioned> {
        self.records.lock().unwrap().get(key).cloned()
    }

    fn apply(&self, writes: &[RecordWrite]) -> Result<Swapped, StateError> {
        let mut records = self.records.lock().unwrap();
        let matches = writes.iter().all(|write| {
            records.get(&write.key).map(|record| record.version.clone()) == write.expected
        });
        if !matches {
            *self.lost_swaps.lock().unwrap() += 1;
            return Err(StateError::Contention { attempts: 1 });
        }
        let mut versions = Vec::new();
        for write in writes {
            match &write.body {
                Some(body) => {
                    let mut next = self.next_version.lock().unwrap();
                    *next += 1;
                    let version = format!("v{next}");
                    records.insert(
                        write.key.clone(),
                        Versioned {
                            version: version.clone(),
                            body: body.clone(),
                        },
                    );
                    versions.push((write.key.clone(), Some(version)));
                }
                None => {
                    records.remove(&write.key);
                    versions.push((write.key.clone(), None));
                }
            }
        }
        Ok(Swapped { versions })
    }
}

impl SharedState for FakeRemote {
    fn read_fresh(&self, keys: &[RecordKey]) -> Task<Result<Fresh>> {
        self.touched.lock().unwrap().extend(keys.iter().cloned());
        let records = self.records.lock().unwrap();
        Task::ready(Ok(Fresh {
            records: keys
                .iter()
                .filter_map(|key| records.get(key).map(|record| (key.clone(), record.clone())))
                .collect(),
        }))
    }

    fn swap(&self, writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>> {
        self.touched
            .lock()
            .unwrap()
            .extend(writes.iter().map(|write| write.key.clone()));
        let hook = self.before_next_swap.lock().unwrap().take();
        if let Some(hook) = hook {
            hook();
        }
        if *self.swaps_unreachable.lock().unwrap() {
            return Task::ready(Err(StateError::RemoteUnreachable(
                "the remote did not answer".to_string(),
            )));
        }
        Task::ready(self.apply(&writes))
    }

    fn append(&self, _append: LedgerAppend) -> Task<Result<(), StateError>> {
        Task::ready(Ok(()))
    }
}

/// Never sleeps.
struct InstantWaiter;

impl RetryWaiter for InstantWaiter {
    fn jitter(&self) -> f64 {
        0.0
    }

    fn wait(&self, _delay: Duration) -> Task<()> {
        Task::ready(())
    }
}

fn remote_store(remote: &Arc<FakeRemote>) -> GroupStore {
    GroupStore::remote(
        remote.clone(),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
    )
}

#[test]
fn first_use_reads_every_phase_not_run() {
    let root = TempDir::new().unwrap();
    let local = GroupStore::local(writer(&root));
    let remote = Arc::new(FakeRemote::default());
    let shared = remote_store(&remote);
    smol::block_on(async {
        assert_eq!(local.read(GROUP).await.unwrap(), GroupRecord::default());
        assert_eq!(shared.read(GROUP).await.unwrap(), GroupRecord::default());
    });
    assert!(remote.records.lock().unwrap().is_empty());
}

#[test]
fn local_transitions_are_written_and_refusals_change_nothing() {
    let root = TempDir::new().unwrap();
    let store = GroupStore::local(writer(&root));
    smol::block_on(async {
        let started = store
            .apply(GROUP, |record| groups::design_started(record, run("r1")))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(started.design, Phase::Running { run: run("r1") });
        assert_eq!(store.read(GROUP).await.unwrap(), started);
        let refused = store
            .apply(GROUP, |record| groups::design_started(record, run("r2")))
            .await
            .unwrap();
        assert_eq!(
            refused,
            Err(GroupRefusal::AlreadyRunning {
                job: GroupJob::Design,
                run: run("r1")
            })
        );
        assert_eq!(store.read(GROUP).await.unwrap(), started);
        store
            .apply(GROUP, |record| {
                groups::design_ended(record, &run("r1"), PhaseEnd::Done { created: 4 })
            })
            .await
            .unwrap()
            .unwrap();
        store
            .apply(GROUP, |record| groups::finish_started(record, run("f1")))
            .await
            .unwrap()
            .unwrap();
        store
            .apply(GROUP, |record| {
                groups::finish_ended(record, &run("f1"), PhaseEnd::Done { created: 0 })
            })
            .await
            .unwrap()
            .unwrap();
        let again = store
            .apply(GROUP, |record| groups::finish_started(record, run("f2")))
            .await
            .unwrap();
        assert_eq!(
            again,
            Err(GroupRefusal::AlreadyDone {
                job: GroupJob::Finish
            })
        );
        let record = store.read(GROUP).await.unwrap();
        assert_eq!(record.design, Phase::Done { created: 4 });
        assert_eq!(record.finish, Phase::Done { created: 0 });
    });
}

#[test]
fn read_in_and_put_in_work_on_the_callers_transaction() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let record = GroupRecord {
        finish_requested: true,
        ..GroupRecord::default()
    };
    writer
        .transact(|tx| {
            assert_eq!(GroupStore::read_in(tx, GROUP)?, GroupRecord::default());
            GroupStore::put_in(tx, GROUP, &record)?;
            assert_eq!(GroupStore::read_in(tx, GROUP)?, record);
            Ok(())
        })
        .unwrap();
    let store = GroupStore::local(writer);
    assert_eq!(smol::block_on(store.read(GROUP)).unwrap(), record);
}

#[test]
fn export_and_import_round_trip() {
    let source = TempDir::new().unwrap();
    let source = writer(&source);
    let first = GroupRecord {
        design: Phase::Done { created: 2 },
        finish: Phase::Failed {
            reason: "conflict".to_string(),
            fix: Some("fix-7".to_string()),
        },
        last_update_at: Some("2026-11-08T10:00:00Z".parse().unwrap()),
        ..GroupRecord::default()
    };
    let second = GroupRecord {
        design: Phase::Running { run: run("r9") },
        ..GroupRecord::default()
    };
    source
        .transact(|tx| {
            GroupStore::put_in(tx, "group-a", &first)?;
            GroupStore::put_in(tx, "group-b", &second)
        })
        .unwrap();
    let files = source.read(|read| GroupsExporter.export(read)).unwrap();
    assert_eq!(files.len(), 2);
    let target = TempDir::new().unwrap();
    let target = writer(&target);
    target
        .transact(|tx| {
            GroupStore::put_in(tx, "stale", &second)?;
            GroupsExporter.import(tx, &files)
        })
        .unwrap();
    target
        .transact(|tx| {
            assert_eq!(GroupStore::read_in(tx, "group-a")?, first);
            assert_eq!(GroupStore::read_in(tx, "group-b")?, second);
            assert_eq!(GroupStore::read_in(tx, "stale")?, GroupRecord::default());
            Ok(())
        })
        .unwrap();
    let again = target.read(|read| GroupsExporter.export(read)).unwrap();
    assert_eq!(again, files);
}

#[test]
fn a_lost_swap_decides_again_on_the_fresh_record() {
    let remote = Arc::new(FakeRemote::default());
    let ours = remote_store(&remote);
    let theirs = remote.clone();
    *remote.before_next_swap.lock().unwrap() = Some(Box::new(move || {
        let other = remote_store(&theirs);
        let admitted = smol::block_on(other.apply(GROUP, |record| {
            groups::design_started(record, run("theirs"))
        }))
        .unwrap();
        assert!(admitted.is_ok(), "{admitted:?}");
    }));
    let mut decisions = 0;
    let answer = smol::block_on(ours.apply(GROUP, |record| {
        decisions += 1;
        groups::design_started(record, run("ours"))
    }))
    .unwrap();
    assert_eq!(
        answer,
        Err(GroupRefusal::AlreadyRunning {
            job: GroupJob::Design,
            run: run("theirs")
        })
    );
    assert_eq!(decisions, 2);
    assert_eq!(*remote.lost_swaps.lock().unwrap(), 1);
    assert_eq!(
        smol::block_on(ours.read(GROUP)).unwrap().design,
        Phase::Running { run: run("theirs") }
    );
}

#[test]
fn an_unreachable_remote_writes_nothing() {
    let remote = Arc::new(FakeRemote::default());
    let store = remote_store(&remote);
    *remote.swaps_unreachable.lock().unwrap() = true;
    let error =
        smol::block_on(store.apply(GROUP, |record| groups::design_started(record, run("r1"))))
            .unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<StateError>(),
            Some(StateError::RemoteUnreachable(_))
        ),
        "{error:#}"
    );
    assert!(remote.records.lock().unwrap().is_empty());
    *remote.swaps_unreachable.lock().unwrap() = false;
    assert_eq!(
        smol::block_on(store.read(GROUP)).unwrap(),
        GroupRecord::default()
    );
}

#[test]
fn the_group_record_and_the_task_record_never_touch() {
    let remote = Arc::new(FakeRemote::default());
    let store = remote_store(&remote);
    let task = RecordKey::Task(GROUP.to_string());
    let group = group_record_key(GROUP).unwrap();
    remote.put(task.clone(), "state = \"started\"\nengine = \"e1\"\n");
    let task_before = remote.get(&task).unwrap();
    smol::block_on(async {
        store
            .apply(GROUP, |record| groups::design_started(record, run("r1")))
            .await
            .unwrap()
            .unwrap();
        store
            .apply(GROUP, |record| {
                groups::design_ended(
                    record,
                    &run("r1"),
                    PhaseEnd::Failed {
                        reason: "no plan".to_string(),
                    },
                )
            })
            .await
            .unwrap()
            .unwrap();
        store
            .apply(GROUP, |record| {
                groups::failed_held(record, GroupJob::Design, "fix-1")
            })
            .await
            .unwrap()
            .unwrap();
    });
    assert_eq!(remote.get(&task), Some(task_before));
    assert!(
        remote
            .touched
            .lock()
            .unwrap()
            .iter()
            .all(|key| *key == group),
        "the store touched another record"
    );

    // Against the fake remote, writes to the task record leave the group record alone (the fake
    // keeps one body per key); the handoff's own handling of group records is tested in the
    // authority crate.
    let group_before = remote.get(&group).unwrap();
    remote.put(task.clone(), "state = \"started\"\nengine = \"e2\"\n");
    remote.put(task, "state = \"open\"\n");
    assert_eq!(remote.get(&group), Some(group_before));
    let record = smol::block_on(store.read(GROUP)).unwrap();
    assert_eq!(
        record.design,
        Phase::Failed {
            reason: "no plan".to_string(),
            fix: Some("fix-1".to_string())
        }
    );
}
