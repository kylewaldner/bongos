//! The paint plan of the canvas: culling through the grid index, the shape of each kind, the
//! stroke of each edge style, decorations and the text cache. No window: the plan is asserted.

use std::collections::HashSet;

use bongos_diagram_model::layout::Point;
use bongos_diagram_model::{
    BindingState, Diagram, DiagramMeta, Edge, EdgeMeta, EdgeStyle, Kind, Node, NodeMeta, NodeType,
};
use gpui::{Pixels, SharedString, px, size};

use super::{
    CanvasScene, Decoration, Decorations, DrawCommand, EdgeStroke, PaintPlan, Shape,
    TITLE_MIN_ZOOM, ViewportTransform, plan,
};
use crate::grid_index::{intersects, segment_bounds};
use crate::text_cache::{TextCache, zoom_bucket};

const WIDTH: i64 = 160;
const HEIGHT: i64 = 60;
const STEP_X: i64 = 220;
const STEP_Y: i64 = 120;

fn kinds() -> Vec<Kind> {
    vec![
        Kind::Class,
        Kind::Function,
        Kind::Step,
        Kind::Queue,
        Kind::External,
    ]
}

fn node_of(id: &str, kind: Option<Kind>, x: i64, y: i64) -> Node {
    let mut node = Node::new(id, NodeType::Text, x, y, WIDTH, HEIGHT);
    node.text = Some(format!("# Box {id}\nmore"));
    node.bongos = kind.map(|kind| NodeMeta {
        kind: Some(kind),
        ..NodeMeta::default()
    });
    node
}

fn edge_of(id: &str, from: &str, to: &str, style: Option<EdgeStyle>) -> Edge {
    let mut edge = Edge::new(id, from, to);
    edge.bongos = style.map(|style| EdgeMeta {
        style: Some(style),
        ..EdgeMeta::default()
    });
    edge
}

/// A grid of `columns` by `rows` boxes of every kind in turn, each joined to the next box of its
/// row by an edge of every style in turn.
fn generated_diagram(columns: usize, rows: usize) -> Diagram {
    let kinds = kinds();
    let styles = [EdgeStyle::Call, EdgeStyle::Async, EdgeStyle::Data];
    let mut diagram = Diagram {
        bongos: Some(DiagramMeta::default()),
        ..Diagram::default()
    };
    for row in 0..rows {
        for column in 0..columns {
            let n = row * columns + column;
            diagram.nodes.push(node_of(
                &format!("n{n}"),
                Some(kinds[n % kinds.len()].clone()),
                column as i64 * STEP_X,
                row as i64 * STEP_Y,
            ));
            if column > 0 {
                diagram.edges.push(edge_of(
                    &format!("e{n}"),
                    &format!("n{}", n - 1),
                    &format!("n{n}"),
                    Some(styles[n % styles.len()].clone()),
                ));
            }
        }
    }
    diagram
}

