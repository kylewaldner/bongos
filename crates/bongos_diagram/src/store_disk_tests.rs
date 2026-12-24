//! The diagram files on disk: listing, the edits, and the compare before rename of a write, against
//! real files in a temporary directory.

use std::cell::Cell;
use std::io;
use std::path::Path;

use bongos_diagram_model::{Diagram, DiagramMeta, Node, NodeMeta, NodeType, parse, render};
use tempfile::TempDir;

use super::disk::{
    WRITE_RETRIES, WriteFailure, canvas_path, diagrams_dir, list, load, slug_of, write_edits,
};
use super::edit::{DiagramEdit, EditError, apply};

pub(crate) fn node(id: &str, x: i64, note: Option<&str>) -> Node {
    let mut node = Node::new(id, NodeType::Text, x, 0, 100, 40);
    node.text = Some(format!("# Box {id}"));
    if let Some(note) = note {
        node.bongos = Some(NodeMeta {
            note: Some(note.to_string()),
            ..NodeMeta::default()
        });
    }
    node
}

pub(crate) fn diagram_text(title: &str, nodes: Vec<Node>) -> String {
    render(&Diagram {
        nodes,
        bongos: Some(DiagramMeta {
            title: Some(title.to_string()),
            ..DiagramMeta::default()
        }),
        ..Diagram::default()
    })
}

fn read(path: &Path) -> Diagram {
    parse("test", &std::fs::read_to_string(path).unwrap()).unwrap()
}

fn x_of(diagram: &Diagram, id: &str) -> i64 {
    let node = diagram.nodes.iter().find(|node| node.id == id).unwrap();
    node.x.as_i64().unwrap()
}

fn nudge(id: &str, dx: i64) -> DiagramEdit {
    DiagramEdit::Nudge {
        id: id.to_string(),
        dx,
        dy: 0,
    }
}

fn no_hook() -> io::Result<()> {
    Ok(())
}

/// A task directory holding the diagram `flow` with the boxes `a` (x 0) and `b` (x 100).
fn seeded() -> (TempDir, std::path::PathBuf) {
    let temp = TempDir::new().unwrap();
    let path = canvas_path(temp.path(), "flow");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text = diagram_text("Flow", vec![node("a", 0, None), node("b", 100, None)]);
    std::fs::write(&path, text).unwrap();
    (temp, path)
}

#[test]
fn an_outside_edit_between_load_and_write_is_kept_and_the_nudge_applied() {
    let (_temp, path) = seeded();
    let loaded = load(&path).unwrap().unwrap();
    assert_eq!(x_of(&loaded, "b"), 100);

    // Another tool moves `b` after the diagram was loaded.
    let mut outside = loaded;
    apply(&mut outside, &nudge("b", 7)).unwrap();
    std::fs::write(&path, render(&outside)).unwrap();

    let written = write_edits(&path, &[nudge("a", 10)], &no_hook).unwrap();
    assert!(written.wrote);
    let on_disk = read(&path);
    assert_eq!(x_of(&on_disk, "a"), 10, "the nudge is applied");
    assert_eq!(x_of(&on_disk, "b"), 107, "the outside edit is kept");
}

#[test]
fn a_change_during_the_write_is_kept_and_the_edit_applied_again() {
    let (_temp, path) = seeded();
    let changed = Cell::new(false);
    let hook = || {
        if !changed.replace(true) {
            let mut outside = read(&path);
            apply(&mut outside, &nudge("b", 1)).unwrap();
            std::fs::write(&path, render(&outside))?;
        }
        Ok(())
    };
    let written = write_edits(&path, &[nudge("a", 10)], &hook).unwrap();
    assert_eq!(written.attempts, 2);
    let on_disk = read(&path);
    assert_eq!((x_of(&on_disk, "a"), x_of(&on_disk, "b")), (10, 101));
}

#[test]
fn a_file_that_keeps_changing_is_refused_and_left_as_the_outside_wrote_it() {
    let (_temp, path) = seeded();
    let count = Cell::new(0);
    let hook = || {
        count.set(count.get() + 1);
        let mut outside = read(&path);
        apply(&mut outside, &nudge("b", 1)).unwrap();
        std::fs::write(&path, render(&outside))
    };
    let result = write_edits(&path, &[nudge("a", 10)], &hook);
    assert_eq!(result, Err(WriteFailure::Contended));
    assert_eq!(
        count.get(),
        WRITE_RETRIES + 1,
        "tried once, then three more times"
    );
    let on_disk = read(&path);
    assert_eq!(x_of(&on_disk, "a"), 0, "the edit is not written");
    assert_eq!(x_of(&on_disk, "b"), 100 + count.get() as i64);
    assert_eq!(
        list(path.parent().unwrap().parent().unwrap())
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn a_crash_after_the_temporary_write_leaves_the_old_file_whole() {
    let (temp, path) = seeded();
    let before = std::fs::read(&path).unwrap();
    let crash = || Err(io::Error::other("killed before the rename"));
    let result = write_edits(&path, &[nudge("a", 10)], &crash);
    assert!(matches!(result, Err(WriteFailure::Write(_))), "{result:?}");
    assert_eq!(std::fs::read(&path).unwrap(), before);

    // A temporary file a real crash left behind is never listed, and the next write replaces the
    // canvas all the same.
    let stray = diagrams_dir(temp.path()).join(".flow.canvas.tmp-1-abcdefgh");
    std::fs::write(&stray, "half a diagr").unwrap();
    let listed = list(temp.path()).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].slug, "flow");
    write_edits(&path, &[nudge("a", 10)], &no_hook).unwrap();
    assert_eq!(x_of(&read(&path), "a"), 10);
    let names: Vec<String> = std::fs::read_dir(diagrams_dir(temp.path()))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        names
            .iter()
            .all(|name| name == "flow.canvas" || name == ".flow.canvas.tmp-1-abcdefgh"),
        "no lock or marker file: {names:?}"
    );
}

