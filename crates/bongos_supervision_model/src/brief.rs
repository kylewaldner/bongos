//! The brief a heal's triage reads: `heal-brief.md`. Pure text from the facts a heal starts with.
//!
//! It holds the workflow's notes file as it stands on the main branch, the heal log rows of the
//! workflow, the failure record with pointers to the run's evidence (paths, never contents), the
//! last report of each watcher for the run, the waiting-list entry when there is one, the
//! recurrence when one is known and the marker of a heal a person allowed to edit. It never holds
//! the transcript of an earlier heal: [`BriefInput`] has nowhere to put one.

use crate::heal::HealLogRow;

/// The failure record of the run a heal is about.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BriefFailure {
    /// `definition`, `task` or `environment`.
    pub class: String,
    pub reason: String,
    pub key: String,
    pub detail: String,
    /// The node that failed.
    pub node: String,
}

/// Where the evidence of the failed run is. Paths only: the triage node reads what it needs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BriefEvidence {
    /// The run's `stream.jsonl`.
    pub stream: String,
    /// The run's `policy.jsonl`.
    pub policy: String,
}

/// The last report of one watcher for the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatcherReport {
    pub watcher: String,
    pub text: String,
}

/// Everything the brief is made of.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BriefInput {
    /// The workflow's notes file from the main branch; empty when it has none.
    pub notes: String,
    /// The heal log rows of this workflow, oldest first.
    pub log_rows: Vec<HealLogRow>,
    pub failure: BriefFailure,
    pub evidence: BriefEvidence,
    pub watcher_reports: Vec<WatcherReport>,
    /// The run's entry on the waiting list, when it has one.
    pub wait: Option<String>,
    /// How often this failure recurred; filled by the code that counts recurrences.
    pub recurrence: Option<String>,
    /// The key recurred (`bookkeeping::recurring`): the brief says so and asks for a test case or
    /// a validation rule.
    pub recurring: bool,
    /// The person who allowed this heal to edit definitions although the failure is not of the
    /// definition class (`heal: now`).
    pub class_by_person: Option<String>,
    /// The overrun line the heal is about, with the snapshot values it read; `None` for any
    /// other heal.
    pub overrun: Option<OverrunBrief>,
}

/// The overrun line of an overrun heal, for its brief.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OverrunBrief {
    pub text: String,
    /// The snapshot values the line read, word for word.
    pub values: Vec<String>,
}

/// What the brief asks of the triage of an overrun heal.
pub const OVERRUN_ASK: &str = "The run is still live and has no failure. Quote at least one of \
these snapshot values word for word in `evidence`, or the heal is refused; a cause counts as a \
definition cause only in a definition layer.";

/// The name of the brief file in a heal run's files.
pub const BRIEF_FILE: &str = "heal-brief.md";

/// What the fix prompt is asked when the key recurred: a guard, not another edit of the prompt or
/// the script that keeps failing.
pub const RECURRING_ASK: &str = "This failure key recurred. Do not edit prompts or scripts again. \
Propose a workflow test case or a validation rule that catches it; a person decides.";

/// One heal log row as a line of the brief.
pub fn log_line(row: &HealLogRow) -> String {
    let mut line = format!("- at {}: run {}", row.at, row.run);
    if !row.class.is_empty() {
        line.push_str(&format!(", class {}", row.class));
    }
    line.push_str(&format!(", key {}", row.key));
    if !row.cause.is_empty() {
        line.push_str(&format!(", cause {}", row.cause));
    }
    line.push_str(&format!(", action {}", row.action));
    line
}

/// The text of `heal-brief.md`.
pub fn build(input: BriefInput) -> String {
    let mut out = String::from("# Heal brief\n");
    section(&mut out, "Workflow notes", &none_if_empty(&input.notes));
    let rows = if input.log_rows.is_empty() {
        "(no earlier heal of this workflow)".to_string()
    } else {
        input
            .log_rows
            .iter()
            .map(log_line)
            .collect::<Vec<_>>()
            .join("\n")
    };
    section(&mut out, "Heal log of this workflow", &rows);
    let failure = &input.failure;
    let mut record = format!(
        "- class: {}\n- reason: {}\n- key: {}\n- node: {}\n- detail: {}",
        failure.class, failure.reason, failure.key, failure.node, failure.detail
    );
    if let Some(person) = &input.class_by_person {
        record.push_str(&format!(
            "\n- class: definition (by {person}): the person allowed the healer to edit definitions"
        ));
    }
    section(&mut out, "Failure", &record);
    let evidence = format!(
        "Read these files if you need them; their contents are not copied here.\n- stream: {}\n- policy: {}",
        input.evidence.stream, input.evidence.policy
    );
    section(&mut out, "Evidence", &evidence);
    let reports = if input.watcher_reports.is_empty() {
        "(no watcher reported on this run)".to_string()
    } else {
        input
            .watcher_reports
            .iter()
            .map(|report| format!("- {}: {}", report.watcher, report.text))
            .collect::<Vec<_>>()
            .join("\n")
    };
    section(&mut out, "Watcher reports", &reports);
    if let Some(overrun) = &input.overrun {
        let values = overrun
            .values
            .iter()
            .map(|value| format!("- {value}"))
            .collect::<Vec<_>>()
            .join("\n");
        section(
            &mut out,
            "Overrun",
            &format!(
                "{}\n\nSnapshot values:\n{values}\n\n{OVERRUN_ASK}",
                overrun.text
            ),
        );
    }
    if let Some(wait) = &input.wait {
        section(&mut out, "Waiting list", wait);
    }
    if let Some(recurrence) = &input.recurrence {
        section(&mut out, "Recurrence", recurrence);
    }
    if input.recurring {
        section(
            &mut out,
            "Recurring",
            &format!("This key is recurring.\n\n{RECURRING_ASK}"),
        );
    }
    out
}

fn none_if_empty(text: &str) -> String {
    if text.trim().is_empty() {
        "(the workflow has no notes yet)".to_string()
    } else {
        text.trim_end().to_string()
    }
}

fn section(out: &mut String, title: &str, body: &str) {
    out.push_str(&format!("\n## {title}\n\n{body}\n"));
}
