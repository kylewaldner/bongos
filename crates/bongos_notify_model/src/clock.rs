//! The clock of the notifier: the shared core clock, re-exported.

pub use bongos_core::time::Clock;
#[cfg(any(test, feature = "test-support"))]
pub use bongos_core::time::FakeClock;

#[cfg(test)]
#[path = "clock_tests.rs"]
mod tests;
