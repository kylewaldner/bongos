//! The autosave timing machine for one note: it decides when the note's text should be written,
//! given when it was edited and how earlier writes went.
//!
//! The machine is pure. It never reads a clock or starts a timer; the caller passes every time in
//! and asks [`Autosave::due`] when the next write should start. A write is due `delay` after the
//! last edit, but never later than twice `delay` after the first unwritten edit, so continuous
//! typing still writes regularly. At most one write is in flight at a time.

use std::time::{Duration, Instant};

/// Autosave timing for one note.
///
/// Edits are counted: each [`Autosave::edited`] call bumps a version number, a write records the
/// version it covers, and a successful write clears only the edits up to that version. A failed
/// write clears nothing, so no edit is ever dropped.
#[derive(Clone, Debug)]
pub struct Autosave {
    delay: Duration,
    /// Number of edits so far; the current version of the text.
    version: u64,
    /// Highest version a successful write covered.
    written: u64,
    /// Version covered by the write in flight, if any.
    in_flight: Option<u64>,
    /// Time of the first edit in the current unwritten window; the cap counts from it.
    first: Option<Instant>,
    /// Time of the last edit in the current unwritten window (or of the last failure).
    last: Option<Instant>,
    /// A flush asked for the pending write to start as soon as nothing is in flight.
    flushed: bool,
}

impl Autosave {
    /// A machine with nothing pending that writes `delay` after the last edit.
    pub fn new(delay: Duration) -> Self {
        Self {
            delay,
            version: 0,
            written: 0,
            in_flight: None,
            first: None,
            last: None,
            flushed: false,
        }
    }

    /// Records an edit made at `now`.
    pub fn edited(&mut self, now: Instant) {
        self.version += 1;
        self.first.get_or_insert(now);
        self.last = Some(now);
    }

    /// The current version: the number of edits so far. Pass it to [`Autosave::write_started`]
    /// together with the text it describes.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Whether some edit has not been written successfully yet, including edits covered by the
    /// write in flight.
    pub fn pending(&self) -> bool {
        self.version > self.written
    }

    /// When the next write should start, or `None` when nothing is pending or a write is in
    /// flight (the next one is scheduled when it finishes).
    ///
    /// The result is the earlier of `delay` after the last edit and `2 * delay` after the first
    /// unwritten edit; after a failed write it counts from the failure instead. After a flush it
    /// is `now` itself. A result at or before `now` means the write is due now; a later result is
    /// the instant to set a timer for, after which the caller asks again.
    pub fn due(&self, now: Instant) -> Option<Instant> {
        if self.in_flight.is_some() || !self.pending() {
            return None;
        }
        if self.flushed {
            return Some(now);
        }
        match (self.first, self.last) {
            (Some(first), Some(last)) => {
                Some((last + self.delay).min(first + self.delay + self.delay))
            }
            // Unreachable while edits are tracked, but never leave a pending edit unscheduled.
            _ => Some(now),
        }
    }

    /// Makes the pending write due now. If a write is in flight, the edits still pending after it
    /// succeeds are due as soon as it finishes. Does nothing when nothing is pending.
    pub fn flush(&mut self) {
        if self.pending() {
            self.flushed = true;
        }
    }

    /// Records that a write of `version` (from [`Autosave::version`]) has started. Edits made from
    /// now on open a new window for the next write. Ignored while another write is in flight.
    pub fn write_started(&mut self, version: u64) {
        if self.in_flight.is_some() {
            return;
        }
        let version = version.min(self.version);
        self.in_flight = Some(version);
        if version == self.version {
            self.first = None;
            self.last = None;
            self.flushed = false;
        }
    }

    /// Records that the write in flight finished at `now`, successfully when `ok`.
    ///
    /// Success clears the edits the write covered; edits made during it stay pending with their
    /// usual timing (due at once if a flush came during the write). Failure keeps every edit
    /// pending and makes the retry due `delay` after `now`, pushed later by further edits but
    /// capped at `2 * delay` after `now`. Does nothing when no write is in flight.
    pub fn write_finished(&mut self, ok: bool, now: Instant) {
        let Some(version) = self.in_flight.take() else {
            return;
        };
        if ok {
            self.written = self.written.max(version);
        } else if self.pending() {
            self.first = Some(now);
            self.last = Some(now);
            self.flushed = false;
        }
        if !self.pending() {
            self.first = None;
            self.last = None;
            self.flushed = false;
        }
    }
}
