//! The undo history: the tree, undo and redo, refusals, and undoing over a file another tool
//! changed.

use bongos_diagram_model::{Diagram, Edge, Node, NodeType, parse, render};

use super::{History, HistoryError, UndoStep};
use crate::store::edit::{DiagramEdit, EditError, apply, apply_all, guard_all, invert_all};

const FILE: &str = r#"{
  "nodes": [
    {"id": "a", "type": "text", "x": 0, "y": 0, "width": 100, "height": 40, "keepA": [1, 2],
     "bongos": {"note": "a.md", "unknownMeta": {"z": true}}},
    {"id": "b", "type": "text", "x": 200.5, "y": 0, "width": 100, "height": 40, "keepB": "b"},
    {"id": "c", "type": "text", "x": 0, "y": 100, "width": 100, "height": 40}
  ],
  "edges": [
    {"id": "e1", "fromNode": "a", "toNode": "b", "label": "one", "keepE1": 1},
    {"id": "e2", "fromNode": "c", "toNode": "b", "keepE2": 2},
    {"id": "e3", "fromNode": "a", "toNode": "c"}
  ],
  "bongos": {"version": 1, "title": "T", "keepTop": 1}
}"#;

fn read(text: &str) -> Diagram {
    parse("test", text).unwrap()
}

fn nudge(id: &str, dx: i64) -> DiagramEdit {
    DiagramEdit::Nudge {
        id: id.to_string(),
        dx,
        dy: 0,
    }
}

/// Does `forward` to `diagram` and records it, with its removals guarded, and its inverse.
fn act(history: &mut History, diagram: &mut Diagram, label: &str, forward: Vec<DiagramEdit>) {
    let inverse = invert_all(&forward, diagram).unwrap();
    let guarded = guard_all(&forward, diagram).unwrap();
    apply_all(diagram, &forward).unwrap();
    history.record(label, guarded, inverse);
}

fn x_of(diagram: &Diagram, id: &str) -> f64 {
    diagram.nodes.iter().find(|node| node.id == id).unwrap().x()
}

#[test]
fn an_empty_history_has_nothing_to_undo_or_redo() {
    let mut history = History::new();
    let mut diagram = read(FILE);
    let before = diagram.clone();
    let error = history.undo(&mut diagram).unwrap_err();
    assert_eq!(error, HistoryError::NothingToUndo);
    assert_eq!(error.to_string(), "nothing to undo");
    let error = history.redo(&mut diagram).unwrap_err();
    assert_eq!(error, HistoryError::NothingToRedo);
    assert_eq!(error.to_string(), "nothing to redo");
    assert_eq!(diagram, before);
    assert!(history.is_empty());
    assert_eq!(history.current(), History::ROOT);
    assert_eq!(history.undo_label(), None);
    assert_eq!(history.redo_label(), None);
}

#[test]
fn undo_and_redo_walk_one_branch() {
    let mut history = History::new();
    let mut diagram = read(FILE);
    let original = render(&diagram);
    act(&mut history, &mut diagram, "move a", vec![nudge("a", 10)]);
    act(&mut history, &mut diagram, "move b", vec![nudge("b", 5)]);
    let both = render(&diagram);
    assert_eq!(history.len(), 2);
    assert_eq!(history.depth(history.current()), 2);
    assert_eq!(history.undo_label(), Some("move b"));
    assert_eq!(history.redo_label(), None);

    let step = history.undo(&mut diagram).unwrap();
    assert_eq!(
        step,
        UndoStep {
            label: "move b".into(),
            now: 1
        }
    );
    assert_eq!(x_of(&diagram, "b"), 200.5);
    assert_eq!(history.redo_label(), Some("move b"));
    history.undo(&mut diagram).unwrap();
    assert_eq!(render(&diagram), original);
    assert_eq!(history.current(), History::ROOT);
    assert_eq!(
        history.undo(&mut diagram).unwrap_err(),
        HistoryError::NothingToUndo
    );

    assert_eq!(history.redo(&mut diagram).unwrap().label, "move a");
    assert_eq!(history.redo(&mut diagram).unwrap().label, "move b");
    assert_eq!(render(&diagram), both);
    assert_eq!(
        history.redo(&mut diagram).unwrap_err(),
        HistoryError::NothingToRedo
    );
}

