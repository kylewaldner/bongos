//! The minimap: where it draws the diagram, that it is off by default, that whether it shows is
//! kept in the view state file and comes back when the tab opens again, and that a click on it
//! pans the canvas. Real files in a temporary directory.

use std::path::{Path, PathBuf};

use bongos_diagram_model::layout::{Point, Rect};
use bongos_diagram_model::{Diagram, Node, NodeType, render};
use fs::FakeFs;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext,
    point, px, size,
};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::{MinimapLayout, WIDTH, pan_to, plan};
use crate::DiagramSettings;
use crate::paint::{CanvasScene, ViewportTransform};
use crate::store::DiagramStore;
use crate::store::disk::canvas_path;
use crate::view::{DiagramView, ViewRow};
use crate::view_state;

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

/// Three boxes far apart, so the minimap draws them much smaller than the canvas does.
fn wide() -> Diagram {
    Diagram {
        nodes: vec![
            boxed("a", 0, 0),
            boxed("b", 3000, 200),
            boxed("c", 1500, 900),
        ],
        ..Diagram::default()
    }
}

fn seed(root: &Path) -> PathBuf {
    let task = root.join("task");
    let path = canvas_path(&task, "flow");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, render(&wide())).unwrap();
    task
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

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.5
}

#[test]
fn the_layout_fits_the_diagram_in_the_minimap_and_maps_back() {
    let bounds = Rect {
        x: 100.0,
        y: 50.0,
        width: 3000.0,
        height: 1000.0,
    };
    let layout = MinimapLayout::new(Some(bounds), size(px(180.0), px(120.0))).unwrap();
    let top_left = layout.to_minimap(Point::new(100.0, 50.0));
    let bottom_right = layout.to_minimap(Point::new(3100.0, 1050.0));
    // Wider than tall: it fills the width inside the padding and is centered in the height.
    assert!(approx(f64::from(top_left.x), f64::from(super::PADDING)));
    assert!(approx(
        f64::from(bottom_right.x),
        f64::from(WIDTH - super::PADDING)
    ));
    assert!(approx(
        f64::from(top_left.y) + f64::from(bottom_right.y),
        120.0
    ));
    let back = layout.to_diagram(layout.to_minimap(Point::new(1234.0, 567.0)));
    assert!(approx(back.x, 1234.0) && approx(back.y, 567.0));
    assert!(MinimapLayout::new(None, size(px(180.0), px(120.0))).is_none());
    assert!(MinimapLayout::new(Some(bounds), size(px(4.0), px(4.0))).is_none());
}

#[test]
fn the_plan_has_every_box_from_the_grid_index_and_the_viewport() {
    let scene = CanvasScene::new(&wide());
    let transform = ViewportTransform::new(Point::new(0.0, 0.0), 0.5);
    let plan = plan(
        &scene,
        &transform,
        size(px(800.0), px(600.0)),
        size(px(180.0), px(120.0)),
    )
    .unwrap();
    assert_eq!(plan.boxes.len(), 3);
    // The canvas shows 1600 by 1200 units, from the corner of the diagram.
    let layout = MinimapLayout::new(
        crate::view::scene_bounds(&scene),
        size(px(180.0), px(120.0)),
    )
    .unwrap();
    assert_eq!(
        plan.viewport,
        layout.rect_to_minimap(&Rect {
            x: 0.0,
            y: 0.0,
            width: 1600.0,
            height: 1200.0
        })
    );
    assert!(
        super::plan(
            &CanvasScene::default(),
            &transform,
            size(px(1.0), px(1.0)),
            size(px(180.0), px(120.0))
        )
        .is_none()
    );
}

