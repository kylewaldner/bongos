//! The mode choice, the key context and the commit funnel of freeform diagrams. Real files in a
//! temporary directory; the store writes through its own writer, run by the test executor.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bongos_diagram_model::{Diagram, Direction, Node, NodeType, parse, render};
use fs::FakeFs;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, TestAppContext,
    VisualTestContext,
};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::commit::{self, commit};
use crate::DiagramSettings;
use crate::store::DiagramStore;
use crate::store::disk::canvas_path;
use crate::store::edit::DiagramEdit;
use crate::view::{CanvasMode, DiagramView, ViewRow};

fn init(cx: &mut TestAppContext, freeform: bool) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DiagramSettings::register(cx);
        set_freeform(cx, freeform);
    });
}

fn set_freeform(cx: &mut gpui::App, freeform: bool) {
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, |content| {
            let diagram = content.diagram.get_or_insert_default();
            diagram.enabled = Some(true);
            diagram.freeform = Some(freeform);
        });
    });
}

fn boxed(id: &str, x: i64) -> Node {
    let mut node = Node::new(id, NodeType::Text, x, 0, 160, 60);
    node.text = Some(format!("# Box {id}"));
    node
}

/// A task directory under `root` whose diagram `flow` has two boxes, freeform or review.
fn seed(root: &Path, freeform: bool) -> PathBuf {
    let task = root.join("task");
    let mut diagram = if freeform {
        Diagram::new_freeform("Flow", Direction::Right)
    } else {
        Diagram::default()
    };
    diagram.nodes = vec![boxed("a", 0), boxed("b", 220)];
    let path = canvas_path(&task, "flow");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, render(&diagram)).unwrap();
    task
}

fn open<'a>(
    cx: &'a mut TestAppContext,
    temp: &TempDir,
    freeform: bool,
) -> (
    PathBuf,
    Entity<DiagramStore>,
    Entity<DiagramView>,
    &'a mut VisualTestContext,
) {
    let task = seed(temp.path(), freeform);
    let fs = FakeFs::new(cx.executor());
    let state = temp.path().join("state");
    let store = cx.new(|_| {
        let mut store = DiagramStore::new(fs);
        store.set_state_dir(state);
        store
    });
    let (view, cx) = cx.add_window_view({
        let (task, store) = (task.clone(), store.clone());
        move |_, cx| DiagramView::new(ViewRow::new("l1", "flow"), task, store, cx)
    });
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx)
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
    (task, store, view, cx)
}

fn on_disk(task: &Path) -> Diagram {
    let text = std::fs::read_to_string(canvas_path(task, "flow")).unwrap();
    parse("flow", &text).unwrap()
}

fn mode(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> CanvasMode {
    view.read_with(cx, |view, _| view.mode())
}

#[gpui::test]
async fn a_freeform_file_opens_in_freeform_mode_only_with_the_setting_on(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (_, _, view, cx) = open(cx, &temp, true);
    assert_eq!(mode(&view, cx), CanvasMode::Freeform);

    // Turned off, the same tab shows the file for review, read-only.
    cx.update(|_, cx| set_freeform(cx, false));
    cx.run_until_parked();
    assert_eq!(mode(&view, cx), CanvasMode::Review);

    cx.update(|_, cx| set_freeform(cx, true));
    cx.run_until_parked();
    assert_eq!(mode(&view, cx), CanvasMode::Freeform);
}

#[gpui::test]
async fn a_freeform_file_opens_in_review_mode_with_the_setting_off(cx: &mut TestAppContext) {
    init(cx, false);
    let temp = TempDir::new().unwrap();
    let (_, _, view, cx) = open(cx, &temp, true);
    assert_eq!(mode(&view, cx), CanvasMode::Review);
}

#[gpui::test]
async fn a_review_file_opens_in_review_mode_with_the_setting_on(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (_, _, view, cx) = open(cx, &temp, false);
    assert_eq!(mode(&view, cx), CanvasMode::Review);
}

#[gpui::test]
async fn the_key_context_has_freeform_only_in_freeform_mode(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (_, _, view, cx) = open(cx, &temp, true);
    let has = |cx: &mut VisualTestContext, key: &str| {
        cx.update(|window, _| {
            window
                .context_stack()
                .iter()
                .any(|context| context.contains(key))
        })
    };
    assert!(has(cx, "DiagramCanvas"));
    assert!(has(cx, "freeform"));

    cx.update(|_, cx| set_freeform(cx, false));
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
    assert_eq!(mode(&view, cx), CanvasMode::Review);
    assert!(has(cx, "DiagramCanvas"));
    assert!(!has(cx, "freeform"));
}

#[gpui::test]
async fn a_funnel_commit_writes_one_batch_and_records_one_step(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, store, view, cx) = open(cx, &temp, true);
    let writes = Arc::new(AtomicUsize::new(0));
    store.update(cx, |store, _| {
        let writes = writes.clone();
        store.set_before_compare(Some(Arc::new(move |_| {
            writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })));
    });

    let step = view.update(cx, |view, cx| {
        commit(
            view,
            "add two boxes",
            vec![
                DiagramEdit::AddNode(boxed("c", 440)),
                DiagramEdit::AddNode(boxed("d", 660)),
            ],
            cx,
        )
    });
    let step = step.expect("the edits fit");
    // Shown at once, before the write.
    view.read_with(cx, |view, _| {
        assert_eq!(view.shown().unwrap().nodes.len(), 4);
    });
    cx.run_until_parked();

    assert_eq!(writes.load(Ordering::SeqCst), 1, "one batch, one write");
    assert_eq!(on_disk(&task).nodes.len(), 4);
    let history = cx.update(|_, cx| commit::history(&task, "flow", cx));
    {
        let history = history.borrow();
        assert_eq!(history.len(), 1, "one user action is one step");
        assert_eq!(history.current(), step);
        assert_eq!(history.label(step), "add two boxes");
    }
    view.read_with(cx, |view, _| {
        assert_eq!(view.diagram().unwrap().nodes.len(), 4);
        assert_eq!(view.error(), None);
    });

    // The recorded inverse takes the step back on a fresh read.
    let mut fresh = on_disk(&task);
    history.borrow_mut().undo(&mut fresh).unwrap();
    assert_eq!(fresh.nodes.len(), 2);
}

