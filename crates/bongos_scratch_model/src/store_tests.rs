use std::fs::{self, File};
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use chrono::{DateTime, Duration, TimeZone, Utc};
use tempfile::TempDir;

use crate::index::{Fingerprint, Index, IndexEntry, SortChoice, SortKey};
use crate::names::NameError;
use crate::note::{NoteId, NoteMeta, ScratchClock, ScratchDirs};
use crate::store::{NoteNameError, NoteStore, WriteOutcome, settle_write};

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
    NoteStore::open(dirs.clone(), clock(), &[]).unwrap().0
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
    let (store, report) = NoteStore::open(dirs.clone(), clock(), &[]).unwrap();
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
    let (_, again) = NoteStore::open(dirs, clock(), &[]).unwrap();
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

    let (store, report) = NoteStore::open(dirs.clone(), clock(), &[]).unwrap();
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
    store.write_note(&kept, "hello", now(), None, None).unwrap();
    fs::remove_file(dirs.note_path(&kept)).unwrap();
    let stray = dirs.note_path(&id("stray"));
    fs::write(&stray, "# Stray\n").unwrap();
    fs::write(dirs.root.join(".hidden.md"), "not a note").unwrap();

    let report = store.reconcile(&[]).unwrap();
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
        .write_note(&note, "# Same\nbody\n", now(), None, None)
        .unwrap();
    let path = dirs.note_path(&note);
    let pinned = now() - Duration::days(1);
    set_mtime(&path, pinned);
    store.reconcile(&[]).unwrap();
    let expected = store.fingerprint(&note).unwrap();
    assert_eq!(expected.mtime, pinned);

    let outcome = store
        .write_note(
            &note,
            "# Same\nbody\n",
            now() + Duration::hours(1),
            Some(&expected),
            None,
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
    let WriteOutcome::Written(seen) = store.write_note(&note, "mine", now(), None, None).unwrap()
    else {
        panic!("first write did not write");
    };
    let path = dirs.note_path(&note);
    fs::write(&path, "theirs").unwrap();

    let outcome = store
        .write_note(&note, "mine again", now(), Some(&seen), None)
        .unwrap();
    assert_eq!(outcome, WriteOutcome::Conflict);
    assert_eq!(fs::read(&path).unwrap(), b"theirs");
    // A caller that believes the note is new conflicts with an existing file too.
    let outcome = store.write_note(&note, "fresh", now(), None, None).unwrap();
    assert_eq!(outcome, WriteOutcome::Conflict);
    assert_eq!(fs::read(&path).unwrap(), b"theirs");
    // A caller that saw a file which is now gone conflicts as well.
    fs::remove_file(&path).unwrap();
    let outcome = store
        .write_note(&note, "back", now(), Some(&seen), None)
        .unwrap();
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
            .write_note(&note, "# First\n", first_edit, None, None)
            .unwrap();
    }
    // The note write landed; the process died before the index write.
    let path = dirs.note_path(&note);
    fs::write(&path, "# Second\nmore text\n").unwrap();
    let crashed_at = now() - Duration::minutes(10);
    set_mtime(&path, crashed_at);

    let (store, report) = NoteStore::open(dirs.clone(), clock(), &[]).unwrap();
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

    let (store, report) = NoteStore::open(dirs, clock(), &[]).unwrap();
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
            .write_note(&note, "# Touched\n", edited, None, None)
            .unwrap();
    }
    let path = dirs.note_path(&note);
    let touched = now() - Duration::minutes(1);
    set_mtime(&path, touched);

    let (store, report) = NoteStore::open(dirs.clone(), clock(), &[]).unwrap();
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
    store
        .write_note(&kept, "# Kept\n", now(), None, None)
        .unwrap();
    let seen = store.fingerprint(&kept).unwrap();
    // A directory in the index's place makes the rename over it fail.
    fs::remove_file(dirs.index_path()).unwrap();
    fs::create_dir_all(dirs.index_path().join("inside")).unwrap();

    let edited = now() + Duration::minutes(1);
    // The note landed, so the caller gets its new fingerprint; the index error is kept aside.
    let outcome = store
        .write_note(&kept, "# Kept twice\n", edited, Some(&seen), None)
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

    let (store, report) = NoteStore::open(dirs.clone(), clock(), &[]).unwrap();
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

    let (_store, report) = NoteStore::open(dirs.clone(), clock(), &[]).unwrap();
    assert!(report.damaged_index.is_some());
    assert_eq!(fs::read(&damaged).unwrap(), b"{newer damage");
    assert_eq!(disk_index(&dirs), Index::default());
}

