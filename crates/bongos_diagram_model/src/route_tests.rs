use super::*;
use crate::format::{Edge, Node, NodeType};
use crate::layout::DugongEngine;

fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

fn on_border(p: Point, r: &Rect) -> bool {
    let inside_x = p.x >= r.x && p.x <= r.right();
    let inside_y = p.y >= r.y && p.y <= r.bottom();
    inside_x && inside_y && (p.x == r.x || p.x == r.right() || p.y == r.y || p.y == r.bottom())
}

/// The boxes a route must keep out of: both, unless one lies inside the other.
fn must_avoid(from: Rect, to: Rect) -> Vec<Rect> {
    if from.contains(&to) && !to.contains(&from) {
        vec![to]
    } else if to.contains(&from) && !from.contains(&to) {
        vec![from]
    } else {
        vec![from, to]
    }
}

#[test]
fn every_route_is_orthogonal_and_stays_out_of_the_boxes() {
    let base = rect(0.0, 0.0, 100.0, 60.0);
    let others = [
        ("right", rect(200.0, 0.0, 100.0, 60.0)),
        ("left", rect(-200.0, 0.0, 100.0, 60.0)),
        ("above", rect(0.0, -150.0, 100.0, 60.0)),
        ("below", rect(0.0, 150.0, 100.0, 60.0)),
        ("right and below", rect(200.0, 150.0, 100.0, 60.0)),
        ("right and above", rect(200.0, -150.0, 100.0, 60.0)),
        ("left and below", rect(-200.0, 150.0, 100.0, 60.0)),
        ("left and above", rect(-200.0, -150.0, 100.0, 60.0)),
        ("right, offset", rect(200.0, 25.0, 100.0, 60.0)),
        ("touching right", rect(100.0, 0.0, 100.0, 60.0)),
        ("touching below", rect(0.0, 60.0, 100.0, 60.0)),
        ("touching corner", rect(100.0, 60.0, 100.0, 60.0)),
        ("overlapping", rect(50.0, 20.0, 100.0, 60.0)),
        ("overlapping a lot", rect(10.0, 5.0, 100.0, 60.0)),
        ("overlapping a corner", rect(90.0, 50.0, 100.0, 60.0)),
        ("identical", base),
        ("inside", rect(20.0, 10.0, 40.0, 20.0)),
        ("inside, flush left", rect(0.0, 10.0, 40.0, 20.0)),
        ("around", rect(-50.0, -30.0, 200.0, 120.0)),
        ("empty", rect(300.0, 300.0, 0.0, 0.0)),
    ];
    let router = ElbowRouter::new();
    for (name, other) in others {
        for (from, to) in [(base, other), (other, base)] {
            let route = router.route(from, to, &[]);
            let context = format!("{name}: {from:?} to {to:?}: {route:?}");
            assert!(route.len() >= 2, "{context}");
            assert!(
                route
                    .windows(2)
                    .all(|w| w[0].x == w[1].x || w[0].y == w[1].y),
                "not orthogonal, {context}"
            );
            assert!(
                on_border(route[0], &from),
                "start off the border, {context}"
            );
            assert!(
                on_border(*route.last().unwrap(), &to),
                "end off the border, {context}"
            );
            for r in must_avoid(from, to) {
                assert!(!enters(&route, &r), "enters {r:?}, {context}");
            }
        }
    }
}

#[test]
fn route_goes_around_a_box_in_the_channel() {
    let from = rect(0.0, 0.0, 100.0, 60.0);
    let to = rect(300.0, 0.0, 100.0, 60.0);
    let blocker = rect(150.0, -10.0, 40.0, 80.0);
    let router = ElbowRouter::new();

    let straight = router.route(from, to, &[]);
    assert_eq!(
        straight,
        vec![Point::new(100.0, 30.0), Point::new(300.0, 30.0)]
    );
    assert!(enters(&straight, &blocker));

    let route = router.route(from, to, &[blocker]);
    assert!(!enters(&route, &blocker), "{route:?}");
    assert!(!enters(&route, &from) && !enters(&route, &to), "{route:?}");
    assert_ne!(route, straight);
}

