//! Pacing and retrying requests to a service that rate limits.
//!
//! A [`RateGate`] spaces the starts of requests and holds them all while the service asks to
//! wait. A [`RetryBudget`] decides, for one answer that was rate limited or failed, whether to
//! send the request again and after how long. The decision is pure; the caller counts attempts
//! and tells the gate about a hold.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use bongos_core::time::AsyncClock;

/// How a [`RateGate`] paces requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GatePolicy {
    /// The least time between the starts of two requests; `None` leaves starts unspaced.
    pub spacing: Option<Duration>,
    /// The longest one hold lasts, so an absurd `Retry-After` cannot stop requests for good or
    /// overflow the clock.
    pub max_hold: Duration,
}

impl GatePolicy {
    /// Notion's pacing: starts 334 ms apart, holds of at most an hour.
    pub fn notion() -> Self {
        Self {
            spacing: Some(Duration::from_millis(334)),
            max_hold: Duration::from_secs(60 * 60),
        }
    }

    /// Slack's pacing: no spacing, holds of at most an hour.
    pub fn slack() -> Self {
        Self {
            spacing: None,
            max_hold: Duration::from_secs(60 * 60),
        }
    }
}

/// Spaces the starts of requests on the injected clock and holds them all during a hold.
/// Shared by every request to one service.
pub struct RateGate {
    clock: Arc<dyn AsyncClock>,
    policy: GatePolicy,
    state: Mutex<GateState>,
}

#[derive(Default)]
struct GateState {
    /// The earliest start of the next request.
    next: Option<Instant>,
    /// No request starts before this, even one that already holds a slot.
    hold_until: Option<Instant>,
}

impl RateGate {
    /// A gate with no slot taken and no hold, timed on `clock`.
    pub fn new(clock: Arc<dyn AsyncClock>, policy: GatePolicy) -> Arc<Self> {
        Arc::new(Self {
            clock,
            policy,
            state: Mutex::new(GateState::default()),
        })
    }

    /// Waits for the next free slot. Slots are handed out in call order, so requests made
    /// together start one spacing apart. A request whose slot comes during a hold gives it up,
    /// waits the hold out and takes a new slot, so nothing starts inside a hold. Without spacing
    /// it only waits out holds.
    pub async fn acquire(&self) {
        let mut slot: Option<Instant> = None;
        loop {
            let wait = {
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                let now = self.clock.monotonic();
                match state.hold_until.filter(|hold| *hold > now) {
                    Some(hold) => {
                        slot = None;
                        hold - now
                    }
                    None => {
                        let Some(spacing) = self.policy.spacing else {
                            return;
                        };
                        let at = match slot {
                            Some(at) => at,
                            None => {
                                let at = state.next.map_or(now, |next| next.max(now));
                                state.next = Some(at + spacing);
                                slot = Some(at);
                                at
                            }
                        };
                        if at <= now {
                            return;
                        }
                        at - now
                    }
                }
            };
            self.clock.timer(wait).await;
        }
    }

    /// Starts no request before `delay` from now, cut to [`GatePolicy::max_hold`]. Holds merge by
    /// the later end, never by adding, so a shorter hold never shortens a longer one. Returns the
    /// end of the merged hold, on the clock's monotonic time.
    pub fn hold_for(&self, delay: Duration) -> Instant {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let now = self.clock.monotonic();
        let capped = delay.min(self.policy.max_hold);
        let until = now.checked_add(capped).unwrap_or(now);
        let until = state.hold_until.map_or(until, |hold| hold.max(until));
        state.hold_until = Some(until);
        if self.policy.spacing.is_some() {
            state.next = Some(state.next.map_or(until, |next| next.max(until)));
        }
        until
    }
}

/// How often and how long a request is retried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryBudget {
    /// How many times a rate-limited request is sent again before giving up.
    pub max_rate_limited: usize,
    /// How many times a request that can be repeated is sent again after a failure.
    pub max_failures: usize,
    /// The wait after a rate-limited answer without a readable `Retry-After`.
    pub default_retry_after: Duration,
    /// A `Retry-After` longer than this, after clamping, gives up at once.
    pub max_retry_after: Duration,
    /// When set, every `Retry-After` (given or default) is first kept within `(min, max)`.
    pub clamp: Option<(Duration, Duration)>,
}

/// What one answer to a request was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attempt {
    /// The service asked to wait, for `retry_after` when it said how long.
    RateLimited { retry_after: Option<Duration> },
    /// A network error or a server error; `safe_to_repeat` when sending the request twice does
    /// no harm.
    Failure { safe_to_repeat: bool },
}

/// Whether to send the request again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Send it again after `wait` (zero after a failure: the gate's next slot is the wait).
    Retry { wait: Duration },
    /// Stop and report the answer.
    GiveUp,
}

impl RetryBudget {
    /// Notion's budget: 5 rate-limited retries, 2 failure retries, a default `Retry-After` of
    /// 1 s, and a `Retry-After` over 60 s gives up at once.
    pub fn notion() -> Self {
        Self {
            max_rate_limited: 5,
            max_failures: 2,
            default_retry_after: Duration::from_secs(1),
            max_retry_after: Duration::from_secs(60),
            clamp: None,
        }
    }

    /// Slack's budget: 5 rate-limited retries, no failure retries, a default `Retry-After` of
    /// 1 s, every `Retry-After` clamped to 1 s through 1 h. `max_retry_after` equals the clamp's
    /// upper bound, so a long `Retry-After` is waited out (for an hour) and never gives up.
    pub fn slack() -> Self {
        let hour = Duration::from_secs(60 * 60);
        Self {
            max_rate_limited: 5,
            max_failures: 0,
            default_retry_after: Duration::from_secs(1),
            max_retry_after: hour,
            clamp: Some((Duration::from_secs(1), hour)),
        }
    }

    /// The wait a rate-limited answer asks for: `retry_after` or the default, clamped when the
    /// budget clamps. The caller holds the gate for this even when the decision is to give up.
    pub fn retry_after(&self, retry_after: Option<Duration>) -> Duration {
        let wait = retry_after.unwrap_or(self.default_retry_after);
        match self.clamp {
            Some((min, max)) => wait.max(min).min(max),
            None => wait,
        }
    }

    /// Decides on one `attempt`, given how many rate-limited and failure retries were already
    /// made for this request.
    pub fn decide(
        &self,
        attempt: Attempt,
        rate_limited_so_far: usize,
        failures_so_far: usize,
    ) -> Decision {
        match attempt {
            Attempt::RateLimited { retry_after } => {
                let wait = self.retry_after(retry_after);
                if rate_limited_so_far >= self.max_rate_limited || wait > self.max_retry_after {
                    Decision::GiveUp
                } else {
                    Decision::Retry { wait }
                }
            }
            Attempt::Failure { safe_to_repeat } => {
                if safe_to_repeat && failures_so_far < self.max_failures {
                    Decision::Retry {
                        wait: Duration::ZERO,
                    }
                } else {
                    Decision::GiveUp
                }
            }
        }
    }
}
