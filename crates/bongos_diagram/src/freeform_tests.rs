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
        move |_, cx| {
            DiagramView::new(
                ViewRow::new("l1", "flow"),
                task,
                store,
                gpui::WeakEntity::new_invalid(),
                cx,
            )
        }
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

// Selection, tools and the palette.

use super::{palette, select, tools};
use crate::actions::{
    ArrowTool, BoxTool, ClearSelection, DeleteSelection, Group, NoteTool, SelectAll, SelectTool,
    TextTool, TogglePalette,
};
use bongos_diagram_model::Edge;
use gpui::{KeyUpEvent, Keystroke, Modifiers, MouseButton};

fn active_tool(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> tools::Tool {
    view.read_with(cx, |view, _| tools::active(view))
}

fn marked(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Vec<tools::Tool> {
    view.read_with(cx, |view, _| {
        palette::entries(view)
            .into_iter()
            .filter_map(|(tool, on)| on.then_some(tool))
            .collect()
    })
}

#[gpui::test]
async fn each_tool_action_activates_its_tool_and_the_palette_marks_it(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (_, _, view, cx) = open(cx, &temp, true);
    assert_eq!(marked(&view, cx), [tools::Tool::Select]);

    cx.dispatch_action(BoxTool);
    assert_eq!(active_tool(&view, cx), tools::Tool::Box);
    assert_eq!(marked(&view, cx), [tools::Tool::Box]);
    cx.dispatch_action(TextTool);
    assert_eq!(marked(&view, cx), [tools::Tool::Text]);
    cx.dispatch_action(ArrowTool);
    assert_eq!(marked(&view, cx), [tools::Tool::Arrow]);
    cx.dispatch_action(Group);
    assert_eq!(marked(&view, cx), [tools::Tool::Group]);
    cx.dispatch_action(NoteTool);
    assert_eq!(marked(&view, cx), [tools::Tool::Note]);
    cx.dispatch_action(SelectTool);
    assert_eq!(marked(&view, cx), [tools::Tool::Select]);
}

#[gpui::test]
async fn a_tool_stays_after_use_until_escape(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (_, _, view, cx) = open(cx, &temp, true);
    cx.dispatch_action(ArrowTool);
    view.update(cx, |view, cx| tools::after_use(view, cx));
    assert_eq!(active_tool(&view, cx), tools::Tool::Arrow);
    cx.dispatch_action(ClearSelection);
    assert_eq!(active_tool(&view, cx), tools::Tool::Select);
}

#[gpui::test]
async fn the_tool_actions_work_with_the_palette_hidden(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (_, _, view, cx) = open(cx, &temp, true);
    assert!(view.read_with(cx, |view, cx| palette::visible(view, cx)));
    cx.dispatch_action(TogglePalette);
    assert!(!view.read_with(cx, |view, cx| palette::visible(view, cx)));
    cx.dispatch_action(NoteTool);
    assert_eq!(active_tool(&view, cx), tools::Tool::Note);
    cx.dispatch_action(TogglePalette);
    assert!(view.read_with(cx, |view, cx| palette::visible(view, cx)));
}

#[gpui::test]
async fn select_all_selects_every_box_and_follows_the_view_selection(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (_, _, view, cx) = open(cx, &temp, true);
    view.update(cx, |view, cx| view.select_box(Some("b".into()), false, cx));
    cx.dispatch_action(SelectAll);
    view.read_with(cx, |view, _| {
        assert_eq!(select::ids(view), ["b", "a"], "the primary is first");
        assert_eq!(select::primary(view), Some("b"));
        assert_eq!(view.selected(), Some("b"));
        assert!(select::contains(view, "a"));
    });
    // A selection command of the view makes the set that one box.
    view.update(cx, |view, cx| view.select_box(Some("a".into()), false, cx));
    view.read_with(cx, |view, _| assert_eq!(select::ids(view), ["a"]));
    // Shift-click adds and removes.
    view.update(cx, |view, cx| select::shift_click(view, "b", cx));
    view.read_with(cx, |view, _| {
        assert_eq!(select::ids(view), ["a", "b"]);
        assert_eq!(view.selected(), Some("a"));
    });
    view.update(cx, |view, cx| select::shift_click(view, "a", cx));
    view.read_with(cx, |view, _| {
        assert_eq!(select::ids(view), ["b"]);
        assert_eq!(view.selected(), Some("b"));
    });
}

#[gpui::test]
async fn deleting_two_boxes_removes_their_arrows_in_one_step_that_one_undo_restores(
    cx: &mut TestAppContext,
) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, _, view, cx) = open(cx, &temp, true);
    view.update(cx, |view, cx| {
        commit(
            view,
            "add",
            vec![
                DiagramEdit::AddNode(boxed("c", 440)),
                DiagramEdit::AddNode(boxed("d", 660)),
                DiagramEdit::AddEdge(Edge::new("e1", "a", "b")),
                DiagramEdit::AddEdge(Edge::new("e2", "b", "c")),
                DiagramEdit::AddEdge(Edge::new("e3", "c", "d")),
            ],
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    let history = cx.update(|_, cx| commit::history(&task, "flow", cx));
    let before = history.borrow().len();

    view.update(cx, |view, cx| {
        select::select(view, "a", cx);
        select::shift_click(view, "b", cx);
    });
    cx.dispatch_action(DeleteSelection);
    cx.run_until_parked();

    view.read_with(cx, |view, _| {
        let shown = view.shown().unwrap();
        let nodes: Vec<&str> = shown.nodes.iter().map(|n| n.id.as_str()).collect();
        let edges: Vec<&str> = shown.edges.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(nodes, ["c", "d"]);
        assert_eq!(edges, ["e3"]);
        assert!(select::ids(view).is_empty());
        assert_eq!(view.selected(), None);
    });
    assert_eq!(on_disk(&task).nodes.len(), 2);
    assert_eq!(history.borrow().len(), before + 1, "one step");
    assert_eq!(history.borrow().undo_label(), Some("delete"));

    // One undo, through the funnel's store write, brings back both boxes and all three arrows.
    cx.dispatch_action(crate::actions::UndoEdit);
    cx.run_until_parked();
    let restored = on_disk(&task);
    assert_eq!(restored.nodes.len(), 4);
    assert_eq!(restored.edges.len(), 3);
    view.read_with(cx, |view, _| assert_eq!(**view.shown().unwrap(), restored));
    assert_eq!(history.borrow().undo_label(), Some("add"));
}

#[gpui::test]
async fn a_selected_arrow_alone_deletes_only_that_arrow(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, _, view, cx) = open(cx, &temp, true);
    view.update(cx, |view, cx| {
        commit(
            view,
            "add",
            vec![DiagramEdit::AddEdge(Edge::new("e1", "a", "b"))],
            cx,
        )
        .unwrap();
        select::select_edge(view, "e1", cx);
    });
    cx.dispatch_action(DeleteSelection);
    cx.run_until_parked();
    let written = on_disk(&task);
    assert_eq!(written.nodes.len(), 2);
    assert!(written.edges.is_empty());
}

#[gpui::test]
async fn space_down_then_a_drag_pans_with_the_box_tool(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (_, _, view, cx) = open(cx, &temp, true);
    cx.dispatch_action(BoxTool);
    let on_box = view.read_with(cx, |view, _| view.screen_point_in("b").unwrap());
    let before = view.read_with(cx, |view, _| view.transform().pan);

    cx.simulate_keystrokes("space");
    assert!(view.read_with(cx, |view, _| tools::space_held(view)));
    cx.simulate_mouse_down(on_box, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        on_box + gpui::point(gpui::px(30.0), gpui::px(20.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_up(
        on_box + gpui::point(gpui::px(30.0), gpui::px(20.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    let after = view.read_with(cx, |view, _| view.transform().pan);
    assert_ne!(after.x, before.x, "the view panned");
    assert_ne!(after.y, before.y);
    assert_eq!(
        view.read_with(cx, |view, _| view.selected().map(str::to_string)),
        None
    );
    assert_eq!(active_tool(&view, cx), tools::Tool::Box);

    cx.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse("space").unwrap(),
    });
    assert!(!view.read_with(cx, |view, _| tools::space_held(view)));
}

use super::title_edit;

/// Starts editing the box `id` of the tab, and draws.
fn start_edit(view: &Entity<DiagramView>, id: &str, cx: &mut VisualTestContext) {
    let began = view.update_in(cx, |view, window, cx| {
        select::select(view, id, cx);
        title_edit::begin(view, id, window, cx)
    });
    assert!(began);
    cx.update(|window, cx| window.draw(cx).clear());
}

fn type_text(view: &Entity<DiagramView>, text: &str, cx: &mut VisualTestContext) {
    let editor = view.read_with(cx, |view, _| title_edit::editor(view).unwrap());
    editor.update_in(cx, |editor, window, cx| editor.insert(text, window, cx));
}

fn history_len(task: &Path, cx: &mut VisualTestContext) -> usize {
    let history = cx.update(|_, cx| commit::history(task, "flow", cx));
    let len = history.borrow().len();
    len
}

fn text_of(view: &Entity<DiagramView>, id: &str, cx: &mut VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, _| {
        view.shown()
            .unwrap()
            .nodes
            .iter()
            .find(|node| node.id == id)
            .and_then(|node| node.text.clone())
    })
}

#[gpui::test]
async fn typing_then_escape_writes_one_set_text_and_one_history_step(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, _, view, cx) = open(cx, &temp, true);
    start_edit(&view, "a", cx);
    type_text(&view, " one", cx);
    assert_eq!(
        history_len(&task, cx),
        0,
        "nothing is recorded while typing"
    );

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!view.read_with(cx, |view, _| title_edit::is_editing(view)));
    assert_eq!(history_len(&task, cx), 1);
    assert_eq!(text_of(&view, "a", cx).as_deref(), Some("# Box a one"));
    let on_disk = on_disk(&task);
    let node = on_disk.nodes.iter().find(|node| node.id == "a").unwrap();
    assert_eq!(node.text.as_deref(), Some("# Box a one"));
}

#[gpui::test]
async fn enter_keeps_editing_with_two_lines(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, _, view, cx) = open(cx, &temp, true);
    start_edit(&view, "a", cx);
    cx.simulate_keystrokes("enter");
    type_text(&view, "second", cx);
    assert!(view.read_with(cx, |view, _| title_edit::is_editing(view)));
    let editor = view.read_with(cx, |view, _| title_edit::editor(view).unwrap());
    let text = editor.read_with(cx, |editor, cx| editor.text(cx));
    assert_eq!(text.lines().count(), 2, "{text:?}");
    assert_eq!(history_len(&task, cx), 0);

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(text_of(&view, "a", cx).as_deref(), Some(text.as_str()));
}

#[gpui::test]
async fn escape_with_no_change_records_nothing(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, _, view, cx) = open(cx, &temp, true);
    start_edit(&view, "a", cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!view.read_with(cx, |view, _| title_edit::is_editing(view)));
    assert_eq!(history_len(&task, cx), 0);
    assert_eq!(on_disk(&task).nodes[0].text.as_deref(), Some("# Box a"));
}

#[gpui::test]
async fn editing_follows_zoom_and_pan(cx: &mut TestAppContext) {
    use crate::paint::ViewportTransform;
    use bongos_diagram_model::layout::Point;

    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, _, view, cx) = open(cx, &temp, true);
    start_edit(&view, "a", cx);
    let size_at = |view: &Entity<DiagramView>, cx: &mut VisualTestContext| {
        let editor = view.read_with(cx, |view, _| title_edit::editor(view).unwrap());
        editor.read_with(cx, |editor, _| {
            editor
                .text_style_refinement()
                .and_then(|style| style.font_size)
        })
    };
    let at_one = size_at(&view, cx);
    assert_eq!(at_one, Some(title_edit::font_size(1.0).into()));

    view.update(cx, |view, cx| {
        view.set_transform(ViewportTransform::new(Point::new(0.0, 0.0), 2.0), cx)
    });
    let at_two = size_at(&view, cx);
    assert_eq!(at_two, Some(title_edit::font_size(2.0).into()));
    assert_ne!(at_one, at_two, "the font scales with the zoom");

    // A pan that takes the box off the view commits the edit.
    type_text(&view, "!", cx);
    view.update(cx, |view, cx| {
        view.set_transform(ViewportTransform::new(Point::new(5000.0, 5000.0), 2.0), cx)
    });
    cx.run_until_parked();
    assert!(!view.read_with(cx, |view, _| title_edit::is_editing(view)));
    assert_eq!(history_len(&task, cx), 1);
    assert_eq!(text_of(&view, "a", cx).as_deref(), Some("# Box a!"));
}

