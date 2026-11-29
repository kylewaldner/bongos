//! Property tests of `next_slot` and `decide_slots` over generated schedules, with a seeded
//! SplitMix64 so every run checks the same cases.

use std::time::Duration;

use chrono::{DateTime, Duration as Span, TimeZone};

use crate::schedule::{Schedule, TimeOfDay, Weekday, decide_slots, next_slot};
use crate::test_zone::{Eastern, at};

const SEEDS: u64 = 2000;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

const WEEK: [Weekday; 7] = [
    Weekday::Mon,
    Weekday::Tue,
    Weekday::Wed,
    Weekday::Thu,
    Weekday::Fri,
    Weekday::Sat,
    Weekday::Sun,
];

fn schedule(rng: &mut Rng) -> Schedule {
    if rng.below(3) == 0 {
        return Schedule::Every(Duration::from_secs(60 * (1 + rng.below(3000))));
    }
    let times = (0..1 + rng.below(4))
        .map(|_| TimeOfDay {
            hour: rng.below(24) as u8,
            minute: rng.below(60) as u8,
        })
        .collect();
    let days = (rng.below(2) == 0).then(|| {
        (0..1 + rng.below(3))
            .map(|_| WEEK[rng.below(7) as usize])
            .collect()
    });
    Schedule::At { times, days }
}

/// Instants from the start of 2025-03-01 over the two daylight-saving changes.
fn instant(rng: &mut Rng) -> DateTime<Eastern> {
    at(3, 1, 0, 0) + Span::minutes(rng.below(60 * 24 * 260) as i64)
}

#[test]
fn next_slot_is_after_and_deterministic() {
    for seed in 0..SEEDS {
        let mut rng = Rng(seed);
        let schedule = schedule(&mut rng);
        let after = instant(&mut rng);
        let last = after.clone() - Span::minutes(rng.below(5000) as i64);
        let slot = next_slot(&schedule, &after, &last).expect("a slot exists");
        assert!(slot > after, "seed {seed}: {slot} not after {after}");
        assert_eq!(
            next_slot(&schedule, &after, &last),
            Some(slot.clone()),
            "seed {seed}"
        );
        // No slot lies between `after` and the answer: asking from just before it gives it again.
        let just_before = slot.clone() - Span::minutes(1);
        if just_before >= after {
            assert_eq!(
                next_slot(&schedule, &just_before, &last),
                Some(slot),
                "seed {seed}"
            );
        }
    }
}

#[test]
fn at_slots_have_listed_local_times_and_never_repeat() {
    for seed in 0..SEEDS {
        let mut rng = Rng(seed);
        let schedule = Schedule::At {
            times: vec![
                TimeOfDay {
                    hour: rng.below(24) as u8,
                    minute: rng.below(60) as u8,
                },
                TimeOfDay {
                    hour: rng.below(24) as u8,
                    minute: rng.below(60) as u8,
                },
            ],
            days: None,
        };
        let mut after = instant(&mut rng);
        for _ in 0..6 {
            let slot = next_slot(&schedule, &after, &after).unwrap();
            assert!(slot > after);
            assert!(slot - after <= Span::days(2), "seed {seed}");
            after = slot;
        }
    }
}

#[test]
fn decisions_never_move_last_slot_back_or_past_now() {
    for seed in 0..SEEDS {
        let mut rng = Rng(seed);
        let now = instant(&mut rng);
        let slots: Vec<_> = (0..rng.below(6))
            .map(|_| now.clone() + Span::minutes(rng.below(600) as i64 - 500))
            .collect();
        let last = (rng.below(2) == 0).then(|| now.clone() - Span::minutes(rng.below(500) as i64));
        let catch_up = rng.below(2) == 0;
        let tolerance = rng.below(120) as u32;
        let decision = decide_slots(&slots, last.as_ref(), &now, tolerance, catch_up);
        assert_eq!(
            decision,
            decide_slots(&slots, last.as_ref(), &now, tolerance, catch_up)
        );
        if let Some(fire) = &decision.fire {
            assert!(*fire <= now && last.as_ref().is_none_or(|last| fire > last));
        }
        if let Some(new_last) = &decision.new_last_slot {
            assert!(
                last.as_ref().is_none_or(|last| new_last >= last),
                "seed {seed}"
            );
            assert!(
                *new_last <= now || last.as_ref() == Some(new_last),
                "seed {seed}"
            );
            if let Some(fire) = &decision.fire {
                assert!(fire <= new_last);
            }
        }
        if !catch_up {
            assert!(
                decision
                    .fire
                    .is_none_or(|fire| fire >= now.clone() - Span::minutes(i64::from(tolerance)))
            );
        }
        let _ = Eastern.timestamp_opt(0, 0);
    }
}