#[test]
fn failed_note_write_returns_err_and_keeps_entry() {
    let (_temp, dirs) = scratch();
    let mut store = open(&dirs);
    let note = id("blocked");
    let WriteOutcome::Written(seen) = store
        .write_note(&note, "# Old\n", now(), None, None)
        .unwrap()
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
            .write_note(&note, "# New\n", edited, Some(&seen), None)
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
    let WriteOutcome::Written(seen) = store
        .write_note(&note, "# Old\n", now(), None, None)
        .unwrap()
    else {
        panic!("first write did not write");
    };
    fs::set_permissions(&dirs.root, fs::Permissions::from_mode(0o500)).unwrap();
    // A privileged user ignores the mode, so there is nothing to test.
    let probe = dirs.root.join("probe");
    let writable = fs::write(&probe, "x").is_ok();
    let outcome = (!writable).then(|| {
        store.write_note(
            &note,
            "# New\n",
            now() + Duration::minutes(1),
            Some(&seen),
            None,
        )
    });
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
        store
            .write_note(&emptied, "# Gone\n", now(), None, None)
            .unwrap();
        store
            .write_note(&untitled, "  \n", now(), None, None)
            .unwrap();
        assert_eq!(disk_index(&dirs).notes.len(), 2);
    }
    // The titled note was emptied by an outside editor; the untitled one was blank all along.
    fs::write(dirs.note_path(&emptied), "\n\t \n").unwrap();

    let (store, report) = NoteStore::open(dirs.clone(), clock(), &[]).unwrap();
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
    let WriteOutcome::Written(seen) = store
        .write_note(&note, "# One\n", now(), None, None)
        .unwrap()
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
        .write_note(
            &note,
            "# Two\n",
            now() + Duration::minutes(2),
            Some(&seen),
            None,
        )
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

    let outcome = store
        .write_note(&note, "# Fresh\n", now(), None, None)
        .unwrap();
    assert_eq!(outcome, WriteOutcome::Unchanged);
    let on_disk = &disk_index(&dirs).notes[&note];
    assert_eq!(on_disk.title, "Fresh");
    assert_eq!(on_disk.mtime, written);
    assert_eq!(store.fingerprint(&note).unwrap().mtime, written);
}

/// Writes note files and a version-1 index whose entries have no names (as written before notes
/// had names), each entry matching its file. Returns the index bytes.
fn unnamed_index(dirs: &ScratchDirs, notes: &[(&str, &str, DateTime<Utc>)]) -> Vec<u8> {
    fs::create_dir_all(&dirs.root).unwrap();
    let mut index = Index::default();
    for (name, text, created) in notes {
        let path = dirs.note_path(&id(name));
        fs::write(&path, text).unwrap();
        let print = Fingerprint::of(text.as_bytes(), mtime(&path));
        index.notes.insert(
            id(name),
            IndexEntry {
                created: *created,
                modified: *created,
                opened: Some(*created + Duration::minutes(5)),
                title: String::new(),
                len: print.len,
                mtime: print.mtime,
                digest: print.digest,
                name: None,
            },
        );
    }
    let bytes = index.to_bytes();
    assert!(!String::from_utf8_lossy(&bytes).contains("\"name\""));
    fs::write(dirs.index_path(), &bytes).unwrap();
    bytes
}

fn names_of(store: &NoteStore) -> Vec<(String, String)> {
    let mut names: Vec<(String, String)> = store
        .notes()
        .into_iter()
        .map(|note| (note.id.to_string(), note.name))
        .collect();
    names.sort();
    names
}

fn disk_names(dirs: &ScratchDirs) -> Vec<(String, Option<String>)> {
    disk_index(dirs)
        .notes
        .into_iter()
        .map(|(id, entry)| (id.to_string(), entry.name))
        .collect()
}

fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

#[test]
fn empty_folder_opens_with_no_names() {
    let (_temp, dirs) = scratch();
    let (store, report) = NoteStore::open(dirs.clone(), clock(), &[]).unwrap();
    assert!(report.first_use);
    assert!(report.named.is_empty());
    assert!(store.notes().is_empty());
    assert_eq!(disk_index(&dirs), Index::default());
}