#[gpui::test]
async fn a_text_node_edits_its_text_without_a_border(cx: &mut TestAppContext) {
    use crate::paint::Shape;
    use bongos_diagram_model::NodeRole;

    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, _, view, cx) = open(cx, &temp, true);
    view.update(cx, |view, cx| tools::activate(view, tools::Tool::Text, cx));
    let origin = view.read_with(cx, |view, _| view.viewport.get().origin);
    let click = origin + gpui::point(gpui::px(500.0), gpui::px(300.0));
    cx.simulate_mouse_down(click, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(click, MouseButton::Left, Modifiers::none());
    cx.update(|window, cx| window.draw(cx).clear());
    assert!(view.read_with(cx, |view, _| title_edit::is_editing(view)));
    let id = view.read_with(cx, |view, _| title_edit::editing(view).unwrap().to_string());

    type_text(&view, "note", cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    view.read_with(cx, |view, _| {
        let node = view
            .shown()
            .unwrap()
            .nodes
            .iter()
            .find(|node| node.id == id)
            .unwrap();
        assert_eq!(node.text.as_deref(), Some("note"));
        let role = node.bongos.as_ref().and_then(|meta| meta.role.clone());
        assert_eq!(role, Some(NodeRole::Label));
        assert_eq!(
            Shape::in_freeform(node),
            Shape::Label,
            "a label has no border"
        );
    });
    assert_eq!(history_len(&task, cx), 2, "the box, then its text");
}

// Pointer gestures.

use super::pointer;
use crate::paint::ViewportTransform;
use bongos_diagram_model::geometry::Axis;
use bongos_diagram_model::layout::Point as World;

/// Opens the freeform tab with the view at zoom 1 and the origin of the diagram 100 pixels in.
fn open_flat<'a>(
    cx: &'a mut TestAppContext,
    temp: &TempDir,
) -> (PathBuf, Entity<DiagramView>, &'a mut VisualTestContext) {
    init(cx, true);
    let (task, _, view, cx) = open(cx, temp, true);
    view.update(cx, |view, cx| {
        view.set_transform(ViewportTransform::new(World::new(-100.0, -100.0), 1.0), cx)
    });
    cx.update(|window, cx| window.draw(cx).clear());
    (task, view, cx)
}

/// Where the diagram point (`x`, `y`) is in the window.
fn at(
    view: &Entity<DiagramView>,
    x: f64,
    y: f64,
    cx: &mut VisualTestContext,
) -> gpui::Point<gpui::Pixels> {
    view.read_with(cx, |view, _| {
        view.viewport.get().origin + view.transform().to_screen(World::new(x, y))
    })
}

/// Presses at (`from`), moves to (`to`) and releases there, with `modifiers` held.
fn drag_between(
    view: &Entity<DiagramView>,
    from: (f64, f64),
    to: (f64, f64),
    modifiers: Modifiers,
    cx: &mut VisualTestContext,
) {
    press_and_move(view, from, to, modifiers, cx);
    let up = at(view, to.0, to.1, cx);
    cx.simulate_mouse_up(up, MouseButton::Left, modifiers);
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
}

fn press_and_move(
    view: &Entity<DiagramView>,
    from: (f64, f64),
    to: (f64, f64),
    modifiers: Modifiers,
    cx: &mut VisualTestContext,
) {
    let (start, end) = (at(view, from.0, from.1, cx), at(view, to.0, to.1, cx));
    cx.simulate_mouse_down(start, MouseButton::Left, modifiers);
    cx.simulate_mouse_move(end, MouseButton::Left, modifiers);
}

fn node_of(view: &Entity<DiagramView>, id: &str, cx: &mut VisualTestContext) -> Node {
    view.read_with(cx, |view, _| {
        view.shown()
            .unwrap()
            .nodes
            .iter()
            .find(|node| node.id == id)
            .unwrap()
            .clone()
    })
}

fn scene_x(view: &Entity<DiagramView>, id: &str, cx: &mut VisualTestContext) -> f64 {
    view.read_with(cx, |view, _| {
        view.scene
            .boxes
            .iter()
            .find(|scene_box| scene_box.id.as_ref() == id)
            .unwrap()
            .rect
            .x
    })
}

#[gpui::test]
async fn pointer_a_drag_with_the_box_tool_makes_a_box_of_that_size_in_edit_mode(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    cx.dispatch_action(BoxTool);
    drag_between(&view, (300.0, 150.0), (500.0, 250.0), Modifiers::none(), cx);

    assert!(view.read_with(cx, |view, _| title_edit::is_editing(view)));
    let id = view.read_with(cx, |view, _| title_edit::editing(view).unwrap().to_string());
    let node = node_of(&view, &id, cx);
    assert_eq!((node.x(), node.y()), (300.0, 150.0));
    assert_eq!((node.width(), node.height()), (200.0, 100.0));
    assert_eq!(history_len(&task, cx), 1);
    assert_eq!(on_disk(&task).nodes.len(), 3);
    assert_eq!(
        active_tool(&view, cx),
        tools::Tool::Box,
        "the tool is sticky"
    );
}

#[gpui::test]
async fn pointer_a_click_with_the_box_tool_makes_the_default_size(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    cx.dispatch_action(BoxTool);
    drag_between(&view, (400.0, 200.0), (400.0, 200.0), Modifiers::none(), cx);

    assert!(view.read_with(cx, |view, _| title_edit::is_editing(view)));
    let id = view.read_with(cx, |view, _| title_edit::editing(view).unwrap().to_string());
    let node = node_of(&view, &id, cx);
    assert_eq!((node.width(), node.height()), (160.0, 60.0));
    assert_eq!(
        (node.x(), node.y()),
        (320.0, 170.0),
        "centered on the click"
    );
    assert_eq!(history_len(&task, cx), 1);
}

#[gpui::test]
async fn pointer_moving_near_another_box_snaps_with_a_guide_and_alt_does_not(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    // `a` is 160 wide: 57 to the right puts its right edge 3 from the left edge of `b` (220).
    press_and_move(&view, (10.0, 10.0), (67.0, 10.0), Modifiers::none(), cx);
    assert_eq!(scene_x(&view, "a", cx), 60.0, "snapped to the edge of b");
    view.read_with(cx, |view, _| {
        let guides = pointer::guides(view);
        assert!(
            guides.iter().any(|guide| guide.axis == Axis::X
                && guide.position == 220.0
                && guide.source == "b"),
            "{guides:?}"
        );
    });
    let up = at(&view, 67.0, 10.0, cx);
    cx.simulate_mouse_up(up, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(node_of(&view, "a", cx).x(), 60.0);
    assert!(view.read_with(cx, |view, _| pointer::guides(view).is_empty()));

    // The same move with Alt held goes where the pointer is.
    let alt = Modifiers {
        alt: true,
        ..Modifiers::none()
    };
    press_and_move(&view, (70.0, 10.0), (127.0, 10.0), alt, cx);
    assert_eq!(scene_x(&view, "a", cx), 117.0);
    assert!(view.read_with(cx, |view, _| pointer::guides(view).is_empty()));
    let up = at(&view, 127.0, 10.0, cx);
    cx.simulate_mouse_up(up, MouseButton::Left, alt);
    cx.run_until_parked();
    assert_eq!(node_of(&view, "a", cx).x(), 117.0);
    assert_eq!(history_len(&task, cx), 2);
}

#[gpui::test]
async fn pointer_a_rubber_band_selects_the_boxes_inside(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (_, view, cx) = open_flat(cx, &temp);
    drag_between(&view, (-20.0, -20.0), (200.0, 100.0), Modifiers::none(), cx);
    assert_eq!(
        view.read_with(cx, |view, _| select::node_ids(view)),
        vec!["a".to_string()]
    );

    drag_between(&view, (-20.0, -20.0), (400.0, 100.0), Modifiers::none(), cx);
    let mut both = view.read_with(cx, |view, _| select::node_ids(view));
    both.sort();
    assert_eq!(both, vec!["a".to_string(), "b".to_string()]);
}

#[gpui::test]
async fn pointer_a_drop_into_a_group_sets_parent_in_one_step(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    let mut group = Node::new("g", NodeType::Group, 0, 200, 400, 200);
    group.label = Some("Group".to_string());
    view.update(cx, |view, cx| {
        commit(view, "add group", vec![DiagramEdit::AddNode(group)], cx).unwrap();
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
    let before = history_len(&task, cx);

    let alt = Modifiers {
        alt: true,
        ..Modifiers::none()
    };
    drag_between(&view, (10.0, 10.0), (110.0, 260.0), alt, cx);
    let node = node_of(&view, "a", cx);
    assert_eq!(
        node.bongos.as_ref().and_then(|meta| meta.parent.clone()),
        Some("g".to_string())
    );
    assert_eq!((node.x(), node.y()), (100.0, 250.0));
    assert_eq!(
        history_len(&task, cx),
        before + 1,
        "the move and the join are one step"
    );

    // Dragging it out again leaves the group.
    drag_between(&view, (110.0, 260.0), (10.0, 10.0), alt, cx);
    let node = node_of(&view, "a", cx);
    assert_eq!(
        node.bongos.as_ref().and_then(|meta| meta.parent.clone()),
        None
    );
}

#[gpui::test]
async fn pointer_a_move_of_two_boxes_is_one_history_step(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    view.update(cx, |view, cx| select::select_all(view, cx));
    let alt = Modifiers {
        alt: true,
        ..Modifiers::none()
    };
    drag_between(&view, (10.0, 10.0), (40.0, 50.0), alt, cx);
    assert_eq!(history_len(&task, cx), 1);
    let (a, b) = (node_of(&view, "a", cx), node_of(&view, "b", cx));
    assert_eq!((a.x(), a.y()), (30.0, 40.0));
    assert_eq!((b.x(), b.y()), (250.0, 40.0));
    let written = on_disk(&task);
    assert_eq!(
        written.nodes.iter().find(|n| n.id == "b").unwrap().x(),
        250.0
    );
}

#[gpui::test]
async fn pointer_a_resize_keeps_the_minimum_size_and_is_one_step(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    view.update(cx, |view, cx| select::select(view, "a", cx));
    // The east edge of `a` is at 160; drag it far to the left of the west edge.
    let alt = Modifiers {
        alt: true,
        ..Modifiers::none()
    };
    drag_between(&view, (160.0, 30.0), (-60.0, 30.0), alt, cx);
    let node = node_of(&view, "a", cx);
    assert_eq!((node.width(), node.height()), (48.0, 60.0));
    assert_eq!(node.x(), 0.0, "the opposite edge stays");
    assert_eq!(history_len(&task, cx), 1);
}

#[gpui::test]
async fn pointer_no_store_change_shows_during_a_drag(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    let shown = view.read_with(cx, |view, _| view.shown().unwrap().clone());
    let scene = view.read_with(cx, |view, _| std::rc::Rc::as_ptr(&view.scene) as usize);

    press_and_move(&view, (10.0, 10.0), (90.0, 40.0), Modifiers::none(), cx);
    assert!(view.read_with(cx, |view, _| pointer::is_active(view)));
    assert_ne!(scene_x(&view, "a", cx), 0.0, "the box moved on screen");
    view.read_with(cx, |view, _| {
        assert!(
            Arc::ptr_eq(view.shown().unwrap(), &shown),
            "the diagram shown is the one from before"
        );
        assert_eq!(view.freeform.commit.unwritten(), 0);
    });
    assert_eq!(
        view.read_with(cx, |view, _| std::rc::Rc::as_ptr(&view.scene) as usize),
        scene,
        "the scene moved in place, it was not made again"
    );
    assert_eq!(history_len(&task, cx), 0);
    assert_eq!(on_disk(&task).nodes[0].x(), 0.0);

    let up = at(&view, 90.0, 40.0, cx);
    cx.simulate_mouse_up(up, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(!view.read_with(cx, |view, _| pointer::is_active(view)));
    assert_eq!(history_len(&task, cx), 1);
    assert_ne!(on_disk(&task).nodes[0].x(), 0.0);
}

#[gpui::test]
async fn pointer_escape_during_a_drag_puts_the_box_back_and_commits_nothing(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    press_and_move(&view, (10.0, 10.0), (90.0, 40.0), Modifiers::none(), cx);
    assert_ne!(scene_x(&view, "a", cx), 0.0);
    cx.dispatch_action(ClearSelection);
    assert!(!view.read_with(cx, |view, _| pointer::is_active(view)));
    assert_eq!(scene_x(&view, "a", cx), 0.0);
    assert_eq!(history_len(&task, cx), 0);
}

// Keyboard creation.

use super::keyflow::TabHook;
use crate::actions::{NewBox, NewBranchBox, NewConnectedBox, NewSiblingDown, ReturnToSource};

/// Opens an empty freeform sketch with the view at zoom 1 and the origin 100 pixels in.
fn open_sketch<'a>(
    cx: &'a mut TestAppContext,
    temp: &TempDir,
) -> (PathBuf, Entity<DiagramView>, &'a mut VisualTestContext) {
    init(cx, true);
    let task = seed(temp.path(), true);
    let empty = Diagram::new_freeform("Flow", Direction::Right);
    std::fs::write(canvas_path(&task, "flow"), render(&empty)).unwrap();
    let fs = FakeFs::new(cx.executor());
    let state = temp.path().join("state");
    let store = cx.new(|_| {
        let mut store = DiagramStore::new(fs);
        store.set_state_dir(state);
        store
    });
    let (view, cx) = cx.add_window_view({
        let (task, store) = (task.clone(), store);
        move |_, cx| {
            DiagramView::new(
                ViewRow::new("l1", "flow"),
                task,
                store,
                gpui::WeakEntity::new_invalid(),
                cx,
            )
        }
    });
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx)
    });
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        view.set_transform(ViewportTransform::new(World::new(-100.0, -100.0), 1.0), cx)
    });
    cx.update(|window, cx| window.draw(cx).clear());
    (task, view, cx)
}

