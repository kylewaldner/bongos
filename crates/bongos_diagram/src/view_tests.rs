//! The diagram tab: the row it is saved as, restoring from that row, the store's active diagram,
//! and a frame painted in a test window. Real files in a temporary directory; the store watches
//! through the fake file system.

use std::path::{Path, PathBuf};

use std::sync::Arc;

use bongos_diagram_model::layout::{Point, Rect};
use bongos_diagram_model::{Diagram, DiagramMeta, Kind, Node, NodeMeta, NodeType, render};
use fs::FakeFs;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, ScrollDelta, ScrollWheelEvent, TestAppContext, VisualContext as _,
    VisualTestContext, point, px, size,
};
use project::Project;
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;
use theme::ActiveTheme as _;
use workspace::item::{Item as _, SerializableItem as _};
use workspace::{AppState, ItemId, Workspace, WorkspaceDb};

use super::{
    CanvasMode, DiagramView, FIT_MARGIN, MAX_ZOOM, MIN_ZOOM, PAN_LARGE_STEP, PAN_STEP, ViewRow,
    ZOOM_STEP, fit, pan_by, scene_bounds, zoom_at,
};
use crate::DiagramSettings;
use crate::actions::{Fit, PanDown, PanLargeDown, PanLeft, PanRight, ZoomIn, ZoomOut};
use crate::paint::ViewportTransform;
use crate::store::disk::canvas_path;
use crate::store::{ActiveDiagram, DiagramStore};
use crate::view_state::{self, SAVE_DEBOUNCE};

fn init(cx: &mut TestAppContext, enabled: bool) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DiagramSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

fn node(id: &str, kind: Kind, x: i64) -> Node {
    let mut node = Node::new(id, NodeType::Text, x, 0, 160, 60);
    node.text = Some(format!("# Box {id}"));
    node.bongos = Some(NodeMeta {
        kind: Some(kind),
        ..NodeMeta::default()
    });
    node
}

/// A task directory under `root` whose diagram `flow`, titled "Flow", has two boxes.
fn seed(root: &Path) -> PathBuf {
    seed_apart(root, 220)
}

/// [`seed`] with the second box at `x`.
fn seed_apart(root: &Path, x: i64) -> PathBuf {
    let task = root.join("task");
    let diagram = Diagram {
        nodes: vec![node("a", Kind::Class, 0), node("b", Kind::Queue, x)],
        bongos: Some(DiagramMeta {
            title: Some("Flow".to_string()),
            ..DiagramMeta::default()
        }),
        ..Diagram::default()
    };
    let path = canvas_path(&task, "flow");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, render(&diagram)).unwrap();
    task
}

/// A store whose view state files are in `state_dir`.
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

#[gpui::test]
async fn the_item_restores_from_its_saved_row(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path());
    let store = new_store(cx, &temp.path().join("state"));

    let first = cx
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
    let saved = first.read_with(cx, |view, cx| {
        assert_eq!(view.diagram().unwrap().nodes.len(), 2);
        assert_eq!(view.scene().boxes.len(), 2);
        assert_eq!(view.mode(), CanvasMode::Review);
        assert_eq!(view.tab_content_text(0, cx), "Diagram Flow");
        view.row()
    });
    assert_eq!(saved, row());
    let active = ActiveDiagram {
        task_id: "l1".to_string(),
        task_dir: task.clone(),
        slug: "flow".to_string(),
    };
    store.read_with(cx, |store, _| assert_eq!(store.active(), Some(&active)));
    drop(first);
    // Dropped entities are released when the next update flushes its effects.
    cx.update(|_| {});
    cx.run_until_parked();
    store.read_with(cx, |store, _| {
        assert_eq!(store.active(), None, "a closed tab is no longer active")
    });

    let restored = cx
        .update(|cx| {
            DiagramView::from_row(
                &saved,
                Some(task.clone()),
                store.clone(),
                gpui::WeakEntity::new_invalid(),
                cx,
            )
        })
        .unwrap();
    cx.run_until_parked();
    restored.read_with(cx, |view, _| {
        assert_eq!(view.row(), row());
        assert_eq!(view.task_dir(), &task);
        let diagram = view.diagram().expect("the diagram is loaded again");
        let ids: Vec<&str> = diagram.nodes.iter().map(|node| node.id.as_str()).collect();
        assert_eq!(ids, ["a", "b"]);
    });
    store.read_with(cx, |store, _| assert_eq!(store.active(), Some(&active)));

    let unknown_task = cx.update(|cx| {
        DiagramView::from_row(
            &saved,
            None,
            store.clone(),
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    assert!(unknown_task.is_err());
}

#[gpui::test]
async fn a_saved_tab_does_not_restore_while_diagrams_are_off(cx: &mut TestAppContext) {
    init(cx, false);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path());
    let store = new_store(cx, &temp.path().join("state"));
    let restored = cx.update(|cx| {
        DiagramView::from_row(
            &row(),
            Some(task),
            store.clone(),
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    assert!(restored.is_err());
    store.read_with(cx, |store, _| assert_eq!(store.active(), None));
}

#[gpui::test]
async fn a_frame_paints_the_loaded_diagram_in_a_window(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path());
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
    view.read_with(cx, |view, _| {
        assert_eq!(view.scene().boxes.len(), 2);
        assert_eq!(view.text_cache.borrow().shaped_count(), 2);
    });
    cx.update(|window, cx| window.draw(cx).clear());
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.text_cache.borrow().shaped_count(),
            2,
            "titles are shaped once"
        );
    });
}

