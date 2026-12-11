use bongos_diagram_model::{DiagramKind, DiagramMeta};

use super::*;

fn text_node(id: &str, title: &str, x: i64, y: i64) -> Node {
    let mut node = Node::new(id, NodeType::Text, x, y, 160, 60);
    node.text = Some(title.to_string());
    node
}

fn freeform() -> Diagram {
    let mut diagram = Diagram::new_freeform("Flow", Direction::Right);
    diagram.nodes.push(text_node("a", "Parser", 0, 0));
    diagram.nodes.push(text_node("b", "Lexer", 400, 0));
    let mut edge = Edge::new("e1", "a", "b");
    edge.label = Some("reads".into());
    diagram.edges.push(edge);
    diagram
}

fn review() -> Diagram {
    let mut diagram = freeform();
    diagram.bongos = Some(DiagramMeta {
        kind: Some(DiagramKind::Review),
        ..DiagramMeta::default()
    });
    diagram
}

fn binding(symbol: &str) -> CodeBinding {
    CodeBinding {
        path: "src/lib.rs".into(),
        start_line: 3,
        end_line: 9,
        symbol: Some(symbol.into()),
        snippet: None,
        state: None,
        proposal: None,
        extra: Default::default(),
    }
}

fn candidate(title: &str) -> CandidateRef {
    CandidateRef {
        title: title.into(),
        binding: Some(binding(title)),
        label: Some("calls".into()),
    }
}

fn candidates(origin: CandidateOrigin, titles: &[&str]) -> Candidates {
    Candidates {
        origin,
        items: titles.iter().map(|title| candidate(title)).collect(),
    }
}

fn p(op: SuggestOp) -> Proposal {
    Proposal { op, why: None }
}

fn add_box(anchor: &str, title: &str, kind: Option<&str>) -> SuggestOp {
    SuggestOp::AddBox {
        anchor: anchor.into(),
        title: title.into(),
        kind: kind.map(Into::into),
        edge_label: Some("calls".into()),
        binding: None,
    }
}

fn add_edge(from: &str, to: &str, label: Option<&str>) -> SuggestOp {
    SuggestOp::AddEdge {
        from: from.into(),
        to: to.into(),
        label: label.map(Into::into),
        style: None,
    }
}

fn set_kind(id: &str, kind: &str) -> SuggestOp {
    SuggestOp::SetKind {
        id: id.into(),
        kind: kind.into(),
    }
}

fn ops(proposals: Vec<Proposal>) -> Vec<SuggestOp> {
    proposals.into_iter().map(|proposal| proposal.op).collect()
}

#[test]
fn unknown_ids_are_dropped() {
    let diagram = freeform();
    let kept = validate(
        vec![
            p(add_box("zz", "Cache", None)),
            p(add_edge("a", "zz", None)),
            p(add_edge("zz", "b", None)),
            p(set_kind("zz", "db")),
        ],
        &diagram,
        None,
    );
    assert!(kept.is_empty());
}

#[test]
fn existing_edge_either_direction_and_self_loop_are_dropped() {
    let diagram = freeform();
    let kept = validate(
        vec![
            p(add_edge("a", "b", Some("reads"))),
            p(add_edge("b", "a", Some("reads"))),
            p(add_edge("a", "a", None)),
            p(add_edge("b", "a", Some("writes"))),
        ],
        &diagram,
        None,
    );
    assert_eq!(ops(kept), vec![add_edge("b", "a", Some("writes"))]);
}

#[test]
fn invalid_kind_and_style_are_dropped() {
    let diagram = freeform();
    let mut bad_style = add_edge("a", "b", Some("writes"));
    if let SuggestOp::AddEdge { style, .. } = &mut bad_style {
        *style = Some("wobbly".into());
    }
    let kept = validate(
        vec![
            p(set_kind("a", "gizmo")),
            p(add_box("a", "Cache", Some("gizmo"))),
            p(bad_style),
            p(set_kind("a", "db")),
        ],
        &diagram,
        None,
    );
    assert_eq!(ops(kept), vec![set_kind("a", "db")]);
}

#[test]
fn set_kind_to_the_current_kind_is_dropped() {
    let mut diagram = freeform();
    diagram.nodes[0].bongos = Some(NodeMeta {
        kind: Some(Kind::Db),
        ..NodeMeta::default()
    });
    assert!(validate(vec![p(set_kind("a", "db"))], &diagram, None).is_empty());
}

#[test]
fn empty_title_is_dropped() {
    let diagram = freeform();
    let kept = validate(
        vec![p(add_box("a", "", None)), p(add_box("a", "  \n\t", None))],
        &diagram,
        None,
    );
    assert!(kept.is_empty());
}

