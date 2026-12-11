use super::*;

fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

fn named(id: &str, r: Rect) -> (String, Rect) {
    (id.to_string(), r)
}

const SIZE: Size = Size {
    width: 100.0,
    height: 50.0,
};

#[test]
fn box_near_left_edge_of_neighbor_snaps_with_one_vertical_guide() {
    let neighbors = [named("a", rect(203.0, 500.0, 100.0, 50.0))];
    // Left edge 3 units from the neighbor's left edge; y far from any line.
    let out = snap(
        Point::new(200.0, 105.0),
        SIZE,
        &neighbors,
        GRID_SIZE,
        1.0,
        true,
    );
    assert_eq!(out.position.x, 203.0);
    assert_eq!(out.guides.len(), 1);
    assert_eq!(out.guides[0].axis, Axis::X);
    assert_eq!(out.guides[0].position, 203.0);
    assert_eq!(out.guides[0].source, "a");
}

#[test]
fn box_near_grid_only_snaps_to_grid_without_guides() {
    let out = snap(Point::new(98.0, 63.0), SIZE, &[], GRID_SIZE, 1.0, true);
    assert_eq!(out.position, Point::new(96.0, 64.0));
    assert!(out.guides.is_empty());
}

#[test]
fn snapping_off_returns_input_unchanged() {
    let neighbors = [named("a", rect(203.0, 100.0, 100.0, 50.0))];
    let input = Point::new(200.0, 101.0);
    let out = snap(input, SIZE, &neighbors, GRID_SIZE, 1.0, false);
    assert_eq!(out.position, input);
    assert!(out.guides.is_empty());
}

#[test]
fn snap_threshold_follows_zoom() {
    let neighbors = [named("a", rect(205.0, 500.0, 100.0, 50.0))];
    let at = Point::new(200.0, 105.0);
    // 5 units away: within 6 / 1.0, but outside 6 / 2.0.
    assert_eq!(snap(at, SIZE, &neighbors, 0.0, 1.0, true).position.x, 205.0);
    assert_eq!(snap(at, SIZE, &neighbors, 0.0, 2.0, true).position.x, 200.0);
    assert_eq!(snap_threshold(2.0), 3.0);
}

#[test]
fn moving_box_center_snaps_to_neighbor_center() {
    let neighbors = [named("a", rect(0.0, 300.0, 200.0, 50.0))];
    // Center x is 150 (100 + 50); neighbor center is 100; far away. Use y center instead.
    let out = snap(Point::new(52.0, 0.0), SIZE, &neighbors, 0.0, 1.0, true);
    assert_eq!(out.position.x, 50.0);
    assert_eq!(out.guides[0].position, 100.0);
}

#[test]
fn align_left_of_three_boxes_gives_one_x() {
    let boxes = [
        named("a", rect(30.0, 0.0, 10.0, 10.0)),
        named("b", rect(10.0, 20.0, 40.0, 10.0)),
        named("c", rect(70.0, 40.0, 20.0, 10.0)),
    ];
    let out = align(&boxes, Align::Left);
    assert_eq!(out.len(), 3);
    assert!(out.iter().all(|(_, p)| p.x == 10.0));
    assert_eq!(out[2].1.y, 40.0);
}

#[test]
fn align_right_and_center_use_selection_bounds() {
    let boxes = [
        named("a", rect(0.0, 0.0, 10.0, 10.0)),
        named("b", rect(50.0, 0.0, 50.0, 10.0)),
    ];
    assert_eq!(align(&boxes, Align::Right)[0].1.x, 90.0);
    assert_eq!(align(&boxes, Align::CenterX)[0].1.x, 45.0);
    assert_eq!(align(&boxes, Align::Top)[1].1.y, 0.0);
}

#[test]
fn distribute_gives_equal_gaps_and_keeps_end_boxes() {
    let boxes = [
        named("c", rect(200.0, 0.0, 20.0, 10.0)),
        named("a", rect(0.0, 0.0, 20.0, 10.0)),
        named("b", rect(30.0, 0.0, 40.0, 10.0)),
    ];
    let out = distribute(&boxes, Axis::X);
    let position = |id: &str| out.iter().find(|(i, _)| i == id).unwrap().1;
    assert_eq!(position("a").x, 0.0);
    assert_eq!(position("c").x, 200.0);
    // Free space 220 - 80 = 140, two gaps of 70.
    assert_eq!(position("b").x, 90.0);
    assert_eq!(position("b").x - 20.0, 200.0 - (position("b").x + 40.0));
}

#[test]
fn distribute_with_fewer_than_three_boxes_changes_nothing() {
    let boxes = [
        named("a", rect(0.0, 0.0, 20.0, 10.0)),
        named("b", rect(30.0, 5.0, 40.0, 10.0)),
    ];
    let out = distribute(&boxes, Axis::Y);
    assert_eq!(out[0].1, Point::new(0.0, 0.0));
    assert_eq!(out[1].1, Point::new(30.0, 5.0));
}

