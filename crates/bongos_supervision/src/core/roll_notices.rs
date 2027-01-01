//! What the roll tells a person: the log lines of an ask, a rerun note and a wait, and the inbox
//! item of an ask. The production project port ([`crate::core::ports::ProjectPort`]) calls them.

use std::path::PathBuf;

use bongos_inbox_model::format::{Item, SUPPORTED_VERSION};
use bongos_project_repo::StateWriter;
use bongos_supervision_model::roll::{RerunRow, StopRow};

/// Logs an ask.
pub(crate) fn log_ask(project: &str, row: &StopRow) {
    log::info!("supervision: {}", ask_summary(project, row));
}

/// Logs a rerun note.
pub(crate) fn log_rerun_note(project: &str, row: &RerunRow, note: &str) {
    log::info!(
        "supervision: {project}: {} ({}): {note}",
        row.run,
        row.heal_id
    );
}

/// Logs the wait of an agreed ask.
pub(crate) fn log_waiting(project: &str, row: &StopRow) {
    log::info!(
        "supervision: {project}: the stop for change {} waits: {}",
        row.seq,
        row.note
    );
}

/// The inbox's source and kind of an ask.
pub const INBOX_SOURCE: &str = "supervision";
pub(crate) const INBOX_KIND_STOP: &str = "roll-stop-first";

fn ask_summary(project: &str, row: &StopRow) -> String {
    format!(
        "{project}: change {} ({}) needs every lane stopped: {}",
        row.seq, row.commit, row.reason
    )
}

/// The inbox item of the ask `row` of `project`.
pub(crate) fn ask_item(project: &str, row: &StopRow) -> Item {
    let mut body = format!(
        "Change {} ({}) needs every lane stopped before it applies: {}\n\
         Until a person agrees every lane keeps taking jobs on the commit before it.\n\
         A stop lets each running lane finish its job; no job is killed.\n\
         A person agrees to the stop from a bongos window.\n",
        row.seq, row.commit, row.reason
    );
    if !row.hand_started.is_empty() {
        body.push_str(&format!(
            "Hand-started runs the stop does not touch: {}\n",
            row.hand_started.join(", ")
        ));
    }
    Item {
        version: SUPPORTED_VERSION,
        kind: INBOX_KIND_STOP.to_string(),
        created: chrono::DateTime::from_timestamp_millis(row.asked_at).unwrap_or_default(),
        source: INBOX_SOURCE.to_string(),
        group: Some(format!("roll:{project}")),
        target: None,
        summary: ask_summary(project, row),
        actions: Vec::new(),
        extra: vec![
            ("project".to_string(), project.to_string()),
            ("change".to_string(), row.seq.to_string()),
        ],
        body,
        body_loaded: true,
    }
}

/// Logs the ask and posts it to the inbox once (when `root`, the inbox's root, says it is on).
pub(crate) fn post_ask(writer: &StateWriter, root: Option<PathBuf>, project: &str, row: &StopRow) {
    log_ask(project, row);
    let Some(root) = root else {
        return;
    };
    let mark = format!(
        "{}roll-stop/{project}/{}",
        bongos_unattended::inbox_bridge::POSTED_PREFIX,
        row.seq
    );
    let since = row.asked_at.to_string();
    if let Err(error) = bongos_unattended::inbox_bridge::post_once(
        writer,
        &mark,
        &since,
        &root,
        &ask_item(project, row),
    ) {
        log::error!(
            "supervision: posting the ask of change {} to the inbox: {error:#}",
            row.seq
        );
    }
}