#[test]
fn freeform_add_box_passes_trimmed_without_a_binding() {
    let diagram = freeform();
    let mut op = add_box("a", "  Cache ", Some("service"));
    if let SuggestOp::AddBox { binding, .. } = &mut op {
        *binding = Some(candidate("invented"));
    }
    let kept = validate(vec![p(op)], &diagram, None);
    assert_eq!(ops(kept), vec![add_box("a", "Cache", Some("service"))]);
}

#[test]
fn duplicate_proposals_collapse() {
    let diagram = freeform();
    let kept = validate(
        vec![
            p(add_edge("a", "b", Some("writes"))),
            p(add_edge("b", "a", Some("writes"))),
            p(add_box("a", "Cache", None)),
            p(add_box("a", "cache", Some("db"))),
            p(set_kind("b", "db")),
            p(set_kind("b", "queue")),
        ],
        &diagram,
        None,
    );
    assert_eq!(
        ops(kept),
        vec![
            add_edge("a", "b", Some("writes")),
            add_box("a", "Cache", None),
            set_kind("b", "db"),
        ]
    );
}

#[test]
fn review_add_box_not_among_candidates_is_dropped() {
    let diagram = review();
    let cands = candidates(CandidateOrigin::CallHierarchy, &["handle"]);
    let mut wrong_binding = add_box("a", "handle", None);
    if let SuggestOp::AddBox { binding, .. } = &mut wrong_binding {
        let mut other = candidate("handle");
        other.binding = Some(binding_at("src/other.rs"));
        *binding = Some(other);
    }
    let kept = validate(
        vec![
            p(add_box("a", "invented", None)),
            p(wrong_binding),
            p(add_box("a", "handle", Some("function"))),
        ],
        &diagram,
        Some(&cands),
    );
    let SuggestOp::AddBox { title, binding, .. } = &kept[0].op else {
        panic!("expected an add_box");
    };
    assert_eq!(kept.len(), 1);
    assert_eq!(title, "handle");
    assert_eq!(binding.as_ref(), Some(&candidate("handle")));

    assert!(validate(vec![p(add_box("a", "handle", None))], &diagram, None).is_empty());
}

fn binding_at(path: &str) -> CodeBinding {
    CodeBinding {
        path: path.into(),
        ..binding("handle")
    }
}

#[test]
fn model_only_review_keeps_edges_and_kinds_but_no_boxes() {
    let diagram = review();
    let cands = candidates(CandidateOrigin::ModelOnly, &["handle"]);
    let kept = validate(
        vec![
            p(add_box("a", "handle", None)),
            p(add_box("a", "Cache", None)),
            p(add_edge("b", "a", Some("writes"))),
            p(set_kind("a", "service")),
        ],
        &diagram,
        Some(&cands),
    );
    assert_eq!(
        ops(kept),
        vec![add_edge("b", "a", Some("writes")), set_kind("a", "service")]
    );
}

#[test]
fn to_edits_adds_a_box_beside_its_anchor_and_never_moves_one() {
    let mut diagram = freeform();
    diagram.nodes.push(text_node("n1", "Taken", 208, 0));
    let before = diagram.nodes.clone();
    let edits = to_edits(&add_box("a", "Cache", Some("service")), &diagram);
    assert_eq!(edits.len(), 2);
    let SuggestEdit::AddNode(node) = &edits[0] else {
        panic!("expected a new box");
    };
    assert!(before.iter().all(|old| old.id != node.id));
    assert_eq!(node.id, "n2");
    let expected = geometry::place_beside(
        rect_of(&before[0]),
        Direction::Right,
        GAP,
        &before.iter().map(rect_of).collect::<Vec<_>>(),
        Some(NEW_BOX_SIZE),
    );
    assert_eq!((node.x(), node.y()), (expected.x, expected.y));
    assert_eq!(node.title(), "Cache");
    assert_eq!(node.bongos.as_ref().unwrap().kind, Some(Kind::Service));
    let SuggestEdit::AddEdge(edge) = &edits[1] else {
        panic!("expected an arrow");
    };
    assert_eq!((edge.id.as_str(), edge.from_node.as_str()), ("e2", "a"));
    assert_eq!(edge.to_node, node.id);
    assert_eq!(edge.label.as_deref(), Some("calls"));

    for op in [
        add_box("a", "Cache", None),
        add_edge("a", "b", None),
        set_kind("a", "db"),
    ] {
        for edit in to_edits(&op, &diagram) {
            if let SuggestEdit::AddNode(node) = edit {
                assert!(before.iter().all(|old| old.id != node.id));
            }
        }
    }
    assert_eq!(diagram.nodes, before);
}

#[test]
fn to_edits_follows_the_diagram_direction() {
    let mut diagram = freeform();
    diagram.bongos.as_mut().unwrap().direction = Some(Direction::Down);
    let edits = to_edits(&add_box("a", "Cache", None), &diagram);
    let SuggestEdit::AddNode(node) = &edits[0] else {
        panic!("expected a new box");
    };
    assert_eq!((node.x(), node.y()), (0.0, 60.0 + GAP));
    assert!(node.bongos.is_none());
}

