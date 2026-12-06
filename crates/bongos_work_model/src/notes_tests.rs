use std::fs;
use std::path::Path;

use tempfile::TempDir;

use crate::notes::{NotesManifest, default_note, is_notes_private, note_title};

fn write(dir: &Path, relative: &str, text: &str) {
    let path = dir.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

#[test]
fn note_title_reads_any_heading_level_after_blank_lines() {
    assert_eq!(note_title("# One\n"), Some("One".to_string()));
    assert_eq!(
        note_title("\n\n  \n### Three ###\ntext"),
        Some("Three".to_string())
    );
    assert_eq!(note_title("###### Six"), Some("Six".to_string()));
    assert_eq!(note_title("#"), None);
}

#[test]
fn note_title_is_none_without_a_heading() {
    assert_eq!(note_title(""), None);
    assert_eq!(note_title("plain text\n#tag\n####### seven\n"), None);
}

#[test]
fn note_title_ignores_a_heading_past_64_kib() {
    let filler = "a".repeat(65536);
    assert_eq!(note_title(&format!("{filler}\n# Late\n")), None);
    let multibyte = format!("{}\n# Late\n", "é".repeat(40000));
    assert_eq!(note_title(&multibyte), None);
    assert_eq!(
        note_title(&format!("# Early\n{filler}")),
        Some("Early".to_string())
    );
}

#[test]
fn manifest_round_trip_keeps_unknown_keys() {
    let manifest =
        NotesManifest::parse("schema = 1\ndefault = \"a.md\"\nfuture = \"x\"\n").unwrap();
    assert_eq!(manifest.default.as_deref(), Some("a.md"));
    let again = NotesManifest::parse(&manifest.to_toml_string().unwrap()).unwrap();
    assert_eq!(again, manifest);
    assert_eq!(
        again.extra.get("future").and_then(|value| value.as_str()),
        Some("x")
    );
}

#[test]
fn default_note_resolution() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    assert_eq!(default_note(dir), None);

    write(dir, "notes/project.md", "# P");
    assert_eq!(default_note(dir), Some(dir.join("notes/project.md")));

    write(dir, "notes/task.md", "# T");
    assert_eq!(default_note(dir), Some(dir.join("notes/task.md")));

    write(dir, "notes/other.md", "# O");
    write(dir, "notes/.notes.toml", "default = \"other.md\"\n");
    assert_eq!(default_note(dir), Some(dir.join("notes/other.md")));

    write(dir, "notes/.notes.toml", "default = \"\"\n");
    assert_eq!(default_note(dir), None);
}

#[test]
fn default_note_falls_back_when_the_manifest_names_a_missing_file() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    write(dir, "notes/.notes.toml", "default = \"gone.md\"\n");
    assert_eq!(default_note(dir), None);

    write(dir, "notes/project.md", "# P");
    assert_eq!(default_note(dir), Some(dir.join("notes/project.md")));

    write(dir, "notes/task.md", "# T");
    assert_eq!(default_note(dir), Some(dir.join("notes/task.md")));

    write(dir, "notes/.notes.toml", "default = \"../notes/task.md\"\n");
    write(dir, "notes/project.md", "# P");
    fs::remove_file(dir.join("notes/task.md")).unwrap();
    assert_eq!(default_note(dir), Some(dir.join("notes/project.md")));
}

#[test]
fn notes_private_paths() {
    assert!(is_notes_private(Path::new("notes/.trash/x.md")));
    assert!(is_notes_private(Path::new("notes/.notes.toml")));
    assert!(is_notes_private(Path::new("notes/.a.md.notion.toml")));
    assert!(!is_notes_private(Path::new("notes/a.md")));
    assert!(!is_notes_private(Path::new("docs/.x")));
    assert!(!is_notes_private(Path::new("notes")));
    assert!(!is_notes_private(Path::new("notes/sub/a.md")));
}
