//! The freeform paint plan: the shapes of the freeform kinds and roles, edge labels, routed edges,
//! boxes moved in place, collapsed groups, the overlay, and review diagrams painting as before. No
//! window: the plan is asserted, and work is counted, never timed.

use std::collections::HashSet;

use bongos_diagram_model::geometry::{Axis, Guide, Handle};
use bongos_diagram_model::layout::{Point, Rect};
use bongos_diagram_model::{Diagram, DiagramMeta, Edge, Kind, Node, NodeMeta, NodeRole, NodeType};
use gpui::{Pixels, px, size};

use super::{
    CanvasScene, Decorations, DrawCommand, FreeformOverlay, PaintPlan, Shape, ViewportTransform,
    plan, plan_freeform, route_middle,
};
use crate::grid_index::segment_bounds;

fn big_viewport() -> gpui::Size<Pixels> {
    size(px(20000.0), px(20000.0))
}

fn boxed(id: &str, x: i64, y: i64, meta: NodeMeta) -> Node {
    let mut node = Node::new(id, NodeType::Text, x, y, 160, 60);
    node.text = Some(format!("# Box {id}"));
    node.bongos = Some(meta);
    node
}

fn of_kind(kind: Kind) -> NodeMeta {
    NodeMeta {
        kind: Some(kind),
        ..NodeMeta::default()
    }
}

fn of_role(role: NodeRole) -> NodeMeta {
    NodeMeta {
        role: Some(role),
        ..NodeMeta::default()
    }
}

fn diagram(nodes: Vec<Node>, edges: Vec<Edge>) -> Diagram {
    Diagram {
        bongos: Some(DiagramMeta::default()),
        nodes,
        edges,
        ..Diagram::default()
    }
}

fn plan_of(scene: &CanvasScene) -> PaintPlan {
    plan(
        scene,
        &ViewportTransform::default(),
        big_viewport(),
        &Decorations::new(),
    )
}

#[test]
fn each_new_kind_paints_a_distinct_shape() {
    let diagram = diagram(
        vec![
            boxed("service", 0, 0, of_kind(Kind::Service)),
            boxed("db", 220, 0, of_kind(Kind::Db)),
            boxed("label", 440, 0, of_role(NodeRole::Label)),
            boxed("sticky", 660, 0, of_role(NodeRole::Sticky)),
            boxed("plain", 880, 0, NodeMeta::default()),
        ],
        Vec::new(),
    );
    let scene = CanvasScene::freeform(&diagram);
    let plan = plan_of(&scene);
    let mut looks = HashSet::new();
    let mut shapes = Vec::new();
    let mut icons = Vec::new();
    for command in &plan.commands {
        match command {
            DrawCommand::Box {
                shape,
                corner_radius,
                header,
                dashed_border,
                end_caps,
                filled,
                bordered,
                card,
                strip,
                cylinder,
                ..
            } => {
                shapes.push(*shape);
                looks.insert(format!(
                    "{corner_radius:?} {} {dashed_border} {} {filled} {bordered} {card} {} {}",
                    header.is_some(),
                    end_caps.is_some(),
                    strip.is_some(),
                    cylinder.is_some()
                ));
            }
            DrawCommand::Icon { icon, .. } => icons.push(*icon),
            _ => {}
        }
    }
    assert_eq!(
        shapes,
        [
            Shape::Service,
            Shape::Db,
            Shape::Label,
            Shape::Sticky,
            Shape::Plain
        ]
    );
    assert_eq!(looks.len(), 5, "{looks:?}");
    assert_eq!(icons.len(), 2, "a service and a database have icons");
    assert_ne!(icons[0], icons[1]);

    // A review diagram has no roles.
    assert_eq!(
        Shape::of(&boxed("l", 0, 0, of_role(NodeRole::Label))),
        Shape::Plain
    );
}

