use std::cell::Cell;
use std::fs;
use std::io;
use std::path::Path;

use bongos_work_model::notes::default_note;

use crate::ops::{move_note, move_note_with, rename_file, trash};
use crate::{LinkKind, NoteKind, NoteLink, add_link, create_note, rename_title, scan, set_default};

fn file_name(path: &Path) -> String {
    path.file_name()
        .expect("file name")
        .to_string_lossy()
        .into_owned()
}

#[test]
fn first_note_is_task_md_and_default() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    let path = create_note(dir, "Anything at all", &[], false).expect("create");
    assert_eq!(file_name(&path), "task.md");
    assert_eq!(
        fs::read_to_string(&path).expect("read"),
        "# Anything at all\n\n"
    );
    assert_eq!(default_note(dir), Some(path));
    let manifest = fs::read_to_string(dir.join("notes/.notes.toml")).expect("manifest");
    assert!(manifest.contains("default = \"task.md\""), "{manifest}");
    assert_eq!(scan(dir).entries.len(), 1);
}

#[test]
fn second_note_gets_a_slug() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    create_note(dir, "First", &[], false).expect("first");
    let path = create_note(dir, "Design: the Big Idea!", &[], false).expect("second");
    assert_eq!(file_name(&path), "design-the-big-idea.md");
    assert_eq!(
        file_name(&create_note(dir, "???", &[], false).expect("third")),
        "note.md"
    );
}

#[test]
fn clashes_with_file_trash_and_key_get_a_suffix() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    create_note(dir, "First", &[], false).expect("first");
    let notes = dir.join("notes");
    let a = create_note(dir, "Plan", &[], false).expect("a");
    let b = create_note(dir, "Plan", &[], false).expect("b");
    assert_eq!(file_name(&a), "plan.md");
    assert_eq!(file_name(&b), "plan-2.md");

    fs::create_dir_all(notes.join(".trash")).expect("trash");
    fs::write(notes.join(".trash/old.md"), "x").expect("trashed");
    let c = create_note(dir, "Old", &[], false).expect("c");
    assert_eq!(file_name(&c), "old-2.md");

    let keys = vec!["keyed.md".to_string()];
    let d = create_note(dir, "Keyed", &keys, false).expect("d");
    assert_eq!(file_name(&d), "keyed-2.md");
}

#[test]
fn project_first_note_is_project_md() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    let path = create_note(dir, "Overview", &[], true).expect("create");
    assert_eq!(file_name(&path), "project.md");
    assert_eq!(default_note(dir), Some(path));
}

#[test]
fn rename_changes_heading_and_keeps_body_and_path() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("n.md");
    let body = "intro line\r\n  ## Old title ##\r\nbody \u{e9}\n\n# later heading\n\u{ff}end";
    fs::write(&path, body).expect("write");
    rename_title(&path, "New title").expect("rename");
    let expected = body.replace("  ## Old title ##", "  ## New title");
    assert_eq!(fs::read(&path).expect("read"), expected.into_bytes());
    let names: Vec<_> = fs::read_dir(temp.path())
        .expect("dir")
        .map(|entry| file_name(&entry.expect("entry").path()))
        .collect();
    assert_eq!(names, vec!["n.md".to_string()]);

    let long = temp.path().join("long.md");
    fs::write(&long, format!("# {}\r\nrest\n", "x".repeat(70 * 1024))).expect("write");
    rename_title(&long, "Short").expect("rename long");
    assert_eq!(
        fs::read_to_string(&long).expect("read"),
        "# Short\r\nrest\n"
    );
}

#[test]
fn rename_adds_a_heading_when_none() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("n.md");
    fs::write(&path, "just text\n#not-a-heading\n").expect("write");
    rename_title(&path, "Added").expect("rename");
    assert_eq!(
        fs::read_to_string(&path).expect("read"),
        "# Added\n\njust text\n#not-a-heading\n"
    );
}

#[test]
fn add_link_writes_a_cat_readable_record() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    let link = NoteLink {
        schema: 1,
        url: "https://www.notion.so/Spec-123".to_string(),
        title: "Spec".to_string(),
        kind: Some(LinkKind::Page),
        added: None,
        extra: toml::Table::new(),
    };
    let path = add_link(dir, &link, &[]).expect("add");
    assert_eq!(file_name(&path), "spec.link.toml");
    let text = fs::read_to_string(&path).expect("read");
    assert!(
        text.contains("url = \"https://www.notion.so/Spec-123\""),
        "{text}"
    );
    assert_eq!(NoteLink::parse(&text).expect("parse"), link);
    let again = add_link(dir, &link, &[]).expect("again");
    assert_eq!(file_name(&again), "spec-2.link.toml");
    assert_eq!(scan(dir).entries.len(), 2);
}

