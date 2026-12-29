//! Clocks, timestamps and the formatters of durations and ages.
//!
//! [`Timestamp`] is an instant in milliseconds since the Unix epoch. [`Clock`] gives the current
//! time, a monotonic instant and a blocking sleep; [`AsyncClock`] adds a timer future.
//! [`SystemClock`] reads the real clock, and `FakeClock` (with the `test-support` feature) is
//! moved by hand. [`serde_as`] stores a [`Timestamp`] the ways the bongos files store one today.

mod clock;
#[cfg(any(test, feature = "test-support"))]
mod fake;
mod format;
mod parse;
pub mod serde_as;
mod timestamp;

#[cfg(test)]
mod time_tests;

pub use clock::{AsyncClock, Clock, SystemClock};
#[cfg(any(test, feature = "test-support"))]
pub use fake::FakeClock;
pub use format::{
    AgeStyle, DurationStyle, format_age, format_duration, format_duration_short,
    format_optional_age,
};
pub use parse::parse_duration;
pub use timestamp::Timestamp;
