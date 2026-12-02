use std::fs::{self, File};
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use chrono::{DateTime, Duration, TimeZone, Utc};
use tempfile::TempDir;

use crate::index::{Index, SortChoice, SortKey};
use crate::note::{NoteId, ScratchClock, ScratchDirs};
use crate::store::{NoteStore, WriteOutcome};

struct FixedClock(DateTime<Utc>);

impl ScratchClock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        self.0
    }
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, 4, 12, 0, 0).unwrap()
}

fn clock() -> Arc<dyn ScratchClock> {
    Arc::new(FixedClock(now()))
}

fn id(text: &str) -> NoteId {
    NoteId::parse(text).unwrap()
}

fn set_mtime(path: &Path, time: DateTime<Utc>) {
    let file = File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::from(time)).unwrap();
}

fn mtime(path: &Path) -> DateTime<Utc> {
    DateTime::from(fs::metadata(path).unwrap().modified().unwrap())
}

fn open(dirs: &ScratchDirs) -> NoteStore {
    NoteStore::open(dirs.clone(), clock()).unwrap().0
}

fn scratch() -> (TempDir, ScratchDirs) {
    let temp = tempfile::tempdir().unwrap();
    let dirs = ScratchDirs::new(temp.path().join("scratch"));
    (temp, dirs)
}

fn disk_index(dirs: &ScratchDirs) -> Index {
    Index::parse(&fs::read(dirs.index_path()).unwrap()).unwrap()
}

#[test]
fn first_use_creates_folder_and_empty_index() {
    let temp = tempfile::tempdir().unwrap();
    let dirs = ScratchDirs::new(temp.path().join("data").join("scratch"));
    let (store, report) = NoteStore::open(dirs.clone(), clock()).unwrap();
    assert!(report.first_use);
    assert!(report.damaged_index.is_none());
    assert!(dirs.root.is_dir());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&dirs.root).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    assert_eq!(disk_index(&dirs), Index::default());
    assert!(store.notes().is_empty());
    let (_, again) = NoteStore::open(dirs, clock()).unwrap();
    assert!(!again.first_use);
}

#[test]
fn damaged_index_is_set_aside_and_notes_return_with_file_dates() {
    let (_temp, dirs) = scratch();
    fs::create_dir_all(&dirs.root).unwrap();
    fs::write(dirs.index_path(), b"{not json").unwrap();
    let older = now() - Duration::days(3);
    let newer = now() - Duration::hours(2);
    for (name, text, time) in [("old", "# Old note\n", older), ("new", "New note", newer)] {
        let path = dirs.note_path(&id(name));
        fs::write(&path, text).unwrap();
        set_mtime(&path, time);
    }

    let (store, report) = NoteStore::open(dirs.clone(), clock()).unwrap();
    assert!(report.damaged_index.is_some());
    assert_eq!(report.added, vec![id("new"), id("old")]);
    assert_eq!(
        fs::read(dirs.root.join("index.json.damaged")).unwrap(),
        b"{not json"
    );
    assert_eq!(store.sort(), SortChoice::default());
    let notes = store.notes();
    let ids: Vec<&str> = notes.iter().map(|note| note.id.as_str()).collect();
    assert_eq!(ids, ["new", "old"]);
    assert_eq!(notes[0].modified, newer);
    assert_eq!(notes[1].modified, older);
    assert_eq!(notes[1].title.as_deref(), Some("Old note"));
    assert_eq!(notes[1].opened, None);
    assert_eq!(disk_index(&dirs).notes.len(), 2);
}

#[test]
fn reconcile_adds_missing_entry_and_drops_orphan() {
    let (_temp, dirs) = scratch();
    let mut store = open(&dirs);
    let kept = id("kept");
    store.write_note(&kept, "hello", now(), None).unwrap();
    fs::remove_file(dirs.note_path(&kept)).unwrap();
    let stray = dirs.note_path(&id("stray"));
    fs::write(&stray, "# Stray\n").unwrap();
    fs::write(dirs.root.join(".hidden.md"), "not a note").unwrap();

    let report = store.reconcile().unwrap();
    assert_eq!(report.added, vec![id("stray")]);
    assert_eq!(report.dropped, vec![kept]);
    let notes = store.notes();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].title.as_deref(), Some("Stray"));
    assert_eq!(notes[0].modified, mtime(&stray));
    assert_eq!(
        disk_index(&dirs).notes.keys().collect::<Vec<_>>(),
        [&id("stray")]
    );
}

