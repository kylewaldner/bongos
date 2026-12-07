//! The progress report's inputs: a plain summary of the ledger, the prompt the report's agent
//! gets, and the cut of its answer.
//!
//! The summary is built from ledger rows only: jobs, waits, pending decisions, lane states and
//! failures. No log path, stream or transcript is read into it, so none can reach the agent.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};

use crate::decisions::{Decision, DecisionStatus};
use crate::ledger::{JobOutcome, JobRow, LaneStateRow};
use crate::waiting::{WaitingRow, render};

/// The name of the shipped workflow that writes the report.
pub const WORKFLOW: &str = "progress report";
/// The most lines the report shows.
pub const MAX_LINES: usize = 10;
/// The hours a report covers when there was no earlier report and none was asked for.
pub const DEFAULT_HOURS: i64 = 12;
/// The sentence that ends the agent's prompt (the shipped workflow's prompt file ends with it).
pub const ASK: &str = "Answer in at most ten lines.";

/// The ledger rows a summary is built from.
pub struct SummaryInput<'a> {
    pub jobs: &'a [JobRow],
    pub waiting: &'a [WaitingRow],
    pub decisions: &'a [Decision],
    pub lanes: &'a [LaneStateRow],
    /// Lines other features add (`ProgressInputs`), each one already plain text.
    pub extra: &'a [String],
    pub since: DateTime<Utc>,
    pub now: DateTime<Utc>,
}

/// When the report starts: `hours` back from `now` when given, else the start of the last
/// report, else [`DEFAULT_HOURS`] back.
pub fn since(
    hours: Option<i64>,
    last_report: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> DateTime<Utc> {
    match (hours.filter(|hours| *hours > 0), last_report) {
        (Some(hours), _) => now - Duration::hours(hours),
        (None, Some(last)) => last,
        (None, None) => now - Duration::hours(DEFAULT_HOURS),
    }
}

/// Whether `job` is a progress report itself, which no summary counts.
pub fn is_report(job: &JobRow) -> bool {
    job.workflow == WORKFLOW
}

/// The latest lane state rows, one per lane.
fn latest_lanes(lanes: &[LaneStateRow]) -> Vec<&LaneStateRow> {
    let mut latest: BTreeMap<&str, &LaneStateRow> = BTreeMap::new();
    for row in lanes {
        let newer = latest
            .get(row.lane.as_str())
            .is_none_or(|have| have.at <= row.at);
        if newer {
            latest.insert(row.lane.as_str(), row);
        }
    }
    latest.into_values().collect()
}

/// The summary of the ledger since `input.since`, as plain lines.
pub fn summary(input: &SummaryInput<'_>) -> String {
    let in_window: Vec<&JobRow> = input
        .jobs
        .iter()
        .filter(|job| !is_report(job) && !job.test_mode)
        .filter(|job| {
            DateTime::parse_from_rfc3339(&job.started).is_ok_and(|started| started >= input.since)
        })
        .collect();
    let mut out = format!(
        "Progress since {} (now {}).\n",
        input.since.to_rfc3339(),
        input.now.to_rfc3339()
    );
    let count = |outcome: JobOutcome| {
        in_window
            .iter()
            .filter(|job| job.outcome == outcome)
            .count()
    };
    out.push_str(&format!(
        "Jobs: {} started, {} succeeded, {} failed, {} running, {} waiting, {} halted, {} cancelled.\n",
        in_window.len(),
        count(JobOutcome::Succeeded),
        count(JobOutcome::Failed),
        count(JobOutcome::Running),
        count(JobOutcome::Waiting),
        count(JobOutcome::Halted),
        count(JobOutcome::Cancelled),
    ));
    let cost = in_window
        .iter()
        .fold(0.0, |total, job| total + job.cost_usd);
    out.push_str(&format!("Cost: ${cost:.2}.\n"));
    for job in in_window.iter().take(20) {
        let name = if job.goal.is_empty() {
            &job.subject
        } else {
            &job.goal
        };
        out.push_str(&format!(
            "- {} {}: {}\n",
            job.workflow,
            name,
            job.outcome.label()
        ));
    }

    let mut failures: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    for job in &in_window {
        if let Some(failure) = &job.failure {
            *failures
                .entry((failure.class.as_str(), failure.key.as_str()))
                .or_default() += 1;
        }
    }
    if failures.is_empty() {
        out.push_str("Failures: none.\n");
    } else {
        out.push_str("Failures by class and key:\n");
        for ((class, key), count) in failures {
            out.push_str(&format!("- {class} {key}: {count}\n"));
        }
    }

    if input.waiting.is_empty() {
        out.push_str("Waiting: nothing.\n");
    } else {
        out.push_str("Waiting, with age:\n");
        out.push_str(&render(input.waiting, input.now));
    }

    let pending: Vec<&Decision> = input
        .decisions
        .iter()
        .filter(|decision| matches!(decision.status, DecisionStatus::Pending))
        .collect();
    if pending.is_empty() {
        out.push_str("Pending decisions: none.\n");
    } else {
        out.push_str("Pending decisions:\n");
        for decision in pending {
            out.push_str(&format!(
                "- {} (took {})\n",
                decision.question.trim(),
                decision.default.trim()
            ));
        }
    }

    let lanes = latest_lanes(input.lanes);
    if lanes.is_empty() {
        out.push_str("Lanes: none seen.\n");
    } else {
        out.push_str("Lanes:\n");
        for lane in lanes {
            match &lane.reason {
                Some(reason) => {
                    out.push_str(&format!("- {}: {} ({reason})\n", lane.lane, lane.state))
                }
                None => out.push_str(&format!("- {}: {}\n", lane.lane, lane.state)),
            }
        }
    }
    for line in input.extra {
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// `answer` cut to [`MAX_LINES`] lines, trailing space removed, one newline at the end.
pub fn cut(answer: &str) -> String {
    let lines: Vec<&str> = answer
        .lines()
        .map(str::trim_end)
        .skip_while(|line| line.is_empty())
        .take(MAX_LINES)
        .collect();
    let mut text = lines.join("\n");
    text.truncate(text.trim_end().len());
    text.push('\n');
    text
}
