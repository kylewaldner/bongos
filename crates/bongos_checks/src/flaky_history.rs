//! The flake history of the registered tests: one row per test signature in the state namespace
//! `checks.flaky.history` ([`crate::flaky_state::HistoryRow`]), newest outcome last, `true` when
//! the test flaked in that run. The rate threshold ([`bongos_checks_model::flaky::over_threshold`])
//! reads these rows.
//!
//! After a finished, not parameterized, tip run of a check, one outcome is appended for each
//! registered test of that check that the run included: the run's scope was all (or the check is
//! unscoped), or its items list held the key. A test whose key is not in the items list gets
//! nothing, since the run said nothing about it. With `task_checks.flaky_parameterized` on, a
//! parameterized tip run that is not a flaky rerun appends too, but only for the registered tests
//! it failed or whose key its items list names ([`history_included`]). Only the newest
//! `rate_window` outcomes of the check's flaky policy are kept.
//!
//! A test counts as flaked when the run's outcome judged it known (rerun and passed, or not
//! rerun). Every other test of the run, a registered test that passed or one that failed as a
//! regression, a first time failure, an unclassified one or one not accepted, counts as not
//! flaked: those say the test is broken or unknown, not that it is flaky.
//!
//! A failed record's appends are written in the same transaction as its outcome
//! ([`crate::flaky_run`]), so a record whose outcome is already there never appends again. A
//! passing record's appends are written when its row ends. A finished record the engine hands
//! back unchanged on a later run of the same task (nothing left to run) is not told apart from a
//! new one, so a pass appends once per row end.
//!
//! Nothing is kept unless `task_checks.flaky_registry` is on, the check's flaky policy is
//! enabled and the check writes a result file; the registry is the one at the run's pin.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use bongos_checks_model::decl::{CheckDecl, FlakyPolicy};
use bongos_checks_model::evidence::{EvidenceRecord, Scope, TreeKind};
use bongos_checks_model::flaky::{
    FlakeHistory, FlakeId, FlakyOutcome, Platform, Registry, TestVerdict,
};
use bongos_checks_model::verdict::Verdict;
use bongos_project_repo::{StateHandle, StateRead, StateTx, StateWriter};

use crate::flaky_run::registry_at;
use crate::flaky_state::{HistoryRow, get_appended_in, get_history_in, put_appended, put_history};
use crate::pin::Pin;
use crate::run::ITEMS_FILE;
use bongos_checks_model::bundle::HistoryEntry;

/// The tests a run included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Included {
    /// Every test: the scope was all, or the check has none.
    All,
    /// Only these keys.
    Items(BTreeSet<String>),
}

impl Included {
    pub(crate) fn contains(&self, key: &str) -> bool {
        match self {
            Included::All => true,
            Included::Items(items) => items.contains(key),
        }
    }
}

/// What `record`'s run included, read from the items file the run left in its folder under
/// `output_dir`. An items file that cannot be read includes nothing.
pub(crate) fn included_of(output_dir: &Path, record: &EvidenceRecord) -> Included {
    match &record.variant.scope {
        Scope::All | Scope::Unscoped => Included::All,
        Scope::None { .. } => Included::Items(BTreeSet::new()),
        Scope::Items { .. } => {
            let path = output_dir.join(&record.id).join(ITEMS_FILE);
            match std::fs::read_to_string(&path) {
                Ok(text) => Included::Items(text.lines().map(str::to_string).collect()),
                Err(error) => {
                    log::warn!("checks: reading the items of {}: {error}", record.id);
                    Included::Items(BTreeSet::new())
                }
            }
        }
    }
}

/// The tests whose history a run of `record` speaks for: what the run `included` for a whole run;
/// for a parameterized run only the tests it failed and those whose key its items list names (a
/// shard value is not a test key, so the shard's passing tests get nothing).
pub(crate) fn history_included(record: &EvidenceRecord, included: &Included) -> Included {
    match &record.variant.params {
        None => included.clone(),
        Some(params) => Included::Items(
            record
                .failing
                .iter()
                .chain(&params.items)
                .cloned()
                .collect(),
        ),
    }
}

/// The history rows of the tests `ids` on the default platform, read under their signatures; a
/// test with no row, and any row that cannot be read, is left out (an unreadable history never
/// hides a failure).
pub(crate) fn history_for<'a>(
    writer: &StateWriter,
    ids: impl IntoIterator<Item = &'a FlakeId>,
) -> FlakeHistory {
    unreadable_as_empty(writer.read(|read| Ok(history_in(read, ids))))
}

/// [`history_for`] over a project's state handle, a writer or a reader, so a window that only
/// reads the state sees the rows the writer's window does.
pub(crate) fn history_of<'a>(
    state: &StateHandle,
    ids: impl IntoIterator<Item = &'a FlakeId>,
) -> FlakeHistory {
    unreadable_as_empty(state.read(|read| Ok(history_in(read, ids))))
}

