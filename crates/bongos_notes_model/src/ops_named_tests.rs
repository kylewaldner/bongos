use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bongos_work_model::notes::default_note;
use sha2::{Digest, Sha256};

use crate::ops::{
    copy_note_as, create_named_note, move_note_as_with, move_reserved_with, taken_note_names,
};

fn mtime_of(path: &Path) -> SystemTime {
    fs::metadata(path)
        .expect("metadata")
        .modified()
        .expect("modified")
}

fn set_mtime(path: &Path, mtime: SystemTime) {
    let file = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("open for times");
    file.set_times(fs::FileTimes::new().set_modified(mtime))
        .expect("set times");
}

fn digest_of(path: &Path) -> Vec<u8> {
    Sha256::digest(fs::read(path).expect("read")).to_vec()
}

fn folder_names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .expect("read dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

fn write_file(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, bytes).expect("write");
}

#[test]
fn named_note_creates_notes_folder_without_default_tests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("project");
    fs::create_dir_all(&dir).expect("project");
    let path = create_named_note(&dir, "Ideas", "hello\n", None).expect("create");
    assert_eq!(path, dir.join("notes/Ideas.md"));
    assert_eq!(fs::read_to_string(&path).expect("read"), "hello\n");
    assert!(!dir.join("notes/project.md").exists());
    assert!(!dir.join("notes/.notes.toml").exists());
    assert_eq!(default_note(&dir), None);
}

#[test]
fn named_note_failed_publish_leaves_nothing_tests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    let notes = dir.join("notes");
    fs::create_dir_all(notes.join("taken.md")).expect("folder in the way");
    let error = create_named_note(dir, "taken", "text", None).expect_err("must fail");
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(folder_names(&notes), vec!["taken.md".to_string()]);
    assert!(notes.join("taken.md").is_dir());

    let error = create_named_note(dir, "bad/name", "text", None).expect_err("invalid");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert_eq!(folder_names(&notes), vec!["taken.md".to_string()]);
}

#[test]
fn named_note_empty_reserved_file_is_taken_tests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let src = temp.path().join("task");
    let dst = temp.path().join("project");
    write_file(&src.join("notes/empty.md"), b"");
    let copy = copy_note_as(&src, "empty.md", &dst, "copied").expect("copy empty");
    assert_eq!(fs::read(&copy).expect("copy").len(), 0);

    write_file(&dst.join("notes/reserved.md"), b"");
    let taken = taken_note_names(&dst).expect("taken");
    assert!(taken.contains(&"reserved".to_string()), "{taken:?}");
    let error = create_named_note(&dst, "reserved", "over", None).expect_err("taken");
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(
        fs::read(dst.join("notes/reserved.md")).expect("kept").len(),
        0
    );
}

#[test]
fn named_note_concurrent_creates_one_wins_tests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir: PathBuf = temp.path().to_path_buf();
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<_> = ["first\n", "second\n"]
        .into_iter()
        .map(|text| {
            let dir = dir.clone();
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                barrier.wait();
                (text, create_named_note(&dir, "race", text, None))
            })
        })
        .collect();
    let results: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().expect("thread"))
        .collect();
    let winners: Vec<_> = results
        .iter()
        .filter(|(_, result)| result.is_ok())
        .collect();
    assert_eq!(winners.len(), 1, "{results:?}");
    let loser = results
        .iter()
        .find(|(_, result)| result.is_err())
        .expect("a loser");
    assert_eq!(
        loser.1.as_ref().expect_err("loser").kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(
        fs::read_to_string(dir.join("notes/race.md")).expect("note"),
        winners[0].0
    );
}

#[test]
fn named_note_sets_given_mtime_tests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    let mtime = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let timed = create_named_note(dir, "timed", "a", Some(mtime)).expect("timed");
    assert_eq!(mtime_of(&timed), mtime);
    let plain = create_named_note(dir, "plain", "b", None).expect("plain");
    assert!(plain.is_file());
}

#[test]
fn named_note_taken_names_and_case_refusal_tests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    assert!(taken_note_names(dir).expect("no notes folder").is_empty());
    let notes = dir.join("notes");
    write_file(&notes.join("Plan.md"), b"# Plan\n");
    write_file(&notes.join("site.link.toml"), b"url = \"x\"\n");
    write_file(&notes.join(".hidden.md"), b"x");
    write_file(&notes.join(".trash/gone.md"), b"x");
    write_file(&notes.join("sub/inner.md"), b"x");
    write_file(&notes.join("other.txt"), b"x");
    assert_eq!(
        taken_note_names(dir).expect("taken"),
        vec!["Plan".to_string(), "site".to_string()]
    );
    for name in ["plan", "PLAN", "Site"] {
        let error = create_named_note(dir, name, "new", None).expect_err(name);
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists, "{name}");
    }
    assert_eq!(
        fs::read_to_string(notes.join("Plan.md")).expect("kept"),
        "# Plan\n"
    );
    assert!(!notes.join("Site.md").exists());
    create_named_note(dir, "gone", "new", None).expect("trash does not take a name");
}