#[test]
fn route_crosses_the_fewest_boxes_when_it_cannot_avoid_all() {
    let from = rect(0.0, 0.0, 100.0, 60.0);
    let to = rect(300.0, 0.0, 100.0, 60.0);
    // A wall of boxes from far above to far below the channel: any route crosses it, once.
    let wall = [rect(150.0, -1000.0, 40.0, 2000.0)];
    let router = ElbowRouter::new();
    let route = router.route(from, to, &wall);
    assert!(enters(&route, &wall[0]));
    assert_eq!(
        route.len(),
        2,
        "the straight line crosses once and is shortest: {route:?}"
    );
}

#[test]
fn same_input_gives_the_same_route() {
    let from = rect(0.0, 0.0, 100.0, 60.0);
    let to = rect(300.0, 120.0, 100.0, 60.0);
    let obstacles = [rect(150.0, 20.0, 40.0, 80.0), rect(120.0, 90.0, 60.0, 30.0)];
    let first = ElbowRouter::new().route(from, to, &obstacles);
    let second = ElbowRouter::new().route(from, to, &obstacles);
    assert_eq!(first, second);

    let overlapping = rect(50.0, 20.0, 100.0, 60.0);
    assert_eq!(
        ElbowRouter::new().route(from, overlapping, &[]),
        ElbowRouter::new().route(from, overlapping, &[])
    );
}

#[test]
fn moving_a_box_recomputes_only_the_routes_it_touches() {
    let router = ElbowRouter::new();
    let mut cache = RouteCache::new(100.0);

    let a1 = rect(0.0, 0.0, 50.0, 50.0);
    let a2 = rect(200.0, 0.0, 50.0, 50.0);
    let b1 = rect(0.0, 1000.0, 50.0, 50.0);
    let b2 = rect(200.0, 1000.0, 50.0, 50.0);
    let c1 = rect(400.0, 500.0, 50.0, 50.0);
    let c2 = rect(700.0, 500.0, 50.0, 50.0);

    let mut obstacles = BTreeMap::new();
    obstacles.insert("m".to_string(), rect(520.0, 520.0, 40.0, 40.0));
    cache.set_obstacles(&obstacles);

    let route_all = |cache: &mut RouteCache| {
        cache.route_edge(&router, "a", a1, a2).to_vec();
        cache.route_edge(&router, "b", b1, b2).to_vec();
        cache.route_edge(&router, "c", c1, c2).to_vec();
    };

    route_all(&mut cache);
    assert_eq!(cache.recomputed(), 3);
    route_all(&mut cache);
    assert_eq!(cache.recomputed(), 3, "nothing changed");

    // Moves within the cells of edge c only.
    obstacles.insert("m".to_string(), rect(530.0, 530.0, 40.0, 40.0));
    cache.set_obstacles(&obstacles);
    route_all(&mut cache);
    assert_eq!(cache.recomputed(), 4, "only edge c");

    // Moves into the cells of edge a: a (entered) and c (left) change, b does not.
    obstacles.insert("m".to_string(), rect(100.0, 0.0, 40.0, 40.0));
    cache.set_obstacles(&obstacles);
    route_all(&mut cache);
    assert_eq!(cache.recomputed(), 6, "edges a and c");

    // A box far from every edge changes nothing.
    obstacles.insert("far".to_string(), rect(5000.0, 5000.0, 40.0, 40.0));
    cache.set_obstacles(&obstacles);
    route_all(&mut cache);
    assert_eq!(cache.recomputed(), 6);

    // An edge whose own box moved is computed again, the others are not.
    let moved = rect(200.0, 1000.0, 80.0, 50.0);
    cache.route_edge(&router, "b", b1, moved).to_vec();
    assert_eq!(cache.recomputed(), 7);
    cache.route_edge(&router, "a", a1, a2).to_vec();
    assert_eq!(cache.recomputed(), 7);

    // Removing an obstacle in an edge's cells recomputes that edge.
    obstacles.remove("m");
    cache.set_obstacles(&obstacles);
    cache.route_edge(&router, "a", a1, a2).to_vec();
    assert_eq!(cache.recomputed(), 8);
    cache.route_edge(&router, "c", c1, c2).to_vec();
    assert_eq!(cache.recomputed(), 8);
}