fn focus_and_draw(view: &Entity<DiagramView>, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| window.focus(&view.focus_handle, cx));
    cx.update(|window, cx| window.draw(cx).clear());
}

fn transform_of(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> ViewportTransform {
    view.read_with(cx, |view, _| view.transform())
}

fn state_file(state_dir: &Path) -> PathBuf {
    view_state::state_path(state_dir, "l1")
}

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

#[test]
fn zoom_keeps_the_point_under_the_pointer_fixed() {
    let start = ViewportTransform::new(Point::new(10.0, 20.0), 1.5);
    let anchor = point(px(200.0), px(120.0));
    let under = |t: &ViewportTransform| (t.pan.x + 200.0 / t.zoom, t.pan.y + 120.0 / t.zoom);
    for factor in [2.0, 0.5, 1.2, 0.8] {
        let zoomed = zoom_at(&start, anchor, factor);
        assert!(approx(zoomed.zoom, 1.5 * factor));
        let (before, after) = (under(&start), under(&zoomed));
        assert!(
            approx(before.0, after.0) && approx(before.1, after.1),
            "{factor}"
        );
    }
    // At the limits the zoom stops and the point still stays under the pointer.
    for factor in [1.0e6, 1.0e-6] {
        let zoomed = zoom_at(&start, anchor, factor);
        assert!(zoomed.zoom == MAX_ZOOM || zoomed.zoom == MIN_ZOOM);
        let (before, after) = (under(&start), under(&zoomed));
        assert!(approx(before.0, after.0) && approx(before.1, after.1));
    }
    assert_eq!(zoom_at(&start, anchor, f64::NAN), start);
    assert_eq!(zoom_at(&start, anchor, -2.0), start);
}

#[test]
fn panning_moves_the_view_by_pixels_whatever_the_zoom() {
    let zoomed = ViewportTransform::new(Point::new(0.0, 0.0), 2.0);
    let moved = pan_by(&zoomed, 48.0, -20.0);
    assert!(approx(moved.pan.x, 24.0) && approx(moved.pan.y, -10.0));
    assert_eq!(moved.zoom, 2.0);
}

#[test]
fn fit_shows_every_box_centered_with_a_margin() {
    let viewport = size(px(800.0), px(600.0));
    assert_eq!(fit(None, viewport), ViewportTransform::default());
    for (right, bottom) in [(100.0, 50.0), (5000.0, 80.0), (300.0, 9000.0)] {
        let bounds = Rect {
            x: -40.0,
            y: 30.0,
            width: right,
            height: bottom,
        };
        let fitted = fit(Some(bounds), viewport);
        let visible = fitted.visible(viewport);
        assert!(visible.x <= bounds.x && visible.y <= bounds.y);
        assert!(visible.x + visible.width >= bounds.x + bounds.width);
        assert!(visible.y + visible.height >= bounds.y + bounds.height);
        assert!(fitted.zoom <= 1.0 && fitted.zoom >= MIN_ZOOM);
        let margin = FIT_MARGIN / fitted.zoom;
        let (left_room, right_room) = (
            bounds.x - visible.x,
            visible.x + visible.width - bounds.x - bounds.width,
        );
        assert!(approx(left_room, right_room), "centered");
        assert!(
            left_room >= margin - 1e-6,
            "{left_room} leaves the margin {margin}"
        );
    }
}

#[gpui::test]
async fn fit_shows_every_box_of_the_diagram_in_the_window(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed_apart(temp.path(), 6000);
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
    focus_and_draw(&view, cx);
    cx.dispatch_action(Fit);
    focus_and_draw(&view, cx);
    view.read_with(cx, |view, _| {
        let transform = view.transform();
        let viewport = view.viewport.get().size;
        assert!(viewport.width > px(0.0));
        let visible = transform.visible(viewport);
        assert_eq!(view.scene().boxes.len(), 2);
        for scene_box in &view.scene().boxes {
            let rect = scene_box.rect;
            assert!(
                visible.x <= rect.x
                    && visible.y <= rect.y
                    && visible.x + visible.width >= rect.x + rect.width
                    && visible.y + visible.height >= rect.y + rect.height,
                "{} is in view",
                scene_box.id
            );
        }
        assert!(transform.zoom < 1.0);
        let plan = view.plan(viewport);
        assert_eq!(plan.boxes_painted, 2);
        assert_eq!(
            scene_bounds(view.scene()).map(|bounds| bounds.width),
            Some(6160.0)
        );
    });
}

#[gpui::test]
async fn key_pans_move_by_the_step_and_the_large_variants_by_the_large_step(
    cx: &mut TestAppContext,
) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path());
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
    focus_and_draw(&view, cx);

    cx.dispatch_action(PanRight { count: None });
    assert_eq!(transform_of(&view, cx).pan, Point::new(PAN_STEP, 0.0));
    cx.dispatch_action(PanDown { count: Some(2) });
    assert_eq!(
        transform_of(&view, cx).pan,
        Point::new(PAN_STEP, 2.0 * PAN_STEP)
    );
    cx.dispatch_action(PanLeft { count: None });
    assert_eq!(transform_of(&view, cx).pan, Point::new(0.0, 2.0 * PAN_STEP));
    cx.dispatch_action(PanLargeDown { count: None });
    assert_eq!(
        transform_of(&view, cx).pan,
        Point::new(0.0, 2.0 * PAN_STEP + PAN_LARGE_STEP)
    );
    assert_eq!(transform_of(&view, cx).zoom, 1.0);
}

