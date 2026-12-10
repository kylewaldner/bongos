//! Selection, expand and collapse, nudges and layout in the diagram tab. Real files in a temporary
//! directory; the store watches through the fake file system, so a change made outside is read
//! by asking the store to reload.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use bongos_diagram_model::{Diagram, DiagramMeta, Direction, Edge, Node, NodeMeta, NodeType};
use bongos_diagram_model::{parse, render};
use fs::FakeFs;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, TestAppContext, VisualTestContext, point, px,
};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::{DiagramView, DiagramViewEvent, ViewRow};
use crate::DiagramSettings;
use crate::actions::{
    AutoLayout, ClearSelection, Close, Collapse, Expand, FollowEdgeIn, FollowEdgeOut, SelectDown,
    SelectFirstChild, SelectLeft, SelectNextBox, SelectParent, SelectPreviousBox, SelectRight,
    SelectUp, ToggleDirection,
};
use crate::layout_run::layout_edits;
use crate::store::DiagramStore;
use crate::store::disk::canvas_path;
use crate::store::edit::DiagramEdit;

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DiagramSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().enabled = Some(true);
            });
        });
    });
}

fn boxed(id: &str, x: i64, y: i64) -> Node {
    let mut node = Node::new(id, NodeType::Text, x, y, 160, 60);
    node.text = Some(format!("# Box {id}"));
    node
}

fn in_group(mut node: Node, group: &str) -> Node {
    node.bongos.get_or_insert_with(NodeMeta::default).parent = Some(group.to_string());
    node
}

/// Boxes a, b, c and d with arrows a → b, a → c and b → d, and a group g holding k1 and k2,
/// collapsed or not.
fn fixture(collapsed: bool) -> Diagram {
    let mut group = Node::new("g", NodeType::Group, 0, 400, 400, 200);
    group.label = Some("Group".to_string());
    group.bongos = Some(NodeMeta {
        collapsed: Some(collapsed),
        ..NodeMeta::default()
    });
    Diagram {
        nodes: vec![
            boxed("a", 0, 0),
            boxed("b", 300, 0),
            boxed("c", 0, 150),
            boxed("d", 600, 0),
            group,
            in_group(boxed("k1", 20, 440), "g"),
            in_group(boxed("k2", 220, 440), "g"),
        ],
        edges: vec![
            Edge::new("ab", "a", "b"),
            Edge::new("ac", "a", "c"),
            Edge::new("bd", "b", "d"),
        ],
        bongos: Some(DiagramMeta {
            title: Some("Flow".to_string()),
            ..DiagramMeta::default()
        }),
        ..Diagram::default()
    }
}

/// Three boxes in a chain a → b → c, all at the origin: no layout yet.
fn chain() -> Diagram {
    Diagram {
        nodes: vec![boxed("a", 0, 0), boxed("b", 0, 0), boxed("c", 0, 0)],
        edges: vec![Edge::new("ab", "a", "b"), Edge::new("bc", "b", "c")],
        ..Diagram::default()
    }
}

/// A task directory under `root` whose diagram `flow` is `diagram`.
fn seed(root: &Path, diagram: &Diagram) -> PathBuf {
    let task = root.join("task");
    let path = canvas_path(&task, "flow");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, render(diagram)).unwrap();
    task
}

fn on_disk(task: &Path) -> Diagram {
    let path = canvas_path(task, "flow");
    parse("flow", &std::fs::read_to_string(path).unwrap()).unwrap()
}

fn node<'a>(diagram: &'a Diagram, id: &str) -> &'a Node {
    diagram.nodes.iter().find(|node| node.id == id).unwrap()
}

fn position(diagram: &Diagram, id: &str) -> (f64, f64) {
    let node = node(diagram, id);
    (node.x(), node.y())
}

fn pinned(diagram: &Diagram, id: &str) -> bool {
    node(diagram, id)
        .bongos
        .as_ref()
        .is_some_and(|meta| meta.is_pinned())
}

