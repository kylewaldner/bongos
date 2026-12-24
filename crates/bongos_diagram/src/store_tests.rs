//! The diagram store: real files in a temporary directory, watched through the fake file system
//! (whose events the tests send) on the test executor's fake clock.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bongos_diagram_model::{Diagram, Published, parse, render};
use fs::{FakeFs, PathEventKind};
use gpui::{AppContext as _, Entity, Subscription, TestAppContext};
use tempfile::TempDir;

use super::disk::{WriteFailure, canvas_path, diagrams_dir};
use super::disk_tests::{diagram_text, node};
use super::edit::{DiagramEdit, apply};
use super::{DEBOUNCE, DiagramEvent, DiagramStore};

fn nudge(id: &str, dx: i64) -> DiagramEdit {
    DiagramEdit::Nudge {
        id: id.to_string(),
        dx,
        dy: 0,
    }
}

fn x_of(path: &Path, id: &str) -> i64 {
    let diagram = parse("test", &std::fs::read_to_string(path).unwrap()).unwrap();
    let node = diagram.nodes.iter().find(|node| node.id == id).unwrap();
    node.x.as_i64().unwrap()
}

fn seed(dir: &Path) -> PathBuf {
    let path = canvas_path(dir, "flow");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text = diagram_text("Flow", vec![node("a", 0, None), node("b", 100, None)]);
    std::fs::write(&path, text).unwrap();
    path
}

fn new_store(cx: &mut TestAppContext) -> (Arc<FakeFs>, Entity<DiagramStore>) {
    let fs = FakeFs::new(cx.executor());
    let store = cx.new(|_| DiagramStore::new(fs.clone()));
    (fs, store)
}

fn record(
    store: &Entity<DiagramStore>,
    cx: &mut TestAppContext,
) -> (Arc<Mutex<Vec<DiagramEvent>>>, Subscription) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let subscription = cx.update(|cx| {
        let events = events.clone();
        cx.subscribe(store, move |_, event: &DiagramEvent, _| {
            events.lock().unwrap().push(event.clone());
        })
    });
    (events, subscription)
}

#[gpui::test]
async fn the_store_lists_nothing_for_a_new_task_and_sees_a_diagram_appear(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().to_path_buf();
    let (fs, store) = new_store(cx);
    store.update(cx, |store, cx| store.open_task(&dir, cx));
    cx.run_until_parked();
    store.read_with(cx, |store, _| {
        assert!(store.diagrams(&dir).is_empty());
        assert_eq!(store.list_error(&dir), None);
    });
    assert!(!diagrams_dir(&dir).exists(), "listing makes no directory");

    let (events, _subscription) = record(&store, cx);
    let path = seed(&dir);
    fs.emit_fs_event(diagrams_dir(&dir), Some(PathEventKind::Created));
    fs.emit_fs_event(path, Some(PathEventKind::Created));
    cx.run_until_parked();
    cx.executor().advance_clock(DEBOUNCE);
    cx.run_until_parked();

    assert_eq!(
        *events.lock().unwrap(),
        vec![DiagramEvent::Changed {
            task_dir: dir.clone()
        }]
    );
    store.read_with(cx, |store, _| {
        let listed = store.diagrams(&dir);
        assert_eq!(listed.len(), 1);
        assert_eq!((listed[0].title.as_str(), listed[0].boxes), ("Flow", 2));
    });
}

