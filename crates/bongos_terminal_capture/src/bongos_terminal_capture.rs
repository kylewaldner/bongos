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
//! * [`Mark::StderrApart`] makes the open record separable and gives it the
//!   next window of the standard error stream (see below).
//!
//! A record that is still open (no end time) is the running command; see
//! [`CaptureStore::running`].
//!
//! # Standard error on a stream of its own
//!
//! A terminal can read its commands' standard error on a second PTY, through a
//! reader that runs apart from the one that reads the marks, so neither reader
//! knows how far the other got. The shell therefore bounds each command's
//! standard error with markers in that stream ([`StderrPiece::Start`] and
//! [`StderrPiece::End`], given to [`CaptureStore::stderr_window_start`] and
//! [`CaptureStore::stderr_window_end`]): the bytes between the n-th start and
//! its end are a window, and the n-th window belongs to the record that applied
//! the n-th [`Mark::StderrApart`], whenever each side arrives.
//!
//! * A window read before its record's [`Mark::StderrApart`] is held (at most
//!   [`MAX_HELD_STDERR_BYTES`] across windows) and joins the record when the
//!   mark is applied.
//! * A [`Mark::CommandEnd`] applied before the record's window ended leaves the
//!   record open, taking standard error only, until the end marker comes
//!   ([`CaptureStore::stderr_end_pending`]); the end time and exit status are
//!   those of the mark. [`CaptureStore::finish_stderr_end`] closes it without
//!   the marker, and so does the next record's start.
//! * Standard error outside every window (a background job writing between
//!   commands) is not recorded. A start marker while a window is open ends that
//!   window first.
//! * Until the first marker or [`Mark::StderrApart`], standard error goes to the
//!   running record, as with a terminal that pushes it directly.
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
pub use scanner::{Scanner, StderrPiece, StderrScanner, encode_mark, encode_stderr_marker};
pub use store::{
    COMMAND_LIMIT_BYTES, CaptureHandle, CaptureStore, HEAD_BYTES, Limits, MAX_HELD_STDERR_BYTES,
    MAX_RECORDS, TAIL_BYTES, TOTAL_LIMIT_BYTES, new_handle, system_handle,
};
pub use text::{Delivery, Note, StreamChoice, deliver};
