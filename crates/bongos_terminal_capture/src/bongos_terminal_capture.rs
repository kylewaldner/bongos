//! A bounded, memory-only record of the commands a terminal ran and the output
//! each one produced.
//!
//! The terminal feeds shell integration marks ([`Mark`]) and output bytes into a
//! [`CaptureStore`]; readers ask it for [`CommandRecord`]s. The crate has no UI
//! dependency and no IO of any kind.
//!
//! # First use and the empty state
//!
//! A new store holds no records: [`CaptureStore::records`] is empty and
//! [`CaptureStore::last`] is `None`. Output pushed while no record is open (before
//! the first [`Mark::CommandStart`] or [`Mark::OutputStart`], or after a
//! [`Mark::CommandEnd`]) is not recorded.
//!
//! # Records and marks
//!
//! * [`Mark::PromptStart`] does not change the records; it sets
//!   [`CaptureStore::integration_active`], which stays true from then on.
//! * [`Mark::CommandStart`] opens a record (ids start at 1 and only increase). A
//!   record that was still open is closed first, with no exit status.
//! * [`Mark::OutputStart`] opens a record with an empty command line and an empty
//!   directory when none is open; otherwise it changes nothing.
//! * [`Mark::CommandEnd`] closes the open record, if any, with its exit status
//!   (`None` when the shell did not report one).
//!
//! A record that is still open (no end time) is the running command; see
//! [`CaptureStore::running`].
//!
//! # Limits
//!
//! These are constants, not settings: [`COMMAND_LIMIT_BYTES`] per command (the
//! first [`HEAD_BYTES`] and the most recent [`TAIL_BYTES`] are kept, the lines
//! and bytes dropped between them are counted), [`TOTAL_LIMIT_BYTES`] across the
//! store (whole oldest records are dropped first; the record being written is
//! never dropped) and [`MAX_RECORDS`] records (oldest dropped first). Only
//! retained output bytes count toward the total; command lines and directories
//! do not.
//!
//! # Privacy and crash behavior
//!
//! Captured output lives in memory only. It is never written to disk or logged,
//! the crate has no file IO and no log macros, and no type here implements
//! `Serialize` or `Deserialize`. `Debug` output shows sizes and counts, never
//! output, command or directory text. A crash loses the records; nothing is
//! recovered on the next start.
//!
//! # Concurrency and lifetime
//!
//! A [`CaptureHandle`] is one mutex around one store. Writers hold the lock for
//! one chunk of output or one mark; readers hold it only long enough to copy what
//! they need. The store lives and dies with the terminal that owns it.

pub mod clock;
pub mod mark;
pub mod record;
pub mod scanner;
pub mod store;
pub mod text;

#[cfg(test)]
mod store_tests;

pub use clock::{Clock, FakeClock, LocalTime, SystemClock};
pub use mark::{Mark, Stream};
pub use record::{CommandRecord, OutputChunk};
pub use scanner::{Scanner, encode_mark};
pub use store::{
    COMMAND_LIMIT_BYTES, CaptureHandle, CaptureStore, HEAD_BYTES, Limits, MAX_RECORDS, TAIL_BYTES,
    TOTAL_LIMIT_BYTES, new_handle, system_handle,
};
pub use text::{Delivery, Note, StreamChoice, deliver};
