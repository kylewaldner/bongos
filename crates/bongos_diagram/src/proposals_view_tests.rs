//! The tab and the proposal of an agent: real files in a temporary directory, a store over a fake
//! file system (the tab is told to read the proposal, as the store's stamps do in the app).

use std::path::{Path, PathBuf};

use bongos_diagram_model::{Diagram, Node, NodeType, render};
use fs::FakeFs;
use gpui::{AppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::{ProposalState, proposal_path};
use crate::DiagramSettings;
use crate::store::DiagramStore;
use crate::store::disk::canvas_path;
use crate::view::{DiagramView, ViewRow};

const TWO_BOXES: &str = r#"{
  "schema": "bongos-diagram-draft/1",
  "title": "Split the writer",
  "boxes": [
    {"id": "queue", "title": "Queue"},
    {"id": "sink", "title": "Sink"}
  ],
  "edges": [{"from": "queue", "to": "sink", "style": "call"}]
}"#;

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DiagramSettings::register(cx);
    });
}

/// The task's directory with the canvas `flow`, which holds the one box `writer`.
fn seed(temp: &TempDir) -> PathBuf {
    let task = temp.path().join("task");
    let mut writer = Node::new("writer", NodeType::Text, 10, 20, 160, 60);
    writer.text = Some("# Writer".to_string());
    let diagram = Diagram {
        nodes: vec![writer],
        ..Diagram::default()
    };
    let path = canvas_path(&task, "flow");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, render(&diagram)).unwrap();
    task
}

fn on_disk(task: &Path) -> Diagram {
    crate::store::disk::load(&canvas_path(task, "flow"))
        .unwrap()
        .unwrap()
}

fn open_tab<'a>(
    cx: &'a mut TestAppContext,
    temp: &TempDir,
    task: &Path,
) -> (Entity<DiagramView>, &'a mut VisualTestContext) {
    // The store writes on real threads; awaiting its writes parks until they land.
    cx.executor().allow_parking();
    let fake = FakeFs::new(cx.executor());
    let state_dir = temp.path().join("state");
    let store = cx.new(|_| {
        let mut store = DiagramStore::new(fake);
        store.set_state_dir(state_dir);
        store
    });
    let (view, vcx) = cx.add_window_view({
        let task = task.to_path_buf();
        move |_, cx| DiagramView::new(ViewRow::new("l1", "flow"), task, store, cx)
    });
    vcx.run_until_parked();
    view.update_in(vcx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx)
    });
    vcx.update(|window, cx| window.draw(cx).clear());
    (view, vcx)
}

fn read_proposal(view: &Entity<DiagramView>, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| view.read_proposal(cx));
    cx.run_until_parked();
}

fn dimmed(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Vec<String> {
    let mut ids: Vec<String> = view.read_with(cx, |view, _| {
        view.decorations()
            .iter()
            .filter(|(_, decoration)| decoration.dimmed)
            .map(|(id, _)| id.clone())
            .collect()
    });
    ids.sort();
    ids
}

fn box_count(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> usize {
    view.read_with(cx, |view, _| view.scene().boxes.len())
}

fn accept(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let action = cx.build_action("diagram::AcceptProposals", None).unwrap();
        window.dispatch_action(action, cx);
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn a_valid_proposal_shows_two_dimmed_boxes_and_p_makes_them_normal(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let task = seed(&temp);
    let before = std::fs::read(canvas_path(&task, "flow")).unwrap();
    let (view, vcx) = open_tab(cx, &temp, &task);
    assert_eq!(box_count(&view, vcx), 1);

    std::fs::write(proposal_path(&task, "flow"), TWO_BOXES).unwrap();
    read_proposal(&view, vcx);
    assert_eq!(box_count(&view, vcx), 3, "the two proposed boxes show");
    assert_eq!(
        dimmed(&view, vcx),
        ["queue", "sink"],
        "and only they are dimmed"
    );
    assert_eq!(view.read_with(vcx, |view, _| view.proposal_notice()), None);
    assert_eq!(
        std::fs::read(canvas_path(&task, "flow")).unwrap(),
        before,
        "the canvas is not written before the proposal is accepted"
    );

    accept(vcx);
    let written = on_disk(&task);
    let mut ids: Vec<&str> = written.nodes.iter().map(|node| node.id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, ["queue", "sink", "writer"]);
    assert_eq!(written.edges.len(), 1);
    assert!(
        !proposal_path(&task, "flow").exists(),
        "the proposal file is removed"
    );
    assert_eq!(
        dimmed(&view, vcx),
        Vec::<String>::new(),
        "the boxes are normal"
    );
    assert_eq!(box_count(&view, vcx), 3);
    view.read_with(vcx, |view, _| {
        assert_eq!(*view.proposal(), ProposalState::None);
        assert_eq!(view.error(), None);
    });
}

#[gpui::test]
async fn an_invalid_proposal_shows_its_reasons_and_adds_nothing(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let task = seed(&temp);
    let before = std::fs::read(canvas_path(&task, "flow")).unwrap();
    let (view, vcx) = open_tab(cx, &temp, &task);

    let invalid = r#"{"schema": "bongos-diagram-draft/1", "title": "Bad",
        "boxes": [{"id": "queue", "title": "Queue"}],
        "edges": [{"from": "queue", "to": "nowhere", "style": "call"}]}"#;
    std::fs::write(proposal_path(&task, "flow"), invalid).unwrap();
    read_proposal(&view, vcx);

    let notice = view
        .read_with(vcx, |view, _| view.proposal_notice())
        .expect("the reasons show");
    assert!(notice.contains("nowhere"), "{notice}");
    assert_eq!(box_count(&view, vcx), 1, "nothing unvalidated appears");
    assert_eq!(dimmed(&view, vcx), Vec::<String>::new());

    accept(vcx);
    assert_eq!(std::fs::read(canvas_path(&task, "flow")).unwrap(), before);
    assert!(
        proposal_path(&task, "flow").exists(),
        "the file is left alone"
    );
    assert_eq!(box_count(&view, vcx), 1);
    assert!(view.read_with(vcx, |view, _| view.error().is_some()));
}