#[gpui::test]
async fn zoom_keys_zoom_about_the_center_and_stay_within_the_limits(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path());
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
    focus_and_draw(&view, cx);
    let size = view.read_with(cx, |view, _| view.viewport.get().size);
    let center = (f64::from(size.width) / 2.0, f64::from(size.height) / 2.0);

    cx.dispatch_action(ZoomIn { count: None });
    let zoomed = transform_of(&view, cx);
    assert!(approx(zoomed.zoom, ZOOM_STEP));
    assert!(approx(zoomed.pan.x + center.0 / zoomed.zoom, center.0));
    assert!(approx(zoomed.pan.y + center.1 / zoomed.zoom, center.1));
    cx.dispatch_action(ZoomOut { count: None });
    assert!(approx(transform_of(&view, cx).zoom, 1.0));
    for _ in 0..80 {
        cx.dispatch_action(ZoomIn { count: Some(4) });
    }
    assert_eq!(transform_of(&view, cx).zoom, MAX_ZOOM);
    for _ in 0..80 {
        cx.dispatch_action(ZoomOut { count: Some(4) });
    }
    assert_eq!(transform_of(&view, cx).zoom, MIN_ZOOM);
}

#[gpui::test]
async fn the_wheel_pans_and_with_control_zooms_at_the_pointer(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path());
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
    focus_and_draw(&view, cx);

    let wheel = |position, delta, modifiers| ScrollWheelEvent {
        position,
        delta: ScrollDelta::Pixels(delta),
        modifiers,
        ..ScrollWheelEvent::default()
    };
    let pointer = point(px(300.0), px(200.0));
    view.update(cx, |view, cx| {
        view.on_scroll(
            &wheel(pointer, point(px(10.0), px(30.0)), Modifiers::default()),
            cx,
        )
    });
    let panned = transform_of(&view, cx);
    assert!(approx(panned.pan.x, -10.0) && approx(panned.pan.y, -30.0));
    assert_eq!(panned.zoom, 1.0);

    let origin = view.read_with(cx, |view, _| view.viewport.get().origin);
    let local = pointer - origin;
    let under = |t: &ViewportTransform| {
        (
            t.pan.x + f64::from(local.x) / t.zoom,
            t.pan.y + f64::from(local.y) / t.zoom,
        )
    };
    view.update(cx, |view, cx| {
        view.on_scroll(
            &wheel(pointer, point(px(0.0), px(50.0)), Modifiers::control()),
            cx,
        )
    });
    let zoomed = transform_of(&view, cx);
    assert!(zoomed.zoom > 1.0);
    let (before, after) = (under(&panned), under(&zoomed));
    assert!(approx(before.0, after.0) && approx(before.1, after.1));

    view.update(cx, |view, cx| {
        view.on_pinch(
            &gpui::PinchEvent {
                position: pointer,
                delta: -0.25,
                ..gpui::PinchEvent::default()
            },
            cx,
        )
    });
    let pinched = transform_of(&view, cx);
    assert!(approx(pinched.zoom, zoomed.zoom * 0.75));
    let (before, after) = (under(&zoomed), under(&pinched));
    assert!(approx(before.0, after.0) && approx(before.1, after.1));
}