#[test]
fn set_default_keeps_unparsable_manifest() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    fs::create_dir_all(dir.join("notes")).expect("notes dir");
    let manifest = dir.join("notes/.notes.toml");
    let original = b"default = [not toml\nkeep = \"me\"\n";
    fs::write(&manifest, original).expect("write");
    assert!(set_default(dir, Some("a.md")).is_err());
    assert_eq!(fs::read(&manifest).expect("read"), original);
    assert!(create_note(dir, "First", &[], false).is_err());
    assert_eq!(fs::read(&manifest).expect("read"), original);
}

#[test]
fn crash_before_manifest_still_resolves_default() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    let path = create_note(dir, "Crashy", &[], false).expect("create");
    fs::remove_file(dir.join("notes/.notes.toml")).expect("remove manifest");
    assert_eq!(default_note(dir), Some(path));
}

fn write_note(dir: &Path, name: &str, text: &str) {
    fs::create_dir_all(dir.join("notes")).expect("notes dir");
    fs::write(dir.join("notes").join(name), text).expect("write note");
}

#[test]
fn trash_keeps_bytes_and_never_overwrites_tests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    write_note(dir, "a.md", "# One\n\nfirst bytes\n");
    let first = trash(dir, "a.md").expect("trash first");
    assert_eq!(first, dir.join("notes/.trash/a.md"));
    assert!(!dir.join("notes/a.md").exists());

    write_note(dir, "a.md", "# Two\n\nsecond bytes\n");
    let second = trash(dir, "a.md").expect("trash second");
    assert_eq!(second, dir.join("notes/.trash/a-2.md"));
    assert_eq!(
        fs::read_to_string(&first).expect("first"),
        "# One\n\nfirst bytes\n"
    );
    assert_eq!(
        fs::read_to_string(&second).expect("second"),
        "# Two\n\nsecond bytes\n"
    );
    assert!(scan(dir).entries.is_empty());
}

#[test]
fn trash_pulled_page_moves_sidecar_tests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    write_note(dir, "page.md", "# Page\n");
    let sidecar = "url = \"https://www.notion.so/Page-1\"\n";
    write_note(dir, ".page.md.notion.toml", sidecar);
    assert!(matches!(
        scan(dir).entries[0].kind,
        NoteKind::NotionLocal { .. }
    ));
    let trashed = trash(dir, "page.md").expect("trash");
    assert_eq!(trashed, dir.join("notes/.trash/page.md"));
    assert!(!dir.join("notes/.page.md.notion.toml").exists());
    assert_eq!(
        fs::read_to_string(dir.join("notes/.trash/.page.md.notion.toml")).expect("sidecar"),
        sidecar
    );
    assert!(scan(dir).entries.is_empty());
}

#[test]
fn trash_removes_a_link_record_tests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    let link = NoteLink {
        schema: 1,
        url: "https://example.com/spec".to_string(),
        title: "Spec".to_string(),
        kind: None,
        added: None,
        extra: toml::Table::new(),
    };
    let path = add_link(dir, &link, &[]).expect("add");
    let bytes = fs::read(&path).expect("read");
    assert_eq!(scan(dir).entries.len(), 1);
    let trashed = trash(dir, "spec.link.toml").expect("trash");
    assert!(scan(dir).entries.is_empty());
    assert!(!path.exists());
    assert_eq!(trashed, dir.join("notes/.trash/spec.link.toml"));
    assert_eq!(fs::read(&trashed).expect("trashed"), bytes);
}

#[test]
fn rename_file_carries_sidecars_and_default_tests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    let original = create_note(dir, "First", &[], false).expect("create");
    let sidecar = "url = \"https://www.notion.so/First-1\"\n";
    write_note(dir, ".task.md.notion.toml", sidecar);
    write_note(dir, "taken.md", "# Taken\n");

    for bad in ["a/b.md", ".hidden.md", "plain.txt", ".md", "taken.md"] {
        assert!(rename_file(dir, "task.md", bad).is_err(), "{bad}");
    }
    assert!(original.exists());
    assert_eq!(
        fs::read_to_string(dir.join("notes/taken.md")).expect("taken"),
        "# Taken\n"
    );

    let renamed = rename_file(dir, "task.md", "renamed.md").expect("rename");
    assert_eq!(renamed, dir.join("notes/renamed.md"));
    assert!(!original.exists());
    assert_eq!(fs::read_to_string(&renamed).expect("read"), "# First\n\n");
    assert!(!dir.join("notes/.task.md.notion.toml").exists());
    assert_eq!(
        fs::read_to_string(dir.join("notes/.renamed.md.notion.toml")).expect("sidecar"),
        sidecar
    );
    assert_eq!(default_note(dir), Some(renamed));
}

