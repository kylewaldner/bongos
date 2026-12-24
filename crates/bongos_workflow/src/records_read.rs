//! The one read of a record log: [`read`] is what every record reader (the steps and tools that
//! list or query a log) calls, so they all see the same thing.
//!
//! A read takes the project's `main` commit once and reads the project file and the log's
//! segments at that same commit, so a push that lands mid-read never mixes two states. A line
//! that does not decode is skipped with a warning naming the log and the line, never its fields.

use bongos_project_repo_model::records::{LogName, Query, RecordLine, RecordsConfig, select};
use bongos_work_model::parse_project;
use chrono::{DateTime, Utc};
use gpui::AsyncApp;

use crate::builtin_records::HOSTED_LOG;
use crate::project_writes::{RecordsSource, write_filter};

/// The records of the log `name` that `query` selects at `now`, oldest first, with the log's
/// retention applied (its entry under `[records.retention]`, else the project's, else the
/// default; a project with no project file has the default).
///
/// `main_commit` is asked once; the project file and the log are read at that commit. A log
/// with no segments, or a project with no records folder, is `Ok` and empty. A failed read is an
/// `Err` naming the log.
pub async fn read(
    source: &dyn RecordsSource,
    name: &LogName,
    query: Query,
    now: DateTime<Utc>,
    cx: &AsyncApp,
) -> Result<Vec<RecordLine>, String> {
    let commit = cx
        .update(|cx| source.main_commit(cx))
        .await
        .map_err(|error| format!("record log \"{name}\": {error}"))?;
    let project = cx
        .update(|cx| source.project_file(&commit, cx))
        .await
        .map_err(|error| format!("record log \"{name}\": {error}"))?;
    let segments = cx
        .update(|cx| source.read_log(&commit, name, cx))
        .await
        .map_err(|error| {
            if error.contains(&format!("record log \"{name}\"")) {
                error
            } else {
                format!("record log \"{name}\": {error}")
            }
        })?;
    // On a hosted job (a write filter is set) a warning names the log `<record log>` and carries
    // no decode error, which may quote a field.
    let hosted = cx.update(|cx| write_filter(cx).is_some());
    let label = if hosted {
        HOSTED_LOG.to_string()
    } else {
        name.to_string()
    };
    let retention = retention_of(&label, name, project.as_deref());
    Ok(select(
        &decode_segments(&label, hosted, &segments),
        query,
        retention,
        now,
    ))
}

fn retention_of(label: &str, name: &LogName, project: Option<&str>) -> u32 {
    let config = match project {
        None => RecordsConfig::default(),
        Some(text) => match parse_project(text) {
            Ok(project) => RecordsConfig::from_project(&project),
            Err(_) => {
                log::warn!(
                    "record log \"{label}\": the project file does not parse, using the default retention"
                );
                RecordsConfig::default()
            }
        },
    };
    config.retention_for(name)
}

fn decode_segments(label: &str, hosted: bool, segments: &[String]) -> Vec<RecordLine> {
    let mut lines = Vec::new();
    for text in segments {
        for (index, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            match RecordLine::decode(line) {
                Ok(record) => lines.push(record),
                Err(_) if hosted => {
                    log::warn!("record log \"{label}\": skipping line {}", index + 1);
                }
                Err(error) => {
                    log::warn!(
                        "record log \"{label}\": skipping line {}: {error}",
                        index + 1
                    );
                }
            }
        }
    }
    lines
}