#[test]
fn a_click_point_goes_to_the_middle_of_the_canvas_and_the_zoom_stays() {
    let bounds = Rect {
        x: 0.0,
        y: 0.0,
        width: 3160.0,
        height: 960.0,
    };
    let layout = MinimapLayout::new(Some(bounds), size(px(180.0), px(120.0))).unwrap();
    let before = ViewportTransform::new(Point::new(5.0, 6.0), 2.0);
    let at = layout.to_minimap(Point::new(1000.0, 500.0));
    let after = pan_to(&before, &layout, at, size(px(800.0), px(600.0)));
    assert_eq!(after.zoom, 2.0);
    assert!(approx(after.pan.x + 800.0 / 4.0, 1000.0));
    assert!(approx(after.pan.y + 600.0 / 4.0, 500.0));
}

#[gpui::test]
async fn the_minimap_is_off_toggles_and_is_still_on_when_the_tab_opens_again(
    cx: &mut TestAppContext,
) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path());
    let state_dir = temp.path().join("state");
    let store = new_store(cx, &state_dir);
    let file = view_state::state_path(&state_dir, "l1");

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
    first.read_with(cx, |view, _| {
        assert!(!view.minimap_shown(), "off by default")
    });
    assert_eq!(view_state::read_diagram(&file, "flow").minimap, None);

    first.update(cx, |view, cx| view.toggle_minimap(cx));
    cx.run_until_parked();
    first.read_with(cx, |view, _| assert!(view.minimap_shown()));
    assert_eq!(
        view_state::read_diagram(&file, "flow").minimap,
        Some(true),
        "it is written"
    );

    drop(first);
    cx.update(|_| {});
    cx.run_until_parked();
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
        assert!(view.minimap_shown(), "it survives reopening")
    });

    reopened.update(cx, |view, cx| view.toggle_minimap(cx));
    cx.run_until_parked();
    reopened.read_with(cx, |view, _| assert!(!view.minimap_shown()));
    assert_eq!(view_state::read_diagram(&file, "flow").minimap, Some(false));
}

fn open<'a>(
    cx: &'a mut TestAppContext,
    temp: &TempDir,
) -> (Entity<DiagramView>, &'a mut VisualTestContext) {
    init(cx);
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
    (view, cx)
}

#[gpui::test]
async fn a_click_on_the_minimap_pans_the_canvas_to_that_point(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (view, cx) = open(cx, &temp);
    // Hidden: nothing is painted and a click does nothing.
    let nowhere = point(px(10.0), px(10.0));
    assert!(!view.update(cx, |view, cx| view.minimap_click(nowhere, cx)));

    view.update(cx, |view, cx| view.toggle_minimap(cx));
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
    let (bounds, canvas, before) = view.read_with(cx, |view, _| {
        (
            view.minimap_bounds(),
            view.viewport.get().size,
            view.transform(),
        )
    });
    assert!(bounds.size.width > px(0.0), "the minimap is painted");

    // The middle of box b, in the minimap.
    let layout = MinimapLayout::new(
        view.read_with(cx, |view, _| crate::view::scene_bounds(view.scene())),
        bounds.size,
    )
    .unwrap();
    let target = Point::new(3080.0, 230.0);
    let click = bounds.origin + layout.to_minimap(target);
    cx.simulate_click(click, Modifiers::default());
    let after = view.read_with(cx, |view, _| view.transform());
    assert_eq!(after.zoom, before.zoom);
    let (width, height) = (f64::from(canvas.width), f64::from(canvas.height));
    assert!(
        (after.pan.x + width / (2.0 * after.zoom) - target.x).abs() < 4.0,
        "{after:?}"
    );
    assert!((after.pan.y + height / (2.0 * after.zoom) - target.y).abs() < 4.0);
    // The click did not start a drag or select a box under the minimap.
    view.read_with(cx, |view, _| assert!(view.selected().is_none()));

    // A click outside the minimap is not the minimap's.
    assert!(!view.update(cx, |view, cx| {
        view.minimap_click(bounds.origin - point(px(5.0), px(5.0)), cx)
    }));
}

#[gpui::test]
async fn a_diagram_tab_reports_diagram_mode(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (view, cx) = open(cx, &temp);
    let mode = cx.read(|cx| {
        workspace::item::ItemHandle::major_mode(&view, cx)
            .as_str()
            .to_string()
    });
    assert_eq!(mode, "diagram-mode");
}
