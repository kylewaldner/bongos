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
#[cfg(test)]
mod redact_table_tests;
mod sink;

pub use burst::{BURST_WINDOW, Burst};
pub use clock::Clock;
#[cfg(any(test, feature = "test-support"))]
pub use clock::FakeClock;
pub use commands::{
    CommandError, CommandRunner, NotifySendSink, OsascriptSink, notify_send_args, osascript_args,
};
pub use decide::{
    DEDUPE_CAPACITY, DEDUPE_WINDOW, Decision, Dedupe, InboxKinds, Policy, Presence, Why, decide,
};
pub use deliver::Chain;
pub use event::{Event, Source, Target, run_key};
#[cfg(any(test, feature = "test-support"))]
pub use fake::FakeSink;
pub use mac_plan::{MacPath, MacPermission, MacPlan, mac_plan};
pub use notification::Notification;
pub use sink::{NotificationSink, Undelivered};
