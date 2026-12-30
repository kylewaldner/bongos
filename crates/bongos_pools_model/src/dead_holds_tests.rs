use crate::dead_holds::{DeadReason, PoolHold, SlotRuns, judge};
use crate::grant::Timestamp;

const NOW: Timestamp = Timestamp(10_000_000);
const GRACE: u32 = 60;
const SKEW: u32 = 5;
const ENGINE: &str = "hosted-build-1";

fn hold(pool: &str, engine: &str, since: Timestamp) -> PoolHold {
    PoolHold {
        pool: pool.to_string(),
        engine: engine.to_string(),
        ticket: 7,
        since,
    }
}

fn slot(live: Option<Timestamp>, start: Option<Timestamp>) -> SlotRuns {
    SlotRuns {
        engine: ENGINE.to_string(),
        live_run_created_at: live,
        recent_start: start,
    }
}

fn since() -> Timestamp {
    Timestamp(NOW.0 - 600_000)
}

fn run(holds: &[PoolHold], slots: Option<&[SlotRuns]>) -> Vec<crate::dead_holds::DeadHold> {
    judge(holds, slots, true, NOW, GRACE, SKEW)
}

/// [`run`] over a listing cut short: a slot's run may be older than every listed run.
fn run_cut(holds: &[PoolHold], slots: Option<&[SlotRuns]>) -> Vec<crate::dead_holds::DeadHold> {
    judge(holds, slots, false, NOW, GRACE, SKEW)
}

#[test]
fn a_slot_with_no_listed_live_run_in_a_listing_cut_short_is_not_judged() {
    let other = SlotRuns {
        engine: "hosted-build-2".to_string(),
        live_run_created_at: Some(since()),
        recent_start: None,
    };
    assert!(run_cut(&[hold("a", ENGINE, since())], Some(&[other])).is_empty());
    assert!(run_cut(&[hold("a", ENGINE, since())], Some(&[])).is_empty());
    assert!(run_cut(&[hold("a", ENGINE, since())], Some(&[slot(None, None)])).is_empty());
}

#[test]
fn a_listed_newer_live_run_in_a_listing_cut_short_is_still_judged() {
    let created = Timestamp(since().0 + 5_001);
    let dead = run_cut(
        &[hold("a", ENGINE, since())],
        Some(&[slot(Some(created), None)]),
    );
    assert_eq!(dead.len(), 1);
    assert_eq!(
        dead[0].reason,
        DeadReason::NewerRun {
            run_created_at: created
        }
    );
}

#[test]
fn no_live_run_and_no_start_is_dead() {
    let dead = run(&[hold("a", ENGINE, since())], Some(&[slot(None, None)]));
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0].reason, DeadReason::NoLiveRun);
    assert_eq!(dead[0].pool, "a");
    assert_eq!(dead[0].ticket, 7);
    assert_eq!(dead[0].reason.text(), "no live run");
}

#[test]
fn slot_absent_from_listing_is_dead() {
    let other = SlotRuns {
        engine: "hosted-build-2".to_string(),
        live_run_created_at: Some(since()),
        recent_start: None,
    };
    let dead = run(&[hold("a", ENGINE, since())], Some(&[other]));
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0].reason, DeadReason::NoLiveRun);
}

#[test]
fn recent_start_within_grace_is_kept() {
    let start = Timestamp(NOW.0 - 30_000);
    assert!(
        run(
            &[hold("a", ENGINE, since())],
            Some(&[slot(None, Some(start))])
        )
        .is_empty()
    );
}

#[test]
fn start_exactly_at_grace_edge_is_kept() {
    let start = Timestamp(NOW.0 - 60_000);
    assert!(
        run(
            &[hold("a", ENGINE, since())],
            Some(&[slot(None, Some(start))])
        )
        .is_empty()
    );
}

#[test]
fn start_older_than_grace_is_dead() {
    let start = Timestamp(NOW.0 - 60_001);
    let dead = run(
        &[hold("a", ENGINE, since())],
        Some(&[slot(None, Some(start))]),
    );
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0].reason, DeadReason::NoLiveRun);
}

#[test]
fn live_run_created_after_since_plus_skew_is_dead() {
    let created = Timestamp(since().0 + 5_001);
    let dead = run(
        &[hold("a", ENGINE, since())],
        Some(&[slot(Some(created), None)]),
    );
    assert_eq!(dead.len(), 1);
    assert_eq!(
        dead[0].reason,
        DeadReason::NewerRun {
            run_created_at: created
        }
    );
    assert_eq!(dead[0].reason.text(), "live run is newer than the hold");
}

#[test]
fn live_run_within_skew_is_kept() {
    let created = Timestamp(since().0 + 3_000);
    assert!(
        run(
            &[hold("a", ENGINE, since())],
            Some(&[slot(Some(created), None)])
        )
        .is_empty()
    );
}

#[test]
fn live_run_exactly_at_since_plus_skew_is_kept() {
    let created = Timestamp(since().0 + 5_000);
    assert!(
        run(
            &[hold("a", ENGINE, since())],
            Some(&[slot(Some(created), None)])
        )
        .is_empty()
    );
}

#[test]
fn live_run_older_than_since_is_kept() {
    let created = Timestamp(since().0 - 1_000);
    assert!(
        run(
            &[hold("a", ENGINE, since())],
            Some(&[slot(Some(created), None)])
        )
        .is_empty()
    );
}

#[test]
fn other_engines_are_never_judged() {
    let holds = [
        hold("a", "person-kyle", since()),
        hold("b", "lane-3", since()),
        hold("c", "hosted", since()),
    ];
    assert!(run(&holds, Some(&[])).is_empty());
}

#[test]
fn incomplete_listing_judges_nothing() {
    assert!(run(&[hold("a", ENGINE, since())], None).is_empty());
}

#[test]
fn empty_listing_judges_slot_holds_dead() {
    let dead = run(&[hold("a", ENGINE, since())], Some(&[]));
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0].reason, DeadReason::NoLiveRun);
}

#[test]
fn output_keeps_input_order() {
    let holds = [
        hold("zeta", ENGINE, since()),
        hold("alpha", ENGINE, since()),
    ];
    let dead = run(&holds, Some(&[]));
    let pools: Vec<&str> = dead.iter().map(|d| d.pool.as_str()).collect();
    assert_eq!(pools, ["zeta", "alpha"]);
}
