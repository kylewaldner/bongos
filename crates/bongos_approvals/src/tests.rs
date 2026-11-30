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

    let hidden = hidden_paths(&machine.state(), None, None, true);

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
    let hidden = hidden_paths(
        &machine.state(),
        Some(&address),
        Some(&machine.runtime()),
        true,
    );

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
        true,
    );
    assert!(fallback.contains(&machine.runtime().join("bus")));
}

#[test]
fn with_enforce_off_nothing_is_hidden_and_locations_are_still_protected() {
    let machine = Machine::new();
    let project = machine.location("project");
    machine.record().record(project.clone()).unwrap();

    let hidden = hidden_paths(&machine.state(), None, Some(&machine.runtime()), false);
    let protected = machine.protected(&machine.record());

    assert!(hidden.is_empty());
    assert!(protected.contains(&at(&project.state, ProtectedKind::RunState)));
    assert!(protected.contains(&at(&project.repository, ProtectedKind::Master)));
    assert!(protected.contains(&at(&hosts_dir(&machine.state()), ProtectedKind::HostSocket)));
    assert!(protected.contains(&at(
        &approvals_dir(&machine.data()),
        ProtectedKind::Approvals
    )));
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
