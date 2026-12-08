use std::collections::BTreeSet;

use crate::estimate::{
    Estimate, EstimateParams, EstimateSource, HistoryJob, counts, dismissed_key, dismissed_runs,
    estimate,
};
use crate::pass::{Inputs, Line, Thresholds, WatcherState, finalize, pass};
use crate::snapshot::*;
use crate::stuck::{StuckAction, entries, exempt_entry, locate, offer, parse_key};
use crate::watchers::{Builtin, To};

/// The clock of every test: nothing here reads the system time, and every date is an offset.
const NOW: Timestamp = 1_900_000_000_000;
const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;

fn th() -> Thresholds {
    Thresholds {
        debounce_seconds: 60,
        repeat_minutes: 30,
        stuck_hold_hours: 4,
        long_hours: 4,
        ..Thresholds::default()
    }
}

fn job(run: &str, minutes: i64, ended_ago: i64) -> HistoryJob {
    HistoryJob {
        run: run.into(),
        workflow: "ship".into(),
        lane_kind: Some("build".into()),
        started: NOW - ended_ago * MIN - minutes * MIN,
        ended: Some(NOW - ended_ago * MIN),
        succeeded: true,
        test_mode: false,
    }
}

fn jobs_of(walls: &[i64]) -> Vec<HistoryJob> {
    walls
        .iter()
        .enumerate()
        .map(|(n, minutes)| job(&format!("j{n}"), *minutes, 10 + n as i64))
        .collect()
}

fn est(jobs: &[HistoryJob]) -> Estimate {
    estimate(
        jobs,
        "ship",
        Some("build"),
        &BTreeSet::new(),
        &EstimateParams::default(),
        NOW,
    )
}

#[test]
fn twelve_earlier_jobs_give_the_median_and_the_larger_margin() {
    // Ten jobs of 100 minutes and two of 300: the median is 100, the 90th percentile 300, so the
    // spread (200) is larger than half the median (50).
    let mut walls = vec![100; 10];
    walls.extend([300, 300]);
    let wide = est(&jobs_of(&walls));
    assert_eq!(wide.estimate, 100 * MIN);
    assert_eq!(wide.margin, 200 * MIN);
    assert_eq!(wide.source, EstimateSource::History { n: 12 });
    assert_eq!(wide.at, NOW);
    assert_eq!(wide.limit(), Some(300 * MIN));

    // All alike: the margin is 50 percent of the median.
    let flat = est(&jobs_of(&[100; 12]));
    assert_eq!((flat.estimate, flat.margin), (100 * MIN, 50 * MIN));
}

#[test]
fn two_earlier_jobs_give_the_fallback() {
    let fallback = est(&jobs_of(&[100, 100]));
    assert_eq!(fallback.source, EstimateSource::Fallback);
    assert_eq!(fallback.limit(), None);
    assert!(!fallback.has_history());
    // The minimum is a setting.
    let two = estimate(
        &jobs_of(&[100, 100]),
        "ship",
        Some("build"),
        &BTreeSet::new(),
        &EstimateParams {
            min_jobs: 2,
            ..EstimateParams::default()
        },
        NOW,
    );
    assert_eq!(two.source, EstimateSource::History { n: 2 });
}

#[test]
fn the_estimate_reads_the_last_jobs_of_the_same_workflow_and_lane_kind() {
    let mut jobs = jobs_of(&[100; 3]);
    // Older jobs beyond the history of 3 are not read.
    jobs.extend((0..5).map(|n| job(&format!("old{n}"), 900, 1000 + n)));
    // Another workflow, another lane kind, a test-mode job and a running job are left out.
    let mut other = job("other", 5, 20);
    other.workflow = "review".into();
    let mut kind = job("kind", 5, 21);
    kind.lane_kind = Some("docs".into());
    let mut test = job("test", 5, 22);
    test.test_mode = true;
    let mut running = job("running", 5, 23);
    running.ended = None;
    jobs.extend([other, kind, test, running]);
    let got = estimate(
        &jobs,
        "ship",
        Some("build"),
        &BTreeSet::new(),
        &EstimateParams {
            history: 3,
            ..EstimateParams::default()
        },
        NOW,
    );
    assert_eq!(got.estimate, 100 * MIN);
    assert_eq!(got.source, EstimateSource::History { n: 3 });
    // A hand-started run (no lane kind) reads the jobs of every lane kind.
    let any = estimate(
        &jobs,
        "ship",
        None,
        &BTreeSet::new(),
        &EstimateParams::default(),
        NOW,
    );
    assert!(any.has_history());
}

