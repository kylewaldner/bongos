//! Tracks whether suggestions are accepted, and how many model calls have been made.

use crate::types::SuggestStatus;

/// Suggestions shown before acceptance is checked.
pub const DEFAULT_SILENCE_AFTER: u32 = 20;
/// Suggestions that must be accepted within a window to keep suggesting.
pub const DEFAULT_SILENCE_MIN_ACCEPTED: u32 = 1;
/// The default most model calls per diagram.
pub const DEFAULT_CALL_CAP: u32 = 300;

/// Pauses suggestions for a diagram whose suggestions are not being accepted.
///
/// Acceptance is checked each time the shown count reaches `silence_after`. If fewer than
/// `silence_min_accepted` were accepted, the diagram is paused until [`reset`](Self::reset).
/// Otherwise both counters restart, which begins a new window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcceptanceTracker {
    shown: u32,
    accepted: u32,
    paused: bool,
    silence_after: u32,
    silence_min_accepted: u32,
}

impl Default for AcceptanceTracker {
    fn default() -> Self {
        Self::new(DEFAULT_SILENCE_AFTER, DEFAULT_SILENCE_MIN_ACCEPTED)
    }
}

impl AcceptanceTracker {
    /// Creates a tracker that checks after `silence_after` shown suggestions.
    pub fn new(silence_after: u32, silence_min_accepted: u32) -> Self {
        Self {
            shown: 0,
            accepted: 0,
            paused: false,
            silence_after,
            silence_min_accepted,
        }
    }

    /// Counts a shown suggestion and pauses or starts a new window at the end of a window.
    pub fn record_shown(&mut self) {
        self.shown = self.shown.saturating_add(1);
        if !self.paused && self.shown >= self.silence_after {
            if self.accepted < self.silence_min_accepted {
                self.paused = true;
            } else {
                self.shown = 0;
                self.accepted = 0;
            }
        }
    }

    /// Counts an accepted suggestion.
    pub fn record_accepted(&mut self) {
        self.accepted = self.accepted.saturating_add(1);
    }

    /// Suggestions shown in the current window.
    pub fn shown(&self) -> u32 {
        self.shown
    }

    /// Suggestions accepted in the current window.
    pub fn accepted(&self) -> u32 {
        self.accepted
    }

    /// Whether suggestions are paused.
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Resumes suggestions and zeroes the counters.
    pub fn reset(&mut self) {
        self.shown = 0;
        self.accepted = 0;
        self.paused = false;
    }

    /// Copies the paused state into the status.
    pub fn fill_status(&self, status: &mut SuggestStatus) {
        status.paused = self.paused;
    }
}

/// Caps the number of model calls and adds up what they cost.
#[derive(Clone, Debug, PartialEq)]
pub struct CallBudget {
    calls: u32,
    spend_usd: f64,
    cap: u32,
}

impl Default for CallBudget {
    fn default() -> Self {
        Self::new(DEFAULT_CALL_CAP)
    }
}

impl CallBudget {
    /// Creates a budget allowing `cap` calls.
    pub fn new(cap: u32) -> Self {
        Self {
            calls: 0,
            spend_usd: 0.0,
            cap,
        }
    }

    /// Whether another call is allowed.
    pub fn can_call(&self) -> bool {
        self.calls < self.cap
    }

    /// Counts one call, including a cancelled one, and adds its cost. A negative or NaN cost
    /// counts as zero.
    pub fn record_call(&mut self, cost_usd: f64) {
        self.calls = self.calls.saturating_add(1);
        if cost_usd.is_finite() && cost_usd > 0.0 {
            self.spend_usd += cost_usd;
        }
    }

    /// Whether the call cap has been used up.
    pub fn cap_reached(&self) -> bool {
        !self.can_call()
    }

    /// Calls made so far.
    pub fn calls(&self) -> u32 {
        self.calls
    }

    /// Money spent so far, in US dollars.
    pub fn spend_usd(&self) -> f64 {
        self.spend_usd
    }

    /// The most calls allowed.
    pub fn cap(&self) -> u32 {
        self.cap
    }

    /// Copies the call count, cap and spend into the status.
    pub fn fill_status(&self, status: &mut SuggestStatus) {
        status.calls = self.calls;
        status.call_cap = self.cap;
        status.spend_usd = self.spend_usd;
    }
}

#[cfg(test)]
#[path = "accept_tests.rs"]
mod tests;
