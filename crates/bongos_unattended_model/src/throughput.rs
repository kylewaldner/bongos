//! The throughput report: finished work items per hour per lane and in total over a window, each
//! lane's idle gaps with their reasons, and a "Routing" section of recommendations. Pure over the
//! ledger's rows; it reads nothing, starts nothing and writes nothing, the routing table
//! included.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;

use crate::ledger::{
    DispatcherEvent, DispatcherRow, JobOutcome, JobRow, LaneStateRow, WaitKind, WaitRow,
};

/// The stretch of time a report covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Window {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

impl Window {
    pub fn hours(&self) -> f64 {
        (self.end - self.start).num_seconds().max(0) as f64 / 3600.0
    }

    /// The window of the last `hours` hours before `now`.
    pub fn last_hours(hours: i64, now: DateTime<Utc>) -> Self {
        Self {
            start: now - Duration::hours(hours.max(1)),
            end: now,
        }
    }

    /// The default window: since the last `Started` dispatcher row, else the last 24 hours.
    pub fn since_last_start(dispatcher: &[DispatcherRow], now: DateTime<Utc>) -> Self {
        let start = dispatcher
            .iter()
            .filter(|row| row.event == DispatcherEvent::Started)
            .filter_map(|row| DateTime::parse_from_rfc3339(&row.at).ok())
            .map(|at| at.with_timezone(&Utc))
            .filter(|at| *at <= now)
            .max();
        match start {
            Some(start) => Self { start, end: now },
            None => Self::last_hours(24, now),
        }
    }
}

/// Why a lane did not work for a stretch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", content = "detail", rename_all = "snake_case")]
pub enum GapReason {
    /// The picker had nothing for the lane, with what it said.
    Picker(String),
    /// A pool held the lane's run back.
    Pool,
    /// The run waited out a usage limit.
    UsageLimit,
    /// The lane was halted.
    Halt,
    /// The lane was stopped.
    Stopped,
    /// The run waited on another part of the environment.
    Environment,
}

