//! The notes of a diagram on disk: which exist and whose they are, appending a dated heading
//! atomically, and what a `[[link]]` points at. Real files in a temporary directory.

use std::cell::Cell;
use std::path::Path;

use bongos_diagram_model::{Diagram, DiagramMeta, Node, NodeMeta, NodeType};
use bongos_review_model::FakeClock;
use serde_json::json;
use tempfile::TempDir;

use super::*;

fn write(dir: &Path, relative: &str, text: &str) {
    let path = dir.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn boxed(id: &str, title: &str, note: Option<&str>) -> Node {
    let mut node = Node::new(id, NodeType::Text, 0, 0, 100, 40);
    node.text = Some(format!("# {title}"));
    if let Some(note) = note {
        node.bongos = Some(NodeMeta {
            note: Some(note.to_string()),
            ..NodeMeta::default()
        });
    }
    node
}

fn paths(rows: &[NoteRow]) -> Vec<&str> {
    rows.iter().map(|row| row.path.as_str()).collect()
}

fn entries_of(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn notes_belong_to_the_box_that_names_them_or_whose_id_is_their_file_name() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    write(dir, "notes/flow/a.md", "# Box a\n");
    // Its box never got `bongos.note`: found by its file name.
    write(dir, "notes/flow/b.md", "# Box b\n");
    // Named by its box, outside the diagram's folder.
    write(dir, "notes/custom.md", "# Custom\n");
    // No box has it.
    write(dir, "notes/flow/gone.md", "# Gone\n");
    // Kept by a regenerate, whose box is gone.
    write(dir, "notes/old.md", "# Old\n");
    // Not the diagram's at all.
    write(dir, "notes/other.md", "# Other\n");
    write(dir, "notes/flow/.hidden.md", "# Hidden\n");
    write(dir, "notes/flow/readme.txt", "not a note");

    let mut diagram = Diagram {
        nodes: vec![
            boxed("a", "Alpha", Some("notes/flow/a.md")),
            boxed("b", "Beta", None),
            boxed("c", "Gamma", Some("notes/custom.md")),
            // Names a note that is not there, and has none by its file name either.
            boxed("d", "Delta", Some("notes/flow/missing.md")),
        ],
        ..Diagram::default()
    };
    diagram.bongos = Some(DiagramMeta::default());
    diagram.bongos.as_mut().unwrap().extra.insert(
        "unattached".to_string(),
        json!(["notes/old.md", "notes/not-there.md"]),
    );

    let found = read_notes(dir, "flow", &diagram);
    let groups: Vec<(&str, &str, Vec<&str>)> = found
        .boxes
        .iter()
        .map(|group| {
            (
                group.box_id.as_str(),
                group.title.as_str(),
                paths(&group.notes),
            )
        })
        .collect();
    assert_eq!(
        groups,
        [
            ("a", "Alpha", vec!["notes/flow/a.md"]),
            ("b", "Beta", vec!["notes/flow/b.md"]),
            ("c", "Gamma", vec!["notes/custom.md"]),
        ]
    );
    assert_eq!(
        paths(&found.unattached),
        ["notes/flow/gone.md", "notes/old.md"]
    );
    assert_eq!(found.unattached[1].title, "Old");
    assert_eq!(found.total(), 5);

    // The badge counts are the side list's entries.
    for id in ["a", "b", "c", "d", "nobody"] {
        assert_eq!(found.count(id), found.of_box(id).len(), "{id}");
    }
    assert_eq!(found.counts().get("b"), Some(&1));
    assert_eq!(found.counts().get("d"), None);
    assert_eq!(found.note_of("b"), Some("notes/flow/b.md"));
    assert_eq!(found.note_of("d"), None);

    // No notes folder at all.
    let empty = TempDir::new().unwrap();
    assert_eq!(
        read_notes(empty.path(), "flow", &diagram),
        DiagramNotes::default()
    );
}

#[test]
fn a_box_with_two_notes_counts_both() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    write(dir, "notes/flow/a.md", "# By name\n");
    write(dir, "notes/elsewhere.md", "# Elsewhere\n");
    let diagram = Diagram {
        nodes: vec![boxed("a", "Alpha", Some("notes/elsewhere.md"))],
        ..Diagram::default()
    };
    let found = read_notes(dir, "flow", &diagram);
    assert_eq!(found.count("a"), 2);
    assert_eq!(
        paths(found.of_box("a")),
        ["notes/elsewhere.md", "notes/flow/a.md"]
    );
    assert_eq!(found.total(), 2);
}