#[test]
fn review_diagrams_paint_service_and_db_as_plain_boxes() {
    let kinds = diagram(
        vec![
            boxed("service", 0, 0, of_kind(Kind::Service)),
            boxed("db", 220, 0, of_kind(Kind::Db)),
        ],
        Vec::new(),
    );
    let plain = diagram(
        vec![
            boxed("service", 0, 0, NodeMeta::default()),
            boxed("db", 220, 0, NodeMeta::default()),
        ],
        Vec::new(),
    );
    let review = CanvasScene::new(&kinds);
    assert!(review.boxes.iter().all(|b| b.shape == Shape::Plain));
    assert_eq!(
        plan_of(&review).commands,
        plan_of(&CanvasScene::new(&plain)).commands
    );
    let freeform = CanvasScene::freeform(&kinds);
    assert_eq!(
        freeform.boxes.iter().map(|b| b.shape).collect::<Vec<_>>(),
        [Shape::Service, Shape::Db]
    );
    assert_ne!(
        plan_of(&freeform).commands,
        plan_of(&CanvasScene::freeform(&plain)).commands
    );
}

#[test]
fn a_label_paints_no_border() {
    let diagram = diagram(
        vec![
            boxed("label", 0, 0, of_role(NodeRole::Label)),
            boxed("box", 220, 0, NodeMeta::default()),
        ],
        Vec::new(),
    );
    let plan = plan_of(&CanvasScene::freeform(&diagram));
    let borders: Vec<(Shape, bool, bool)> = plan
        .commands
        .iter()
        .filter_map(|command| match command {
            DrawCommand::Box {
                shape,
                bordered,
                filled,
                ..
            } => Some((*shape, *bordered, *filled)),
            _ => None,
        })
        .collect();
    assert_eq!(
        borders,
        [(Shape::Label, false, false), (Shape::Plain, true, true)]
    );
    assert!(
        plan.commands
            .iter()
            .any(|c| matches!(c, DrawCommand::Title { id, .. } if id.as_ref() == "label")),
        "the text of a label still paints"
    );
}

fn labeled(from: &str, to: &str, label: &str) -> Edge {
    let mut edge = Edge::new(format!("{from}-{to}"), from, to);
    edge.label = Some(label.to_string());
    edge
}

#[test]
fn an_arrow_label_paints_at_the_middle_of_its_route() {
    let diagram = diagram(
        vec![
            boxed("a", 0, 0, NodeMeta::default()),
            boxed("b", 400, 0, NodeMeta::default()),
            boxed("c", 0, 300, NodeMeta::default()),
            boxed("d", 400, 400, NodeMeta::default()),
        ],
        vec![labeled("a", "b", "reads"), labeled("c", "d", "writes")],
    );
    let scene = CanvasScene::freeform(&diagram);
    for transform in [
        ViewportTransform::default(),
        ViewportTransform::new(Point::new(-40.0, 25.0), 1.5),
    ] {
        let plan = plan(&scene, &transform, big_viewport(), &Decorations::new());
        let labels: Vec<_> = plan
            .commands
            .iter()
            .filter_map(|command| match command {
                DrawCommand::EdgeLabel {
                    id, text, center, ..
                } => Some((id.to_string(), text.to_string(), *center)),
                _ => None,
            })
            .collect();
        assert_eq!(labels.len(), 2);
        for (id, text, center) in labels {
            let edge = scene.edges.iter().find(|e| e.id.as_ref() == id).unwrap();
            assert_eq!(text, if id == "a-b" { "reads" } else { "writes" });
            assert_eq!(center, transform.to_screen(route_middle(&edge.points)));
        }
    }
    // The straight arrow's middle is halfway between its two boxes.
    let straight = scene.edges.iter().find(|e| e.id.as_ref() == "a-b").unwrap();
    assert_eq!(route_middle(&straight.points), Point::new(280.0, 30.0));

    // Too small to read: no label, as no title.
    let far = ViewportTransform::new(Point::new(0.0, 0.0), 0.25);
    let plan = plan(&scene, &far, big_viewport(), &Decorations::new());
    assert!(
        !plan
            .commands
            .iter()
            .any(|c| matches!(c, DrawCommand::EdgeLabel { .. }))
    );
}