impl GapReason {
    pub fn label(&self) -> String {
        match self {
            Self::Picker(text) if text.is_empty() => "picker".to_string(),
            Self::Picker(text) => format!("picker: {text}"),
            Self::Pool => "pool".to_string(),
            Self::UsageLimit => "usage limit".to_string(),
            Self::Halt => "halt".to_string(),
            Self::Stopped => "stopped".to_string(),
            Self::Environment => "environment".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IdleGap {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
    pub minutes: f64,
    #[serde(flatten)]
    pub reason: GapReason,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LaneThroughput {
    pub lane: String,
    pub finished: u32,
    pub per_hour: f64,
    pub idle_minutes: f64,
    pub gaps: Vec<IdleGap>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Report {
    pub window: Window,
    /// The work kinds counted; empty is every kind.
    pub kinds: Vec<String>,
    pub lanes: Vec<LaneThroughput>,
    pub finished: u32,
    pub per_hour: f64,
    pub routing: Vec<String>,
}

/// Whether `job` counts under the work kinds `kinds` (empty: every job).
pub fn counted(job: &JobRow, kinds: &[String]) -> bool {
    kinds.is_empty()
        || job
            .work_kind
            .as_ref()
            .is_some_and(|kind| kinds.contains(kind))
}

fn time(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

fn minutes(from: DateTime<Utc>, to: DateTime<Utc>) -> f64 {
    (to - from).num_seconds().max(0) as f64 / 60.0
}

fn wait_reason(wait: &WaitRow) -> GapReason {
    let text = wait.reason.as_str();
    if text.contains("usage limit") {
        GapReason::UsageLimit
    } else if text.contains("pool") {
        GapReason::Pool
    } else {
        GapReason::Environment
    }
}

/// The report of `jobs`, the lanes' state rows `lane_rows` and the wait rows `waits` over `window`.
/// Only jobs whose work kind is in `kinds` count (empty: all); a job counts once it succeeded and
/// ended in the window. Gaps are the stretches a lane was not running and the environment waits
/// of its runs.
pub fn report(
    jobs: &[JobRow],
    lane_rows: &[LaneStateRow],
    waits: &[WaitRow],
    window: Window,
    kinds: &[String],
) -> Report {
    let hours = window.hours();
    let per_hour = |count: u32| {
        if hours > 0.0 {
            f64::from(count) / hours
        } else {
            0.0
        }
    };
    let in_window =
        |at: Option<DateTime<Utc>>| at.is_some_and(|at| at >= window.start && at <= window.end);
    let mut finished: BTreeMap<String, u32> = BTreeMap::new();
    let mut lane_of_run: BTreeMap<&str, &str> = BTreeMap::new();
    for job in jobs {
        if let Some(lane) = &job.lane {
            lane_of_run.insert(job.run.as_str(), lane.as_str());
        }
    }
    let mut counted_jobs = Vec::new();
    for job in jobs {
        if !job.test_mode
            && job.outcome == JobOutcome::Succeeded
            && in_window(job.ended.as_deref().and_then(time))
            && counted(job, kinds)
        {
            let lane = job.lane.clone().unwrap_or_else(|| "(no lane)".to_string());
            *finished.entry(lane).or_default() += 1;
            counted_jobs.push(job);
        }
    }
    let mut gaps: BTreeMap<String, Vec<IdleGap>> = BTreeMap::new();
    let mut by_lane: BTreeMap<&str, Vec<&LaneStateRow>> = BTreeMap::new();
    for row in lane_rows {
        by_lane.entry(row.lane.as_str()).or_default().push(row);
    }
    for (lane, mut rows) in by_lane {
        rows.sort_by(|a, b| a.at.cmp(&b.at));
        let list = gaps.entry(lane.to_string()).or_default();
        for (index, row) in rows.iter().enumerate() {
            let Some(at) = time(&row.at) else { continue };
            let until = rows
                .get(index + 1)
                .and_then(|next| time(&next.at))
                .unwrap_or(window.end);
            let (from, to) = (at.max(window.start), until.min(window.end));
            if to <= from || row.state == "running" {
                continue;
            }
            let reason = match row.state.as_str() {
                "stopped" => GapReason::Stopped,
                "halted" => GapReason::Halt,
                _ => GapReason::Picker(row.reason.clone().unwrap_or_default()),
            };
            list.push(IdleGap {
                from,
                to,
                minutes: minutes(from, to),
                reason,
            });
        }
    }
    for wait in waits
        .iter()
        .filter(|wait| wait.kind == WaitKind::Environment)
    {
        let Some(lane) = lane_of_run.get(wait.run.as_str()) else {
            continue;
        };
        let Some(since) = time(&wait.since) else {
            continue;
        };
        let until = wait.until.as_deref().and_then(time).unwrap_or(window.end);
        let (from, to) = (since.max(window.start), until.min(window.end));
        if to > from {
            gaps.entry((*lane).to_string()).or_default().push(IdleGap {
                from,
                to,
                minutes: minutes(from, to),
                reason: wait_reason(wait),
            });
        }
    }
    let mut names: Vec<String> = finished.keys().chain(gaps.keys()).cloned().collect();
    names.sort();
    names.dedup();
    let lanes: Vec<LaneThroughput> = names
        .into_iter()
        .map(|lane| {
            let mut gaps = gaps.remove(&lane).unwrap_or_default();
            gaps.sort_by_key(|gap| gap.from);
            let count = finished.get(&lane).copied().unwrap_or(0);
            LaneThroughput {
                idle_minutes: gaps.iter().map(|gap| gap.minutes).sum(),
                per_hour: per_hour(count),
                finished: count,
                lane,
                gaps,
            }
        })
        .collect();
    let total: u32 = lanes.iter().map(|lane| lane.finished).sum();
    Report {
        window,
        kinds: kinds.to_vec(),
        lanes,
        finished: total,
        per_hour: per_hour(total),
        routing: routing_section(&counted_jobs),
    }
}

/// Recommendations for the routing table from the tiers the counted jobs ran on. Nothing here is
/// written anywhere: a person edits the table.
fn routing_section(jobs: &[&JobRow]) -> Vec<String> {
    let mut tiers: BTreeMap<&str, (u32, f64)> = BTreeMap::new();
    for job in jobs {
        let tier = job.tier_max.as_deref().unwrap_or("(no tier)");
        let entry = tiers.entry(tier).or_default();
        entry.0 += 1;
        entry.1 += job.cost_usd;
    }
    let mut lines = Vec::new();
    let means: Vec<(&str, u32, f64)> = tiers
        .iter()
        .map(|(tier, (count, cost))| (*tier, *count, cost / f64::from(*count)))
        .collect();
    for (tier, count, mean) in &means {
        lines.push(format!("{tier}: {count} finished, ${mean:.2} each"));
    }
    if let (Some(cheap), Some(dear)) = (
        means.iter().min_by(|a, b| a.2.total_cmp(&b.2)),
        means.iter().max_by(|a, b| a.2.total_cmp(&b.2)),
    ) && cheap.0 != dear.0
        && dear.2 > cheap.2 * 1.5
    {
        lines.push(format!(
            "Consider routing more work from {} to {}: its finished jobs cost ${:.2} less each.",
            dear.0,
            cheap.0,
            dear.2 - cheap.2
        ));
    }
    if lines.is_empty() {
        lines.push("No finished jobs to compare tiers by.".to_string());
    }
    lines
}

impl Report {
    /// The report as plain text.
    pub fn render(&self) -> String {
        let mut out = format!(
            "Throughput {} to {} ({:.1} h)\n",
            self.window.start.format("%Y-%m-%d %H:%M"),
            self.window.end.format("%Y-%m-%d %H:%M"),
            self.window.hours()
        );
        if !self.kinds.is_empty() {
            out.push_str(&format!("Work kinds: {}\n", self.kinds.join(", ")));
        }
        out.push_str(&format!(
            "Total: {} finished, {:.2} per hour\n\n",
            self.finished, self.per_hour
        ));
        for lane in &self.lanes {
            out.push_str(&format!(
                "{}: {} finished, {:.2} per hour, {:.0} min idle\n",
                lane.lane, lane.finished, lane.per_hour, lane.idle_minutes
            ));
            for gap in &lane.gaps {
                out.push_str(&format!(
                    "  idle {} to {} ({:.0} min): {}\n",
                    gap.from.format("%H:%M"),
                    gap.to.format("%H:%M"),
                    gap.minutes,
                    gap.reason.label()
                ));
            }
        }
        out.push_str("\nRouting\n");
        for line in &self.routing {
            out.push_str(&format!("  {line}\n"));
        }
        out.push_str("  (nothing here changes the routing table)\n");
        out
    }
}

/// Which commits the throughput report is due for: a commit that is new (it was not offered
/// before) and has stayed the dispatcher's for `wait`. Kept in the writer, the first time it saw
/// each commit; the `offered/<commit>` row in the ledger makes an offer once across restarts.
#[derive(Debug, Default)]
pub struct OfferWatch {
    seen: BTreeMap<String, DateTime<Utc>>,
}

impl OfferWatch {
    /// The commits of `candidates` (the lane-table commit, and the job definition commit every
    /// lane has taken) that are due at `now`; `offered` says whether one was offered before.
    pub fn due(
        &mut self,
        candidates: &[String],
        offered: impl Fn(&str) -> bool,
        now: DateTime<Utc>,
        wait: Duration,
    ) -> Vec<String> {
        self.seen.retain(|commit, _| candidates.contains(commit));
        let mut due = Vec::new();
        for commit in candidates {
            if offered(commit) {
                continue;
            }
            let first = *self.seen.entry(commit.clone()).or_insert(now);
            if now - first >= wait {
                due.push(commit.clone());
            }
        }
        due
    }
}

/// The commits a throughput report is offered for: the dispatcher's lane-table commit, and the
/// job definition commit when every lane's job has taken the same one.
pub fn offer_candidates(table: Option<&str>, definitions: &[Option<String>]) -> Vec<String> {
    let mut out: Vec<String> = table.into_iter().map(str::to_string).collect();
    if let Some(Some(first)) = definitions.first()
        && definitions
            .iter()
            .all(|commit| commit.as_ref() == Some(first))
        && !out.contains(first)
    {
        out.push(first.clone());
    }
    out
}
