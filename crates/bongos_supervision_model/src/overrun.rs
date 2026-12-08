//! Overruns: a run that goes on past what its estimate allows, sits in an uncounted wait past the
//! bound it states, or has been silent for too long. Pure functions over the watch snapshot;
//! nothing here changes anything.
//!
//! Three tests judge a live run that is neither a test-mode run nor one the healer started, and
//! that is not failed, halted or parked on a prerequisite:
//!
//! - the deadline (key `overrun:<run>:job`): the run's estimate plus margin (and
//!   `overrun_cold_minutes` while no check has passed) counted from its last progress, never
//!   later than `overrun_extend_factor` times that from its start;
//! - the wait (key `overrun:<run>:<node>`): a node's uncounted wait taken `overrun_wait_extra`
//!   times past the bound it states;
//! - the silence (key `overrun:<run>:<node>` of the try silent longest): no agent event, progress
//!   or try start for `overrun_silence_minutes`.
//!
//! While the `stall` watcher is enabled and its condition holds for a run, the deadline and the
//! silence are left to the stall key.

use crate::estimate::{EstimateSource, duration_text};
use crate::pass::{Thresholds, stall_considers, stall_silence};
use crate::snapshot::{Lifecycle, Node, NodeWaiting, Run, Snapshot, Timestamp};

const MINUTE_MS: i64 = 60_000;

/// One line of the overrun watcher, before the pass debounces it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverrunEntry {
    /// The line's key, as written: it is never normalized.
    pub key: String,
    pub run: String,
    pub text: String,
}

/// The key of the deadline line of `run`.
pub fn job_key(run: &str) -> String {
    format!("overrun:{run}:job")
}

/// The key of the line of `node` of `run`.
pub fn node_key(run: &str, node: &str) -> String {
    format!("overrun:{run}:{node}")
}

/// Whether the overrun tests look at `run` at all.
fn judged(run: &Run) -> bool {
    run.lifecycle == Lifecycle::Running
        && !run.test_mode
        && run.started_by != "healer"
        && run.attention != crate::snapshot::Attention::Prerequisite
        && !run
            .nodes
            .iter()
            .any(|node| node.waiting == NodeWaiting::Prerequisite)
}

/// A node with a try that waits on nothing in the stall watcher's list.
fn running(node: &Node) -> bool {
    node.attempt.is_some() && node.waiting == NodeWaiting::None
}

/// Every overrun line at `now`.
pub fn entries(snap: &Snapshot, th: &Thresholds, now: Timestamp) -> Vec<OverrunEntry> {
    let mut out = Vec::new();
    for run in snap.runs.iter().filter(|run| judged(run)) {
        let stalled = th.stall_enabled
            && stall_considers(run)
            && run
                .nodes
                .iter()
                .any(|node| stall_silence(node, now, th.stall_minutes).is_some());
        if stalled {
            continue;
        }
        let waits = wait_entries(run, th);
        let waiting_nodes: Vec<String> = waits.iter().map(|entry| entry.key.clone()).collect();
        out.extend(waits);
        if !run.nodes.iter().any(running) {
            continue;
        }
        out.extend(deadline_entry(snap, run, th, now));
        out.extend(
            silence_entry(snap, run, th, now).filter(|entry| !waiting_nodes.contains(&entry.key)),
        );
    }
    out
}

fn wait_entries(run: &Run, th: &Thresholds) -> Vec<OverrunEntry> {
    run.nodes
        .iter()
        .filter_map(|node| {
            let wait = node.uncounted_wait.as_ref()?;
            let (count, bound) = (wait.count?, wait.bound?);
            if u64::from(count) < u64::from(bound) + th.overrun_wait_extra {
                return None;
            }
            Some(OverrunEntry {
                key: node_key(&run.id, &node.key),
                run: run.id.clone(),
                text: format!(
                    "run {} node {} overran by wait: {} taken {count} times; limit bound {bound} \
                     plus watch.overrun_wait_extra {} (the wait states the bound)",
                    run.id, node.key, wait.reason, th.overrun_wait_extra
                ),
            })
        })
        .collect()
}

fn deadline_entry(
    snap: &Snapshot,
    run: &Run,
    th: &Thresholds,
    now: Timestamp,
) -> Option<OverrunEntry> {
    if run.overrun_dismissed {
        return None;
    }
    let row = snap.estimates.iter().find(|row| row.run == run.id)?;
    let EstimateSource::History { n } = row.source else {
        return None;
    };
    let started = run.started_at.unwrap_or(row.at);
    let cold = if run.checked {
        0
    } else {
        th.overrun_cold_minutes as i64 * MINUTE_MS
    };
    let length = row.estimate + row.margin + cold;
    let cap = started + th.overrun_extend_factor as i64 * length;
    let from = run.progress_at.unwrap_or(started);
    let limit = (from + length).min(cap);
    if now <= limit {
        return None;
    }
    let progress = run.progress_at.map_or("none".to_string(), |at| {
        format!("{} ago", duration_text(now - at))
    });
    Some(OverrunEntry {
        key: job_key(&run.id),
        run: run.id.clone(),
        text: format!(
            "run {} is past its limit by {}: started {} ago, last progress {progress}, checked \
             {}; limit is estimate {} plus margin {}{} from {n} earlier jobs, counted from the \
             last progress and capped at {} times that from the start",
            run.id,
            duration_text(now - limit),
            duration_text(now - started),
            run.checked,
            duration_text(row.estimate),
            duration_text(row.margin),
            if cold > 0 {
                format!(" plus {} until a check passes", duration_text(cold))
            } else {
                String::new()
            },
            th.overrun_extend_factor,
        ),
    })
}

fn silence_entry(
    snap: &Snapshot,
    run: &Run,
    th: &Thresholds,
    now: Timestamp,
) -> Option<OverrunEntry> {
    if now - snap.at > th.overrun_stale_minutes as i64 * MINUTE_MS {
        return None;
    }
    if run
        .time_limit_at
        .is_some_and(|end| end - now <= th.overrun_limit_guard_minutes as i64 * MINUTE_MS)
    {
        return None;
    }
    let bound = th.overrun_silence_minutes as i64 * MINUTE_MS;
    // The try that began longest ago is the one silent longest.
    let (node, last) = run
        .nodes
        .iter()
        .filter(|node| running(node))
        .filter_map(|node| {
            let last = [run.last_event_at, run.progress_at, node.try_started_at]
                .into_iter()
                .flatten()
                .max()?;
            Some((node, last))
        })
        .min_by_key(|(_, last)| *last)?;
    if now - last <= bound {
        return None;
    }
    Some(OverrunEntry {
        key: node_key(&run.id, &node.key),
        run: run.id.clone(),
        text: format!(
            "run {} node {} overran by silence: nothing for {}; limit watch.overrun_silence_minutes \
             {}; last agent event {}, last progress {}, try started {}",
            run.id,
            node.key,
            duration_text(now - last),
            th.overrun_silence_minutes,
            ago(run.last_event_at, now),
            ago(run.progress_at, now),
            ago(node.try_started_at, now),
        ),
    })
}

fn ago(at: Option<Timestamp>, now: Timestamp) -> String {
    at.map_or("never".to_string(), |at| {
        format!("{} ago", duration_text(now - at))
    })
}
