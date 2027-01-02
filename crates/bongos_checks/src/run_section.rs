//! The "Checks" section of a project run's view: one line per check and node of the run's
//! finished records, read from the project's state, so it shows after the run ends and from a
//! fresh engine over the same state.

use std::collections::BTreeMap;
use std::rc::Rc;

use bongos_checks_model::decl::CheckDecl;
use bongos_checks_model::evidence::{EvidenceRecord, Output, StartedBy, cleared_node_fail};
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
        // The checks' declarations, so a fail reads as cleared only when its node's rule clears
        // it; with none to read, every fail reads as one.
        let decls: Vec<CheckDecl> = self
            .engine
            .read(cx)
            .run_task_and_writer(run, None, cx)
            .map(|(task, _)| {
                task.set
                    .judged()
                    .iter()
                    .map(|row| row.decl.clone())
                    .collect()
            })
            .unwrap_or_default();
        let lines = section_lines(&records, &decls);
        (!lines.is_empty()).then(|| RunSection {
            title: SECTION_TITLE.to_string(),
            lines,
        })
    }
}

/// One line per node and check from the newest finished record of each, in the order the checks
/// first finished (the order of their set). A flaky test's rerun records are not lines of their
/// own: the run they rerun for carries what they decided, and is the newest one that counts. A
/// fail reads as a pass only when it clears its node by the node's own rule
/// ([`cleared_node_fail`] with the check's declaration in `decls`).
pub fn section_lines(records: &[EvidenceRecord], decls: &[CheckDecl]) -> Vec<String> {
    let is_rerun = |record: &EvidenceRecord| {
        record
            .variant
            .params
            .as_ref()
            .is_some_and(|params| params.flaky_rerun)
    };
    // (node, check) -> (oldest id, newest record)
    let mut groups: BTreeMap<(&str, &str), (&str, &EvidenceRecord)> = BTreeMap::new();
    for record in records
        .iter()
        .filter(|record| record.is_finished() && !is_rerun(record))
    {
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
        .map(|(_, node, record)| line(node, record, decls))
        .collect()
}

fn line(node: &str, record: &EvidenceRecord, decls: &[CheckDecl]) -> String {
    // A fail its reruns cleared passed its node, as the node's result says; the line says so
    // too, by the same rule.
    let cleared = decls
        .iter()
        .find(|decl| decl.name == record.check)
        .is_some_and(|decl| cleared_node_fail(decl, record));
    let verdict = match &record.verdict {
        Verdict::Pass => "pass",
        Verdict::Fail if cleared => "pass",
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
                TestVerdict::FailsAtBase { .. } => {
                    flaky_keys.push(&test.key);
                    line.push_str(&format!("; fails at base: {}", test.key));
                    continue;
                }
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