#[test]
fn a_dismissed_run_counts_only_when_it_succeeded() {
    let rows = [
        dismissed_key("slow"),
        "supervision/estimate/slow".to_string(),
    ];
    let dismissed = dismissed_runs(rows.iter().map(String::as_str));
    assert_eq!(dismissed, BTreeSet::from(["slow".to_string()]));
    let mut failed = job("slow", 900, 5);
    failed.succeeded = false;
    assert!(!counts(&failed, &dismissed));
    assert!(counts(&failed, &BTreeSet::new()));
    let mut succeeded = job("slow", 900, 5);
    assert!(counts(&succeeded, &dismissed));
    succeeded.test_mode = true;
    assert!(!counts(&succeeded, &dismissed));
    // Through the estimate: the dismissed failure leaves the history.
    let mut jobs = jobs_of(&[100; 3]);
    jobs.push(failed);
    let with = |dismissed: &BTreeSet<String>| {
        estimate(
            &jobs,
            "ship",
            Some("build"),
            dismissed,
            &EstimateParams::default(),
            NOW,
        )
    };
    assert_eq!(
        with(&BTreeSet::new()).source,
        EstimateSource::History { n: 4 }
    );
    assert_eq!(with(&dismissed).source, EstimateSource::History { n: 3 });
}

#[test]
fn an_estimate_row_round_trips() {
    let row = est(&jobs_of(&[100; 12]));
    assert_eq!(Estimate::from_json(&row.to_json()), Ok(row));
    let fallback = est(&[]);
    assert_eq!(Estimate::from_json(&fallback.to_json()), Ok(fallback));
}

fn owner(task: &str, lane: &str, state: OwnerState, since_ago: i64) -> Owner {
    Owner {
        task: task.into(),
        lane: lane.into(),
        state,
        since: NOW - since_ago,
    }
}

fn run(id: &str, lane: &str, lifecycle: Lifecycle, attention: Attention) -> Run {
    Run {
        id: id.into(),
        workflow: "ship".into(),
        lane: lane.into(),
        lifecycle,
        attention,
        ..Run::default()
    }
}

fn area_wait(task: &str, tag: &str, with: &str) -> AreaWait {
    AreaWait {
        task: task.into(),
        tag: tag.into(),
        with: with.into(),
        where_: "l2".into(),
    }
}

fn estimate_entry(
    run: &str,
    estimate: i64,
    margin: i64,
    n: u32,
    started_ago: i64,
) -> EstimateEntry {
    EstimateEntry {
        run: run.into(),
        estimate,
        margin,
        source: EstimateSource::History { n },
        at: NOW - started_ago,
    }
}

/// A halted task `t-a` that keeps the area `editor` while `t-b` waits for it.
fn halted_holder(stuck_for: i64) -> Snapshot {
    Snapshot {
        at: NOW,
        live: true,
        owners: vec![owner("t-a", "l1", OwnerState::Halted, stuck_for)],
        runs: vec![run("r1", "l1", Lifecycle::Halted, Attention::Failure)],
        area_waits: vec![area_wait("t-b", "editor", "t-a")],
        ..Snapshot::default()
    }
}

fn fire(snap: &Snapshot, state: &mut WatcherState, at: Timestamp) -> Vec<Line> {
    // The first sighting holds; one a debounce later fires.
    pass(
        Builtin::StuckHolder,
        snap,
        state,
        &th(),
        &Inputs::default(),
        at,
    );
    pass(
        Builtin::StuckHolder,
        snap,
        state,
        &th(),
        &Inputs::default(),
        at + 61_000,
    )
}