#[gpui::test]
async fn a_failed_funnel_write_keeps_the_edit_shown_and_the_step_recorded(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, store, view, cx) = open(cx, &temp, true);
    store.update(cx, |store, _| {
        store.set_before_compare(Some(Arc::new(|_| Err(std::io::Error::other("disk full")))))
    });

    view.update(cx, |view, cx| {
        commit(
            view,
            "add box",
            vec![DiagramEdit::AddNode(boxed("c", 440))],
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();

    assert_eq!(on_disk(&task).nodes.len(), 2, "nothing was written");
    view.read_with(cx, |view, _| {
        assert_eq!(view.shown().unwrap().nodes.len(), 3, "the edit stays shown");
        assert!(view.error().unwrap().contains("disk full"));
    });
    store.read_with(cx, |store, _| assert_eq!(store.pending(&task).len(), 1));
    let history = cx.update(|_, cx| commit::history(&task, "flow", cx));
    assert_eq!(history.borrow().len(), 1, "the step stays");

    // The next commit tries the failed batch again first, in the same order.
    store.update(cx, |store, _| store.set_before_compare(None));
    view.update(cx, |view, cx| {
        commit(
            view,
            "add another",
            vec![DiagramEdit::AddNode(boxed("d", 660))],
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    let written = on_disk(&task);
    let ids: Vec<&str> = written.nodes.iter().map(|node| node.id.as_str()).collect();
    assert_eq!(ids, ["a", "b", "c", "d"]);
    view.read_with(cx, |view, _| {
        assert_eq!(view.error(), None);
        assert_eq!(view.shown().unwrap().nodes.len(), 4);
    });
    assert_eq!(history.borrow().len(), 2);
}

#[gpui::test]
async fn the_banner_retry_resends_the_pending_batch_and_clears_the_banner(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, store, view, cx) = open(cx, &temp, true);
    store.update(cx, |store, _| {
        store.set_before_compare(Some(Arc::new(|_| Err(std::io::Error::other("disk full")))))
    });
    view.update(cx, |view, cx| {
        commit(
            view,
            "add box",
            vec![DiagramEdit::AddNode(boxed("c", 440))],
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    view.read_with(cx, |view, _| assert!(view.error().is_some()));

    // Still failing: the retry keeps the edit shown, the banner up and the batch pending.
    assert!(view.update(cx, |view, cx| commit::retry(view, cx)));
    cx.run_until_parked();
    assert_eq!(on_disk(&task).nodes.len(), 2);
    view.read_with(cx, |view, _| {
        assert!(view.error().unwrap().contains("disk full"));
        assert_eq!(view.shown().unwrap().nodes.len(), 3);
    });
    store.read_with(cx, |store, _| assert_eq!(store.pending(&task).len(), 1));

    // The disk works again: the retry writes the batch once, with no new commit.
    store.update(cx, |store, _| store.set_before_compare(None));
    assert!(view.update(cx, |view, cx| commit::retry(view, cx)));
    cx.run_until_parked();
    assert_eq!(on_disk(&task).nodes.len(), 3);
    view.read_with(cx, |view, _| {
        assert_eq!(view.error(), None);
        assert_eq!(view.shown().unwrap().nodes.len(), 3);
    });
    store.read_with(cx, |store, _| assert!(store.pending(&task).is_empty()));
    // Nothing is pending now, so nothing is sent.
    assert!(!view.update(cx, |view, cx| commit::retry(view, cx)));
}