#[gpui::test]
async fn a_drag_on_empty_canvas_pans_but_a_drag_on_a_box_does_not(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path());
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
    focus_and_draw(&view, cx);
    let origin = view.read_with(cx, |view, _| view.viewport.get().origin);
    let down = |position| MouseDownEvent {
        button: MouseButton::Left,
        position,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    };
    let moved = |position| MouseMoveEvent {
        position,
        pressed_button: Some(MouseButton::Left),
        modifiers: Modifiers::default(),
    };

    // Box `a` covers (0, 0) to (160, 60) of the diagram.
    let on_box = origin + point(px(20.0), px(20.0));
    view.update_in(cx, |view, window, cx| {
        view.on_mouse_down(&down(on_box), window, cx);
        view.on_mouse_move(&moved(on_box + point(px(30.0), px(30.0))), cx);
    });
    assert_eq!(transform_of(&view, cx), ViewportTransform::default());

    let empty = origin + point(px(400.0), px(400.0));
    view.update_in(cx, |view, window, cx| {
        view.on_mouse_down(&down(empty), window, cx);
        view.on_mouse_move(&moved(empty + point(px(30.0), px(-10.0))), cx);
    });
    let dragged = transform_of(&view, cx);
    assert!(approx(dragged.pan.x, -30.0) && approx(dragged.pan.y, 10.0));
}

