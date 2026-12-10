//! Every edit and its inverse: applying an edit and then its inverse gives back the same file byte
//! for byte, whatever unknown keys, fractions, nulls and empty `bongos` objects the file holds.

use bongos_diagram_model::{
    CodeBinding, Diagram, DiagramKind, Direction, Edge, EdgeStyle, Kind, Node, NodeRole, Published,
    parse, render,
};

use super::{DiagramEdit, EditError, apply, apply_all, guard_all, invert, invert_all};

/// A diagram with unknown keys at every level, a fraction, a `null` known key, an empty `bongos`
/// object, a box with no `bongos` object and arrows with and without one.
const RICH: &str = r##"{
  "zeta": {"b": 1, "a": [1, 2]},
  "bongos": {"version": 1, "title": "Flow", "future": "x", "direction": "right"},
  "nodes": [
    {"id": "a", "type": "text", "x": 1.5, "y": -3, "width": 100.25, "height": 40, "text": "# A",
     "future": [1, {"k": null}],
     "bongos": {"kind": "class", "note": "notes/a.md", "pinned": null, "mystery": {"z": 1},
       "code": {"path": "a.rs", "startLine": 1, "endLine": 9, "snippet": ["x"], "state": "ok", "zz": 1},
       "parent": "g", "boundBy": "agent"}},
    {"id": "b", "type": "text", "x": 200, "y": 0, "width": 100, "height": 40, "color": "1",
     "unknownB": "u"},
    {"id": "c", "type": "text", "x": 0, "y": 80, "width": 100, "height": 40, "bongos": {}},
    {"id": "d", "type": "file", "file": "d.rs", "x": 0, "y": 160, "width": 100, "height": 40,
     "bongos": null},
    {"id": "g", "type": "group", "label": "Group", "x": -50, "y": -50, "width": 500, "height": 400,
     "bongos": {"collapsed": false, "note": "notes/a.md"}}
  ],
  "edges": [
    {"id": "e1", "fromNode": "a", "fromSide": "right", "fromEnd": "none", "toNode": "b",
     "toSide": "left", "toEnd": "arrow", "label": "calls", "extraEdge": 7,
     "bongos": {"style": "call", "edgeUnknown": true}},
    {"id": "e2", "fromNode": "b", "toNode": "a", "bongos": {}},
    {"id": "e3", "fromNode": "a", "toNode": "c", "toEnd": null},
    {"id": "e4", "fromNode": "c", "toNode": "c", "label": "loop"}
  ]
}"##;

/// The same without any `bongos` object at the top and with a null one.
const PLAIN: &str = r#"{
  "nodes": [
    {"id": "a", "type": "text", "x": 0, "y": 0, "width": 10, "height": 10, "mine": 1},
    {"id": "b", "type": "text", "x": 5.0, "y": 7, "width": 10, "height": 10}
  ],
  "edges": [{"id": "e1", "fromNode": "a", "toNode": "b", "weird": [true]}],
  "other": "kept"
}"#;

const NULL_META: &str = r#"{
  "nodes": [{"id": "a", "type": "text", "x": 0, "y": 0, "width": 10, "height": 10}],
  "edges": [],
  "bongos": null
}"#;

fn read(text: &str) -> Diagram {
    parse("test", text).unwrap()
}

fn code() -> CodeBinding {
    CodeBinding {
        path: "z.rs".into(),
        start_line: 3,
        end_line: 4,
        symbol: Some("z".into()),
        snippet: None,
        state: None,
        proposal: None,
        extra: Default::default(),
    }
}

fn id(text: &str) -> String {
    text.to_string()
}

