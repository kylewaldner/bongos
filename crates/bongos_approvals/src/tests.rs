use std::path::{Path, PathBuf};

use bongos_confine::protected::{ProtectedKind, ProtectedLocation};
use bongos_project_repo::{Location, RepositoryLocations};
use tempfile::TempDir;

use crate::{approvals_dir, hidden_paths, hosts_dir, protected_after_read, protected_locations};

/// A temporary machine: a state directory (holding the record), a data directory and a runtime
/// directory, all below one fresh temporary directory.
struct Machine {
    root: TempDir,
}

impl Machine {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
        }
    }

    fn state(&self) -> PathBuf {
        self.root.path().join("state")
    }

    fn data(&self) -> PathBuf {
        self.root.path().join("data")
    }

    fn runtime(&self) -> PathBuf {
        self.root.path().join("runtime")
    }

    fn record(&self) -> RepositoryLocations {
        RepositoryLocations::load(self.state().join("project-repositories.toml")).unwrap()
    }

    fn location(&self, id: &str) -> Location {
        let folder = self.root.path().join("projects").join(id);
        Location {
            id: id.to_string(),
            repository: folder.join("repository"),
            working_copies: folder.join("working-copies"),
            state: folder.join("state"),
            files: folder.join("files"),
            folder,
            remote: None,
            converted_from: None,
        }
    }

    fn protected(&self, record: &RepositoryLocations) -> Vec<ProtectedLocation> {
        protected_locations(record.locations(), &self.state(), &self.data())
    }
}

fn at(path: &Path, kind: ProtectedKind) -> ProtectedLocation {
    ProtectedLocation {
        path: path.to_path_buf(),
        kind,
    }
}

#[test]
fn the_list_holds_each_recorded_projects_state_and_repository() {
    let machine = Machine::new();
    let mut record = machine.record();
    let first = machine.location("first");
    let second = machine.location("second");
    record.record(first.clone()).unwrap();
    record.record(second.clone()).unwrap();

    let list = machine.protected(&machine.record());

    assert_eq!(
        list,
        vec![
            at(&first.state, ProtectedKind::RunState),
            at(&first.repository, ProtectedKind::Master),
            at(&second.state, ProtectedKind::RunState),
            at(&second.repository, ProtectedKind::Master),
            at(&hosts_dir(&machine.state()), ProtectedKind::HostSocket),
            at(&approvals_dir(&machine.data()), ProtectedKind::Approvals),
        ]
    );
}

#[test]
fn recording_a_project_adds_its_locations_to_the_list() {
    let machine = Machine::new();
    let before = machine.protected(&machine.record());
    assert_eq!(
        before,
        vec![
            at(&hosts_dir(&machine.state()), ProtectedKind::HostSocket),
            at(&approvals_dir(&machine.data()), ProtectedKind::Approvals),
        ]
    );

    let added = machine.location("added");
    machine.record().record(added.clone()).unwrap();
    let after = machine.protected(&machine.record());

    assert!(after.contains(&at(&added.state, ProtectedKind::RunState)));
    assert!(after.contains(&at(&added.repository, ProtectedKind::Master)));
    assert_eq!(after.len(), before.len() + 2);
}

#[test]
fn forgetting_a_project_removes_its_locations_from_the_list() {
    let machine = Machine::new();
    let kept = machine.location("kept");
    let gone = machine.location("gone");
    let mut record = machine.record();
    record.record(kept.clone()).unwrap();
    record.record(gone.clone()).unwrap();

    machine.record().forget(&gone).unwrap();
    let list = machine.protected(&machine.record());

    assert!(
        list.iter()
            .all(|item| item.path != gone.state && item.path != gone.repository)
    );
    assert!(list.contains(&at(&kept.state, ProtectedKind::RunState)));
    assert!(list.contains(&at(&kept.repository, ProtectedKind::Master)));
}

#[test]
fn a_missing_runtime_directory_hides_only_the_hosts_directory() {
    let machine = Machine::new();

    let hidden = hidden_paths(&machine.state(), None, None);

    assert_eq!(hidden, vec![hosts_dir(&machine.state())]);
}