#[gpui::test]
async fn the_view_is_written_after_the_debounce_and_restored_by_a_new_store_and_view(
    cx: &mut TestAppContext,
) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path());
    let state_dir = temp.path().join("state");
    let store = new_store(cx, &state_dir);
    let (view, vcx) = cx.add_window_view(|_, cx| {
        DiagramView::new(
            row(),
            task.clone(),
            store.clone(),
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    vcx.run_until_parked();
    focus_and_draw(&view, vcx);

    vcx.dispatch_action(ZoomIn { count: Some(2) });
    vcx.dispatch_action(PanRight { count: Some(3) });
    let moved = transform_of(&view, vcx);
    assert!(moved.zoom > 1.0 && moved.pan.x != 0.0);
    vcx.run_until_parked();
    assert!(
        !state_file(&state_dir).exists(),
        "nothing before the debounce"
    );
    vcx.executor().advance_clock(SAVE_DEBOUNCE / 2);
    vcx.run_until_parked();
    assert!(!state_file(&state_dir).exists());
    vcx.dispatch_action(PanRight { count: None });
    let moved = transform_of(&view, vcx);
    vcx.executor()
        .advance_clock(SAVE_DEBOUNCE / 2 + SAVE_DEBOUNCE / 4);
    vcx.run_until_parked();
    assert!(
        !state_file(&state_dir).exists(),
        "another change restarts the wait"
    );
    vcx.executor().advance_clock(SAVE_DEBOUNCE);
    vcx.run_until_parked();
    let saved = view_state::read_diagram(&state_file(&state_dir), "flow");
    assert_eq!(saved.transform(), moved);

    // The tab closes and opens again on a new store and a new view.
    drop(view);
    vcx.update(|_, _| {});
    vcx.run_until_parked();
    let again = new_store(cx, &state_dir);
    let restored = cx
        .update(|cx| {
            DiagramView::from_row(
                &row(),
                Some(task.clone()),
                again.clone(),
                gpui::WeakEntity::new_invalid(),
                cx,
            )
        })
        .unwrap();
    cx.run_until_parked();
    restored.read_with(cx, |view, _| assert_eq!(view.transform(), moved));
}

#[gpui::test]
async fn a_view_closed_before_the_debounce_still_writes_where_it_was(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path());
    let state_dir = temp.path().join("state");
    let store = new_store(cx, &state_dir);
    let view = cx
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
    let target = ViewportTransform::new(Point::new(5.0, 6.0), 2.0);
    view.update(cx, |view, cx| view.set_transform(target, cx));
    drop(view);
    cx.update(|_| {});
    cx.run_until_parked();
    let saved = view_state::read_diagram(&state_file(&state_dir), "flow");
    assert_eq!(saved.transform(), target);
}

#[gpui::test]
async fn a_corrupt_state_file_gives_defaults_and_is_rewritten_on_the_next_change(
    cx: &mut TestAppContext,
) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path());
    let state_dir = temp.path().join("state");
    std::fs::create_dir_all(&state_dir).unwrap();
    let file = state_file(&state_dir);
    std::fs::write(&file, "{ this is not json").unwrap();
    let store = new_store(cx, &state_dir);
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
    assert_eq!(transform_of(&view, cx), ViewportTransform::default());
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "{ this is not json"
    );

    focus_and_draw(&view, cx);
    cx.dispatch_action(PanRight { count: None });
    cx.executor().advance_clock(SAVE_DEBOUNCE);
    cx.run_until_parked();
    let state: view_state::TaskViewState =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(state.diagrams["flow"].pan_x, PAN_STEP);
    assert_eq!(state.diagrams["flow"].zoom, 1.0);
}

#[gpui::test]
async fn keys_of_a_newer_version_and_other_diagrams_survive_a_write(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path());
    let state_dir = temp.path().join("state");
    std::fs::create_dir_all(&state_dir).unwrap();
    let file = state_file(&state_dir);
    std::fs::write(
        &file,
        r#"{"version": 7, "diagrams": {
            "flow": {"zoom": 2.0, "pan_x": 3.0, "pan_y": 4.0, "minimap": true},
            "other": {"zoom": 0.5, "pan_x": 1.0, "pan_y": 1.0}
        }}"#,
    )
    .unwrap();
    let store = new_store(cx, &state_dir);
    let view = cx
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
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.transform(),
            ViewportTransform::new(Point::new(3.0, 4.0), 2.0)
        );
    });
    view.update(cx, |view, cx| {
        view.set_transform(ViewportTransform::new(Point::new(9.0, 8.0), 1.5), cx)
    });
    cx.executor().advance_clock(SAVE_DEBOUNCE);
    cx.run_until_parked();
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(written["version"], 7);
    assert_eq!(written["diagrams"]["flow"]["minimap"], true);
    assert_eq!(written["diagrams"]["flow"]["zoom"], 1.5);
    assert_eq!(written["diagrams"]["flow"]["pan_x"], 9.0);
    assert_eq!(written["diagrams"]["other"]["zoom"], 0.5);
}

#[gpui::test]
async fn a_saved_zoom_out_of_range_is_held_within_the_limits(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path());
    let state_dir = temp.path().join("state");
    std::fs::create_dir_all(&state_dir).unwrap();
    std::fs::write(
        state_file(&state_dir),
        r#"{"diagrams": {"flow": {"zoom": 1000.0, "pan_x": 1.0, "pan_y": 2.0}}}"#,
    )
    .unwrap();
    let store = new_store(cx, &state_dir);
    let view = cx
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
    view.read_with(cx, |view, _| assert_eq!(view.transform().zoom, MAX_ZOOM));
}

