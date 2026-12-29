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

use bongos_core::time::{AgeStyle, Timestamp as CoreTimestamp, format_optional_age};

use crate::estimate::{EstimateSource, duration_text};
use crate::heal::OverrunStop;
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
    format_optional_age(
        at.map(CoreTimestamp::from_unix_millis),
        CoreTimestamp::from_unix_millis(now),
        AgeStyle::SpacedOrNever,
    )
}

/// The name of the watcher whose lines these are.
pub const WATCHER: &str = "overrun";

/// The prefix every overrun line's key starts with.
pub const KEY_PREFIX: &str = "overrun:";

/// Which test an overrun line names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverrunTest {
    /// The run is past its estimate plus margin with no progress. It never stops a try.
    Deadline,
    /// A node took one uncounted wait past its stated bound; `reason` is the wait's reason.
    Wait { reason: String },
    /// A running try heard nothing for longer than the silence bound.
    Silence,
}

impl OverrunTest {
    /// Whether this is one of the hard tests (a wait or a silence), the only ones that may stop a
    /// try.
    pub fn is_hard(&self) -> bool {
        !matches!(self, Self::Deadline)
    }

    /// The cause a stop records: the test, and for a wait its reason. Two stops have the same
    /// cause when these are equal.
    pub fn cause(&self) -> String {
        match self {
            Self::Deadline => "deadline".to_string(),
            Self::Wait { reason } => format!("wait: {reason}"),
            Self::Silence => "silence".to_string(),
        }
    }
}

/// An overrun line as the coordinator reads it back from its key and text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverrunLine {
    pub run: String,
    /// The node the line is about; `None` for the deadline line.
    pub node: Option<String>,
    pub test: OverrunTest,
    /// The snapshot values the line read, as its text words them ("build taken 4 times",
    /// "nothing for 50 m"): what a triage must quote for its cause to count.
    pub values: Vec<String>,
}

const WAIT_MARK: &str = " overran by wait: ";
const SILENCE_MARK: &str = " overran by silence: ";
const DEADLINE_MARK: &str = " is past its limit by ";

/// Whether `key` is an overrun line's key.
pub fn is_overrun_key(key: &str) -> bool {
    key.starts_with(KEY_PREFIX)
}

fn has_digit(text: &str) -> bool {
    text.chars().any(|c| c.is_ascii_digit())
}

/// Reads the line of `run` with `key` and `text` (as [`entries`] wrote them); `None` when the
/// key is not an overrun key of `run` or the text names no test.
pub fn read_line(run: &str, key: &str, text: &str) -> Option<OverrunLine> {
    let rest = key.strip_prefix(&format!("{KEY_PREFIX}{run}:"))?;
    if rest == "job" {
        let at = text.find(DEADLINE_MARK)? + DEADLINE_MARK.len();
        let after = &text[at..];
        let (past, read) = after.split_once(": ")?;
        let read = read.split("; limit").next().unwrap_or(read);
        let mut values = vec![format!("past its limit by {past}")];
        values.extend(
            read.split(", ")
                .map(str::trim)
                .filter(|value| has_digit(value))
                .map(str::to_string),
        );
        return Some(OverrunLine {
            run: run.to_string(),
            node: None,
            test: OverrunTest::Deadline,
            values,
        });
    }
    let node = Some(rest.to_string());
    if let Some(at) = text.find(WAIT_MARK) {
        let after = &text[at + WAIT_MARK.len()..];
        let read = after.split("; limit").next().unwrap_or(after).trim();
        let reason = read
            .rsplit_once(" taken ")
            .map_or(read, |(reason, _)| reason);
        return Some(OverrunLine {
            run: run.to_string(),
            node,
            test: OverrunTest::Wait {
                reason: reason.to_string(),
            },
            values: vec![read.to_string()],
        });
    }
    let at = text.find(SILENCE_MARK)?;
    let after = &text[at + SILENCE_MARK.len()..];
    let mut parts = after.split("; ");
    let mut values = Vec::new();
    if let Some(first) = parts.next() {
        values.push(first.trim().to_string());
    }
    if let Some(last) = after.split("; ").last() {
        values.extend(
            last.split(", ")
                .map(str::trim)
                .filter(|value| has_digit(value) && !value.starts_with("limit "))
                .map(str::to_string),
        );
    }
    values.retain(|value| has_digit(value));
    values.dedup();
    Some(OverrunLine {
        run: run.to_string(),
        node,
        test: OverrunTest::Silence,
        values,
    })
}

/// Whether `evidence` quotes one of `values` (a snapshot value of the line, word for word).
pub fn quotes_values(evidence: &[String], values: &[String]) -> bool {
    values.iter().any(|value| {
        !value.trim().is_empty() && evidence.iter().any(|item| item.contains(value.trim()))
    })
}