/// Whether the segment from `a` to `b` runs through the inside of `rect`.
fn crosses(a: Point, b: Point, rect: &Rect) -> bool {
    let s = segment_bounds(a, b);
    s.x < rect.right() && s.right() > rect.x && s.y < rect.bottom() && s.bottom() > rect.y
}

#[test]
fn an_arrow_never_crosses_its_own_boxes() {
    // The boxes face each other, are stacked, and sit diagonally, each with a box in the way.
    let placements = [
        ((0, 0), (400, 0), (200, 0)),
        ((0, 0), (0, 300), (0, 150)),
        ((0, 0), (400, 300), (200, 150)),
        ((400, 300), (0, 0), (200, 150)),
        ((300, 0), (0, 0), (150, 0)),
    ];
    for (n, (a, b, c)) in placements.into_iter().enumerate() {
        let diagram = diagram(
            vec![
                boxed("a", a.0, a.1, NodeMeta::default()),
                boxed("b", b.0, b.1, NodeMeta::default()),
                boxed("c", c.0, c.1, NodeMeta::default()),
            ],
            vec![Edge::new("e", "a", "b")],
        );
        let scene = CanvasScene::freeform(&diagram);
        let rect_of = |id: &str| {
            scene
                .boxes
                .iter()
                .find(|b| b.id.as_ref() == id)
                .unwrap()
                .rect
        };
        let points = &scene.edges[0].points;
        assert!(points.len() >= 2);
        for pair in points.windows(2) {
            for id in ["a", "b"] {
                assert!(
                    !crosses(pair[0], pair[1], &rect_of(id)),
                    "placement {n}: {points:?} crosses {id}"
                );
            }
        }
    }
}

/// 300 boxes in 15 rows of 20, each box joined to the next of its row: 285 arrows.
fn lattice() -> Diagram {
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    for row in 0..15 {
        for column in 0..20 {
            nodes.push(boxed(
                &format!("n{row}-{column}"),
                column * 600,
                row * 400,
                NodeMeta::default(),
            ));
            if column > 0 {
                edges.push(Edge::new(
                    format!("e{row}-{column}"),
                    format!("n{row}-{}", column - 1),
                    format!("n{row}-{column}"),
                ));
            }
        }
    }
    diagram(nodes, edges)
}

#[test]
fn moving_one_box_of_300_reroutes_only_its_edges_and_rebuilds_nothing() {
    let mut diagram = lattice();
    let mut scene = CanvasScene::freeform(&diagram);
    assert_eq!((scene.boxes.len(), scene.edges.len()), (300, 285));
    let start = scene.counters();
    assert_eq!((start.builds, start.routes), (1, 285));
    let boxes_at = scene.boxes.as_ptr();
    let edges_before: Vec<_> = scene.edges.iter().map(|e| e.points.clone()).collect();

    // A box with an arrow on each side moves down and right.
    let report = scene.move_boxes(&[("n7-10", Point::new(6030.0, 2830.0))]);
    assert_eq!(report.boxes_moved, 1);
    assert_eq!(report.routes_computed, 2, "its two edges, no more");
    assert_eq!(report.routes_changed, 2);
    let counters = scene.counters();
    assert_eq!(
        (counters.builds, counters.routes),
        (1, 287),
        "no rebuild, two routes"
    );
    assert_eq!(scene.boxes.as_ptr(), boxes_at, "the boxes were not remade");
    let moved: Vec<usize> = scene
        .edges
        .iter()
        .enumerate()
        .filter(|(i, e)| e.points != edges_before[*i])
        .map(|(i, _)| i)
        .collect();
    assert_eq!(moved.len(), 2);
    assert!(
        moved
            .iter()
            .all(|i| ["e7-10", "e7-11"].contains(&scene.edges[*i].id.as_ref()))
    );

    // The grid cells follow: the box is found where it is now, not where it was.
    let index_of = scene
        .boxes
        .iter()
        .position(|b| b.id.as_ref() == "n7-10")
        .unwrap();
    let old = Rect {
        x: 6000.0,
        y: 2800.0,
        width: 160.0,
        height: 60.0,
    };
    let new = Rect {
        x: 6030.0,
        y: 2830.0,
        ..old
    };
    assert!(scene.index().boxes_in(&new).contains(&index_of));
    let cell = Rect {
        x: 5800.0,
        y: 2800.0,
        width: 10.0,
        height: 10.0,
    };
    assert!(!scene.index().boxes_in(&cell).contains(&index_of));

    // The result is what a scene made of the moved diagram has.
    let node = diagram.nodes.iter_mut().find(|n| n.id == "n7-10").unwrap();
    node.x = 6030.into();
    node.y = 2830.into();
    let fresh = CanvasScene::freeform(&diagram);
    let view = size(px(14000.0), px(7000.0));
    let transform = ViewportTransform::new(Point::new(0.0, 0.0), 1.0);
    let mut fresh_plan = plan(&fresh, &transform, view, &Decorations::new());
    let mut moved_plan = plan(&scene, &transform, view, &Decorations::new());
    fresh_plan.boxes_visited = 0;
    moved_plan.boxes_visited = 0;
    fresh_plan.segments_visited = 0;
    moved_plan.segments_visited = 0;
    assert_eq!(moved_plan, fresh_plan);

    // Moving it back and moving nothing: nothing else is computed.
    let nothing = scene.move_boxes(&[("n7-10", Point::new(6030.0, 2830.0))]);
    assert_eq!(nothing, Default::default());
    let back = scene.move_boxes(&[("n7-10", Point::new(6000.0, 2800.0))]);
    assert_eq!(back.routes_computed, 2);
    assert_eq!(scene.counters().routes, 289);
}

