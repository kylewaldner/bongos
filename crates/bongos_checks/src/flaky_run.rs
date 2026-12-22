//! The reruns of a failed check against the flaky test registry. When a row ends with a fail,
//! the engine hands its record here before the next row (so before the row's `or_accepted`
//! check): each failing test is run again alone, at the tip, and the outcome is written onto the
//! failed record in one transaction. The record's verdict stays a fail; a row counts it as
//! satisfied only when the outcome clears every failing test
//! ([`bongos_checks_model::evidence::row_status`]).
//!
//! Nothing runs unless `task_checks.flaky_registry` is on, the check's flaky policy is enabled,
//! the check writes a result file, the record is a finished, not parameterized fail naming its
//! failing tests and holding no outcome yet, and the run's pin holds a valid registry. The
//! registry is read from that pin, never from a working copy, so an edit there, or a registry
//! landed while the run goes on, changes nothing.
//!
//! Each rerun is a run of the same check on the same pin, started clean (no part of an earlier
//! record is kept, so every rerun is a real process), with the failed record's `StartedBy` and
//! `Params { items: [key], repeat_index, tree: Tip }`, so it satisfies nothing itself. Its result
//! is read only from the record the engine just wrote ([`RerunResult::of`]), never from its output.
//! A rerun on another tree than the failed record's makes the test unclassified, "the tree
//! changed while rerunning", and no further rerun runs.
//!
//! A stop (cancel, drain) or a crash before the outcome is written leaves the failed record
//! without one, so it counts as failing; the next run on the same key finds that finished record
//! again (its parts are kept) and classifies it then, before it is reported.
//!
//! Registered tests are judged here (known, not rerun, or a regression). Tests not in the
//! registry also get their tip reruns (a failure is a regression), but the reruns at the base
//! commit that could make them first-time flakes are not run: [`base_phase`] answers each one
//! [`BASE_NOT_AVAILABLE`], so they stay unclassified and the check fails.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;

use bongos_checks_model::decl::{CheckDecl, FlakyPolicy, Severity};
use bongos_checks_model::evidence::{EvidenceRecord, Params, StartedBy, TreeKind};
use bongos_checks_model::flaky::{
    self, ClassifyInput, FlakeHistory, FlakyOutcome, PlanInput, REGISTRY_PATH, Registry, Rerun,
    RerunPlan, RerunResult, TestVerdict,
};
use bongos_checks_model::verdict::Verdict;
use bongos_project_repo::StateWriter;

use crate::evidence_store::{record_key, scan_records_in, store_record};
use crate::pin::{Pin, PinPathError};
use crate::process::StopHandle;

/// Why a test is unclassified when a rerun ran on another tree than the failed record's.
pub const TREE_CHANGED: &str = "the tree changed while rerunning";
/// Why a test not in the registry is unclassified while reruns at the base commit do not run.
pub const BASE_NOT_AVAILABLE: &str = "base reruns not available yet";

/// The failed row handed to [`classify_failed`].
pub(crate) struct FailedRow<'a> {
    /// `task_checks.flaky_registry`.
    pub enabled: bool,
    pub decl: &'a CheckDecl,
    /// The pin the run started with; the registry is read from it.
    pub pin: &'a Pin,
    pub writer: &'a StateWriter,
    /// The record the row just ended with.
    pub record: &'a EvidenceRecord,
    pub stop: &'a StopHandle,
}

/// How a classification ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Classified {
    /// Nothing to classify; the engine goes on exactly as without a registry.
    NotApplicable,
    /// Stopped before the outcome was written: the record keeps none and counts as failing.
    Stopped,
    /// The outcome could not be written; the record keeps none and counts as failing.
    Unwritten(String),
    /// The outcome now on the record.
    Written(FlakyOutcome),
}

