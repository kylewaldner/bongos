//! The "Checks" section of a project run's view: one line per check and node of the run's
//! finished records, read from the project's state, so it shows after the run ends and from a
//! fresh engine over the same state.

use std::collections::BTreeMap;
use std::rc::Rc;

use bongos_checks_model::evidence::{EvidenceRecord, Output, StartedBy};
use bongos_checks_model::flaky::TestVerdict;
use bongos_checks_model::verdict::Verdict;
use bongos_workflow::{RunId, RunSection, RunSectionSource, RunSections};
use gpui::{App, Entity};
use settings::Settings as _;

use crate::engine::ChecksEngine;
use crate::evidence_store::{scan_records, task_prefix};
use crate::settings::TaskChecksSettings;
use crate::subject::run_subject;

/// The title of the section.
pub const SECTION_TITLE: &str = "Checks";

/// Answers the Checks section of a project run, while `task_checks.project_runs` is on and the
/// run's project is open.
pub struct ChecksRunSection {
    engine: Entity<ChecksEngine>,
}

impl ChecksRunSection {
    pub fn new(engine: Entity<ChecksEngine>) -> Self {
        Self { engine }
    }

    /// Registers the section source over `engine` for the life of the app.
    pub fn register(engine: &Entity<ChecksEngine>, cx: &mut App) {
        RunSections::register(Rc::new(Self::new(engine.clone())), cx);
    }
}

impl RunSectionSource for ChecksRunSection {
    fn section(&self, run: &RunId, cx: &App) -> Option<RunSection> {
        if !TaskChecksSettings::get_global(cx).project_runs {
            return None;
        }
        let writer = self.engine.read(cx).run_writer(run, cx).ok()?;
        let records = writer
            .read(|read| scan_records(read, &task_prefix(&run_subject(run))))
            .ok()?;
        let lines = section_lines(&records);
        (!lines.is_empty()).then(|| RunSection {
            title: SECTION_TITLE.to_string(),
            lines,
        })
    }
}

/// One line per node and check from the newest finished record of each, in the order the checks
/// first finished (the order of their set).
pub fn section_lines(records: &[EvidenceRecord]) -> Vec<String> {
    // (node, check) -> (oldest id, newest record)
    let mut groups: BTreeMap<(&str, &str), (&str, &EvidenceRecord)> = BTreeMap::new();
    for record in records.iter().filter(|record| record.is_finished()) {
        let node = match &record.started_by {
            StartedBy::Run { node_key, .. } => node_key.as_str(),
            _ => "",
        };
        let slot = groups
            .entry((node, record.check.as_str()))
            .or_insert((record.id.as_str(), record));
        if record.id.as_str() < slot.0 {
            slot.0 = record.id.as_str();
        }
        if record.id >= slot.1.id {
            slot.1 = record;
        }
    }
    let mut ordered: Vec<(&str, &str, &EvidenceRecord)> = groups
        .into_iter()
        .map(|((node, _), (oldest, record))| (oldest, node, record))
        .collect();
    ordered.sort_by(|a, b| a.0.cmp(b.0));
    ordered
        .into_iter()
        .map(|(_, node, record)| line(node, record))
        .collect()
}

fn line(node: &str, record: &EvidenceRecord) -> String {
    let verdict = match &record.verdict {
        Verdict::Pass => "pass",
        Verdict::Fail => "fail",
        Verdict::NoVerdict(_) => "no verdict",
    };
    let mut line = format!("{}: {verdict} (node {node})", record.check);
    let mut flaky_keys: Vec<&str> = Vec::new();
    if let Some(outcome) = &record.flaky {
        for test in &outcome.tests {
            let note = match &test.verdict {
                TestVerdict::Known { .. } | TestVerdict::KnownNotRerun => "known",
                TestVerdict::FirstTime { .. } => "first time",
                _ => continue,
            };
            flaky_keys.push(&test.key);
            line.push_str(&format!("; flaky: {note} {}", test.key));
            if note == "first time" {
                line.push_str(", filed");
            }
        }
    }
    let failing: Vec<&str> = record
        .failing
        .iter()
        .map(String::as_str)
        .filter(|key| !flaky_keys.contains(key))
        .collect();
    if !failing.is_empty() {
        line.push_str(&format!("; failing: {}", failing.join(", ")));
    }
    match &record.output {
        Output::Path(path) => line.push_str(&format!("; output {path}")),
        Output::Deleted => line.push_str("; output deleted"),
    }
    line
}
