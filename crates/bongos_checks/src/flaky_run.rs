//! The reruns of a failed check against the flaky test registry. When a row ends with a fail,
//! the engine hands its record here before the next row (so before the row's `or_accepted`
//! check): each failing test is run again alone, at the tip, and the outcome is written onto the
//! failed record in one transaction. The record's verdict stays a fail; a row counts it as
//! satisfied only when the outcome clears every failing test
//! ([`bongos_checks_model::evidence::row_status`]).
//!
//! Past the rate threshold, a registered test is not accepted and not rerun
//! ([`crate::flaky_history`] keeps the history rows it reads). The same transaction that writes
//! the outcome appends the run's entries to the flake history.
//!
//! Nothing runs unless `task_checks.flaky_registry` is on, the check's flaky policy is enabled,
//! the check writes a result file, the record is a finished fail naming its failing tests and
//! holding no outcome yet, and the run's pin holds a valid registry. A parameterized record is
//! classified only when `task_checks.flaky_parameterized` is on and it is not itself a flaky
//! rerun. The registry is read from that pin, never from a working copy, so an edit there, or a
//! registry landed while the run goes on, changes nothing.
//!
//! Each rerun is a run of the same check on the same pin, started clean (no part of an earlier
//! record is kept, so every rerun is a real process), with the failed record's `StartedBy` and
//! the params [`rerun_params`] builds (`items: [key]`, or a parameterized record's own items,
//! `repeat_index`, `tree: Tip`, `flaky_rerun`), so it satisfies nothing itself and is never
//! classified. Its result is read only from the record the engine just wrote
//! ([`RerunResult::of`]), never from its output. A parameterized record's registered tests are
//! looked up by check and key, whatever the shard, and rerun with the whole slice. With
//! `task_checks.flaky_slices` off it judges only those; a test not in the registry is not
//! accepted, so the record keeps failing. With it on, each test not in the registry gets the tip
//! and base reruns a whole run's does, alone ([`rerun_params_alone`], `items: [key]`). A pass of
//! such a rerun counts only when the slice's own items name the key ([`rerun_result`]): a record
//! lists no tests that ran and its scope only echoes the items asked for, so a check whose items
//! are shard names could run nothing for `items: [key]` and pass. Otherwise the pass is
//! inconclusive, the test unclassified and the record keeps failing. The first-time cap counts
//! per record, so per slice. With a time limit on the run ([`FailedRow::rerun_by`], a branch
//! job's cut), such tests are rerun only when their reruns, each taken to last as long as the
//! failed record but at most [`RERUN_ALONE_ALLOWANCE`], fit before it with [`DEADLINE_GRACE`] to spare; otherwise none is rerun and
//! each is not accepted, [`NEAR_LIMIT`] ([`near_limit`]).
//! A rerun on another tree than the failed record's makes the test unclassified, "the tree
//! changed while rerunning", and no further rerun runs.
//!
//! A stop (cancel, drain) or a crash before the outcome is written leaves the failed record
//! without one, so it counts as failing; the next run on the same key finds that finished record
//! again (its parts are kept) and classifies it then, before it is reported.
//!
//! Registered tests are judged here (known, not rerun, regression or fails at base). Tests not in
//! the registry also get their tip reruns; when more of them failed than the policy's
//! `first_time_cap`, none whose tip reruns passed is rerun at the base commit and each is not
//! accepted. Otherwise each one whose tip reruns all passed runs again alone on the base tree
//! ([`base_phase`]), and so does every test, registered or not, whose tip rerun failed. For that
//! one a base pass makes it a regression, and a fail at every base rerun, each base record naming
//! the test in its failing list (a base failing with no test named never counts), makes it fails
//! at base, which clears it as not this branch's regression. A base rerun runs with
//! `Params { items: [key], repeat_index, tree: Base, at, flaky_rerun }`, where `at` is
//! `None` for the first base rerun (the engine checks out the merge base) and then the first base
//! record's `base`, so every base rerun of the phase runs on the same commit. A base rerun counts
//! only when its record is a base record of the same check with those params on the phase's one
//! base tree key; anything else is inconclusive, never a pass. When no base record is written at
//! all (the task has no base branch, or the base tree could not be built) every test still
//! waiting is unclassified. A first-time flake past the cap, in the order of the failing list, is
//! not accepted.
//!
//! The base reruns get their trees from the engine as any base run does: the second tree a lane
//! lends, held in the run's leases only while that rerun runs (they are cleared after each
//! rerun, so none outlives the phase, also on a stop), or at once a temporary tree when the lane's
//! is busy; a temporary tree left by a crash is swept at the next load.
//!
//! On the hosted runner ([`crate::flaky_seams::HostedRunner`]) the whole base phase is bounded by
//! the policy's `hosted_base_budget_minutes` on the engine's clock, from the start of its first
//! rerun (its tree checkout included). When the budget ends the base rerun that runs is stopped
//! and every test still waiting on base reruns is unclassified, "base reruns stopped at the N
//! minute budget". Off the hosted runner no budget applies.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::pin;
use std::time::{Duration, Instant};