#[test]
fn unnamed_version_1_index_is_named_in_created_order_ties_by_id() {
    let (_temp, dirs) = scratch();
    let early = now() - Duration::days(3);
    let late = now() - Duration::days(1);
    unnamed_index(
        &dirs,
        &[
            ("c-late", "late", late),
            ("b-tie", "tie b", early),
            ("a-tie", "tie a", early),
            ("d-middle", "middle", early + Duration::hours(1)),
        ],
    );

    let (store, report) = NoteStore::open(dirs.clone(), clock(), &[]).unwrap();
    assert_eq!(
        report.named,
        vec![id("a-tie"), id("b-tie"), id("d-middle"), id("c-late")]
    );
    assert!(report.added.is_empty());
    assert!(report.index_error.is_none());
    let expected = pairs(&[
        ("a-tie", "scratch-1"),
        ("b-tie", "scratch-2"),
        ("c-late", "scratch-4"),
        ("d-middle", "scratch-3"),
    ]);
    assert_eq!(names_of(&store), expected);
    let on_disk: Vec<(String, String)> = disk_names(&dirs)
        .into_iter()
        .map(|(id, name)| (id, name.unwrap()))
        .collect();
    assert_eq!(on_disk, expected);
    assert_eq!(disk_index(&dirs).version, 1);

    let (again, report) = NoteStore::open(dirs, clock(), &[]).unwrap();
    assert!(report.named.is_empty());
    assert_eq!(names_of(&again), expected);
}

#[test]
fn failed_naming_save_keeps_names_in_memory_and_next_open_matches() {
    let (_temp, dirs) = scratch();
    let mut store = open(&dirs);
    for (name, time) in [("one", now() - Duration::hours(2)), ("two", now())] {
        let path = dirs.note_path(&id(name));
        fs::write(&path, format!("# {name}\n")).unwrap();
        set_mtime(&path, time);
    }
    // A directory in the index's place makes the save fail.
    fs::remove_file(dirs.index_path()).unwrap();
    fs::create_dir_all(dirs.index_path().join("inside")).unwrap();

    let report = store.reconcile(&[]).unwrap();
    assert_eq!(report.added, vec![id("one"), id("two")]);
    assert_eq!(report.named.len(), 2);
    assert!(report.index_error.is_some());
    assert!(store.index_error().is_some());
    let in_memory = names_of(&store);
    let mut held: Vec<&str> = in_memory.iter().map(|(_, name)| name.as_str()).collect();
    held.sort();
    assert_eq!(held, ["scratch-1", "scratch-2"]);
    assert!(dirs.index_path().join("inside").is_dir());

    fs::remove_dir_all(dirs.index_path()).unwrap();
    let (reopened, report) = NoteStore::open(dirs, clock(), &[]).unwrap();
    assert_eq!(report.named.len(), 2);
    assert_eq!(names_of(&reopened), in_memory);
}

#[test]
fn crash_before_naming_save_names_identically_on_reopen() {
    let (_temp, dirs) = scratch();
    let old_bytes = unnamed_index(
        &dirs,
        &[
            ("first", "first", now() - Duration::days(2)),
            ("second", "second", now() - Duration::days(1)),
        ],
    );
    let (store, report) = NoteStore::open(dirs.clone(), clock(), &[]).unwrap();
    let named_once = names_of(&store);
    assert_eq!(report.named, vec![id("first"), id("second")]);
    drop(store);
    // The process died before the naming save landed: the old index is still on disk.
    fs::write(dirs.index_path(), &old_bytes).unwrap();

    let (store, report) = NoteStore::open(dirs, clock(), &[]).unwrap();
    assert_eq!(report.named, vec![id("first"), id("second")]);
    assert_eq!(names_of(&store), named_once);
    assert_eq!(
        named_once,
        pairs(&[("first", "scratch-1"), ("second", "scratch-2")])
    );
}