/// Classifies the failing tests of `failed.record`, running each rerun through `rerun` (which
/// runs the check with the params and `StartedBy` it is given and returns the record it wrote,
/// or `None` when no record was written), and writes the outcome onto the record.
pub(crate) async fn classify_failed<F, Fut>(failed: FailedRow<'_>, mut rerun: F) -> Classified
where
    F: FnMut(Params, StartedBy) -> Fut,
    Fut: Future<Output = Option<EvidenceRecord>>,
{
    let record = failed.record;
    let policy = FlakyPolicy::resolve(failed.decl.flaky.as_ref());
    if !failed.enabled
        || !policy.enabled
        || !failed.decl.writes_result_file()
        || !classifiable(record)
    {
        return Classified::NotApplicable;
    }
    let Some(registry) = registry_at(failed.pin) else {
        return Classified::NotApplicable;
    };
    // The first-time cap bounds the reruns at the base commit; while those do not run no
    // first-time flake is accepted, so the cap has nothing to bound yet.
    let policy = FlakyPolicy {
        first_time_cap: u32::MAX,
        ..policy
    };
    // The flake history that feeds the rate threshold is not kept yet.
    let history = FlakeHistory::new();
    let tips = match tip_phase(&failed, &registry, &policy, &history, &mut rerun).await {
        Some(tips) => tips,
        None => return Classified::Stopped,
    };
    let base = base_phase(&plan(record, &registry, &policy, &history, &tips.reruns));
    let mut outcome = flaky::classify(ClassifyInput {
        check: &record.check,
        pin_commit: &record.pin_commit,
        failing: &record.failing,
        registry: &registry,
        policy: &policy,
        history: &history,
        tip: &tips.reruns,
        base: &base,
    });
    for test in &mut outcome.tests {
        if tips.changed.contains(&test.key) {
            test.verdict = TestVerdict::Unclassified {
                why: TREE_CHANGED.to_string(),
            };
        }
    }
    if failed.stop.is_stopped() {
        return Classified::Stopped;
    }
    match write_outcome(failed.writer, record, &outcome) {
        Ok(true) => Classified::Written(outcome),
        Ok(false) => Classified::NotApplicable,
        Err(error) => {
            log::error!(
                "checks: writing the flaky outcome of {}: {error:#}",
                record.id
            );
            Classified::Unwritten(format!("{error:#}"))
        }
    }
}

/// A finished, whole-run fail that names its failing tests and has no outcome yet.
fn classifiable(record: &EvidenceRecord) -> bool {
    record.is_finished()
        && record.verdict == Verdict::Fail
        && record.variant.params.is_none()
        && record.tree == TreeKind::Tip
        && !record.failing.is_empty()
        && record.flaky.is_none()
}

/// The registry in `pin`; `None` when the pin has no registry file or it is invalid (a file with
/// errors clears nothing).
pub(crate) fn registry_at(pin: &Pin) -> Option<Registry> {
    let path = match pin.resolve(REGISTRY_PATH) {
        Ok(path) => path,
        Err(PinPathError::Missing(_)) => return None,
        Err(error) => {
            log::warn!("checks: the flaky registry: {error}");
            return None;
        }
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => {
            log::warn!("checks: reading {REGISTRY_PATH}: {error}");
            return None;
        }
    };
    let (registry, findings) = flaky::parse(&text);
    if let Some(finding) = findings
        .iter()
        .find(|finding| finding.severity == Severity::Error)
    {
        log::warn!(
            "checks: flaky.toml is invalid: line {}: {}",
            finding.line.unwrap_or(1),
            finding.message
        );
        return None;
    }
    Some(registry)
}

/// The tip reruns per failing key, and the keys a tree change left undecided.
struct Tips {
    reruns: BTreeMap<String, Vec<Rerun>>,
    changed: BTreeSet<String>,
}

/// What [`flaky::plan_reruns`] says is still to run, with no base rerun done.
fn plan(
    record: &EvidenceRecord,
    registry: &Registry,
    policy: &FlakyPolicy,
    history: &FlakeHistory,
    tip: &BTreeMap<String, Vec<Rerun>>,
) -> BTreeMap<String, RerunPlan> {
    flaky::plan_reruns(&PlanInput {
        check: &record.check,
        failing: &record.failing,
        registry,
        policy,
        history,
        tip,
        base: &BTreeMap::new(),
    })
}

/// Runs the tip reruns one at a time, the failing keys in order, until the plan needs none.
/// `None` when the run was stopped.
async fn tip_phase<F, Fut>(
    failed: &FailedRow<'_>,
    registry: &Registry,
    policy: &FlakyPolicy,
    history: &FlakeHistory,
    rerun: &mut F,
) -> Option<Tips>
where
    F: FnMut(Params, StartedBy) -> Fut,
    Fut: Future<Output = Option<EvidenceRecord>>,
{
    let record = failed.record;
    let mut tips = Tips {
        reruns: BTreeMap::new(),
        changed: BTreeSet::new(),
    };
    loop {
        if failed.stop.is_stopped() {
            return None;
        }
        let plans = plan(record, registry, policy, history, &tips.reruns);
        if !tips.changed.is_empty() {
            // The tree moved on: no rerun can speak for the failed record's tree any more.
            for (key, plan) in &plans {
                if plan.tip > 0 {
                    tips.changed.insert(key.clone());
                }
            }
            return Some(tips);
        }
        let Some(key) = record
            .failing
            .iter()
            .find(|key| plans.get(*key).is_some_and(|plan| plan.tip > 0))
        else {
            return Some(tips);
        };
        let done = tips.reruns.get(key).map_or(0, Vec::len);
        let params = Params {
            items: vec![key.clone()],
            repeat_index: Some(u32::try_from(done).unwrap_or(u32::MAX).saturating_add(1)),
            tree: Some(TreeKind::Tip),
            at: None,
        };
        let ran = rerun(params.clone(), record.started_by.clone()).await;
        if failed.stop.is_stopped() {
            return None;
        }
        let result = match &ran {
            None => Rerun {
                id: String::new(),
                result: RerunResult::Inconclusive,
            },
            Some(ran) if ran.tree_key != record.tree_key => {
                tips.changed.insert(key.clone());
                Rerun {
                    id: ran.id.clone(),
                    result: RerunResult::Inconclusive,
                }
            }
            Some(ran) => Rerun {
                id: ran.id.clone(),
                result: if ran.check == record.check && ran.variant.params.as_ref() == Some(&params)
                {
                    RerunResult::of(ran, key)
                } else {
                    RerunResult::Inconclusive
                },
            },
        };
        tips.reruns.entry(key.clone()).or_default().push(result);
    }
}

/// The reruns at the base commit of each test the plan sends there (not registered, every tip
/// rerun passed). They do not run yet: each such test is answered [`BASE_NOT_AVAILABLE`].
fn base_phase(plans: &BTreeMap<String, RerunPlan>) -> BTreeMap<String, Result<Vec<Rerun>, String>> {
    plans
        .iter()
        .filter(|(_, plan)| plan.base > 0)
        .map(|(key, _)| (key.clone(), Err(BASE_NOT_AVAILABLE.to_string())))
        .collect()
}

/// Writes `outcome` onto the stored `record` in one transaction. False when the stored record is
/// gone, is no longer a finished fail, or already holds an outcome.
fn write_outcome(
    writer: &StateWriter,
    record: &EvidenceRecord,
    outcome: &FlakyOutcome,
) -> anyhow::Result<bool> {
    writer.transact(|tx| {
        let stored = scan_records_in(tx, &record_key(record))?
            .into_iter()
            .find(|stored| stored.id == record.id);
        let Some(mut stored) = stored.filter(classifiable) else {
            return Ok(false);
        };
        stored.flaky = Some(outcome.clone());
        store_record(tx, &stored)?;
        Ok(true)
    })
}