#[test]
fn an_action_after_an_undo_starts_a_branch_and_keeps_the_old_one() {
    let mut history = History::new();
    let mut diagram = read(FILE);
    act(&mut history, &mut diagram, "first", vec![nudge("a", 1)]);
    act(
        &mut history,
        &mut diagram,
        "old branch",
        vec![nudge("a", 100)],
    );
    let old_tip = history.current();
    history.undo(&mut diagram).unwrap();
    act(
        &mut history,
        &mut diagram,
        "new branch",
        vec![nudge("a", 200)],
    );
    let new_tip = history.current();

    let first = history.parent(new_tip).unwrap();
    assert_eq!(history.parent(old_tip), Some(first));
    assert_eq!(history.children(first), &[old_tip, new_tip]);
    assert_eq!(history.label(old_tip), "old branch");
    assert_eq!(history.depth(old_tip), history.depth(new_tip));

    // Redo after the new branch follows the most recent child.
    history.undo(&mut diagram).unwrap();
    assert_eq!(history.redo_target(first), Some(new_tip));
    assert_eq!(history.redo(&mut diagram).unwrap().label, "new branch");
    assert_eq!(x_of(&diagram, "a"), 201.0);

    // The old branch is still reachable: undo to the fork, choose it, redo down it.
    history.undo(&mut diagram).unwrap();
    assert_eq!(history.current(), first);
    assert!(history.choose_branch(old_tip));
    assert!(!history.choose_branch(History::ROOT));
    assert_eq!(history.redo(&mut diagram).unwrap().label, "old branch");
    assert_eq!(x_of(&diagram, "a"), 101.0);
    assert_eq!(history.children(first).len(), 2);

    // Undoing from the old tip makes the old branch the one redo follows.
    let mut diagram = read(FILE);
    let mut history = History::new();
    act(&mut history, &mut diagram, "first", vec![nudge("a", 1)]);
    act(
        &mut history,
        &mut diagram,
        "old branch",
        vec![nudge("a", 100)],
    );
    history.undo(&mut diagram).unwrap();
    act(
        &mut history,
        &mut diagram,
        "new branch",
        vec![nudge("a", 200)],
    );
    history.undo(&mut diagram).unwrap();
    assert_eq!(history.redo_label(), Some("new branch"));
}

#[test]
fn a_refused_inverse_leaves_the_tree_and_the_diagram_alone() {
    let mut history = History::new();
    let mut diagram = read(FILE);
    act(
        &mut history,
        &mut diagram,
        "delete b",
        vec![DiagramEdit::RemoveNode { id: "b".into() }],
    );
    // Another tool put a box with the same id in its place.
    apply(
        &mut diagram,
        &DiagramEdit::AddNode(Node::new("b", NodeType::Text, 0, 0, 1, 1)),
    )
    .unwrap();
    let snapshot = diagram.clone();
    let at = history.current();
    let error = history.undo(&mut diagram).unwrap_err();
    assert_eq!(
        error,
        HistoryError::Refused {
            label: "delete b".into(),
            reason: EditError::Taken("b".into())
        }
    );
    assert!(error.to_string().contains("the diagram already has b"));
    assert!(error.to_string().contains("delete b"));
    assert_eq!(diagram, snapshot);
    assert_eq!(history.current(), at);
    assert_eq!(history.redo_target(History::ROOT), Some(at));
    assert_eq!(history.len(), 1);

    // A refused redo changes nothing either.
    let mut clean = read(FILE);
    let mut history = History::new();
    act(&mut history, &mut clean, "move a", vec![nudge("a", 3)]);
    history.undo(&mut clean).unwrap();
    apply(&mut clean, &DiagramEdit::RemoveNode { id: "a".into() }).unwrap();
    let snapshot = clean.clone();
    let error = history.redo(&mut clean).unwrap_err();
    assert_eq!(
        error,
        HistoryError::Refused {
            label: "move a".into(),
            reason: EditError::NoBox("a".into())
        }
    );
    assert_eq!(clean, snapshot);
    assert_eq!(history.current(), History::ROOT);
}

#[test]
fn undoing_a_delete_over_a_rewritten_file_restores_the_box_and_its_arrows() {
    let mut history = History::new();
    let mut diagram = read(FILE);
    act(
        &mut history,
        &mut diagram,
        "delete b",
        vec![DiagramEdit::RemoveNode { id: "b".into() }],
    );
    assert!(diagram.edges.iter().all(|edge| edge.id == "e3"));

    // An agent rewrites the file: it reads it, adds a box and writes it.
    let mut rewritten = read(&render(&diagram));
    apply(
        &mut rewritten,
        &DiagramEdit::AddNode(Node::new("agent", NodeType::Text, 400, 400, 80, 30)),
    )
    .unwrap();
    let mut fresh = read(&render(&rewritten));

    let step = history.undo(&mut fresh).unwrap();
    assert_eq!(step.label, "delete b");
    let text = render(&fresh);
    // The box and both arrows are back with every unknown key, and the agent's box stays.
    for id in ["a", "b", "c", "agent", "e1", "e2", "e3"] {
        assert!(text.contains(&format!("\"id\": \"{id}\"")), "{id} missing");
    }
    for kept in [
        "keepB",
        "keepE1",
        "keepE2",
        "keepA",
        "unknownMeta",
        "keepTop",
        "200.5",
    ] {
        assert!(text.contains(kept), "{kept} was lost");
    }
    // And apart from the agent's box the file is the one it was.
    apply(&mut fresh, &DiagramEdit::RemoveNode { id: "agent".into() }).unwrap();
    assert_eq!(render(&fresh), render(&read(FILE)));

    // Redo deletes the box again.
    let mut again = read(&text);
    history.redo(&mut again).unwrap();
    assert!(again.nodes.iter().all(|node| node.id != "b"));
    assert!(again.nodes.iter().any(|node| node.id == "agent"));
}

