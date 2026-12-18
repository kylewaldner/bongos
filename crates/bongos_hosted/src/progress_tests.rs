//! Tests of the progress a hosted lane publishes and of the cancel record's name. The clock is
//! the `now` each call passes; nothing here reads the real time.

use std::collections::VecDeque;

use bongos_hosted_model::note::HostedRun;
use bongos_lanes_model::{
    NodeProgress, Progress, ProgressAttention, ProgressLifecycle, ProgressWait,
};

use crate::progress::{
    Begin, Outcome, ProgressSink, ProgressWriter, RunInput, WriteResult, build, cancel_name,
    cancel_requested,
};

const INTERVAL: u64 = 300;

fn running() -> RunInput {
    RunInput {
        lifecycle: ProgressLifecycle::Running,
        started_by: "lane".to_string(),
        started_at: Some(1_000),
        last_event_at: Some(2_000),
        nodes: vec![NodeProgress {
            key: "work".to_string(),
            attempt: Some(1),
            ..NodeProgress::default()
        }],
        ..RunInput::default()
    }
}

/// A sink that answers from a script (written when the script is empty) and keeps what it was
/// asked to write.
#[derive(Default)]
struct Sink {
    script: VecDeque<WriteResult>,
    asked: Vec<Progress>,
}

impl ProgressSink for Sink {
    fn write(&mut self, progress: &Progress) -> WriteResult {
        self.asked.push(progress.clone());
        self.script.pop_front().unwrap_or(WriteResult::Written)
    }
}

fn changed(phase: &str) -> Progress {
    build(&RunInput {
        phase: phase.to_string(),
        ..running()
    })
}

#[test]
fn a_changed_run_writes_once_per_interval() {
    let mut writer = ProgressWriter::new(INTERVAL);
    let mut sink = Sink::default();
    assert_eq!(
        writer.tick(0, Some(&changed("a")), &mut sink),
        Outcome::Written
    );
    // It changed at once, but the interval has not passed.
    assert_eq!(
        writer.tick(10, Some(&changed("b")), &mut sink),
        Outcome::NotDue
    );
    assert_eq!(
        writer.tick(INTERVAL - 1, Some(&changed("b")), &mut sink),
        Outcome::NotDue
    );
    assert_eq!(
        writer.tick(INTERVAL, Some(&changed("b")), &mut sink),
        Outcome::Written
    );
    assert_eq!(sink.asked, [changed("a"), changed("b")]);
}

#[test]
fn an_unchanged_run_writes_nothing_and_a_new_progress_at_alone_is_a_change() {
    let mut writer = ProgressWriter::new(INTERVAL);
    let mut sink = Sink::default();
    writer.tick(0, Some(&changed("a")), &mut sink);
    for now in [INTERVAL, 10 * INTERVAL] {
        assert_eq!(
            writer.tick(now, Some(&changed("a")), &mut sink),
            Outcome::Unchanged
        );
    }
    let mut later = changed("a");
    later.progress_at = Some(99_000);
    // A step finishing moves `progress_at` alone, and the overrun deadline reads it: it is
    // written, once the interval has passed, and then the same progress is unchanged again.
    assert_eq!(
        writer.tick(20 * INTERVAL, Some(&later), &mut sink),
        Outcome::Written
    );
    assert_eq!(
        writer.tick(30 * INTERVAL, Some(&later), &mut sink),
        Outcome::Unchanged
    );
    assert_eq!(sink.asked.len(), 2);
}

#[test]
fn no_live_run_writes_nothing_and_the_next_run_starts_from_nothing_written() {
    let mut writer = ProgressWriter::new(INTERVAL);
    let mut sink = Sink::default();
    assert_eq!(writer.tick(0, None, &mut sink), Outcome::NoRun);
    assert!(sink.asked.is_empty());
    writer.tick(1, Some(&changed("a")), &mut sink);
    assert_eq!(writer.tick(2, None, &mut sink), Outcome::NoRun);
    // The same progress of a new run is written at once: nothing is remembered across runs.
    assert_eq!(
        writer.tick(3, Some(&changed("a")), &mut sink),
        Outcome::Written
    );
    assert_eq!(sink.asked.len(), 2);
}

#[test]
fn under_a_spent_budget_the_write_is_skipped_and_the_next_tick_writes_the_newer_state() {
    let mut writer = ProgressWriter::new(INTERVAL);
    let mut sink = Sink {
        script: VecDeque::from([WriteResult::BudgetSpent]),
        ..Sink::default()
    };
    assert_eq!(
        writer.tick(0, Some(&changed("old")), &mut sink),
        Outcome::BudgetSpent
    );
    // Not queued, and not counted as a write: the next tick, well inside the interval, writes.
    assert_eq!(
        writer.tick(2, Some(&changed("newer")), &mut sink),
        Outcome::Written
    );
    assert_eq!(sink.asked, [changed("old"), changed("newer")]);
    assert_eq!(
        writer.tick(4, Some(&changed("newer")), &mut sink),
        Outcome::Unchanged
    );
}