#[test]
fn every_listed_path_is_a_fixture_location() {
    let machine = Machine::new();
    let mut record = machine.record();
    record.record(machine.location("only")).unwrap();
    let bus = machine.runtime().join("dbus-socket");
    let address = format!("unix:path={},guid=0123", bus.display());

    let protected = machine.protected(&machine.record());
    let hidden = hidden_paths(&machine.state(), Some(&address), Some(&machine.runtime()));

    assert_eq!(
        hidden,
        vec![
            hosts_dir(&machine.state()),
            bus,
            machine.runtime().join("keyring"),
        ]
    );
    let paths = protected.iter().map(|item| &item.path).chain(hidden.iter());
    for path in paths {
        assert!(
            path.starts_with(machine.root.path()),
            "{} is outside the fixture",
            path.display()
        );
    }

    // An address of another form falls back to the runtime directory's bus.
    let fallback = hidden_paths(
        &machine.state(),
        Some("unix:abstract=/x"),
        Some(&machine.runtime()),
    );
    assert!(fallback.contains(&machine.runtime().join("bus")));
}

mod key_store {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};

    use bongos_approvals_model::{KeyLookup, Method, TrustedApprovers as _, key_id};
    use chrono::{DateTime, Duration, Utc};
    use futures::executor::block_on;
    use futures::future::BoxFuture;

    use crate::KEYS_LOCK;
    use crate::approvers::{FileApprovers, add_signed, approvers_path, enroll_root, retire_signed};
    use crate::keys::{
        ApprovalKeyStore, FakeKeyStore, KeyPair, KeyStoreError, file_store_compiled, load_or_create,
    };

    const APPROVER: &str = "ada@example.com";

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_000_000_000, 0).unwrap()
    }

    /// A fake store whose first two loads wait for each other, so both creators have found no
    /// key before either takes the lock.
    struct GatedStore {
        inner: FakeKeyStore,
        loads: AtomicUsize,
        gate: Barrier,
    }

    impl ApprovalKeyStore for GatedStore {
        fn load(
            &self,
            approver: &str,
        ) -> BoxFuture<'static, Result<Option<KeyPair>, KeyStoreError>> {
            let load = self.inner.load(approver);
            if self.loads.fetch_add(1, Ordering::SeqCst) < 2 {
                self.gate.wait();
            }
            load
        }

        fn create(&self, approver: &str) -> BoxFuture<'static, Result<KeyPair, KeyStoreError>> {
            self.inner.create(approver)
        }

        fn method(&self) -> Method {
            self.inner.method()
        }
    }

    #[test]
    fn first_use_creates_one_key_and_no_trusted_entry() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("approvals");
        let store = FakeKeyStore::new();

        let key = block_on(load_or_create(&store, &dir, APPROVER)).unwrap();

        assert_eq!(store.created(), 1);
        assert_eq!(store.len(), 1);
        assert_eq!(key.key_id(), key_id(key.public_key()));
        assert!(!approvers_path(&dir).exists());
        let approvers = FileApprovers::load(&dir).unwrap();
        assert!(approvers.entries().is_empty());
        assert_eq!(approvers.lookup(key.key_id(), now()), KeyLookup::Unknown);
    }

    #[test]
    fn a_second_load_reuses_the_same_key() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("approvals");
        let store = FakeKeyStore::new();

        let first = block_on(load_or_create(&store, &dir, APPROVER)).unwrap();
        let second = block_on(load_or_create(&store, &dir, APPROVER)).unwrap();

        assert_eq!(first, second);
        assert_eq!(store.created(), 1);
    }

    #[test]
    fn two_concurrent_creators_make_exactly_one_key() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("approvals");
        let store = Arc::new(GatedStore {
            inner: FakeKeyStore::new(),
            loads: AtomicUsize::new(0),
            gate: Barrier::new(2),
        });

        let creators: Vec<_> = (0..2)
            .map(|_| {
                let store = store.clone();
                let dir = dir.clone();
                std::thread::spawn(move || block_on(load_or_create(&store, &dir, APPROVER)))
            })
            .collect();
        let keys: Vec<KeyPair> = creators
            .into_iter()
            .map(|creator| creator.join().unwrap().unwrap())
            .collect();

        assert_eq!(store.inner.created(), 1);
        assert_eq!(store.inner.len(), 1);
        assert_eq!(keys[0], keys[1]);
        assert!(dir.join(KEYS_LOCK).exists());
    }

    #[test]
    fn an_unavailable_store_returns_unavailable_and_writes_nothing() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("approvals");
        let store = FakeKeyStore::new();
        store.set_unavailable(true);

        let result = block_on(load_or_create(&store, &dir, APPROVER));

        assert!(
            matches!(result, Err(KeyStoreError::Unavailable(_))),
            "{result:?}"
        );
        assert_eq!(store.created(), 0);
        assert!(store.is_empty());
        assert!(!dir.exists());
        store.set_unavailable(false);
        assert!(store.is_empty());
    }

    #[test]
    fn a_corrupt_approvers_file_is_renamed_aside() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("approvals");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(approvers_path(&dir), "[[key]]\napprover = ").unwrap();
        std::fs::write(dir.join("approvers.toml.corrupt-1"), "older").unwrap();

        let approvers = FileApprovers::load(&dir).unwrap();

        assert!(approvers.entries().is_empty());
        assert!(!approvers_path(&dir).exists());
        assert_eq!(
            std::fs::read_to_string(dir.join("approvers.toml.corrupt-1")).unwrap(),
            "older"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("approvers.toml.corrupt-2")).unwrap(),
            "[[key]]\napprover = "
        );
    }

    #[test]
    fn a_retired_key_stays_listed() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("approvals");
        let root_key = KeyPair::generate().unwrap();
        let key = KeyPair::generate().unwrap();
        let added_at = now() - Duration::days(2);
        enroll_root(&dir, &root_key, "root@example.com", added_at).unwrap();
        add_signed(&dir, &root_key, APPROVER, key.public_key(), added_at).unwrap();
        let before = FileApprovers::load(&dir).unwrap();
        assert_eq!(
            before.lookup(key.key_id(), now()),
            KeyLookup::Trusted {
                approver: APPROVER.into(),
                public_key: key.public_key().to_vec(),
            }
        );

        let retired_at = now() - Duration::hours(1);
        retire_signed(&dir, &root_key, key.key_id(), retired_at).unwrap();
        let after = FileApprovers::load(&dir).unwrap();

        assert_eq!(after.entries().len(), 3);
        assert_eq!(after.entries()[1].retired_at, None);
        assert_eq!(after.entries()[2].key_id, key.key_id());
        assert_eq!(after.entries()[2].retired_at, Some(retired_at));
        assert_eq!(
            after.lookup(key.key_id(), now()),
            KeyLookup::Retired {
                approver: APPROVER.into(),
                public_key: key.public_key().to_vec(),
                retired_at,
            }
        );
        assert_eq!(after.root_key_id().as_deref(), Some(root_key.key_id()));
        assert_ne!(after.fingerprint(), before.fingerprint());
    }

    #[test]
    fn the_file_store_is_compiled_only_in_debug_builds() {
        assert_eq!(file_store_compiled(), cfg!(debug_assertions));
        #[cfg(debug_assertions)]
        {
            assert!(file_store_compiled());
            let keys = tempfile::tempdir().unwrap();
            let store = crate::keys::FileKeyStore::new(keys.path());
            assert_eq!(store.method(), Method::TestStore);
        }
        #[cfg(not(debug_assertions))]
        assert!(!file_store_compiled());
    }
}