fn box_ids(plan: &PaintPlan) -> Vec<SharedString> {
    plan.commands
        .iter()
        .filter_map(|command| match command {
            DrawCommand::Box { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect()
}

fn big_viewport() -> gpui::Size<Pixels> {
    size(px(4000.0), px(4000.0))
}

#[test]
fn a_500_box_diagram_paints_only_the_boxes_in_view_and_none_twice() {
    let diagram = generated_diagram(25, 20);
    assert_eq!(diagram.nodes.len(), 500);
    let scene = CanvasScene::new(&diagram);
    let viewport = size(px(900.0), px(600.0));

    for transform in [
        ViewportTransform::new(Point::new(1000.0, 700.0), 1.0),
        ViewportTransform::new(Point::new(-50.0, 2000.0), 0.5),
        ViewportTransform::new(Point::new(3000.0, 300.0), 2.0),
    ] {
        let plan = plan(&scene, &transform, viewport, &Decorations::new());
        let view = transform.visible(viewport);

        let expected: HashSet<SharedString> = scene
            .boxes
            .iter()
            .filter(|scene_box| intersects(&scene_box.rect, &view))
            .map(|scene_box| scene_box.id.clone())
            .collect();
        let painted = box_ids(&plan);
        let unique: HashSet<SharedString> = painted.iter().cloned().collect();
        assert_eq!(unique.len(), painted.len(), "a box painted twice");
        assert_eq!(unique, expected, "at {transform:?}");
        assert_eq!(plan.boxes_painted, painted.len());
        assert!(
            !expected.is_empty() && expected.len() < 100,
            "{}",
            expected.len()
        );
        assert!(
            plan.boxes_visited < 500 / 3,
            "the index offered {} boxes",
            plan.boxes_visited
        );

        let expected_segments = scene
            .edges
            .iter()
            .flat_map(|edge| edge.points.windows(2))
            .filter(|pair| intersects(&segment_bounds(pair[0], pair[1]), &view))
            .count();
        assert_eq!(plan.segments_painted, expected_segments);
        let mut edge_ids = HashSet::new();
        let mut painted_segments = 0;
        for command in &plan.commands {
            if let DrawCommand::Edge { id, runs, .. } = command {
                assert!(edge_ids.insert(id.clone()), "edge {id} painted twice");
                painted_segments += runs.iter().map(|run| run.len() - 1).sum::<usize>();
            }
        }
        assert_eq!(painted_segments, expected_segments);
        assert!(plan.segments_visited < scene.edges.len() / 3);
    }
}

#[test]
fn each_kind_paints_a_distinct_shape_and_icon() {
    let mut diagram = Diagram::default();
    for (i, kind) in kinds().into_iter().enumerate() {
        diagram
            .nodes
            .push(node_of(&format!("k{i}"), Some(kind), i as i64 * STEP_X, 0));
    }
    let scene = CanvasScene::new(&diagram);
    let plan = plan(
        &scene,
        &ViewportTransform::default(),
        big_viewport(),
        &Decorations::new(),
    );

    let mut shapes = Vec::new();
    let mut looks = HashSet::new();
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
                bounds,
                ..
            } => {
                shapes.push(*shape);
                let pill = *corner_radius * 2.0 >= bounds.size.height;
                looks.insert(format!(
                    "radius {corner_radius:?} pill {pill} header {} dashed {dashed_border} caps {} filled {filled}",
                    header.is_some(),
                    end_caps.is_some()
                ));
            }
            DrawCommand::Icon { icon, .. } => {
                if !icons.contains(icon) {
                    icons.push(*icon);
                }
            }
            _ => {}
        }
    }
    assert_eq!(
        shapes,
        vec![
            Shape::Class,
            Shape::Function,
            Shape::Step,
            Shape::Queue,
            Shape::External
        ]
    );
    assert_eq!(looks.len(), 5, "{looks:?}");
    assert_eq!(icons.len(), 5);

    let header = plan.commands.iter().find_map(|command| match command {
        DrawCommand::Box {
            shape: Shape::Class,
            header,
            bounds,
            ..
        } => Some((*header, *bounds)),
        _ => None,
    });
    let (header, bounds) = header.unwrap();
    let header = header.expect("a class has a header band");
    assert_eq!(header.origin, bounds.origin);
    assert!(header.size.height < bounds.size.height);
}

