//! Dead holds of hosted job slots: which pool holds belong to a slot that has no run behind them.
//!
//! A slot engine holds pools for the job it runs. If the job's run is gone, the hold is dead and
//! may be released. The judgment is pure: the caller passes the holds, the listing of runs per
//! slot and the clock.

use crate::grant::Timestamp;

/// An engine is a slot engine when its id starts with this prefix (`hosted-<kind>-<slot>`).
pub const SLOT_ENGINE_PREFIX: &str = "hosted-";

/// The input view of one pool hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolHold {
    pub pool: String,
    pub engine: String,
    pub ticket: u64,
    pub since: Timestamp,
}

/// What is known of one slot's runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotRuns {
    /// The slot's engine id.
    pub engine: String,
    /// The creation time of the slot's newest live or queued run, if any.
    pub live_run_created_at: Option<Timestamp>,
    /// The time of the slot's latest start, if any.
    pub recent_start: Option<Timestamp>,
}

/// Why a hold is dead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeadReason {
    /// The slot has no live run and no start within the grace period.
    NoLiveRun,
    /// The slot's live run was created after the hold, so the hold belongs to an earlier job.
    NewerRun { run_created_at: Timestamp },
}

impl DeadReason {
    /// A short human line.
    pub fn text(&self) -> String {
        match self {
            DeadReason::NoLiveRun => "no live run".to_string(),
            DeadReason::NewerRun { .. } => "live run is newer than the hold".to_string(),
        }
    }
}

/// A hold judged dead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeadHold {
    pub pool: String,
    pub engine: String,
    pub ticket: u64,
    pub since: Timestamp,
    pub reason: DeadReason,
}

/// Judge the holds of slot engines.
///
/// `slots` is `None` when the run listing is incomplete; then nothing is judged. A hold whose
/// engine does not start with `SLOT_ENGINE_PREFIX` is never judged. A slot missing from the
/// listing has no run and no start. `listing_whole` says the listing shows every run that can
/// still be live; when it does not (a bounded listing whose oldest run is too new), a slot with no
/// listed live run may have one beyond the listing, so its absence proves nothing. A slot-engine
/// hold is dead when:
/// - the listing is whole and the slot has no live run and no start within `grace_seconds` of
///   `now` (a start exactly at the edge of the grace is kept), or
/// - the slot has a live run created strictly after the hold's `since` plus `skew_seconds`.
///
/// A live run created within the skew of `since` is the hold's own job and keeps it. A slot with
/// a live run that is not newer keeps the hold whatever its last start. The output keeps the input
/// order.
pub fn judge(
    holds: &[PoolHold],
    slots: Option<&[SlotRuns]>,
    listing_whole: bool,
    now: Timestamp,
    grace_seconds: u32,
    skew_seconds: u32,
) -> Vec<DeadHold> {
    let Some(slots) = slots else {
        return Vec::new();
    };
    let mut dead = Vec::new();
    for hold in holds {
        if !hold.engine.starts_with(SLOT_ENGINE_PREFIX) {
            continue;
        }
        let runs = slots.iter().find(|slot| slot.engine == hold.engine);
        let live = runs.and_then(|slot| slot.live_run_created_at);
        let start = runs.and_then(|slot| slot.recent_start);
        let reason = match live {
            None => {
                let started_recently =
                    start.is_some_and(|at| at.plus_seconds(grace_seconds) >= now);
                if started_recently || !listing_whole {
                    continue;
                }
                DeadReason::NoLiveRun
            }
            Some(created) => {
                if created > hold.since.plus_seconds(skew_seconds) {
                    DeadReason::NewerRun {
                        run_created_at: created,
                    }
                } else {
                    continue;
                }
            }
        };
        dead.push(DeadHold {
            pool: hold.pool.clone(),
            engine: hold.engine.clone(),
            ticket: hold.ticket,
            since: hold.since,
            reason,
        });
    }
    dead
}
