use std::sync::Arc;

use chrono::{DateTime, FixedOffset, Local, TimeDelta};
use parking_lot::Mutex;

/// A local wall-clock time together with the local UTC offset it was read at.
pub type LocalTime = DateTime<FixedOffset>;

/// A source of local wall time. The store reads it for each command's start and
/// end, so tests can inject a [`FakeClock`].
pub trait Clock: Send + Sync {
    fn now(&self) -> LocalTime;
}

/// The real local time.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> LocalTime {
        Local::now().fixed_offset()
    }
}

/// A clock that only moves when told to. Clones share the same time.
#[derive(Clone, Debug)]
pub struct FakeClock {
    time: Arc<Mutex<LocalTime>>,
}

impl FakeClock {
    pub fn new(time: LocalTime) -> Self {
        Self {
            time: Arc::new(Mutex::new(time)),
        }
    }

    pub fn set(&self, time: LocalTime) {
        *self.time.lock() = time;
    }

    pub fn advance(&self, delta: TimeDelta) {
        let mut time = self.time.lock();
        *time += delta;
    }
}

impl Clock for FakeClock {
    fn now(&self) -> LocalTime {
        *self.time.lock()
    }
}