#[gpui::test]
async fn closing_one_of_two_tabs_on_a_diagram_keeps_it_active(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path());
    let store = new_store(cx, &temp.path().join("state"));
    let open = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            DiagramView::from_row(
                &row(),
                Some(task.clone()),
                store.clone(),
                gpui::WeakEntity::new_invalid(),
                cx,
            )
        })
        .unwrap()
    };
    let first = open(cx);
    let second = open(cx);
    cx.run_until_parked();
    let active = ActiveDiagram {
        task_id: "l1".to_string(),
        task_dir: task.clone(),
        slug: "flow".to_string(),
    };
    drop(second);
    cx.update(|_| {});
    cx.run_until_parked();
    store.read_with(cx, |store, _| {
        assert_eq!(
            store.active(),
            Some(&active),
            "the other tab still shows it"
        )
    });
    drop(first);
    cx.update(|_| {});
    cx.run_until_parked();
    store.read_with(cx, |store, _| assert_eq!(store.active(), None));
}

#[gpui::test]
async fn a_diagram_that_leaves_the_store_empties_the_view(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path());
    let store = new_store(cx, &temp.path().join("state"));
    let view = cx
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
    view.read_with(cx, |view, _| assert_eq!(view.scene().boxes.len(), 2));

    std::fs::remove_file(canvas_path(&task, "flow")).unwrap();
    store.update(cx, |store, cx| store.reload(&task, cx)).await;
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert!(view.diagram().is_none());
        assert!(view.scene().boxes.is_empty());
    });
}

#[gpui::test]
async fn a_theme_change_shapes_the_titles_again(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path());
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
    view.read_with(cx, |view, _| {
        assert_eq!(view.text_cache.borrow().shaped_count(), 2)
    });

    cx.update(|_, cx| {
        let theme = cx.theme().clone();
        theme::GlobalTheme::update_theme(cx, theme);
    });
    cx.update(|window, cx| window.draw(cx).clear());
    view.read_with(cx, |view, _| {
        assert_eq!(view.text_cache.borrow().shaped_count(), 4, "shaped again");
        assert_eq!(view.text_cache.borrow().len(), 2)
    });
}

#[gpui::test]
async fn a_saved_tab_restores_through_the_workspace_with_its_view(cx: &mut TestAppContext) {
    let app_state: Arc<AppState> = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DiagramSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().enabled = Some(true);
            });
        });
        app_state
    });
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path());
    let state_dir = temp.path().join("state");
    let store = cx.update(|cx| {
        let store = DiagramStore::install(app_state.fs.clone(), cx);
        store.update(cx, |store, _| store.set_state_dir(state_dir.clone()));
        store
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let workspace_id = cx
        .update(|cx| WorkspaceDb::global(cx))
        .next_id()
        .await
        .unwrap();
    let (workspace, cx) = cx.add_window_view(|window, cx| {
        Workspace::new(
            Some(workspace_id),
            project.clone(),
            app_state.clone(),
            window,
            cx,
        )
    });
    let view = cx.new_window_entity(|_, cx| {
        DiagramView::new(
            row(),
            task.clone(),
            store.clone(),
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    cx.run_until_parked();
    let target = ViewportTransform::new(Point::new(30.0, 40.0), 2.0);
    view.update(cx, |view, cx| view.set_transform(target, cx));
    cx.executor().advance_clock(SAVE_DEBOUNCE);
    cx.run_until_parked();

    let item_id = view.entity_id().as_u64() as ItemId;
    workspace
        .update_in(cx, |workspace, window, cx| {
            view.update(cx, |view, cx| {
                view.serialize(workspace, item_id, false, window, cx)
            })
        })
        .expect("the tab serializes")
        .await
        .unwrap();
    drop(view);
    cx.update(|_, _| {});
    cx.run_until_parked();

    let restored = workspace
        .update_in(cx, |_, window, cx| {
            let task = task.clone();
            DiagramView::restore(
                project.clone(),
                workspace_id,
                item_id,
                move |id, _| (id == "l1").then(|| task.clone()),
                window,
                cx,
            )
        })
        .await
        .unwrap();
    cx.run_until_parked();
    restored.read_with(cx, |view, _| {
        assert_eq!(view.row(), row());
        assert_eq!(view.scene().boxes.len(), 2);
        assert_eq!(view.transform(), target, "the zoom and pan come back too");
        assert_eq!(
            view.project().upgrade().as_ref(),
            Some(&project),
            "the tab keeps the project it was restored in"
        );
    });
    store.read_with(cx, |store, _| assert!(store.active().is_some()));
}
