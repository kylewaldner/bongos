//! Accepting suggestions: the Tab overload on freeform and review canvases, one step and one write
//! per accept, validation against the diagram as it is now, a failed write, and cycling. Real files
//! in a temporary directory; the store writes through its own writer, run by the test executor.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bongos_diagram_model::{
    CodeBinding, Diagram, Direction, Edge, Kind, Node, NodeType, parse, render,
};
use bongos_suggest_model::types::{CandidateRef, Proposal, SuggestOp};
use fs::FakeFs;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, TestAppContext,
    VisualTestContext, WeakEntity,
};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::ACCEPT_FAILED;
use crate::DiagramSettings;
use crate::actions::{
    AcceptSuggestion, NewConnectedBox, NextSuggestion, PreviousSuggestion, SelectNextBox,
};
use crate::freeform::{commit, title_edit, undo};
use crate::store::DiagramStore;
use crate::store::disk::canvas_path;
use crate::store::edit::DiagramEdit;
use crate::suggest::ghost::TitleGhost;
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
        crate::suggest::init(cx);
    });
}

fn boxed(id: &str, x: i64) -> Node {
    let mut node = Node::new(id, NodeType::Text, x, 0, 160, 60);
    node.text = Some(format!("# Box {id}"));
    node
}

/// A task directory under `root` whose diagram `flow` holds boxes `a` and `b`.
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

/// A focused, painted tab on `flow`, and a count of the store's writes.
fn open<'a>(
    cx: &'a mut TestAppContext,
    temp: &TempDir,
    freeform: bool,
) -> (
    PathBuf,
    Entity<DiagramStore>,
    Entity<DiagramView>,
    Arc<AtomicUsize>,
    &'a mut VisualTestContext,
) {
    let task = seed(temp.path(), freeform);
    let fs = FakeFs::new(cx.executor());
    let state = temp.path().join("state");
    let writes = Arc::new(AtomicUsize::new(0));
    let store = cx.new(|_| {
        let mut store = DiagramStore::new(fs);
        store.set_state_dir(state);
        let writes = writes.clone();
        store.set_before_compare(Some(Arc::new(move |_| {
            writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })));
        store
    });
    let (view, cx) = cx.add_window_view({
        let (task, store) = (task.clone(), store.clone());
        move |_, cx| {
            DiagramView::new(
                ViewRow::new("l1", "flow"),
                task,
                store,
                WeakEntity::new_invalid(),
                cx,
            )
        }
    });
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx)
    });
    cx.run_until_parked();
    draw(cx);
    let mode = view.read_with(cx, |view, _| view.mode());
    let expected = if freeform {
        CanvasMode::Freeform
    } else {
        CanvasMode::Review
    };
    assert_eq!(mode, expected);
    (task, store, view, writes, cx)
}

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, cx| window.draw(cx).clear());
}

/// Dispatches `action` to the focused element, lets everything run and draws.
fn key(cx: &mut VisualTestContext, action: impl gpui::Action) {
    cx.dispatch_action(action);
    cx.run_until_parked();
    draw(cx);
}

fn on_disk(task: &Path) -> Diagram {
    let text = std::fs::read_to_string(canvas_path(task, "flow")).unwrap();
    parse("flow", &text).unwrap()
}

fn shown(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Arc<Diagram> {
    view.read_with(cx, |view, _| view.shown().unwrap().clone())
}

fn history_len(task: &Path, cx: &mut VisualTestContext) -> usize {
    cx.update(|_, cx| commit::history(task, "flow", cx).borrow().len())
}

fn editing(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, _| title_edit::editing(view).map(str::to_string))
}

fn editor_text(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, cx| {
        title_edit::editor(view).map(|editor| editor.read(cx).text(cx))
    })
}

fn showing(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> bool {
    view.read_with(cx, |view, _| view.ghosts().is_showing())
}

fn show(view: &Entity<DiagramView>, proposals: Vec<Proposal>, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| view.show_ghosts(proposals, 0, cx));
    draw(cx);
}

