//! The time, behind a trait so the view never reads the wall clock itself.

use bongos_work_model::Timestamp;

pub trait Clock {
    fn now(&self) -> Timestamp;
}

/// The real time.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        bongos_work_model::now()
    }
}

/// A clock that always says the same time, for tests.
pub struct FixedClock(pub Timestamp);

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        self.0
    }
}
