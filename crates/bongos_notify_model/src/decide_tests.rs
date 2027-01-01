use super::*;
use crate::clock::FakeClock;

fn event(source: Source, kind: Option<&str>) -> Event {
    Event {
        source,
        kind: kind.map(str::to_string),
        title: "t".into(),
        body: "b".into(),
        target: None,
        key: "k".into(),
    }
}

fn on() -> Policy {
    Policy {
        enabled: true,
        lane_gates: true,
        inbox: true,
        runs: true,
        ..Policy::default()
    }
}

const ALL: [Source; 3] = [Source::Inbox, Source::LaneGates, Source::Runs];

#[test]
fn default_policy_is_fresh_install() {
    let p = Policy::default();
    assert!(!p.enabled && p.lane_gates && !p.inbox && !p.runs && !p.sound && !p.when_focused);
    assert!(p.inbox_kinds.kind_enabled("decision-default"));
}

#[test]
fn master_off_drops_every_source() {
    let policy = Policy {
        enabled: false,
        ..on()
    };
    for source in ALL {
        for presence in [
            Presence::Detached,
            Presence::Window { focused: false },
            Presence::Host { window_clients: 2 },
        ] {
            assert_eq!(
                decide(&policy, &event(source, None), presence),
                Decision::Drop(Why::Off)
            );
        }
    }
}

#[test]
fn source_off_drops_only_that_source() {
    let policy = Policy {
        runs: false,
        ..on()
    };
    assert_eq!(
        decide(&policy, &event(Source::Runs, None), Presence::Detached),
        Decision::Drop(Why::SourceOff)
    );
    assert_eq!(
        decide(&policy, &event(Source::LaneGates, None), Presence::Detached),
        Decision::Deliver
    );
    assert_eq!(
        decide(&policy, &event(Source::Inbox, None), Presence::Detached),
        Decision::Deliver
    );
}

#[test]
fn inbox_kind_off_drops_that_kind() {
    let mut policy = on();
    policy.inbox_kinds.run_failed = false;
    for kind in ["run-failed", "run_failed"] {
        assert_eq!(
            decide(
                &policy,
                &event(Source::Inbox, Some(kind)),
                Presence::Detached
            ),
            Decision::Drop(Why::KindOff)
        );
    }
    assert_eq!(
        decide(
            &policy,
            &event(Source::Inbox, Some("run-finished")),
            Presence::Detached
        ),
        Decision::Deliver
    );
}

#[test]
fn other_governs_unknown_and_missing_kinds() {
    let mut policy = on();
    policy.inbox_kinds.other = false;
    for kind in [Some("something-new"), None] {
        assert_eq!(
            decide(&policy, &event(Source::Inbox, kind), Presence::Detached),
            Decision::Drop(Why::KindOff)
        );
    }
    // Kind switches do not apply to other sources.
    assert_eq!(
        decide(&policy, &event(Source::Runs, None), Presence::Detached),
        Decision::Deliver
    );
}

#[test]
fn host_forwards_with_clients_and_delivers_without() {
    let e = event(Source::Runs, None);
    assert_eq!(
        decide(&on(), &e, Presence::Host { window_clients: 1 }),
        Decision::Forward
    );
    assert_eq!(
        decide(&on(), &e, Presence::Host { window_clients: 0 }),
        Decision::Deliver
    );
}

#[test]
fn focused_window_drops_unless_when_focused() {
    let e = event(Source::Runs, None);
    assert_eq!(
        decide(&on(), &e, Presence::Window { focused: true }),
        Decision::Drop(Why::Focused)
    );
    assert_eq!(
        decide(&on(), &e, Presence::Window { focused: false }),
        Decision::Deliver
    );
    let policy = Policy {
        when_focused: true,
        ..on()
    };
    assert_eq!(
        decide(&policy, &e, Presence::Window { focused: true }),
        Decision::Deliver
    );
}

#[test]
fn detached_delivers() {
    assert_eq!(
        decide(&on(), &event(Source::Runs, None), Presence::Detached),
        Decision::Deliver
    );
}

#[test]
fn dedupe_drops_within_window_and_expires() {
    let clock = FakeClock::new();
    let mut dedupe = Dedupe::new();
    assert!(dedupe.check("a", clock.elapsed()));
    clock.advance(Duration::from_secs(599));
    assert!(!dedupe.check("a", clock.elapsed()));
    // The duplicate did not refresh the stamp.
    clock.advance(Duration::from_secs(1));
    assert!(dedupe.check("a", clock.elapsed()));
    assert!(!dedupe.check("a", clock.elapsed()));
}

#[test]
fn dedupe_evicts_oldest_at_capacity() {
    let mut dedupe = Dedupe::new();
    let now = Duration::from_secs(1);
    for i in 0..DEDUPE_CAPACITY {
        assert!(dedupe.check(&format!("key{i}"), now));
    }
    assert!(!dedupe.check("key0", now));
    assert!(dedupe.check("extra", now));
    assert!(dedupe.check("key0", now));
    assert!(!dedupe.check("key2", now));
}