#[test]
fn an_edge_of_a_collapsed_member_is_drawn_to_its_group() {
    let mut group = Node::new("g", NodeType::Group, 0, 0, 300, 200);
    group.label = Some("Group".to_string());
    group.bongos = Some(NodeMeta {
        collapsed: Some(true),
        ..NodeMeta::default()
    });
    let mut member = boxed("m", 20, 40, NodeMeta::default());
    member.bongos.as_mut().unwrap().parent = Some("g".to_string());
    let diagram = diagram(
        vec![group, member, boxed("x", 600, 40, NodeMeta::default())],
        vec![Edge::new("e", "m", "x"), Edge::new("inside", "m", "g")],
    );
    let scene = CanvasScene::freeform(&diagram);
    assert_eq!(scene.boxes.len(), 2, "the member is hidden");
    assert_eq!(
        scene.edges.len(),
        1,
        "an edge within the group is not drawn"
    );
    let group_rect = scene
        .boxes
        .iter()
        .find(|b| b.id.as_ref() == "g")
        .unwrap()
        .rect;
    let start = scene.edges[0].points[0];
    assert!(
        (start.x - group_rect.right()).abs() < 1e-9
            || (start.y - group_rect.y).abs() < 1e-9
            || (start.y - group_rect.bottom()).abs() < 1e-9,
        "the edge starts on the group's border: {start:?}"
    );
    assert!(start.x > group_rect.x - 1e-9 && start.x <= group_rect.right() + 1e-9);
}