/// Edits aimed at every kind of target of the fixtures; some do not apply to some fixtures.
fn edits() -> Vec<DiagramEdit> {
    let mut edits = Vec::new();
    for target in ["a", "b", "c", "d", "g"] {
        let t = || id(target);
        edits.extend([
            DiagramEdit::Nudge {
                id: t(),
                dx: 7,
                dy: -2,
            },
            DiagramEdit::Nudge {
                id: t(),
                dx: i64::MAX,
                dy: i64::MIN,
            },
            DiagramEdit::MoveTo {
                id: t(),
                x: 11,
                y: 12,
            },
            DiagramEdit::Place {
                id: t(),
                x: 1,
                y: 2,
                width: 3,
                height: 4,
            },
            DiagramEdit::SetCollapsed {
                id: t(),
                collapsed: true,
            },
            DiagramEdit::SetCollapsed {
                id: t(),
                collapsed: false,
            },
            DiagramEdit::SetPinned {
                id: t(),
                pinned: true,
            },
            DiagramEdit::SetPinned {
                id: t(),
                pinned: false,
            },
            DiagramEdit::ClearPinned { id: t() },
            DiagramEdit::ClearCollapsed { id: t() },
            DiagramEdit::SetNote {
                id: t(),
                note: Some("new.md".into()),
            },
            DiagramEdit::SetNote {
                id: t(),
                note: None,
            },
            DiagramEdit::Rebind {
                id: t(),
                code: Some(code()),
            },
            DiagramEdit::Rebind {
                id: t(),
                code: None,
            },
            DiagramEdit::SetText {
                id: t(),
                text: Some("hello".into()),
            },
            DiagramEdit::SetText {
                id: t(),
                text: None,
            },
            DiagramEdit::SetLabel {
                id: t(),
                label: Some("lab".into()),
            },
            DiagramEdit::SetLabel {
                id: t(),
                label: None,
            },
            DiagramEdit::SetKind {
                id: t(),
                kind: Some(Kind::Db),
            },
            DiagramEdit::SetKind {
                id: t(),
                kind: None,
            },
            DiagramEdit::SetRole {
                id: t(),
                role: Some(NodeRole::Sticky),
            },
            DiagramEdit::SetRole {
                id: t(),
                role: None,
            },
            DiagramEdit::SetParent {
                id: t(),
                parent: Some("g".into()),
            },
            DiagramEdit::SetParent {
                id: t(),
                parent: None,
            },
            DiagramEdit::SetBoundBy {
                id: t(),
                bound_by: Some("agent".into()),
            },
            DiagramEdit::SetBoundBy {
                id: t(),
                bound_by: None,
            },
            DiagramEdit::RemoveNode { id: t() },
        ]);
    }
    for target in ["e1", "e2", "e3", "e4"] {
        let t = || id(target);
        edits.extend([
            DiagramEdit::SetLabel {
                id: t(),
                label: Some("lab".into()),
            },
            DiagramEdit::SetLabel {
                id: t(),
                label: None,
            },
            DiagramEdit::SetEdgeStyle {
                id: t(),
                style: Some(EdgeStyle::Async),
            },
            DiagramEdit::SetEdgeStyle {
                id: t(),
                style: None,
            },
            DiagramEdit::ReverseEdge { id: t() },
            DiagramEdit::SetEdgeEnds {
                id: t(),
                from: Some("arrow".into()),
                to: None,
            },
            DiagramEdit::SetEdgeEnds {
                id: t(),
                from: None,
                to: Some("none".into()),
            },
            DiagramEdit::RemoveEdge { id: t() },
        ]);
    }
    edits.extend([
        DiagramEdit::SetDirection {
            direction: Some(Direction::Down),
        },
        DiagramEdit::SetDirection { direction: None },
        DiagramEdit::SetTitle {
            title: Some("New".into()),
        },
        DiagramEdit::SetTitle { title: None },
        DiagramEdit::SetDiagramKind {
            kind: Some(DiagramKind::Freeform),
        },
        DiagramEdit::SetDiagramKind { kind: None },
        DiagramEdit::SetPublished(Some(Published {
            url: Some("https://claude.ai/public/artifacts/x".into()),
            at: Some("2026-01-02T03:04:05Z".into()),
            task: Some("t1".into()),
            slug: Some("flow".into()),
            ..Published::default()
        })),
        DiagramEdit::SetPublished(None),
        DiagramEdit::RenameNote {
            old: "notes/a.md".into(),
            new: "notes/b.md".into(),
        },
        DiagramEdit::RenameNote {
            old: "notes/a.md".into(),
            new: "new.md".into(),
        },
        DiagramEdit::RenameNote {
            old: "nothing.md".into(),
            new: "x.md".into(),
        },
        DiagramEdit::AddNode(Node::new(
            "n",
            bongos_diagram_model::NodeType::Text,
            1,
            2,
            3,
            4,
        )),
        DiagramEdit::AddNode(Node::new(
            "a",
            bongos_diagram_model::NodeType::Text,
            1,
            2,
            3,
            4,
        )),
        DiagramEdit::AddEdge(Edge::new("e9", "a", "b")),
        DiagramEdit::AddEdge(Edge::new("e1", "a", "b")),
    ]);
    edits
}