fn select(view: &Entity<DiagramView>, id: &str, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| {
        view.select_box(Some(id.to_string()), false, cx)
    });
}

fn begin_edit(view: &Entity<DiagramView>, id: &str, cx: &mut VisualTestContext) {
    let began = view.update_in(cx, |view, window, cx| {
        title_edit::begin(view, id, window, cx)
    });
    assert!(began);
    cx.run_until_parked();
    draw(cx);
}

fn title_ghost(view: &Entity<DiagramView>, id: &str, text: &str, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| {
        view.set_title_ghost(
            Some(TitleGhost {
                box_id: id.to_string(),
                text: text.to_string(),
            }),
            cx,
        )
    });
}

fn add_box(anchor: &str, binding: Option<CandidateRef>) -> Proposal {
    Proposal {
        op: SuggestOp::AddBox {
            anchor: anchor.to_string(),
            title: "Cache".to_string(),
            kind: Some("db".to_string()),
            edge_label: Some("reads".to_string()),
            binding,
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

fn set_kind(id: &str) -> Proposal {
    Proposal {
        op: SuggestOp::SetKind {
            id: id.to_string(),
            kind: "service".to_string(),
        },
        why: None,
    }
}

fn cache_binding() -> CodeBinding {
    CodeBinding {
        path: "src/cache.rs".to_string(),
        start_line: 3,
        end_line: 9,
        symbol: Some("Cache".to_string()),
        snippet: None,
        state: None,
        proposal: None,
        extra: Default::default(),
    }
}

fn cache_candidate() -> CandidateRef {
    CandidateRef {
        title: "Cache".to_string(),
        binding: Some(cache_binding()),
        label: None,
    }
}

fn node<'a>(diagram: &'a Diagram, id: &str) -> &'a Node {
    diagram.nodes.iter().find(|node| node.id == id).unwrap()
}

fn kind_of(diagram: &Diagram, id: &str) -> Option<Kind> {
    node(diagram, id)
        .bongos
        .as_ref()
        .and_then(|meta| meta.kind.clone())
}

/// The one box that is neither `a` nor `b`.
fn new_id(diagram: &Diagram) -> String {
    let new: Vec<&str> = diagram
        .nodes
        .iter()
        .map(|node| node.id.as_str())
        .filter(|id| !["a", "b"].contains(id))
        .collect();
    assert_eq!(new.len(), 1, "one new box: {new:?}");
    new[0].to_string()
}

fn ends(diagram: &Diagram) -> Vec<(String, String)> {
    diagram
        .edges
        .iter()
        .map(|edge| (edge.from_node.clone(), edge.to_node.clone()))
        .collect()
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

fn selected(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, _| view.selected().map(str::to_string))
}

fn writes_of(writes: &AtomicUsize) -> usize {
    writes.load(Ordering::SeqCst)
}

#[gpui::test]
async fn freeform_tab_with_no_ghost_makes_the_connected_box_as_before(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (task, _, view, _, cx) = open(cx, &temp, true);
    begin_edit(&view, "a", cx);
    key(cx, NewConnectedBox);
    let diagram = shown(&view, cx);
    assert_eq!(diagram.nodes.len(), 3);
    let new = new_id(&diagram);
    assert_eq!(editing(&view, cx), Some(new.clone()));
    assert_eq!(
        node(&diagram, &new).text,
        None,
        "an empty box, no suggestion"
    );
    assert_eq!(ends(&diagram), vec![pair("a", &new)]);
    assert_eq!(history_len(&task, cx), 1);
    assert_eq!(on_disk(&task).nodes.len(), 3);
}

#[gpui::test]
async fn review_accept_with_no_ghost_selects_the_next_box_as_tab_did(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (task, _, view, writes, cx) = open(cx, &temp, false);
    let base = writes_of(&writes);
    select(&view, "a", cx);
    key(cx, SelectNextBox::default());
    let by_tab = selected(&view, cx);
    assert!(by_tab.is_some() && by_tab.as_deref() != Some("a"));

    select(&view, "a", cx);
    key(cx, AcceptSuggestion);
    assert_eq!(selected(&view, cx), by_tab);
    assert_eq!(writes_of(&writes), base, "nothing written");
    assert_eq!(on_disk(&task).nodes.len(), 2);
}

#[gpui::test]
async fn each_tab_combination_of_title_and_canvas_ghost_does_exactly_one_thing(
    cx: &mut TestAppContext,
) {
    init(cx);
    for (title, canvas) in [(true, true), (true, false), (false, true), (false, false)] {
        let label = format!("title ghost {title}, canvas ghost {canvas}");
        let temp = TempDir::new().unwrap();
        let (task, _, view, writes, vcx) = open(cx, &temp, true);
        begin_edit(&view, "a", vcx);
        if canvas {
            show(&view, vec![add_box("a", None)], vcx);
        }
        if title {
            title_ghost(&view, "a", " cache", vcx);
        }
        let (steps, base) = (history_len(&task, vcx), writes_of(&writes));
        key(vcx, NewConnectedBox);
        let after = shown(&view, vcx);
        if title {
            // The title text alone: no box, no step, no write.
            assert_eq!(
                editor_text(&view, vcx).as_deref(),
                Some("# Box a cache"),
                "{label}"
            );
            assert_eq!(editing(&view, vcx).as_deref(), Some("a"), "{label}");
            assert_eq!(after.nodes.len(), 2, "{label}");
            assert!(after.edges.is_empty(), "{label}");
            assert_eq!(history_len(&task, vcx), steps, "{label}");
            assert_eq!(writes_of(&writes), base, "{label}");
        } else {
            assert_eq!(after.nodes.len(), 3, "{label}");
            let new = new_id(&after);
            assert_eq!(ends(&after), vec![pair("a", &new)], "{label}");
            assert_eq!(history_len(&task, vcx), steps + 1, "{label}");
            assert_eq!(editing(&view, vcx), Some(new.clone()), "{label}");
            let text = node(&after, &new).text.clone();
            if canvas {
                assert_eq!(text.as_deref(), Some("Cache"), "{label}");
                assert_eq!(kind_of(&after, &new), Some(Kind::Db), "{label}");
                assert_eq!(after.edges[0].label.as_deref(), Some("reads"), "{label}");
            } else {
                assert_eq!(text, None, "{label}: Tab's own empty box");
            }
        }
        view.read_with(vcx, |view, _| {
            assert!(!view.ghosts().is_showing(), "{label}");
            assert_eq!(view.ghosts().title(), None, "{label}");
        });
    }
}

#[gpui::test]
async fn a_second_tab_after_a_title_accept_creates_a_box(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (task, _, view, _, cx) = open(cx, &temp, true);
    begin_edit(&view, "a", cx);
    show(&view, vec![add_box("a", None)], cx);
    title_ghost(&view, "a", " cache", cx);
    key(cx, NewConnectedBox);
    assert_eq!(
        shown(&view, cx).nodes.len(),
        2,
        "the first Tab takes the title"
    );

    // The canvas ghost made again for the new title: the second Tab accepts it as a box.
    show(&view, vec![add_box("a", None)], cx);
    key(cx, NewConnectedBox);
    let after = shown(&view, cx);
    assert_eq!(after.nodes.len(), 3);
    let new = new_id(&after);
    assert_eq!(node(&after, &new).text.as_deref(), Some("Cache"));
    assert_eq!(node(&after, "a").text.as_deref(), Some("# Box a cache"));
    assert_eq!(history_len(&task, cx), 2, "the title, then the box");

    // With no ghost, the next Tab is Tab's own box.
    key(cx, NewConnectedBox);
    assert_eq!(shown(&view, cx).nodes.len(), 4);
    assert_eq!(on_disk(&task).nodes.len(), 4);
}

#[gpui::test]
async fn an_accepted_box_undoes_in_one_step(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (task, _, view, _, cx) = open(cx, &temp, true);
    select(&view, "a", cx);
    show(&view, vec![add_box("a", None)], cx);
    key(cx, NewConnectedBox);
    let written = on_disk(&task);
    assert_eq!((written.nodes.len(), written.edges.len()), (3, 1));
    assert_eq!(history_len(&task, cx), 1, "one step");
    let new = new_id(&written);
    assert_eq!(editing(&view, cx), Some(new), "the title is in edit mode");

    view.update_in(cx, |view, window, cx| undo::undo(view, Some(window), cx));
    cx.run_until_parked();
    let undone = on_disk(&task);
    assert_eq!((undone.nodes.len(), undone.edges.len()), (2, 0));
    let shown = shown(&view, cx);
    assert_eq!((shown.nodes.len(), shown.edges.len()), (2, 0));
}

#[gpui::test]
async fn a_missing_edge_and_a_kind_accept_land_as_one_edge_and_one_kind(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (task, _, view, writes, cx) = open(cx, &temp, false);
    let (before, base) = (on_disk(&task), writes_of(&writes));

    show(&view, vec![add_edge("a", "b")], cx);
    key(cx, AcceptSuggestion);
    let after = on_disk(&task);
    assert_eq!(ends(&after), vec![pair("a", "b")]);
    assert_eq!(after.edges[0].label.as_deref(), Some("calls"));
    assert_eq!(after.nodes, before.nodes, "no box changed");
    assert_eq!(writes_of(&writes), base + 1);
    assert!(!showing(&view, cx));

    show(&view, vec![set_kind("b")], cx);
    key(cx, AcceptSuggestion);
    let kinded = on_disk(&task);
    assert_eq!(kind_of(&kinded, "b"), Some(Kind::Service));
    assert_eq!(kind_of(&kinded, "a"), None);
    assert_eq!(kinded.edges, after.edges, "no edge changed");
    assert_eq!(kinded.nodes.len(), 2);
    assert_eq!(
        (node(&kinded, "b").x(), node(&kinded, "b").y()),
        (node(&before, "b").x(), node(&before, "b").y())
    );
    assert_eq!(writes_of(&writes), base + 2);
}

#[gpui::test]
async fn freeform_edge_and_kind_accepts_are_one_step_each(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (task, _, view, _, cx) = open(cx, &temp, true);
    select(&view, "a", cx);
    show(&view, vec![add_edge("a", "b")], cx);
    key(cx, NewConnectedBox);
    assert_eq!(ends(&shown(&view, cx)), vec![pair("a", "b")]);
    assert_eq!(shown(&view, cx).nodes.len(), 2);
    assert_eq!(history_len(&task, cx), 1);

    show(&view, vec![set_kind("a")], cx);
    key(cx, NewConnectedBox);
    let after = shown(&view, cx);
    assert_eq!(kind_of(&after, "a"), Some(Kind::Service));
    assert_eq!((after.nodes.len(), after.edges.len()), (2, 1));
    assert_eq!(history_len(&task, cx), 2);
    assert_eq!(kind_of(&on_disk(&task), "a"), Some(Kind::Service));
}

#[gpui::test]
async fn a_review_box_its_edge_and_binding_are_one_write_and_the_box_is_selected(
    cx: &mut TestAppContext,
) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (task, _, view, writes, cx) = open(cx, &temp, false);
    select(&view, "a", cx);
    let base = writes_of(&writes);
    show(&view, vec![add_box("a", Some(cache_candidate()))], cx);
    key(cx, AcceptSuggestion);

    let after = on_disk(&task);
    assert_eq!(after.nodes.len(), 3);
    let new = new_id(&after);
    let accepted = node(&after, &new);
    assert_eq!(accepted.text.as_deref(), Some("Cache"));
    let code = accepted
        .bongos
        .as_ref()
        .and_then(|meta| meta.code.clone())
        .expect("bound");
    assert_eq!(
        (code.path.as_str(), code.symbol.as_deref()),
        ("src/cache.rs", Some("Cache"))
    );
    assert_eq!(ends(&after), vec![pair("a", &new)]);
    assert_eq!(
        writes_of(&writes),
        base + 1,
        "box, edge and binding in one write"
    );
    assert_eq!(selected(&view, cx), Some(new));
    assert_eq!(editing(&view, cx), None, "a review box is not edited");
    assert!(!showing(&view, cx));
}