#[test]
fn create_named_writes_note_before_entry_and_orphan_is_named() {
    let (_temp, dirs) = scratch();
    let mut store = open(&dirs);
    let plan = id("plan");
    let print = store
        .create_named(&plan, "Plan", "# Plan\n", now())
        .unwrap();
    assert_eq!(store.fingerprint(&plan), Some(print));
    assert_eq!(fs::read(dirs.note_path(&plan)).unwrap(), b"# Plan\n");
    assert_eq!(disk_index(&dirs).notes[&plan].name.as_deref(), Some("Plan"));

    // Another store holds the folder as it is now.
    let mut watcher = open(&dirs);
    let saved = fs::read(dirs.index_path()).unwrap();

    // The entry save fails, as if the process died after the note file landed.
    fs::remove_file(dirs.index_path()).unwrap();
    fs::create_dir_all(dirs.index_path().join("inside")).unwrap();
    let lost = id("lost");
    store
        .create_named(&lost, "Lost", "# Lost\n", now())
        .unwrap();
    assert!(store.index_error().is_some());
    assert_eq!(fs::read(dirs.note_path(&lost)).unwrap(), b"# Lost\n");
    drop(store);
    fs::remove_dir_all(dirs.index_path()).unwrap();
    fs::write(dirs.index_path(), &saved).unwrap();

    let report = watcher.reconcile(&[]).unwrap();
    assert_eq!(report.added, vec![lost.clone()]);
    assert_eq!(report.named, vec![lost.clone()]);
    assert_eq!(
        names_of(&watcher),
        pairs(&[("lost", "scratch-1"), ("plan", "Plan")])
    );
    assert_eq!(
        disk_index(&dirs).notes[&lost].name.as_deref(),
        Some("scratch-1")
    );
}

#[test]
fn two_stores_on_one_folder_name_alike_and_keep_everything_else() {
    let (_temp, dirs) = scratch();
    let notes = [
        ("x", "# X\n", now() - Duration::days(4)),
        ("y", "# Y\n", now() - Duration::days(4)),
        ("z", "# Z\n", now() - Duration::days(2)),
    ];
    let old_bytes = unnamed_index(&dirs, &notes);
    let before = Index::parse(&old_bytes).unwrap();

    let (first, _) = NoteStore::open(dirs.clone(), clock(), &[]).unwrap();
    // The second store read the folder before the first store's save landed.
    let after_first = fs::read(dirs.index_path()).unwrap();
    fs::write(dirs.index_path(), &old_bytes).unwrap();
    let (second, _) = NoteStore::open(dirs.clone(), clock(), &[]).unwrap();
    assert_eq!(fs::read(dirs.index_path()).unwrap(), after_first);
    // A third store reads the named index.
    let (third, report) = NoteStore::open(dirs, clock(), &[]).unwrap();
    assert!(report.named.is_empty());

    let first_notes: Vec<NoteMeta> = first.notes();
    assert_eq!(second.notes(), first_notes);
    assert_eq!(third.notes(), first_notes);
    assert_eq!(first_notes.len(), notes.len());
    assert_eq!(
        names_of(&first),
        pairs(&[("x", "scratch-1"), ("y", "scratch-2"), ("z", "scratch-3")])
    );
    for note in &first_notes {
        let entry = &before.notes[&note.id];
        assert_eq!(note.created, entry.created);
        assert_eq!(note.modified, entry.modified);
        assert_eq!(note.opened, entry.opened);
        let (text, _) = first.read_note(&note.id).unwrap();
        let original = notes
            .iter()
            .find(|(name, _, _)| *name == note.id.as_str())
            .unwrap();
        assert_eq!(text, original.1);
    }
}

#[test]
fn first_write_with_name_creates_named_entry_in_one_save() {
    let (_temp, dirs) = scratch();
    let mut store = open(&dirs);
    let note = id("named");
    let outcome = store
        .write_note(&note, "# Named\n", now(), None, Some("todo"))
        .unwrap();
    let WriteOutcome::Written(print) = outcome else {
        panic!("first write did not write: {outcome:?}");
    };
    let on_disk = &disk_index(&dirs).notes[&note];
    assert_eq!(on_disk.name.as_deref(), Some("todo"));
    assert_eq!(on_disk.digest, print.digest);
    // A name passed for an existing entry is ignored.
    store
        .write_note(&note, "# Named again\n", now(), Some(&print), Some("other"))
        .unwrap();
    assert_eq!(disk_index(&dirs).notes[&note].name.as_deref(), Some("todo"));

    // The file already holds the text but has no entry: the entry is created with the name.
    let synced = id("synced");
    fs::write(dirs.note_path(&synced), "# Synced\n").unwrap();
    let outcome = store
        .write_note(&synced, "# Synced\n", now(), None, Some("from-disk"))
        .unwrap();
    assert_eq!(outcome, WriteOutcome::Unchanged);
    let on_disk = &disk_index(&dirs).notes[&synced];
    assert_eq!(on_disk.name.as_deref(), Some("from-disk"));
    assert_eq!(on_disk.title, "Synced");
    assert_eq!(
        names_of(&store),
        pairs(&[("named", "todo"), ("synced", "from-disk")])
    );
}