use bongos_checks_model::decl::{CheckDecl, FlakyPolicy, Severity};
use bongos_checks_model::evidence::{EvidenceRecord, Params, StartedBy, TreeKind};
use bongos_checks_model::flaky::{
    self, ClassifyInput, FlakeHistory, FlakeId, FlakyOutcome, PlanInput, Platform, REGISTRY_PATH,
    Registry, Rerun, RerunPlan, RerunResult, TestVerdict,
};
use bongos_checks_model::verdict::Verdict;
use bongos_project_repo::StateWriter;
use bongos_workflow::detached::DEADLINE_GRACE;
use futures::future::{Either, select};

use crate::evidence_store::{record_key, scan_records_in, store_record};
use crate::flaky_history::{
    Included, append_outcomes_in, history_for, history_included, outcomes_of,
};
use crate::pin::{Pin, PinPathError};
use crate::pools::CheckClock;
use bongos_core::cancel::CancelToken;

/// Why a test is unclassified when a rerun ran on another tree than the failed record's.
pub const TREE_CHANGED: &str = "the tree changed while rerunning";
/// Why the tests waiting on base reruns are unclassified when no base record was written.
pub const BASE_UNAVAILABLE: &str = "the base tree could not be built";

/// Why the tests still waiting on base reruns are unclassified when the hosted budget ended.
pub fn budget_reached(minutes: u32) -> String {
    format!("base reruns stopped at the {minutes} minute budget")
}