#[gpui::test]
async fn a_failed_accept_write_shows_the_banner_and_no_part_of_the_box(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (task, store, view, _, cx) = open(cx, &temp, false);
    store.update(cx, |store, _| {
        store.set_before_compare(Some(Arc::new(|_| Err(std::io::Error::other("disk full")))))
    });
    show(&view, vec![add_box("a", Some(cache_candidate()))], cx);
    key(cx, AcceptSuggestion);

    assert_eq!(on_disk(&task).nodes.len(), 2);
    assert!(on_disk(&task).edges.is_empty());
    let diagram = shown(&view, cx);
    assert_eq!((diagram.nodes.len(), diagram.edges.len()), (2, 0));
    view.read_with(cx, |view, _| {
        let error = view.error().unwrap();
        assert!(
            error.starts_with(ACCEPT_FAILED) && error.contains("disk full"),
            "{error}"
        );
        assert!(!view.ghosts().is_showing());
    });
    store.read_with(cx, |store, _| {
        assert!(store.pending(&task).is_empty(), "not kept for a retry")
    });

    // A later write does not bring the box back.
    store.update(cx, |store, _| store.set_before_compare(None));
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
    let later = on_disk(&task);
    assert_eq!((later.nodes.len(), later.edges.len()), (2, 0));
}

