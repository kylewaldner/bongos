//! When the watcher host leaves: the work is over and nobody is left to watch.

use crate::snapshot::{Snapshot, Timestamp};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Stay,
    Exit,
}

pub fn decide(
    last_snapshot: Option<&Snapshot>,
    writer_alive: bool,
    now: Timestamp,
    linger_minutes: u64,
    handover_timeout_seconds: u64,
) -> Decision {
    let Some(snapshot) = last_snapshot else {
        return Decision::Stay;
    };
    if let Some(handover) = &snapshot.handover
        && now - handover.since.unwrap_or(snapshot.at) < handover_timeout_seconds as i64 * 1000
    {
        return Decision::Stay;
    }
    if snapshot.live {
        return Decision::Stay;
    }
    let lingered = now - snapshot.at >= linger_minutes as i64 * 60_000;
    if lingered || !writer_alive {
        Decision::Exit
    } else {
        Decision::Stay
    }
}