#[test]
fn to_edits_binds_a_review_box_and_sizes_it_like_its_anchor() {
    let mut diagram = review();
    diagram.nodes[0].width = 240.into();
    let mut op = add_box("a", "handle", None);
    if let SuggestOp::AddBox { binding, .. } = &mut op {
        *binding = Some(candidate("handle"));
    }
    let edits = to_edits(&op, &diagram);
    let SuggestEdit::AddNode(node) = &edits[0] else {
        panic!("expected a new box");
    };
    assert_eq!(node.width(), 240.0);
    assert_eq!(
        node.bongos.as_ref().unwrap().code.as_ref(),
        Some(&binding("handle"))
    );
}

#[test]
fn to_edits_for_edges_and_kinds() {
    let diagram = freeform();
    let mut op = add_edge("b", "a", Some("writes"));
    if let SuggestOp::AddEdge { style, .. } = &mut op {
        *style = Some("async".into());
    }
    let edits = to_edits(&op, &diagram);
    let SuggestEdit::AddEdge(edge) = &edits[0] else {
        panic!("expected an arrow");
    };
    assert_eq!(edge.id, "e2");
    assert_eq!(edge.bongos.as_ref().unwrap().style, Some(EdgeStyle::Async));
    assert_eq!(
        to_edits(&set_kind("a", "db"), &diagram),
        vec![SuggestEdit::SetKind {
            id: "a".into(),
            kind: Some(Kind::Db)
        }]
    );
    assert!(to_edits(&set_kind("zz", "db"), &diagram).is_empty());
    assert!(to_edits(&add_box("zz", "Cache", None), &diagram).is_empty());
}

#[test]
fn group_nodes_are_not_boxes() {
    let mut diagram = freeform();
    diagram
        .nodes
        .push(Node::new("g", NodeType::Group, -20, -20, 700, 120));
    let kept = validate(
        vec![
            p(add_box("g", "Cache", None)),
            p(add_edge("a", "g", None)),
            p(add_edge("g", "b", Some("holds"))),
            p(set_kind("g", "db")),
            p(add_box("a", "Cache", None)),
        ],
        &diagram,
        None,
    );
    assert_eq!(ops(kept), vec![add_box("a", "Cache", None)]);
    assert!(to_edits(&add_box("g", "Cache", None), &diagram).is_empty());
    assert!(to_edits(&add_edge("a", "g", None), &diagram).is_empty());
    assert!(to_edits(&set_kind("g", "db"), &diagram).is_empty());
}

#[test]
fn candidates_already_on_the_canvas_are_removed() {
    let mut diagram = review();
    // `a` is titled "Parser" and bound to `charge`.
    diagram.nodes[0].bongos = Some(NodeMeta {
        code: Some(binding("charge")),
        ..NodeMeta::default()
    });
    let found = candidates(
        CandidateOrigin::CallHierarchy,
        &["charge", "Lexer", "invoice"],
    );
    let left = remove_on_canvas(found, &diagram);
    assert_eq!(left.origin, CandidateOrigin::CallHierarchy);
    assert_eq!(left.items, vec![candidate("invoice")]);

    let all_on_canvas = candidates(CandidateOrigin::References, &["charge", "Lexer"]);
    let left = remove_on_canvas(all_on_canvas, &diagram);
    assert!(left.items.is_empty());
    assert_eq!(left.origin, CandidateOrigin::ModelOnly);
}

#[test]
fn one_candidate_makes_a_bound_box_with_no_model() {
    let diagram = review();
    let one = candidates(CandidateOrigin::CallHierarchy, &["invoice"]);
    let proposal = single_candidate(&one, "a").unwrap();
    assert_eq!(
        proposal.op,
        SuggestOp::AddBox {
            anchor: "a".into(),
            title: "invoice".into(),
            kind: None,
            edge_label: Some("calls".into()),
            binding: Some(candidate("invoice")),
        }
    );
    // It passes validation as a model's pick would.
    assert_eq!(
        validate(vec![proposal.clone()], &diagram, Some(&one)),
        vec![proposal]
    );

    let mut unlabeled = one.clone();
    unlabeled.items[0].label = None;
    let proposal = single_candidate(&unlabeled, "a").unwrap();
    assert!(matches!(
        proposal.op,
        SuggestOp::AddBox { edge_label: Some(label), .. } if label == SINGLE_CANDIDATE_LABEL
    ));

    let two = candidates(CandidateOrigin::CallHierarchy, &["invoice", "ledger"]);
    assert_eq!(single_candidate(&two, "a"), None);
    let model_only = Candidates {
        origin: CandidateOrigin::ModelOnly,
        items: vec![candidate("invoice")],
    };
    assert_eq!(single_candidate(&model_only, "a"), None);
}
