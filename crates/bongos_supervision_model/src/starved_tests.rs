use crate::pass::{Inputs, Line, Thresholds, WatcherState, pass};
use crate::snapshot::*;
use crate::watchers::{Builtin, Severity, Target, To};

/// The clock of every test: nothing here reads the system time, and every date is an offset.
const T0: Timestamp = 1_900_000_000_000;
const MIN: i64 = 60_000;

fn cycle(key: &str, chain: &[&str], breakers: &[&str]) -> CycleEntry {
    CycleEntry {
        key: key.into(),
        chain: chain.iter().map(|s| s.to_string()).collect(),
        breakers: breakers.iter().map(|s| s.to_string()).collect(),
    }
}

fn snap(at: Timestamp, cycles: Vec<CycleEntry>) -> Snapshot {
    Snapshot {
        at,
        live: true,
        cycles,
        ..Snapshot::default()
    }
}

fn run_pass(snap: &Snapshot, state: &mut WatcherState) -> Vec<Line> {
    pass(
        Builtin::Starved,
        snap,
        state,
        &Thresholds::default(),
        &Inputs::default(),
        snap.at,
    )
}

fn ab() -> Vec<CycleEntry> {
    vec![cycle("a-b", &["t-a", "t-b", "t-a"], &["drop t-a"])]
}

#[test]
fn starved_one_sighting_of_a_cycle_raises_nothing() {
    let mut state = WatcherState::default();
    assert!(run_pass(&snap(T0, ab()), &mut state).is_empty());
}

#[test]
fn starved_two_consecutive_snapshots_raise_exactly_one_line() {
    let mut state = WatcherState::default();
    run_pass(&snap(T0, ab()), &mut state);
    let lines = run_pass(&snap(T0 + MIN, ab()), &mut state);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = &lines[0];
    assert_eq!(line.key, "cycle:a-b");
    assert_eq!(line.watcher, "starved");
    assert_eq!(line.target, Target::Project);
    assert_eq!(line.to, To::Person);
    assert_eq!(line.severity, Severity::Alert);
}

#[test]
fn starved_the_same_snapshot_twice_is_one_sighting() {
    let mut state = WatcherState::default();
    run_pass(&snap(T0, ab()), &mut state);
    assert!(run_pass(&snap(T0, ab()), &mut state).is_empty());
}

#[test]
fn starved_a_third_consecutive_snapshot_raises_nothing() {
    let mut state = WatcherState::default();
    run_pass(&snap(T0, ab()), &mut state);
    assert_eq!(run_pass(&snap(T0 + MIN, ab()), &mut state).len(), 1);
    assert!(run_pass(&snap(T0 + 2 * MIN, ab()), &mut state).is_empty());
    assert!(run_pass(&snap(T0 + 3 * MIN, ab()), &mut state).is_empty());
}

#[test]
fn starved_a_cycle_gone_and_back_raises_again_after_two_sightings() {
    let mut state = WatcherState::default();
    run_pass(&snap(T0, ab()), &mut state);
    assert_eq!(run_pass(&snap(T0 + MIN, ab()), &mut state).len(), 1);
    assert!(run_pass(&snap(T0 + 2 * MIN, vec![]), &mut state).is_empty());
    assert!(run_pass(&snap(T0 + 3 * MIN, ab()), &mut state).is_empty());
    assert_eq!(run_pass(&snap(T0 + 4 * MIN, ab()), &mut state).len(), 1);
}

#[test]
fn starved_the_text_lists_only_that_cycles_breakers() {
    let both = vec![
        cycle("a-b", &["t-a", "t-b", "t-a"], &["drop t-a"]),
        cycle("c-d", &["t-c", "t-d", "t-c"], &["drop t-c"]),
    ];
    let mut state = WatcherState::default();
    run_pass(&snap(T0, both.clone()), &mut state);
    let lines = run_pass(&snap(T0 + MIN, both), &mut state);
    assert_eq!(lines.len(), 2, "{lines:?}");
    let ab = lines.iter().find(|l| l.key == "cycle:a-b").unwrap();
    assert!(ab.text.contains("t-a -> t-b -> t-a"), "{}", ab.text);
    assert!(ab.text.contains("drop t-a"), "{}", ab.text);
    assert!(
        !ab.text.contains("t-c") && !ab.text.contains("t-d"),
        "{}",
        ab.text
    );
    let cd = lines.iter().find(|l| l.key == "cycle:c-d").unwrap();
    assert!(
        cd.text.contains("drop t-c") && !cd.text.contains("drop t-a"),
        "{}",
        cd.text
    );
}

#[test]
fn starved_empty_cycles_raise_nothing_and_clear_the_held_state() {
    let mut state = WatcherState::default();
    assert!(run_pass(&snap(T0, vec![]), &mut state).is_empty());
    run_pass(&snap(T0 + MIN, ab()), &mut state);
    assert!(run_pass(&snap(T0 + 2 * MIN, vec![]), &mut state).is_empty());
    assert!(state.cycles_seen.is_empty());
}