fn unreadable_as_empty(read: anyhow::Result<FlakeHistory>) -> FlakeHistory {
    read.unwrap_or_else(|error| {
        log::warn!("checks: reading the flake history: {error:#}");
        FlakeHistory::new()
    })
}

fn history_in<'a>(read: &StateRead, ids: impl IntoIterator<Item = &'a FlakeId>) -> FlakeHistory {
    let mut history = FlakeHistory::new();
    for id in ids {
        let signature = Registry::signature(id, Platform::default());
        match crate::flaky_state::get_history(read, &signature) {
            Ok(Some(row)) => {
                history.insert(id.clone(), row.outcomes);
            }
            Ok(None) => {}
            Err(error) => {
                log::warn!("checks: reading the flake history of {signature}: {error:#}");
            }
        }
    }
    history
}

/// The signature and outcome to append for each registered test of `check` that `included` holds:
/// flaked when `outcome` judged the test known or known and not rerun, else not.
pub(crate) fn outcomes_of(
    check: &str,
    registry: &Registry,
    included: &Included,
    outcome: Option<&FlakyOutcome>,
) -> Vec<(String, bool)> {
    let mut found = BTreeMap::new();
    for entry in registry.tests.iter().filter(|entry| entry.check == check) {
        if !included.contains(&entry.key) {
            continue;
        }
        let flaked = outcome.is_some_and(|outcome| {
            outcome.tests.iter().any(|test| {
                test.key == entry.key
                    && matches!(
                        test.verdict,
                        TestVerdict::Known { .. } | TestVerdict::KnownNotRerun
                    )
            })
        });
        found.insert(
            Registry::signature(&FlakeId::new(check, &entry.key), Platform::default()),
            flaked,
        );
    }
    found.into_iter().collect()
}

/// Appends each outcome of `outcomes` (signature, flaked) to its history row in `tx`, keeping the
/// newest `window` entries. A store that keeps a journal of its appends (a branch job's seeded
/// throwaway store, [`crate::flaky_state::AppendedRow`]) journals them too, whole, whatever the
/// window cut from the rows.
pub(crate) fn append_outcomes_in(
    tx: &mut StateTx,
    outcomes: &[(String, bool)],
    window: u32,
) -> anyhow::Result<()> {
    if window == 0 || outcomes.is_empty() {
        return Ok(());
    }
    let window = window as usize;
    for (signature, flaked) in outcomes {
        let mut row = get_history_in(tx, signature)?.unwrap_or_else(HistoryRow::default);
        row.outcomes.push(*flaked);
        if row.outcomes.len() > window {
            let excess = row.outcomes.len() - window;
            row.outcomes.drain(..excess);
        }
        put_history(tx, signature, &row)?;
    }
    if let Some(mut journal) = get_appended_in(tx)? {
        journal
            .entries
            .extend(outcomes.iter().map(|(signature, flaked)| HistoryEntry {
                signature: signature.clone(),
                flaked: *flaked,
            }));
        put_appended(tx, &journal)?;
    }
    Ok(())
}

/// A row that just ended with a pass, handed to [`record_passed`].
pub(crate) struct PassedRow<'a> {
    /// `task_checks.flaky_registry`.
    pub enabled: bool,
    /// `task_checks.flaky_parameterized`: a parameterized pass appends too.
    pub parameterized: bool,
    pub decl: &'a CheckDecl,
    /// The pin the run started with; the registry is read from it.
    pub pin: &'a Pin,
    pub writer: &'a StateWriter,
    pub record: &'a EvidenceRecord,
    pub included: &'a Included,
}

/// Appends "not flaked" for each registered test of a finished tip pass that the run included
/// (a parameterized one only with `parameterized`, never a flaky rerun, and only the tests
/// [`history_included`] keeps). True when the appends were written.
pub(crate) fn record_passed(passed: PassedRow<'_>) -> bool {
    let record = passed.record;
    let policy = FlakyPolicy::resolve(passed.decl.flaky.as_ref());
    let params_allowed = match &record.variant.params {
        None => true,
        Some(params) => passed.parameterized && !params.flaky_rerun,
    };
    if !passed.enabled
        || !policy.enabled
        || !passed.decl.writes_result_file()
        || !record.is_finished()
        || record.verdict != Verdict::Pass
        || !params_allowed
        || record.tree != TreeKind::Tip
    {
        return false;
    }
    let Some(registry) = registry_at(passed.pin) else {
        return false;
    };
    let included = history_included(record, passed.included);
    let outcomes = outcomes_of(&record.check, &registry, &included, None);
    if outcomes.is_empty() {
        return false;
    }
    match passed
        .writer
        .transact(|tx| append_outcomes_in(tx, &outcomes, policy.rate_window))
    {
        Ok(()) => true,
        Err(error) => {
            log::error!(
                "checks: writing the flake history of {}: {error:#}",
                record.id
            );
            false
        }
    }
}
