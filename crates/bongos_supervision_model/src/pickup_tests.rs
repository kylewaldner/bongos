use std::collections::BTreeMap;

use crate::compat::{FileClass, Kind, Mark, PathClass};
use crate::pickup::{Answer, PickupInput, Point, decide, routing_commit, table_kind};
use crate::roll::{CanaryRow, CanaryState, ChangeRow, SetBy};

fn change(seq: u64, kind: Kind, files: &[(&str, PathClass)]) -> ChangeRow {
    ChangeRow {
        seq,
        commit: format!("c{seq}"),
        change_id: format!("ch{seq}"),
        subject: format!("change {seq}"),
        kind,
        mark: Mark::None,
        reason: String::new(),
        set_by: SetBy::default(),
        landed_at: 0,
        files: files
            .iter()
            .map(|(path, class)| FileClass {
                path: path.to_string(),
                class: class.clone(),
                reason: String::new(),
            })
            .collect(),
    }
}

fn point(seq: u64) -> Point {
    Point {
        seq,
        commit: format!("c{seq}"),
    }
}

fn input<'a>(
    lane: Option<&'a str>,
    changes: &'a [ChangeRow],
    canary: Option<&'a CanaryRow>,
    stop_first: &'a BTreeMap<u64, String>,
) -> PickupInput<'a> {
    PickupInput {
        lane,
        lane_commit: None,
        fleet_commit: Some(point(0)),
        master: "c9",
        changes,
        canary,
        stop_first,
        automatic: true,
        applied_upto: None,
        lanes: 3,
        may_be_canary: true,
    }
}

#[test]
fn with_no_record_the_answer_is_master() {
    let none = BTreeMap::new();
    let mut asked = input(Some("build-1"), &[], None, &none);
    asked.fleet_commit = None;
    assert_eq!(decide(&asked).answer, Answer::Use("c9".into()));
}

#[test]
fn the_walk_stops_before_the_first_stop_first_change() {
    let none = BTreeMap::new();
    let changes = [
        change(1, Kind::Live, &[]),
        change(2, Kind::Outside, &[]),
        change(3, Kind::StopFirst, &[]),
        change(4, Kind::Live, &[]),
    ];
    let decision = decide(&input(Some("build-1"), &changes, None, &none));
    assert_eq!(decision.answer, Answer::Use("c2".into()));
    assert_eq!(decision.canary, None);

    // An agreed rollout answers stop-first to a lane, never to the lane table.
    let agreed = BTreeMap::from([(3, "lanes need a restart".to_string())]);
    let decision = decide(&input(Some("build-1"), &changes, None, &agreed));
    assert_eq!(
        decision.answer,
        Answer::StopFirst("lanes need a restart".into())
    );
    let decision = decide(&input(None, &changes, None, &agreed));
    assert_eq!(decision.answer, Answer::Use("c4".into()));
}

#[test]
fn the_first_lane_to_ask_becomes_the_canary_and_the_others_wait() {
    let none = BTreeMap::new();
    let changes = [change(1, Kind::Marked, &[]), change(2, Kind::Live, &[])];
    let first = decide(&input(Some("build-1"), &changes, None, &none));
    assert_eq!(first.answer, Answer::Use("c2".into()));
    let canary = first.canary.unwrap();
    assert_eq!((canary.seq, canary.lane.as_str()), (1, "build-1"));
    assert_eq!(canary.state, CanaryState::Probing);

    let other = decide(&input(Some("build-2"), &changes, Some(&canary), &none));
    assert_eq!(other.answer, Answer::Use("c0".into()));
    assert_eq!(other.canary, None);
    let again = decide(&input(Some("build-1"), &changes, Some(&canary), &none));
    assert_eq!(again.answer, Answer::Use("c2".into()));
    assert_eq!(again.canary, None);

    // Passed: every lane takes it. Held: no lane does.
    let mut passed = canary.clone();
    passed.state = CanaryState::Passed;
    let other = decide(&input(Some("build-2"), &changes, Some(&passed), &none));
    assert_eq!(other.answer, Answer::Use("c2".into()));
    let mut held = canary.clone();
    held.state = CanaryState::Held;
    let other = decide(&input(Some("build-2"), &changes, Some(&held), &none));
    assert_eq!(other.answer, Answer::Use("c0".into()));

    // A newer marked change moves the canary, with its count restarted.
    let newer = [
        change(1, Kind::Marked, &[]),
        change(2, Kind::Live, &[]),
        change(3, Kind::Marked, &[]),
    ];
    let mut probing = canary.clone();
    probing.passes = 1;
    let moved = decide(&input(Some("build-1"), &newer, Some(&probing), &none));
    assert_eq!(moved.answer, Answer::Use("c3".into()));
    let moved = moved.canary.unwrap();
    assert_eq!((moved.seq, moved.passes), (3, 0));
}

#[test]
fn one_lane_takes_marked_changes_with_no_canary() {
    let none = BTreeMap::new();
    let changes = [change(1, Kind::Marked, &[])];
    let mut asked = input(Some("build-1"), &changes, None, &none);
    asked.lanes = 1;
    let decision = decide(&asked);
    assert_eq!(decision.answer, Answer::Use("c1".into()));
    assert_eq!(decision.canary, None);
}

#[test]
fn a_lane_row_newer_than_the_fleet_is_the_base_and_automatic_off_bounds_the_walk() {
    let none = BTreeMap::new();
    let changes = [
        change(1, Kind::Live, &[]),
        change(2, Kind::Live, &[]),
        change(3, Kind::Live, &[]),
    ];
    let mut asked = input(Some("build-1"), &changes, None, &none);
    asked.lane_commit = Some(point(2));
    asked.automatic = false;
    assert_eq!(decide(&asked).answer, Answer::Use("c2".into()));
    asked.applied_upto = Some(3);
    assert_eq!(decide(&asked).answer, Answer::Use("c3".into()));
}

#[test]
fn the_lane_table_walks_only_lane_and_profile_inputs() {
    let none = BTreeMap::new();
    let profile = "profiles/desk/profile.toml";
    let changes = [
        change(
            1,
            Kind::StopFirst,
            &[("workflows/w/workflow.toml", PathClass::StopFirst)],
        ),
        change(2, Kind::Live, &[(profile, PathClass::Live)]),
        change(
            3,
            Kind::StopFirst,
            &[(
                "lanes/lanes.toml",
                PathClass::NeverSafe("lane files".into()),
            )],
        ),
        change(4, Kind::Live, &[(profile, PathClass::Live)]),
    ];
    assert_eq!(table_kind(&changes[0]), None);
    assert_eq!(table_kind(&changes[1]), Some(Kind::Live));
    assert_eq!(table_kind(&changes[2]), Some(Kind::StopFirst));
    let decision = decide(&input(None, &changes, None, &none));
    assert_eq!(decision.answer, Answer::Use("c2".into()));
}

#[test]
fn a_routing_change_declared_live_is_taken_and_an_unmarked_one_waits() {
    let table = "routing/routing.toml";
    let changes = [
        change(1, Kind::Live, &[(table, PathClass::Live)]),
        change(
            2,
            Kind::Live,
            &[("workflows/w/prompts/a.md", PathClass::Live)],
        ),
        change(3, Kind::StopFirst, &[(table, PathClass::StopFirst)]),
    ];
    assert_eq!(
        routing_commit(table, &point(0), Some(&point(0)), &changes, None, None),
        "c1"
    );
}
