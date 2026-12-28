use std::path::PathBuf;

use tempfile::TempDir;

use crate::{Location, RepositoryLocations};

fn location(id: &str) -> Location {
    let folder = PathBuf::from(format!("/data/projects/{id}"));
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

#[test]
fn a_missing_record_is_empty() {
    let dir = TempDir::new().unwrap();
    let locations =
        RepositoryLocations::load(dir.path().join("project-repositories.toml")).unwrap();
    assert!(locations.locations().is_empty());
    assert!(locations.location("x").is_none());
}

#[test]
fn the_record_round_trips() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("state").join("project-repositories.toml");
    let mut locations = RepositoryLocations::load(&path).unwrap();
    let mut with_remote = location("b");
    with_remote.remote = Some("git@example.com:me/b.git".to_string());
    with_remote.converted_from = Some(PathBuf::from("/old/b"));
    locations.record(location("a")).unwrap();
    locations.record(with_remote.clone()).unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("schema = 1\n"), "{text}");
    assert_eq!(text.matches("[[project]]").count(), 2);

    let reread = RepositoryLocations::load(&path).unwrap();
    assert_eq!(reread.locations(), &[location("a"), with_remote.clone()]);
    assert_eq!(reread.location("b"), Some(&with_remote));

    // Recording the same id again replaces it.
    let mut moved = location("a");
    moved.remote = Some("origin".to_string());
    let mut locations = reread;
    locations.record(moved.clone()).unwrap();
    let reread = RepositoryLocations::load(&path).unwrap();
    assert_eq!(reread.locations().len(), 2);
    assert_eq!(reread.location("a"), Some(&moved));
}

#[test]
fn an_unknown_schema_is_refused() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("project-repositories.toml");
    std::fs::write(&path, "schema = 2\n").unwrap();
    assert!(RepositoryLocations::load(&path).is_err());
}

#[test]
fn records_from_stale_copies_both_survive() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("project-repositories.toml");
    // Two copies loaded before either writes, as a long conversion and a new project hold them.
    let mut converting = RepositoryLocations::load(&path).unwrap();
    let mut creating = RepositoryLocations::load(&path).unwrap();
    creating.record(location("made")).unwrap();
    converting.record(location("converted")).unwrap();

    let reread = RepositoryLocations::load(&path).unwrap();
    assert_eq!(
        reread.locations(),
        &[location("made"), location("converted")]
    );
    assert_eq!(converting.locations(), reread.locations());

    // Records from many threads at once are all kept.
    std::thread::scope(|scope| {
        for n in 0..8 {
            let mut copy = RepositoryLocations::load(&path).unwrap();
            scope.spawn(move || copy.record(location(&format!("t{n}"))).unwrap());
        }
    });
    let mut reread = RepositoryLocations::load(&path).unwrap();
    assert_eq!(reread.locations().len(), 10);

    // Forgetting one entry leaves the others, including one recorded by another copy since.
    creating.record(location("later")).unwrap();
    reread.forget(&location("converted")).unwrap();
    let after = RepositoryLocations::load(&path).unwrap();
    assert!(after.location("converted").is_none());
    assert!(after.location("later").is_some());
    assert_eq!(after.locations().len(), 10);
    converting.reload().unwrap();
    assert_eq!(converting.locations(), after.locations());
}

#[test]
fn forget_id_removes_an_entry_changed_since_loading() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("project-repositories.toml");
    let mut stale = RepositoryLocations::load(&path).unwrap();
    stale.record(location("p")).unwrap();
    let mut other = RepositoryLocations::load(&path).unwrap();
    let mut changed = location("p");
    changed.remote = Some("origin".to_string());
    changed.files = PathBuf::from("/elsewhere/files");
    other.record(changed.clone()).unwrap();

    assert_eq!(stale.forget_id("p").unwrap(), Some(changed));
    assert!(stale.locations().is_empty());
    assert!(
        RepositoryLocations::load(&path)
            .unwrap()
            .locations()
            .is_empty()
    );
}

#[test]
fn forget_id_keeps_other_entries() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("project-repositories.toml");
    let mut locations = RepositoryLocations::load(&path).unwrap();
    for id in ["a", "b", "c"] {
        locations.record(location(id)).unwrap();
    }
    assert_eq!(locations.forget_id("b").unwrap(), Some(location("b")));
    let reread = RepositoryLocations::load(&path).unwrap();
    assert_eq!(reread.locations(), &[location("a"), location("c")]);
    assert_eq!(locations.locations(), reread.locations());
}

#[test]
fn forget_id_of_a_missing_id_writes_nothing() {
    let dir = TempDir::new().unwrap();
    // No record file at all: nothing is created, not even the folder.
    let absent = dir.path().join("state").join("project-repositories.toml");
    let mut locations = RepositoryLocations::load(&absent).unwrap();
    assert_eq!(locations.forget_id("x").unwrap(), None);
    assert!(!absent.exists());
    assert!(!dir.path().join("state").exists());

    // A record without the id stays byte for byte as it was, with no temporary file left.
    let path = dir.path().join("project-repositories.toml");
    let mut locations = RepositoryLocations::load(&path).unwrap();
    locations.record(location("a")).unwrap();
    // Text a write would normalize, so any rewrite shows.
    let text = format!("# kept\n{}", std::fs::read_to_string(&path).unwrap());
    std::fs::write(&path, &text).unwrap();
    let names = |dir: &std::path::Path| {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let before = names(dir.path());
    assert_eq!(locations.forget_id("x").unwrap(), None);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    assert_eq!(names(dir.path()), before);
    assert_eq!(locations.locations(), &[location("a")]);
}

#[cfg(unix)]
#[test]
fn forget_id_with_a_failed_write_changes_nothing() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = TempDir::new().unwrap();
    let state = dir.path().join("state");
    let path = state.join("project-repositories.toml");
    let mut locations = RepositoryLocations::load(&path).unwrap();
    locations.record(location("a")).unwrap();
    locations.record(location("b")).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();

    // A folder nobody may add files to: the atomic write cannot make its temporary file. The
    // lock file exists already, so taking the lock still works.
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o555)).unwrap();
    let writable = std::fs::File::create(state.join("probe")).is_ok();
    if writable {
        // Running as root, which ignores the mode; nothing to test here.
        let _ = std::fs::remove_file(state.join("probe"));
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    let result = locations.forget_id("a");
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert!(result.is_err(), "{result:?}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    assert_eq!(locations.locations(), &[location("a"), location("b")]);
}

#[test]
fn forget_id_and_record_from_two_threads_serialize() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("project-repositories.toml");
    let mut seed = RepositoryLocations::load(&path).unwrap();
    for id in ["a", "b", "c"] {
        seed.record(location(id)).unwrap();
    }
    let mut first = RepositoryLocations::load(&path).unwrap();
    let mut second = RepositoryLocations::load(&path).unwrap();
    let (removed_a, removed_b) = std::thread::scope(|scope| {
        let one = scope.spawn(move || {
            let removed = first.forget_id("a").unwrap();
            first.record(location("d")).unwrap();
            removed
        });
        let two = scope.spawn(move || second.forget_id("b").unwrap());
        (one.join().unwrap(), two.join().unwrap())
    });
    assert_eq!(removed_a, Some(location("a")));
    assert_eq!(removed_b, Some(location("b")));

    let reread = RepositoryLocations::load(&path).unwrap();
    let mut ids: Vec<_> = reread.locations().iter().map(|l| l.id.clone()).collect();
    ids.sort();
    assert_eq!(ids, ["c", "d"]);
    assert!(dir.path().join("project-repositories.toml.lock").exists());
}