#[test]
fn move_to_empty_project_creates_notes_tests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let src = temp.path().join("task");
    let dst = temp.path().join("project");
    fs::create_dir_all(&dst).expect("project dir");
    write_note(&src, "idea.md", "# Idea\n");
    write_note(&src, ".idea.md.notion.toml", "url = \"u\"\n");
    let moved = move_note(&src, "idea.md", &dst, &[]).expect("move");
    assert_eq!(moved, dst.join("notes/idea.md"));
    assert_eq!(fs::read_to_string(&moved).expect("read"), "# Idea\n");
    assert!(dst.join("notes/.idea.md.notion.toml").exists());
    assert!(!src.join("notes/idea.md").exists());
    assert!(!src.join("notes/.idea.md.notion.toml").exists());
}

#[test]
fn move_to_taken_name_gets_suffix_tests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let src = temp.path().join("task");
    let dst = temp.path().join("project");
    write_note(&src, "plan.md", "# Moved\n");
    write_note(&dst, "plan.md", "# Kept\n");
    let keys = vec!["plan-2.md".to_string()];
    let moved = move_note(&src, "plan.md", &dst, &keys).expect("move");
    assert_eq!(moved, dst.join("notes/plan-3.md"));
    assert_eq!(fs::read_to_string(&moved).expect("moved"), "# Moved\n");
    assert_eq!(
        fs::read_to_string(dst.join("notes/plan.md")).expect("kept"),
        "# Kept\n"
    );
    assert!(!dst.join("notes/plan-2.md").exists());
}

#[test]
fn moved_default_leaves_source_with_none_tests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let src = temp.path().join("task");
    let dst = temp.path().join("project");
    create_note(&src, "Main", &[], false).expect("create");
    create_note(&src, "Other", &[], false).expect("other");
    write_note(&src, "project.md", "# Fallback\n");
    assert_eq!(default_note(&src), Some(src.join("notes/task.md")));
    move_note(&src, "task.md", &dst, &[]).expect("move");
    assert_eq!(default_note(&src), None);
    let manifest = fs::read_to_string(src.join("notes/.notes.toml")).expect("manifest");
    assert!(manifest.contains("default = \"\""), "{manifest}");
}

#[test]
fn cross_device_copy_keeps_source_until_synced_tests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let src = temp.path().join("task");
    let dst = temp.path().join("project");
    let bytes = "# Far\n\nbody\n";
    write_note(&src, "far.md", bytes);
    let calls = Cell::new(0);
    let rename = |from: &Path, to: &Path| -> io::Result<()> {
        calls.set(calls.get() + 1);
        assert!(from.exists(), "source must still exist when renaming");
        assert_eq!(fs::read(to).expect("reserved target").len(), 0);
        Err(io::Error::from(io::ErrorKind::CrossesDevices))
    };
    let moved = move_note_with(&src, "far.md", &dst, &[], &rename).expect("move");
    assert_eq!(calls.get(), 1);
    assert!(!src.join("notes/far.md").exists());
    assert_eq!(fs::read_to_string(&moved).expect("moved"), bytes);
}

#[test]
fn cross_device_copy_keeps_both_when_the_source_changes_tests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let src = temp.path().join("task");
    let dst = temp.path().join("project");
    write_note(&src, "far.md", "# Far\n");
    let written = "# Far\n\nwritten by someone else during the move\n";
    let rename = |from: &Path, _: &Path| -> io::Result<()> {
        fs::write(from, written).expect("concurrent write");
        Err(io::Error::from(io::ErrorKind::CrossesDevices))
    };
    let result = move_note_with(&src, "far.md", &dst, &[], &rename);
    assert!(result.is_err(), "{result:?}");
    assert_eq!(
        fs::read_to_string(src.join("notes/far.md")).expect("source kept"),
        written
    );
    assert!(dst.join("notes/far.md").exists(), "the copy is kept too");
}