#[test]
fn undo_is_refused_when_the_agent_removed_the_other_end_of_an_arrow() {
    let mut history = History::new();
    let mut diagram = read(FILE);
    act(
        &mut history,
        &mut diagram,
        "delete b",
        vec![DiagramEdit::RemoveNode { id: "b".into() }],
    );
    // The agent deletes `c`, the other end of arrow e2.
    let mut fresh = read(&render(&diagram));
    apply(&mut fresh, &DiagramEdit::RemoveNode { id: "c".into() }).unwrap();
    let snapshot = fresh.clone();
    let at = history.current();

    let error = history.undo(&mut fresh).unwrap_err();
    assert_eq!(
        error,
        HistoryError::Refused {
            label: "delete b".into(),
            reason: EditError::NoBox("c".into())
        }
    );
    assert!(error.to_string().contains("the diagram has no box c"));
    assert_eq!(fresh, snapshot);
    assert_eq!(history.current(), at);
    assert_eq!(history.redo_target(History::ROOT), Some(at));
    // Still refused the second time: nothing moved.
    assert_eq!(history.undo(&mut fresh).unwrap_err(), error);
}

#[test]
fn a_batch_step_is_undone_whole_or_not_at_all() {
    let mut history = History::new();
    let mut diagram = read(FILE);
    let original = render(&diagram);
    act(
        &mut history,
        &mut diagram,
        "tidy",
        vec![
            nudge("a", 4),
            DiagramEdit::AddEdge(Edge::new("e9", "a", "b")),
            DiagramEdit::RemoveNode { id: "c".into() },
        ],
    );
    // `a` is gone, so the move of `a` cannot be undone, and nothing of the batch is.
    let mut broken = diagram.clone();
    apply(&mut broken, &DiagramEdit::RemoveNode { id: "a".into() }).unwrap();
    let snapshot = broken.clone();
    // The first edit of the inverse that fails: the arrow `e3` cannot come back without `a`.
    assert_eq!(
        history.undo(&mut broken),
        Err(HistoryError::Refused {
            label: "tidy".into(),
            reason: EditError::NoBox("a".into())
        })
    );
    assert_eq!(broken, snapshot);

    history.undo(&mut diagram).unwrap();
    assert_eq!(render(&diagram), original);
}

#[test]
fn undoing_an_added_box_is_refused_when_another_tool_drew_an_arrow_to_it() {
    let mut history = History::new();
    let mut diagram = read(FILE);
    act(
        &mut history,
        &mut diagram,
        "add x",
        vec![DiagramEdit::AddNode(Node::new(
            "x",
            NodeType::Text,
            0,
            0,
            1,
            1,
        ))],
    );
    // An agent draws an arrow from `a` to the new box.
    let mut fresh = read(&render(&diagram));
    apply(
        &mut fresh,
        &DiagramEdit::AddEdge(Edge::new("outside", "a", "x")),
    )
    .unwrap();
    let snapshot = fresh.clone();
    let at = history.current();

    let error = history.undo(&mut fresh).unwrap_err();
    assert_eq!(
        error,
        HistoryError::Refused {
            label: "add x".into(),
            reason: EditError::HasOtherArrows("x".into())
        }
    );
    assert!(error.to_string().contains("add x"));
    assert_eq!(fresh, snapshot);
    assert_eq!(history.current(), at);
    assert_eq!(history.redo_target(History::ROOT), Some(at));
    assert_eq!(history.len(), 1);
}

#[test]
fn redoing_a_delete_is_refused_when_another_tool_drew_an_arrow_to_the_box() {
    let mut history = History::new();
    let mut diagram = read(FILE);
    let original = render(&diagram);
    act(
        &mut history,
        &mut diagram,
        "delete b",
        vec![DiagramEdit::RemoveNode { id: "b".into() }],
    );
    history.undo(&mut diagram).unwrap();
    assert_eq!(render(&diagram), original);
    // An agent draws an arrow to the restored box before the redo.
    apply(
        &mut diagram,
        &DiagramEdit::AddEdge(Edge::new("outside", "c", "b")),
    )
    .unwrap();
    let snapshot = diagram.clone();

    let error = history.redo(&mut diagram).unwrap_err();
    assert_eq!(
        error,
        HistoryError::Refused {
            label: "delete b".into(),
            reason: EditError::HasOtherArrows("b".into())
        }
    );
    assert_eq!(diagram, snapshot);
    assert_eq!(history.current(), History::ROOT);
    assert_eq!(history.redo_label(), Some("delete b"));

    // Without the outside arrow the redo works.
    let mut clean = read(&original);
    history.redo(&mut clean).unwrap();
    assert!(clean.nodes.iter().all(|node| node.id != "b"));
}