#[gpui::test]
async fn edits_from_two_windows_both_land(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().to_path_buf();
    let path = seed(&dir);
    let (_fs, store) = new_store(cx);
    let (first, second) = store.update(cx, |store, cx| {
        (
            store.edit(&dir, "flow", vec![nudge("a", 10)], cx),
            store.edit(&dir, "flow", vec![nudge("a", 5), nudge("b", 1)], cx),
        )
    });
    // Whichever runs second applies its nudge to what the first wrote.
    first.await.unwrap();
    second.await.unwrap();
    assert_eq!(x_of(&path, "a"), 15);
    assert_eq!(x_of(&path, "b"), 101);
    cx.run_until_parked();
    let loaded = store.read_with(cx, |store, _| store.diagram(&dir, "flow").unwrap());
    let on_disk = parse("test", &std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(*loaded, on_disk);
}

#[gpui::test]
async fn a_refused_edit_is_kept_pending_and_lands_on_a_retry(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().to_path_buf();
    let path = seed(&dir);
    let (_fs, store) = new_store(cx);
    let outside_writes = Arc::new(AtomicUsize::new(0));
    store.update(cx, |store, _| {
        let outside_writes = outside_writes.clone();
        store.set_before_compare(Some(Arc::new(move |path: &Path| {
            outside_writes.fetch_add(1, Ordering::SeqCst);
            let mut diagram: Diagram =
                parse("test", &std::fs::read_to_string(path)?).map_err(std::io::Error::other)?;
            apply(&mut diagram, &nudge("b", 1)).map_err(std::io::Error::other)?;
            std::fs::write(path, render(&diagram))
        })));
    });

    let result = store
        .update(cx, |store, cx| {
            store.edit(&dir, "flow", vec![nudge("a", 10)], cx)
        })
        .await;
    assert_eq!(result, Err(WriteFailure::Contended));
    let changes = outside_writes.load(Ordering::SeqCst) as i64;
    assert_eq!(x_of(&path, "a"), 0, "the file holds no part of the edit");
    assert_eq!(
        x_of(&path, "b"),
        100 + changes,
        "every outside edit is kept"
    );
    store.read_with(cx, |store, _| {
        let pending = store.pending(&dir);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].edits, vec![nudge("a", 10)]);
        assert_eq!(pending[0].error, WriteFailure::Contended);
    });

    store.update(cx, |store, _| store.set_before_compare(None));
    let retried = store
        .update(cx, |store, cx| store.retry_pending(&dir, cx))
        .await;
    assert!(retried.iter().all(Result::is_ok), "{retried:?}");
    assert_eq!(x_of(&path, "a"), 10);
    assert_eq!(x_of(&path, "b"), 100 + changes);
    store.read_with(cx, |store, _| assert!(store.pending(&dir).is_empty()));
}

#[gpui::test]
async fn a_failed_write_keeps_the_edit_and_the_file(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().to_path_buf();
    let path = seed(&dir);
    let before = std::fs::read(&path).unwrap();
    let (_fs, store) = new_store(cx);
    store.update(cx, |store, _| {
        store.set_before_compare(Some(Arc::new(|_: &Path| {
            Err(std::io::Error::other("the disk went away"))
        })));
    });
    let result = store
        .update(cx, |store, cx| {
            store.edit(&dir, "flow", vec![nudge("a", 3)], cx)
        })
        .await;
    assert!(matches!(result, Err(WriteFailure::Write(_))), "{result:?}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    store.read_with(cx, |store, _| {
        assert_eq!(store.pending(&dir).len(), 1);
    });
}

fn published_record() -> Published {
    Published {
        url: Some("https://claude.ai/public/artifacts/flow".to_string()),
        at: Some("2026-01-02T03:04:05Z".to_string()),
        task: Some("t1".to_string()),
        slug: Some("flow".to_string()),
        ..Published::default()
    }
}

fn published_of(path: &Path) -> Option<Published> {
    let diagram = parse("test", &std::fs::read_to_string(path).unwrap()).unwrap();
    diagram.bongos.and_then(|meta| meta.published)
}

