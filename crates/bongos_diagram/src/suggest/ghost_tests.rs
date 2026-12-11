//! Ghosts: where a ghost box goes, the key context, and that ghosts live only in the tab (never in
//! the diagram, the store, the scene or the file) and go away on an edit, a change of the
//! selection, Esc and a paint after their boxes are gone. Real files in a temporary directory.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use bongos_diagram_model::layout::Rect;
use bongos_diagram_model::{Diagram, Direction, Node, NodeType, render};
use bongos_suggest_model::types::{Proposal, SuggestOp};
use fs::FakeFs;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, TestAppContext,
    VisualContext as _, VisualTestContext, WeakEntity,
};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::{
    GHOST_GAP, GHOST_SIZE, GhostState, TitleGhost, key_context, layout, place_ghost, title_layout,
};
use crate::DiagramSettings;
use crate::actions::ClearSelection;
use crate::freeform::title_edit;
use crate::paint::CanvasScene;
use crate::store::DiagramStore;
use crate::store::disk::canvas_path;
use crate::store::edit::DiagramEdit;
use crate::view::{CanvasMode, DiagramView, ViewRow};

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DiagramSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let diagram = content.diagram.get_or_insert_default();
                diagram.enabled = Some(true);
                diagram.freeform = Some(true);
            });
        });
    });
}

fn boxed(id: &str, x: i64) -> Node {
    let mut node = Node::new(id, NodeType::Text, x, 0, 160, 60);
    node.text = Some(format!("# Box {id}"));
    node
}

/// A task directory under `root` whose diagram `flow` holds `nodes`, freeform or review.
fn seed(root: &Path, nodes: Vec<Node>, freeform: bool) -> PathBuf {
    let task = root.join("task");
    let mut diagram = if freeform {
        Diagram::new_freeform("Flow", Direction::Right)
    } else {
        Diagram::default()
    };
    diagram.nodes = nodes;
    let path = canvas_path(&task, "flow");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, render(&diagram)).unwrap();
    task
}

fn two_boxes() -> Vec<Node> {
    vec![boxed("a", 0), boxed("b", 220)]
}

fn new_store(cx: &mut TestAppContext, root: &Path) -> Entity<DiagramStore> {
    let fs = FakeFs::new(cx.executor());
    let state = root.join("state");
    cx.new(|_| {
        let mut store = DiagramStore::new(fs);
        store.set_state_dir(state);
        store
    })
}

fn new_view(
    task: &Path,
    store: &Entity<DiagramStore>,
    cx: &mut gpui::Context<DiagramView>,
) -> DiagramView {
    DiagramView::new(
        ViewRow::new("l1", "flow"),
        task.to_path_buf(),
        store.clone(),
        WeakEntity::new_invalid(),
        cx,
    )
}

/// A focused, painted tab on `flow` of a task seeded with `nodes`.
fn open<'a>(
    cx: &'a mut TestAppContext,
    temp: &TempDir,
    nodes: Vec<Node>,
    freeform: bool,
) -> (
    PathBuf,
    Entity<DiagramStore>,
    Entity<DiagramView>,
    &'a mut VisualTestContext,
) {
    let task = seed(temp.path(), nodes, freeform);
    let store = new_store(cx, temp.path());
    let (view, cx) = cx.add_window_view({
        let (task, store) = (task.clone(), store.clone());
        move |_, cx| new_view(&task, &store, cx)
    });
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx)
    });
    cx.run_until_parked();
    draw(cx);
    (task, store, view, cx)
}

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, cx| window.draw(cx).clear());
}

fn add_box(anchor: &str) -> Proposal {
    Proposal {
        op: SuggestOp::AddBox {
            anchor: anchor.to_string(),
            title: "Cache".to_string(),
            kind: Some("store".to_string()),
            edge_label: Some("reads".to_string()),
            binding: None,
        },
        why: None,
    }
}

fn add_edge(from: &str, to: &str) -> Proposal {
    Proposal {
        op: SuggestOp::AddEdge {
            from: from.to_string(),
            to: to.to_string(),
            label: Some("calls".to_string()),
            style: None,
        },
        why: None,
    }
}

