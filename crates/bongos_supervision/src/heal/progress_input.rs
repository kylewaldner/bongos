//! What supervision adds to `supervision: progress report`: the watchers' last reports and the
//! heal log rows since the last report, as plain lines. Registered with
//! [`ProgressInputs::register`] by [`crate::init`]; while supervision is off no rows exist, so it
//! adds nothing.

use bongos_project_repo::StateRead;
use bongos_supervision_model::router_delivery::format_time;
use bongos_supervision_model::snapshot::Timestamp;
use bongos_unattended::ledger::jobs_in;
use bongos_unattended::progress_engine::ProgressInputs;
use bongos_unattended_model::progress;
use chrono::DateTime;
use gpui::App;

use crate::sections::{SectionsInput, SupervisionSections};
use crate::supervision_rows::SupervisionRows;

/// The lines for `rows` since `since` (Unix milliseconds; `None` for all). `None` when there is
/// nothing to say.
pub(crate) fn lines(rows: &SupervisionRows, since: Option<Timestamp>) -> Option<String> {
    let sections = SupervisionSections::build(&SectionsInput {
        rows: rows.clone(),
        ..SectionsInput::default()
    });
    let mut out: Vec<String> = sections
        .watchers
        .iter()
        .filter_map(|watcher| {
            let at = watcher.last_report_at?;
            Some(format!(
                "Watcher {}: {} ({})",
                watcher.name,
                watcher.last_report.replace('\n', " "),
                format_time(at)
            ))
        })
        .collect();
    out.extend(
        sections
            .heal_log
            .iter()
            .rev()
            .filter(|entry| since.is_none_or(|since| entry.at > since))
            .map(|entry| format!("Heal {}: {}", format_time(entry.at), entry.text)),
    );
    (!out.is_empty()).then(|| out.join("\n"))
}

/// The registered input: reads the project's rows and the time of the last progress report.
pub(crate) fn progress_lines(read: &StateRead) -> Option<String> {
    let rows = SupervisionRows::read(read).ok()?;
    let since = jobs_in(read, None)
        .ok()?
        .iter()
        .filter(|job| progress::is_report(job))
        .filter_map(|job| DateTime::parse_from_rfc3339(&job.started).ok())
        .map(|started| started.timestamp_millis())
        .max();
    lines(&rows, since)
}

/// Adds [`progress_lines`] to the progress report.
pub(crate) fn register(cx: &mut App) {
    ProgressInputs::register(progress_lines, cx);
}