#[test]
fn a_halted_holder_past_its_estimate_plus_margin_raises_one_alert_and_a_repeat_is_again() {
    let mut snap = halted_holder(5 * HOUR);
    // The job ran 1 h 40 m plus 50 m = 2 h 30 m from 12 earlier jobs; it started 4 h ago.
    snap.estimates = vec![estimate_entry("r1", 100 * MIN, 50 * MIN, 12, 4 * HOUR)];
    let mut state = WatcherState::default();
    let lines = fire(&snap, &mut state, NOW);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = &lines[0];
    assert_eq!(line.key, "stuck:t-a:editor");
    assert_eq!(line.to, To::Person);
    assert_eq!(line.watcher, "stuck-holder");
    for part in [
        "t-a",
        "l1",
        "halted",
        "area editor",
        "t-b wait",
        "estimate 1 h 40 m plus 50 m from 12 earlier jobs",
        "5 h",
    ] {
        assert!(line.text.contains(part), "{part}: {}", line.text);
    }
    let first = finalize(lines, &mut state, &th(), NOW + 61_000);
    assert!(!first[0].again);

    // The condition clears and comes back inside the repeat window: the alert is `again`.
    let mut quiet = snap.clone();
    quiet.area_waits.clear();
    pass(
        Builtin::StuckHolder,
        &quiet,
        &mut state,
        &th(),
        &Inputs::default(),
        NOW + 5 * MIN,
    );
    let back = fire(&snap, &mut state, NOW + 10 * MIN);
    assert_eq!(back.len(), 1);
    let again = finalize(back, &mut state, &th(), NOW + 11 * MIN);
    assert!(again[0].again);
    assert_eq!(again[0].seq, 2);
}

#[test]
fn a_halted_holder_inside_its_estimate_plus_margin_raises_nothing() {
    let mut snap = halted_holder(5 * HOUR);
    // Started 2 h ago, limit 2 h 30 m.
    snap.estimates = vec![estimate_entry("r1", 100 * MIN, 50 * MIN, 12, 2 * HOUR)];
    assert!(fire(&snap, &mut WatcherState::default(), NOW).is_empty());
}

#[test]
fn with_no_estimate_a_holder_waits_for_the_stuck_hold_hours() {
    let mut state = WatcherState::default();
    // Stuck 3 h 59 m: not yet.
    let early = halted_holder(4 * HOUR - MIN);
    assert!(fire(&early, &mut state, NOW).is_empty());
    // Stuck 4 h: reported, with the setting named as the source.
    let late = halted_holder(4 * HOUR);
    let lines = fire(&late, &mut WatcherState::default(), NOW);
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0]
            .text
            .contains("no estimate: watch.stuck_hold_hours 4 h"),
        "{}",
        lines[0].text
    );
    // A Fallback row is the same as none.
    let mut fallback = halted_holder(4 * HOUR);
    fallback.estimates = vec![EstimateEntry {
        run: "r1".into(),
        source: EstimateSource::Fallback,
        at: NOW - 100 * HOUR,
        ..EstimateEntry::default()
    }];
    assert_eq!(fire(&fallback, &mut WatcherState::default(), NOW).len(), 1);
    // The threshold key of the declaration sets the hours.
    let longer = th().with_overrides(
        Builtin::StuckHolder,
        &[("hours".to_string(), 6.0)].into_iter().collect(),
    );
    assert_eq!(longer.stuck_hold_hours, 6);
}

#[test]
fn a_run_held_at_a_gate_keeping_its_job_pool_raises_one_line_naming_the_pool() {
    let mut gate = run("r2", "l2", Lifecycle::Running, Attention::Waiting);
    gate.attention_since = Some(NOW - 5 * HOUR);
    let snap = Snapshot {
        at: NOW,
        owners: vec![owner("t-c", "l2", OwnerState::Active, 9 * HOUR)],
        runs: vec![gate],
        holds: vec![
            Hold {
                pool: "gpu".into(),
                holder: "r2".into(),
                level: HoldLevel::Job,
                since: NOW - 6 * HOUR,
                waiters: vec!["r9".into()],
            },
            // A node-level hold, a hold nobody waits for and another run's hold are not lines.
            Hold {
                pool: "net".into(),
                holder: "r2".into(),
                level: HoldLevel::Node,
                waiters: vec!["r9".into()],
                ..Hold::default()
            },
            Hold {
                pool: "disk".into(),
                holder: "r2".into(),
                level: HoldLevel::Run,
                ..Hold::default()
            },
            Hold {
                pool: "gpu2".into(),
                holder: "r7".into(),
                level: HoldLevel::Job,
                waiters: vec!["r9".into()],
                ..Hold::default()
            },
        ],
        holds_too_long: vec![HoldTooLong {
            pool: "gpu".into(),
            holder: "r2".into(),
            held: 2 * HOUR,
        }],
        ..Snapshot::default()
    };
    let lines = fire(&snap, &mut WatcherState::default(), NOW);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0].key, "stuck:t-c:gpu");
    assert_eq!(lines[0].target, crate::watchers::Target::Run("r2".into()));
    assert!(
        lines[0].text.contains("waiting on you"),
        "{}",
        lines[0].text
    );
    assert!(lines[0].text.contains("pool gpu"), "{}", lines[0].text);
    assert!(lines[0].text.contains("r9 wait"), "{}", lines[0].text);
    assert!(
        lines[0].text.contains("over max_hold 2 h"),
        "{}",
        lines[0].text
    );
    // Without the `HoldTooLong` the text has no such part.
    let mut plain = snap.clone();
    plain.holds_too_long.clear();
    let lines = fire(&plain, &mut WatcherState::default(), NOW);
    assert!(!lines[0].text.contains("max_hold"));
}

