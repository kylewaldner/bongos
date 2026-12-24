use chrono::{DateTime, Duration, Utc};

use crate::waits::{
    HoldRelease, TriggerCheck, TriggerStep, WaitSettings, age_text, hold_release, long_age,
    long_text, trigger_step, trigger_wait_text,
};

fn base() -> DateTime<Utc> {
    DateTime::from_timestamp(2_000_000_000, 0).unwrap()
}

fn check() -> TriggerCheck {
    TriggerCheck {
        fired_since: None,
        passed: false,
        declared: true,
        has_next_slot: true,
        asked: false,
    }
}

#[test]
fn releasable_holds_go_at_once_and_every_hold_after_the_hold_limit() {
    let settings = WaitSettings::default();
    assert_eq!(
        hold_release(base(), base(), &settings),
        HoldRelease::Releasable
    );
    assert_eq!(
        hold_release(base(), base() + Duration::minutes(29), &settings),
        HoldRelease::Releasable
    );
    assert_eq!(
        hold_release(base(), base() + Duration::minutes(30), &settings),
        HoldRelease::All
    );
}

#[test]
fn a_wait_past_the_long_hours_is_long_with_its_age() {
    let settings = WaitSettings::default();
    assert_eq!(
        long_age(base(), base() + Duration::minutes(359), &settings),
        None
    );
    let age = long_age(base(), base() + Duration::minutes(365), &settings).unwrap();
    assert_eq!(long_text(age), "long: waiting 6 h 5 min");
    assert_eq!(age_text(Duration::minutes(45)), "45 min");
    assert_eq!(age_text(Duration::hours(51)), "2 d 3 h");
    assert_eq!(age_text(Duration::hours(7)), "7 h");
}

#[test]
fn a_trigger_wait_reads_as_the_refused_slot_and_its_first_problem() {
    assert_eq!(
        trigger_wait_text(
            "nightly",
            "2033-05-18T03:00:00Z",
            "drive 'fast' not mounted"
        ),
        "Waiting on environment: trigger nightly did not fire at 2033-05-18T03:00:00Z: drive \
         'fast' not mounted; fires once the profile verifies"
    );
}

#[test]
fn a_trigger_wait_fires_once_verified_and_is_dropped_when_superseded_or_removed() {
    let settings = WaitSettings::default();
    let now = base() + Duration::minutes(5);
    assert_eq!(
        trigger_step("t", &check(), base(), now, &settings),
        TriggerStep::Keep
    );
    let passed = TriggerCheck {
        passed: true,
        ..check()
    };
    assert_eq!(
        trigger_step("t", &passed, base(), now, &settings),
        TriggerStep::Fire
    );
    let removed = TriggerCheck {
        declared: false,
        ..passed.clone()
    };
    assert_eq!(
        trigger_step("t", &removed, base(), now, &settings),
        TriggerStep::Drop("trigger removed".to_string())
    );
    let superseded = TriggerCheck {
        fired_since: Some("04:00".to_string()),
        ..passed
    };
    assert_eq!(
        trigger_step("t", &superseded, base(), now, &settings),
        TriggerStep::Drop("superseded by the 04:00 firing".to_string())
    );
}

#[test]
fn an_event_trigger_with_no_next_slot_asks_after_the_long_hours_and_a_timer_keeps_trying() {
    let settings = WaitSettings::default();
    let later = base() + Duration::hours(6);
    let event = TriggerCheck {
        has_next_slot: false,
        ..check()
    };
    assert_eq!(
        trigger_step("t", &event, base(), base() + Duration::hours(5), &settings),
        TriggerStep::Keep
    );
    assert!(matches!(
        trigger_step("t", &event, base(), later, &settings),
        TriggerStep::Ask(text) if text.contains("fire it or dismiss it")
    ));
    let asked = TriggerCheck {
        asked: true,
        ..event
    };
    assert_eq!(
        trigger_step("t", &asked, base(), later, &settings),
        TriggerStep::Keep
    );
    assert_eq!(
        trigger_step("t", &check(), base(), later, &settings),
        TriggerStep::Keep
    );
}
