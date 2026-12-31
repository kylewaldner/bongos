//! The hand-off: a markdown note of where supervision stands, written to
//! `<project folder>/state/supervision/hand-off-<YYYYMMDD-HHMM>.md` for the person who takes over.
//! [`render`] is pure; [`write`] takes the clock as an argument and returns the path.
//!
//! It can run in a window that holds the writer or, through the `hand_off` verb of the
//! `supervision` host command, in the writer's process on behalf of a client window.

use std::path::{Path, PathBuf};

use bongos_supervision_model::router_delivery::format_time;
use bongos_supervision_model::snapshot::Timestamp;

use crate::sections::{HealingState, SupervisionSections, is_unacted_alert, wake_label};
use crate::supervision_rows::SupervisionRows;
use crate::watch::watcher_host::write_atomic;

/// The folder of the state folder a hand-off is written in.
pub const HAND_OFF_FOLDER: &str = "supervision";

/// A decision waiting for a person, as plain data (the caller reads it from the ledger).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenDecision {
    pub id: String,
    pub summary: String,
}

/// What a hand-off is rendered from.
#[derive(Debug, Clone)]
pub struct HandOffInput<'a> {
    pub sections: &'a SupervisionSections,
    pub rows: &'a SupervisionRows,
    pub decisions: &'a [OpenDecision],
    /// When the last hand-off was written; alerts older than it are not listed again.
    pub last_hand_off: Option<Timestamp>,
    /// The notes file of each workflow, relative to the definitions folder; a workflow not named
    /// has the default `healing/<workflow>.md`.
    pub notes_paths: &'a std::collections::BTreeMap<String, String>,
    pub now: Timestamp,
}

/// `hand-off-<YYYYMMDD-HHMM>.md` for `now` (UTC).
pub fn file_name(now: Timestamp) -> String {
    let stamp: String = format_time(now)
        .chars()
        .filter(|c| *c != '-' && *c != ':')
        .map(|c| if c == ' ' { '-' } else { c })
        .collect();
    format!("hand-off-{stamp}.md")
}

/// `<state dir>/supervision/hand-off-<YYYYMMDD-HHMM>.md`.
pub fn path_in(state_dir: &Path, now: Timestamp) -> PathBuf {
    state_dir.join(HAND_OFF_FOLDER).join(file_name(now))
}

fn minutes(ms: i64) -> String {
    let minutes = ms / 60_000;
    if minutes >= 60 {
        format!("{}h {}m", minutes / 60, minutes % 60)
    } else {
        format!("{minutes}m")
    }
}

fn section(out: &mut String, title: &str, lines: Vec<String>) {
    out.push_str(&format!("\n## {title}\n\n"));
    if lines.is_empty() {
        out.push_str("None.\n");
    }
    for line in lines {
        out.push_str(&format!("- {line}\n"));
    }
}

/// The markdown body of the hand-off.
pub fn render(input: &HandOffInput<'_>) -> String {
    let sections = input.sections;
    let mut out = format!("# Hand-off {}\n\n", format_time(input.now));
    out.push_str(&format!(
        "- Wake mode: {}\n- Healing: {}\n",
        wake_label(sections.header.wake),
        match sections.header.healing {
            HealingState::On => "on",
            HealingState::Off => "off",
            HealingState::Paused => "paused",
        }
    ));
    section(
        &mut out,
        "Open decisions",
        input
            .decisions
            .iter()
            .map(|d| format!("{}: {}", d.id, d.summary))
            .collect(),
    );
    section(
        &mut out,
        "Heals in progress",
        sections
            .heals_in_progress
            .iter()
            .map(|heal| {
                format!(
                    "{}: run {}, key {}, step {}, running {}",
                    heal.heal_id,
                    heal.run,
                    heal.key,
                    heal.step,
                    minutes(heal.age_ms)
                )
            })
            .collect(),
    );
    section(
        &mut out,
        "Queued heals",
        sections
            .queued
            .iter()
            .map(|q| format!("{}: run {}, key {}", q.workflow, q.run, q.key))
            .collect(),
    );
    section(
        &mut out,
        "Rolling changes",
        sections
            .rolling
            .iter()
            .map(|r| {
                format!(
                    "change {} ({}): kind {:?}, mark {:?}, lanes waiting: {}",
                    r.seq,
                    r.subject,
                    r.kind,
                    r.mark,
                    if r.lanes_waiting.is_empty() {
                        "none".to_string()
                    } else {
                        r.lanes_waiting.join(", ")
                    }
                )
            })
            .collect(),
    );
    section(
        &mut out,
        "Asks to stop every lane first",
        sections
            .asks
            .iter()
            .map(|a| {
                let actions: Vec<&str> = a.actions.iter().map(|a| a.label()).collect();
                format!("change {}: {} ({})", a.seq, a.reason, actions.join(" / "))
            })
            .collect(),
    );
    section(
        &mut out,
        "Kept working copies",
        sections
            .kept
            .iter()
            .map(|k| {
                format!(
                    "{} (heal {}, workflow {}): {}",
                    k.working_copy, k.heal_id, k.workflow, k.why
                )
            })
            .collect(),
    );
    let mut shown: Vec<_> = input
        .rows
        .alerts
        .iter()
        .map(|(_, row)| row)
        .filter(|row| is_unacted_alert(row))
        .filter(|row| input.last_hand_off.is_none_or(|since| row.at > since))
        .collect();
    shown.sort_by_key(|row| (row.line.at, row.line.seq));
    section(
        &mut out,
        "Alerts shown and not acted on",
        shown
            .iter()
            .map(|row| {
                format!(
                    "{} {}: {} ({})",
                    format_time(row.line.at),
                    row.line.watcher,
                    row.line.text.replace('\n', " "),
                    row.line.key
                )
            })
            .collect(),
    );
    section(
        &mut out,
        "Notes files",
        sections
            .healers
            .iter()
            .map(|healer| {
                let path = input
                    .notes_paths
                    .get(&healer.workflow)
                    .cloned()
                    .unwrap_or_else(|| format!("healing/{}.md", healer.workflow));
                format!("{}: definitions/{path}", healer.workflow)
            })
            .collect(),
    );
    out
}

/// Renders the hand-off and writes it under `state_dir` as of `now`; returns the file's path.
pub fn write(state_dir: &Path, input: &HandOffInput<'_>) -> Result<PathBuf, String> {
    let path = path_in(state_dir, input.now);
    write_atomic(&path, render(input).as_bytes()).map_err(|error| error.to_string())?;
    Ok(path)
}

/// Writes the hand-off of a project on behalf of the `hand_off` host command, in the process that
/// holds the project's writer.
pub trait HandOffRun: Send + Sync {
    /// Gathers the project's state, writes the hand-off and returns its path.
    fn write(&self, project: &str) -> Result<PathBuf, String>;
}