#[test]
fn each_edge_style_paints_a_distinct_stroke_with_an_arrowhead() {
    let mut diagram = Diagram::default();
    let styles = [EdgeStyle::Call, EdgeStyle::Async, EdgeStyle::Data];
    for (i, style) in styles.into_iter().enumerate() {
        let y = i as i64 * STEP_Y;
        diagram.nodes.push(node_of(&format!("a{i}"), None, 0, y));
        diagram
            .nodes
            .push(node_of(&format!("b{i}"), None, STEP_X * 2, y + 30));
        diagram.edges.push(edge_of(
            &format!("e{i}"),
            &format!("a{i}"),
            &format!("b{i}"),
            Some(style),
        ));
    }
    let scene = CanvasScene::new(&diagram);
    let plan = plan(
        &scene,
        &ViewportTransform::default(),
        big_viewport(),
        &Decorations::new(),
    );

    let strokes: Vec<EdgeStroke> = plan
        .commands
        .iter()
        .filter_map(|command| match command {
            DrawCommand::Edge { stroke, runs, .. } => {
                assert_eq!(runs.len(), 1);
                Some(*stroke)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        strokes,
        vec![EdgeStroke::Solid, EdgeStroke::Dashed, EdgeStroke::Dotted]
    );
    let dashes: HashSet<String> = strokes
        .iter()
        .map(|stroke| format!("{:?}", stroke.dash()))
        .collect();
    assert_eq!(dashes.len(), 3);

    // Edges follow the step path: every segment is horizontal or vertical.
    for edge in &scene.edges {
        assert!(edge.points.len() > 2);
        for pair in edge.points.windows(2) {
            assert!(pair[0].x == pair[1].x || pair[0].y == pair[1].y);
        }
    }
    let arrowheads = plan
        .commands
        .iter()
        .filter(|command| matches!(command, DrawCommand::Arrowhead { .. }))
        .count();
    assert_eq!(arrowheads, 3);
}

#[test]
fn a_box_with_a_decoration_paints_its_badge_marker_or_dimming() {
    let mut diagram = Diagram::default();
    for (i, id) in ["a", "b", "c"].into_iter().enumerate() {
        diagram
            .nodes
            .push(node_of(id, Some(Kind::Function), i as i64 * STEP_X, 0));
    }
    let scene = CanvasScene::new(&diagram);
    let mut decorations = Decorations::new();
    decorations.insert(
        "a".to_string(),
        Decoration {
            notes: 1,
            binding: Some(BindingState::Stale),
            dimmed: false,
            selected: false,
        },
    );
    decorations.insert(
        "b".to_string(),
        Decoration {
            dimmed: true,
            ..Decoration::default()
        },
    );
    let plan = plan(
        &scene,
        &ViewportTransform::default(),
        big_viewport(),
        &decorations,
    );

    let box_bounds = |wanted: &str| {
        plan.commands.iter().find_map(|command| match command {
            DrawCommand::Box {
                id, bounds, dimmed, ..
            } if id.as_ref() == wanted => Some((*bounds, *dimmed)),
            _ => None,
        })
    };
    let (a_bounds, a_dimmed) = box_bounds("a").unwrap();
    assert!(!a_dimmed);
    assert!(box_bounds("b").unwrap().1, "b is dimmed");
    assert!(!box_bounds("c").unwrap().1);

    let badges: Vec<_> = plan
        .commands
        .iter()
        .filter_map(|command| match command {
            DrawCommand::NoteBadge { id, bounds } => Some((id.clone(), *bounds)),
            _ => None,
        })
        .collect();
    assert_eq!(badges.len(), 1);
    assert_eq!(badges[0].0.as_ref(), "a");
    assert!(a_bounds.contains(&badges[0].1.origin));

    let markers: Vec<_> = plan
        .commands
        .iter()
        .filter_map(|command| match command {
            DrawCommand::BindingMarker { id, state, .. } => Some((id.clone(), state.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        markers,
        vec![(SharedString::from("a"), BindingState::Stale)]
    );

    let dimmed_titles: Vec<_> = plan
        .commands
        .iter()
        .filter_map(|command| match command {
            DrawCommand::Title { id, dimmed, .. } => Some((id.to_string(), *dimmed)),
            _ => None,
        })
        .collect();
    assert_eq!(
        dimmed_titles,
        vec![
            ("a".to_string(), false),
            ("b".to_string(), true),
            ("c".to_string(), false)
        ]
    );
}

/// Shapes the titles of `plan` through `cache`, counting the shapes in `shapes`.
fn shape_titles(plan: &PaintPlan, cache: &mut TextCache<String>, shapes: &mut usize) -> usize {
    let mut titles = 0;
    for command in &plan.commands {
        if let DrawCommand::Title {
            id,
            text,
            bucket,
            dimmed,
            ..
        } = command
        {
            titles += 1;
            let shaped = cache.get_or_shape(id, *bucket, *dimmed, text, || {
                *shapes += 1;
                format!("{text}@{bucket}")
            });
            assert_eq!(shaped, &format!("{text}@{bucket}"));
        }
    }
    titles
}

#[test]
fn the_text_cache_shapes_each_title_once_per_zoom_bucket() {
    let diagram = generated_diagram(5, 2);
    let mut scene = CanvasScene::new(&diagram);
    let mut cache = TextCache::<String>::default();
    let mut shapes = 0;
    let frame = |scene: &CanvasScene, zoom: f64| {
        plan(
            scene,
            &ViewportTransform::new(Point::new(0.0, 0.0), zoom),
            big_viewport(),
            &Decorations::new(),
        )
    };

    assert_eq!(
        shape_titles(&frame(&scene, 1.0), &mut cache, &mut shapes),
        10
    );
    assert_eq!(shapes, 10);
    shape_titles(&frame(&scene, 1.0), &mut cache, &mut shapes);
    assert_eq!(shapes, 10, "a second frame shapes nothing");
    assert_eq!(zoom_bucket(1.1), zoom_bucket(1.0));
    shape_titles(&frame(&scene, 1.1), &mut cache, &mut shapes);
    assert_eq!(shapes, 10, "a zoom in the same bucket shapes nothing");

    assert_ne!(zoom_bucket(2.0), zoom_bucket(1.0));
    shape_titles(&frame(&scene, 2.0), &mut cache, &mut shapes);
    assert_eq!(shapes, 20, "a new bucket shapes each title once");
    shape_titles(&frame(&scene, 2.0), &mut cache, &mut shapes);
    shape_titles(&frame(&scene, 1.0), &mut cache, &mut shapes);
    assert_eq!(shapes, 20, "both buckets are kept");
    assert_eq!(cache.shaped_count(), 20);

    let small = TITLE_MIN_ZOOM / 2.0;
    let bars = frame(&scene, small);
    assert_eq!(shape_titles(&bars, &mut cache, &mut shapes), 0);
    let bar_count = bars
        .commands
        .iter()
        .filter(|command| matches!(command, DrawCommand::TitleBar { .. }))
        .count();
    assert_eq!(bar_count, 10, "below the threshold titles are bars");
    assert_eq!(shapes, 20);

    // A box whose title changed is shaped again, and only that one.
    let mut changed = diagram;
    changed.nodes[0].text = Some("# Renamed".to_string());
    scene = CanvasScene::new(&changed);
    shape_titles(&frame(&scene, 1.0), &mut cache, &mut shapes);
    assert_eq!(shapes, 21);
}

#[test]
fn a_note_badge_carries_the_number_of_notes() {
    let mut diagram = Diagram::default();
    for (i, id) in ["a", "b", "c"].into_iter().enumerate() {
        diagram
            .nodes
            .push(node_of(id, Some(Kind::Function), i as i64 * STEP_X, 0));
    }
    let scene = CanvasScene::new(&diagram);
    let mut decorations = Decorations::new();
    for (id, notes) in [("a", 1), ("b", 12)] {
        decorations.insert(
            id.to_string(),
            Decoration {
                notes,
                ..Decoration::default()
            },
        );
    }
    let plan = plan(
        &scene,
        &ViewportTransform::default(),
        big_viewport(),
        &decorations,
    );
    let mut counts: Vec<(String, String)> = plan
        .commands
        .iter()
        .filter_map(|command| match command {
            DrawCommand::NoteCount { id, text, .. } => Some((id.to_string(), text.to_string())),
            _ => None,
        })
        .collect();
    counts.sort();
    assert_eq!(
        counts,
        [
            ("a".to_string(), "1".to_string()),
            ("b".to_string(), "9+".to_string())
        ]
    );
    let badges = plan
        .commands
        .iter()
        .filter(|command| matches!(command, DrawCommand::NoteBadge { .. }))
        .count();
    assert_eq!(badges, 2, "one badge for each box with notes, none for c");
}