/// Applies `edit` to a copy of `before`, then its inverse; returns whether the edit applied.
/// Panics when the file is not given back byte for byte.
fn round_trip(before: &Diagram, edit: &DiagramEdit) -> bool {
    let original = render(before);
    let inverse = invert(edit, before);
    let mut diagram = before.clone();
    if apply(&mut diagram, edit).is_err() {
        assert_eq!(
            inverse,
            Vec::new(),
            "an edit that does not apply has no inverse: {edit:?}"
        );
        return false;
    }
    apply_all(&mut diagram, &inverse)
        .unwrap_or_else(|error| panic!("the inverse of {edit:?} was refused: {error}"));
    assert_eq!(
        render(&diagram),
        original,
        "the inverse of {edit:?} did not give the file back"
    );
    true
}

#[test]
fn every_edit_is_undone_byte_for_byte() {
    let mut applied = 0;
    for text in [RICH, PLAIN, NULL_META] {
        let before = read(text);
        for edit in edits() {
            if round_trip(&before, &edit) {
                applied += 1;
            }
        }
    }
    assert!(applied > 150, "only {applied} edits applied");
}

#[test]
fn every_edit_is_undone_after_another_edit() {
    // The second edit works on what the first made: a meta object that did not exist yet.
    let before = read(PLAIN);
    let mut applied = 0;
    for first in [
        DiagramEdit::SetPinned {
            id: id("a"),
            pinned: true,
        },
        DiagramEdit::SetTitle {
            title: Some("T".into()),
        },
        DiagramEdit::SetEdgeStyle {
            id: id("e1"),
            style: Some(EdgeStyle::Data),
        },
    ] {
        let mut mid = before.clone();
        apply(&mut mid, &first).unwrap();
        for edit in edits() {
            if round_trip(&mid, &edit) {
                applied += 1;
            }
        }
    }
    assert!(applied > 150, "only {applied} edits applied");
}

#[test]
fn a_batch_is_undone_in_reverse() {
    let before = read(RICH);
    let batch = vec![
        DiagramEdit::SetPinned {
            id: id("a"),
            pinned: true,
        },
        DiagramEdit::Nudge {
            id: id("a"),
            dx: 5,
            dy: 5,
        },
        DiagramEdit::AddNode(Node::new(
            "n",
            bongos_diagram_model::NodeType::Text,
            0,
            0,
            1,
            1,
        )),
        DiagramEdit::AddEdge(Edge::new("e9", "n", "a")),
        DiagramEdit::RemoveNode { id: id("a") },
        DiagramEdit::SetTitle { title: None },
    ];
    let inverse = invert_all(&batch, &before).unwrap();
    let mut diagram = before.clone();
    apply_all(&mut diagram, &batch).unwrap();
    assert_ne!(render(&diagram), render(&before));
    apply_all(&mut diagram, &inverse).unwrap();
    assert_eq!(render(&diagram), render(&before));

    let missing = vec![DiagramEdit::RemoveNode { id: id("zz") }];
    assert_eq!(
        invert_all(&missing, &before),
        Err(EditError::NoBox("zz".into()))
    );
}

#[test]
fn deleting_a_box_with_two_arrows_restores_all_of_it() {
    let before = read(RICH);
    let original = render(&before);
    let edit = DiagramEdit::RemoveNode { id: id("b") };
    let inverse = invert(&edit, &before);
    // The box, then the two arrows that touched it, in their order.
    assert_eq!(inverse.len(), 3);
    assert!(matches!(&inverse[0], DiagramEdit::Restore(node) if node.id == "b"));
    assert!(matches!(&inverse[1], DiagramEdit::RestoreEdge(edge) if edge.id == "e1"));
    assert!(matches!(&inverse[2], DiagramEdit::RestoreEdge(edge) if edge.id == "e2"));

    let mut diagram = before;
    apply(&mut diagram, &edit).unwrap();
    assert!(diagram.nodes.iter().all(|node| node.id != "b"));
    assert!(
        diagram
            .edges
            .iter()
            .all(|edge| edge.id != "e1" && edge.id != "e2")
    );
    apply_all(&mut diagram, &inverse).unwrap();

    let text = render(&diagram);
    assert_eq!(text, original);
    for kept in [
        "unknownB",
        "extraEdge",
        "edgeUnknown",
        "\"color\": \"1\"",
        "calls",
    ] {
        assert!(text.contains(kept), "{kept} was lost");
    }
}

