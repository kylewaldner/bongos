use std::fs;
use std::path::Path;

use bongos_work_model::notes::default_note;

use crate::{LinkKind, NoteLink, add_link, create_note, rename_title, scan, set_default};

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