#[test]
fn a_failed_write_is_dropped_and_the_next_tick_writes_the_newer_state() {
    let mut writer = ProgressWriter::new(INTERVAL);
    let mut sink = Sink {
        script: VecDeque::from([WriteResult::Failed(
            "the remote cannot be reached".to_string(),
        )]),
        ..Sink::default()
    };
    assert!(matches!(
        writer.tick(0, Some(&changed("old")), &mut sink),
        Outcome::Failed(_)
    ));
    assert_eq!(
        writer.tick(2, Some(&changed("newer")), &mut sink),
        Outcome::Written
    );
    assert_eq!(sink.asked.last(), Some(&changed("newer")));
    // A lane with no claim writes nothing and is offered again.
    let mut sink = Sink {
        script: VecDeque::from([WriteResult::NoClaim]),
        ..Sink::default()
    };
    let mut writer = ProgressWriter::new(INTERVAL);
    assert_eq!(
        writer.tick(0, Some(&changed("a")), &mut sink),
        Outcome::NoClaim
    );
    assert_eq!(
        writer.tick(1, Some(&changed("a")), &mut sink),
        Outcome::Written
    );
}

#[test]
fn a_write_in_flight_is_never_followed_by_a_second() {
    let mut writer = ProgressWriter::new(INTERVAL);
    let first = changed("a");
    let Begin::Write(asked) = writer.begin(0, Some(&first)) else {
        panic!("the first change is written");
    };
    assert_eq!(
        writer.begin(1, Some(&changed("b"))),
        Begin::Skip(Outcome::InFlight)
    );
    writer.finish(5, asked, &WriteResult::Written);
    assert_eq!(
        writer.begin(6, Some(&changed("b"))),
        Begin::Skip(Outcome::NotDue)
    );
}

#[test]
fn a_run_waiting_on_a_gate_or_a_pool_publishes_attention_since_and_waiting() {
    for (wait, word) in [
        (ProgressWait::Gate, "waiting on a gate"),
        (ProgressWait::Pool, "waiting on a pool"),
    ] {
        let input = RunInput {
            attention_since: Some(1_500),
            nodes: vec![NodeProgress {
                key: "review".to_string(),
                waiting: wait,
                ..NodeProgress::default()
            }],
            ..running()
        };
        let progress = build(&input);
        assert_eq!(progress.attention, ProgressAttention::Waiting);
        assert_eq!(progress.attention_since, Some(1_500));
        assert_eq!(progress.nodes[0].waiting, wait);
        assert_eq!(progress.phase, word);
        // Without a time from the run log, its last event is when the wait began.
        let progress = build(&RunInput {
            attention_since: None,
            ..input
        });
        assert_eq!(progress.attention_since, Some(2_000));
    }
}

#[test]
fn a_run_with_nothing_to_wait_for_publishes_no_attention() {
    let progress = build(&RunInput {
        attention_since: Some(1_500),
        ..running()
    });
    assert_eq!(progress.attention, ProgressAttention::None);
    assert_eq!(progress.attention_since, None);
    assert_eq!(progress.phase, "");
}

#[test]
fn a_heal_run_publishes_started_by() {
    let progress = build(&RunInput {
        started_by: "healer".to_string(),
        ..running()
    });
    assert_eq!(progress.started_by, "healer");
    assert_eq!(build(&running()).started_by, "lane");
}

#[test]
fn the_build_carries_the_fields_the_watchers_read() {
    let progress = build(&RunInput {
        test_mode: true,
        checked: true,
        progress_at: Some(1_800),
        time_limit_at: Some(9_000),
        branch_tip: Some("abc123".to_string()),
        nodes: vec![
            NodeProgress {
                key: "b".to_string(),
                ..NodeProgress::default()
            },
            NodeProgress {
                key: "a".to_string(),
                ..NodeProgress::default()
            },
        ],
        ..running()
    });
    assert!(progress.test_mode && progress.checked);
    assert_eq!(
        (
            progress.started_at,
            progress.progress_at,
            progress.last_event_at
        ),
        (Some(1_000), Some(1_800), Some(2_000))
    );
    assert_eq!(progress.time_limit_at, Some(9_000));
    assert_eq!(progress.branch_tip.as_deref(), Some("abc123"));
    let keys: Vec<&str> = progress
        .nodes
        .iter()
        .map(|node| node.key.as_str())
        .collect();
    assert_eq!(keys, ["a", "b"], "nodes are sorted by key");
}

fn hosted(id: &str) -> HostedRun {
    HostedRun {
        run_id: id.to_string(),
        attempt: 1,
        url: format!("https://example.invalid/runs/{id}"),
    }
}

#[test]
fn a_cancel_record_is_read_by_the_name_of_this_jobs_run_only() {
    assert_eq!(cancel_name("6502"), "cancel-6502");
    // A record of another run id exists; this job's name is not it.
    let existing = ["cancel-7"];
    let found =
        |run: &HostedRun| cancel_requested(Some(run), |name| Ok(existing.contains(&name))).unwrap();
    assert!(!found(&hosted("6502")));
    assert!(found(&hosted("7")));
    // No run identity: no record is asked for.
    assert!(!cancel_requested(None, |_| panic!("asked for a record")).unwrap());
    assert_eq!(
        cancel_requested(Some(&hosted("7")), |_| Err("unreachable".to_string())),
        Err("unreachable".to_string())
    );
}