#[test]
fn a_removed_arrow_comes_back_with_its_unknown_keys() {
    let before = read(RICH);
    let edit = DiagramEdit::RemoveEdge { id: id("e1") };
    let mut diagram = before.clone();
    apply(&mut diagram, &edit).unwrap();
    apply_all(&mut diagram, &invert(&edit, &before)).unwrap();
    assert_eq!(render(&diagram), render(&before));
    assert!(render(&diagram).contains("extraEdge"));
}

#[test]
fn an_inverse_whose_target_vanished_is_refused_and_changes_nothing() {
    let before = read(RICH);
    let edit = DiagramEdit::RemoveNode { id: id("b") };
    let inverse = invert(&edit, &before);

    // The other end of an arrow is gone: the arrow cannot come back.
    let mut gone = before.clone();
    apply(&mut gone, &edit).unwrap();
    apply(&mut gone, &DiagramEdit::RemoveNode { id: id("a") }).unwrap();
    let snapshot = gone.clone();
    assert_eq!(
        apply_all(&mut gone, &inverse),
        Err(EditError::NoBox("a".into()))
    );
    assert_eq!(gone, snapshot);

    // The box is back already.
    let mut taken = before.clone();
    assert_eq!(
        apply_all(&mut taken, &inverse),
        Err(EditError::Taken("b".into()))
    );
    assert_eq!(taken, before);

    // A field edit of a box that is gone.
    let pin = DiagramEdit::SetPinned {
        id: id("b"),
        pinned: true,
    };
    let undo_pin = invert(&pin, &before);
    let mut without = before;
    apply(&mut without, &edit).unwrap();
    let snapshot = without.clone();
    assert_eq!(
        apply_all(&mut without, &undo_pin),
        Err(EditError::NoBox("b".into()))
    );
    assert_eq!(without, snapshot);
}

#[test]
fn an_edit_whose_target_is_missing_has_no_inverse() {
    let before = read(RICH);
    for edit in [
        DiagramEdit::Nudge {
            id: id("zz"),
            dx: 1,
            dy: 1,
        },
        DiagramEdit::SetLabel {
            id: id("zz"),
            label: None,
        },
        DiagramEdit::ReverseEdge { id: id("zz") },
        DiagramEdit::SetEdgeStyle {
            id: id("zz"),
            style: None,
        },
        DiagramEdit::RemoveNode { id: id("zz") },
        DiagramEdit::RemoveEdge { id: id("zz") },
        DiagramEdit::SetPinned {
            id: id("zz"),
            pinned: true,
        },
    ] {
        assert_eq!(invert(&edit, &before), Vec::new(), "{edit:?}");
    }
    let mut diagram = before;
    assert_eq!(
        apply(
            &mut diagram,
            &DiagramEdit::SetLabel {
                id: id("zz"),
                label: None
            }
        ),
        Err(EditError::NoItem("zz".into()))
    );
    assert_eq!(
        EditError::NoItem("zz".into()).to_string(),
        "the diagram has no box or arrow zz"
    );
}

#[test]
fn a_null_and_a_fraction_survive() {
    let before = read(RICH);
    let original = render(&before);
    assert!(original.contains("\"pinned\": null"));
    assert!(original.contains("1.5"));
    let mut diagram = before.clone();
    let pin = DiagramEdit::SetPinned {
        id: id("a"),
        pinned: true,
    };
    apply(&mut diagram, &pin).unwrap();
    assert!(render(&diagram).contains("\"pinned\": true"));
    apply_all(&mut diagram, &invert(&pin, &before)).unwrap();
    assert_eq!(render(&diagram), original);
    assert!(render(&diagram).contains("\"pinned\": null"));
}

