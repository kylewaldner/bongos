//! Pure model for desktop notifications: events, the privacy-filtered
//! notification, the delivery sink trait and a clock abstraction.

mod burst;
mod clock;
mod commands;
mod decide;
mod deliver;
mod event;
#[cfg(any(test, feature = "test-support"))]
mod fake;
mod mac_plan;
mod notification;
mod sink;

pub use burst::{BURST_WINDOW, Burst};
pub use clock::Clock;
pub use decide::{
    DEDUPE_CAPACITY, DEDUPE_WINDOW, Decision, Dedupe, InboxKinds, Policy, Presence, Why, decide,
};
#[cfg(any(test, feature = "test-support"))]
pub use clock::FakeClock;
pub use event::{Event, Source, Target};
#[cfg(any(test, feature = "test-support"))]
pub use fake::FakeSink;
pub use notification::Notification;
pub use sink::{NotificationSink, Undelivered};