#[gpui::test]
async fn set_published_writes_and_clears_the_record_and_keeps_a_concurrent_edit(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().to_path_buf();
    let path = seed(&dir);
    let (_fs, store) = new_store(cx);
    // Another tool nudges `b` once, between the store's read and its write of the record.
    let outside_writes = Arc::new(AtomicUsize::new(0));
    store.update(cx, |store, _| {
        let outside_writes = outside_writes.clone();
        store.set_before_compare(Some(Arc::new(move |path: &Path| {
            if outside_writes.fetch_add(1, Ordering::SeqCst) > 0 {
                return Ok(());
            }
            let mut diagram: Diagram =
                parse("test", &std::fs::read_to_string(path)?).map_err(std::io::Error::other)?;
            apply(&mut diagram, &nudge("b", 1)).map_err(std::io::Error::other)?;
            std::fs::write(path, render(&diagram))
        })));
    });
    // A canvas edit queued right after the record lands on top of it.
    let (publish, canvas) = store.update(cx, |store, cx| {
        (
            store.edit_once(
                &dir,
                "flow",
                vec![DiagramEdit::SetPublished(Some(published_record()))],
                cx,
            ),
            store.edit(&dir, "flow", vec![nudge("a", 10)], cx),
        )
    });
    publish.await.unwrap();
    canvas.await.unwrap();
    assert_eq!(published_of(&path), Some(published_record()));
    assert_eq!(x_of(&path, "b"), 101, "the outside nudge survives");
    assert_eq!(x_of(&path, "a"), 10, "the canvas edit survives");

    store.update(cx, |store, _| store.set_before_compare(None));
    store
        .update(cx, |store, cx| {
            store.edit_once(&dir, "flow", vec![DiagramEdit::SetPublished(None)], cx)
        })
        .await
        .unwrap();
    assert_eq!(published_of(&path), None);
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .contains("published")
    );
    assert_eq!((x_of(&path, "a"), x_of(&path, "b")), (10, 101));
    cx.run_until_parked();
    store.read_with(cx, |store, _| assert!(store.pending(&dir).is_empty()));
}

#[gpui::test]
async fn a_set_published_whose_write_fails_errs_and_leaves_the_file(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().to_path_buf();
    let path = seed(&dir);
    let before = std::fs::read(&path).unwrap();
    let (_fs, store) = new_store(cx);
    store.update(cx, |store, _| {
        store.set_before_compare(Some(Arc::new(|_: &Path| {
            Err(std::io::Error::other("the disk went away"))
        })));
    });
    let result = store
        .update(cx, |store, cx| {
            store.edit_once(
                &dir,
                "flow",
                vec![DiagramEdit::SetPublished(Some(published_record()))],
                cx,
            )
        })
        .await;
    assert!(matches!(result, Err(WriteFailure::Write(_))), "{result:?}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "the file is unchanged"
    );
    let mut names: Vec<_> = std::fs::read_dir(diagrams_dir(&dir))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, vec!["flow.canvas"], "no temporary file is left");
    cx.run_until_parked();
    store.read_with(cx, |store, _| assert!(store.pending(&dir).is_empty()));
}

#[gpui::test]
async fn edits_apply_in_the_order_they_were_submitted(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().to_path_buf();
    let path = seed(&dir);
    let (_fs, store) = new_store(cx);
    let writes = store.update(cx, |store, cx| {
        let mut writes = Vec::new();
        for i in 0..8 {
            let id = format!("n{i}");
            writes.push(store.edit(
                &dir,
                "flow",
                vec![DiagramEdit::AddNode(node(&id, 0, None))],
                cx,
            ));
            writes.push(store.edit(&dir, "flow", vec![nudge(&id, 7)], cx));
        }
        writes
    });
    for write in writes {
        write.await.unwrap();
    }
    for i in 0..8 {
        assert_eq!(x_of(&path, &format!("n{i}")), 7);
    }
    cx.run_until_parked();
    store.read_with(cx, |store, _| assert!(store.pending(&dir).is_empty()));
}