/// What a person or the score knows of how an alerted run went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoreInput {
    pub started_at: Timestamp,
    /// When the run ended and whether it succeeded; `None` while it runs.
    pub ended: Option<(Timestamp, bool)>,
    /// L: the run's estimate plus margin (and the cold minutes); `None` without an estimate.
    pub length: Option<i64>,
    /// `watch.overrun_extend_factor`.
    pub extend_factor: u64,
    /// Every `progress_at` the run had, in any order.
    pub progress: Vec<Timestamp>,
    /// `watch.overrun_silence_minutes`.
    pub silence_minutes: u64,
}

/// How an overrun alert scored once its run was known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Score {
    /// The run is still going: too early to say.
    Open,
    /// The alert was right, or nothing shows it was wrong.
    True,
    /// The run succeeded within `overrun_extend_factor` times L and its progress never aged past
    /// the silence bound: the alert was false.
    False,
}

/// Scores an overrun alert: false when its run ended succeeded within `extend_factor` times L
/// and `progress_at` never aged past the silence bound (counting from the start to the end).
pub fn score(input: &ScoreInput) -> Score {
    let Some((ended, succeeded)) = input.ended else {
        return Score::Open;
    };
    if !succeeded {
        return Score::True;
    }
    let Some(length) = input.length else {
        return Score::True;
    };
    let within = ended - input.started_at <= input.extend_factor as i64 * length;
    let mut times: Vec<Timestamp> = input
        .progress
        .iter()
        .copied()
        .filter(|at| *at >= input.started_at && *at <= ended)
        .collect();
    times.push(input.started_at);
    times.push(ended);
    times.sort_unstable();
    let bound = input.silence_minutes as i64 * MINUTE_MS;
    let fresh = times.windows(2).all(|pair| pair[1] - pair[0] <= bound);
    if within && fresh {
        Score::False
    } else {
        Score::True
    }
}

/// What `overrun: explain` says of `run`: its estimate and source, its limit, its progress, its
/// uncounted waits and which test fires, or why none does.
pub fn explain(snap: &Snapshot, run_id: &str, th: &Thresholds, now: Timestamp) -> String {
    let Some(run) = snap.runs.iter().find(|run| run.id == run_id) else {
        return format!("run {run_id} is not in the watch snapshot");
    };
    let mut out = format!("run {run_id}\n");
    let started = run.started_at;
    match snap.estimates.iter().find(|row| row.run == run.id) {
        Some(row) => match row.source {
            EstimateSource::History { n } => {
                let cold = if run.checked {
                    0
                } else {
                    th.overrun_cold_minutes as i64 * MINUTE_MS
                };
                let length = row.estimate + row.margin + cold;
                out.push_str(&format!(
                    "estimate: {} plus margin {} from {n} earlier jobs{}\n",
                    duration_text(row.estimate),
                    duration_text(row.margin),
                    if cold > 0 {
                        format!(", plus {} until a check passes", duration_text(cold))
                    } else {
                        String::new()
                    }
                ));
                let start = started.unwrap_or(row.at);
                let cap = start + th.overrun_extend_factor as i64 * length;
                let limit = (run.progress_at.unwrap_or(start) + length).min(cap);
                let left = limit - now;
                out.push_str(&format!(
                    "limit: {} (counted from the last progress, capped at {} times L from the start)\n",
                    if left >= 0 {
                        format!("in {}", duration_text(left))
                    } else {
                        format!("passed {} ago", duration_text(-left))
                    },
                    th.overrun_extend_factor
                ));
            }
            EstimateSource::Fallback => out.push_str(
                "estimate: none (fewer earlier jobs than watch.estimate_min_jobs): no deadline; only a wait or a silence can fire\n",
            ),
        },
        None => out.push_str("estimate: none recorded: no deadline\n"),
    }
    if run.overrun_dismissed {
        out.push_str("dismissed: no deadline line (the wait and silence tests stay)\n");
    }
    out.push_str(&format!("progress: {}\n", ago(run.progress_at, now)));
    let waits: Vec<String> = run
        .nodes
        .iter()
        .filter_map(|node| {
            let wait = node.uncounted_wait.as_ref()?;
            Some(format!(
                "{}: {} taken {} times, bound {}",
                node.key,
                wait.reason,
                wait.count.map_or("?".to_string(), |n| n.to_string()),
                wait.bound
                    .map_or("none stated".to_string(), |n| n.to_string()),
            ))
        })
        .collect();
    if waits.is_empty() {
        out.push_str("uncounted waits: none\n");
    } else {
        out.push_str(&format!("uncounted waits: {}\n", waits.join("; ")));
    }
    let only = Snapshot {
        runs: vec![run.clone()],
        ..snap.clone()
    };
    let fired = entries(&only, th, now);
    if fired.is_empty() {
        let why = if !judged(run) {
            "the run is not judged (not running, a test-mode run, started by the healer, or parked on a prerequisite)"
        } else if th.stall_enabled
            && stall_considers(run)
            && run
                .nodes
                .iter()
                .any(|node| stall_silence(node, now, th.stall_minutes).is_some())
        {
            "the stall watcher speaks for it"
        } else {
            "it is within its limit, its waits and its silence bound"
        };
        out.push_str(&format!("fires: nothing; {why}\n"));
    } else {
        for entry in fired {
            out.push_str(&format!("fires: {}\n", entry.text));
        }
    }
    out
}