#[test]
fn a_failed_read_writes_nothing() {
    let temp = TempDir::new().unwrap();
    // A directory where the canvas should be cannot be read as a file.
    let path = canvas_path(temp.path(), "flow");
    std::fs::create_dir_all(&path).unwrap();
    let result = write_edits(&path, &[nudge("a", 1)], &no_hook);
    assert!(matches!(result, Err(WriteFailure::Read(_))), "{result:?}");
    assert!(path.is_dir());
}

#[test]
fn a_file_that_is_not_a_diagram_is_not_overwritten() {
    let (_temp, path) = seeded();
    std::fs::write(&path, "not json").unwrap();
    let result = write_edits(&path, &[nudge("a", 1)], &no_hook);
    assert!(
        matches!(result, Err(WriteFailure::Unreadable(_))),
        "{result:?}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json");
}

#[test]
fn an_edit_that_does_not_apply_writes_nothing() {
    let (_temp, path) = seeded();
    let before = std::fs::read(&path).unwrap();
    let result = write_edits(&path, &[nudge("a", 1), nudge("zz", 1)], &no_hook);
    assert_eq!(
        result,
        Err(WriteFailure::Edit(EditError::NoBox("zz".to_string())))
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn a_task_without_diagrams_lists_none_and_the_first_write_makes_the_directory() {
    let temp = TempDir::new().unwrap();
    assert_eq!(list(temp.path()).unwrap(), Vec::new());
    assert!(!diagrams_dir(temp.path()).exists(), "listing makes nothing");

    let path = canvas_path(temp.path(), "first");
    let add = DiagramEdit::AddNode(node("a", 5, None));
    write_edits(&path, &[add], &no_hook).unwrap();
    let listed = list(temp.path()).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!((listed[0].slug.as_str(), listed[0].boxes), ("first", 1));
    assert_eq!(listed[0].title, "first", "no title: the slug");
    assert!(listed[0].modified.is_some());
}

#[test]
fn the_list_has_titles_and_box_counts_and_skips_other_files() {
    let (temp, _path) = seeded();
    let dir = diagrams_dir(temp.path());
    std::fs::write(dir.join("notes.md"), "# not a diagram").unwrap();
    std::fs::write(dir.join("broken.canvas"), "{").unwrap();
    std::fs::create_dir_all(dir.join("folder.canvas")).unwrap();
    let listed = list(temp.path()).unwrap();
    let rows: Vec<(&str, &str, usize, bool)> = listed
        .iter()
        .map(|row| {
            (
                row.slug.as_str(),
                row.title.as_str(),
                row.boxes,
                row.error.is_some(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![("broken", "broken", 0, true), ("flow", "Flow", 2, false)]
    );
}

#[test]
fn slugs_come_from_visible_canvas_files_only() {
    assert_eq!(slug_of("flow.canvas"), Some("flow"));
    assert_eq!(slug_of(".flow.canvas.tmp-1-x"), None);
    assert_eq!(slug_of(".hidden.canvas"), None);
    assert_eq!(slug_of("flow.md"), None);
    assert_eq!(slug_of(".canvas"), None);
}

#[test]
fn edits_set_what_they_name_and_keep_the_rest() {
    let mut diagram = parse(
        "test",
        &diagram_text("Flow", vec![node("a", 0, Some("notes/flow/a.md"))]),
    )
    .unwrap();
    let mut half = node("h", 0, None);
    half.x = serde_json::Number::from_f64(1.5).unwrap();
    apply(&mut diagram, &DiagramEdit::AddNode(half)).unwrap();
    for edit in [
        nudge("h", 2),
        DiagramEdit::SetCollapsed {
            id: "a".into(),
            collapsed: true,
        },
        DiagramEdit::SetPinned {
            id: "a".into(),
            pinned: true,
        },
        DiagramEdit::RenameNote {
            old: "notes/flow/a.md".into(),
            new: "notes/flow/renamed.md".into(),
        },
    ] {
        apply(&mut diagram, &edit).unwrap();
    }
    let h = diagram.nodes.iter().find(|node| node.id == "h").unwrap();
    assert_eq!(h.x.as_f64(), Some(3.5), "a fraction stays a fraction");
    let meta = diagram.nodes[0].bongos.clone().unwrap();
    assert_eq!(meta.collapsed, Some(true));
    assert_eq!(meta.pinned, Some(true));
    assert_eq!(meta.note.as_deref(), Some("notes/flow/renamed.md"));
    assert_eq!(
        apply(&mut diagram, &DiagramEdit::AddNode(node("a", 0, None))),
        Err(EditError::Taken("a".into()))
    );
}