/// Dispatches `action`, lets the deferred focus run and draws.
fn key_action(cx: &mut VisualTestContext, action: impl gpui::Action) {
    cx.dispatch_action(action);
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
}

fn editing_id(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, _| title_edit::editing(view).map(str::to_string))
}

fn selected_id(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, _| view.selected().map(str::to_string))
}

fn arrows(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Vec<(String, String)> {
    view.read_with(cx, |view, _| {
        view.shown()
            .unwrap()
            .edges
            .iter()
            .map(|edge| (edge.from_node.clone(), edge.to_node.clone()))
            .collect()
    })
}

fn box_count(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> usize {
    view.read_with(cx, |view, _| view.shown().unwrap().nodes.len())
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

#[gpui::test]
async fn keyflow_new_box_on_an_empty_sketch_is_centered_edited_and_arms_the_box_tool(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_sketch(cx, &temp);
    key_action(cx, NewBox);

    assert_eq!(box_count(&view, cx), 1);
    let id = editing_id(&view, cx).expect("the title is in edit mode");
    let node = node_of(&view, &id, cx);
    let (center_x, center_y) = view.read_with(cx, |view, _| {
        let size = view.viewport.get().size;
        (
            -100.0 + f64::from(size.width) / 2.0,
            -100.0 + f64::from(size.height) / 2.0,
        )
    });
    assert!((node.x() + node.width() / 2.0 - center_x).abs() <= 1.0);
    assert!((node.y() + node.height() / 2.0 - center_y).abs() <= 1.0);
    assert_eq!(active_tool(&view, cx), tools::Tool::Box);
    assert_eq!(history_len(&task, cx), 1);

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!view.read_with(cx, |view, _| title_edit::is_editing(view)));
    assert_eq!(active_tool(&view, cx), tools::Tool::Box, "the tool stays");
    drag_between(&view, (0.0, 0.0), (100.0, 60.0), Modifiers::none(), cx);
    assert_eq!(box_count(&view, cx), 2);
    assert_eq!(on_disk(&task).nodes.len(), 2);
}

#[gpui::test]
async fn keyflow_tab_makes_a_connected_box_to_the_right_in_edit_mode(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_sketch(cx, &temp);
    key_action(cx, NewBox);
    type_text(&view, "one", cx);
    key_action(cx, NewConnectedBox);

    assert_eq!(box_count(&view, cx), 2);
    let (first, second) = (node_of(&view, "n1", cx), node_of(&view, "n2", cx));
    assert_eq!(second.x(), first.x() + first.width() + 48.0);
    assert_eq!(second.y(), first.y());
    assert_eq!(arrows(&view, cx), vec![pair("n1", "n2")]);
    assert_eq!(editing_id(&view, cx).as_deref(), Some("n2"));
    assert_eq!(text_of(&view, "n1", cx).as_deref(), Some("one"));
    assert_eq!(
        history_len(&task, cx),
        3,
        "new box, its title, then one step"
    );
    assert_eq!(on_disk(&task).edges.len(), 1);
}

#[gpui::test]
async fn keyflow_tab_twice_makes_a_chain_of_three_and_s_tab_returns(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (_, view, cx) = open_sketch(cx, &temp);
    key_action(cx, NewBox);
    key_action(cx, NewConnectedBox);
    key_action(cx, NewConnectedBox);
    assert_eq!(box_count(&view, cx), 3);
    assert_eq!(arrows(&view, cx), vec![pair("n1", "n2"), pair("n2", "n3")]);
    assert_eq!(editing_id(&view, cx).as_deref(), Some("n3"));

    key_action(cx, ReturnToSource);
    assert_eq!(
        editing_id(&view, cx).as_deref(),
        Some("n2"),
        "the source is edited"
    );
    assert_eq!(selected_id(&view, cx).as_deref(), Some("n2"));
    key_action(cx, ReturnToSource);
    assert_eq!(editing_id(&view, cx).as_deref(), Some("n1"));
    key_action(cx, ReturnToSource);
    assert_eq!(editing_id(&view, cx), None, "no source, the edit ends");
    assert_eq!(
        selected_id(&view, cx).as_deref(),
        Some("n1"),
        "no source, no move"
    );
    assert_eq!(box_count(&view, cx), 3);
}

#[gpui::test]
async fn keyflow_down_from_a_title_makes_a_sibling_connected_from_the_source(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (_, view, cx) = open_sketch(cx, &temp);
    key_action(cx, NewBox);
    key_action(cx, NewConnectedBox);
    key_action(cx, NewConnectedBox);
    key_action(cx, NewSiblingDown);

    assert_eq!(box_count(&view, cx), 4);
    let (third, sibling) = (node_of(&view, "n3", cx), node_of(&view, "n4", cx));
    assert_eq!(sibling.x(), third.x());
    assert_eq!(sibling.y(), third.y() + third.height() + 48.0);
    assert_eq!(
        arrows(&view, cx),
        vec![pair("n1", "n2"), pair("n2", "n3"), pair("n2", "n4")]
    );
    assert_eq!(editing_id(&view, cx).as_deref(), Some("n4"));
}

#[gpui::test]
async fn keyflow_s_tab_then_down_makes_a_sibling_of_the_source_box(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (_, view, cx) = open_sketch(cx, &temp);
    key_action(cx, NewBox);
    key_action(cx, NewConnectedBox);
    key_action(cx, NewConnectedBox);
    key_action(cx, ReturnToSource);
    key_action(cx, NewSiblingDown);

    assert_eq!(box_count(&view, cx), 4);
    let (second, sibling) = (node_of(&view, "n2", cx), node_of(&view, "n4", cx));
    assert_eq!(sibling.x(), second.x());
    assert_eq!(sibling.y(), second.y() + second.height() + 48.0);
    assert_eq!(
        arrows(&view, cx),
        vec![pair("n1", "n2"), pair("n2", "n3"), pair("n1", "n4")]
    );
    assert_eq!(editing_id(&view, cx).as_deref(), Some("n4"));
}

#[gpui::test]
async fn keyflow_a_sibling_of_a_box_without_a_source_has_no_arrow(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (_, view, cx) = open_sketch(cx, &temp);
    key_action(cx, NewBox);
    key_action(cx, NewSiblingDown);
    assert_eq!(box_count(&view, cx), 2);
    assert!(arrows(&view, cx).is_empty());
}

#[gpui::test]
async fn keyflow_c_tab_branches_below_in_a_rightward_flow(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (_, view, cx) = open_sketch(cx, &temp);
    key_action(cx, NewBox);
    key_action(cx, NewBranchBox);

    let (first, second) = (node_of(&view, "n1", cx), node_of(&view, "n2", cx));
    assert_eq!(second.x(), first.x());
    assert_eq!(second.y(), first.y() + first.height() + 48.0);
    assert_eq!(arrows(&view, cx), vec![pair("n1", "n2")]);
    assert_eq!(editing_id(&view, cx).as_deref(), Some("n2"));
}

#[gpui::test]
async fn keyflow_a_hook_that_consumes_tab_creates_nothing(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_sketch(cx, &temp);
    key_action(cx, NewBox);
    let calls = Arc::new(AtomicUsize::new(0));
    cx.update(|_, cx| {
        let calls = calls.clone();
        TabHook::set(cx, move |_, _, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            true
        });
    });
    key_action(cx, NewConnectedBox);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(box_count(&view, cx), 1);
    assert!(arrows(&view, cx).is_empty());
    assert_eq!(history_len(&task, cx), 1);

    cx.update(|_, cx| {
        TabHook::set(cx, |_, _, _| false);
    });
    key_action(cx, NewConnectedBox);
    assert_eq!(
        box_count(&view, cx),
        2,
        "a hook that declines lets Tab create"
    );
    cx.update(|_, cx| TabHook::clear(cx));
}

#[gpui::test]
async fn keyflow_scenario_two_builds_six_boxes_without_the_pointer(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_sketch(cx, &temp);
    key_action(cx, NewBox);
    key_action(cx, NewConnectedBox);
    key_action(cx, NewConnectedBox);
    key_action(cx, ReturnToSource);
    key_action(cx, NewBranchBox);
    key_action(cx, NewSiblingDown);
    key_action(cx, NewSiblingDown);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    assert_eq!(box_count(&view, cx), 6);
    assert_eq!(
        arrows(&view, cx),
        vec![
            pair("n1", "n2"),
            pair("n2", "n3"),
            pair("n2", "n4"),
            pair("n2", "n5"),
            pair("n2", "n6"),
        ]
    );
    assert_eq!(on_disk(&task).nodes.len(), 6);
    assert_eq!(on_disk(&task).edges.len(), 5);
    assert_eq!(history_len(&task, cx), 6, "one step per creation");
}

// Arrows.

use super::arrows;
use bongos_diagram_model::EdgeStyle;

fn edges_of(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Vec<Edge> {
    view.read_with(cx, |view, _| view.shown().unwrap().edges.clone())
}

/// Draws the arrow `e1` from `from` to `to` with the sides given, as one step.
fn add_arrow(view: &Entity<DiagramView>, from: &str, to: &str, cx: &mut VisualTestContext) {
    let mut edge = Edge::new("e1", from, to);
    edge.from_side = Some("right".to_string());
    edge.to_side = Some("left".to_string());
    view.update(cx, |view, cx| {
        commit(view, "add arrow", vec![DiagramEdit::AddEdge(edge)], cx).unwrap();
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
}

#[gpui::test]
async fn arrows_a_drag_from_a_to_b_adds_one_arrow_and_one_step(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    cx.dispatch_action(ArrowTool);
    drag_between(&view, (10.0, 10.0), (230.0, 10.0), Modifiers::none(), cx);
    let edges = edges_of(&view, cx);
    assert_eq!(edges.len(), 1);
    assert_eq!(
        (edges[0].from_node.as_str(), edges[0].to_node.as_str()),
        ("a", "b")
    );
    assert_eq!(history_len(&task, cx), 1);
    assert_eq!(on_disk(&task).edges.len(), 1);
}

#[gpui::test]
async fn arrows_a_drop_on_empty_canvas_adds_nothing(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    cx.dispatch_action(ArrowTool);
    drag_between(&view, (10.0, 10.0), (190.0, 300.0), Modifiers::none(), cx);
    assert!(edges_of(&view, cx).is_empty());
    assert_eq!(history_len(&task, cx), 0);
}

#[gpui::test]
async fn arrows_c_then_right_then_enter_connects(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    view.update(cx, |view, cx| select::select(view, "a", cx));
    cx.simulate_keystrokes("c right enter");
    cx.run_until_parked();
    let edges = edges_of(&view, cx);
    assert_eq!(edges.len(), 1);
    assert_eq!(
        (edges[0].from_node.as_str(), edges[0].to_node.as_str()),
        ("a", "b")
    );
    assert!(!view.read_with(cx, |view, _| arrows::is_connecting(view)));
    assert_eq!(history_len(&task, cx), 1);
}

#[gpui::test]
async fn arrows_the_edit_title_action_finishes_a_connect_in_progress(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    view.update(cx, |view, cx| select::select(view, "a", cx));
    cx.simulate_keystrokes("c right");
    assert!(view.read_with(cx, |view, _| arrows::is_connecting(view)));
    // The keybinding of RET dispatches the action before the key handler sees the key.
    cx.dispatch_action(crate::actions::EditTitle);
    cx.run_until_parked();
    let edges = edges_of(&view, cx);
    assert_eq!(edges.len(), 1);
    assert_eq!(
        (edges[0].from_node.as_str(), edges[0].to_node.as_str()),
        ("a", "b")
    );
    assert!(!view.read_with(cx, |view, _| arrows::is_connecting(view)));
    assert!(!view.read_with(cx, |view, _| title_edit::is_editing(view)));
    assert_eq!(history_len(&task, cx), 1);
}

#[gpui::test]
async fn arrows_the_clear_selection_action_cancels_a_connect_in_progress(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    view.update(cx, |view, cx| select::select(view, "a", cx));
    cx.simulate_keystrokes("c right");
    assert!(view.read_with(cx, |view, _| arrows::is_connecting(view)));
    cx.dispatch_action(ClearSelection);
    cx.run_until_parked();
    assert!(!view.read_with(cx, |view, _| arrows::is_connecting(view)));
    assert!(edges_of(&view, cx).is_empty());
    assert_eq!(history_len(&task, cx), 0);
    assert_eq!(
        view.read_with(cx, |view, _| view.selected().map(str::to_string)),
        Some("a".to_string())
    );
}

#[gpui::test]
async fn arrows_capital_c_removes_the_arrow_between_two_selected_boxes(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    add_arrow(&view, "a", "b", cx);
    view.update(cx, |view, cx| {
        select::select(view, "a", cx);
        select::toggle(view, "b", cx);
    });
    cx.simulate_keystrokes("shift-c");
    cx.run_until_parked();
    assert!(edges_of(&view, cx).is_empty());
    assert_eq!(history_len(&task, cx), 2, "the arrow, then its removal");
}

#[gpui::test]
async fn arrows_style_dashed_writes_async(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    add_arrow(&view, "a", "b", cx);
    view.update(cx, |view, cx| {
        arrows::set_style(view, "e1", EdgeStyle::Async, cx)
    });
    cx.run_until_parked();
    let written = on_disk(&task);
    assert_eq!(
        written.edges[0]
            .bongos
            .as_ref()
            .and_then(|meta| meta.style.clone()),
        Some(EdgeStyle::Async)
    );
    assert!(
        std::fs::read_to_string(canvas_path(&task, "flow"))
            .unwrap()
            .contains("\"async\"")
    );
    assert_eq!(history_len(&task, cx), 2);
}

#[gpui::test]
async fn arrows_label_is_one_step(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    add_arrow(&view, "a", "b", cx);
    view.update(cx, |view, cx| arrows::set_label(view, "e1", "calls", cx));
    cx.run_until_parked();
    assert_eq!(on_disk(&task).edges[0].label.as_deref(), Some("calls"));
    assert_eq!(history_len(&task, cx), 2);
}

#[gpui::test]
async fn arrows_reverse_swaps_ends_and_sides(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    add_arrow(&view, "a", "b", cx);
    view.update(cx, |view, cx| arrows::reverse(view, "e1", cx));
    cx.run_until_parked();
    let edge = edges_of(&view, cx).remove(0);
    assert_eq!((edge.from_node.as_str(), edge.to_node.as_str()), ("b", "a"));
    assert_eq!(
        (edge.from_side.as_deref(), edge.to_side.as_deref()),
        (Some("left"), Some("right"))
    );
    assert_eq!(on_disk(&task).edges[0].from_node, "b");
    assert_eq!(history_len(&task, cx), 2);
}

#[gpui::test]
async fn arrows_stay_attached_when_a_box_moves(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (_, view, cx) = open_flat(cx, &temp);
    add_arrow(&view, "a", "b", cx);
    let end = |view: &Entity<DiagramView>, cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| {
            assert_eq!(view.scene.edges.len(), 1);
            *view.scene.edges[0].points.last().unwrap()
        })
    };
    let before = end(&view, cx);
    drag_between(&view, (230.0, 10.0), (230.0, 150.0), Modifiers::none(), cx);
    let after = end(&view, cx);
    assert_ne!(before.y, after.y, "the end followed the box");
    let edges = edges_of(&view, cx);
    assert_eq!(
        (edges[0].from_node.as_str(), edges[0].to_node.as_str()),
        ("a", "b")
    );
}

// Kinds and groups.

use crate::actions::{Collapse, SetKind};
use crate::paint::Shape;
use bongos_diagram_model::Kind;

/// Makes the pick of the tab answer with the choice at `index`.
fn pick_index(view: &Entity<DiagramView>, index: usize, cx: &mut VisualTestContext) {
    view.update(cx, |view, _| {
        view.set_edge_picker(Some(Box::new(move |_| Some(index))));
    });
}

fn kind_of(node: &Node) -> Option<Kind> {
    node.bongos.as_ref().and_then(|meta| meta.kind.clone())
}

fn parent_id(node: &Node) -> Option<String> {
    node.bongos.as_ref().and_then(|meta| meta.parent.clone())
}

fn shape_of(view: &Entity<DiagramView>, id: &str, cx: &mut VisualTestContext) -> Shape {
    view.read_with(cx, |view, _| {
        view.scene
            .boxes
            .iter()
            .find(|scene_box| scene_box.id.as_ref() == id)
            .unwrap()
            .shape
    })
}

/// Adds a box `id` at `x` in the tab.
fn add_box(view: &Entity<DiagramView>, id: &str, x: i64, cx: &mut VisualTestContext) {
    let node = boxed(id, x);
    view.update(cx, |view, cx| {
        commit(view, "add box", vec![DiagramEdit::AddNode(node)], cx).unwrap();
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
}

fn select_ids(view: &Entity<DiagramView>, ids: &[&str], cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| {
        select::clear(view, cx);
        for id in ids {
            select::toggle(view, id, cx);
        }
    });
}

#[gpui::test]
async fn kinds_setting_db_changes_the_shape_and_writes_kind(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    assert_eq!(shape_of(&view, "a", cx), Shape::Plain);
    select_ids(&view, &["a"], cx);
    pick_index(&view, 2, cx);
    key_action(cx, SetKind);

    assert_eq!(shape_of(&view, "a", cx), Shape::Db);
    assert_eq!(kind_of(&node_of(&view, "a", cx)), Some(Kind::Db));
    let written = on_disk(&task);
    let node = written.nodes.iter().find(|node| node.id == "a").unwrap();
    assert_eq!(kind_of(node), Some(Kind::Db));
    assert_eq!(history_len(&task, cx), 1);
}

#[gpui::test]
async fn kinds_none_clears_the_kind(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    select_ids(&view, &["a"], cx);
    pick_index(&view, 2, cx);
    key_action(cx, SetKind);
    pick_index(&view, 5, cx);
    key_action(cx, SetKind);

    assert_eq!(kind_of(&node_of(&view, "a", cx)), None);
    assert_eq!(shape_of(&view, "a", cx), Shape::Plain);
    let written = on_disk(&task);
    let node = written.nodes.iter().find(|node| node.id == "a").unwrap();
    assert_eq!(kind_of(node), None);
    assert_eq!(history_len(&task, cx), 2);
}

#[gpui::test]
async fn kinds_ctrl_k_in_a_title_edit_commits_the_title_then_opens_the_pick(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    start_edit(&view, "a", cx);
    type_text(&view, " one", cx);
    pick_index(&view, 0, cx);
    cx.simulate_keystrokes("ctrl-k");
    cx.run_until_parked();

    assert!(!view.read_with(cx, |view, _| title_edit::is_editing(view)));
    let node = node_of(&view, "a", cx);
    assert_eq!(node.text.as_deref(), Some("# Box a one"));
    assert_eq!(kind_of(&node), Some(Kind::Service));
    assert_eq!(history_len(&task, cx), 2, "the title and the kind");
    let written = on_disk(&task);
    let node = written.nodes.iter().find(|node| node.id == "a").unwrap();
    assert_eq!(kind_of(node), Some(Kind::Service));
}

/// Three boxes grouped by the action, the title of the group in edit mode.
fn grouped<'a>(
    cx: &'a mut TestAppContext,
    temp: &TempDir,
) -> (PathBuf, Entity<DiagramView>, &'a mut VisualTestContext) {
    let (task, view, cx) = open_flat(cx, temp);
    add_box(&view, "c", 440, cx);
    select_ids(&view, &["a", "b", "c"], cx);
    key_action(cx, Group);
    (task, view, cx)
}

#[gpui::test]
async fn groups_group_on_three_boxes_makes_a_group_containing_them(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = grouped(cx, &temp);

    let group = node_of(&view, "n1", cx);
    assert_eq!(group.node_type, NodeType::Group);
    for id in ["a", "b", "c"] {
        let member = node_of(&view, id, cx);
        assert_eq!(parent_id(&member).as_deref(), Some("n1"), "{id}");
        assert!(group.x() < member.x() && group.y() < member.y());
        assert!(group.x() + group.width() > member.x() + member.width());
        assert!(group.y() + group.height() > member.y() + member.height());
    }
    assert_eq!(editing_id(&view, cx).as_deref(), Some("n1"));
    assert_eq!(
        history_len(&task, cx),
        2,
        "the box c, then one step to group"
    );
    let written = on_disk(&task);
    assert_eq!(
        written
            .nodes
            .iter()
            .filter(|node| parent_id(node).as_deref() == Some("n1"))
            .count(),
        3
    );
}

#[gpui::test]
async fn groups_group_with_nothing_selected_activates_the_group_tool(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (_, view, cx) = open_flat(cx, &temp);
    key_action(cx, Group);
    assert_eq!(active_tool(&view, cx), tools::Tool::Group);
    assert_eq!(box_count(&view, cx), 2);
}

#[gpui::test]
async fn groups_the_group_tool_drag_makes_a_group_of_the_boxes_inside(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    add_box(&view, "c", 440, cx);
    key_action(cx, Group);
    drag_between(&view, (-20.0, -50.0), (400.0, 100.0), Modifiers::none(), cx);

    let (a, b, c) = (
        node_of(&view, "a", cx),
        node_of(&view, "b", cx),
        node_of(&view, "c", cx),
    );
    assert_eq!(parent_id(&a).as_deref(), Some("n1"));
    assert_eq!(parent_id(&b).as_deref(), Some("n1"));
    assert_eq!(parent_id(&c), None, "a box outside stays out");
    let group = node_of(&view, "n1", cx);
    assert_eq!((group.x(), group.y()), (-20.0, -50.0));
    assert_eq!(editing_id(&view, cx).as_deref(), Some("n1"));
    assert_eq!(history_len(&task, cx), 2);
}

#[gpui::test]
async fn groups_moving_the_group_moves_its_members_in_one_step(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = grouped(cx, &temp);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
    let before = history_len(&task, cx);
    let (group, a) = (node_of(&view, "n1", cx), node_of(&view, "a", cx));

    // Press in the title band of the group, which holds no member.
    let alt = Modifiers {
        alt: true,
        ..Modifiers::none()
    };
    let (x, y) = (group.x() + 10.0, group.y() + 10.0);
    drag_between(&view, (x, y), (x + 30.0, y + 40.0), alt, cx);

    for id in ["n1", "a", "b", "c"] {
        let before = if id == "n1" { &group } else { &a };
        let moved = node_of(&view, id, cx);
        if id == "n1" || id == "a" {
            assert_eq!(moved.x(), before.x() + 30.0, "{id}");
            assert_eq!(moved.y(), before.y() + 40.0, "{id}");
        }
    }
    assert_eq!(node_of(&view, "b", cx).x(), 250.0);
    assert_eq!(node_of(&view, "c", cx).x(), 470.0);
    assert_eq!(history_len(&task, cx), before + 1);
    assert_eq!(
        parent_id(&node_of(&view, "a", cx)).as_deref(),
        Some("n1"),
        "the members stay members"
    );
}

#[gpui::test]
async fn groups_collapsing_hides_the_members_and_redirects_the_arrows(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    add_box(&view, "c", 440, cx);
    view.update(cx, |view, cx| {
        commit(
            view,
            "connect",
            vec![DiagramEdit::AddEdge(Edge::new("e1", "b", "c"))],
            cx,
        )
        .unwrap();
    });
    select_ids(&view, &["a", "b"], cx);
    key_action(cx, Group);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    select_ids(&view, &["n1"], cx);
    view.update(cx, |view, cx| {
        view.select_box(Some("n1".to_string()), false, cx)
    });
    key_action(cx, Collapse);

    let (ids, edge_start, frame) = view.read_with(cx, |view, _| {
        let ids: Vec<String> = view
            .scene
            .boxes
            .iter()
            .map(|scene_box| scene_box.id.to_string())
            .collect();
        let frame = view
            .scene
            .boxes
            .iter()
            .find(|scene_box| scene_box.id.as_ref() == "n1")
            .unwrap()
            .rect;
        let edges = &view.scene.edges;
        assert_eq!(edges.len(), 1, "the arrow stays");
        (ids, edges[0].points[0], frame)
    });
    assert!(!ids.iter().any(|id| id == "a" || id == "b"));
    assert!(ids.iter().any(|id| id == "n1") && ids.iter().any(|id| id == "c"));
    assert!(
        edge_start.x >= frame.x - 1.0 && edge_start.x <= frame.right() + 1.0,
        "the arrow runs from the collapsed group"
    );
    let written = on_disk(&task);
    let group = written.nodes.iter().find(|node| node.id == "n1").unwrap();
    assert!(
        group
            .bongos
            .as_ref()
            .is_some_and(|meta| meta.is_collapsed())
    );
}

#[gpui::test]
async fn groups_a_third_nesting_level_is_refused(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (_, view, cx) = open_flat(cx, &temp);
    select_ids(&view, &["a"], cx);
    key_action(cx, Group);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    // The group n1 holds a. Wrap n1 and b in an outer group n2: n1 is one level in.
    select_ids(&view, &["n1", "b"], cx);
    key_action(cx, Group);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(parent_id(&node_of(&view, "n1", cx)).as_deref(), Some("n2"));
    let count = box_count(&view, cx);

    // Wrapping n2 would put n1 three deep; wrapping n1 would too, inside n2.
    select_ids(&view, &["n2"], cx);
    key_action(cx, Group);
    assert_eq!(box_count(&view, cx), count, "n2 holds a group");
    select_ids(&view, &["n1"], cx);
    key_action(cx, Group);
    assert_eq!(box_count(&view, cx), count, "n1 is nested already");
    assert_eq!(parent_id(&node_of(&view, "n1", cx)).as_deref(), Some("n2"));
    assert!(!view.read_with(cx, |view, _| title_edit::is_editing(view)));
}
// Arranging.

use super::arrange;
use crate::actions::{
    AlignLeft, AutoLayout, DistributeHorizontal, FineResizeDown, FineResizeLeft, ResizeRight,
    ToggleSnap,
};

/// Opens the freeform tab with the boxes `a` (0, 0), `b` (220, 300) and `c` (500, 200), all 160 by
/// 60, and an arrow from `a` to `b`, made as one step labeled "set up".
fn open_arranged<'a>(
    cx: &'a mut TestAppContext,
    temp: &TempDir,
) -> (PathBuf, Entity<DiagramView>, &'a mut VisualTestContext) {
    let (task, view, cx) = open_flat(cx, temp);
    view.update(cx, |view, cx| {
        let c = Node::new("c", NodeType::Text, 500, 200, 160, 60);
        let edits = vec![
            DiagramEdit::AddNode(c),
            DiagramEdit::AddEdge(Edge::new("e1", "a", "b")),
            DiagramEdit::MoveTo {
                id: "b".to_string(),
                x: 220,
                y: 300,
            },
        ];
        commit(view, "set up", edits, cx).unwrap();
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
    assert_eq!(history_len(&task, cx), 1);
    (task, view, cx)
}

fn select_boxes(view: &Entity<DiagramView>, ids: &[&str], cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| {
        select::select(view, ids[0], cx);
        for id in &ids[1..] {
            select::toggle(view, id, cx);
        }
    });
}

/// The place and size of the box `id`: x, y, width, height.
fn bounds_of(
    view: &Entity<DiagramView>,
    id: &str,
    cx: &mut VisualTestContext,
) -> (f64, f64, f64, f64) {
    let node = node_of(view, id, cx);
    (node.x(), node.y(), node.width(), node.height())
}

fn notice_of(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, _| arrange::notice(view).map(str::to_string))
}

#[gpui::test]
async fn arrange_align_left_on_three_selected_boxes_is_one_step(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_arranged(cx, &temp);
    select_boxes(&view, &["a", "b", "c"], cx);
    cx.dispatch_action(AlignLeft);
    cx.run_until_parked();

    for id in ["a", "b", "c"] {
        assert_eq!(bounds_of(&view, id, cx).0, 0.0, "{id} is on the left edge");
    }
    assert_eq!(bounds_of(&view, "b", cx).1, 300.0, "only x changed");
    assert_eq!(bounds_of(&view, "c", cx).3, 60.0, "the size stayed");
    assert_eq!(history_len(&task, cx), 2, "one step for the three boxes");
    assert_eq!(on_disk(&task).nodes[1].x(), 0.0);

    // One undo takes all of it back.
    let history = cx.update(|_, cx| commit::history(&task, "flow", cx));
    let mut diagram = view.read_with(cx, |view, _| (**view.shown().unwrap()).clone());
    history.borrow_mut().undo(&mut diagram).unwrap();
    let x_of = |id: &str| diagram.nodes.iter().find(|n| n.id == id).unwrap().x();
    assert_eq!((x_of("a"), x_of("b"), x_of("c")), (0.0, 220.0, 500.0));
    assert_eq!(history.borrow().undo_label(), Some("set up"));
}

#[gpui::test]
async fn arrange_align_with_one_box_says_so_and_changes_nothing(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_arranged(cx, &temp);
    select_boxes(&view, &["b"], cx);
    cx.dispatch_action(AlignLeft);
    assert_eq!(
        notice_of(&view, cx).as_deref(),
        Some(arrange::ALIGN_NEEDS_TWO)
    );
    assert_eq!(bounds_of(&view, "b", cx).0, 220.0);
    assert_eq!(history_len(&task, cx), 1);
}

#[gpui::test]
async fn arrange_distribute_needs_three_boxes_and_says_so(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_arranged(cx, &temp);
    select_boxes(&view, &["a", "b"], cx);
    cx.dispatch_action(DistributeHorizontal);
    assert_eq!(
        notice_of(&view, cx).as_deref(),
        Some(arrange::DISTRIBUTE_NEEDS_THREE)
    );
    assert_eq!(bounds_of(&view, "b", cx).0, 220.0, "nothing moved");
    assert_eq!(history_len(&task, cx), 1, "and no step was made");

    // Three boxes: equal gaps, the two outermost stay.
    select_boxes(&view, &["a", "b", "c"], cx);
    cx.dispatch_action(DistributeHorizontal);
    cx.run_until_parked();
    assert_eq!(bounds_of(&view, "a", cx).0, 0.0);
    assert_eq!(bounds_of(&view, "b", cx).0, 250.0);
    assert_eq!(bounds_of(&view, "c", cx).0, 500.0);
    assert_eq!(history_len(&task, cx), 2);
}

#[gpui::test]
async fn arrange_auto_layout_with_a_selection_moves_only_the_selection(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_arranged(cx, &temp);
    select_boxes(&view, &["a", "b"], cx);
    cx.dispatch_action(AutoLayout);
    cx.run_until_parked();

    let (a, b) = (bounds_of(&view, "a", cx), bounds_of(&view, "b", cx));
    assert_eq!((a.0, a.1), (0.0, 0.0), "the selection stays where it was");
    assert_eq!(b.1, 0.0, "b is in the row of a now");
    assert!(b.0 >= a.0 + a.2, "b follows a along the flow");
    assert_eq!(
        bounds_of(&view, "c", cx),
        (500.0, 200.0, 160.0, 60.0),
        "c was not selected"
    );
    assert_eq!(history_len(&task, cx), 2, "one step");
    assert_eq!(on_disk(&task).nodes.len(), 3);
}

#[gpui::test]
async fn arrange_auto_layout_without_a_selection_lays_out_the_whole_sketch(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_arranged(cx, &temp);
    view.update(cx, |view, cx| select::clear(view, cx));
    cx.dispatch_action(AutoLayout);
    cx.run_until_parked();
    assert_eq!(bounds_of(&view, "b", cx).1, bounds_of(&view, "a", cx).1);
    assert_ne!(
        bounds_of(&view, "c", cx).0,
        500.0,
        "the box without arrows was laid out too"
    );
    assert_eq!(history_len(&task, cx), 2, "one step");
}

#[gpui::test]
async fn arrange_auto_layout_during_a_drag_does_nothing(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_arranged(cx, &temp);
    view.update(cx, |view, cx| select::select_all(view, cx));
    let down = at(&view, 10.0, 10.0, cx);
    cx.simulate_mouse_down(down, MouseButton::Left, Modifiers::none());
    assert!(view.read_with(cx, |view, _| pointer::is_active(view)));
    let before = bounds_of(&view, "b", cx);

    cx.dispatch_action(AutoLayout);
    cx.run_until_parked();
    assert_eq!(bounds_of(&view, "b", cx), before, "b did not move");
    assert_eq!(history_len(&task, cx), 1, "no step was made");

    // Released, the same command lays the selection out.
    cx.simulate_mouse_up(down, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    view.update(cx, |view, cx| select::select_all(view, cx));
    cx.dispatch_action(AutoLayout);
    cx.run_until_parked();
    assert_ne!(bounds_of(&view, "b", cx), before);
    assert_eq!(history_len(&task, cx), 2);
}

#[gpui::test]
async fn arrange_resize_with_count_three_grows_by_three_grid_steps(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_arranged(cx, &temp);
    select_boxes(&view, &["a"], cx);
    cx.dispatch_action(ResizeRight { count: Some(3) });
    cx.run_until_parked();
    assert_eq!(
        bounds_of(&view, "a", cx),
        (0.0, 0.0, 160.0 + 3.0 * 16.0, 60.0)
    );
    assert_eq!(history_len(&task, cx), 2);
    assert_eq!(on_disk(&task).nodes[0].width(), 208.0);

    // Without a count it is one step.
    cx.dispatch_action(ResizeRight { count: None });
    assert_eq!(bounds_of(&view, "a", cx).2, 224.0);
}

#[gpui::test]
async fn arrange_fine_resize_moves_one_unit_and_stops_at_the_minimum(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_arranged(cx, &temp);
    select_boxes(&view, &["a"], cx);
    cx.dispatch_action(FineResizeDown { count: Some(2) });
    assert_eq!(bounds_of(&view, "a", cx).3, 62.0);
    cx.dispatch_action(FineResizeLeft { count: Some(500) });
    cx.run_until_parked();
    assert_eq!(bounds_of(&view, "a", cx).2, 48.0, "never under 48 wide");
    assert_eq!(history_len(&task, cx), 3);
}

#[gpui::test]
async fn arrange_toggle_snap_flips_the_tab_and_says_so(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (_, view, cx) = open_arranged(cx, &temp);
    let on = |view: &Entity<DiagramView>, cx: &mut VisualTestContext| {
        view.read_with(cx, |view, cx| arrange::snap_enabled(view, cx))
    };
    assert!(on(&view, cx), "diagram.snap is on by default");
    cx.dispatch_action(ToggleSnap);
    assert!(!on(&view, cx));
    assert_eq!(notice_of(&view, cx).as_deref(), Some("Snap is off"));
    cx.dispatch_action(ToggleSnap);
    assert!(on(&view, cx));
    assert_eq!(notice_of(&view, cx).as_deref(), Some("Snap is on"));
}

// Clipboard, undo and redo.

use super::{clipboard, undo};
use crate::actions::{
    CopySelection, CutSelection, DistributeVertical, DuplicateSelection, PasteClipboard, RedoEdit,
    UndoEdit, UndoTree,
};
use crate::history::History;
use crate::store::edit::EditError;
use editor::kill_ring;

/// A store on a fake file system watching nothing, for tabs opened with [`tab`].
fn new_store(cx: &mut TestAppContext, temp: &TempDir) -> Entity<DiagramStore> {
    let fs = FakeFs::new(cx.executor());
    let state = temp.path().join("state");
    cx.new(|_| {
        let mut store = DiagramStore::new(fs);
        store.set_state_dir(state);
        store
    })
}

/// A tab on the diagram `slug` of `task` in a window of its own, focused and drawn.
fn tab(
    cx: &mut TestAppContext,
    task: &Path,
    store: &Entity<DiagramStore>,
    slug: &str,
) -> (Entity<DiagramView>, VisualTestContext) {
    let (view, vcx) = cx.add_window_view({
        let (task, store, slug) = (task.to_path_buf(), store.clone(), slug.to_string());
        move |_, cx| {
            DiagramView::new(
                ViewRow::new("l1", slug),
                task,
                store,
                gpui::WeakEntity::new_invalid(),
                cx,
            )
        }
    });
    let mut vcx = vcx.clone();
    view.update_in(&mut vcx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx)
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| window.draw(cx).clear());
    (view, vcx)
}

fn shown_of(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Diagram {
    view.read_with(cx, |view, _| (**view.shown().unwrap()).clone())
}

fn node_ids_of(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Vec<String> {
    view.read_with(cx, |view, _| {
        view.shown()
            .unwrap()
            .nodes
            .iter()
            .map(|node| node.id.clone())
            .collect()
    })
}

fn current_step(task: &Path, cx: &mut VisualTestContext) -> usize {
    let history = cx.update(|_, cx| commit::history(task, "flow", cx));
    let current = history.borrow().current();
    current
}

fn undo_notice(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, _| undo::notice(view).map(str::to_string))
}

#[gpui::test]
async fn clipboard_copy_of_two_connected_boxes_puts_their_outline_on_the_kill_ring_and_pastes_with_fresh_ids(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    add_arrow(&view, "a", "b", cx);
    select_boxes(&view, &["a", "b"], cx);
    key_action(cx, CopySelection);

    let newest = cx.update(|_, cx| {
        kill_ring::read(cx)
            .and_then(|ring| ring.newest())
            .map(|entry| entry.text.clone())
    });
    let newest = newest.expect("the copy is on the kill ring");
    assert!(newest.contains("copied fragment"), "{newest}");
    assert!(newest.contains("2 boxes, 1 arrows"), "{newest}");
    assert!(
        newest.contains("Box a") && newest.contains("Box b"),
        "{newest}"
    );
    assert_eq!(history_len(&task, cx), 1, "a copy is not a step");

    key_action(cx, PasteClipboard);
    let shown = shown_of(&view, cx);
    assert_eq!(shown.nodes.len(), 4);
    assert_eq!(shown.edges.len(), 2);
    let new: Vec<&Node> = shown
        .nodes
        .iter()
        .filter(|node| node.id != "a" && node.id != "b")
        .collect();
    assert_eq!(new.len(), 2, "two boxes with fresh ids");
    let arrow = shown.edges.iter().find(|edge| edge.id != "e1").unwrap();
    assert_eq!(
        (arrow.from_node.as_str(), arrow.to_node.as_str()),
        (new[0].id.as_str(), new[1].id.as_str()),
        "the arrow joins the pasted boxes"
    );
    assert_eq!(new[0].x(), 16.0, "one grid step away");
    assert_eq!(history_len(&task, cx), 2, "the paste is one step");
    assert_eq!(on_disk(&task), shown);
    let mut selected = view.read_with(cx, |view, _| select::node_ids(view));
    selected.sort();
    let mut expected = vec![new[0].id.clone(), new[1].id.clone()];
    expected.sort();
    assert_eq!(selected, expected, "the pasted boxes are selected");

    // A second paste goes one more step away.
    key_action(cx, PasteClipboard);
    assert_eq!(box_count(&view, cx), 6);
    assert_eq!(history_len(&task, cx), 3);
}

#[gpui::test]
async fn clipboard_paste_in_another_sketchs_view_works(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path(), true);
    let mut other = Diagram::new_freeform("Other", Direction::Right);
    other.nodes = vec![boxed("x", 0)];
    std::fs::write(canvas_path(&task, "other"), render(&other)).unwrap();
    let store = new_store(cx, &temp);
    let (flow, mut flow_cx) = tab(cx, &task, &store, "flow");
    let (sketch, mut sketch_cx) = tab(cx, &task, &store, "other");

    flow.update(&mut flow_cx, |view, cx| {
        select::select(view, "a", cx);
        select::toggle(view, "b", cx);
    });
    key_action(&mut flow_cx, CopySelection);
    key_action(&mut sketch_cx, PasteClipboard);

    let ids = node_ids_of(&sketch, &mut sketch_cx);
    assert_eq!(ids.len(), 3, "{ids:?}");
    let written = parse(
        "other",
        &std::fs::read_to_string(canvas_path(&task, "other")).unwrap(),
    )
    .unwrap();
    assert_eq!(written.nodes.len(), 3);
    assert_eq!(
        on_disk(&task).nodes.len(),
        2,
        "the source sketch is unchanged"
    );
    let history = sketch_cx.update(|_, cx| commit::history(&task, "other", cx));
    assert_eq!(history.borrow().len(), 1);
}

#[gpui::test]
async fn clipboard_after_an_unrelated_kill_paste_inserts_that_text_as_one_label(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    select_boxes(&view, &["a"], cx);
    key_action(cx, CopySelection);
    // A kill in an editor: the ring and the clipboard get the text.
    cx.update(|_, cx| {
        kill_ring::push_plain_text("call the billing team".to_string(), cx);
        kill_ring::write_newest_to_clipboard(cx);
    });

    key_action(cx, PasteClipboard);
    let shown = shown_of(&view, cx);
    assert_eq!(shown.nodes.len(), 3, "one label, not the copied box");
    let label = shown
        .nodes
        .iter()
        .find(|node| node.id != "a" && node.id != "b")
        .unwrap();
    assert_eq!(label.text.as_deref(), Some("call the billing team"));
    assert_eq!(
        label.bongos.as_ref().and_then(|meta| meta.role.clone()),
        Some(bongos_diagram_model::NodeRole::Label)
    );
    assert_eq!(history_len(&task, cx), 1);
    assert_eq!(on_disk(&task).nodes.len(), 3);
}

#[gpui::test]
async fn clipboard_paste_with_an_empty_kill_ring_and_undo_with_no_history_say_there_is_nothing(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    key_action(cx, PasteClipboard);
    assert_eq!(
        view.read_with(cx, |view, _| clipboard::notice(view).map(str::to_string)),
        Some(clipboard::NOTHING_TO_PASTE.to_string())
    );
    key_action(cx, UndoEdit);
    assert_eq!(
        undo_notice(&view, cx),
        Some(undo::NOTHING_TO_UNDO.to_string())
    );
    key_action(cx, RedoEdit);
    assert_eq!(
        undo_notice(&view, cx),
        Some(undo::NOTHING_TO_REDO.to_string())
    );
    key_action(cx, UndoTree);
    assert_eq!(
        undo_notice(&view, cx),
        Some(undo::NOTHING_TO_UNDO.to_string())
    );
    assert_eq!(box_count(&view, cx), 2);
    assert_eq!(history_len(&task, cx), 0);
}

#[gpui::test]
async fn clipboard_cut_then_paste_puts_the_box_back_in_place(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    let cut = node_of(&view, "a", cx);
    select_ids(&view, &["a"], cx);
    key_action(cx, CutSelection);
    assert_eq!(node_ids_of(&view, cx), ["b"]);
    assert_eq!(history_len(&task, cx), 1, "the cut is one step");

    key_action(cx, PasteClipboard);
    let shown = shown_of(&view, cx);
    let pasted = shown
        .nodes
        .iter()
        .find(|node| node.id != "b")
        .expect("the pasted box");
    assert_eq!(pasted.text, cut.text);
    assert_eq!(
        (pasted.x(), pasted.y()),
        (cut.x(), cut.y()),
        "the first paste after a cut lands where the box was"
    );
    assert_eq!(history_len(&task, cx), 2, "the paste is one step");
    assert_eq!(on_disk(&task), shown);
}

/// Runs `action` on the sketch, checks it made exactly one step, and keeps the file it wrote.
fn step(
    task: &Path,
    snapshots: &mut Vec<Diagram>,
    cx: &mut VisualTestContext,
    what: &str,
    action: impl FnOnce(&mut VisualTestContext),
) {
    action(cx);
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
    assert_eq!(history_len(task, cx), snapshots.len(), "{what} is one step");
    let written = on_disk(task);
    assert_ne!(
        Some(&written),
        snapshots.last(),
        "{what} changed the sketch"
    );
    snapshots.push(written);
}

#[gpui::test]
async fn undo_every_editing_kind_undoes_and_redoes_one_by_one_back_to_an_empty_sketch(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_sketch(cx, &temp);
    let mut snapshots = vec![on_disk(&task)];
    assert!(snapshots[0].nodes.is_empty());
    let escape = |cx: &mut VisualTestContext| {
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear());
    };

    step(&task, &mut snapshots, cx, "new box", |cx| {
        key_action(cx, NewBox);
        escape(cx);
        key_action(cx, SelectTool);
    });
    step(&task, &mut snapshots, cx, "edit title", |cx| {
        start_edit(&view, "n1", cx);
        type_text(&view, "Auth service", cx);
        escape(cx);
    });
    step(&task, &mut snapshots, cx, "new connected box", |cx| {
        view.update(cx, |view, cx| select::select(view, "n1", cx));
        key_action(cx, NewConnectedBox);
        escape(cx);
    });
    step(&task, &mut snapshots, cx, "new branch box", |cx| {
        view.update(cx, |view, cx| select::select(view, "n1", cx));
        key_action(cx, NewBranchBox);
        escape(cx);
        key_action(cx, SelectTool);
    });
    step(&task, &mut snapshots, cx, "move", |cx| {
        let node = node_of(&view, "n1", cx);
        let (x, y) = (node.x() + 10.0, node.y() + 10.0);
        let alt = Modifiers {
            alt: true,
            ..Modifiers::none()
        };
        drag_between(&view, (x, y), (x - 40.0, y - 70.0), alt, cx);
    });
    step(&task, &mut snapshots, cx, "resize", |cx| {
        select_boxes(&view, &["n1"], cx);
        cx.dispatch_action(ResizeRight { count: Some(2) });
    });
    step(&task, &mut snapshots, cx, "connect", |cx| {
        view.update(cx, |view, cx| {
            assert!(arrows::connect(view, "n2", "n3", cx));
        });
    });
    step(&task, &mut snapshots, cx, "arrow label", |cx| {
        view.update(cx, |view, cx| arrows::set_label(view, "e1", "calls", cx));
    });
    step(&task, &mut snapshots, cx, "arrow style", |cx| {
        view.update(cx, |view, cx| {
            arrows::set_style(view, "e1", EdgeStyle::Async, cx)
        });
    });
    step(&task, &mut snapshots, cx, "reverse", |cx| {
        view.update(cx, |view, cx| arrows::reverse(view, "e1", cx));
    });
    step(&task, &mut snapshots, cx, "disconnect", |cx| {
        select_boxes(&view, &["n2", "n3"], cx);
        view.update(cx, |view, cx| arrows::disconnect(view, cx));
    });
    step(&task, &mut snapshots, cx, "kind", |cx| {
        select_ids(&view, &["n1"], cx);
        pick_index(&view, 2, cx);
        key_action(cx, SetKind);
    });
    step(&task, &mut snapshots, cx, "align", |cx| {
        select_boxes(&view, &["n1", "n2", "n3"], cx);
        key_action(cx, AlignLeft);
    });
    step(&task, &mut snapshots, cx, "distribute", |cx| {
        select_boxes(&view, &["n1", "n2", "n3"], cx);
        key_action(cx, DistributeVertical);
    });
    step(&task, &mut snapshots, cx, "auto-layout", |cx| {
        view.update(cx, |view, cx| select::clear(view, cx));
        key_action(cx, AutoLayout);
    });
    step(&task, &mut snapshots, cx, "group", |cx| {
        select_ids(&view, &["n2", "n3"], cx);
        key_action(cx, Group);
        escape(cx);
    });
    step(&task, &mut snapshots, cx, "duplicate", |cx| {
        select_ids(&view, &["n1"], cx);
        key_action(cx, DuplicateSelection);
    });
    step(&task, &mut snapshots, cx, "paste", |cx| {
        select_ids(&view, &["n1"], cx);
        key_action(cx, CopySelection);
        key_action(cx, PasteClipboard);
    });
    step(&task, &mut snapshots, cx, "cut", |cx| {
        select_ids(&view, &["n1"], cx);
        key_action(cx, CutSelection);
    });
    step(&task, &mut snapshots, cx, "delete", |cx| {
        select_ids(&view, &["n2"], cx);
        key_action(cx, DeleteSelection);
    });

    // The pick names what each step changed.
    let history = cx.update(|_, cx| commit::history(&task, "flow", cx));
    let labels: Vec<String> = undo::entries(&history.borrow())
        .into_iter()
        .map(|entry| entry.label.trim().trim_end_matches(" (now)").to_string())
        .collect();
    for expected in ["edit title Auth service", "move 1 box", "delete 1 box"] {
        assert!(
            labels.iter().any(|label| label == expected),
            "{expected}: {labels:?}"
        );
    }

    // Back to the empty sketch, one undo per step, each one write.
    for at in (0..snapshots.len() - 1).rev() {
        key_action(cx, UndoEdit);
        assert_eq!(current_step(&task, cx), at, "undo to step {at}");
        assert_eq!(on_disk(&task), snapshots[at], "the file after undo to {at}");
        assert_eq!(
            shown_of(&view, cx),
            snapshots[at],
            "shown after undo to {at}"
        );
    }
    assert!(on_disk(&task).nodes.is_empty());
    key_action(cx, UndoEdit);
    assert_eq!(
        undo_notice(&view, cx),
        Some(undo::NOTHING_TO_UNDO.to_string())
    );

    // And forward again, one redo per step.
    for at in 1..snapshots.len() {
        key_action(cx, RedoEdit);
        assert_eq!(current_step(&task, cx), at, "redo to step {at}");
        assert_eq!(on_disk(&task), snapshots[at], "the file after redo to {at}");
        assert_eq!(
            shown_of(&view, cx),
            snapshots[at],
            "shown after redo to {at}"
        );
    }
    view.read_with(cx, |view, _| assert_eq!(view.error(), None));
}