#[gpui::test]
async fn a_ghost_made_before_an_outside_change_is_checked_again_and_dropped(
    cx: &mut TestAppContext,
) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (task, store, view, writes, cx) = open(cx, &temp, false);
    let mut edge = Edge::new("e1", "a", "b");
    edge.label = Some("calls".to_string());
    let write = store.update(cx, |store, cx| {
        store.edit(&task, "flow", vec![DiagramEdit::AddEdge(edge)], cx)
    });
    write.await.unwrap();
    cx.run_until_parked();
    let base = writes_of(&writes);

    // Proposals made before the change arrive after it.
    show(&view, vec![add_edge("a", "b")], cx);
    key(cx, AcceptSuggestion);
    assert_eq!(on_disk(&task).edges.len(), 1, "no second edge");
    assert_eq!(writes_of(&writes), base, "nothing written");
    assert!(!showing(&view, cx), "the stale ghost is dismissed");
    view.read_with(cx, |view, _| assert_eq!(view.error(), None));

    // Proposals about a box that is gone are dropped too, unpainted.
    for proposal in [
        add_box("gone", None),
        set_kind("gone"),
        add_edge("a", "gone"),
    ] {
        view.update(cx, |view, cx| view.show_ghosts(vec![proposal], 0, cx));
        key(cx, AcceptSuggestion);
        assert_eq!(writes_of(&writes), base);
        assert!(!showing(&view, cx));
    }
    let after = on_disk(&task);
    assert_eq!((after.nodes.len(), after.edges.len()), (2, 1));
}

