use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use chrono::{TimeZone as _, Utc};

use crate::profiles::{
    DirMaster, MasterProfile, MasterProfiles, ProjectProfiles, missing_on_master,
};
use crate::store::{POINTER_FILE, STORE_DIR, Store};

/// Master's profiles by (project, slug), counting the questions asked.
#[derive(Default)]
struct FakeMaster {
    profiles: Mutex<BTreeMap<(String, String), MasterProfile>>,
    asked: Mutex<u32>,
}

impl FakeMaster {
    fn with(project: &str, slug: &str, name: &str) -> Arc<Self> {
        let master = Self::default();
        master.profiles.lock().unwrap().insert(
            (project.to_string(), slug.to_string()),
            MasterProfile {
                name: name.to_string(),
                commit: "c0ffee".to_string(),
            },
        );
        Arc::new(master)
    }
}

impl MasterProfiles for FakeMaster {
    fn profile(&self, project: &str, slug: &str) -> Option<MasterProfile> {
        *self.asked.lock().unwrap() += 1;
        self.profiles
            .lock()
            .unwrap()
            .get(&(project.to_string(), slug.to_string()))
            .cloned()
    }
}

fn set_at() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2030, 1, 2, 3, 4, 5).unwrap()
}

fn profiles_in(root: &std::path::Path, enabled: bool) -> ProjectProfiles {
    ProjectProfiles::new(Store::new(root.join(STORE_DIR)), enabled)
}

#[test]
fn with_no_pointer_there_is_no_active_profile() {
    let temp = tempfile::tempdir().unwrap();
    let profiles = profiles_in(temp.path(), true);
    profiles.set_master(FakeMaster::with("p1", "desk", "Desk"));
    assert_eq!(profiles.active("p1"), None);
    assert_eq!(profiles.lookup("p1").warning, None);
}

#[test]
fn a_pointer_naming_a_profile_of_master_makes_it_active() {
    let temp = tempfile::tempdir().unwrap();
    let profiles = profiles_in(temp.path(), true);
    profiles.set_master(FakeMaster::with("p1", "desk", "Desk"));
    profiles
        .store()
        .write_pointer("p1", "desk", set_at())
        .unwrap();
    let active = profiles.active("p1").unwrap();
    assert_eq!(
        (
            active.slug.as_str(),
            active.name.as_str(),
            active.commit.as_str()
        ),
        ("desk", "Desk", "c0ffee")
    );
    // Another project has its own pointer.
    assert_eq!(profiles.active("p2"), None);
}

#[test]
fn a_pointer_naming_a_missing_slug_answers_as_no_profile_and_warns() {
    let temp = tempfile::tempdir().unwrap();
    let profiles = profiles_in(temp.path(), true);
    profiles.set_master(FakeMaster::with("p1", "desk", "Desk"));
    profiles
        .store()
        .write_pointer("p1", "laptop", set_at())
        .unwrap();
    let lookup = profiles.lookup("p1");
    assert_eq!(lookup.active, None);
    assert_eq!(
        lookup.warning.as_deref(),
        Some("project profile 'laptop' is not on master; running as if none is active")
    );
    assert_eq!(missing_on_master("laptop"), lookup.warning.unwrap());
    assert_eq!(profiles.active("p1"), None);
}

#[test]
fn with_no_source_of_master_a_pointer_answers_as_no_profile() {
    let temp = tempfile::tempdir().unwrap();
    let profiles = profiles_in(temp.path(), true);
    profiles
        .store()
        .write_pointer("p1", "desk", set_at())
        .unwrap();
    assert_eq!(profiles.active("p1"), None);
}

#[test]
fn while_the_feature_is_off_every_question_answers_as_with_no_profile() {
    let temp = tempfile::tempdir().unwrap();
    let profiles = profiles_in(temp.path(), false);
    let master = FakeMaster::with("p1", "desk", "Desk");
    profiles.set_master(master.clone());
    profiles
        .store()
        .write_pointer("p1", "desk", set_at())
        .unwrap();
    assert_eq!(profiles.lookup("p1").active, None);
    assert_eq!(profiles.lookup("p1").warning, None);
    assert_eq!(*master.asked.lock().unwrap(), 0);
    profiles.set_enabled(true);
    assert!(profiles.active("p1").is_some());
}

#[test]
fn an_unreadable_pointer_answers_as_no_profile_and_warns() {
    let temp = tempfile::tempdir().unwrap();
    let profiles = profiles_in(temp.path(), true);
    profiles.set_master(FakeMaster::with("p1", "desk", "Desk"));
    let dir = profiles.store().project_dir("p1").unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(POINTER_FILE), "not = [valid").unwrap();
    let lookup = profiles.lookup("p1");
    assert_eq!(lookup.active, None);
    assert!(lookup.warning.is_some());
}

#[test]
fn opening_a_project_sets_no_pointer() {
    // What opening a project does with profiles: ask which is active. A profile on master that
    // matches this machine perfectly is still not made active, and nothing is written.
    let temp = tempfile::tempdir().unwrap();
    let profiles = profiles_in(temp.path(), true);
    profiles.set_master(FakeMaster::with("p1", "desk", "Desk"));
    assert_eq!(profiles.active("p1"), None);
    assert_eq!(profiles.store().read_pointer("p1").unwrap(), None);
    assert!(!temp.path().join(STORE_DIR).exists());
}

#[cfg(unix)]
#[test]
fn the_store_is_private_and_the_pointer_is_written_whole() {
    use std::os::unix::fs::PermissionsExt as _;
    let temp = tempfile::tempdir().unwrap();
    let store = Store::new(temp.path().join(STORE_DIR));
    store.write_pointer("p1", "desk", set_at()).unwrap();
    store.write_pointer("p1", "laptop", set_at()).unwrap();
    for dir in [store.root().to_path_buf(), store.project_dir("p1").unwrap()] {
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{}", dir.display());
    }
    let pointer = store.read_pointer("p1").unwrap().unwrap();
    assert_eq!(pointer.active, "laptop");
    assert_eq!(pointer.set_at, "2030-01-02T03:04:05Z");
    let names: Vec<_> = std::fs::read_dir(store.project_dir("p1").unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, [POINTER_FILE]);
}

#[test]
fn the_store_refuses_ids_and_slugs_that_are_paths() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::new(temp.path().join(STORE_DIR));
    for id in ["", "..", "a/b", ".hidden", "a b"] {
        assert!(store.project_dir(id).is_err(), "{id:?}");
    }
    assert!(store.write_pointer("p1", "../x", set_at()).is_err());
    assert!(store.write_pointer("p1", "Desk", set_at()).is_err());
    assert!(!temp.path().join(STORE_DIR).exists());
}

#[test]
fn a_directory_master_reads_the_name_from_the_profile_file() {
    let temp = tempfile::tempdir().unwrap();
    let definitions = temp.path().join("definitions");
    std::fs::create_dir_all(definitions.join("profiles/desk")).unwrap();
    std::fs::write(
        definitions.join("profiles/desk/profile.toml"),
        "schema = 1\nname = \"Desk\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(definitions.join("profiles/broken")).unwrap();
    std::fs::write(definitions.join("profiles/broken/profile.toml"), "nope").unwrap();
    let master = DirMaster::default();
    master.set("p1", definitions, "abc123");
    assert_eq!(
        master.profile("p1", "desk"),
        Some(MasterProfile {
            name: "Desk".to_string(),
            commit: "abc123".to_string()
        })
    );
    assert_eq!(master.profile("p1", "broken"), None);
    assert_eq!(master.profile("p1", "../desk"), None);
    assert_eq!(master.profile("p2", "desk"), None);
}