#[test]
fn a_meta_object_made_by_an_edit_goes_away_and_an_empty_one_stays() {
    let before = read(RICH);
    // `b` had no bongos object; `c` had an empty one.
    for (target, has) in [("b", false), ("c", true)] {
        let edit = DiagramEdit::SetNote {
            id: id(target),
            note: Some("n.md".into()),
        };
        let mut diagram = before.clone();
        apply(&mut diagram, &edit).unwrap();
        apply_all(&mut diagram, &invert(&edit, &before)).unwrap();
        let node = diagram.nodes.iter().find(|node| node.id == target).unwrap();
        assert_eq!(node.bongos.is_some(), has, "{target}");
    }
    let plain = read(PLAIN);
    let edit = DiagramEdit::SetTitle {
        title: Some("T".into()),
    };
    let mut diagram = plain.clone();
    apply(&mut diagram, &edit).unwrap();
    assert!(diagram.bongos.is_some());
    apply_all(&mut diagram, &invert(&edit, &plain)).unwrap();
    assert!(diagram.bongos.is_none());
}

#[test]
fn an_inverse_keeps_what_another_tool_added_meanwhile() {
    // The meta object holds something else by the time of the undo: it is not dropped.
    let before = read(PLAIN);
    let edit = DiagramEdit::SetPinned {
        id: id("a"),
        pinned: true,
    };
    let inverse = invert(&edit, &before);
    let mut diagram = before;
    apply(&mut diagram, &edit).unwrap();
    apply(
        &mut diagram,
        &DiagramEdit::SetNote {
            id: id("a"),
            note: Some("agent.md".into()),
        },
    )
    .unwrap();
    apply_all(&mut diagram, &inverse).unwrap();
    let node = diagram.nodes.iter().find(|node| node.id == "a").unwrap();
    let meta = node.bongos.as_ref().unwrap();
    assert_eq!(meta.note.as_deref(), Some("agent.md"));
    assert_eq!(meta.pinned, None);
}

#[test]
fn reversing_an_arrow_swaps_both_ends() {
    let mut diagram = read(RICH);
    apply(&mut diagram, &DiagramEdit::ReverseEdge { id: id("e1") }).unwrap();
    let edge = diagram.edges.iter().find(|edge| edge.id == "e1").unwrap();
    assert_eq!((edge.from_node.as_str(), edge.to_node.as_str()), ("b", "a"));
    assert_eq!(edge.from_side.as_deref(), Some("left"));
    assert_eq!(edge.to_side.as_deref(), Some("right"));
    assert_eq!(edge.from_end.as_deref(), Some("arrow"));
    assert_eq!(edge.to_end.as_deref(), Some("none"));
}

#[test]
fn a_rename_is_undone_box_by_box_so_a_later_note_is_not_taken() {
    let before = read(RICH);
    let rename = DiagramEdit::RenameNote {
        old: "notes/a.md".into(),
        new: "new.md".into(),
    };
    let inverse = invert(&rename, &before);
    // `a` and `g` had `notes/a.md`.
    assert_eq!(
        inverse,
        vec![
            DiagramEdit::SetNote {
                id: id("a"),
                note: Some("notes/a.md".into())
            },
            DiagramEdit::SetNote {
                id: id("g"),
                note: Some("notes/a.md".into())
            },
        ]
    );
    assert!(round_trip(&before, &rename));

    // Another tool gave `new.md` to `b` after the rename: undoing leaves it there.
    let mut diagram = before.clone();
    apply(&mut diagram, &rename).unwrap();
    let other = DiagramEdit::SetNote {
        id: id("b"),
        note: Some("new.md".into()),
    };
    apply(&mut diagram, &other).unwrap();
    apply_all(&mut diagram, &inverse).unwrap();
    let note_of = |name: &str| {
        let node = diagram.nodes.iter().find(|node| node.id == name).unwrap();
        node.bongos.as_ref().and_then(|meta| meta.note.clone())
    };
    assert_eq!(note_of("a").as_deref(), Some("notes/a.md"));
    assert_eq!(note_of("b").as_deref(), Some("new.md"));

    // A box that already had `new.md` keeps it too.
    let mut shared = before;
    apply(&mut shared, &other).unwrap();
    assert!(round_trip(&shared, &rename));
}

/// A diagram whose box `x` has no arrow, and the box `y` it could be drawn to.
fn two_boxes() -> Diagram {
    read(PLAIN)
}