#[test]
fn a_run_parked_on_a_prerequisite_is_stuck_since_its_attention_began() {
    let mut parked = run("r3", "l3", Lifecycle::Running, Attention::Prerequisite);
    parked.attention_since = Some(NOW - 5 * HOUR);
    let snap = Snapshot {
        owners: vec![owner("t-d", "l3", OwnerState::Active, 20 * HOUR)],
        runs: vec![parked],
        area_waits: vec![area_wait("t-e", "docs", "t-d")],
        ..Snapshot::default()
    };
    let found = entries(&snap, 4, NOW);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].stuck_since, NOW - 5 * HOUR);
    assert!(found[0].over);
}

#[test]
fn a_working_holder_a_stopped_owner_and_a_stuck_owner_nobody_waits_for_raise_none() {
    let snap = Snapshot {
        at: NOW,
        owners: vec![
            owner("t-work", "l1", OwnerState::Active, 9 * HOUR),
            owner("t-stop", "l2", OwnerState::Stopped, 9 * HOUR),
            owner("t-alone", "l3", OwnerState::Halted, 9 * HOUR),
        ],
        runs: vec![
            run("r1", "l1", Lifecycle::Running, Attention::None),
            run("r3", "l3", Lifecycle::Halted, Attention::Failure),
        ],
        area_waits: vec![
            area_wait("t-b", "editor", "t-work"),
            area_wait("t-b", "build", "t-stop"),
        ],
        holds: vec![Hold {
            pool: "gpu".into(),
            holder: "r1".into(),
            level: HoldLevel::Job,
            waiters: vec!["r9".into()],
            ..Hold::default()
        }],
        ..Snapshot::default()
    };
    assert!(fire(&snap, &mut WatcherState::default(), NOW).is_empty());
}

#[test]
fn a_run_that_owns_a_live_stuck_holder_line_raises_no_waiting_too_long_line() {
    let mut snap = halted_holder(5 * HOUR);
    snap.waits = vec![
        Wait {
            run: "r1".into(),
            reason: "environment".into(),
            since: NOW - 7 * HOUR,
            long: true,
        },
        Wait {
            run: "r8".into(),
            reason: "environment".into(),
            since: NOW - 7 * HOUR,
            long: true,
        },
    ];
    let long = |snap: &Snapshot| {
        pass(
            Builtin::WaitingTooLong,
            snap,
            &mut WatcherState::default(),
            &th(),
            &Inputs::default(),
            NOW,
        )
    };
    let lines = long(&snap);
    let keys: Vec<_> = lines.iter().map(|line| line.key.as_str()).collect();
    assert_eq!(keys, ["waiting:environment:r8"]);
    // With nobody waiting for the holder the line is not live and the wait is reported.
    snap.area_waits.clear();
    assert_eq!(long(&snap).len(), 2);
}

#[test]
fn the_watcher_changes_nothing_but_its_own_debounce_state() {
    let snap = halted_holder(5 * HOUR);
    let before = snap.clone();
    let mut state = WatcherState::default();
    fire(&snap, &mut state, NOW);
    assert_eq!(snap, before);
    let kinds: Vec<_> = state.debounce.keys().map(String::as_str).collect();
    assert_eq!(kinds, ["stuck:t-a:editor@r1"]);
    assert!(state.halts_seen.is_empty() && state.queues_seen.is_empty());
}

