//! The outline file beside a freeform canvas: real files in a temporary directory, the debounce
//! driven by the test executor's clock.

use std::path::{Path, PathBuf};

use bongos_diagram_model::{Diagram, Direction, Node, NodeType, render};
use fs::FakeFs;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, TestAppContext,
    VisualTestContext,
};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::{self as outline_file, DEBOUNCE, header};
use crate::DiagramSettings;
use crate::freeform::commit::commit;
use crate::store::DiagramStore;
use crate::store::disk::{canvas_path, outline_path};
use crate::store::edit::DiagramEdit;
use crate::view::{DiagramView, ViewRow};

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

fn outline(task: &Path) -> String {
    std::fs::read_to_string(outline_path(task, "flow")).unwrap()
}

fn runs(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> usize {
    view.read_with(cx, |view, _| view.freeform.outline_file.runs())
}

fn add_box(view: &Entity<DiagramView>, id: &str, x: i64, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| {
        commit(
            view,
            "add box",
            vec![DiagramEdit::AddNode(boxed(id, x))],
            cx,
        )
        .unwrap();
    });
}

#[gpui::test]
async fn opening_writes_the_outline_with_its_header_and_the_boxes(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, _, _, _cx) = open(cx, &temp, true);

    let text = outline(&task);
    assert!(
        text.starts_with("generated from flow.canvas; edit the canvas, not this file\n"),
        "{text}"
    );
    assert_eq!(header("flow"), text.lines().next().unwrap());
    assert!(text.contains("# Outline: Flow") && text.contains("- a ") && text.contains("- b "));
    assert!(!text.contains("- c "));
}

#[gpui::test]
async fn an_edit_regenerates_the_outline_listing_the_new_box_after_the_debounce(
    cx: &mut TestAppContext,
) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, _, view, cx) = open(cx, &temp, true);
    assert!(!outline(&task).contains("- c "));
    let before = runs(&view, cx);

    add_box(&view, "c", 440, cx);
    cx.run_until_parked();
    assert!(
        !outline(&task).contains("- c "),
        "the write waits for the debounce"
    );

    cx.executor().advance_clock(DEBOUNCE * 2);
    cx.run_until_parked();

    assert!(outline(&task).contains("- c "), "{}", outline(&task));
    assert_eq!(runs(&view, cx), before + 1);
    view.read_with(cx, |view, _| {
        assert_eq!(view.freeform.outline_file.failure(), None);
        assert!(!view.freeform.outline_file.busy());
    });
}

#[gpui::test]
async fn a_burst_of_edits_writes_the_outline_once(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, _, view, cx) = open(cx, &temp, true);
    let before = runs(&view, cx);

    add_box(&view, "c", 440, cx);
    cx.run_until_parked();
    add_box(&view, "d", 660, cx);
    cx.run_until_parked();
    cx.executor().advance_clock(DEBOUNCE * 2);
    cx.run_until_parked();

    let text = outline(&task);
    assert!(text.contains("- c ") && text.contains("- d "));
    assert_eq!(runs(&view, cx), before + 1);
}

#[gpui::test]
async fn changes_during_a_regeneration_cause_exactly_one_more_and_the_last_write_is_the_newest(
    cx: &mut TestAppContext,
) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, _, view, cx) = open(cx, &temp, true);
    let before = runs(&view, cx);

    // The first request starts a run; the two after it arrive while it is running.
    let (first, second, third) = view.update(cx, |view, cx| {
        (
            outline_file::ensure_current(view, cx),
            outline_file::ensure_current(view, cx),
            outline_file::ensure_current(view, cx),
        )
    });
    cx.run_until_parked();

    first.await.unwrap();
    second.await.unwrap();
    third.await.unwrap();
    // One run for the first, and exactly one more for the two that came during it.
    assert_eq!(runs(&view, cx), before + 2);

    // An edit while nothing runs is one more, and the file ends as the newest canvas.
    add_box(&view, "c", 440, cx);
    cx.run_until_parked();
    cx.executor().advance_clock(DEBOUNCE * 2);
    cx.run_until_parked();
    assert_eq!(runs(&view, cx), before + 3);
    let newest = view.read_with(cx, |view, _| {
        outline_file::text("flow", view.diagram().unwrap(), &[])
    });
    assert_eq!(outline(&task), newest);
    assert!(newest.contains("- c "));
}

#[gpui::test]
async fn a_failed_write_is_reported_to_the_send_and_retried_by_the_next_change(
    cx: &mut TestAppContext,
) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path(), true);
    // A directory where the file belongs: the atomic rename cannot replace it.
    let blocked = outline_path(&task, "flow");
    std::fs::create_dir_all(&blocked).unwrap();
    let (task, _, view, cx) = open(cx, &temp, true);
    view.read_with(cx, |view, _| {
        assert!(view.freeform.outline_file.failure().is_some());
    });

    let refusal = view.update(cx, |view, cx| outline_file::ensure_current(view, cx));
    cx.run_until_parked();
    let reason = refusal.await.unwrap_err();
    assert!(reason.contains("could not write"), "{reason}");

    std::fs::remove_dir_all(&blocked).unwrap();
    add_box(&view, "c", 440, cx);
    cx.run_until_parked();
    cx.executor().advance_clock(DEBOUNCE * 2);
    cx.run_until_parked();

    assert!(outline(&task).contains("- c "));
    view.read_with(cx, |view, _| {
        assert_eq!(view.freeform.outline_file.failure(), None);
    });
    let ok = view.update(cx, |view, cx| outline_file::ensure_current(view, cx));
    cx.run_until_parked();
    ok.await.unwrap();
}

#[gpui::test]
async fn a_review_tab_writes_no_outline(cx: &mut TestAppContext) {
    init(cx, false);
    let temp = TempDir::new().unwrap();
    let (task, _, view, cx) = open(cx, &temp, true);

    let none = view.update(cx, |view, cx| outline_file::ensure_current(view, cx));
    cx.run_until_parked();
    none.await.unwrap();

    assert!(!outline_path(&task, "flow").exists());
    assert!(canvas_path(&task, "flow").exists());
}