#[gpui::test]
async fn undo_a_pick_in_the_tree_jumps_to_another_branch(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    add_box(&view, "c", 440, cx);
    let add_d = current_step(&task, cx) + 1;
    view.update(cx, |view, cx| {
        commit(
            view,
            "add d",
            vec![DiagramEdit::AddNode(boxed("d", 660))],
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    key_action(cx, UndoEdit);
    view.update(cx, |view, cx| {
        commit(
            view,
            "add e",
            vec![DiagramEdit::AddNode(boxed("e", 880))],
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    assert_eq!(node_ids_of(&view, cx), ["a", "b", "c", "e"]);

    // The pick lists every state, newest first, indented by depth, the current one marked.
    let history = cx.update(|_, cx| commit::history(&task, "flow", cx));
    let labels: Vec<String> = undo::entries(&history.borrow())
        .into_iter()
        .map(|entry| entry.label)
        .collect();
    assert_eq!(
        labels,
        [
            "    add e (now)",
            "    add d",
            "  add box",
            undo::START_LABEL
        ]
    );

    view.update(cx, |view, _| {
        view.set_edge_picker(Some(Box::new(|choices| {
            choices
                .iter()
                .position(|choice| choice.label.trim() == "add d")
        })));
    });
    key_action(cx, UndoTree);
    assert_eq!(current_step(&task, cx), add_d);
    assert_eq!(node_ids_of(&view, cx), ["a", "b", "c", "d"]);
    let ids: Vec<String> = on_disk(&task).nodes.into_iter().map(|n| n.id).collect();
    assert_eq!(ids, ["a", "b", "c", "d"]);
    assert_eq!(history.borrow().len(), 3, "both branches stay");
    assert_eq!(history.borrow().depth(add_d), 2);
    assert_eq!(History::ROOT, 0);
}

#[gpui::test]
async fn undo_refused_after_an_outside_change_says_why(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_flat(cx, &temp);
    view.update(cx, |view, cx| {
        let edit = DiagramEdit::MoveTo {
            id: "a".to_string(),
            x: 0,
            y: 300,
        };
        commit(view, "move 1 box", vec![edit], cx).unwrap();
    });
    cx.run_until_parked();
    // Another tool deletes the box.
    let mut outside = on_disk(&task);
    outside.nodes.retain(|node| node.id != "a");
    std::fs::write(canvas_path(&task, "flow"), render(&outside)).unwrap();

    key_action(cx, UndoEdit);
    let notice = undo_notice(&view, cx).unwrap();
    assert!(notice.contains("move 1 box"), "{notice}");
    assert!(notice.contains("no box a"), "{notice}");
    assert_eq!(current_step(&task, cx), 1, "the history did not move");
    assert_eq!(on_disk(&task), outside, "the file was not written");
    view.read_with(cx, |view, _| {
        assert_eq!(view.error(), Some(notice.as_str()))
    });
    assert!(!view.update(cx, |view, cx| undo::has_failed(view, cx)));
}

#[gpui::test]
async fn undo_whose_write_fails_leaves_the_position_and_the_diagram_and_retry_moves_it(
    cx: &mut TestAppContext,
) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, store, view, cx) = open(cx, &temp, true);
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
    store.update(cx, |store, _| {
        store.set_before_compare(Some(Arc::new(|_| Err(std::io::Error::other("read-only")))))
    });

    key_action(cx, UndoEdit);
    assert_eq!(current_step(&task, cx), 1, "the position stays");
    assert_eq!(box_count(&view, cx), 3, "the diagram shown stays");
    assert_eq!(on_disk(&task).nodes.len(), 3);
    view.read_with(cx, |view, _| {
        assert!(view.error().unwrap().contains("read-only"));
    });
    assert!(view.update(cx, |view, cx| undo::has_failed(view, cx)));
    store.read_with(cx, |store, _| {
        assert!(
            store.pending(&task).is_empty(),
            "the undo is not kept for the next commit"
        )
    });

    // Still failing: nothing moves.
    assert!(view.update(cx, |view, cx| super::retry(view, cx)));
    cx.run_until_parked();
    assert_eq!(current_step(&task, cx), 1);
    assert_eq!(box_count(&view, cx), 3);

    // Access is back: the retry completes the undo.
    store.update(cx, |store, _| store.set_before_compare(None));
    assert!(view.update(cx, |view, cx| super::retry(view, cx)));
    cx.run_until_parked();
    assert_eq!(current_step(&task, cx), History::ROOT);
    assert_eq!(box_count(&view, cx), 2);
    assert_eq!(on_disk(&task).nodes.len(), 2);
    view.read_with(cx, |view, _| assert_eq!(view.error(), None));
    assert!(!view.update(cx, |view, cx| undo::has_failed(view, cx)));
}

#[gpui::test]
async fn undo_in_one_tab_is_seen_by_another_tab_on_the_same_sketch(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path(), true);
    let store = new_store(cx, &temp);
    let (first, mut first_cx) = tab(cx, &task, &store, "flow");
    let (second, mut second_cx) = tab(cx, &task, &store, "flow");
    first.update(&mut first_cx, |view, cx| {
        let edits = ["a", "b"]
            .into_iter()
            .map(|id| DiagramEdit::MoveTo {
                id: id.to_string(),
                x: 500,
                y: 500,
            })
            .collect();
        commit(view, "move 2 boxes", edits, cx).unwrap();
    });
    first_cx.run_until_parked();
    assert_eq!(node_of(&second, "a", &mut second_cx).y(), 500.0);

    key_action(&mut second_cx, UndoEdit);
    first_cx.run_until_parked();
    assert_eq!(node_of(&first, "a", &mut first_cx).y(), 0.0);
    assert_eq!(node_of(&second, "b", &mut second_cx).x(), 220.0);
    assert_eq!(current_step(&task, &mut first_cx), History::ROOT);
    assert_eq!(on_disk(&task).nodes[0].y(), 0.0);

    key_action(&mut first_cx, RedoEdit);
    second_cx.run_until_parked();
    assert_eq!(node_of(&second, "a", &mut second_cx).y(), 500.0);
}

#[gpui::test]
async fn undo_a_change_while_an_undo_is_being_written_is_refused_in_every_tab(
    cx: &mut TestAppContext,
) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path(), true);
    let store = new_store(cx, &temp);
    let (first, mut first_cx) = tab(cx, &task, &store, "flow");
    let (second, mut second_cx) = tab(cx, &task, &store, "flow");
    let add = |id: &str, x: i64| vec![DiagramEdit::AddNode(boxed(id, x))];
    first.update(&mut first_cx, |view, cx| {
        commit(view, "add c", add("c", 440), cx).unwrap();
    });
    first_cx.run_until_parked();
    second_cx.run_until_parked();

    // The undo is queued, not written yet: a change in either tab is refused.
    first.update_in(&mut first_cx, |view, window, cx| {
        undo::undo(view, Some(window), cx);
        assert_eq!(
            commit(view, "add d", add("d", 660), cx),
            Err(EditError::Saving)
        );
    });
    second.update(&mut second_cx, |view, cx| {
        assert_eq!(
            commit(view, "add e", add("e", 880), cx),
            Err(EditError::Saving)
        );
        assert_eq!(view.error(), Some(undo::STILL_SAVING));
    });
    first_cx.run_until_parked();
    second_cx.run_until_parked();

    // The undo landed alone: the history and the file agree, and the redo is still there.
    assert_eq!(current_step(&task, &mut first_cx), History::ROOT);
    assert_eq!(history_len(&task, &mut first_cx), 1);
    let ids: Vec<String> = on_disk(&task).nodes.into_iter().map(|n| n.id).collect();
    assert_eq!(ids, ["a", "b"]);
    assert_eq!(
        undo_notice(&first, &mut first_cx).as_deref(),
        Some("Undid add c")
    );
    first.read_with(&mut first_cx, |view, _| assert_eq!(view.error(), None));
    second.read_with(&mut second_cx, |view, _| {
        assert_eq!(
            view.error(),
            None,
            "the refused change's banner goes with the undo"
        )
    });
    key_action(&mut second_cx, RedoEdit);
    assert_eq!(current_step(&task, &mut second_cx), 1);
    assert_eq!(node_ids_of(&second, &mut second_cx), ["a", "b", "c"]);
}

#[gpui::test]
async fn undo_while_a_change_is_being_written_is_refused_in_every_tab(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path(), true);
    let store = new_store(cx, &temp);
    let (first, mut first_cx) = tab(cx, &task, &store, "flow");
    let (second, mut second_cx) = tab(cx, &task, &store, "flow");

    // The change is queued, not written yet: an undo, a redo or a pick in either tab is refused.
    first.update(&mut first_cx, |view, cx| {
        commit(
            view,
            "add c",
            vec![DiagramEdit::AddNode(boxed("c", 440))],
            cx,
        )
        .unwrap();
    });
    for (view, cx) in [(&first, &mut first_cx), (&second, &mut second_cx)] {
        view.update_in(cx, |view, window, cx| {
            undo::undo(view, Some(window), cx);
            assert_eq!(undo::notice(view), Some(undo::CHANGE_SAVING));
            undo::go_to(view, History::ROOT, Some(window), cx);
            assert_eq!(undo::notice(view), Some(undo::CHANGE_SAVING));
        });
    }
    first_cx.run_until_parked();
    second_cx.run_until_parked();
    assert_eq!(current_step(&task, &mut first_cx), 1, "nothing moved");
    assert_eq!(on_disk(&task).nodes.len(), 3);

    // Once it is written, the undo goes through.
    key_action(&mut second_cx, UndoEdit);
    first_cx.run_until_parked();
    assert_eq!(current_step(&task, &mut second_cx), History::ROOT);
    assert_eq!(on_disk(&task).nodes.len(), 2);
    assert_eq!(node_ids_of(&first, &mut first_cx), ["a", "b"]);
}