#[test]
fn an_area_line_offers_drop_and_the_exempt_change_and_adopt_only_for_halted() {
    let snap = halted_holder(5 * HOUR);
    let entry = locate(&snap, "t-a", "editor").unwrap();
    let actions = offer(&entry);
    assert_eq!(
        actions,
        vec![
            StuckAction::TaskDrop { task: "t-a".into() },
            StuckAction::Exempt {
                tag: "editor".into(),
                tasks: vec!["t-a".into(), "t-b".into()],
            },
            StuckAction::LanesAdopt { task: "t-a".into() },
        ]
    );
    let names: Vec<_> = actions.iter().map(StuckAction::command).collect();
    assert_eq!(
        names,
        ["task: drop", "[[exempt]] in the lane table", "lanes: adopt"]
    );
    assert!(actions[2].label().contains("still waits until it finishes"));
    assert_eq!(actions[2].keys(), Some("C-c f L o"));

    // A holder that waits on you is not adoptable: no adopt.
    let mut gate = run("r1", "l1", Lifecycle::Running, Attention::Waiting);
    gate.attention_since = Some(NOW - 5 * HOUR);
    let waiting = Snapshot {
        owners: vec![owner("t-a", "l1", OwnerState::Active, 6 * HOUR)],
        runs: vec![gate],
        area_waits: vec![area_wait("t-b", "editor", "t-a")],
        ..Snapshot::default()
    };
    let actions = offer(&locate(&waiting, "t-a", "editor").unwrap());
    let names: Vec<_> = actions.iter().map(StuckAction::command).collect();
    assert_eq!(names, ["task: drop", "[[exempt]] in the lane table"]);
}

#[test]
fn a_pool_line_offers_release_and_cancel() {
    let mut gate = run("r2", "l2", Lifecycle::Running, Attention::Waiting);
    gate.attention_since = Some(NOW - 5 * HOUR);
    let snap = Snapshot {
        owners: vec![owner("t-c", "l2", OwnerState::Active, 9 * HOUR)],
        runs: vec![gate],
        holds: vec![Hold {
            pool: "gpu".into(),
            holder: "r2".into(),
            level: HoldLevel::Job,
            waiters: vec!["r9".into()],
            ..Hold::default()
        }],
        ..Snapshot::default()
    };
    let actions = offer(&locate(&snap, "t-c", "gpu").unwrap());
    assert_eq!(
        actions,
        vec![
            StuckAction::PoolRelease { pool: "gpu".into() },
            StuckAction::WorkflowCancel { run: "r2".into() },
        ]
    );
    assert_eq!(actions[0].keys(), Some("C-c f L z"));
    assert_eq!(actions[1].keys(), Some("C-c f k"));
    assert!(locate(&snap, "t-c", "nothing").is_none());
}

#[test]
fn a_line_key_parses_and_the_exempt_entry_is_a_valid_table_addition() {
    assert_eq!(parse_key("stuck:t-a:editor"), Some(("t-a", "editor")));
    assert_eq!(parse_key("halt:lane:1"), None);
    let text = exempt_entry(
        "schema = 1\n\n[[kind]]\nname = \"build\"\n",
        &["t-a".to_string(), "t-b".to_string()],
    );
    assert_eq!(
        text,
        "schema = 1\n\n[[kind]]\nname = \"build\"\n\n[[exempt]]\ntasks = [\"t-a\", \"t-b\"]\n"
    );
    let table: toml::Table = text.parse().unwrap();
    assert_eq!(table["exempt"].as_array().unwrap().len(), 1);
}

#[test]
fn older_snapshots_without_the_stuck_fields_parse() {
    let old = r#"{"schema":"watch-snapshot 1","at":5,"runs":[{"id":"r","workflow":"w"}]}"#;
    let snap = Snapshot::from_json(old).unwrap();
    assert!(snap.owners.is_empty() && snap.estimates.is_empty());
    assert_eq!(snap.runs[0].attention_since, None);
    let mut full = halted_holder(HOUR);
    full.estimates = vec![estimate_entry("r1", 1, 2, 3, 4)];
    full.holds_too_long = vec![HoldTooLong::default()];
    assert_eq!(Snapshot::from_json(&full.to_json()).unwrap(), full);
}
