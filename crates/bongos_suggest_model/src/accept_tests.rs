use super::*;

fn tracker() -> AcceptanceTracker {
    AcceptanceTracker::new(DEFAULT_SILENCE_AFTER, DEFAULT_SILENCE_MIN_ACCEPTED)
}

#[test]
fn twenty_shown_without_acceptance_pauses() {
    let mut t = tracker();
    for _ in 0..19 {
        t.record_shown();
    }
    assert!(!t.is_paused());
    t.record_shown();
    assert!(t.is_paused());
}

#[test]
fn twenty_shown_with_one_accepted_does_not_pause() {
    let mut t = tracker();
    t.record_accepted();
    for _ in 0..20 {
        t.record_shown();
    }
    assert!(!t.is_paused());
    assert_eq!(t.shown(), 0);
    assert_eq!(t.accepted(), 0);
}

#[test]
fn next_window_can_pause_and_pause_is_sticky() {
    let mut t = tracker();
    t.record_accepted();
    for _ in 0..40 {
        t.record_shown();
    }
    assert!(t.is_paused());
    t.record_accepted();
    t.record_shown();
    assert!(t.is_paused());
}

#[test]
fn reset_resumes() {
    let mut t = tracker();
    for _ in 0..20 {
        t.record_shown();
    }
    assert!(t.is_paused());
    t.reset();
    assert!(!t.is_paused());
    assert_eq!((t.shown(), t.accepted()), (0, 0));
}

#[test]
fn tracker_fills_status() {
    let mut t = tracker();
    for _ in 0..20 {
        t.record_shown();
    }
    let mut status = SuggestStatus::default();
    t.fill_status(&mut status);
    assert!(status.paused);
}

#[test]
fn budget_refuses_at_cap() {
    let mut b = CallBudget::new(2);
    assert!(b.can_call());
    b.record_call(0.01);
    assert!(b.can_call());
    assert!(!b.cap_reached());
    b.record_call(0.02);
    assert!(!b.can_call());
    assert!(b.cap_reached());
    assert_eq!(b.calls(), 2);
    assert_eq!(b.cap(), 2);
    assert!((b.spend_usd() - 0.03).abs() < 1e-12);
}

#[test]
fn budget_counts_zero_cost_and_ignores_bad_cost() {
    let mut b = CallBudget::default();
    assert_eq!(b.cap(), DEFAULT_CALL_CAP);
    b.record_call(0.0);
    b.record_call(f64::NAN);
    b.record_call(-1.0);
    b.record_call(f64::INFINITY);
    assert_eq!(b.calls(), 4);
    assert_eq!(b.spend_usd(), 0.0);
}

#[test]
fn budget_fills_status() {
    let mut b = CallBudget::new(10);
    b.record_call(0.5);
    let mut status = SuggestStatus::default();
    b.fill_status(&mut status);
    assert_eq!(status.calls, 1);
    assert_eq!(status.call_cap, 10);
    assert_eq!(status.spend_usd, 0.5);
}
