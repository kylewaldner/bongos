//! Tests for the rate gate and the retry budget, on a manual fake clock.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bongos_core::time::{Clock as _, FakeClock};
use futures::task::noop_waker;

use crate::{Attempt, Decision, GatePolicy, RateGate, RetryBudget};

const SPACING: Duration = Duration::from_millis(334);
const HOUR: Duration = Duration::from_secs(60 * 60);

fn secs(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn gate(clock: &FakeClock, policy: GatePolicy) -> Arc<RateGate> {
    RateGate::new(Arc::new(clock.clone()), policy)
}

type Task = Pin<Box<dyn Future<Output = ()>>>;

/// Acquires driven by hand: each poll round polls the pending ones in the order they were added
/// and records which finished, and at what elapsed time.
struct Driver {
    clock: FakeClock,
    tasks: Vec<Option<Task>>,
    done: Vec<(usize, Duration)>,
}

impl Driver {
    fn new(clock: &FakeClock) -> Self {
        Self {
            clock: clock.clone(),
            tasks: Vec::new(),
            done: Vec::new(),
        }
    }

    /// Adds an acquire on `gate` and polls it once, so it takes its slot now.
    fn acquire(&mut self, gate: &Arc<RateGate>) -> usize {
        let gate = gate.clone();
        self.tasks
            .push(Some(Box::pin(async move { gate.acquire().await })));
        let id = self.tasks.len() - 1;
        self.poll_one(id);
        id
    }

    fn poll_one(&mut self, id: usize) {
        let waker = noop_waker();
        let mut cx = Context::from_waker(&waker);
        if let Some(task) = self.tasks[id].as_mut()
            && task.as_mut().poll(&mut cx) == Poll::Ready(())
        {
            self.tasks[id] = None;
            self.done.push((id, self.clock.elapsed()));
        }
    }

    /// Polls every pending acquire, in order, until none makes progress.
    fn run(&mut self) {
        loop {
            let before = (self.done.len(), self.clock.sleeps().len());
            for id in 0..self.tasks.len() {
                self.poll_one(id);
            }
            if (self.done.len(), self.clock.sleeps().len()) == before {
                return;
            }
        }
    }

    fn advance(&mut self, by: Duration) {
        self.clock.advance(by);
        self.run();
    }
}

#[test]
fn the_first_acquire_on_an_empty_gate_is_immediate() {
    let clock = FakeClock::manual();
    let gate = gate(&clock, GatePolicy::notion());
    let mut driver = Driver::new(&clock);
    driver.acquire(&gate);
    assert_eq!(driver.done, vec![(0, Duration::ZERO)]);
    assert!(clock.sleeps().is_empty());
}

#[test]
fn concurrent_acquires_get_slots_one_spacing_apart_in_call_order() {
    let clock = FakeClock::manual();
    let gate = gate(&clock, GatePolicy::notion());
    let mut driver = Driver::new(&clock);
    for _ in 0..4 {
        driver.acquire(&gate);
    }
    driver.run();
    assert_eq!(driver.done, vec![(0, Duration::ZERO)]);
    for _ in 0..3 {
        driver.advance(SPACING);
    }
    assert_eq!(
        driver.done,
        vec![
            (0, Duration::ZERO),
            (1, SPACING),
            (2, SPACING * 2),
            (3, SPACING * 3),
        ]
    );
    assert_eq!(clock.sleeps(), vec![SPACING, SPACING * 2, SPACING * 3]);
}

#[test]
fn holds_merge_by_the_later_end_and_are_never_added() {
    let clock = FakeClock::manual();
    let gate = gate(&clock, GatePolicy::notion());
    let start = clock.monotonic();
    assert_eq!(gate.hold_for(secs(5)), start + secs(5));
    assert_eq!(gate.hold_for(secs(10)), start + secs(10));
    // A shorter hold after a longer one does not shorten it.
    assert_eq!(gate.hold_for(secs(2)), start + secs(10));
    clock.advance(secs(3));
    assert_eq!(gate.hold_for(secs(5)), start + secs(10));
    assert_eq!(gate.hold_for(secs(8)), start + secs(11));
}

#[test]
fn a_hold_is_capped_at_max_hold() {
    let clock = FakeClock::manual();
    let gate = gate(&clock, GatePolicy::notion());
    let start = clock.monotonic();
    assert_eq!(gate.hold_for(Duration::MAX), start + HOUR);
    let unspaced = self::gate(&clock, GatePolicy::slack());
    assert_eq!(unspaced.hold_for(Duration::MAX), start + HOUR);
}

#[test]
fn an_acquire_waits_out_a_hold() {
    let clock = FakeClock::manual();
    let gate = gate(&clock, GatePolicy::notion());
    let mut driver = Driver::new(&clock);
    gate.hold_for(secs(10));
    driver.acquire(&gate);
    driver.run();
    assert!(driver.done.is_empty());
    driver.advance(secs(9));
    assert!(driver.done.is_empty());
    driver.advance(secs(1));
    assert_eq!(driver.done, vec![(0, secs(10))]);
}

#[test]
fn a_slot_inside_a_hold_is_taken_again_after_it() {
    let clock = FakeClock::manual();
    let gate = gate(&clock, GatePolicy::notion());
    let mut driver = Driver::new(&clock);
    driver.acquire(&gate);
    driver.acquire(&gate);
    driver.run();
    assert_eq!(driver.done, vec![(0, Duration::ZERO)]);
    // The second acquire's slot, at one spacing, falls inside this hold.
    gate.hold_for(secs(1));
    driver.advance(SPACING);
    assert_eq!(driver.done, vec![(0, Duration::ZERO)]);
    driver.advance(secs(1) - SPACING);
    assert_eq!(driver.done, vec![(0, Duration::ZERO), (1, secs(1))]);
    assert_eq!(clock.sleeps(), vec![SPACING, secs(1) - SPACING]);
    // The next slot is one spacing after the re-taken one.
    driver.acquire(&gate);
    driver.advance(SPACING);
    assert_eq!(driver.done[2], (2, secs(1) + SPACING));
}

#[test]
fn an_unspaced_gate_without_a_hold_is_immediate() {
    let clock = FakeClock::manual();
    let gate = gate(&clock, GatePolicy::slack());
    let mut driver = Driver::new(&clock);
    for _ in 0..3 {
        driver.acquire(&gate);
    }
    assert_eq!(
        driver.done,
        vec![
            (0, Duration::ZERO),
            (1, Duration::ZERO),
            (2, Duration::ZERO)
        ]
    );
    assert!(clock.sleeps().is_empty());
}

#[test]
fn an_unspaced_gate_waits_out_a_hold_only() {
    let clock = FakeClock::manual();
    let gate = gate(&clock, GatePolicy::slack());
    let mut driver = Driver::new(&clock);
    gate.hold_for(secs(2));
    driver.acquire(&gate);
    driver.acquire(&gate);
    driver.run();
    assert!(driver.done.is_empty());
    driver.advance(secs(2));
    assert_eq!(driver.done, vec![(0, secs(2)), (1, secs(2))]);
}

fn rate_limited(retry_after: Option<Duration>) -> Attempt {
    Attempt::RateLimited { retry_after }
}

#[test]
fn notion_retries_rate_limited_five_times_then_gives_up() {
    let budget = RetryBudget::notion();
    for so_far in 0..5 {
        assert_eq!(
            budget.decide(rate_limited(Some(secs(3))), so_far, 0),
            Decision::Retry { wait: secs(3) }
        );
    }
    assert_eq!(
        budget.decide(rate_limited(Some(secs(3))), 5, 0),
        Decision::GiveUp
    );
}

#[test]
fn notion_waits_one_second_without_a_retry_after() {
    let budget = RetryBudget::notion();
    assert_eq!(
        budget.decide(rate_limited(None), 0, 0),
        Decision::Retry { wait: secs(1) }
    );
    assert_eq!(budget.retry_after(None), secs(1));
}

#[test]
fn notion_gives_up_at_once_on_a_retry_after_over_sixty_seconds() {
    let budget = RetryBudget::notion();
    assert_eq!(
        budget.decide(rate_limited(Some(secs(61))), 0, 0),
        Decision::GiveUp
    );
    assert_eq!(
        budget.decide(rate_limited(Some(secs(60))), 0, 0),
        Decision::Retry { wait: secs(60) }
    );
    // The gate is still held for the full wait.
    assert_eq!(budget.retry_after(Some(secs(61))), secs(61));
}

#[test]
fn notion_retries_failures_twice_only_when_safe() {
    let budget = RetryBudget::notion();
    let safe = Attempt::Failure {
        safe_to_repeat: true,
    };
    let unsafe_ = Attempt::Failure {
        safe_to_repeat: false,
    };
    for so_far in 0..2 {
        assert_eq!(
            budget.decide(safe, 0, so_far),
            Decision::Retry {
                wait: Duration::ZERO
            }
        );
        assert_eq!(budget.decide(unsafe_, 0, so_far), Decision::GiveUp);
    }
    assert_eq!(budget.decide(safe, 0, 2), Decision::GiveUp);
}

#[test]
fn slack_clamps_the_retry_after_and_never_gives_up_for_a_long_one() {
    let budget = RetryBudget::slack();
    assert_eq!(
        budget.decide(rate_limited(Some(Duration::ZERO)), 0, 0),
        Decision::Retry { wait: secs(1) }
    );
    assert_eq!(
        budget.decide(rate_limited(Some(HOUR * 2)), 0, 0),
        Decision::Retry { wait: HOUR }
    );
    assert_eq!(
        budget.decide(rate_limited(Some(Duration::MAX)), 0, 0),
        Decision::Retry { wait: HOUR }
    );
    assert_eq!(
        budget.decide(rate_limited(None), 0, 0),
        Decision::Retry { wait: secs(1) }
    );
    assert_eq!(
        budget.decide(
            Attempt::Failure {
                safe_to_repeat: true
            },
            0,
            0
        ),
        Decision::GiveUp
    );
}