#[test]
fn an_unreadable_record_keeps_the_last_list() {
    let machine = Machine::new();
    let project = machine.location("project");
    machine.record().record(project).unwrap();
    let last = machine.protected(&machine.record());

    let list = protected_after_read::<&str>(
        Err("not a record"),
        &last,
        &machine.state(),
        &machine.data(),
    );

    assert_eq!(list, last);
}

#[gpui::test]
fn a_leftover_enforce_setting_is_ignored_with_a_warning(cx: &mut gpui::TestAppContext) {
    use gpui::BorrowAppContext as _;
    use settings::{ParseStatus, SettingsStore};

    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        let mut warned = false;
        crate::check_removed_enforce(cx, &mut warned);
        assert!(!warned, "nothing is set yet");

        for leftover in [false, true] {
            let json = format!(r#"{{ "approval_integrity": {{ "enforce": {leftover} }} }}"#);
            let result = cx
                .update_global::<SettingsStore, _>(|store, cx| store.set_user_settings(&json, cx));
            // The file loads: the leftover is no error.
            assert!(
                matches!(result.parse_status, ParseStatus::Success),
                "{:?}",
                result.parse_status
            );
            let user = cx.global::<SettingsStore>().raw_user_settings().unwrap();
            assert!(crate::sets_removed_enforce(&user.content));
            assert!(crate::warn_about_ignored_enforce(&user.content));
            let mut warned = false;
            crate::check_removed_enforce(cx, &mut warned);
            assert!(warned);
        }

        let result =
            cx.update_global::<SettingsStore, _>(|store, cx| store.set_user_settings("{}", cx));
        assert!(matches!(result.parse_status, ParseStatus::Success));
        let user = cx.global::<SettingsStore>().raw_user_settings().unwrap();
        assert!(!crate::warn_about_ignored_enforce(&user.content));
    });
}

#[cfg(unix)]
#[test]
fn rewriting_a_world_readable_file_leaves_it_private() {
    use std::os::unix::fs::PermissionsExt as _;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("approvers.toml");
    std::fs::write(&path, b"old").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

    crate::write_atomically(&path, b"new").unwrap();

    assert_eq!(std::fs::read(&path).unwrap(), b"new");
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}