#[gpui::test]
async fn a_freeform_accept_that_fails_to_write_stays_one_pending_box_and_retries_whole(
    cx: &mut TestAppContext,
) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (task, store, view, writes, cx) = open(cx, &temp, true);
    select(&view, "a", cx);
    store.update(cx, |store, _| {
        store.set_before_compare(Some(Arc::new(|_| Err(std::io::Error::other("disk full")))))
    });
    show(&view, vec![add_box("a", None)], cx);
    key(cx, NewConnectedBox);

    assert!(!showing(&view, cx), "the ghost is dismissed");
    assert_eq!(on_disk(&task).nodes.len(), 2, "nothing reached the disk");
    view.read_with(cx, |view, _| {
        let error = view.error().unwrap();
        assert!(
            error.starts_with("Could not save the diagram") && error.contains("disk full"),
            "{error}"
        );
    });
    // The whole box (node, edge and kind) is shown together, never part of it.
    let diagram = shown(&view, cx);
    assert_eq!((diagram.nodes.len(), diagram.edges.len()), (3, 1));
    let new = new_id(&diagram);
    assert_eq!(ends(&diagram), vec![pair("a", &new)]);
    assert_eq!(kind_of(&diagram, &new), Some(Kind::Db));
    store.read_with(cx, |store, _| {
        let pending = store.pending(&task);
        assert_eq!(pending.len(), 1, "one batch");
        // The box carries its kind, so the batch is the box and its edge, together.
        assert_eq!(pending[0].edits.len(), 2, "box and edge together");
    });

    // The disk works again: one retry writes all of it in one write.
    store.update(cx, |store, _| {
        let writes = writes.clone();
        store.set_before_compare(Some(Arc::new(move |_| {
            writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })))
    });
    let base = writes_of(&writes);
    assert!(view.update(cx, |view, cx| commit::retry(view, cx)));
    cx.run_until_parked();
    assert_eq!(writes_of(&writes), base + 1, "one write");
    let written = on_disk(&task);
    assert_eq!((written.nodes.len(), written.edges.len()), (3, 1));
    assert_eq!(kind_of(&written, &new), Some(Kind::Db));
    assert_eq!(ends(&written), vec![pair("a", &new)]);
    view.read_with(cx, |view, _| assert_eq!(view.error(), None));
    store.read_with(cx, |store, _| assert!(store.pending(&task).is_empty()));
}