#[gpui::test]
async fn undo_after_a_failed_change_is_refused_until_its_retry_is_written(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, store, view, cx) = open(cx, &temp, true);
    store.update(cx, |store, _| {
        store.set_before_compare(Some(Arc::new(|_| Err(std::io::Error::other("read-only")))))
    });
    view.update(cx, |view, cx| {
        commit(
            view,
            "add c",
            vec![DiagramEdit::AddNode(boxed("c", 440))],
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    key_action(cx, UndoEdit);
    assert_eq!(undo_notice(&view, cx).as_deref(), Some(undo::UNSAVED_FIRST));

    // The retry is in flight: the pending batch left the store, and the undo still waits for it.
    store.update(cx, |store, _| store.set_before_compare(None));
    view.update_in(cx, |view, window, cx| {
        assert!(super::retry(view, cx));
        undo::undo(view, Some(window), cx);
        assert_eq!(undo::notice(view), Some(undo::CHANGE_SAVING));
    });
    cx.run_until_parked();
    assert_eq!(on_disk(&task).nodes.len(), 3);

    key_action(cx, UndoEdit);
    assert_eq!(current_step(&task, cx), History::ROOT);
    assert_eq!(on_disk(&task).nodes.len(), 2);
    assert_eq!(
        box_count(&view, cx),
        2,
        "the undone change does not come back"
    );
}

#[gpui::test]
async fn undo_while_a_structured_tab_retries_a_failed_change_of_the_sketch_is_refused(
    cx: &mut TestAppContext,
) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path(), true);
    // A structured diagram of the same task, with a group to collapse.
    let mut review = Diagram::default();
    review.nodes = vec![boxed("g", 0), boxed("x", 220)];
    crate::store::edit::apply_all(
        &mut review,
        &[DiagramEdit::SetParent {
            id: "x".to_string(),
            parent: Some("g".to_string()),
        }],
    )
    .unwrap();
    std::fs::write(canvas_path(&task, "review"), render(&review)).unwrap();
    let store = new_store(cx, &temp);
    let (sketch, mut sketch_cx) = tab(cx, &task, &store, "flow");
    let (structured, mut structured_cx) = tab(cx, &task, &store, "review");

    // The sketch's change fails and is pending.
    let flow = canvas_path(&task, "flow");
    store.update(cx, |store, _| {
        store.set_before_compare(Some(Arc::new(move |path| {
            if path == flow {
                Err(std::io::Error::other("read-only"))
            } else {
                Ok(())
            }
        })))
    });
    sketch.update(&mut sketch_cx, |view, cx| {
        commit(
            view,
            "add c",
            vec![DiagramEdit::AddNode(boxed("c", 440))],
            cx,
        )
        .unwrap();
    });
    sketch_cx.run_until_parked();
    assert_eq!(on_disk(&task).nodes.len(), 2);

    // A change in the structured tab retries the sketch's batch: the undo waits for it.
    store.update(cx, |store, _| store.set_before_compare(None));
    structured.update(&mut structured_cx, |view, cx| {
        view.set_all_collapsed(true, cx);
    });
    sketch.update_in(&mut sketch_cx, |view, window, cx| {
        undo::undo(view, Some(window), cx);
        assert_eq!(undo::notice(view), Some(undo::CHANGE_SAVING));
    });
    sketch_cx.run_until_parked();
    structured_cx.run_until_parked();
    assert_eq!(current_step(&task, &mut sketch_cx), 1, "nothing moved");
    assert_eq!(on_disk(&task).nodes.len(), 3);

    // Once written, the undo goes through and the change does not come back.
    key_action(&mut sketch_cx, UndoEdit);
    sketch_cx.run_until_parked();
    assert_eq!(current_step(&task, &mut sketch_cx), History::ROOT);
    assert_eq!(on_disk(&task).nodes.len(), 2);
    assert_eq!(box_count(&sketch, &mut sketch_cx), 2);
    assert!(store.read_with(cx, |store, _| store.pending(&task).is_empty()));
}

