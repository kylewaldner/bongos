use crate::pass::{Inputs, Line, Thresholds, WatcherState, finalize, pass};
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

const HOUR: i64 = 60 * MIN;

fn arrival(item: &str, value: &str, tasks: &[&str]) -> ArrivalEntry {
    ArrivalEntry {
        item: item.into(),
        label: format!("{item} label"),
        value: value.into(),
        reason: "nothing can finish it".into(),
        chain: vec!["one".into(), "two".into()],
        since: T0,
        tasks: tasks.iter().map(|s| s.to_string()).collect(),
    }
}

/// A snapshot `after` milliseconds past `T0`, the `since` of every arrival here.
fn snap_at(after: i64, arrivals: Vec<ArrivalEntry>) -> Snapshot {
    Snapshot {
        at: T0 + after,
        live: true,
        arrivals,
        ..Snapshot::default()
    }
}

fn stuck_a() -> Snapshot {
    Snapshot {
        owners: vec![Owner {
            task: "t-a".into(),
            lane: "l1".into(),
            state: OwnerState::Halted,
            since: T0 - 5 * HOUR,
        }],
        runs: vec![Run {
            id: "r1".into(),
            workflow: "ship".into(),
            lane: "l1".into(),
            lifecycle: Lifecycle::Halted,
            attention: Attention::Failure,
            ..Run::default()
        }],
        area_waits: vec![AreaWait {
            task: "t-b".into(),
            tag: "editor".into(),
            with: "t-a".into(),
            where_: "l2".into(),
        }],
        ..Snapshot::default()
    }
}

#[test]
fn starved_an_item_that_cannot_arrive_for_59_minutes_raises_nothing() {
    let mut state = WatcherState::default();
    let snap = snap_at(
        59 * MIN,
        vec![arrival("task:t-b", "cannot-arrive", &["t-b"])],
    );
    assert!(run_pass(&snap, &mut state).is_empty());
}

#[test]
fn starved_an_item_that_cannot_arrive_for_61_minutes_raises_exactly_one_line() {
    let mut state = WatcherState::default();
    let arrivals = vec![arrival("task:t-b", "cannot-arrive", &["t-b"])];
    assert!(run_pass(&snap_at(59 * MIN, arrivals.clone()), &mut state).is_empty());
    let lines = run_pass(&snap_at(61 * MIN, arrivals.clone()), &mut state);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = &lines[0];
    assert_eq!(line.key, "starved:task:t-b");
    assert_eq!(line.watcher, "starved");
    assert_eq!(line.target, Target::Project);
    assert_eq!(line.to, To::Person);
    assert_eq!(line.severity, Severity::Alert);
    for part in [
        "task:t-b label",
        "cannot arrive",
        "1 h 1 m",
        "nothing can finish it",
        "one -> two",
    ] {
        assert!(line.text.contains(part), "{part}: {}", line.text);
    }
    assert!(!line.text.contains("held by"), "{}", line.text);
    // Later passes inside the repeat window hold.
    assert!(run_pass(&snap_at(62 * MIN, arrivals.clone()), &mut state).is_empty());
    assert!(run_pass(&snap_at(90 * MIN, arrivals), &mut state).is_empty());
}

#[test]
fn starved_a_line_repeats_after_the_repeat_minutes_and_a_return_inside_the_window_is_again() {
    let th = Thresholds::default();
    let mut state = WatcherState::default();
    let arrivals = vec![arrival("task:t-b", "cannot-arrive", &["t-b"])];
    let first = run_pass(&snap_at(61 * MIN, arrivals.clone()), &mut state);
    let first = finalize(first, &mut state, &th, T0 + 61 * MIN);
    assert_eq!(first.len(), 1);
    assert!(!first[0].again);

    // A repeat_minutes later the line comes again, a new wake like any held condition.
    let repeat = run_pass(&snap_at(61 * MIN + 30 * MIN, arrivals.clone()), &mut state);
    assert_eq!(repeat.len(), 1, "{repeat:?}");
    let repeat = finalize(repeat, &mut state, &th, T0 + 91 * MIN);
    assert!(!repeat[0].again);

    // The condition clears and comes back inside the window: the line is `again`.
    assert!(run_pass(&snap_at(95 * MIN, vec![]), &mut state).is_empty());
    let back = run_pass(&snap_at(100 * MIN, arrivals), &mut state);
    assert_eq!(back.len(), 1, "{back:?}");
    let back = finalize(back, &mut state, &th, T0 + 100 * MIN);
    assert!(back[0].again);
}