#[test]
fn the_overlay_adds_outlines_handles_guides_and_the_rubber_band() {
    let mut agent = NodeMeta::default();
    agent.bound_by = Some("agent".to_string());
    let diagram = diagram(
        vec![
            boxed("a", 0, 0, NodeMeta::default()),
            boxed("b", 300, 0, agent),
        ],
        Vec::new(),
    );
    let scene = CanvasScene::freeform(&diagram);
    let transform = ViewportTransform::default();
    let overlay = |selected: &[&str]| FreeformOverlay {
        selected: selected.iter().map(|s| s.to_string()).collect(),
        guides: vec![
            Guide {
                axis: Axis::X,
                position: 100.0,
                source: "b".to_string(),
            },
            Guide {
                axis: Axis::Y,
                position: 50.0,
                source: "b".to_string(),
            },
        ],
        rubber_band: Some(Rect {
            x: 10.0,
            y: 10.0,
            width: 90.0,
            height: 80.0,
        }),
    };
    let count = |plan: &PaintPlan, f: fn(&DrawCommand) -> bool| {
        plan.commands.iter().filter(|c| f(c)).count()
    };
    let view = size(px(1000.0), px(800.0));
    let both = plan_freeform(
        &scene,
        &transform,
        view,
        &Decorations::new(),
        &overlay(&["a", "b"]),
    );
    assert_eq!(
        count(&both, |c| matches!(c, DrawCommand::Selection { .. })),
        2
    );
    assert_eq!(
        count(&both, |c| matches!(c, DrawCommand::ResizeHandle { .. })),
        0
    );
    assert_eq!(
        count(&both, |c| matches!(c, DrawCommand::SnapGuide { .. })),
        2
    );
    assert_eq!(
        count(&both, |c| matches!(c, DrawCommand::RubberBand { .. })),
        1
    );

    let lone = plan_freeform(
        &scene,
        &transform,
        view,
        &Decorations::new(),
        &overlay(&["a"]),
    );
    let handles: Vec<Handle> = lone
        .commands
        .iter()
        .filter_map(|c| match c {
            DrawCommand::ResizeHandle { handle, .. } => Some(*handle),
            _ => None,
        })
        .collect();
    for handle in [Handle::North, Handle::South, Handle::East, Handle::West] {
        assert!(handles.contains(&handle));
    }
    assert_eq!(handles.len(), 8);
    let vertical = lone.commands.iter().find_map(|c| match c {
        DrawCommand::SnapGuide {
            axis: Axis::X,
            from,
            to,
        } => Some((*from, *to)),
        _ => None,
    });
    let (from, to) = vertical.unwrap();
    assert_eq!((from.x, to.x), (px(100.0), px(100.0)));
    assert_eq!((from.y, to.y), (px(0.0), px(800.0)));

    // The box the agent bound is dimmed, with no decoration.
    let dimmed: Vec<(String, bool)> = plan_of(&scene)
        .commands
        .iter()
        .filter_map(|c| match c {
            DrawCommand::Box { id, dimmed, .. } => Some((id.to_string(), *dimmed)),
            _ => None,
        })
        .collect();
    assert_eq!(dimmed, [("a".to_string(), false), ("b".to_string(), true)]);
}

#[test]
fn review_diagrams_paint_as_before() {
    // A review diagram with the things only freeform paints: roles, edge labels, an agent-bound box
    // and a collapsed group. The review scene ignores all of them.
    let mut agent = of_role(NodeRole::Sticky);
    agent.bound_by = Some("agent".to_string());
    let diagram = diagram(
        vec![
            boxed("a", 0, 0, agent),
            boxed("b", 400, 0, of_role(NodeRole::Label)),
            boxed("c", 200, 0, of_kind(Kind::Class)),
        ],
        vec![labeled("a", "b", "reads")],
    );
    let scene = CanvasScene::new(&diagram);
    assert_eq!(scene.counters().builds, 1);
    assert_eq!(scene.edges[0].label.as_ref(), "");
    // The step path of before: straight, from the right side of a to the left side of b.
    assert_eq!(
        scene.edges[0].points,
        [Point::new(160.0, 30.0), Point::new(400.0, 30.0)]
    );
    assert!(scene.boxes.iter().all(|b| !b.agent_bound));
    assert_eq!(
        scene.boxes.iter().map(|b| b.shape).collect::<Vec<_>>(),
        [Shape::Plain, Shape::Plain, Shape::Class]
    );
    let mut scene = scene;
    assert_eq!(
        scene.move_boxes(&[("a", Point::new(5.0, 5.0))]),
        Default::default(),
        "a review scene does not move"
    );
    for command in plan_of(&scene).commands {
        match command {
            DrawCommand::Box {
                bordered,
                card,
                strip,
                cylinder,
                dimmed,
                ..
            } => assert!(bordered && !card && strip.is_none() && cylinder.is_none() && !dimmed),
            DrawCommand::EdgeLabel { .. }
            | DrawCommand::SnapGuide { .. }
            | DrawCommand::RubberBand { .. }
            | DrawCommand::ResizeHandle { .. } => panic!("{command:?} in a review plan"),
            _ => {}
        }
    }
}