#[gpui::test]
async fn a_freeform_ghost_made_before_an_outside_change_is_dropped_on_tab(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (task, store, view, writes, cx) = open(cx, &temp, true);
    let mut edge = Edge::new("e1", "a", "b");
    edge.label = Some("calls".to_string());
    let write = store.update(cx, |store, cx| {
        store.edit(&task, "flow", vec![DiagramEdit::AddEdge(edge)], cx)
    });
    write.await.unwrap();
    cx.run_until_parked();
    draw(cx);
    select(&view, "a", cx);
    let (base, steps) = (writes_of(&writes), history_len(&task, cx));

    show(&view, vec![add_edge("a", "b")], cx);
    key(cx, NewConnectedBox);
    assert_eq!(on_disk(&task).edges.len(), 1, "no second edge");
    assert_eq!(shown(&view, cx).edges.len(), 1);
    assert_eq!(writes_of(&writes), base, "nothing written");
    assert_eq!(history_len(&task, cx), steps, "no step");
    assert!(!showing(&view, cx), "the stale ghost is dismissed");
    view.read_with(cx, |view, _| assert_eq!(view.error(), None));
}

#[gpui::test]
async fn cycling_wraps_around_and_does_nothing_with_one_proposal(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let (_, _, view, _, cx) = open(cx, &temp, false);
    let index = |view: &Entity<DiagramView>, cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| view.ghosts().index())
    };
    show(
        &view,
        vec![add_box("a", None), add_edge("a", "b"), set_kind("b")],
        cx,
    );
    let mut seen = Vec::new();
    for _ in 0..3 {
        key(cx, NextSuggestion);
        seen.push(index(&view, cx));
    }
    assert_eq!(seen, [1, 2, 0], "next wraps to the first");
    key(cx, PreviousSuggestion);
    assert_eq!(index(&view, cx), 2, "previous wraps to the last");
    key(cx, PreviousSuggestion);
    assert_eq!(index(&view, cx), 1);

    show(&view, vec![add_edge("a", "b")], cx);
    let before = view.read_with(cx, |view, _| view.ghosts().clone());
    key(cx, NextSuggestion);
    key(cx, PreviousSuggestion);
    view.read_with(cx, |view, _| assert_eq!(view.ghosts(), &before));
    assert!(showing(&view, cx));
}
