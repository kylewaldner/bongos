//! The diagram tab: the row it is saved as, restoring from that row, the store's active diagram,
//! and a frame painted in a test window. Real files in a temporary directory; the store watches
//! through the fake file system.

use std::path::{Path, PathBuf};

use bongos_diagram_model::{Diagram, DiagramMeta, Kind, Node, NodeMeta, NodeType, render};
use fs::FakeFs;
use gpui::{AppContext as _, BorrowAppContext as _, Entity, TestAppContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;
use workspace::item::Item as _;

use super::{CanvasMode, DiagramView, ViewRow};
use crate::DiagramSettings;
use crate::store::disk::canvas_path;
use crate::store::{ActiveDiagram, DiagramStore};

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
    let task = root.join("task");
    let diagram = Diagram {
        nodes: vec![node("a", Kind::Class, 0), node("b", Kind::Queue, 220)],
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

fn new_store(cx: &mut TestAppContext) -> Entity<DiagramStore> {
    let fs = FakeFs::new(cx.executor());
    cx.new(|_| DiagramStore::new(fs))
}

fn row() -> ViewRow {
    ViewRow::new("l1", "flow")
}

#[gpui::test]
async fn the_item_restores_from_its_saved_row(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path());
    let store = new_store(cx);

    let first = cx
        .update(|cx| DiagramView::from_row(&row(), Some(task.clone()), store.clone(), cx))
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
        .update(|cx| DiagramView::from_row(&saved, Some(task.clone()), store.clone(), cx))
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

    let unknown_task = cx.update(|cx| DiagramView::from_row(&saved, None, store.clone(), cx));
    assert!(unknown_task.is_err());
}

#[gpui::test]
async fn a_saved_tab_does_not_restore_while_diagrams_are_off(cx: &mut TestAppContext) {
    init(cx, false);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path());
    let store = new_store(cx);
    let restored = cx.update(|cx| DiagramView::from_row(&row(), Some(task), store.clone(), cx));
    assert!(restored.is_err());
    store.read_with(cx, |store, _| assert_eq!(store.active(), None));
}

#[gpui::test]
async fn a_frame_paints_the_loaded_diagram_in_a_window(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed(temp.path());
    let store = new_store(cx);
    let (view, cx) =
        cx.add_window_view(|_, cx| DiagramView::new(row(), task.clone(), store.clone(), cx));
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