fn new_store(cx: &mut TestAppContext, state_dir: &Path) -> Entity<DiagramStore> {
    let fs = FakeFs::new(cx.executor());
    let state_dir = state_dir.to_path_buf();
    cx.new(|_| {
        let mut store = DiagramStore::new(fs);
        store.set_state_dir(state_dir);
        store
    })
}

fn row() -> ViewRow {
    ViewRow::new("l1", "flow")
}

/// The settings, a task whose diagram is `diagram`, and a store.
fn setup(
    cx: &mut TestAppContext,
    temp: &TempDir,
    diagram: &Diagram,
) -> (PathBuf, Entity<DiagramStore>) {
    init(cx);
    let task = seed(temp.path(), diagram);
    let store = new_store(cx, &temp.path().join("state"));
    (task, store)
}

/// Loads the tab of a window, focuses it and paints it once.
fn ready(view: &Entity<DiagramView>, cx: &mut VisualTestContext) {
    cx.run_until_parked();
    view.update_in(cx, |view, window, cx| window.focus(&view.focus_handle, cx));
    cx.update(|window, cx| window.draw(cx).clear());
}

fn selected(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, _| view.selected().map(str::to_string))
}

/// Where the box `id` is painted, from the scene.
fn shown_at(view: &Entity<DiagramView>, cx: &mut VisualTestContext, id: &str) -> (f64, f64) {
    view.read_with(cx, |view, _| {
        let rect = view.rect_of(id).unwrap_or_else(|| panic!("{id} is shown"));
        (rect.x, rect.y)
    })
}

/// A point inside the box `id`, in the window.
fn inside(
    view: &Entity<DiagramView>,
    cx: &mut VisualTestContext,
    id: &str,
) -> gpui::Point<gpui::Pixels> {
    view.read_with(cx, |view, _| {
        let rect = view.rect_of(id).unwrap();
        let on_canvas = view
            .transform()
            .to_screen(bongos_diagram_model::layout::Point::new(
                rect.x + 10.0,
                rect.y + 10.0,
            ));
        view.viewport.get().origin + on_canvas
    })
}

fn press(view: &Entity<DiagramView>, cx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>) {
    view.update_in(cx, |view, window, cx| {
        view.on_mouse_down(
            &MouseDownEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            },
            window,
            cx,
        )
    });
}

fn move_to(view: &Entity<DiagramView>, cx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>) {
    view.update(cx, |view, cx| {
        view.on_mouse_move(
            &MouseMoveEvent {
                position: at,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            },
            cx,
        )
    });
}

fn release(view: &Entity<DiagramView>, cx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>) {
    view.update_in(cx, |view, window, cx| {
        view.on_mouse_up(
            &MouseUpEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: Modifiers::default(),
                click_count: 1,
            },
            window,
            cx,
        )
    });
}

/// Drags the box `id` by `dx` and `dy` pixels and drops it.
fn drag(view: &Entity<DiagramView>, cx: &mut VisualTestContext, id: &str, dx: f32, dy: f32) {
    let start = inside(view, cx, id);
    let end = start + point(px(dx), px(dy));
    press(view, cx, start);
    move_to(view, cx, start + point(px(dx / 2.0), px(dy / 2.0)));
    move_to(view, cx, end);
    release(view, cx, end);
}