#[test]
fn undoing_an_added_box_refuses_when_another_tool_drew_an_arrow_to_it() {
    let before = two_boxes();
    let add = DiagramEdit::AddNode(Node::new(
        "x",
        bongos_diagram_model::NodeType::Text,
        0,
        0,
        1,
        1,
    ));
    let inverse = invert(&add, &before);
    let mut diagram = before.clone();
    apply(&mut diagram, &add).unwrap();

    // Nothing else touched the box: the undo works and gives the file back.
    let mut bare = diagram.clone();
    apply_all(&mut bare, &inverse).unwrap();
    assert_eq!(render(&bare), render(&before));

    apply(
        &mut diagram,
        &DiagramEdit::AddEdge(Edge::new("outside", "a", "x")),
    )
    .unwrap();
    let snapshot = diagram.clone();
    assert_eq!(
        apply_all(&mut diagram, &inverse),
        Err(EditError::HasOtherArrows("x".into()))
    );
    assert_eq!(diagram, snapshot);
    assert!(diagram.edges.iter().any(|edge| edge.id == "outside"));
    assert_eq!(
        EditError::HasOtherArrows("x".into()).to_string(),
        "the box x has arrows that were added since; delete them first"
    );
}

#[test]
fn a_step_that_added_a_box_and_its_arrow_is_still_undone() {
    let before = two_boxes();
    let batch = vec![
        DiagramEdit::AddNode(Node::new(
            "x",
            bongos_diagram_model::NodeType::Text,
            0,
            0,
            1,
            1,
        )),
        DiagramEdit::AddEdge(Edge::new("own", "a", "x")),
    ];
    let inverse = invert_all(&batch, &before).unwrap();
    let mut diagram = before.clone();
    apply_all(&mut diagram, &batch).unwrap();
    apply_all(&mut diagram, &inverse).unwrap();
    assert_eq!(render(&diagram), render(&before));
}

#[test]
fn redoing_a_delete_refuses_when_an_arrow_was_drawn_to_the_box_meanwhile() {
    let before = read(RICH);
    let delete = vec![DiagramEdit::RemoveNode { id: id("b") }];
    let forward = guard_all(&delete, &before).unwrap();
    assert_eq!(
        forward,
        vec![DiagramEdit::RemoveNodeChecked {
            id: id("b"),
            arrows: vec![id("e1"), id("e2")]
        }]
    );
    let inverse = invert_all(&delete, &before).unwrap();

    let mut diagram = before.clone();
    apply_all(&mut diagram, &forward).unwrap();
    apply_all(&mut diagram, &inverse).unwrap();
    assert_eq!(render(&diagram), render(&before));
    // Redo with nothing new: the same file as the plain delete.
    let mut plain = before;
    apply_all(&mut plain, &delete).unwrap();
    apply_all(&mut diagram, &forward).unwrap();
    assert_eq!(render(&diagram), render(&plain));
    apply_all(&mut diagram, &inverse).unwrap();

    // Another tool draws an arrow to the restored box, then the delete is redone.
    apply(
        &mut diagram,
        &DiagramEdit::AddEdge(Edge::new("outside", "d", "b")),
    )
    .unwrap();
    let snapshot = diagram.clone();
    assert_eq!(
        apply_all(&mut diagram, &forward),
        Err(EditError::HasOtherArrows("b".into()))
    );
    assert_eq!(diagram, snapshot);
    // The plain delete keeps its meaning: the box and every arrow go.
    apply_all(&mut diagram, &delete).unwrap();
    assert!(diagram.edges.iter().all(|edge| edge.id != "outside"));
}

#[test]
fn a_checked_removal_of_a_missing_box_is_refused() {
    let mut diagram = read(PLAIN);
    assert_eq!(
        apply(
            &mut diagram,
            &DiagramEdit::RemoveNodeChecked {
                id: id("zz"),
                arrows: Vec::new()
            }
        ),
        Err(EditError::NoBox("zz".into()))
    );
}

#[test]
fn fractions_come_back_as_written() {
    let before = read(RICH);
    let edit = DiagramEdit::Place {
        id: id("a"),
        x: 0,
        y: 0,
        width: 1,
        height: 1,
    };
    let mut diagram = before.clone();
    apply(&mut diagram, &edit).unwrap();
    assert!(!render(&diagram).contains("100.25"));
    apply_all(&mut diagram, &invert(&edit, &before)).unwrap();
    assert!(render(&diagram).contains("100.25"));
    assert!(render(&diagram).contains("1.5"));
}