// The bundled Emacs keymap in a title edit.

/// Binds the keys of the bundled Emacs keymap, as the app does.
fn bind_emacs_keymap(cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        let content = include_str!("../../../assets/keymaps/linux/emacs.json");
        let bindings = match settings::KeymapFile::load(content, cx) {
            settings::KeymapFileLoadResult::Success { key_bindings }
            | settings::KeymapFileLoadResult::SomeFailedToLoad { key_bindings, .. } => key_bindings,
            _ => panic!("the emacs keymap did not load"),
        };
        cx.bind_keys(bindings);
    });
}

#[gpui::test]
async fn keymap_escape_in_a_title_edit_commits_the_title_and_frees_the_canvas_keys(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open_sketch(cx, &temp);
    bind_emacs_keymap(cx);
    key_action(cx, NewBox);
    type_text(&view, "gateway", cx);

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(editing_id(&view, cx), None);
    assert_eq!(text_of(&view, "n1", cx).as_deref(), Some("gateway"));
    assert_eq!(on_disk(&task).nodes[0].text.as_deref(), Some("gateway"));
    let focused = view.update_in(cx, |view, window, cx| {
        view.focus_handle(cx).contains_focused(window, cx)
    });
    assert!(focused, "the canvas has the focus again");
}

#[gpui::test]
async fn keymap_c_k_in_a_title_edit_commits_the_title_and_sets_the_kind_of_that_box(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (_, view, cx) = open_sketch(cx, &temp);
    bind_emacs_keymap(cx);
    key_action(cx, NewBox);
    type_text(&view, "Users db", cx);
    // The pick answers `db`, the third choice.
    pick_index(&view, 2, cx);

    cx.simulate_keystrokes("ctrl-k");
    cx.run_until_parked();
    assert_eq!(editing_id(&view, cx), None);
    assert_eq!(text_of(&view, "n1", cx).as_deref(), Some("Users db"));
    assert_eq!(kind_of(&node_of(&view, "n1", cx)), Some(Kind::Db));
}

#[gpui::test]
async fn keymap_up_and_down_in_a_multi_line_title_move_the_cursor_until_an_edge(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (_, view, cx) = open_sketch(cx, &temp);
    bind_emacs_keymap(cx);
    key_action(cx, NewBox);
    type_text(&view, "one\ntwo", cx);

    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    assert_eq!(box_count(&view, cx), 1, "Up from the second line moves");
    assert_eq!(editing_id(&view, cx).as_deref(), Some("n1"));
    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    assert_eq!(
        box_count(&view, cx),
        2,
        "Up on the first line makes a sibling"
    );
}