#[test]
fn equal_text_is_unchanged_and_not_written() {
    let (_temp, dirs) = scratch();
    let mut store = open(&dirs);
    let note = id("same");
    store
        .write_note(&note, "# Same\nbody\n", now(), None)
        .unwrap();
    let path = dirs.note_path(&note);
    let pinned = now() - Duration::days(1);
    set_mtime(&path, pinned);
    store.reconcile().unwrap();
    let expected = store.fingerprint(&note).unwrap();
    assert_eq!(expected.mtime, pinned);

    let outcome = store
        .write_note(
            &note,
            "# Same\nbody\n",
            now() + Duration::hours(1),
            Some(&expected),
        )
        .unwrap();
    assert_eq!(outcome, WriteOutcome::Unchanged);
    assert_eq!(mtime(&path), pinned);
    assert_eq!(fs::read(&path).unwrap(), b"# Same\nbody\n");
    assert_eq!(store.notes()[0].modified, now());
}

#[test]
fn changed_fingerprint_is_conflict_and_file_untouched() {
    let (_temp, dirs) = scratch();
    let mut store = open(&dirs);
    let note = id("shared");
    let WriteOutcome::Written(seen) = store.write_note(&note, "mine", now(), None).unwrap() else {
        panic!("first write did not write");
    };
    let path = dirs.note_path(&note);
    fs::write(&path, "theirs").unwrap();

    let outcome = store
        .write_note(&note, "mine again", now(), Some(&seen))
        .unwrap();
    assert_eq!(outcome, WriteOutcome::Conflict);
    assert_eq!(fs::read(&path).unwrap(), b"theirs");
    // A caller that believes the note is new conflicts with an existing file too.
    let outcome = store.write_note(&note, "fresh", now(), None).unwrap();
    assert_eq!(outcome, WriteOutcome::Conflict);
    assert_eq!(fs::read(&path).unwrap(), b"theirs");
    // A caller that saw a file which is now gone conflicts as well.
    fs::remove_file(&path).unwrap();
    let outcome = store.write_note(&note, "back", now(), Some(&seen)).unwrap();
    assert_eq!(outcome, WriteOutcome::Conflict);
    assert!(!path.exists());
}

#[test]
fn crash_between_note_and_index_write_keeps_text_and_repairs_modified() {
    let (_temp, dirs) = scratch();
    let note = id("crash");
    let first_edit = now() - Duration::hours(5);
    {
        let mut store = open(&dirs);
        store
            .write_note(&note, "# First\n", first_edit, None)
            .unwrap();
    }
    // The note write landed; the process died before the index write.
    let path = dirs.note_path(&note);
    fs::write(&path, "# Second\nmore text\n").unwrap();
    let crashed_at = now() - Duration::minutes(10);
    set_mtime(&path, crashed_at);

    let (store, report) = NoteStore::open(dirs.clone(), clock()).unwrap();
    assert_eq!(report.changed, vec![note.clone()]);
    let (text, print) = store.read_note(&note).unwrap();
    assert_eq!(text, "# Second\nmore text\n");
    assert_eq!(store.fingerprint(&note), Some(print));
    let notes = store.notes();
    assert_eq!(notes[0].modified, crashed_at);
    assert_eq!(notes[0].created, first_edit);
    assert_eq!(notes[0].title.as_deref(), Some("Second"));
    assert_eq!(disk_index(&dirs).notes[&note].modified, crashed_at);
}

#[test]
fn old_tmp_files_are_swept_young_ones_and_damaged_index_kept() {
    let (_temp, dirs) = scratch();
    fs::create_dir_all(&dirs.root).unwrap();
    let old_tmp = dirs.root.join(".a.md.tmp-oldoldol");
    let young_tmp = dirs.root.join(".a.md.tmp-youngyou");
    let damaged = dirs.root.join("index.json.damaged");
    let blank = dirs.note_path(&id("blank"));
    fs::write(&old_tmp, "half").unwrap();
    fs::write(&young_tmp, "half").unwrap();
    fs::write(&damaged, "kept").unwrap();
    fs::write(&blank, " \n\t\n").unwrap();
    set_mtime(&old_tmp, now() - Duration::seconds(120));
    set_mtime(&young_tmp, now() - Duration::seconds(10));
    set_mtime(&damaged, now() - Duration::days(30));

    let (store, report) = NoteStore::open(dirs, clock()).unwrap();
    assert_eq!(report.swept_tmp, 1);
    assert_eq!(report.swept_blank, vec![id("blank")]);
    assert!(!old_tmp.exists());
    assert!(young_tmp.exists());
    assert_eq!(fs::read(&damaged).unwrap(), b"kept");
    assert!(!blank.exists());
    assert!(store.notes().is_empty());
}