/// What the coordinator knows when an overrun line may stop a try.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopFacts<'a> {
    pub test: &'a OverrunTest,
    /// Healing is on for the run.
    pub healing_on: bool,
    /// `heal.overrun_cancel` is on.
    pub cancel_on: bool,
    /// The task's (or run's) last stop row.
    pub row: Option<&'a OverrunStop>,
    /// The stop of `row` was carried out or refused (its log row exists); `false` when the
    /// writer stopped between writing the row and stopping the try.
    pub row_done: bool,
    /// The run's last progress.
    pub progress_at: Option<Timestamp>,
    /// The newest stop row of the project, of any task or run.
    pub last_stop_at: Option<Timestamp>,
    /// `watch.interval_seconds`, in milliseconds.
    pub interval_ms: i64,
    pub now: Timestamp,
}

/// Whether and how an overrun line stops a try.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopPlan {
    /// A passed deadline alone stops nothing.
    NotHard,
    /// Healing is off for the run, or `heal.overrun_cancel` is off.
    Off,
    /// Another stop was made less than one interval ago.
    Interval,
    /// A second stop on the same cause before progress: the line goes to the person.
    Person(String),
    /// Stop the try; `uncounted` when it is the task's first stop since its last progress.
    Stop { uncounted: bool },
}

/// The stop rules: only a hard test with healing and `heal.overrun_cancel` on stops; the first
/// stop of a task since its last progress is uncounted; a second stop on the same cause before
/// progress goes to the person; at most one stop per interval.
pub fn plan_stop(facts: &StopFacts<'_>) -> StopPlan {
    if !facts.test.is_hard() {
        return StopPlan::NotHard;
    }
    if !facts.healing_on || !facts.cancel_on {
        return StopPlan::Off;
    }
    let fresh = facts
        .row
        .is_none_or(|row| facts.progress_at.is_some_and(|at| at > row.at));
    if let Some(row) = facts.row
        && !fresh
        && facts.row_done
        && row.cause == facts.test.cause()
    {
        return StopPlan::Person(format!(
            "a second overrun stop on the same cause ({}) before any progress",
            row.cause
        ));
    }
    if facts
        .last_stop_at
        .is_some_and(|at| facts.now - at < facts.interval_ms)
    {
        return StopPlan::Interval;
    }
    let uncounted = fresh || facts.row.is_some_and(|row| !row.uncounted_used);
    StopPlan::Stop { uncounted }
}

/// The deadline of `run`: its last progress (its start when none) plus L, capped at its start
/// plus `overrun_extend_factor` times L; `None` without an estimate from history.
pub fn limit(snap: &Snapshot, run: &Run, th: &Thresholds) -> Option<Timestamp> {
    let row = snap.estimates.iter().find(|row| row.run == run.id)?;
    if !matches!(row.source, EstimateSource::History { .. }) {
        return None;
    }
    let started = run.started_at.unwrap_or(row.at);
    let cold = if run.checked {
        0
    } else {
        th.overrun_cold_minutes as i64 * MINUTE_MS
    };
    let length = row.estimate + row.margin + cold;
    let cap = started + th.overrun_extend_factor as i64 * length;
    Some((run.progress_at.unwrap_or(started) + length).min(cap))
}

/// What `overrun: status` says: the live runs with their elapsed time and limit, the recent
/// overrun lines and stops (`records`, newest first, as their log rows' text), and whether
/// `heal.overrun_cancel` is on.
pub fn status_text(
    snap: Option<&Snapshot>,
    th: &Thresholds,
    now: Timestamp,
    records: &[String],
    cancel_on: bool,
) -> String {
    let mut out = format!(
        "heal.overrun_cancel: {}\n\nLive runs:\n",
        if cancel_on {
            "on (a wait or a silence may stop a try)"
        } else {
            "off (nothing is stopped)"
        }
    );
    let live: Vec<&Run> = snap
        .map(|snap| {
            snap.runs
                .iter()
                .filter(|run| run.lifecycle == Lifecycle::Running)
                .collect()
        })
        .unwrap_or_default();
    if live.is_empty() {
        out.push_str("(none)\n");
    }
    for run in live {
        let elapsed = run
            .started_at
            .map_or("unknown".to_string(), |at| duration_text(now - at));
        let deadline = snap.and_then(|snap| limit(snap, run, th)).map_or(
            "no deadline (no estimate)".to_string(),
            |at| {
                if at >= now {
                    format!("limit in {}", duration_text(at - now))
                } else {
                    format!("past its limit by {}", duration_text(now - at))
                }
            },
        );
        out.push_str(&format!("- {}: running {elapsed}; {deadline}\n", run.id));
    }
    out.push_str("\nRecent overrun lines and stops:\n");
    if records.is_empty() {
        out.push_str("(none)\n");
    }
    for record in records.iter().take(20) {
        out.push_str(&format!("- {record}\n"));
    }
    out
}