/// The failed row handed to [`classify_failed`].
pub(crate) struct FailedRow<'a> {
    /// `task_checks.flaky_registry`.
    pub enabled: bool,
    /// `task_checks.flaky_parameterized`: a parameterized record is classified too.
    pub parameterized: bool,
    /// `task_checks.flaky_slices`: a parameterized record's tests not in the registry are judged
    /// too, each rerun alone, as a whole run's are.
    pub slices: bool,
    pub decl: &'a CheckDecl,
    /// The pin the run started with; the registry is read from it.
    pub pin: &'a Pin,
    pub writer: &'a StateWriter,
    /// The record the row just ended with.
    pub record: &'a EvidenceRecord,
    pub stop: &'a CancelToken,
    /// The engine's clock; the hosted base budget is measured on it.
    pub clock: &'a dyn CheckClock,
    /// Whether this process is the hosted runner, whose base phase has a budget.
    pub hosted: bool,
    /// The tests the run included; only those get a flake history entry.
    pub included: &'a Included,
    /// [`crate::engine::PreparedRun::rerun_by`]: a slice's tests not in the registry are rerun
    /// only when their reruns fit before it ([`near_limit`]). `None` sets no limit.
    pub rerun_by: Option<Instant>,
    /// The branch's changed files, repo-relative; None when unknown.
    pub changed: Option<&'a [String]>,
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
/// runs the check with the params and `StartedBy` it is given, stopped through the stop handle it
/// is given, and returns the record it wrote, or `None` when no record was written), and writes
/// the outcome onto the record.
pub(crate) async fn classify_failed<F, Fut>(failed: FailedRow<'_>, mut rerun: F) -> Classified
where
    F: FnMut(Params, StartedBy, CancelToken) -> Fut,
    Fut: Future<Output = Option<EvidenceRecord>>,
{
    let record = failed.record;
    let policy = FlakyPolicy::resolve(failed.decl.flaky.as_ref());
    if !failed.enabled
        || !policy.enabled
        || !failed.decl.writes_result_file()
        || !classifiable(record, failed.parameterized)
    {
        return Classified::NotApplicable;
    }
    let Some(registry) = registry_at(failed.pin) else {
        return Classified::NotApplicable;
    };
    // The history of the failing registered tests feeds the rate threshold; an unreadable
    // history counts as empty, so it never hides a failure.
    let ids: Vec<FlakeId> = record
        .failing
        .iter()
        .map(|key| FlakeId::new(&record.check, key))
        .filter(|id| registry.lookup(id, Platform::default()).is_some())
        .collect();
    let history = history_for(failed.writer, &ids);
    let skipped = near_limit(&failed, &registry, &policy);
    let tips = match tip_phase(&failed, &registry, &policy, &history, &skipped, &mut rerun).await {
        Some(tips) => tips,
        None => return Classified::Stopped,
    };
    // Past the first-time cap the plan sends no test to the base commit, and `classify` does
    // not accept them (a tip failure is still a regression).
    let base = match base_phase(
        &failed,
        &registry,
        &policy,
        &history,
        &tips.reruns,
        &skipped,
        &mut rerun,
    )
    .await
    {
        Some(base) => base,
        None => return Classified::Stopped,
    };
    let mut outcome = flaky::classify(ClassifyInput {
        check: &record.check,
        pin_commit: &record.pin_commit,
        failing: &record.failing,
        registry: &registry,
        policy: &policy,
        history: &history,
        tip: &tips.reruns,
        base: &base,
        changed: failed.changed,
    });
    cap_first_time(
        &mut outcome,
        &record.check,
        &record.failing,
        &registry,
        &policy,
    );
    let parameterized = record.variant.params.is_some();
    for test in &mut outcome.tests {
        if skipped.contains(&test.key) {
            test.verdict = TestVerdict::NotAccepted {
                why: NEAR_LIMIT.to_string(),
            };
        } else if tips.changed.contains(&test.key) {
            test.verdict = TestVerdict::Unclassified {
                why: TREE_CHANGED.to_string(),
            };
        } else if parameterized
            && !failed.slices
            && registry
                .lookup(&FlakeId::new(&record.check, &test.key), Platform::default())
                .is_none()
        {
            test.verdict = TestVerdict::NotAccepted {
                why: NOT_REGISTERED.to_string(),
            };
        }
    }
    if failed.stop.is_cancelled() {
        return Classified::Stopped;
    }
    let included = history_included(record, failed.included);
    let appends = outcomes_of(&record.check, &registry, &included, Some(&outcome));
    match write_outcome(
        failed.writer,
        record,
        &outcome,
        &appends,
        policy.rate_window,
        failed.parameterized,
    ) {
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

/// A finished tip fail that names its failing tests and has no outcome yet: a whole run, or, when
/// `parameterized` (`task_checks.flaky_parameterized`), a run with params that is not itself a
/// flaky rerun.
fn classifiable(record: &EvidenceRecord, parameterized: bool) -> bool {
    let params_allowed = match &record.variant.params {
        None => true,
        Some(params) => parameterized && !params.flaky_rerun,
    };
    record.is_finished()
        && record.verdict == Verdict::Fail
        && params_allowed
        && record.tree == TreeKind::Tip
        && !record.failing.is_empty()
        && record.flaky.is_none()
}

/// Why a test not in the registry is not accepted when a parameterized run failed it with
/// `task_checks.flaky_slices` off: only registered tests are judged there, so the record keeps
/// failing.
pub const NOT_REGISTERED: &str =
    "not in the registry; a parameterized run accepts only registered tests";

/// Why a slice's test not in the registry is not accepted when its reruns would not fit before
/// the run's limit ([`near_limit`]): none was rerun, so the slice keeps failing.
pub const NEAR_LIMIT: &str = "the slice's time limit is near; the rerun was skipped";

/// What one rerun of a single test is charged at most: its startup plus the test. The records
/// carry no per-test durations, so the slice's own duration is only used when it is shorter.
const RERUN_ALONE_ALLOWANCE: Duration = Duration::from_secs(120);

/// The keys of `failed`'s record that reruns alone in its slice ([`reruns_alone_in_slice`]) when
/// their reruns would not fit before [`FailedRow::rerun_by`]; none of them is rerun. Each rerun
/// runs one test, so it is charged the failed record's duration capped at
/// [`RERUN_ALONE_ALLOWANCE`] (the whole slice's duration is no bound on one test), every key gets
/// the policy's tip reruns and, within the first-time cap, its base reruns, and
/// [`DEADLINE_GRACE`] is kept free. Empty with no limit, or when they fit.
fn near_limit(
    failed: &FailedRow<'_>,
    registry: &Registry,
    policy: &FlakyPolicy,
) -> BTreeSet<String> {
    let Some(rerun_by) = failed.rerun_by else {
        return BTreeSet::new();
    };
    let record = failed.record;
    let candidates: BTreeSet<String> = record
        .failing
        .iter()
        .filter(|key| {
            judged(record, registry, key, failed.slices)
                && reruns_alone_in_slice(failed, registry, key)
        })
        .cloned()
        .collect();
    if candidates.is_empty() {
        return candidates;
    }
    let count = u32::try_from(candidates.len()).unwrap_or(u32::MAX);
    let base = if count <= policy.first_time_cap {
        policy.base_reruns
    } else {
        0
    };
    let reruns = count.saturating_mul(policy.tip_reruns.saturating_add(base));
    let per_rerun =
        Duration::from_millis(record.duration_ms.unwrap_or(0)).min(RERUN_ALONE_ALLOWANCE);
    let needed = per_rerun.saturating_mul(reruns) + DEADLINE_GRACE;
    if failed.clock.now() + needed > rerun_by {
        candidates
    } else {
        BTreeSet::new()
    }
}

/// The params of one rerun of `key` of a record whose params are `parent`: with none, `key` alone
/// ([`rerun_params_alone`]); with some, the parent's items unchanged (a shard is not a test key,
/// so the whole shard runs again and only `key` is judged). Always marked as a flaky rerun, so it
/// is never classified.
pub(crate) fn rerun_params(
    parent: Option<&Params>,
    key: &str,
    repeat_index: u32,
    tree: TreeKind,
    at: Option<String>,
) -> Params {
    match parent {
        None => rerun_params_alone(key, repeat_index, tree, at),
        Some(parent) => Params {
            items: parent.items.clone(),
            repeat_index: Some(repeat_index),
            tree: Some(tree),
            at,
            flaky_rerun: true,
        },
    }
}

/// The params of one rerun of `key` alone (`items: [key]`), the form a whole run's rerun takes;
/// with `task_checks.flaky_slices` on, a parameterized record's test not in the registry is rerun
/// so too. Its pass counts for such a test only when the slice's own items name `key`
/// ([`rerun_result`]); otherwise it is inconclusive, so the test is unclassified and the record
/// keeps failing. Always marked as a flaky rerun, so it is never classified.
pub(crate) fn rerun_params_alone(
    key: &str,
    repeat_index: u32,
    tree: TreeKind,
    at: Option<String>,
) -> Params {
    Params {
        items: vec![key.to_string()],
        repeat_index: Some(repeat_index),
        tree: Some(tree),
        at,
        flaky_rerun: true,
    }
}

/// The params of the rerun of `key` of `failed`'s record: a registered test of a parameterized
/// record reruns the whole slice ([`rerun_params`]); with `task_checks.flaky_slices` on, a test
/// of one not in the registry reruns alone ([`rerun_params_alone`]).
fn rerun_params_for(
    failed: &FailedRow<'_>,
    registry: &Registry,
    key: &str,
    repeat_index: u32,
    tree: TreeKind,
    at: Option<String>,
) -> Params {
    if reruns_alone_in_slice(failed, registry, key) {
        rerun_params_alone(key, repeat_index, tree, at)
    } else {
        let parent = failed.record.variant.params.as_ref();
        rerun_params(parent, key, repeat_index, tree, at)
    }
}

/// Whether `key` of `failed`'s record is rerun alone although the record is a slice: with
/// `task_checks.flaky_slices` on, a test of a parameterized record not in the registry.
fn reruns_alone_in_slice(failed: &FailedRow<'_>, registry: &Registry, key: &str) -> bool {
    let record = failed.record;
    record.variant.params.is_some()
        && failed.slices
        && registry
            .lookup(&FlakeId::new(&record.check, key), Platform::default())
            .is_none()
}

/// What the rerun record `ran` of `key` of `failed`'s record shows ([`RerunResult::of`]), except
/// that a pass of a slice's test rerun alone ([`reruns_alone_in_slice`]) counts only when the
/// failed slice's own items name `key`. A record carries no list of the tests that ran, and its
/// scope only echoes the items asked for, so a check whose items are shard names could run no
/// test for `items: [key]` and still pass; the slice naming `key` among its items is the only
/// evidence that `key` is an item the check runs. Without it the pass is inconclusive, so the
/// test is unclassified and the slice keeps failing. A whole run's and a registered test's
/// reruns are read as [`RerunResult::of`] reads them.
fn rerun_result(
    failed: &FailedRow<'_>,
    registry: &Registry,
    ran: &EvidenceRecord,
    key: &str,
) -> RerunResult {
    let result = RerunResult::of(ran, key);
    let named = failed
        .record
        .variant
        .params
        .as_ref()
        .is_some_and(|params| params.items.iter().any(|item| item == key));
    if result == RerunResult::Pass && reruns_alone_in_slice(failed, registry, key) && !named {
        RerunResult::Inconclusive
    } else {
        result
    }
}

/// The 1-based index of the rerun after `done` reruns.
fn next_index(done: usize) -> u32 {
    u32::try_from(done).unwrap_or(u32::MAX).saturating_add(1)
}

/// Whether the reruns judge `key`: every failing test of a whole run; of a parameterized run the
/// registered ones, and with `slices` (`task_checks.flaky_slices`) every one, unless the record is
/// itself a flaky rerun.
fn judged(record: &EvidenceRecord, registry: &Registry, key: &str, slices: bool) -> bool {
    match &record.variant.params {
        None => true,
        Some(params) => {
            (slices && !params.flaky_rerun)
                || registry
                    .lookup(&FlakeId::new(&record.check, key), Platform::default())
                    .is_some()
        }
    }
}

/// The registry in `pin`; `None` when the pin has no registry file or it is invalid (a file with
/// errors clears nothing).
pub(crate) fn registry_at(pin: &Pin) -> Option<Registry> {
    registry_in(&pin.definitions())
}

/// The registry in the `definitions/` folder `definitions` (a pin's, or master's checkout); `None`
/// as for [`registry_at`].
pub(crate) fn registry_in(definitions: &std::path::Path) -> Option<Registry> {
    let path = match crate::pin::resolve_in(definitions, REGISTRY_PATH) {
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

/// What [`flaky::plan_reruns`] says is still to run after the `tip` and `base` reruns done.
fn plan(
    record: &EvidenceRecord,
    registry: &Registry,
    policy: &FlakyPolicy,
    history: &FlakeHistory,
    tip: &BTreeMap<String, Vec<Rerun>>,
    base: &BTreeMap<String, Vec<Rerun>>,
) -> BTreeMap<String, RerunPlan> {
    flaky::plan_reruns(&PlanInput {
        check: &record.check,
        failing: &record.failing,
        registry,
        policy,
        history,
        tip,
        base,
    })
}

/// Runs the tip reruns one at a time, the failing keys in order, until the plan needs none; a
/// key in `skipped` ([`near_limit`]) is not rerun. `None` when the run was stopped.
async fn tip_phase<F, Fut>(
    failed: &FailedRow<'_>,
    registry: &Registry,
    policy: &FlakyPolicy,
    history: &FlakeHistory,
    skipped: &BTreeSet<String>,
    rerun: &mut F,
) -> Option<Tips>
where
    F: FnMut(Params, StartedBy, CancelToken) -> Fut,
    Fut: Future<Output = Option<EvidenceRecord>>,
{
    let record = failed.record;
    let mut tips = Tips {
        reruns: BTreeMap::new(),
        changed: BTreeSet::new(),
    };
    loop {
        if failed.stop.is_cancelled() {
            return None;
        }
        let plans = plan(
            record,
            registry,
            policy,
            history,
            &tips.reruns,
            &BTreeMap::new(),
        );
        if !tips.changed.is_empty() {
            // The tree moved on: no rerun can speak for the failed record's tree any more.
            for (key, plan) in &plans {
                if plan.tip > 0 && !skipped.contains(key) {
                    tips.changed.insert(key.clone());
                }
            }
            return Some(tips);
        }
        let Some(key) = record.failing.iter().find(|key| {
            judged(record, registry, key, failed.slices)
                && !skipped.contains(*key)
                && plans.get(*key).is_some_and(|plan| plan.tip > 0)
        }) else {
            return Some(tips);
        };
        let done = tips.reruns.get(key).map_or(0, Vec::len);
        let params = rerun_params_for(failed, registry, key, next_index(done), TreeKind::Tip, None);
        let ran = rerun(
            params.clone(),
            record.started_by.clone(),
            failed.stop.clone(),
        )
        .await;
        if failed.stop.is_cancelled() {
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
                    rerun_result(failed, registry, ran, key)
                } else {
                    RerunResult::Inconclusive
                },
            },
        };
        tips.reruns.entry(key.clone()).or_default().push(result);
    }
}

/// Runs the reruns at the base commit, one at a time, the failing keys in order, for each test
/// the plan sends there (a tip rerun failed; or not registered, every tip rerun passed, the
/// first-time cap not passed), until the plan needs none. For a test whose tip rerun failed, a
/// base fail whose record does not name the test is inconclusive. A key in `skipped`
/// ([`near_limit`]) is not rerun. Each key's base
/// reruns, or why they did not all run. `None` when the run was stopped.
async fn base_phase<F, Fut>(
    failed: &FailedRow<'_>,
    registry: &Registry,
    policy: &FlakyPolicy,
    history: &FlakeHistory,
    tip: &BTreeMap<String, Vec<Rerun>>,
    skipped: &BTreeSet<String>,
    rerun: &mut F,
) -> Option<BTreeMap<String, Result<Vec<Rerun>, String>>>
where
    F: FnMut(Params, StartedBy, CancelToken) -> Fut,
    Fut: Future<Output = Option<EvidenceRecord>>,
{
    let record = failed.record;
    let budget = failed
        .hosted
        .then(|| Duration::from_secs(u64::from(policy.hosted_base_budget_minutes) * 60));
    let mut done: BTreeMap<String, Vec<Rerun>> = BTreeMap::new();
    // The end of the budget, set when the first base rerun starts.
    let mut deadline: Option<Instant> = None;
    // The commit text and tree key of the phase's first base record; every later base rerun
    // runs `at` that commit and must be on that tree.
    let mut at: Option<String> = None;
    let mut base_key: Option<String> = None;
    // Why the phase ended before the plan was done.
    let mut ended: Option<String> = None;
    loop {
        if failed.stop.is_cancelled() {
            return None;
        }
        let plans = plan(record, registry, policy, history, tip, &done);
        let Some(key) = record.failing.iter().find(|key| {
            judged(record, registry, key, failed.slices)
                && !skipped.contains(*key)
                && plans.get(*key).is_some_and(|plan| plan.base > 0)
        }) else {
            break;
        };
        let deadline =
            budget.map(|budget| *deadline.get_or_insert_with(|| failed.clock.now() + budget));
        if deadline.is_some_and(|end| failed.clock.now() >= end) {
            ended = Some(budget_reached(policy.hosted_base_budget_minutes));
            break;
        }
        let count = done.get(key).map_or(0, Vec::len);
        let params = rerun_params_for(
            failed,
            registry,
            key,
            next_index(count),
            TreeKind::Base,
            at.clone(),
        );
        let part = CancelToken::default();
        let out_of_time = Cell::new(false);
        let running = rerun(params.clone(), record.started_by.clone(), part.clone());
        let ran = run_part(running, &part, failed, deadline, &out_of_time).await;
        if failed.stop.is_cancelled() {
            return None;
        }
        if out_of_time.get() {
            // What the stopped rerun wrote speaks for nothing.
            ended = Some(budget_reached(policy.hosted_base_budget_minutes));
            break;
        }
        let Some(ran) = ran else {
            // No base record at all: no base branch, or no base tree. It would be the same for
            // every other test, so none runs.
            ended = Some(BASE_UNAVAILABLE.to_string());
            break;
        };
        let on_phase_tree = base_key.as_ref().is_none_or(|key| *key == ran.tree_key);
        let counts = ran.check == record.check
            && ran.tree == TreeKind::Base
            && ran.variant.params.as_ref() == Some(&params)
            && ran.base.is_some()
            && (at.is_none() || ran.base == at)
            && on_phase_tree;
        if counts && at.is_none() {
            at = ran.base.clone();
            base_key = Some(ran.tree_key.clone());
        }
        // A base fail clears a tip failure only when the record names the test: a base broken
        // as a whole must not clear the branch.
        let tip_failed = tip
            .get(key)
            .is_some_and(|reruns| reruns.iter().any(|r| r.result == RerunResult::Fail));
        let result = if counts {
            match rerun_result(failed, registry, &ran, key) {
                RerunResult::Fail if tip_failed && !ran.failing.iter().any(|k| k == key) => {
                    RerunResult::Inconclusive
                }
                result => result,
            }
        } else {
            RerunResult::Inconclusive
        };
        done.entry(key.clone()).or_default().push(Rerun {
            id: ran.id.clone(),
            result,
        });
    }
    let plans = plan(record, registry, policy, history, tip, &done);
    let mut base = BTreeMap::new();
    for (key, plan) in plans {
        match &ended {
            Some(why) if plan.base > 0 => {
                base.insert(key, Err(why.clone()));
            }
            _ => {
                if let Some(reruns) = done.remove(&key) {
                    base.insert(key, Ok(reruns));
                }
            }
        }
    }
    Some(base)
}

/// Awaits `running`, one base rerun, stopping it through `part` when the run is stopped or
/// `deadline` passes on the engine's clock (then `out_of_time` is set). A stopped rerun is still
/// awaited to its end, so its trees and leases go as for any check.
async fn run_part<Fut>(
    running: Fut,
    part: &CancelToken,
    failed: &FailedRow<'_>,
    deadline: Option<Instant>,
    out_of_time: &Cell<bool>,
) -> Option<EvidenceRecord>
where
    Fut: Future<Output = Option<EvidenceRecord>>,
{
    let clock = failed.clock;
    let timer = async move {
        match deadline {
            Some(end) => {
                let left = end.saturating_duration_since(clock.now());
                if !left.is_zero() {
                    clock.sleep(left).await;
                }
                out_of_time.set(true);
            }
            None => std::future::pending::<()>().await,
        }
    };
    let stopper = async {
        select(pin!(failed.stop.cancelled()), pin!(timer)).await;
        part.cancel();
    };
    let mut running = pin!(running);
    match select(running.as_mut(), pin!(stopper)).await {
        Either::Left((ran, _)) => ran,
        Either::Right(((), _)) => running.await,
    }
}

/// Makes every first-time flake past the policy's cap, in the order of `failing`, not accepted.
/// The plan sends no test to the base commit when more than the cap failed, so this only guards
/// the cap's count per run of the check (one record: a whole run, or one slice).
pub(crate) fn cap_first_time(
    outcome: &mut FlakyOutcome,
    check: &str,
    failing: &[String],
    registry: &Registry,
    policy: &FlakyPolicy,
) {
    let mut accepted = 0u32;
    let unregistered = failing
        .iter()
        .filter(|key| {
            registry
                .lookup(&FlakeId::new(check, key), Platform::default())
                .is_none()
        })
        .count();
    for key in failing {
        let Some(test) = outcome.tests.iter_mut().find(|test| test.key == *key) else {
            continue;
        };
        if !matches!(test.verdict, TestVerdict::FirstTime { .. }) {
            continue;
        }
        if accepted < policy.first_time_cap {
            accepted += 1;
        } else {
            test.verdict = TestVerdict::NotAccepted {
                why: format!(
                    "{unregistered} tests not in the registry failed; at most {} first-time flakes are accepted per run",
                    policy.first_time_cap
                ),
            };
        }
    }
}

/// Writes `outcome` onto the stored `record`, and the flake history `appends` (signature,
/// flaked), in one transaction. False, with nothing written, when the stored record is gone, is
/// no longer a finished fail, or already holds an outcome.
fn write_outcome(
    writer: &StateWriter,
    record: &EvidenceRecord,
    outcome: &FlakyOutcome,
    appends: &[(String, bool)],
    window: u32,
    parameterized: bool,
) -> anyhow::Result<bool> {
    writer.transact(|tx| {
        let stored = scan_records_in(tx, &record_key(record))?
            .into_iter()
            .find(|stored| stored.id == record.id);
        let Some(mut stored) = stored.filter(|stored| classifiable(stored, parameterized)) else {
            return Ok(false);
        };
        stored.flaky = Some(outcome.clone());
        store_record(tx, &stored)?;
        append_outcomes_in(tx, appends, window)?;
        Ok(true)
    })
}
