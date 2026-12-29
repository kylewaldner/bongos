//! A clock for tests, moved only by hand or by its own sleeps.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::task::{Poll, Waker};
use std::time::{Duration, Instant};

use super::{AsyncClock, Clock, Timestamp};

/// A clock that moves only when told to. Clones share the clock.
///
/// It starts at a given [`Timestamp`] and at an [`Instant`] captured at creation; both move
/// together on [`FakeClock::advance`]. [`FakeClock::set`] moves only the wall-clock time.
///
/// In auto mode (the default) [`Clock::sleep`] and [`AsyncClock::timer`] advance the clock by
/// their duration and return at once. In manual mode they wait until other code advances the
/// clock past their deadline: `sleep` blocks its thread, `timer` stays pending.
#[derive(Clone, Default)]
pub struct FakeClock(Arc<Shared>);

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    now: Timestamp,
    base: Instant,
    elapsed: Duration,
    manual: bool,
    sleeps: Vec<Duration>,
    wakers: Vec<Waker>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            now: Timestamp::default(),
            base: Instant::now(),
            elapsed: Duration::ZERO,
            manual: false,
            sleeps: Vec::new(),
            wakers: Vec::new(),
        }
    }
}

impl std::fmt::Debug for FakeClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.state();
        f.debug_struct("FakeClock")
            .field("now", &state.now)
            .field("elapsed", &state.elapsed)
            .field("manual", &state.manual)
            .finish_non_exhaustive()
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl FakeClock {
    /// A clock at the Unix epoch, in auto mode.
    pub fn new() -> Self {
        Self::default()
    }

    /// A clock at `start`, in auto mode.
    pub fn starting_at(start: Timestamp) -> Self {
        let clock = Self::default();
        clock.state().now = start;
        clock
    }

    /// A clock at the Unix epoch whose sleeps and timers wait for [`FakeClock::advance`].
    pub fn manual() -> Self {
        let clock = Self::default();
        clock.set_manual(true);
        clock
    }

    /// Switches between manual mode (sleeps and timers wait for an advance) and auto mode
    /// (they advance the clock themselves). Sleeps already waiting keep waiting.
    pub fn set_manual(&self, manual: bool) {
        self.state().manual = manual;
    }

    /// Moves the wall-clock time and the monotonic instant forward by `duration`, and releases
    /// every sleep and timer whose deadline it reaches.
    pub fn advance(&self, duration: Duration) {
        let wakers = {
            let mut state = self.state();
            state.now = state.now.saturating_add(duration);
            state.elapsed = state.elapsed.saturating_add(duration);
            std::mem::take(&mut state.wakers)
        };
        self.0.changed.notify_all();
        for waker in wakers {
            waker.wake();
        }
    }

    /// Sets the wall-clock time. The monotonic instant, [`FakeClock::elapsed`] and the deadlines
    /// of waiting sleeps do not move.
    pub fn set(&self, now: Timestamp) {
        self.state().now = now;
    }

    /// Every duration asked of `sleep` or `timer`, in the order asked.
    pub fn sleeps(&self) -> Vec<Duration> {
        self.state().sleeps.clone()
    }

    /// The total advanced since creation, by [`FakeClock::advance`] and by auto-mode sleeps.
    pub fn elapsed(&self) -> Duration {
        self.state().elapsed
    }

    /// Blocks until `sleep` and `timer` have been asked for `count` durations in all, so a test
    /// can advance a manual clock only once the sleep it means to release has its deadline.
    pub fn wait_for_sleeps(&self, count: usize) {
        let mut state = self.state();
        while state.sleeps.len() < count {
            state = self
                .0
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state()
    }

    /// Records a sleep of `duration`; in auto mode advances by it and returns `None`, in manual
    /// mode returns the elapsed time it waits for.
    fn begin_sleep(&self, duration: Duration) -> Option<Duration> {
        let deadline = {
            let mut state = self.state();
            state.sleeps.push(duration);
            state.manual.then(|| state.elapsed.saturating_add(duration))
        };
        self.0.changed.notify_all();
        if deadline.is_none() {
            self.advance(duration);
        }
        deadline
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        self.state().now
    }

    fn monotonic(&self) -> Instant {
        let state = self.state();
        state.base + state.elapsed
    }

    fn sleep(&self, duration: Duration) {
        let Some(deadline) = self.begin_sleep(duration) else {
            return;
        };
        let mut state = self.state();
        while state.elapsed < deadline {
            state = self
                .0
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl AsyncClock for FakeClock {
    fn timer(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let Some(deadline) = self.begin_sleep(duration) else {
            return Box::pin(std::future::ready(()));
        };
        let shared = Arc::clone(&self.0);
        Box::pin(std::future::poll_fn(move |cx| {
            let mut state = shared.state();
            if state.elapsed >= deadline {
                return Poll::Ready(());
            }
            if !state.wakers.iter().any(|waker| waker.will_wake(cx.waker())) {
                state.wakers.push(cx.waker().clone());
            }
            Poll::Pending
        }))
    }
}