#[test]
fn starved_a_new_episode_long_after_recovery_is_not_marked_again() {
    let th = Thresholds::default();
    let mut state = WatcherState::default();
    let arrivals = vec![arrival("task:t-b", "cannot-arrive", &["t-b"])];
    let first = run_pass(&snap_at(61 * MIN, arrivals.clone()), &mut state);
    let first = finalize(first, &mut state, &th, T0 + 61 * MIN);
    assert!(!first[0].text.contains("(again)"), "{}", first[0].text);

    // It recovers, and stays recovered past the repeat window.
    assert!(run_pass(&snap_at(70 * MIN, vec![]), &mut state).is_empty());
    assert!(run_pass(&snap_at(10 * HOUR, vec![]), &mut state).is_empty());
    assert!(state.last_woke.is_empty(), "{:?}", state.last_woke);

    // A new episode: starved again from a later `since`, with no "(again)".
    let mut later = arrival("task:t-b", "cannot-arrive", &["t-b"]);
    later.since = T0 + 11 * HOUR;
    let back = run_pass(&snap_at(12 * HOUR + MIN, vec![later]), &mut state);
    assert_eq!(back.len(), 1, "{back:?}");
    let back = finalize(back, &mut state, &th, T0 + 12 * HOUR + MIN);
    assert!(!back[0].again);
    assert!(!back[0].text.contains("(again)"), "{}", back[0].text);
}

#[test]
fn starved_a_will_arrive_item_never_raises() {
    let mut state = WatcherState::default();
    let snap = snap_at(
        48 * HOUR,
        vec![arrival("task:t-b", "will-arrive", &["t-b"])],
    );
    assert!(run_pass(&snap, &mut state).is_empty());
    assert!(state.debounce.is_empty());
}

fn needs_you_with(owner_estimate: Option<EstimateEntry>) -> Snapshot {
    let mut snap = stuck_a();
    // An active owner whose run is just running: the stuck watcher has nothing to say.
    snap.owners[0].state = OwnerState::Active;
    snap.runs[0].lifecycle = Lifecycle::Running;
    snap.runs[0].attention = Attention::None;
    snap.estimates = owner_estimate.into_iter().collect();
    snap
}

fn needs_you_at(base: &Snapshot, after: i64) -> Snapshot {
    Snapshot {
        arrivals: vec![arrival("task:t-a", "needs-you", &["t-a"])],
        at: T0 + after,
        ..base.clone()
    }
}

#[test]
fn starved_needs_you_uses_the_estimate_limit_when_there_is_one() {
    // 1 h 40 m plus 50 m = 2 h 30 m, shorter than the 4 h of `stuck_hold_hours`.
    let base = needs_you_with(Some(EstimateEntry {
        run: "r1".into(),
        estimate: 100 * MIN,
        margin: 50 * MIN,
        source: crate::estimate::EstimateSource::History { n: 12 },
        at: T0 - HOUR,
    }));
    let mut state = WatcherState::default();
    assert!(run_pass(&needs_you_at(&base, 149 * MIN), &mut state).is_empty());
    let lines = run_pass(&needs_you_at(&base, 151 * MIN), &mut state);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0].key, "starved:task:t-a");
    assert!(lines[0].text.contains("needs you"), "{}", lines[0].text);
}

#[test]
fn starved_needs_you_without_an_estimate_uses_the_stuck_hold_hours() {
    let base = needs_you_with(None);
    let mut state = WatcherState::default();
    assert!(run_pass(&needs_you_at(&base, 239 * MIN), &mut state).is_empty());
    assert_eq!(
        run_pass(&needs_you_at(&base, 241 * MIN), &mut state).len(),
        1
    );

    // The setting is the threshold.
    let mut hours = WatcherState::default();
    let th = Thresholds {
        stuck_hold_hours: 1,
        ..Thresholds::default()
    };
    let snap = needs_you_at(&base, 61 * MIN);
    let lines = pass(
        Builtin::Starved,
        &snap,
        &mut hours,
        &th,
        &Inputs::default(),
        snap.at,
    );
    assert_eq!(lines.len(), 1, "{lines:?}");
}

#[test]
fn starved_the_line_names_a_live_stuck_entry_of_a_task_on_the_chain() {
    let arrivals = vec![arrival("task:t-b", "cannot-arrive", &["t-b", "t-a"])];
    let with_stuck = Snapshot {
        arrivals,
        at: T0 + 61 * MIN,
        ..stuck_a()
    };
    let mut state = WatcherState::default();
    let lines = run_pass(&with_stuck, &mut state);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].text.contains("held by stuck:t-a:editor"),
        "{}",
        lines[0].text
    );

    // The same chain with no stuck entry reads complete without it.
    let mut quiet = with_stuck.clone();
    quiet.area_waits.clear();
    let lines = run_pass(&quiet, &mut WatcherState::default());
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(!lines[0].text.contains("stuck:"), "{}", lines[0].text);
}
