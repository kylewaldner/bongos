use std::time::Duration;

use chrono::{DateTime, TimeZone};

use crate::schedule::{
    ProfileSchedule, Schedule, ScheduleLayer, TimeOfDay, Weekday, decide_slots, effective_schedule,
    missed_note, next_slot, slot_key,
};
use crate::test_zone::{Eastern, at};

fn time(hour: u8, minute: u8) -> TimeOfDay {
    TimeOfDay { hour, minute }
}

fn daily(times: &[TimeOfDay]) -> Schedule {
    Schedule::At {
        times: times.to_vec(),
        days: None,
    }
}

fn next(schedule: &Schedule, after: &DateTime<Eastern>) -> DateTime<Eastern> {
    next_slot(schedule, after, after).unwrap()
}

#[test]
fn at_gives_the_next_listed_time_across_midnight() {
    let schedule = daily(&[time(3, 0), time(10, 0)]);
    assert_eq!(next(&schedule, &at(1, 6, 2, 0)), at(1, 6, 3, 0));
    assert_eq!(next(&schedule, &at(1, 6, 3, 0)), at(1, 6, 10, 0));
    assert_eq!(next(&schedule, &at(1, 6, 9, 59)), at(1, 6, 10, 0));
    assert_eq!(next(&schedule, &at(1, 6, 10, 0)), at(1, 7, 3, 0));
    assert_eq!(next(&schedule, &at(1, 6, 23, 59)), at(1, 7, 3, 0));
}

#[test]
fn at_on_listed_weekdays_only() {
    // 2025-01-06 is a Monday.
    let schedule = Schedule::At {
        times: vec![time(3, 0), time(10, 0)],
        days: Some(vec![Weekday::Wed, Weekday::Sat]),
    };
    assert_eq!(next(&schedule, &at(1, 6, 12, 0)), at(1, 8, 3, 0));
    assert_eq!(next(&schedule, &at(1, 8, 10, 0)), at(1, 11, 3, 0));
    assert_eq!(next(&schedule, &at(1, 11, 10, 0)), at(1, 15, 3, 0));
}

#[test]
fn every_counts_from_the_last_firing() {
    let schedule = Schedule::Every(Duration::from_secs(6 * 3600));
    let fired = at(1, 6, 1, 0);
    assert_eq!(
        next_slot(&schedule, &at(1, 6, 1, 0), &fired),
        Some(at(1, 6, 7, 0))
    );
    assert_eq!(
        next_slot(&schedule, &at(1, 6, 7, 0), &fired),
        Some(at(1, 6, 13, 0))
    );
    // Off the grid: the next slot is still a multiple of six hours after the firing.
    assert_eq!(
        next_slot(&schedule, &at(1, 6, 20, 30), &fired),
        Some(at(1, 7, 1, 0))
    );
    // Before the last firing: one interval after it.
    assert_eq!(
        next_slot(&schedule, &at(1, 5, 0, 0), &fired),
        Some(at(1, 6, 7, 0))
    );
}

#[test]
fn spring_forward_fires_each_listed_time_once() {
    // 2025-03-09: 02:00 to 03:00. 02:30 does not exist and fires at 03:00.
    let schedule = daily(&[time(1, 30), time(2, 30), time(4, 0)]);
    let mut slots = Vec::new();
    let mut after = at(3, 9, 0, 0);
    while let Some(slot) = next_slot(&schedule, &after, &after) {
        if slot > at(3, 10, 0, 0) {
            break;
        }
        slots.push(slot.clone());
        after = slot;
    }
    assert_eq!(slots, vec![at(3, 9, 1, 30), at(3, 9, 3, 0), at(3, 9, 4, 0)]);
}

#[test]
fn spring_forward_gap_time_fires_at_the_first_existing_minute() {
    let schedule = daily(&[time(2, 0)]);
    assert_eq!(next(&schedule, &at(3, 9, 0, 0)), at(3, 9, 3, 0));
    assert_eq!(next(&schedule, &at(3, 9, 3, 0)), at(3, 10, 2, 0));
}

#[test]
fn fall_back_fires_each_listed_time_once() {
    // 2025-11-02: 02:00 back to 01:00, so 01:30 happens twice and fires once.
    let schedule = daily(&[time(1, 30), time(2, 30)]);
    let mut slots = Vec::new();
    let mut after = at(11, 2, 0, 0);
    while let Some(slot) = next_slot(&schedule, &after, &after) {
        if slot > at(11, 3, 0, 0) {
            break;
        }
        slots.push(slot.clone());
        after = slot;
    }
    assert_eq!(slots.len(), 2);
    assert_eq!(slots[0], at(11, 2, 1, 30));
    assert_eq!(slots[1].naive_local(), at(11, 2, 2, 30).naive_local());
}

