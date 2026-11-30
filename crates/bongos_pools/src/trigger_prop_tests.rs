//! A property test of trigger firings: random interleavings of scheduled, event and manual
//! firings (duplicates among them), sweeps, clock moves back and forth, starts that return or
//! not yet, and runs that end, generated with a seeded SplitMix64 so every run checks the same
//! cases. No slot or event key ever gets two runs, `last_slot` never goes back, at most one start
//! is in flight, and every claim reaches the engine exactly once.

use std::collections::{BTreeMap, BTreeSet};

use bongos_workflow::RunStatus;
use gpui::TestAppContext;

use crate::triggers_tests::{Bench, base, entry, file, hours, manual, minutes};
use crate::{FireOutcome, Firing, FiringKind, TriggerLimits};

const SEEDS: u64 = 120;
const STEPS: usize = 40;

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

/// Checks the record and the starts in flight after one step.
fn check(bench: &Bench, last_slot: &mut Option<String>, seed: u64, step: usize) {
    let record = bench.record("hourly");
    let at = format!("seed {seed} step {step}");
    if let Some(before) = last_slot.as_deref() {
        let now = record.last_slot.as_deref().expect("last_slot stays");
        assert!(
            crate::triggers::parse_stamp(now) >= crate::triggers::parse_stamp(before),
            "{at}: last_slot went back from {before} to {now}"
        );
    }
    *last_slot = record.last_slot.clone();
    let mut slots = BTreeSet::new();
    let mut keys = BTreeSet::new();
    for entry in &record.history {
        if let Some(slot) = &entry.slot {
            assert!(
                slots.insert(slot.clone()),
                "{at}: slot {slot} was dealt with twice"
            );
        }
        if let Some(key) = &entry.key {
            assert!(keys.insert(key.clone()), "{at}: key {key} fired twice");
        }
        if entry.firing == FiringKind::Missed {
            assert_eq!(entry.run, None, "{at}: a missed slot started a run");
        }
    }
    assert!(
        bench.triggers.starts().len() <= 1,
        "{at}: two starts in flight"
    );
}

#[gpui::test]
fn random_firings_never_run_a_slot_twice(cx: &mut TestAppContext) {
    let text = file(&[entry(
        "hourly",
        "{ timer = { every = \"1h\" } }",
        "{ workflow = \"check\" }",
        "",
    )]);
    for seed in 0..SEEDS {
        let mut rng = Rng(seed);
        let bench = Bench::new("p", &text, cx);
        bench.triggers.set_limits(TriggerLimits {
            history_limit: 10_000,
            ..TriggerLimits::default()
        });
        // The first evaluation, at the origin: the slots are on whole hours after it.
        bench.sweep(cx);
        let mut offset = chrono::Duration::zero();
        let mut last_slot = None;
        let mut claims: BTreeMap<String, Firing> = BTreeMap::new();
        for step in 0..STEPS {
            let mut fire = |firing: Firing, cx: &mut TestAppContext| {
                let outcome = cx.update(|cx| bench.triggers.fire("hourly", firing.clone(), cx));
                if let FireOutcome::Claimed { run } = outcome {
                    claims.insert(run, firing);
                }
            };
            match rng.below(8) {
                0 => {
                    offset += minutes(rng.below(180) as i64);
                    bench.at(offset);
                }
                1 => {
                    offset -= minutes(rng.below(120) as i64);
                    bench.at(offset);
                }
                2 => {
                    let slot = base() + hours(rng.below(12) as i64);
                    fire(Firing::Scheduled { slot }, cx);
                }
                3 => {
                    let key = ["a", "b", "c"][rng.below(3) as usize].to_string();
                    fire(Firing::Event { key }, cx);
                }
                4 => fire(manual(), cx),
                5 => {
                    cx.update(|cx| bench.triggers.sweep(cx));
                }
                6 => cx.run_until_parked(),
                _ => {
                    let started = bench.engine.started();
                    if !started.is_empty() {
                        let run = &started[rng.below(started.len() as u64) as usize];
                        let status = [
                            RunStatus::Succeeded,
                            RunStatus::Failed,
                            RunStatus::Cancelled,
                            RunStatus::Halted,
                        ][rng.below(4) as usize];
                        bench.engine.set(run, status);
                    }
                }
            }
            check(&bench, &mut last_slot, seed, step);
        }
        cx.run_until_parked();
        check(&bench, &mut last_slot, seed, STEPS);
        let record = bench.record("hourly");
        assert_eq!(record.firing, None, "seed {seed}: a marker was left");
        assert!(bench.triggers.starts().is_empty());
        // Every claim reached the engine exactly once, with its reserved run id.
        let asked: Vec<String> = bench
            .engine
            .requests()
            .into_iter()
            .map(|request| request.run_id.unwrap())
            .collect();
        let unique: BTreeSet<&String> = asked.iter().collect();
        assert_eq!(
            unique.len(),
            asked.len(),
            "seed {seed}: a run was started twice"
        );
        let claimed: BTreeSet<String> = record
            .history
            .iter()
            .filter_map(|entry| entry.run.clone())
            .collect();
        assert_eq!(
            asked.iter().cloned().collect::<BTreeSet<_>>(),
            claimed,
            "seed {seed}"
        );
        assert!(
            claims.keys().all(|run| claimed.contains(run)),
            "seed {seed}"
        );
    }
}