#[test]
fn the_target_of_a_note_is_the_one_there_or_a_new_one_by_the_box_id() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let plain = boxed("a", "A", None);
    assert_eq!(
        target_of(dir, "flow", &plain),
        Target::New("notes/flow/a.md".to_string())
    );
    // A note by the id that no canvas names is the box's.
    write(dir, "notes/flow/a.md", "# A\n");
    assert_eq!(
        target_of(dir, "flow", &plain),
        Target::Existing("notes/flow/a.md".to_string())
    );
    // The note the box names wins when it is there.
    write(dir, "notes/mine.md", "# Mine\n");
    let named = boxed("a", "A", Some("notes/mine.md"));
    assert_eq!(
        target_of(dir, "flow", &named),
        Target::Existing("notes/mine.md".to_string())
    );
    // A named note that is gone is not followed.
    let gone = boxed("z", "Z", Some("notes/gone.md"));
    assert_eq!(
        target_of(dir, "flow", &gone),
        Target::New("notes/flow/z.md".to_string())
    );
    // A path that leaves the task is no note.
    assert_eq!(note_file(dir, "../x.md"), None);
    assert_eq!(note_file(dir, "/etc/passwd"), None);
    assert_eq!(note_file(dir, ""), None);
    assert!(note_file(dir, "notes/a.md").is_some());
    assert!(valid_box_id("validate"));
    for bad in ["", ".hidden", "a/b", "a\\b", "a:b", "a\nb"] {
        assert!(!valid_box_id(bad), "{bad:?}");
    }
}

#[test]
fn appending_a_heading_keeps_the_note_and_its_line_endings() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let clock = FakeClock::at_unix_seconds(951_782_400);
    write(dir, "lf.md", "# T\nbody\n");
    write(dir, "crlf.md", "# T\r\nbody\r\n");

    let lf = append_heading(&dir.join("lf.md"), &clock, &|| Ok(())).unwrap();
    assert_eq!(lf.text, "# T\nbody\n\n## 2000-02-29\n\n");
    assert_eq!(std::fs::read_to_string(dir.join("lf.md")).unwrap(), lf.text);
    assert_eq!(lf.text.get(lf.cursor..), Some("\n"));
    assert_eq!(row_and_column(&lf.text, lf.cursor), (4, 0));

    let crlf = append_heading(&dir.join("crlf.md"), &clock, &|| Ok(())).unwrap();
    assert_eq!(crlf.text, "# T\r\nbody\r\n\r\n## 2000-02-29\r\n\r\n");
    assert_eq!(
        std::fs::read(dir.join("crlf.md")).unwrap(),
        crlf.text.as_bytes()
    );
    assert!(!crlf.text.replace("\r\n", "").contains('\n'));

    // Nothing but the two notes is left behind: no temporary file.
    assert_eq!(entries_of(dir), ["crlf.md", "lf.md"]);
}

#[test]
fn an_append_that_cannot_be_written_leaves_the_note_and_the_folder_as_they_were() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let clock = FakeClock::at_unix_seconds(0);
    write(dir, "n.md", "# T\nbody\n");

    // The write fails right before the rename.
    let failed = append_heading(&dir.join("n.md"), &clock, &|| {
        Err(std::io::Error::other("disk is full"))
    });
    assert!(failed.unwrap_err().to_string().contains("disk is full"));
    assert_eq!(
        std::fs::read_to_string(dir.join("n.md")).unwrap(),
        "# T\nbody\n"
    );
    assert_eq!(entries_of(dir), ["n.md"]);

    // A note that is not text is never replaced.
    std::fs::write(dir.join("bin.md"), [0xff, 0xfe, 0x00]).unwrap();
    assert!(append_heading(&dir.join("bin.md"), &clock, &|| Ok(())).is_err());
    assert_eq!(
        std::fs::read(dir.join("bin.md")).unwrap(),
        [0xff, 0xfe, 0x00]
    );

    // A note that is gone is not made by an append.
    assert!(append_heading(&dir.join("missing.md"), &clock, &|| Ok(())).is_err());
    assert!(!dir.join("missing.md").exists());
    assert_eq!(entries_of(dir), ["bin.md", "n.md"]);
}

