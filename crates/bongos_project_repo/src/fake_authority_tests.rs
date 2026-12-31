use std::sync::Arc;
use std::time::Duration;

use bongos_project_repo_model::authority::{
    AuthorityRecord, EngineId, Provenance, RecordKey, RetryPolicy,
};
use futures::executor::block_on;
use gpui::Task;
use parking_lot::Mutex;

use crate::test_support::{FakeAuthority, FakeState};
use crate::{
    AuthoritySystem, BackupMode, EngineEnvironment, FetchedMain, Fresh, LandingRoute, LedgerAppend,
    LocalAuthority, REMOTE_REFS_BACKUP_OFF, RecordWrite, RemoteLanding, RemoteLock, RemoteMain,
    SharedState, SharedWrites, StateError, Swapped,
};

fn local() -> LocalAuthority {
    LocalAuthority::new(EngineId::new("laptop").unwrap(), AuthorityRecord::default())
}

/// A remote main that records the commits pushed to it and refuses everything else.
#[derive(Default)]
struct RecordingRemote {
    pushed: Mutex<Vec<String>>,
}

impl RemoteLanding for RecordingRemote {
    fn lock(&self, _main: &RemoteMain, _limit: Duration) -> Task<Result<RemoteLock, StateError>> {
        Task::ready(Err(StateError::Denied("no lock in a test".to_string())))
    }

    fn fetch(&self, _main: &RemoteMain) -> Task<Result<FetchedMain, StateError>> {
        Task::ready(Err(StateError::Denied("no fetch in a test".to_string())))
    }

    fn push(
        &self,
        _main: &RemoteMain,
        commit: &str,
        _expected: Option<&str>,
    ) -> Task<Result<(), StateError>> {
        self.pushed.lock().push(commit.to_string());
        Task::ready(Ok(()))
    }

    fn retry(&self) -> RetryPolicy {
        RetryPolicy::default()
    }

    fn pause(&self, _retries: u32) -> Task<()> {
        Task::ready(())
    }
}

#[test]
fn an_unconfigured_fake_authority_is_the_local_one() {
    let fake = FakeAuthority::new(local());
    let local = local();

    assert_eq!(fake.engine_id(), local.engine_id());
    assert_eq!(fake.record(), local.record());
    assert_eq!(AuthoritySystem::sentence(&fake), local.sentence());
    assert_eq!(
        AuthoritySystem::provenance(&fake, "tasks"),
        local.provenance("tasks")
    );
    assert_eq!(
        AuthoritySystem::approvals_here(&fake),
        local.approvals_here()
    );
    assert!(matches!(
        AuthoritySystem::shared(&fake),
        SharedWrites::InTransaction
    ));
    assert!(matches!(fake.landing(), LandingRoute::LocalQueue));
    assert_eq!(fake.backup(), BackupMode::Snapshots);
    assert_eq!(fake.remote_unreachable(), None);
    assert!(fake.locks().is_none());
    assert!(fake.restore_from_remote().is_none());
    assert_eq!(fake.restores(), 0);
    let env = EngineEnvironment::default();
    assert_eq!(
        block_on(fake.readiness(&env)).len(),
        block_on(local.readiness(&env)).len()
    );
    let report = block_on(fake.refresh()).unwrap();
    assert!(report.changed.is_empty());
    assert_eq!(report.at, None);
    block_on(fake.settled());
}

#[test]
fn remote_main_lands_on_the_remote() {
    let remote = Arc::new(RecordingRemote::default());
    let fake = FakeAuthority::new(local()).remote_main(remote.clone());

    let landing = fake.landing();
    let main = landing.remote_main().expect("main lives on the remote");
    let LandingRoute::Remote(route) = landing else {
        panic!("the landing route is the remote");
    };
    block_on(route.push(&main, "abc123", None)).unwrap();

    assert_eq!(*remote.pushed.lock(), ["abc123"]);
}

#[test]
fn shared_writes_go_to_the_given_state() {
    let state = Arc::new(FakeState::losing(0));
    let fake = FakeAuthority::new(local()).shared(state.clone());

    let SharedWrites::Remote(written) = AuthoritySystem::shared(&fake) else {
        panic!("shared state is written on the remote");
    };
    let fresh = block_on(written.read_fresh(&[])).unwrap();

    assert!(fresh.records.is_empty());
    assert_eq!(*state.reads.lock(), 1);
}