#[test]
fn copy_note_as_keeps_bytes_mtime_and_source_tests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let src = temp.path().join("task");
    let dst = temp.path().join("project");
    let source = src.join("notes/draft.md");
    let bytes: &[u8] = b"# Draft\n\n\xff\xfe not utf-8\n";
    write_file(&source, bytes);
    write_file(&src.join("notes/.draft.md.pos"), b"12");
    let mtime = UNIX_EPOCH + Duration::from_secs(1_234_567_890);
    set_mtime(&source, mtime);

    let copy = copy_note_as(&src, "draft.md", &dst, "Kept").expect("copy");
    assert_eq!(copy, dst.join("notes/Kept.md"));
    assert_eq!(fs::read(&copy).expect("copy"), bytes);
    assert_eq!(mtime_of(&copy), mtime);
    assert_eq!(fs::read(&source).expect("source"), bytes);
    assert_eq!(mtime_of(&source), mtime);
    assert!(!dst.join("notes/.Kept.md.pos").exists());

    write_file(&src.join("notes/later.md"), b"later");
    let error = copy_note_as(&src, "later.md", &dst, "kept").expect_err("taken");
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&copy).expect("copy kept"), bytes);
}

#[cfg(unix)]
#[test]
fn copy_note_as_read_only_source_tests() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().expect("tempdir");
    let src = temp.path().join("task");
    let dst = temp.path().join("project");
    let source = src.join("notes/locked.md");
    let bytes: &[u8] = b"read only bytes\n";
    write_file(&source, bytes);
    let mtime = UNIX_EPOCH + Duration::from_secs(1_234_567_890);
    set_mtime(&source, mtime);
    fs::set_permissions(&source, fs::Permissions::from_mode(0o444)).expect("chmod");

    let result = copy_note_as(&src, "locked.md", &dst, "Copy");

    fs::set_permissions(&source, fs::Permissions::from_mode(0o644)).expect("restore");
    let copy = result.expect("copy of read-only note");
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o644)).expect("restore copy");
    assert_eq!(fs::read(&copy).expect("copy"), bytes);
    assert_eq!(mtime_of(&copy), mtime);
}

#[test]
fn cross_device_move_verifies_digest_and_mtime_tests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let src = temp.path().join("task");
    let dst = temp.path().join("project");
    let source = src.join("notes/far.md");
    let sidecar = src.join("notes/.far.md.pos");
    write_file(&source, b"# Far\n\nbody\n");
    write_file(&sidecar, b"42");
    let mtime = UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    let sidecar_mtime = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    set_mtime(&source, mtime);
    set_mtime(&sidecar, sidecar_mtime);
    let digest = digest_of(&source);
    let sidecar_digest = digest_of(&sidecar);
    let rename = |_: &Path, _: &Path| -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::CrossesDevices))
    };
    let moved = move_note_as_with(&src, "far.md", &dst, "near.md", &rename).expect("move");
    assert_eq!(digest_of(&moved), digest);
    assert_eq!(mtime_of(&moved), mtime);
    assert!(!source.exists());
    let moved_sidecar = dst.join("notes/.near.md.pos");
    assert_eq!(digest_of(&moved_sidecar), sidecar_digest);
    assert_eq!(mtime_of(&moved_sidecar), sidecar_mtime);
    assert!(!sidecar.exists());

    let second = src.join("notes/second.md");
    write_file(&second, b"# Second\n");
    set_mtime(&second, mtime);
    let target = dst.join("notes/second.md");
    fs::File::create_new(&target).expect("reserve");
    let corrupt = |path: &Path| -> io::Result<Vec<u8>> {
        let mut bytes = fs::read(path)?;
        bytes.push(b'!');
        Ok(bytes)
    };
    let error =
        move_reserved_with(&second, &target, &rename, &corrupt).expect_err("digest mismatch");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(!target.exists(), "the corrupted copy is removed");
    assert_eq!(fs::read(&second).expect("source kept"), b"# Second\n");
    assert_eq!(mtime_of(&second), mtime);
}
