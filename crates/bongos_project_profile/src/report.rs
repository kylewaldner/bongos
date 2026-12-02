//! The verify report as it is stored (`last-verify.toml`) and as the output buffers of
//! `project profile: verify` and `project profile: deep verify` show it: the time, the scope and
//! each requirement's id, status and message. A report never holds a secret value, so neither
//! form does.

use anyhow::{Context as _, Result, bail};
use bongos_lanes_model::LaneId;
use chrono::{DateTime, SecondsFormat, Utc};
use gpui::App;
use serde::{Deserialize, Serialize};

use crate::verify::{RequirementResult, Status, VerifyReport, VerifyScope};

pub fn init(_cx: &mut App) {}

/// The schema number of `last-verify.toml`.
pub const LAST_VERIFY_SCHEMA: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredReport {
    schema: u32,
    /// RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    at: Option<String>,
    /// `fast`, `deep` or `lane <lane>`.
    scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    results: Vec<StoredResult>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredResult {
    id: String,
    /// `ok`, `failed` or `skipped`.
    status: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    advisory: bool,
    /// The note of an ok, the message of a failure, or why it was skipped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hint: Option<String>,
}

/// The scope as stored.
fn scope_text(scope: &VerifyScope) -> String {
    match scope {
        VerifyScope::Fast => "fast".to_string(),
        VerifyScope::Deep => "deep".to_string(),
        VerifyScope::Lane(lane) => format!("lane {lane}"),
    }
}

fn parse_scope(text: &str) -> Result<VerifyScope> {
    match text {
        "fast" => Ok(VerifyScope::Fast),
        "deep" => Ok(VerifyScope::Deep),
        other => match other.strip_prefix("lane ").and_then(LaneId::parse) {
            Some(lane) => Ok(VerifyScope::Lane(lane)),
            None => bail!("`{other}` is not a verify scope"),
        },
    }
}

/// The name of a verify of `scope` as a person reads it.
pub fn scope_title(scope: &VerifyScope) -> String {
    match scope {
        VerifyScope::Fast => "verify".to_string(),
        VerifyScope::Deep => "deep verify".to_string(),
        VerifyScope::Lane(lane) => format!("verify of lane {lane}"),
    }
}

fn time_text(at: &DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// The text of `last-verify.toml` for `report`.
pub fn to_toml(report: &VerifyReport) -> Result<String> {
    let stored = StoredReport {
        schema: LAST_VERIFY_SCHEMA,
        at: report.at.as_ref().map(time_text),
        scope: scope_text(&report.scope),
        profile: report.profile.clone(),
        note: report.note.clone(),
        results: report
            .results
            .iter()
            .map(|result| {
                let (status, message, hint) = match &result.status {
                    Status::Ok { note } => ("ok", note.clone(), None),
                    Status::Failed { message, hint } => {
                        ("failed", Some(message.clone()), hint.clone())
                    }
                    Status::Skipped { because } => ("skipped", Some(because.clone()), None),
                };
                StoredResult {
                    id: result.id.clone(),
                    status: status.to_string(),
                    advisory: result.advisory,
                    message,
                    hint,
                }
            })
            .collect(),
    };
    toml::to_string(&stored).context("serializing the verify report")
}

/// The report `last-verify.toml` holds.
pub fn from_toml(text: &str) -> Result<VerifyReport> {
    let stored: StoredReport = toml::from_str(text).context("reading the verify report")?;
    if stored.schema != LAST_VERIFY_SCHEMA {
        bail!(
            "the verify report has schema {}; this version reads schema {LAST_VERIFY_SCHEMA}",
            stored.schema
        );
    }
    let at = stored
        .at
        .map(|at| {
            DateTime::parse_from_rfc3339(&at)
                .map(|at| at.with_timezone(&Utc))
                .with_context(|| format!("`{at}` is not a time"))
        })
        .transpose()?;
    let results = stored
        .results
        .into_iter()
        .map(|result| {
            let status = match result.status.as_str() {
                "ok" => Status::Ok {
                    note: result.message,
                },
                "failed" => Status::Failed {
                    message: result.message.unwrap_or_default(),
                    hint: result.hint,
                },
                "skipped" => Status::Skipped {
                    because: result.message.unwrap_or_default(),
                },
                other => bail!("`{other}` is not a status of requirement {}", result.id),
            };
            Ok(RequirementResult {
                id: result.id,
                advisory: result.advisory,
                status,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(VerifyReport {
        scope: parse_scope(&stored.scope)?,
        profile: stored.profile,
        results,
        note: stored.note,
        at,
    })
}

/// The schema `bongos profile verify --json` names.
pub const VERIFY_SCHEMA: &str = "project-profile-verify 1";

/// The document of `bongos profile verify --json`: the schema, the project, the scope (`fast` or
/// `deep`), the active profile's slug (`null` with none), the time, a note about the whole run,
/// whether every required requirement passed, the counts and each requirement.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct VerifyDocument {
    pub schema: String,
    pub project: String,
    pub profile: Option<String>,
    pub scope: String,
    pub at: Option<String>,
    pub note: Option<String>,
    pub passed: bool,
    pub counts: VerifyCounts,
    pub results: Vec<VerifyEntry>,
}

/// How many requirements are ok, failed and skipped.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct VerifyCounts {
    pub ok: usize,
    pub failed: usize,
    pub skipped: usize,
}

/// One requirement: its id, status (`ok`, `failed` or `skipped`), whether it is advisory (a
/// failure of an advisory requirement does not fail the verify), the note of an ok, the message
/// of a failure or why it was skipped, and the hint of a failure. No secret value.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct VerifyEntry {
    pub id: String,
    pub status: String,
    pub advisory: bool,
    pub message: Option<String>,
    pub hint: Option<String>,
}

/// The document of `bongos profile verify --json` for `report` of `project`.
pub fn verify_document(project: &str, report: &VerifyReport) -> VerifyDocument {
    let (ok, failed, skipped) = report.counts();
    let results = report
        .results
        .iter()
        .map(|result| {
            let (status, message, hint) = match &result.status {
                Status::Ok { note } => ("ok", note.clone(), None),
                Status::Failed { message, hint } => ("failed", Some(message.clone()), hint.clone()),
                Status::Skipped { because } => ("skipped", Some(because.clone()), None),
            };
            VerifyEntry {
                id: result.id.clone(),
                status: status.to_string(),
                advisory: result.advisory,
                message,
                hint,
            }
        })
        .collect();
    VerifyDocument {
        schema: VERIFY_SCHEMA.to_string(),
        project: project.to_string(),
        profile: report.profile.clone(),
        scope: scope_text(&report.scope),
        at: report.at.as_ref().map(time_text),
        note: report.note.clone(),
        passed: report.passed(),
        counts: VerifyCounts {
            ok,
            failed,
            skipped,
        },
        results,
    }
}

/// The text of the output buffer of a verify of `project`: a heading, the outcome and one line
/// for each requirement (failures first), with the hint of a failure under it.
pub fn report_text(project: &str, report: &VerifyReport) -> String {
    let mut out = String::new();
    let title = scope_title(&report.scope);
    match &report.profile {
        Some(profile) => out.push_str(&format!(
            "project profile {title} of {project}: profile {profile}\n"
        )),
        None => out.push_str(&format!("project profile {title} of {project}\n")),
    }
    if let Some(at) = &report.at {
        out.push_str(&format!("at {}\n", time_text(at)));
    }
    if let Some(note) = &report.note {
        out.push_str(&format!("{note}\n"));
    }
    let (ok, failed, skipped) = report.counts();
    out.push_str(&format!(
        "{}: {ok} ok, {failed} failed, {skipped} skipped\n",
        if report.passed() { "passed" } else { "failed" }
    ));
    if report.results.is_empty() {
        return out;
    }
    out.push('\n');
    let width = report
        .results
        .iter()
        .map(|result| result.id.len())
        .max()
        .unwrap_or(0);
    let rank = |result: &&RequirementResult| match result.status {
        Status::Failed { .. } if !result.advisory => 0,
        Status::Failed { .. } => 1,
        Status::Skipped { .. } => 2,
        Status::Ok { .. } => 3,
    };
    let mut ordered: Vec<&RequirementResult> = report.results.iter().collect();
    ordered.sort_by_key(rank);
    for result in ordered {
        let id = &result.id;
        let line = match &result.status {
            Status::Ok { note } => {
                format!("ok       {id:width$}  {}", note.as_deref().unwrap_or(""))
            }
            Status::Failed { message, hint } => {
                let label = if result.advisory {
                    "advisory"
                } else {
                    "FAILED  "
                };
                let mut line = format!("{label} {id:width$}  {message}");
                if let Some(hint) = hint {
                    line.push_str(&format!("\n         {:width$}  hint: {hint}", ""));
                }
                line
            }
            Status::Skipped { because } => format!("skipped  {id:width$}  because {because}"),
        };
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}