fn show(view: &Entity<DiagramView>, proposals: Vec<Proposal>, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| view.show_ghosts(proposals, 0, cx));
}

fn showing(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> bool {
    view.read_with(cx, |view, _| view.ghosts().is_showing())
}

fn has_context(cx: &mut VisualTestContext, word: &str) -> bool {
    cx.update(|window, _| {
        window
            .context_stack()
            .iter()
            .any(|context| context.contains(word))
    })
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

fn overlap(a: &Rect, b: &Rect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

fn inflate(rect: &Rect, by: f64) -> Rect {
    Rect {
        x: rect.x - by,
        y: rect.y - by,
        width: rect.width + 2.0 * by,
        height: rect.height + 2.0 * by,
    }
}

#[test]
fn a_ghost_box_is_placed_beside_its_anchor_and_never_over_a_box() {
    let anchor = rect(0.0, 0.0, 160.0, 60.0);
    let (width, height) = GHOST_SIZE;
    // Alone, it goes to the right.
    let alone = place_ghost(anchor, width, height, &[anchor]);
    assert!(alone.x > anchor.right() && alone.y == anchor.y);

    // Every layout of a grid of boxes around the anchor, from empty to full.
    let mut neighbors = Vec::new();
    for row in -3..=3 {
        for column in -3..=3 {
            if row != 0 || column != 0 {
                neighbors.push(rect(
                    f64::from(column) * 200.0,
                    f64::from(row) * 100.0,
                    160.0,
                    60.0,
                ));
            }
        }
    }
    for count in 0..=neighbors.len() {
        let mut occupied = vec![anchor];
        occupied.extend(neighbors.iter().take(count).copied());
        let placed = place_ghost(anchor, width, height, &occupied);
        assert_eq!((placed.width, placed.height), (width, height));
        for other in &occupied {
            assert!(
                !overlap(&placed, &inflate(other, GHOST_GAP)),
                "{count}: {placed:?} over {other:?}"
            );
        }
    }

    // A wall of boxes with no free ring falls back to the right of everything.
    let wall: Vec<Rect> = (-20..=20)
        .flat_map(|row| {
            (-20..=20).map(move |column| {
                rect(
                    f64::from(column) * 160.0,
                    f64::from(row) * 60.0,
                    160.0,
                    60.0,
                )
            })
        })
        .collect();
    let placed = place_ghost(anchor, width, height, &wall);
    assert!(wall.iter().all(|other| !overlap(&placed, other)));
}

#[test]
fn only_a_review_canvas_with_a_ghost_has_the_suggestion_context() {
    assert_eq!(
        key_context(false, false, false, true),
        "DiagramCanvas suggestion"
    );
    assert_eq!(key_context(false, false, false, false), "DiagramCanvas");
    for ghost in [false, true] {
        assert_eq!(
            key_context(true, false, false, ghost),
            "DiagramCanvas DiagramFocus"
        );
        assert_eq!(key_context(false, true, true, ghost), "DiagramEditing");
        assert_eq!(
            key_context(false, false, true, ghost),
            crate::freeform::KEY_CONTEXT
        );
        assert!(!key_context(true, false, true, ghost).contains("suggestion"));
    }
}

#[test]
fn the_layout_draws_the_shown_proposal_over_the_scene_only() {
    let diagram = Diagram {
        nodes: two_boxes(),
        ..Diagram::default()
    };
    let scene = CanvasScene::new(&diagram);
    let mut ghosts = GhostState::default();
    assert_eq!(layout(&scene, &ghosts, None), None);

    ghosts.show(vec![add_box("a")], 0);
    let drawn = layout(&scene, &ghosts, None).expect("a ghost box");
    let (ghost, title, kind) = drawn.ghost_box.clone().unwrap();
    assert_eq!((title.as_str(), kind.as_deref()), ("Cache", Some("store")));
    for scene_box in &scene.boxes {
        assert!(!overlap(&ghost, &scene_box.rect), "{}", scene_box.id);
    }
    let edge = drawn.edge.clone().unwrap();
    assert_eq!(edge.label.as_deref(), Some("reads"));
    assert!(drawn.after.unwrap().1.starts_with("after "));
    assert_eq!(layout(&scene, &ghosts, Some("a")).unwrap().after, None);

    ghosts.show(vec![add_edge("a", "b")], 0);
    let drawn = layout(&scene, &ghosts, Some("a")).unwrap();
    assert!(drawn.ghost_box.is_none() && drawn.edge.is_some());

    // A proposal about a box the scene does not have draws nothing.
    ghosts.show(vec![add_edge("a", "gone")], 0);
    assert_eq!(layout(&scene, &ghosts, None), None);
    // Nor does any proposal over an empty scene.
    ghosts.show(vec![add_box("a")], 0);
    assert_eq!(layout(&CanvasScene::default(), &ghosts, None), None);

    ghosts.set_title(Some(TitleGhost {
        box_id: "b".to_string(),
        text: "ox b handler".to_string(),
    }));
    assert_eq!(
        title_layout(&scene, &ghosts).map(|(_, text)| text),
        Some("ox b handler".to_string())
    );
    assert!(ghosts.clear());
    assert_eq!(ghosts, GhostState::default());
    assert!(!ghosts.clear());
}

#[gpui::test]
async fn showing_a_ghost_leaves_the_diagram_store_scene_and_file_alone(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (task, store, view, cx) = open(cx, &temp, two_boxes(), false);
    let file = canvas_path(&task, "flow");
    let snapshot = |view: &Entity<DiagramView>, cx: &mut VisualTestContext| {
        let stored = store.read_with(cx, |store, _| store.diagram(&task, "flow").unwrap());
        view.read_with(cx, |view, _| {
            let rects: Vec<(String, Rect)> = view
                .scene()
                .boxes
                .iter()
                .map(|b| (b.id.to_string(), b.rect))
                .collect();
            let everything = rect(-1.0e6, -1.0e6, 2.0e6, 2.0e6);
            let mut boxes = view.scene().index().boxes_in(&everything);
            boxes.sort_unstable();
            let mut segments = view.scene().index().segments_in(&everything);
            segments.sort_unstable();
            (
                view.shown().unwrap().clone(),
                stored,
                rects,
                (boxes, segments),
            )
        })
    };
    let before = snapshot(&view, cx);
    let bytes = std::fs::read(&file).unwrap();

    show(&view, vec![add_box("a"), add_edge("a", "b")], cx);
    draw(cx);
    cx.run_until_parked();
    assert!(showing(&view, cx));
    let after = snapshot(&view, cx);
    assert!(
        Arc::ptr_eq(&before.0, &after.0),
        "shown() is the same diagram"
    );
    assert!(
        Arc::ptr_eq(&before.1, &after.1),
        "the store's diagram is the same"
    );
    assert_eq!(before.2, after.2, "no box moved");
    assert!(!before.3.0.is_empty(), "the index holds the boxes");
    assert_eq!(before.3, after.3, "the grid index is unchanged");
    assert_eq!(after.0.nodes.len(), 2);
    assert_eq!(std::fs::read(&file).unwrap(), bytes);

    let dump = view.read_with(cx, |view, _| view.dump_json());
    assert_eq!(dump["ghosts"]["showing"], true);
    assert_eq!(dump["ghosts"]["proposals"].as_array().unwrap().len(), 2);
    assert_eq!(dump["ghosts"]["proposals"][0]["op"]["title"], "Cache");
    assert_eq!(dump["all_boxes"], 2);
}

#[gpui::test]
async fn saving_with_a_ghost_writes_the_same_bytes_as_without(cx: &mut TestAppContext) {
    init(cx);
    let (with, without) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let mut written = Vec::new();
    for (temp, ghost) in [(&with, true), (&without, false)] {
        let task = seed(temp.path(), two_boxes(), false);
        let store = new_store(cx, temp.path());
        let view = cx.new(|cx| new_view(&task, &store, cx));
        cx.run_until_parked();
        if ghost {
            view.update(cx, |view, cx| view.show_ghosts(vec![add_box("a")], 0, cx));
        }
        // A write of the whole diagram as shown: flipped and laid out again.
        view.update(cx, |view, cx| view.toggle_direction(cx));
        cx.run_until_parked();
        view.read_with(cx, |view, _| assert_eq!(view.error(), None));
        written.push(std::fs::read(canvas_path(&task, "flow")).unwrap());
    }
    assert_eq!(written[0], written[1]);
    let seeded = {
        let temp = TempDir::new().unwrap();
        let task = seed(temp.path(), two_boxes(), false);
        std::fs::read(canvas_path(&task, "flow")).unwrap()
    };
    assert_ne!(written[0], seeded, "the write happened");
    let text = String::from_utf8(written[0].clone()).unwrap();
    assert!(!text.contains("Cache"), "no ghost in the file");
}

#[gpui::test]
async fn typing_a_title_and_committing_it_clear_the_ghosts(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (_, _, view, cx) = open(cx, &temp, two_boxes(), true);
    let title_ghost = || {
        Some(TitleGhost {
            box_id: "a".to_string(),
            text: "rest".to_string(),
        })
    };
    view.update(cx, |view, cx| {
        view.select_box(Some("a".to_string()), false, cx)
    });
    let began = view.update_in(cx, |view, window, cx| {
        title_edit::begin(view, "a", window, cx)
    });
    assert!(began);
    show(&view, vec![add_box("a")], cx);
    view.update(cx, |view, cx| view.set_title_ghost(title_ghost(), cx));
    assert!(showing(&view, cx));

    let editor = view.read_with(cx, |view, _| title_edit::editor(view).unwrap());
    editor.update_in(cx, |editor, window, cx| editor.insert("x", window, cx));
    view.read_with(cx, |view, _| {
        assert!(!view.ghosts().is_showing(), "typing dismisses the ghosts");
        assert_eq!(view.ghosts().title(), None);
    });

    // Committing the edit clears a title ghost made since.
    view.update(cx, |view, cx| view.set_title_ghost(title_ghost(), cx));
    let committed = view.update(cx, |view, cx| title_edit::commit_edit(view, cx));
    assert!(committed);
    view.read_with(cx, |view, _| assert_eq!(view.ghosts().title(), None));
}

#[gpui::test]
async fn a_ghost_the_scene_cannot_draw_is_cleared_on_the_paint(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (_, _, view, cx) = open(cx, &temp, two_boxes(), false);
    show(&view, vec![add_box("a")], cx);
    // The anchor is in the diagram but not in the scene.
    view.update(cx, |view, _| view.scene = Rc::new(CanvasScene::default()));
    draw(cx);
    assert!(!showing(&view, cx));
    assert!(!has_context(cx, "suggestion"));
}

#[gpui::test]
async fn a_selection_change_and_esc_clear_the_ghosts(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (_, _, view, cx) = open(cx, &temp, two_boxes(), false);
    view.update(cx, |view, cx| {
        view.select_box(Some("a".to_string()), false, cx)
    });
    show(&view, vec![add_box("a")], cx);
    // Selecting the same box again is no change.
    view.update(cx, |view, cx| {
        view.select_box(Some("a".to_string()), false, cx)
    });
    assert!(showing(&view, cx));
    view.update(cx, |view, cx| {
        view.select_box(Some("b".to_string()), false, cx)
    });
    assert!(!showing(&view, cx));

    // Esc dismisses the ghost and keeps the selection; the next Esc clears the selection.
    show(&view, vec![add_box("b")], cx);
    draw(cx);
    cx.dispatch_action(ClearSelection);
    assert!(!showing(&view, cx));
    view.read_with(cx, |view, _| assert_eq!(view.selected(), Some("b")));
    cx.dispatch_action(ClearSelection);
    view.read_with(cx, |view, _| assert_eq!(view.selected(), None));
}

#[gpui::test]
async fn a_review_canvas_has_the_suggestion_context_only_while_a_ghost_shows(
    cx: &mut TestAppContext,
) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (_, _, view, cx) = open(cx, &temp, two_boxes(), false);
    assert_eq!(
        view.read_with(cx, |view, _| view.mode()),
        CanvasMode::Review
    );
    assert!(has_context(cx, "DiagramCanvas"));
    assert!(!has_context(cx, "suggestion"));
    show(&view, vec![add_box("a")], cx);
    draw(cx);
    assert!(has_context(cx, "suggestion"));
    // A title ghost alone is no canvas ghost.
    view.update(cx, |view, cx| {
        view.clear_ghosts(cx);
        view.set_title_ghost(
            Some(TitleGhost {
                box_id: "a".to_string(),
                text: "rest".to_string(),
            }),
            cx,
        );
    });
    draw(cx);
    assert!(!has_context(cx, "suggestion"));
}

#[gpui::test]
async fn a_freeform_canvas_never_has_the_suggestion_context(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (_, _, view, cx) = open(cx, &temp, two_boxes(), true);
    assert_eq!(
        view.read_with(cx, |view, _| view.mode()),
        CanvasMode::Freeform
    );
    show(&view, vec![add_box("a")], cx);
    draw(cx);
    assert!(showing(&view, cx));
    assert!(has_context(cx, "freeform"));
    assert!(!has_context(cx, "suggestion"));
}

#[gpui::test]
async fn an_empty_diagram_draws_no_ghost(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (_, _, view, cx) = open(cx, &temp, Vec::new(), false);
    show(&view, vec![add_box("a")], cx);
    view.read_with(cx, |view, _| {
        assert!(view.scene().boxes.is_empty());
        assert_eq!(layout(view.scene(), view.ghosts(), None), None);
    });
    draw(cx);
    assert!(!showing(&view, cx), "a ghost over nothing is cleared");
    assert!(!has_context(cx, "suggestion"));
}

#[gpui::test]
async fn a_ghost_whose_anchor_is_gone_is_cleared_on_the_next_paint(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (_, _, view, cx) = open(cx, &temp, two_boxes(), false);
    view.update(cx, |view, cx| {
        view.show_ghosts(vec![add_edge("a", "gone")], 0, cx);
        view.set_title_ghost(
            Some(TitleGhost {
                box_id: "gone".to_string(),
                text: "rest".to_string(),
            }),
            cx,
        );
        assert!(view.ghosts().is_showing(), "showing never checks the boxes");
    });
    draw(cx);
    view.read_with(cx, |view, _| {
        assert!(!view.ghosts().is_showing());
        assert_eq!(view.ghosts().title(), None);
    });

    // A ghost whose boxes are there stays through paints.
    show(&view, vec![add_edge("a", "b")], cx);
    draw(cx);
    draw(cx);
    assert!(showing(&view, cx));
}

#[gpui::test]
async fn two_tabs_hold_their_own_ghosts_and_an_outside_edit_clears_both(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (task, store, first, cx) = open(cx, &temp, two_boxes(), false);
    let second = cx.new_window_entity({
        let (task, store) = (task.clone(), store.clone());
        move |_, cx| new_view(&task, &store, cx)
    });
    cx.run_until_parked();
    show(&first, vec![add_box("a")], cx);
    show(&second, vec![add_edge("a", "b")], cx);
    first.update(cx, |view, cx| view.clear_ghosts(cx));
    assert!(!showing(&first, cx));
    assert!(showing(&second, cx), "each tab holds its own ghosts");

    show(&first, vec![add_box("b")], cx);
    let write = store.update(cx, |store, cx| {
        store.edit(
            &task,
            "flow",
            vec![DiagramEdit::MoveTo {
                id: "a".to_string(),
                x: 0,
                y: 300,
            }],
            cx,
        )
    });
    write.await.unwrap();
    cx.run_until_parked();
    assert!(!showing(&first, cx));
    assert!(!showing(&second, cx));
}
