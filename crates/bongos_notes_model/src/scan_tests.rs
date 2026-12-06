use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::{NoteKind, scan};

fn write(dir: &Path, relative: &str, text: &str) {
    let path = dir.join(relative);
    fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
    fs::write(path, text).expect("write file");
}

fn kinds(dir: &Path) -> Vec<(String, NoteKind)> {
    scan(dir)
        .entries
        .into_iter()
        .map(|entry| (entry.path, entry.kind))
        .collect()
}

#[test]
fn scan_finds_every_kind_and_skips_hidden() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    write(dir, "notes/plain.md", "# Plain title\nbody");
    write(dir, "notes/pulled.md", "# Pulled\n");
    write(
        dir,
        "notes/.pulled.md.notion.toml",
        "url = \"https://www.notion.so/Pulled-123\"\n",
    );
    write(
        dir,
        "notes/page.link.toml",
        "url = \"https://www.notion.so/Page-1\"\ntitle = \"A page\"\n",
    );
    write(
        dir,
        "notes/db.link.toml",
        "url = \"https://www.notion.so/db?v=9\"\ntitle = \"A db\"\n",
    );
    write(
        dir,
        "notes/web.link.toml",
        "url = \"https://example.com/x\"\ntitle = \"Web\"\n",
    );
    write(dir, "notes/.trash/old.md", "# Old\n");
    write(dir, "notes/.hidden.md", "# Hidden\n");
    write(dir, "notes/.notes.toml", "schema = 1\n");
    write(dir, "notes/image.png", "x");
    write(dir, "notes/broken.link.toml", "not = [valid");
    assert_eq!(
        kinds(dir),
        vec![
            ("notes/db.link.toml".to_string(), NoteKind::NotionDatabase),
            ("notes/page.link.toml".to_string(), NoteKind::NotionPage),
            ("notes/plain.md".to_string(), NoteKind::Text),
            (
                "notes/pulled.md".to_string(),
                NoteKind::NotionLocal {
                    url: "https://www.notion.so/Pulled-123".to_string()
                }
            ),
            ("notes/web.link.toml".to_string(), NoteKind::Link),
        ]
    );
    let listing = scan(dir);
    assert_eq!(listing.entries[2].title, "Plain title");
    assert_eq!(listing.entries[1].title, "A page");
}

#[test]
fn scan_gives_a_subfolder_note_its_group() {
    let temp = tempfile::tempdir().expect("tempdir");
    write(temp.path(), "notes/design/x.md", "no heading here");
    write(temp.path(), "notes/top.md", "# Top\n");
    let listing = scan(temp.path());
    let sub = &listing.entries[0];
    assert_eq!(sub.path, "notes/design/x.md");
    assert_eq!(sub.group.as_deref(), Some("design"));
    assert_eq!(sub.title, "x");
    assert_eq!(listing.entries[1].group, None);
}

#[test]
fn scan_of_a_missing_folder_is_empty() {
    let temp = tempfile::tempdir().expect("tempdir");
    assert!(scan(temp.path()).entries.is_empty());
}

#[test]
fn scan_marks_the_default_note_and_reads_modified() {
    let temp = tempfile::tempdir().expect("tempdir");
    write(temp.path(), "notes/task.md", "# T\n");
    write(temp.path(), "notes/other.md", "# O\n");
    let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let file = fs::File::options()
        .write(true)
        .open(temp.path().join("notes/other.md"))
        .expect("open");
    file.set_modified(base).expect("set mtime");
    let listing = scan(temp.path());
    let other = &listing.entries[0];
    assert_eq!(other.modified, base);
    assert!(!other.is_default);
    assert!(listing.entries[1].is_default);
    write(
        temp.path(),
        "notes/.notes.toml",
        "schema = 1\ndefault = \"\"\n",
    );
    assert!(
        scan(temp.path())
            .entries
            .iter()
            .all(|entry| !entry.is_default)
    );
}