#[gpui::test]
async fn tab_reaches_every_box_and_collapsed_children_once_expanded(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, store) = setup(cx, &temp, &fixture(true));
    let (view, cx) = cx.add_window_view(|_, cx| {
        DiagramView::new(
            row(),
            task.clone(),
            store.clone(),
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    ready(&view, cx);

    let mut seen = Vec::new();
    loop {
        cx.dispatch_action(SelectNextBox { count: None });
        let id = selected(&view, cx).unwrap();
        if seen.contains(&id) {
            assert_eq!(id, seen[0], "Tab wraps to the first box");
            break;
        }
        seen.push(id);
    }
    seen.sort();
    assert_eq!(seen, ["a", "b", "c", "d", "g"], "every box that shows");
    cx.dispatch_action(SelectPreviousBox { count: None });
    let last = selected(&view, cx).unwrap();
    cx.dispatch_action(SelectNextBox { count: None });
    assert_ne!(selected(&view, cx).unwrap(), last);

    view.update(cx, |view, cx| {
        view.select_box(Some("g".to_string()), true, cx)
    });
    cx.dispatch_action(Expand);
    cx.run_until_parked();
    assert!(
        !on_disk(&task).nodes[4]
            .bongos
            .as_ref()
            .unwrap()
            .is_collapsed()
    );
    let mut seen = Vec::new();
    for _ in 0..7 {
        cx.dispatch_action(SelectNextBox { count: None });
        seen.push(selected(&view, cx).unwrap());
    }
    seen.sort();
    assert_eq!(seen, ["a", "b", "c", "d", "g", "k1", "k2"]);
}

#[gpui::test]
async fn arrows_arrows_followed_parent_and_child_move_as_the_navigation_says(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (task, store) = setup(cx, &temp, &fixture(false));
    let (view, cx) = cx.add_window_view(|_, cx| {
        DiagramView::new(
            row(),
            task.clone(),
            store.clone(),
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    ready(&view, cx);
    let select = |id: &str, cx: &mut VisualTestContext| {
        view.update(cx, |view, cx| {
            view.select_box(Some(id.to_string()), true, cx)
        })
    };

    select("a", cx);
    cx.dispatch_action(SelectRight { count: None });
    assert_eq!(selected(&view, cx).unwrap(), "b");
    cx.dispatch_action(SelectLeft { count: None });
    assert_eq!(selected(&view, cx).unwrap(), "a");
    cx.dispatch_action(SelectDown { count: None });
    assert_eq!(selected(&view, cx).unwrap(), "c");
    cx.dispatch_action(SelectUp { count: None });
    assert_eq!(selected(&view, cx).unwrap(), "a");
    cx.dispatch_action(SelectRight { count: Some(2) });
    assert_eq!(
        selected(&view, cx).unwrap(),
        "d",
        "a count moves that many times"
    );

    // One arrow: straight there.
    select("b", cx);
    cx.dispatch_action(FollowEdgeOut { count: None });
    assert_eq!(selected(&view, cx).unwrap(), "d");
    cx.dispatch_action(FollowEdgeIn { count: None });
    assert_eq!(selected(&view, cx).unwrap(), "b");
    cx.dispatch_action(FollowEdgeIn { count: None });
    assert_eq!(selected(&view, cx).unwrap(), "a");

    // Several arrows: the person picks one.
    let offered = Rc::new(RefCell::new(Vec::new()));
    view.update(cx, |view, _| {
        let offered = offered.clone();
        view.set_edge_picker(Some(Box::new(move |choices| {
            offered
                .borrow_mut()
                .extend(choices.iter().map(|choice| choice.target.clone()));
            choices.iter().position(|choice| choice.target == "c")
        })));
    });
    cx.dispatch_action(FollowEdgeOut { count: None });
    assert_eq!(*offered.borrow(), ["b", "c"]);
    assert_eq!(selected(&view, cx).unwrap(), "c");

    select("k2", cx);
    cx.dispatch_action(SelectParent { count: None });
    assert_eq!(selected(&view, cx).unwrap(), "g");
    cx.dispatch_action(SelectFirstChild { count: None });
    assert_eq!(selected(&view, cx).unwrap(), "k1");

    view.read_with(cx, |view, _| {
        assert!(
            view.decorations()["k1"].selected,
            "the selected box is outlined"
        );
        assert!(view.decorations().get("g").is_none_or(|d| !d.selected));
    });
    cx.dispatch_action(ClearSelection);
    assert_eq!(selected(&view, cx), None);

    let events = Rc::new(RefCell::new(Vec::new()));
    let _subscription = cx.update(|_, cx| {
        let events = events.clone();
        cx.subscribe(&view, move |_, event: &DiagramViewEvent, _| {
            events.borrow_mut().push(event.clone())
        })
    });
    cx.dispatch_action(Close);
    assert!(events.borrow().contains(&DiagramViewEvent::Close));
}

#[gpui::test]
async fn a_dragged_box_is_written_as_a_pin_and_stays_after_reopening(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let diagram = fixture(false);
    let (task, store) = setup(cx, &temp, &diagram);
    let (view, vcx) = cx.add_window_view(|_, cx| {
        DiagramView::new(
            row(),
            task.clone(),
            store.clone(),
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    ready(&view, vcx);

    drag(&view, vcx, "b", 40.0, 25.0);
    assert_eq!(
        shown_at(&view, vcx, "b"),
        (340.0, 25.0),
        "on screen at once"
    );
    vcx.run_until_parked();
    let written = on_disk(&task);
    assert_eq!(position(&written, "b"), (340.0, 25.0));
    assert!(pinned(&written, "b"));
    assert_eq!(position(&written, "a"), (0.0, 0.0));
    view.read_with(vcx, |view, _| {
        assert_eq!(view.error(), None);
        assert!(
            view.placed.is_empty(),
            "written, so no longer kept over the file"
        );
        assert_eq!(view.selected(), Some("b"));
    });

    drop(view);
    vcx.update(|_, _| {});
    vcx.run_until_parked();
    let store = new_store(cx, &temp.path().join("state"));
    let reopened = cx
        .update(|cx| {
            DiagramView::from_row(
                &row(),
                Some(task.clone()),
                store.clone(),
                gpui::WeakEntity::new_invalid(),
                cx,
            )
        })
        .unwrap();
    cx.run_until_parked();
    reopened.read_with(cx, |view, _| {
        let rect = view.rect_of("b").unwrap();
        assert_eq!((rect.x, rect.y), (340.0, 25.0));
        assert!(pinned(view.diagram().unwrap(), "b"));
    });
}

#[gpui::test]
async fn auto_layout_moves_everything_keeps_a_nudge_and_clears_it_with_the_prefix(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let start = chain();
    let (task, store) = setup(cx, &temp, &start);
    let (view, cx) = cx.add_window_view(|_, cx| {
        DiagramView::new(
            row(),
            task.clone(),
            store.clone(),
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    ready(&view, cx);

    // No pins: every box goes where the engine puts it.
    let expected = layout_edits(&start, Direction::Right, false).unwrap();
    cx.dispatch_action(AutoLayout);
    cx.run_until_parked();
    let laid_out = on_disk(&task);
    for edit in &expected {
        let DiagramEdit::Place { id, x, y, .. } = edit else {
            panic!("only places: {edit:?}");
        };
        assert_eq!(position(&laid_out, id), (*x as f64, *y as f64), "{id}");
    }
    let (ax, bx, cx_) = (
        position(&laid_out, "a").0,
        position(&laid_out, "b").0,
        position(&laid_out, "c").0,
    );
    assert!(ax < bx && bx < cx_, "the chain runs left to right");
    let c_laid_out = position(&laid_out, "c");

    drag(&view, cx, "c", 50.0, 300.0);
    cx.run_until_parked();
    let nudged = (c_laid_out.0 + 50.0, c_laid_out.1 + 300.0);
    assert_eq!(position(&on_disk(&task), "c"), nudged);

    cx.dispatch_action(AutoLayout);
    cx.run_until_parked();
    let kept = on_disk(&task);
    assert_eq!(
        position(&kept, "c"),
        nudged,
        "the nudge survives auto-layout"
    );
    assert!(pinned(&kept, "c"));
    assert_eq!(position(&kept, "a"), position(&laid_out, "a"));
    assert_eq!(shown_at(&view, cx, "c"), nudged);

    // C-u L: the pins are cleared first, so the nudged box is laid out again.
    view.update(cx, |view, cx| view.auto_layout(true, cx));
    cx.run_until_parked();
    let cleared = on_disk(&task);
    assert!(!pinned(&cleared, "c"));
    assert_eq!(position(&cleared, "c"), c_laid_out);
    assert_eq!(shown_at(&view, cx, "c"), c_laid_out);
}

#[gpui::test]
async fn toggle_direction_flips_the_flow_in_the_file_and_keeps_pins(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, store) = setup(cx, &temp, &chain());
    let (view, cx) = cx.add_window_view(|_, cx| {
        DiagramView::new(
            row(),
            task.clone(),
            store.clone(),
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    ready(&view, cx);
    cx.dispatch_action(AutoLayout);
    cx.run_until_parked();
    drag(&view, cx, "c", 500.0, 0.0);
    cx.run_until_parked();
    let nudged = position(&on_disk(&task), "c");

    cx.dispatch_action(ToggleDirection);
    cx.run_until_parked();
    let down = on_disk(&task);
    assert_eq!(
        down.bongos.as_ref().and_then(|meta| meta.direction.clone()),
        Some(Direction::Down)
    );
    assert!(position(&down, "a").1 < position(&down, "b").1, "a above b");
    assert_eq!(position(&down, "c"), nudged, "the pin is kept");

    cx.dispatch_action(ToggleDirection);
    cx.run_until_parked();
    let right = on_disk(&task);
    assert_eq!(
        right
            .bongos
            .as_ref()
            .and_then(|meta| meta.direction.clone()),
        Some(Direction::Right)
    );
    assert!(position(&right, "a").0 < position(&right, "b").0);
}

#[gpui::test]
async fn collapse_is_written_to_the_file_and_stays_after_reopening(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, store) = setup(cx, &temp, &fixture(false));
    let (view, vcx) = cx.add_window_view(|_, cx| {
        DiagramView::new(
            row(),
            task.clone(),
            store.clone(),
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    ready(&view, vcx);
    view.update(vcx, |view, cx| {
        view.select_box(Some("k1".to_string()), true, cx)
    });
    vcx.dispatch_action(SelectParent { count: None });
    vcx.dispatch_action(Collapse);
    vcx.run_until_parked();
    assert!(
        node(&on_disk(&task), "g")
            .bongos
            .as_ref()
            .unwrap()
            .is_collapsed()
    );
    view.read_with(vcx, |view, _| {
        assert!(
            view.rect_of("k1").is_none(),
            "hidden inside the collapsed group"
        );
        assert_eq!(view.selected(), Some("g"));
    });

    drop(view);
    vcx.update(|_, _| {});
    vcx.run_until_parked();
    let store = new_store(cx, &temp.path().join("state"));
    let reopened = cx
        .update(|cx| {
            DiagramView::from_row(
                &row(),
                Some(task.clone()),
                store.clone(),
                gpui::WeakEntity::new_invalid(),
                cx,
            )
        })
        .unwrap();
    cx.run_until_parked();
    reopened.read_with(cx, |view, _| {
        assert!(view.rect_of("g").is_some());
        assert!(view.rect_of("k1").is_none() && view.rect_of("k2").is_none());
    });

    reopened.update(cx, |view, cx| view.set_all_collapsed(false, cx));
    cx.run_until_parked();
    assert!(
        !node(&on_disk(&task), "g")
            .bongos
            .as_ref()
            .unwrap()
            .is_collapsed()
    );
    reopened.read_with(cx, |view, _| assert!(view.rect_of("k1").is_some()));
}

#[gpui::test]
async fn a_click_selects_and_shows_the_popover_without_taking_focus(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let mut diagram = fixture(false);
    let meta = diagram.nodes[0]
        .bongos
        .get_or_insert_with(NodeMeta::default);
    meta.kind = Some(bongos_diagram_model::Kind::Function);
    meta.note = Some("notes/flow/a.md".to_string());
    let task = seed(temp.path(), &diagram);
    let note = task.join("notes/flow/a.md");
    std::fs::create_dir_all(note.parent().unwrap()).unwrap();
    std::fs::write(
        &note,
        "# Box a\ndiagram: diagrams/flow.canvas · box: a\n\nChecks the order first.\n",
    )
    .unwrap();
    let store = new_store(cx, &temp.path().join("state"));
    let (view, cx) = cx.add_window_view(|_, cx| {
        DiagramView::new(
            row(),
            task.clone(),
            store.clone(),
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
    let focused = |view: &Entity<DiagramView>, cx: &mut VisualTestContext| {
        cx.update(|window, cx| view.read(cx).focus_handle.is_focused(window))
    };
    assert!(!focused(&view, cx));

    let on_a = inside(&view, cx, "a");
    cx.simulate_click(on_a, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(selected(&view, cx).as_deref(), Some("a"));
    assert!(!focused(&view, cx), "a click on a box does not take focus");
    view.read_with(cx, |view, _| {
        let popover = view.popover().expect("the popover shows");
        assert_eq!(popover.summary.title, "Box a");
        assert_eq!(popover.summary.kind, "function");
        assert_eq!(popover.excerpt.as_deref(), Some("Checks the order first."));
    });
    cx.update(|window, cx| window.draw(cx).clear());

    let empty = view.read_with(cx, |view, _| {
        view.viewport.get().origin + point(px(700.0), px(300.0))
    });
    cx.simulate_click(empty, Modifiers::default());
    assert!(
        focused(&view, cx),
        "a click on empty canvas focuses the tab"
    );
    view.read_with(cx, |view, _| assert!(view.popover().is_none()));
}

#[gpui::test]
async fn a_failed_write_keeps_the_nudge_on_screen_and_the_next_edit_retries_it(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (task, store) = setup(cx, &temp, &fixture(false));
    let (view, cx) = cx.add_window_view(|_, cx| {
        DiagramView::new(
            row(),
            task.clone(),
            store.clone(),
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    ready(&view, cx);
    store.update(cx, |store, _| {
        store.set_before_compare(Some(Arc::new(|_| Err(std::io::Error::other("disk full")))))
    });

    drag(&view, cx, "a", 30.0, 20.0);
    cx.run_until_parked();
    assert_eq!(
        position(&on_disk(&task), "a"),
        (0.0, 0.0),
        "nothing written"
    );
    assert_eq!(
        shown_at(&view, cx, "a"),
        (30.0, 20.0),
        "the nudge stays on screen"
    );
    let error = view.read_with(cx, |view, _| view.error().map(str::to_string));
    assert!(error.unwrap().contains("disk full"));
    store.read_with(cx, |store, _| assert_eq!(store.pending(&task).len(), 1));
    store.update(cx, |store, cx| store.reload(&task, cx)).await;
    cx.run_until_parked();
    assert_eq!(
        shown_at(&view, cx, "a"),
        (30.0, 20.0),
        "a reload keeps it too"
    );

    store.update(cx, |store, _| store.set_before_compare(None));
    drag(&view, cx, "b", 10.0, 0.0);
    cx.run_until_parked();
    let written = on_disk(&task);
    assert_eq!(
        position(&written, "a"),
        (30.0, 20.0),
        "retried with the next edit"
    );
    assert!(pinned(&written, "a"));
    assert_eq!(position(&written, "b"), (310.0, 0.0));
    store.read_with(cx, |store, _| assert!(store.pending(&task).is_empty()));
    view.read_with(cx, |view, _| {
        assert_eq!(view.error(), None);
        assert!(view.placed.is_empty());
    });
    assert_eq!(shown_at(&view, cx, "a"), (30.0, 20.0));
}

#[gpui::test]
async fn an_outside_change_during_a_drag_waits_for_the_drop(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, store) = setup(cx, &temp, &fixture(false));
    let (view, cx) = cx.add_window_view(|_, cx| {
        DiagramView::new(
            row(),
            task.clone(),
            store.clone(),
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    ready(&view, cx);

    let start = inside(&view, cx, "a");
    press(&view, cx, start);
    move_to(&view, cx, start + point(px(40.0), px(0.0)));
    assert!(view.read_with(cx, |view, _| view.is_dragging_box()));
    assert_eq!(shown_at(&view, cx, "a"), (40.0, 0.0));

    // Another writer moves b and a while a is dragged.
    let mut outside = on_disk(&task);
    outside.nodes[1].x = 500.into();
    outside.nodes[0].y = 90.into();
    std::fs::write(canvas_path(&task, "flow"), render(&outside)).unwrap();
    store.update(cx, |store, cx| store.reload(&task, cx)).await;
    cx.run_until_parked();
    assert_eq!(
        shown_at(&view, cx, "a"),
        (40.0, 0.0),
        "the dragged box holds still"
    );
    assert_eq!(
        shown_at(&view, cx, "b"),
        (300.0, 0.0),
        "shown after the drop"
    );

    move_to(&view, cx, start + point(px(60.0), px(0.0)));
    assert_eq!(shown_at(&view, cx, "a"), (60.0, 0.0));
    release(&view, cx, start + point(px(60.0), px(0.0)));
    assert_eq!(
        shown_at(&view, cx, "b"),
        (500.0, 0.0),
        "the change shows at the drop"
    );
    cx.run_until_parked();
    let written = on_disk(&task);
    assert_eq!(position(&written, "b"), (500.0, 0.0));
    assert_eq!(
        position(&written, "a"),
        (60.0, 0.0),
        "the box is written where it was dropped, not moved by the outside change"
    );
    assert!(pinned(&written, "a"));
    assert_eq!(shown_at(&view, cx, "a"), (60.0, 0.0));
}

#[gpui::test]
async fn a_failed_drop_writes_nothing_neither_the_position_nor_the_pin(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, store) = setup(cx, &temp, &fixture(false));
    let (view, cx) = cx.add_window_view(|_, cx| {
        DiagramView::new(
            row(),
            task.clone(),
            store.clone(),
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    ready(&view, cx);
    let before = std::fs::read(canvas_path(&task, "flow")).unwrap();
    store.update(cx, |store, _| {
        store.set_before_compare(Some(Arc::new(|_| {
            Err(std::io::Error::other("killed before the rename"))
        })))
    });

    drag(&view, cx, "a", 30.0, 20.0);
    cx.run_until_parked();
    assert_eq!(
        std::fs::read(canvas_path(&task, "flow")).unwrap(),
        before,
        "the file is as it was"
    );
    let written = on_disk(&task);
    assert_eq!(position(&written, "a"), (0.0, 0.0));
    assert!(!pinned(&written, "a"), "no pin without the position");
    store.read_with(cx, |store, _| {
        let pending = store.pending(&task);
        assert_eq!(pending.len(), 1, "the position and the pin are one write");
        assert_eq!(
            pending[0].edits,
            vec![
                DiagramEdit::MoveTo {
                    id: "a".to_string(),
                    x: 30,
                    y: 20,
                },
                DiagramEdit::SetPinned {
                    id: "a".to_string(),
                    pinned: true,
                },
            ]
        );
    });
}

#[gpui::test]
async fn a_retry_writes_the_box_where_it_was_shown_after_an_outside_change(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (task, store) = setup(cx, &temp, &fixture(false));
    let (view, cx) = cx.add_window_view(|_, cx| {
        DiagramView::new(
            row(),
            task.clone(),
            store.clone(),
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    ready(&view, cx);
    store.update(cx, |store, _| {
        store.set_before_compare(Some(Arc::new(|_| Err(std::io::Error::other("disk full")))))
    });
    drag(&view, cx, "a", 30.0, 20.0);
    cx.run_until_parked();
    assert_eq!(shown_at(&view, cx, "a"), (30.0, 20.0));

    // Another writer moves a before the write is tried again.
    let mut outside = on_disk(&task);
    outside.nodes[0].x = 200.into();
    outside.nodes[0].y = 90.into();
    std::fs::write(canvas_path(&task, "flow"), render(&outside)).unwrap();
    store.update(cx, |store, cx| store.reload(&task, cx)).await;
    cx.run_until_parked();
    assert_eq!(
        shown_at(&view, cx, "a"),
        (30.0, 20.0),
        "the drop still shows"
    );

    store.update(cx, |store, _| store.set_before_compare(None));
    drag(&view, cx, "b", 10.0, 0.0);
    cx.run_until_parked();
    assert_eq!(
        position(&on_disk(&task), "a"),
        (30.0, 20.0),
        "the retry writes what the screen showed"
    );
    assert_eq!(shown_at(&view, cx, "a"), (30.0, 20.0));
    view.read_with(cx, |view, _| assert!(view.placed.is_empty()));
}

#[gpui::test]
async fn a_drop_on_a_box_deleted_outside_is_reported_once_and_dropped(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, store) = setup(cx, &temp, &fixture(false));
    let (view, cx) = cx.add_window_view(|_, cx| {
        DiagramView::new(
            row(),
            task.clone(),
            store.clone(),
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    ready(&view, cx);

    // Another writer deletes a while it is dragged.
    let start = inside(&view, cx, "a");
    press(&view, cx, start);
    move_to(&view, cx, start + point(px(40.0), px(0.0)));
    let mut outside = on_disk(&task);
    outside.nodes.retain(|node| node.id != "a");
    outside.edges.retain(|edge| edge.from_node != "a");
    std::fs::write(canvas_path(&task, "flow"), render(&outside)).unwrap();
    release(&view, cx, start + point(px(40.0), px(0.0)));
    cx.run_until_parked();

    let error = view.read_with(cx, |view, _| view.error().map(str::to_string));
    let error = error.expect("the failure is shown");
    assert!(error.contains("no box a"), "{error}");
    assert!(!error.contains("tried again"), "{error}");
    store.read_with(cx, |store, _| assert!(store.pending(&task).is_empty()));
    view.read_with(cx, |view, _| assert!(view.placed.is_empty()));

    drag(&view, cx, "b", 10.0, 0.0);
    cx.run_until_parked();
    view.read_with(cx, |view, _| assert_eq!(view.error(), None));
    let written = on_disk(&task);
    assert_eq!(position(&written, "b"), (310.0, 0.0));
    assert!(written.nodes.iter().all(|node| node.id != "a"));
}

#[gpui::test]
async fn every_canvas_action_is_handled_by_name_while_the_tab_has_focus(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, store) = setup(cx, &temp, &fixture(false));
    let (view, cx) = cx.add_window_view(|_, cx| {
        DiagramView::new(
            row(),
            task.clone(),
            store.clone(),
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    ready(&view, cx);
    for name in super::CANVAS_ACTIONS {
        cx.update(|window, cx| {
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} is registered"));
            assert!(
                window.is_action_available(&*action, cx),
                "{name} is handled"
            );
        });
    }
    view.update(cx, |view, cx| {
        view.select_box(Some("g".to_string()), true, cx)
    });
    cx.update(|window, cx| {
        let action = cx.build_action("diagram::Collapse", None).unwrap();
        window.dispatch_action(action, cx);
    });
    cx.run_until_parked();
    assert!(
        node(&on_disk(&task), "g")
            .bongos
            .as_ref()
            .unwrap()
            .is_collapsed()
    );
}
