use super::*;
use crate::clock::FakeClock;

fn event(source: Source, kind: Option<&str>, n: usize) -> Event {
    Event {
        source,
        kind: kind.map(str::to_string),
        title: format!("title {n}"),
        body: format!("body {n}"),
        target: Some(Target::Run(format!("r{n}"))),
        key: format!("k{n}"),
    }
}

#[test]
fn five_inbox_events_collapse_at_deadline() {
    let clock = FakeClock::new();
    let mut burst = Burst::new();
    for n in 0..5 {
        burst.push(event(Source::Inbox, None, n), clock.elapsed());
        clock.advance(Duration::from_millis(500));
    }
    // 2.5 s elapsed since the first push.
    assert!(burst.due(clock.elapsed(), false).is_empty());
    clock.advance(Duration::from_millis(500));
    let out = burst.due(clock.elapsed(), true);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].body(), "5 new inbox items");
    assert_eq!(out[0].title(), "bongos");
    assert_eq!(out[0].target(), Some(&Target::Inbox));
    assert!(out[0].sound());
    assert!(burst.due(clock.elapsed(), true).is_empty());
    assert_eq!(burst.next_deadline(), None);
}

#[test]
fn single_event_is_unchanged() {
    let clock = FakeClock::new();
    let mut burst = Burst::new();
    let e = event(Source::Runs, Some("run-finished"), 1);
    burst.push(e.clone(), clock.elapsed());
    assert!(burst.due(clock.elapsed(), false).is_empty());
    clock.advance(BURST_WINDOW);
    assert_eq!(
        burst.due(clock.elapsed(), false),
        vec![Notification::from_event(&e, false)]
    );
}

#[test]
fn sources_never_merge() {
    let clock = FakeClock::new();
    let mut burst = Burst::new();
    burst.push(event(Source::Runs, None, 1), clock.elapsed());
    burst.push(event(Source::Inbox, None, 2), clock.elapsed());
    burst.push(event(Source::Inbox, None, 3), clock.elapsed());
    clock.advance(BURST_WINDOW);
    let out = burst.due(clock.elapsed(), false);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].body(), "2 new inbox items");
    assert_eq!(out[1].body(), "body 1");
}

#[test]
fn lane_gates_summary() {
    let clock = FakeClock::new();
    let mut burst = Burst::new();
    for n in 0..3 {
        burst.push(event(Source::LaneGates, None, n), clock.elapsed());
    }
    clock.advance(BURST_WINDOW);
    let out = burst.due(clock.elapsed(), false);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].body(), "3 lanes need you");
    assert_eq!(out[0].target(), Some(&Target::Lanes));
}

#[test]
fn runs_summary_counts_failures() {
    let clock = FakeClock::new();
    let mut burst = Burst::new();
    burst.push(event(Source::Runs, Some("run-failed"), 0), clock.elapsed());
    for n in 1..4 {
        burst.push(
            event(Source::Runs, Some("run-finished"), n),
            clock.elapsed(),
        );
    }
    clock.advance(BURST_WINDOW);
    let out = burst.due(clock.elapsed(), false);
    assert_eq!(out[0].body(), "4 runs finished, 1 failed");
    assert_eq!(out[0].target(), None);

    burst.push(
        event(Source::Runs, Some("run_finished"), 0),
        clock.elapsed(),
    );
    burst.push(
        event(Source::Runs, Some("run_finished"), 1),
        clock.elapsed(),
    );
    clock.advance(BURST_WINDOW);
    assert_eq!(
        burst.due(clock.elapsed(), false)[0].body(),
        "2 runs finished"
    );
}

#[test]
fn empty_burst_has_nothing() {
    let mut burst = Burst::new();
    assert!(burst.due(Duration::from_secs(100), false).is_empty());
    assert_eq!(burst.next_deadline(), None);
}

#[test]
fn next_deadline_is_earliest_open() {
    let mut burst = Burst::new();
    burst.push(event(Source::Runs, None, 0), Duration::from_secs(10));
    assert_eq!(burst.next_deadline(), Some(Duration::from_secs(13)));
    burst.push(event(Source::Inbox, None, 1), Duration::from_secs(11));
    burst.push(event(Source::Runs, None, 2), Duration::from_secs(12));
    assert_eq!(burst.next_deadline(), Some(Duration::from_secs(13)));
    assert_eq!(burst.due(Duration::from_secs(13), false).len(), 1);
    assert_eq!(burst.next_deadline(), Some(Duration::from_secs(14)));
}