#[test]
fn reserved_name_is_skipped_for_an_orphan() {
    let (_temp, dirs) = scratch();
    let reserved = vec!["scratch-1".to_string()];
    let mut store = NoteStore::open(dirs.clone(), clock(), &reserved).unwrap().0;
    let orphan = id("orphan");
    fs::write(dirs.note_path(&orphan), "# Orphan\n").unwrap();
    let report = store.reconcile(&reserved).unwrap();
    assert_eq!(report.named, vec![orphan.clone()]);
    assert_eq!(names_of(&store), pairs(&[("orphan", "scratch-2")]));

    // Open names the same way, and case does not matter for a reserved name.
    let (_other_temp, other) = scratch();
    fs::create_dir_all(&other.root).unwrap();
    fs::write(other.note_path(&orphan), "# Orphan\n").unwrap();
    let (store, report) =
        NoteStore::open(other.clone(), clock(), &["SCRATCH-1".to_string()]).unwrap();
    assert_eq!(report.named, vec![orphan]);
    assert_eq!(names_of(&store), pairs(&[("orphan", "scratch-2")]));
    assert!(
        disk_names(&other)
            .iter()
            .all(|(_, name)| name.as_deref() != Some("scratch-1"))
    );
}

#[test]
fn create_named_and_rename_refuse_invalid_and_taken_names() {
    let (_temp, dirs) = scratch();
    let mut store = open(&dirs);
    let plan = id("plan");
    store
        .create_named(&plan, "Plan", "# Plan\n", now())
        .unwrap();

    let other = id("other");
    assert!(matches!(
        store.create_named(&other, "a/b", "text", now()),
        Err(NoteNameError::Invalid(NameError::ForbiddenCharacter('/')))
    ));
    let taken = store
        .create_named(&other, "PLAN", "text", now())
        .unwrap_err();
    assert!(matches!(taken, NoteNameError::Taken(_)));
    assert_eq!(taken.to_string(), "A note named PLAN already exists");
    assert!(!dirs.note_path(&other).exists());
    assert!(matches!(
        store.create_named(&plan, "Fresh", "text", now()),
        Err(NoteNameError::Exists(_))
    ));
    let refused = store
        .write_note(&other, "text", now(), None, Some("plan"))
        .unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::AlreadyExists);
    assert!(!dirs.note_path(&other).exists());

    store
        .create_named(&other, "Other", "# Other\n", now())
        .unwrap();
    assert!(matches!(
        store.rename(&other, "plan"),
        Err(NoteNameError::Taken(_))
    ));
    assert!(matches!(
        store.rename(&other, " "),
        Err(NoteNameError::Invalid(NameError::Empty))
    ));
    assert!(matches!(
        store.rename(&id("missing"), "x"),
        Err(NoteNameError::NotFound(_))
    ));
    store.rename(&other, "OTHER").unwrap();
    store.rename(&plan, "Renamed").unwrap();
    assert_eq!(
        disk_names(&dirs),
        vec![
            ("other".to_string(), Some("OTHER".to_string())),
            ("plan".to_string(), Some("Renamed".to_string())),
        ]
    );
}

#[cfg(unix)]
#[test]
fn rewriting_a_world_readable_note_leaves_it_private() {
    use std::os::unix::fs::PermissionsExt;

    let (_temp, dirs) = scratch();
    let mut store = open(&dirs);
    let note = id("private");
    store
        .write_note(&note, "# Private\n", now(), None, None)
        .unwrap();
    let path = dirs.note_path(&note);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let seen = store.fingerprint(&note).unwrap();

    let outcome = store
        .write_note(&note, "# Private\nmore\n", now(), Some(&seen), None)
        .unwrap();
    assert!(matches!(outcome, WriteOutcome::Written(_)), "{outcome:?}");
    assert_eq!(fs::read(&path).unwrap(), b"# Private\nmore\n");
    let mode = fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn a_write_error_with_the_new_bytes_on_disk_is_a_late_error() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("late.md");
    fs::write(&path, b"new").unwrap();
    let late = settle_write(Err(io::Error::other("sync")), || {
        fs::read(&path).is_ok_and(|on_disk| on_disk == b"new")
    });
    assert!(matches!(late, Ok(Some(_))));
    fs::write(&path, b"old").unwrap();
    let failed = settle_write(Err(io::Error::other("rename")), || {
        fs::read(&path).is_ok_and(|on_disk| on_disk == b"new")
    });
    assert!(failed.is_err());
    assert!(matches!(settle_write(Ok(()), || false), Ok(None)));
}