#[test]
fn resize_never_goes_under_the_minimum() {
    let start = rect(100.0, 100.0, 100.0, 60.0);
    let huge = Point::new(500.0, 500.0);
    let out = resize(start, Handle::West, huge, &[], GRID_SIZE, 1.0, true);
    assert_eq!(out.rect.width, MIN_WIDTH);
    assert_eq!(out.rect.right(), 200.0);
    let out = resize(start, Handle::NorthWest, huge, &[], GRID_SIZE, 1.0, true);
    assert_eq!((out.rect.width, out.rect.height), (MIN_WIDTH, MIN_HEIGHT));
    assert_eq!(out.rect.bottom(), 160.0);
    let out = resize(
        start,
        Handle::SouthEast,
        Point::new(-500.0, -500.0),
        &[],
        0.0,
        1.0,
        false,
    );
    assert_eq!((out.rect.width, out.rect.height), (MIN_WIDTH, MIN_HEIGHT));
    assert_eq!((out.rect.x, out.rect.y), (100.0, 100.0));
}

#[test]
fn resize_snaps_the_moving_edge_to_a_neighbor() {
    let neighbors = [named("a", rect(300.0, 0.0, 50.0, 50.0))];
    let start = rect(100.0, 100.0, 100.0, 60.0);
    let out = resize(
        start,
        Handle::East,
        Point::new(102.0, 0.0),
        &neighbors,
        0.0,
        1.0,
        true,
    );
    assert_eq!(out.rect.right(), 300.0);
    assert_eq!(out.rect.x, 100.0);
    assert_eq!(out.guides.len(), 1);
}

#[test]
fn place_beside_skips_an_occupied_slot() {
    let from = rect(0.0, 0.0, 100.0, 50.0);
    let occupied = [from, rect(120.0, 0.0, 100.0, 50.0)];
    let slot = place_beside(from, Direction::Right, 20.0, &occupied, None);
    // Straight ahead (120, 0) is taken, so it steps down by height + gap.
    assert_eq!(slot, Point::new(120.0, 70.0));
}

#[test]
fn place_beside_tries_up_after_down_and_allows_touching() {
    let from = rect(0.0, 0.0, 100.0, 50.0);
    let occupied = [
        rect(120.0, 0.0, 100.0, 50.0),
        rect(120.0, 70.0, 100.0, 50.0),
    ];
    let slot = place_beside(from, Direction::Right, 20.0, &occupied, None);
    assert_eq!(slot, Point::new(120.0, -70.0));
    // A neighbor that only touches the slot does not block it.
    let touching = [rect(220.0, 0.0, 10.0, 50.0)];
    let slot = place_beside(from, Direction::Right, 20.0, &touching, None);
    assert_eq!(slot, Point::new(120.0, 0.0));
}

#[test]
fn place_across_goes_below_for_a_rightward_flow() {
    let from = rect(0.0, 0.0, 100.0, 50.0);
    let occupied = [rect(0.0, 70.0, 100.0, 50.0)];
    let slot = place_across(from, Direction::Right, 20.0, &occupied, None);
    assert_eq!(slot, Point::new(120.0, 70.0));
}

fn frame(id: &str, r: Rect, has_parent: bool) -> GroupFrame {
    GroupFrame {
        id: id.to_string(),
        rect: r,
        has_parent,
    }
}

#[test]
fn box_dropped_inside_a_group_joins_it_and_outside_leaves() {
    let frames = [frame("g", rect(0.0, 0.0, 200.0, 200.0), false)];
    let inside = membership_after_drop("n", rect(50.0, 50.0, 40.0, 40.0), false, &frames);
    assert_eq!(inside, Membership::Join("g".to_string()));
    let outside = membership_after_drop("n", rect(300.0, 300.0, 40.0, 40.0), false, &frames);
    assert_eq!(outside, Membership::Leave);
}

#[test]
fn group_dropped_into_a_nested_group_is_refused() {
    let frames = [
        frame("top", rect(0.0, 0.0, 400.0, 400.0), false),
        frame("inner", rect(50.0, 50.0, 200.0, 200.0), true),
    ];
    let dropped = rect(100.0, 100.0, 40.0, 40.0);
    assert_eq!(
        membership_after_drop("g2", dropped, true, &frames),
        Membership::Refused
    );
    // A plain box may join the nested group, and a group may join a top-level one.
    assert_eq!(
        membership_after_drop("n", dropped, false, &frames),
        Membership::Join("inner".to_string())
    );
    assert_eq!(
        membership_after_drop("g2", dropped, true, &frames[..1]),
        Membership::Join("top".to_string())
    );
}

#[test]
fn an_item_never_joins_itself() {
    let frames = [frame("g", rect(0.0, 0.0, 200.0, 200.0), false)];
    assert_eq!(
        membership_after_drop("g", rect(50.0, 50.0, 40.0, 40.0), true, &frames),
        Membership::Leave
    );
}