#[test]
fn a_line_an_agent_appends_during_the_write_is_kept() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let clock = FakeClock::at_unix_seconds(951_782_400);
    write(dir, "n.md", "# T\nbody\n");
    let note = dir.join("n.md");

    // The agent's write lands once, between our read and our rename.
    let wrote = Cell::new(false);
    let appended = append_heading(&note, &clock, &|| {
        if !wrote.replace(true) {
            std::fs::write(&note, "# T\nbody\nthe agent was here\n")?;
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(
        appended.text,
        "# T\nbody\nthe agent was here\n\n## 2000-02-29\n\n"
    );
    assert_eq!(std::fs::read_to_string(&note).unwrap(), appended.text);
    assert_eq!(appended.text.matches("## 2000-02-29").count(), 1);
    assert_eq!(entries_of(dir), ["n.md"]);

    // A writer that never stops is given up on after a few tries, leaving its text whole.
    let tries = Cell::new(0);
    let error = append_heading(&note, &clock, &|| {
        tries.set(tries.get() + 1);
        let mut text = std::fs::read_to_string(&note)?;
        text.push_str("more\n");
        std::fs::write(&note, text)
    })
    .unwrap_err();
    assert!(error.to_string().contains("changed"), "{error}");
    assert_eq!(tries.get(), APPEND_TRIES);
    let left = std::fs::read_to_string(&note).unwrap();
    assert!(left.ends_with("more\n"));
    assert_eq!(left.matches("## 2000-02-29").count(), 1, "{left}");
    assert_eq!(entries_of(dir), ["n.md"]);
}

#[test]
fn links_resolve_to_a_box_by_id_or_by_a_unique_title() {
    let diagram = Diagram {
        nodes: vec![
            boxed("validate", "Check input", None),
            boxed("save", "Save", None),
            boxed("twin-1", "Twin", None),
            boxed("twin-2", "twin", None),
            boxed("Save", "Other", None),
        ],
        ..Diagram::default()
    };
    assert_eq!(
        resolve_link(&diagram, "validate").as_deref(),
        Some("validate")
    );
    assert_eq!(
        resolve_link(&diagram, " validate ").as_deref(),
        Some("validate")
    );
    // An id wins over a title; a title is found without case; two titles are no answer.
    assert_eq!(resolve_link(&diagram, "Save").as_deref(), Some("Save"));
    assert_eq!(
        resolve_link(&diagram, "check input").as_deref(),
        Some("validate")
    );
    assert_eq!(resolve_link(&diagram, "Twin"), None);
    assert_eq!(resolve_link(&diagram, "nowhere"), None);
    assert_eq!(resolve_link(&diagram, ""), None);

    let text = "see [[validate]] and\n[[nowhere]]";
    let at = text.find("[[validate").unwrap();
    assert_eq!(link_at(text, at).as_deref(), Some("validate"));
    assert_eq!(link_at(text, at + 5).as_deref(), Some("validate"));
    assert_eq!(link_at(text, at + "[[validate]]".len()), None);
    assert_eq!(link_at(text, 0), None);
    assert_eq!(row_and_column("ab\ncd\n", 4), (1, 1));
    assert_eq!(row_and_column("ab", 99), (0, 2));
}

#[test]
fn sticky_the_first_makes_the_folder_and_read_notes_gives_it_to_its_node() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let sticky = create_sticky(dir, "flow", &[]).unwrap();
    assert_eq!(sticky.id, "sticky-1");
    assert_eq!(sticky.path, "notes/flow/sticky-1.md");
    assert_eq!(
        std::fs::read_to_string(dir.join(&sticky.path)).unwrap(),
        "# Sticky 1\ndiagram: diagrams/flow.canvas \u{b7} box: sticky-1\n"
    );
    assert_eq!(entries_of(&dir.join("notes/flow")), ["sticky-1.md"]);

    let mut node = Node::new("sticky-1", NodeType::File, 0, 0, 200, 120);
    node.file = Some(sticky.path);
    let diagram = Diagram {
        nodes: vec![node],
        ..Diagram::default()
    };
    let found = read_notes(dir, "flow", &diagram);
    assert_eq!(paths(found.of_box("sticky-1")), ["notes/flow/sticky-1.md"]);
    assert!(found.unattached.is_empty());
}

#[test]
fn sticky_numbers_go_past_the_highest_listed_file_and_box_id() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    write(dir, "notes/flow/sticky-4.md", "# Four\n");
    write(dir, "notes/flow/sticky-x.md", "# Not a number\n");
    write(dir, "notes/other/sticky-9.md", "# Another diagram\n");
    let made = create_sticky(dir, "flow", &[]).unwrap();
    assert_eq!(made.id, "sticky-5");
    // A box id whose file is gone still holds its number: the new node must not take its id.
    let made = create_sticky(dir, "flow", &["sticky-7".to_string()]).unwrap();
    assert_eq!(made.id, "sticky-8");
    assert_eq!(
        read_text(&dir.join("notes/flow/sticky-4.md")).unwrap(),
        "# Four\n"
    );
}

#[test]
fn sticky_a_file_written_after_the_listing_is_kept_and_the_next_number_is_taken() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    write(dir, "notes/flow/sticky-1.md", "# One\n");
    let agent = "# The agent's note\nwritten between the listing and the write\n";
    let made = create_sticky_with(
        dir,
        "flow",
        &[],
        &|| {
            std::fs::write(dir.join("notes/flow/sticky-2.md"), agent)?;
            Ok(())
        },
        &|path, bytes| crate::write_new::write_new(path, bytes),
    )
    .unwrap();
    assert_eq!(made.id, "sticky-3");
    assert_eq!(made.path, "notes/flow/sticky-3.md");
    assert_eq!(
        std::fs::read(dir.join("notes/flow/sticky-2.md")).unwrap(),
        agent.as_bytes()
    );
    assert_eq!(
        entries_of(&dir.join("notes/flow")),
        ["sticky-1.md", "sticky-2.md", "sticky-3.md"],
        "no temporary file is left"
    );
}

#[test]
fn sticky_a_failed_write_leaves_no_note_and_no_temporary_file() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let failed = create_sticky_with(dir, "flow", &[], &|| Ok(()), &|path, bytes| {
        crate::write_new::write_new_with(path, bytes, |_, _| {
            Err(std::io::Error::new(
                std::io::ErrorKind::StorageFull,
                "disk full",
            ))
        })
    });
    assert_eq!(failed.unwrap_err().kind(), std::io::ErrorKind::StorageFull);
    assert!(entries_of(&dir.join("notes/flow")).is_empty());
}
