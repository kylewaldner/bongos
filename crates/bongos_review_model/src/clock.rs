//! The clock that ages, "as of" times and posting markers read. The app uses [`SystemClock`];
//! tests use [`FakeClock`], which moves only when told, so no test reads the wall clock.

use std::sync::Mutex;
use std::time::{Duration, SystemTime};

/// The current time. `Send + Sync`, so it can be shared with background tasks.
pub trait Clock: Send + Sync {
    fn now(&self) -> SystemTime;
}

/// The wall clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// A clock that stays at its time until [`FakeClock::advance`] or [`FakeClock::set`] moves it.
pub struct FakeClock {
    now: Mutex<SystemTime>,
}

impl FakeClock {
    pub fn new(start: SystemTime) -> Self {
        Self {
            now: Mutex::new(start),
        }
    }

    /// A clock at `seconds` after the Unix epoch, or at the epoch when that time cannot be
    /// represented.
    pub fn at_unix_seconds(seconds: u64) -> Self {
        let start = SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_secs(seconds))
            .unwrap_or(SystemTime::UNIX_EPOCH);
        Self::new(start)
    }

    /// Moves the clock forward. A step past the largest representable time leaves it unchanged.
    pub fn advance(&self, by: Duration) {
        let mut now = self
            .now
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(later) = now.checked_add(by) {
            *now = later;
        }
    }

    pub fn set(&self, to: SystemTime) {
        *self
            .now
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = to;
    }
}

impl Clock for FakeClock {
    fn now(&self) -> SystemTime {
        *self
            .now
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}