#[gpui::test]
async fn a_failed_read_keeps_the_edit_pending_and_the_file_untouched(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().to_path_buf();
    let path = seed(&dir);
    let before = std::fs::read(&path).unwrap();
    let aside = path.with_extension("aside");
    let (_fs, store) = new_store(cx);
    store.update(cx, |store, _| {
        let aside = aside.clone();
        // The canvas becomes a directory just before the compare, so reading it fails.
        store.set_before_compare(Some(Arc::new(move |path: &Path| {
            std::fs::rename(path, &aside)?;
            std::fs::create_dir(path)
        })));
    });
    let result = store
        .update(cx, |store, cx| {
            store.edit(&dir, "flow", vec![nudge("a", 3)], cx)
        })
        .await;
    assert!(matches!(result, Err(WriteFailure::Read(_))), "{result:?}");
    store.read_with(cx, |store, _| {
        let pending = store.pending(&dir);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].edits, vec![nudge("a", 3)]);
    });

    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(&aside, &path).unwrap();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "the file is untouched"
    );
    let mut names: Vec<_> = std::fs::read_dir(diagrams_dir(&dir))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, vec!["flow.canvas"], "no temporary file is left");

    store.update(cx, |store, _| store.set_before_compare(None));
    let retried = store
        .update(cx, |store, cx| store.retry_pending(&dir, cx))
        .await;
    assert!(retried.iter().all(Result::is_ok), "{retried:?}");
    assert_eq!(x_of(&path, "a"), 3);
    store.read_with(cx, |store, _| assert!(store.pending(&dir).is_empty()));
}

#[gpui::test]
async fn renaming_a_note_updates_the_box_that_names_it(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().to_path_buf();
    let path = canvas_path(&dir, "flow");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text = diagram_text(
        "Flow",
        vec![node("a", 0, Some("notes/flow/a.md")), node("b", 0, None)],
    );
    std::fs::write(&path, &text).unwrap();
    let other = canvas_path(&dir, "other");
    let untouched = diagram_text("Other", vec![node("c", 0, Some("notes/other/c.md"))]);
    std::fs::write(&other, &untouched).unwrap();

    let fs = FakeFs::new(cx.executor());
    let store = cx.update(|cx| {
        super::register(cx);
        DiagramStore::install(fs, cx)
    });
    let (events, _subscription) = record(&store, cx);
    cx.update(|cx| {
        bongos_notes::rewrite_references(
            &dir,
            &dir.join("notes/flow/a.md"),
            &dir.join("notes/flow/renamed.md"),
            cx,
        )
    });
    cx.run_until_parked();

    let diagram = parse("test", &std::fs::read_to_string(&path).unwrap()).unwrap();
    let notes: Vec<Option<String>> = diagram
        .nodes
        .iter()
        .map(|node| node.bongos.as_ref().and_then(|meta| meta.note.clone()))
        .collect();
    assert_eq!(notes, vec![Some("notes/flow/renamed.md".to_string()), None]);
    assert_eq!(std::fs::read_to_string(&other).unwrap(), untouched);
    assert!(
        events
            .lock()
            .unwrap()
            .contains(&DiagramEvent::Changed { task_dir: dir })
    );
}

#[gpui::test]
async fn renaming_a_note_without_a_store_still_updates_the_canvas(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().to_path_buf();
    let path = canvas_path(&dir, "flow");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        diagram_text("Flow", vec![node("a", 0, Some("notes/flow/a.md"))]),
    )
    .unwrap();
    cx.update(super::register);
    cx.update(|cx| {
        bongos_notes::rewrite_references(
            &dir,
            &dir.join("notes/flow/a.md"),
            &dir.join("notes/flow/b.md"),
            cx,
        )
    });
    cx.run_until_parked();
    let diagram = parse("test", &std::fs::read_to_string(&path).unwrap()).unwrap();
    let note = diagram.nodes[0].bongos.as_ref().unwrap().note.clone();
    assert_eq!(note.as_deref(), Some("notes/flow/b.md"));
}