#[test]
fn a_slot_key_is_the_trigger_and_the_timestamp() {
    let slot = Eastern.timestamp_opt(1_700_000_000, 0).unwrap();
    assert_eq!(slot_key("nightly", &slot), "nightly/1700000000");
    assert_eq!(missed_note(&at(1, 6, 3, 0)), "missed 03:00, not caught up");
}

fn nightly_slots() -> Vec<DateTime<Eastern>> {
    vec![at(1, 6, 3, 0), at(1, 7, 3, 0), at(1, 8, 3, 0)]
}

#[test]
fn three_missed_slots_without_catch_up_fire_none() {
    let decision = decide_slots(&nightly_slots(), None, &at(1, 9, 12, 0), 30, false);
    assert_eq!(decision.fire, None);
    assert_eq!(decision.missed, nightly_slots());
    assert_eq!(decision.new_last_slot, Some(at(1, 8, 3, 0)));
}

#[test]
fn three_missed_slots_with_catch_up_fire_once() {
    let decision = decide_slots(&nightly_slots(), None, &at(1, 9, 12, 0), 30, true);
    assert_eq!(decision.fire, Some(at(1, 8, 3, 0)));
    assert_eq!(decision.missed, vec![at(1, 6, 3, 0), at(1, 7, 3, 0)]);
    assert_eq!(decision.new_last_slot, Some(at(1, 8, 3, 0)));
}

#[test]
fn a_slot_within_the_tolerance_is_due_not_missed() {
    // A host started at 03:00 by `fire --scheduled`, and one started 30 minutes late.
    for now in [at(1, 8, 3, 0), at(1, 8, 3, 30)] {
        let decision = decide_slots(&nightly_slots(), Some(&at(1, 7, 3, 0)), &now, 30, false);
        assert_eq!(decision.fire, Some(at(1, 8, 3, 0)), "{now}");
        assert!(decision.missed.is_empty());
        assert_eq!(decision.new_last_slot, Some(at(1, 8, 3, 0)));
    }
    let late = decide_slots(
        &nightly_slots(),
        Some(&at(1, 7, 3, 0)),
        &at(1, 8, 3, 31),
        30,
        false,
    );
    assert_eq!(late.fire, None);
    assert_eq!(late.missed, vec![at(1, 8, 3, 0)]);
}

#[test]
fn old_slots_are_missed_and_the_due_one_fires() {
    let decision = decide_slots(&nightly_slots(), None, &at(1, 8, 3, 10), 30, false);
    assert_eq!(decision.fire, Some(at(1, 8, 3, 0)));
    assert_eq!(decision.missed, vec![at(1, 6, 3, 0), at(1, 7, 3, 0)]);
    assert_eq!(decision.new_last_slot, Some(at(1, 8, 3, 0)));
}

#[test]
fn slots_at_or_before_last_slot_and_in_the_future_are_ignored() {
    let decision = decide_slots(
        &nightly_slots(),
        Some(&at(1, 8, 3, 0)),
        &at(1, 8, 3, 5),
        30,
        true,
    );
    assert_eq!(decision.fire, None);
    assert!(decision.missed.is_empty());
    assert_eq!(decision.new_last_slot, Some(at(1, 8, 3, 0)));
    let early = decide_slots(&nightly_slots(), None, &at(1, 5, 0, 0), 30, true);
    assert_eq!(early.fire, None);
    assert_eq!(early.new_last_slot, None);
}

#[test]
fn the_profile_schedule_wins_over_the_default() {
    let default = daily(&[time(3, 0)]);
    let profile = ProfileSchedule {
        schedule: daily(&[time(4, 0)]),
        catch_up: None,
    };
    let chosen = effective_schedule(Some(&profile), &default, true);
    assert_eq!(chosen.schedule, profile.schedule);
    assert!(chosen.catch_up);
    assert_eq!(chosen.layer, ScheduleLayer::Profile);

    let own = ProfileSchedule {
        catch_up: Some(false),
        ..profile
    };
    assert!(!effective_schedule(Some(&own), &default, true).catch_up);

    let fallback = effective_schedule(None, &default, true);
    assert_eq!(fallback.schedule, default);
    assert_eq!(fallback.layer, ScheduleLayer::Definition);
}