#[test]
fn cached_route_matches_a_fresh_one() {
    let router = ElbowRouter::new();
    let mut cache = RouteCache::new(64.0);
    let from = rect(0.0, 0.0, 100.0, 60.0);
    let to = rect(300.0, 0.0, 100.0, 60.0);
    let blocker = rect(150.0, -10.0, 40.0, 80.0);
    let mut obstacles = BTreeMap::new();
    obstacles.insert("blocker".to_string(), blocker);
    cache.set_obstacles(&obstacles);
    let cached = cache.route_edge(&router, "e", from, to).to_vec();
    assert_eq!(cached, router.route(from, to, &[blocker]));
}

fn node(id: &str, x: i64, y: i64) -> Node {
    Node::new(id, NodeType::Text, x, y, 80, 40)
}

fn number(n: &serde_json::Number) -> f64 {
    n.as_f64().unwrap()
}

#[test]
fn layout_subset_keeps_the_top_left_corner_and_leaves_others_alone() {
    let mut diagram = Diagram::new_freeform("t", Direction::Right);
    diagram.nodes = vec![
        node("a", 100, 100),
        node("b", 700, 500),
        node("c", 300, 900),
        node("d", 1500, 20),
    ];
    diagram.edges = vec![
        Edge::new("e1", "a", "b"),
        Edge::new("e2", "b", "c"),
        Edge::new("e3", "c", "d"),
    ];
    let before = diagram.clone();

    let ids = vec!["b".to_string(), "c".to_string(), "d".to_string()];
    let placed = layout_subset(&diagram, &ids, &DugongEngine).expect("lays out");

    assert_eq!(diagram, before, "the diagram is not changed");
    assert_eq!(
        placed.keys().cloned().collect::<Vec<_>>(),
        vec!["b".to_string(), "c".to_string(), "d".to_string()],
        "only the selected boxes"
    );
    let left = placed.values().map(|r| r.x).fold(f64::INFINITY, f64::min);
    let top = placed.values().map(|r| r.y).fold(f64::INFINITY, f64::min);
    let old_left = ids
        .iter()
        .map(|id| number(&diagram.nodes.iter().find(|n| n.id == *id).unwrap().x))
        .fold(f64::INFINITY, f64::min);
    let old_top = ids
        .iter()
        .map(|id| number(&diagram.nodes.iter().find(|n| n.id == *id).unwrap().y))
        .fold(f64::INFINITY, f64::min);
    assert_eq!((left, top), (old_left, old_top));
    assert_eq!((left, top), (300.0, 20.0));
    for r in placed.values() {
        assert_eq!((r.width, r.height), (80.0, 40.0));
    }
}

#[test]
fn layout_subset_rejects_unknown_ids_and_accepts_an_empty_selection() {
    let mut diagram = Diagram::new_freeform("t", Direction::Down);
    diagram.nodes = vec![node("a", 10, 10)];
    assert_eq!(
        layout_subset(&diagram, &["nope".to_string()], &DugongEngine),
        Err(LayoutError::UnknownBox("nope".to_string()))
    );
    assert_eq!(
        layout_subset(&diagram, &[], &DugongEngine),
        Ok(BTreeMap::new())
    );
    let one = layout_subset(&diagram, &["a".to_string(), "a".to_string()], &DugongEngine)
        .expect("a repeated id counts once");
    assert_eq!(one["a"], rect(10.0, 10.0, 80.0, 40.0));
}