#[test]
fn touched_only_mtime_keeps_modified() {
    let (_temp, dirs) = scratch();
    let note = id("touched");
    let edited = now() - Duration::days(2);
    {
        let mut store = open(&dirs);
        store
            .write_note(&note, "# Touched\n", edited, None)
            .unwrap();
    }
    let path = dirs.note_path(&note);
    let touched = now() - Duration::minutes(1);
    set_mtime(&path, touched);

    let (store, report) = NoteStore::open(dirs.clone(), clock()).unwrap();
    assert_eq!(report.rehashed, vec![note.clone()]);
    assert!(report.changed.is_empty());
    assert_eq!(store.notes()[0].modified, edited);
    assert_eq!(store.fingerprint(&note).unwrap().mtime, touched);
    assert_eq!(disk_index(&dirs).notes[&note].mtime, touched);
}

#[test]
fn failed_index_rename_keeps_note_and_retries_on_next_write() {
    let (_temp, dirs) = scratch();
    let mut store = open(&dirs);
    let kept = id("kept");
    store.write_note(&kept, "# Kept\n", now(), None).unwrap();
    let seen = store.fingerprint(&kept).unwrap();
    // A directory in the index's place makes the rename over it fail.
    fs::remove_file(dirs.index_path()).unwrap();
    fs::create_dir_all(dirs.index_path().join("inside")).unwrap();

    let edited = now() + Duration::minutes(1);
    // The note landed, so the caller gets its new fingerprint; the index error is kept aside.
    let outcome = store
        .write_note(&kept, "# Kept twice\n", edited, Some(&seen))
        .unwrap();
    let WriteOutcome::Written(print) = outcome else {
        panic!("write after the note rename was not reported as written: {outcome:?}");
    };
    assert_eq!(store.fingerprint(&kept), Some(print));
    assert!(store.index_error().is_some());
    assert_eq!(fs::read(dirs.note_path(&kept)).unwrap(), b"# Kept twice\n");
    assert!(dirs.index_path().join("inside").is_dir());
    let leftovers: Vec<_> = fs::read_dir(&dirs.root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name.to_string_lossy().contains(".tmp-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    fs::remove_dir_all(dirs.index_path()).unwrap();
    store
        .set_sort(SortChoice {
            by: SortKey::Created,
            reversed: true,
        })
        .unwrap();
    assert!(store.index_error().is_none());
    let index = disk_index(&dirs);
    assert_eq!(index.notes[&kept].modified, edited);
    assert_eq!(index.notes[&kept].title, "Kept twice");
    assert_eq!(index.sort.by, SortKey::Created);
}

#[test]
fn index_with_unknown_version_is_set_aside() {
    let (_temp, dirs) = scratch();
    fs::create_dir_all(&dirs.root).unwrap();
    let future = br#"{"version":2,"notes":{}}"#;
    fs::write(dirs.index_path(), future).unwrap();
    fs::write(dirs.note_path(&id("kept")), "# Kept\n").unwrap();

    let (store, report) = NoteStore::open(dirs.clone(), clock()).unwrap();
    assert!(report.damaged_index.is_some());
    assert_eq!(report.added, vec![id("kept")]);
    assert_eq!(
        fs::read(dirs.root.join("index.json.damaged")).unwrap(),
        future
    );
    assert_eq!(disk_index(&dirs).version, 1);
    assert_eq!(store.notes().len(), 1);
}

#[test]
fn newer_damaged_index_replaces_older_one() {
    let (_temp, dirs) = scratch();
    fs::create_dir_all(&dirs.root).unwrap();
    let damaged = dirs.root.join("index.json.damaged");
    fs::write(&damaged, "older damage").unwrap();
    fs::write(dirs.index_path(), "{newer damage").unwrap();

    let (_store, report) = NoteStore::open(dirs.clone(), clock()).unwrap();
    assert!(report.damaged_index.is_some());
    assert_eq!(fs::read(&damaged).unwrap(), b"{newer damage");
    assert_eq!(disk_index(&dirs), Index::default());
}

#[test]
fn failed_note_write_returns_err_and_keeps_entry() {
    let (_temp, dirs) = scratch();
    let mut store = open(&dirs);
    let note = id("blocked");
    let WriteOutcome::Written(seen) = store.write_note(&note, "# Old\n", now(), None).unwrap()
    else {
        panic!("first write did not write");
    };
    // A directory in the note's place makes the write fail before anything is renamed.
    let path = dirs.note_path(&note);
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();

    let edited = now() + Duration::minutes(1);
    assert!(
        store
            .write_note(&note, "# New\n", edited, Some(&seen))
            .is_err()
    );
    assert!(path.is_dir());
    assert_eq!(store.fingerprint(&note), Some(seen.clone()));
    assert_eq!(disk_index(&dirs).notes[&note].title, "Old");
    assert_eq!(store.notes()[0].modified, now());
}

#[cfg(unix)]
#[test]
fn failed_note_write_in_read_only_folder_keeps_old_file() {
    use std::os::unix::fs::PermissionsExt;

    let (_temp, dirs) = scratch();
    let mut store = open(&dirs);
    let note = id("locked");
    let WriteOutcome::Written(seen) = store.write_note(&note, "# Old\n", now(), None).unwrap()
    else {
        panic!("first write did not write");
    };
    fs::set_permissions(&dirs.root, fs::Permissions::from_mode(0o500)).unwrap();
    // A privileged user ignores the mode, so there is nothing to test.
    let probe = dirs.root.join("probe");
    let writable = fs::write(&probe, "x").is_ok();
    let outcome = (!writable)
        .then(|| store.write_note(&note, "# New\n", now() + Duration::minutes(1), Some(&seen)));
    fs::set_permissions(&dirs.root, fs::Permissions::from_mode(0o700)).unwrap();
    let Some(outcome) = outcome else {
        return;
    };

    assert!(outcome.is_err());
    assert_eq!(fs::read(dirs.note_path(&note)).unwrap(), b"# Old\n");
    assert_eq!(store.fingerprint(&note), Some(seen));
    assert_eq!(disk_index(&dirs).notes[&note].title, "Old");
    let leftovers: Vec<_> = fs::read_dir(&dirs.root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name.to_string_lossy().contains(".tmp-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn blank_note_with_entry_is_swept_at_open() {
    let (_temp, dirs) = scratch();
    let emptied = id("emptied");
    let untitled = id("untitled");
    {
        let mut store = open(&dirs);
        store.write_note(&emptied, "# Gone\n", now(), None).unwrap();
        store.write_note(&untitled, "  \n", now(), None).unwrap();
        assert_eq!(disk_index(&dirs).notes.len(), 2);
    }
    // The titled note was emptied by an outside editor; the untitled one was blank all along.
    fs::write(dirs.note_path(&emptied), "\n\t \n").unwrap();

    let (store, report) = NoteStore::open(dirs.clone(), clock()).unwrap();
    assert_eq!(report.swept_blank, vec![emptied.clone(), untitled.clone()]);
    assert!(report.dropped.is_empty());
    assert!(!dirs.note_path(&emptied).exists());
    assert!(!dirs.note_path(&untitled).exists());
    assert!(store.notes().is_empty());
    assert!(disk_index(&dirs).notes.is_empty());
}

#[test]
fn retry_with_old_expected_after_text_landed_is_unchanged() {
    let (_temp, dirs) = scratch();
    let mut store = open(&dirs);
    let note = id("retry");
    let WriteOutcome::Written(seen) = store.write_note(&note, "# One\n", now(), None).unwrap()
    else {
        panic!("first write did not write");
    };
    // An earlier attempt put the new text on disk but the caller only saw an error, so it
    // retries with the fingerprint it had before.
    let path = dirs.note_path(&note);
    fs::write(&path, "# Two\n").unwrap();
    let landed = now() + Duration::minutes(1);
    set_mtime(&path, landed);

    let outcome = store
        .write_note(&note, "# Two\n", now() + Duration::minutes(2), Some(&seen))
        .unwrap();
    assert_eq!(outcome, WriteOutcome::Unchanged);
    assert_eq!(fs::read(&path).unwrap(), b"# Two\n");
    let synced = store.fingerprint(&note).unwrap();
    assert_ne!(synced.digest, seen.digest);
    assert_eq!(synced.mtime, landed);
    let on_disk = &disk_index(&dirs).notes[&note];
    assert_eq!(on_disk.digest, synced.digest);
    assert_eq!(on_disk.title, "Two");
    assert_eq!(on_disk.modified, landed);
}

#[test]
fn unchanged_write_with_no_entry_saves_new_entry() {
    let (_temp, dirs) = scratch();
    let mut store = open(&dirs);
    let note = id("fresh");
    let path = dirs.note_path(&note);
    fs::write(&path, "# Fresh\n").unwrap();
    let written = now() - Duration::minutes(3);
    set_mtime(&path, written);

    let outcome = store.write_note(&note, "# Fresh\n", now(), None).unwrap();
    assert_eq!(outcome, WriteOutcome::Unchanged);
    let on_disk = &disk_index(&dirs).notes[&note];
    assert_eq!(on_disk.title, "Fresh");
    assert_eq!(on_disk.mtime, written);
    assert_eq!(store.fingerprint(&note).unwrap().mtime, written);
}