#[test]
fn shared_writes_go_to_any_shared_state() {
    struct Appends(Mutex<usize>);
    impl SharedState for Appends {
        fn read_fresh(&self, _keys: &[RecordKey]) -> Task<anyhow::Result<Fresh>> {
            Task::ready(Ok(Fresh::default()))
        }

        fn swap(&self, _writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>> {
            Task::ready(Ok(Swapped::default()))
        }

        fn append(&self, _append: LedgerAppend) -> Task<Result<(), StateError>> {
            *self.0.lock() += 1;
            Task::ready(Ok(()))
        }
    }
    let state = Arc::new(Appends(Mutex::new(0)));
    let fake = FakeAuthority::new(local()).shared(state.clone());

    let SharedWrites::Remote(written) = AuthoritySystem::shared(&fake) else {
        panic!("shared state is written on the remote");
    };
    block_on(written.append(LedgerAppend {
        engine: EngineId::new("laptop").unwrap(),
        entries: vec!["row".to_string()],
    }))
    .unwrap();

    assert_eq!(*state.0.lock(), 1);
}

#[test]
fn the_knobs_override_what_the_local_system_says() {
    let fake = FakeAuthority::new(local())
        .approvals_here(false)
        .provenance(Provenance::Cache { at: None })
        .sentence("said in a test");

    assert!(!AuthoritySystem::approvals_here(&fake));
    assert_eq!(
        AuthoritySystem::provenance(&fake, "tasks"),
        Provenance::Cache { at: None }
    );
    assert_eq!(
        AuthoritySystem::provenance(&fake, "checks"),
        Provenance::Cache { at: None }
    );
    assert_eq!(AuthoritySystem::sentence(&fake), "said in a test");
}

#[test]
fn down_says_when_the_last_fetch_worked() {
    assert_eq!(
        FakeAuthority::new(local()).down(None).remote_unreachable(),
        Some(None)
    );
    assert_eq!(
        FakeAuthority::new(local())
            .down(Some(7))
            .remote_unreachable(),
        Some(Some(7))
    );
}

#[test]
fn backups_off_says_why() {
    let fake = FakeAuthority::new(local()).backups(false);

    assert_eq!(
        fake.backup(),
        BackupMode::Off {
            sentence: REMOTE_REFS_BACKUP_OFF.to_string()
        }
    );
    assert!(fake.restore_from_remote().is_none());
}

#[test]
fn restore_imports_one_record_and_counts_each_restore() {
    let fake = FakeAuthority::new(local()).restore_imports();
    assert_eq!(fake.restores(), 0);

    let first = block_on(
        fake.restore_from_remote()
            .expect("a restore from the remote"),
    );
    let second = block_on(
        fake.restore_from_remote()
            .expect("a restore from the remote"),
    );

    assert_eq!(fake.restores(), 2);
    for restored in [first, second] {
        let crate::RemoteRestore::Imported(report) = restored.unwrap() else {
            panic!("the restore imports");
        };
        assert_eq!(
            report.changed,
            [bongos_project_repo_model::authority::RecordKey::Task(
                "l1".to_string()
            )]
        );
        assert_eq!(report.at, Some(1_000));
    }
}

#[test]
fn call_log_records_refresh_then_settled_in_order() {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let fake = FakeAuthority::new(local()).call_log(log.clone());
    assert!(log.lock().unwrap().is_empty());

    block_on(fake.refresh()).unwrap();
    block_on(fake.settled());
    block_on(fake.settled());
    block_on(fake.refresh()).unwrap();

    assert_eq!(
        *log.lock().unwrap(),
        ["refresh", "settled", "settled", "refresh"]
    );
}

#[test]
fn refresh_fails_makes_refresh_fail_and_is_still_logged() {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let fake = FakeAuthority::new(local())
        .call_log(log.clone())
        .refresh_fails(true);

    let error = block_on(fake.refresh()).unwrap_err();

    assert_eq!(error.to_string(), "the remote is unreachable");
    assert_eq!(*log.lock().unwrap(), ["refresh"]);
}

#[test]
fn a_fresh_read_under_a_remote_authority_is_remote_whatever_the_cache_holds() {
    let never_fetched = FakeAuthority::new(local())
        .shared(Arc::new(FakeState::losing(0)))
        .provenance(Provenance::Cache { at: None });
    assert_eq!(
        crate::fresh_read_provenance(Some(&never_fetched), "hosted", 500),
        Provenance::Remote { at: 500 }
    );
}

#[test]
fn a_fresh_read_with_no_system_is_live_and_under_local_authority_is_the_systems_word() {
    assert_eq!(
        crate::fresh_read_provenance(None, "hosted", 500),
        Provenance::Live
    );
    let local_fake = FakeAuthority::new(local()).provenance(Provenance::Cache { at: Some(7) });
    assert_eq!(
        crate::fresh_read_provenance(Some(&local_fake), "hosted", 500),
        Provenance::Cache { at: Some(7) }
    );
}
