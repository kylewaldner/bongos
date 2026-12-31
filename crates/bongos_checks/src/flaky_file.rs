//! The filing of flaky tests: after a classification's outcome is written, each test it cleared
//! (known, known and not rerun, or a first-time flake) and each registered test past the rate
//! threshold is filed as a sighting in the registry's fix queue ([`FlakyQueue::file`], which folds
//! it into the open item of the test's signature, or reopens a done one first). The threshold's
//! sighting carries the note [`TOO_OFTEN`]. A first-time flake then gets its registry entry naming
//! the item the queue answered: item first, entry second, so an entry always names an item. Two
//! lanes on one new test get the same item from the fold and land the same entry once (the second
//! finds it at master). A registered test whose entry names a closed or missing item is relinked
//! to the item its sighting made. Regressions, unclassified tests and first-time flakes past the
//! cap file nothing.
//!
//! What a test owes is written as a pending row (`checks.flaky.pending`, by signature) before any
//! call and deleted once the work is done. A failed call (no fix queue, a refused landing) or a
//! crash leaves it; once the sighting was filed the row holds its item, so a retry files nothing
//! twice. A new sighting of a signature whose row is still pending folds into the row: the
//! evidence not filed yet is kept and filed first, one sighting each, so every record reaches
//! the item. When the signature's work runs now, the new evidence folds into its row instead and
//! that work files it before it deletes the row. A crash between the item and the entry leaves the row without its item: the retry files
//! the sighting again, the fold answers the same item, and the entry lands then. Pending rows are
//! retried at engine start, after each check run and whenever the fix queue changes; an add whose
//! entry master already has is deleted unfiled. A registry change the landing sent as a pull
//! request keeps its row, naming the sent change, until master holds the entry: while the request
//! waits a retry sends nothing, and once it landed or was abandoned the retry reads master again
//! (and lands the change anew when it is not there). A new flake of the test while the request
//! waits files its sighting and keeps the sent change, so it sends no second request. A crash
//! between the landing answering that it sent the change and the row saving it leaves the row
//! without it: the retry sends the change again as a second pull request. Nothing is lost, and
//! whichever request lands first puts the entry at master. Nothing here changes a check's
//! result: that is decided by the outcome alone.
//!
//! Each project's registry changes land through one [`RegistryWriter`], whose proof seam
//! ([`StateProof`]) writes the change's proof row, naming the evidence record that holds the
//! outcome, before each landing. Proof rows whose change master holds are pruned after each
//! landing and at engine start.
//!
//! Nothing runs unless `task_checks.flaky_registry` is on.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;

use bongos_checks_model::decl::Severity;
use bongos_checks_model::evidence::{EvidenceRecord, StartedBy};
use bongos_checks_model::flaky::{
    self, Entry, FlakeId, FlakyOutcome, Platform, Registry, TestVerdict,
};
use bongos_project_repo::{StateHandle, StateWriter};
use gpui::{App, AsyncApp, Context};

use crate::engine::ChecksEngine;
use crate::error::ChecksError;
use crate::flaky_guard::{proof_row, prune_proofs};
use crate::flaky_repo::ProjectRegistryRepo;
use crate::flaky_seams::{FlakyQueue, FlakyQueueRegistry, Sighting};
use crate::flaky_state::{
    EarlierLabel, PendingRow, delete_pending, get_pending_in, proof_key, put_pending, put_proof,
    scan_pending,
};
use crate::flaky_writer::{Applied, RegistryChange, RegistryProof, RegistryRepo, RegistryWriter};
use crate::run::Now;
use crate::settings::TaskChecksSettings;
use bongos_pools_model::ItemState;

/// The note of a sighting of a registered test past the rate threshold.
pub const TOO_OFTEN: &str = "flaking too often to hide";
/// The pending kind of a registered test's sighting.
pub const SIGHTING: &str = "sighting";
/// The pending kind of a first-time flake: its sighting, then its entry.
pub const ADD: &str = "add";

/// One written outcome to file.
pub(crate) struct Filing<'a> {
    /// The project id; the registry writer reaches master through it.
    pub project: &'a str,
    pub state: &'a Arc<StateWriter>,
    /// The registry of the run's pin, which the outcome was classified against.
    pub registry: &'a Registry,
    /// The failed record the outcome is written on.
    pub record: &'a EvidenceRecord,
    pub outcome: &'a FlakyOutcome,
    /// The name of the workflow of the record's project run, where the engine knows it.
    pub workflow: Option<String>,
}

/// How a sighting names project run `run` in place of a task name: "run <id> of workflow
/// <name>", or the run id alone when the workflow is not known.
pub fn run_name(run: &str, workflow: Option<&str>) -> String {
    match workflow {
        Some(workflow) => format!("run {run} of workflow {workflow}"),
        None => format!("run {run}"),
    }
}

/// The run a record was started by, when a workflow run started it.
fn run_of(started_by: &StartedBy) -> Option<String> {
    match started_by {
        StartedBy::Run { run_id, .. } => Some(run_id.clone()),
        _ => None,
    }
}

/// What `outcome` owes the fix queue and the registry, by signature: a sighting for each known
/// test and each registered test past the rate threshold (not accepted while registered), an add
/// for each first-time flake. Nothing for any other verdict. A project run's record owes the same
/// as a task's: its rows keep the subject as their task and name the run (see [`run_name`]).
pub(crate) fn owed(
    registry: &Registry,
    record: &EvidenceRecord,
    outcome: &FlakyOutcome,
    workflow: Option<&str>,
) -> Vec<(String, PendingRow)> {
    let named = record
        .project_run
        .as_deref()
        .map(|run| run_name(run, workflow));
    outcome
        .tests
        .iter()
        .filter_map(|test| {
            let entry = registry.lookup(&FlakeId::new(&test.check, &test.key), Platform::default());
            let (kind, note) = match (&test.verdict, entry) {
                (TestVerdict::Known { .. } | TestVerdict::KnownNotRerun, Some(_)) => {
                    (SIGHTING, None)
                }
                // A registered test is not accepted only past the rate threshold.
                (TestVerdict::NotAccepted { .. }, Some(_)) => (SIGHTING, Some(TOO_OFTEN)),
                (TestVerdict::FirstTime { .. }, None) => (ADD, None),
                _ => return None,
            };
            let row = PendingRow {
                kind: kind.to_string(),
                check: test.check.clone(),
                key: test.key.clone(),
                group: entry.and_then(|entry| entry.group.clone()),
                task: record.task_id.clone(),
                run: run_of(&record.started_by),
                run_name: named.clone(),
                evidence: record.id.clone(),
                earlier: Vec::new(),
                earlier_labels: Default::default(),
                first_time: kind == ADD,
                note: note.map(str::to_string),
                queue: Some(registry.queue.clone()),
                error: None,
                item: None,
                sent: None,
            };
            Some((
                Registry::signature(&FlakeId::new(&test.check, &test.key), Platform::default()),
                row,
            ))
        })
        .collect()
}

/// The evidence of `earlier`, a pending row of the signature, not filed yet and not `evidence`
/// itself, oldest first: its folded evidence, then its own unless its sighting was filed.
fn unfiled(earlier: &PendingRow, evidence: &str) -> Vec<String> {
    let own = earlier
        .item
        .is_none()
        .then_some(&earlier.evidence)
        .into_iter();
    let mut ids: Vec<String> = Vec::new();
    for id in earlier.earlier.iter().chain(own) {
        if id != evidence && !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    ids
}

/// The label `row` holds for `evidence`: its own, or the one it kept when it folded it.
fn label_of(row: &PendingRow, evidence: &str) -> EarlierLabel {
    row.earlier_labels
        .get(evidence)
        .cloned()
        .unwrap_or_else(|| EarlierLabel {
            task: row.task.clone(),
            run: row.run.clone(),
            run_name: row.run_name.clone(),
        })
}

/// Keeps in `row` the label of the folded evidence `id` from `from`, which held it.
fn keep_label(row: &mut PendingRow, from: &PendingRow, id: &str) {
    row.earlier_labels
        .insert(id.to_string(), label_of(from, id));
}

/// Reads back the stored row of `signature`, whose work runs on `row`, and appends to
/// `row.earlier` the evidence another filing folded into it meanwhile: what the stored row has
/// not filed, less what `row` already owes and the work already `filed`. Every write of a running
/// row goes through it, so the work never drops evidence it does not know of.
fn absorb(
    tx: &mut bongos_project_repo::StateTx,
    signature: &str,
    row: &mut PendingRow,
    filed: &[String],
) -> anyhow::Result<()> {
    let Some(stored) = get_pending_in(tx, signature)? else {
        return Ok(());
    };
    for id in unfiled(&stored, &row.evidence) {
        if !row.earlier.contains(&id) && !filed.contains(&id) {
            keep_label(row, &stored, &id);
            row.earlier.push(id);
        }
    }
    Ok(())
}

/// The sighting of `row` resting on the record `evidence`.
fn sighting(signature: &str, row: &PendingRow, evidence: &str) -> Sighting {
    let label = label_of(row, evidence);
    Sighting {
        check: row.check.clone(),
        key: row.key.clone(),
        group: row.group.clone(),
        signature: signature.to_string(),
        task: label.run_name.unwrap_or(label.task),
        run: label.run,
        evidence: evidence.to_string(),
        first_time: row.first_time,
        note: row.note.clone(),
        platform: Platform::default(),
    }
}

/// The engine's proof seam: before each landing of a registry change it writes the change's proof
/// row, with the record ids the filing named for it, into the filing's state store.
pub(crate) struct StateProof {
    now: Now,
    /// By proof key: the state, the record ids, and how many applies owe it.
    owed: RefCell<BTreeMap<String, (Arc<StateWriter>, Vec<String>, usize)>>,
}

impl StateProof {
    pub(crate) fn new(now: Now) -> Self {
        Self {
            now,
            owed: RefCell::default(),
        }
    }

    fn key(change: &RegistryChange) -> String {
        let (signature, kind, _) = proof_row(change, Vec::new(), "");
        proof_key(&signature, kind)
    }

    /// Names the records `change` rests on, until [`Self::settle`].
    fn owe(&self, change: &RegistryChange, state: Arc<StateWriter>, record_ids: Vec<String>) {
        let mut owed = self.owed.borrow_mut();
        let entry = owed
            .entry(Self::key(change))
            .or_insert_with(|| (state.clone(), Vec::new(), 0));
        entry.0 = state;
        entry.1 = record_ids;
        entry.2 += 1;
    }

    fn settle(&self, change: &RegistryChange) {
        let key = Self::key(change);
        let mut owed = self.owed.borrow_mut();
        if let Some(entry) = owed.get_mut(&key) {
            entry.2 = entry.2.saturating_sub(1);
            if entry.2 == 0 {
                owed.remove(&key);
            }
        }
    }
}

impl RegistryProof for StateProof {
    fn put_proof(&self, change: &RegistryChange, _cx: &mut App) -> Result<(), ChecksError> {
        let (state, record_ids) = self
            .owed
            .borrow()
            .get(&Self::key(change))
            .map(|(state, ids, _)| (state.clone(), ids.clone()))
            .ok_or_else(|| ChecksError::NoEvidence {
                subject: change.subject(),
            })?;
        let (signature, kind, row) = proof_row(change, record_ids, (self.now)());
        state
            .transact(|tx| put_proof(tx, &signature, kind, &row))
            .map_err(|error| ChecksError::WritingProof {
                subject: change.subject(),
                why: format!("{error:#}"),
            })
    }
}

/// Where a row's work stopped.
enum Step {
    /// Nothing is owed any more: the row goes.
    Done,
    /// The registry change waits for the pull request it was sent as: the row stays.
    Waiting,
}

/// Files the outcomes of one engine and retries what they still owe.
pub(crate) struct Filer {
    repo: Rc<dyn RegistryRepo>,
    land_retries: u32,
    now: Now,
    /// The writer of each project and its proof seam.
    writers: RefCell<BTreeMap<String, (Rc<RegistryWriter>, Rc<StateProof>)>>,
    /// The `(project, signature)` pairs whose work runs now; a retry leaves them alone.
    in_flight: RefCell<BTreeMap<(String, String), usize>>,
    /// The projects whose pending rows are being retried.
    retrying: RefCell<BTreeSet<String>>,
}

impl Filer {
    pub(crate) fn new(repo: Rc<dyn RegistryRepo>, land_retries: u32, now: Now) -> Self {
        Self {
            repo,
            land_retries,
            now,
            writers: RefCell::default(),
            in_flight: RefCell::default(),
            retrying: RefCell::default(),
        }
    }

    fn writer_of(&self, project: &str) -> (Rc<RegistryWriter>, Rc<StateProof>) {
        self.writers
            .borrow_mut()
            .entry(project.to_string())
            .or_insert_with(|| {
                let proof = Rc::new(StateProof::new(self.now.clone()));
                let writer = RegistryWriter::new(self.repo.clone(), self.land_retries)
                    .with_proof(proof.clone());
                (Rc::new(writer), proof)
            })
            .clone()
    }

    fn enter(&self, project: &str, signature: &str) {
        *self
            .in_flight
            .borrow_mut()
            .entry((project.to_string(), signature.to_string()))
            .or_default() += 1;
    }

    fn leave(&self, project: &str, signature: &str) {
        let key = (project.to_string(), signature.to_string());
        let mut in_flight = self.in_flight.borrow_mut();
        if let Some(count) = in_flight.get_mut(&key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                in_flight.remove(&key);
            }
        }
    }

    fn is_in_flight(&self, project: &str, signature: &str) -> bool {
        self.in_flight
            .borrow()
            .contains_key(&(project.to_string(), signature.to_string()))
    }

    /// Writes the pending rows `filing` owes, before any call, and marks them in flight; the rows
    /// to hand to [`Self::work_owed`]. See [`Self::owe_in`] for how a row folds into the
    /// signature's earlier one.
    pub(crate) fn owe(&self, filing: &Filing<'_>) -> Vec<(String, PendingRow)> {
        // When the rows cannot be written, their work still runs and writes them as it ends.
        let mut rows = owed(
            filing.registry,
            filing.record,
            filing.outcome,
            filing.workflow.as_deref(),
        );
        if rows.is_empty() {
            return rows;
        }
        let written = filing.state.transact(|tx| {
            rows = self.owe_in(tx, filing, &[])?;
            Ok(())
        });
        if let Err(error) = written {
            log::error!(
                "checks: writing the flaky filings of {}: {error:#}",
                filing.record.id
            );
            // A signature whose work runs now is left to it: a second worker would race it.
            rows.retain(|(signature, _)| !self.is_in_flight(filing.project, signature));
        }
        self.enter_rows(filing.project, &rows);
        rows
    }

    /// Writes the pending rows `filing` owes in `tx` and returns them; nothing is marked in
    /// flight (once `tx` is written, [`Self::enter_rows`] does that). A row of the same signature
    /// and kind that names a sent change keeps it: a test that flakes again while its pull
    /// request waits files its new sighting, but sends no second request. A pending row of the
    /// signature whose work does not run now folds into the new one: the evidence it has not
    /// filed yet is kept, to be filed first, so sightings of one test from several records (the
    /// branches of a fan, say) all reach its item instead of the last one only.
    ///
    /// A signature whose work runs now (in flight, or in `claimed`, the rows an earlier call in
    /// the same `tx` returned) is not taken over: the new evidence folds into the stored row
    /// instead, and its work, which reads the row back before each write, files it too (see
    /// [`absorb`]). No row is returned for it, so one signature has one worker at a time.
    pub(crate) fn owe_in(
        &self,
        tx: &mut bongos_project_repo::StateTx,
        filing: &Filing<'_>,
        claimed: &[(String, PendingRow)],
    ) -> anyhow::Result<Vec<(String, PendingRow)>> {
        let mut rows = Vec::new();
        for (signature, mut row) in owed(
            filing.registry,
            filing.record,
            filing.outcome,
            filing.workflow.as_deref(),
        ) {
            let working = self.is_in_flight(filing.project, &signature)
                || claimed
                    .iter()
                    .chain(rows.iter())
                    .any(|(claimed, _)| *claimed == signature);
            let stored = get_pending_in(tx, &signature)?;
            if working {
                let mut stored = stored.unwrap_or_else(|| PendingRow {
                    earlier: Vec::new(),
                    earlier_labels: Default::default(),
                    ..row.clone()
                });
                if stored.evidence != row.evidence && !stored.earlier.contains(&row.evidence) {
                    keep_label(&mut stored, &row, &row.evidence);
                    stored.earlier.push(row.evidence.clone());
                }
                put_pending(tx, &signature, &stored)?;
                continue;
            }
            if let Some(earlier) = stored {
                if earlier.kind == row.kind {
                    row.sent = earlier.sent.clone();
                }
                row.earlier = unfiled(&earlier, &row.evidence);
                for id in row.earlier.clone() {
                    keep_label(&mut row, &earlier, &id);
                }
            }
            put_pending(tx, &signature, &row)?;
            rows.push((signature, row));
        }
        Ok(rows)
    }

    /// Marks `rows` (from [`Self::owe_in`]) in flight, so a retry leaves them alone until their
    /// work is done.
    pub(crate) fn enter_rows(&self, project: &str, rows: &[(String, PendingRow)]) {
        for (signature, _) in rows {
            self.enter(project, signature);
        }
    }

    /// Does the work of `rows`, which [`Self::owe`] gave, one at a time; each signature's result.
    pub(crate) async fn work_owed(
        &self,
        project: &str,
        state: &Arc<StateWriter>,
        rows: Vec<(String, PendingRow)>,
        queue: &dyn FlakyQueue,
        cx: &mut AsyncApp,
    ) -> Vec<(String, Result<(), String>)> {
        let mut results = Vec::with_capacity(rows.len());
        for (signature, row) in rows {
            let result = self
                .settle(project, state, &signature, row, queue, cx)
                .await;
            self.leave(project, &signature);
            results.push((signature, result));
        }
        results
    }

    /// Files `filing` (see the module docs) and waits for its work; each signature's result.
    #[cfg(test)]
    pub(crate) async fn file(
        &self,
        filing: Filing<'_>,
        queue: &dyn FlakyQueue,
        cx: &mut AsyncApp,
    ) -> Vec<(String, Result<(), String>)> {
        let rows = self.owe(&filing);
        self.work_owed(filing.project, filing.state, rows, queue, cx)
            .await
    }

    /// Retries the pending rows of `project` whose work does not run now. An add whose entry
    /// master already has is deleted unfiled, unless evidence folded into it is still owed. A retry that runs already makes this one nothing.
    pub(crate) async fn retry_pending(
        &self,
        project: &str,
        state: &Arc<StateWriter>,
        queue: &dyn FlakyQueue,
        cx: &mut AsyncApp,
    ) {
        if !self.retrying.borrow_mut().insert(project.to_string()) {
            return;
        }
        let rows = match state.read(scan_pending) {
            Ok(rows) => rows,
            Err(error) => {
                log::error!("checks: reading the pending flaky filings: {error:#}");
                Vec::new()
            }
        };
        let rows: Vec<(String, PendingRow)> = rows
            .into_iter()
            .filter(|(signature, row)| {
                (row.kind == SIGHTING || row.kind == ADD) && !self.is_in_flight(project, signature)
            })
            .collect();
        let master = if rows.iter().any(|(_, row)| row.kind == ADD) {
            self.master(project, cx).await.ok().flatten()
        } else {
            None
        };
        for (signature, row) in rows {
            if self.is_in_flight(project, &signature) {
                continue;
            }
            let present = master.as_ref().is_some_and(|master| {
                master
                    .lookup(&FlakeId::new(&row.check, &row.key), Platform::default())
                    .is_some()
            });
            // Evidence folded into it is still owed to the item: such a row is worked as usual.
            if row.kind == ADD && present && row.earlier.is_empty() {
                if let Err(error) = state.transact(|tx| delete_pending(tx, &signature)) {
                    log::warn!("checks: deleting the pending flaky filing {signature}: {error:#}");
                }
                continue;
            }
            self.enter(project, &signature);
            if let Err(error) = self
                .settle(project, state, &signature, row, queue, cx)
                .await
            {
                log::info!("checks: the flaky filing of {signature} is still pending: {error}");
            }
            self.leave(project, &signature);
        }
        self.retrying.borrow_mut().remove(project);
    }

    /// What the engine does when it takes the state of `project`: prunes the proofs master
    /// holds, then retries the pending rows.
    pub(crate) async fn start(
        &self,
        project: &str,
        state: &Arc<StateWriter>,
        queue: &dyn FlakyQueue,
        cx: &mut AsyncApp,
    ) {
        self.prune(project, state, cx).await;
        self.retry_pending(project, state, queue, cx).await;
    }

    /// Does `row`'s work; deletes its pending row when done, writes it again while its change
    /// waits for a pull request, and writes it with the error when the work failed.
    async fn settle(
        &self,
        project: &str,
        state: &Arc<StateWriter>,
        signature: &str,
        mut row: PendingRow,
        queue: &dyn FlakyQueue,
        cx: &mut AsyncApp,
    ) -> Result<(), String> {
        // The evidence this work filed, so a row read back never gives it to file again.
        let mut filed = Vec::new();
        loop {
            let result = self
                .work(project, state, signature, &mut row, &mut filed, queue, cx)
                .await;
            // Evidence folded into the row while the work ran keeps it: the work goes on.
            let mut more = false;
            let written = match &result {
                Ok(step) => {
                    row.error = None;
                    state.transact(|tx| {
                        absorb(tx, signature, &mut row, &filed)?;
                        more = !row.earlier.is_empty();
                        if more || matches!(step, Step::Waiting) {
                            put_pending(tx, signature, &row)
                        } else {
                            delete_pending(tx, signature)
                        }
                    })
                }
                Err(error) => {
                    row.error = Some(error.to_string());
                    state.transact(|tx| {
                        absorb(tx, signature, &mut row, &filed)?;
                        put_pending(tx, signature, &row)
                    })
                }
            };
            if let Err(error) = written {
                log::error!("checks: writing the pending flaky filing {signature}: {error:#}");
            }
            if !more {
                return result.map(|_| ()).map_err(|error| error.to_string());
            }
        }
    }

    async fn work(
        &self,
        project: &str,
        state: &Arc<StateWriter>,
        signature: &str,
        row: &mut PendingRow,
        filed: &mut Vec<String>,
        queue: &dyn FlakyQueue,
        cx: &mut AsyncApp,
    ) -> Result<Step, ChecksError> {
        let queue_name = row
            .queue
            .clone()
            .filter(|name| !name.is_empty())
            .ok_or(ChecksError::NoFilingQueue)?;
        // The evidence folded in from earlier sightings goes first, one sighting each, and
        // leaves the row as it is filed, so a retry after a failure files none of it twice.
        // Each write reads the row back first, so evidence folded in meanwhile is filed too.
        while let Some(evidence) = row.earlier.first().cloned() {
            queue
                .file(&queue_name, &sighting(signature, row, &evidence))
                .await?;
            row.earlier.remove(0);
            filed.push(evidence);
            let written = state.transact(|tx| {
                absorb(tx, signature, row, filed)?;
                put_pending(tx, signature, row)
            });
            if let Err(error) = written {
                log::warn!("checks: writing the pending flaky filing {signature}: {error:#}");
            }
        }
        let item = match row.item.clone() {
            Some(item) => item,
            None => {
                let item = queue
                    .file(&queue_name, &sighting(signature, row, &row.evidence))
                    .await?;
                row.item = Some(item.id.clone());
                filed.push(row.evidence.clone());
                // The sighting is filed: a retry after a failure below files it no more.
                let written = state.transact(|tx| {
                    absorb(tx, signature, row, filed)?;
                    put_pending(tx, signature, row)
                });
                if let Err(error) = written {
                    log::warn!("checks: writing the pending flaky filing {signature}: {error:#}");
                }
                item.id
            }
        };
        if let Some(sent) = row.sent.clone() {
            if cx.update(|cx| self.repo.waits_for_request(project, &sent, cx))? {
                return Ok(Step::Waiting);
            }
            // The request landed or was abandoned: master tells which.
            row.sent = None;
        }
        let Some(master) = self.master(project, cx).await? else {
            // A person took the registry away: there is no entry to make.
            return Ok(Step::Done);
        };
        let entry = master.lookup(&FlakeId::new(&row.check, &row.key), Platform::default());
        let change = if row.kind == ADD {
            if entry.is_some() {
                return Ok(Step::Done);
            }
            RegistryChange::Add(Entry {
                check: row.check.clone(),
                key: row.key.clone(),
                group: row.group.clone(),
                first_seen: Some((self.now)()),
                evidence: vec![row.evidence.clone()],
                item: Some(item),
                platform: Platform::default(),
                line: 0,
            })
        } else {
            let Some(entry) = entry else {
                // Removed since the run: the next flake is a first-time one.
                return Ok(Step::Done);
            };
            if entry.item.as_deref() == Some(item.as_str()) {
                return Ok(Step::Done);
            }
            if let Some(old) = &entry.item {
                let old = queue.item(&queue_name, old).await?;
                if !matches!(old.state, None | Some(ItemState::Closed)) {
                    return Ok(Step::Done);
                }
            }
            RegistryChange::Relink {
                check: row.check.clone(),
                key: row.key.clone(),
                item,
            }
        };
        match self
            .apply(project, state, change, vec![row.evidence.clone()], cx)
            .await?
        {
            Applied::Sent { change_id, .. } => {
                row.sent = Some(change_id);
                Ok(Step::Waiting)
            }
            Applied::Landed { .. } | Applied::Unchanged => Ok(Step::Done),
        }
    }

    /// Whether the change `change_id` of `project`, sent as a pull request, still waits for it.
    pub(crate) fn waits_for_request(
        &self,
        project: &str,
        change_id: &str,
        cx: &mut AsyncApp,
    ) -> Result<bool, ChecksError> {
        cx.update(|cx| self.repo.waits_for_request(project, change_id, cx))
    }

    /// Master's registry of `project`; `None` when it has none.
    pub(crate) async fn master(
        &self,
        project: &str,
        cx: &mut AsyncApp,
    ) -> Result<Option<Registry>, ChecksError> {
        let text = cx
            .update(|cx| self.repo.master_registry(project, cx))
            .await?;
        let Some(text) = text else {
            return Ok(None);
        };
        let (registry, findings) = flaky::parse(&text);
        if let Some(finding) = findings
            .iter()
            .find(|finding| finding.severity == Severity::Error)
        {
            return Err(ChecksError::MasterInvalid {
                line: finding.line.unwrap_or(1),
                message: finding.message.clone(),
            });
        }
        Ok(Some(registry))
    }

    /// Lands `change`, whose proof is `record_ids`, through the project's writer, then prunes the
    /// proofs master holds; what the writer did.
    pub(crate) async fn apply(
        &self,
        project: &str,
        state: &Arc<StateWriter>,
        change: RegistryChange,
        record_ids: Vec<String>,
        cx: &mut AsyncApp,
    ) -> Result<Applied, ChecksError> {
        let (writer, proof) = self.writer_of(project);
        proof.owe(&change, state.clone(), record_ids);
        let applied = cx
            .update(|cx| writer.apply(project, change.clone(), cx))
            .await;
        proof.settle(&change);
        match &applied {
            Ok(Applied::Landed { commit, .. }) => {
                log::info!("checks: {} landed as {commit}", change.subject());
            }
            Ok(Applied::Sent { reason, .. }) => {
                log::info!("checks: {}: {reason}", change.subject());
            }
            Ok(Applied::Unchanged) | Err(_) => {}
        }
        if applied.is_ok() {
            self.prune(project, state, cx).await;
        }
        applied
    }

    /// Deletes the proof rows whose change master holds.
    pub(crate) async fn prune(&self, project: &str, state: &Arc<StateWriter>, cx: &mut AsyncApp) {
        match self.master(project, cx).await {
            Ok(Some(master)) => {
                if let Err(error) = state.transact(|tx| prune_proofs(tx, &master)) {
                    log::warn!("checks: pruning the flaky proofs: {error:#}");
                }
            }
            Ok(None) => {}
            Err(error) => log::warn!("checks: pruning the flaky proofs: {error}"),
        }
    }
}

impl ChecksEngine {
    /// The engine's filer, made at its first use.
    pub(crate) fn flaky_filer(&mut self, cx: &App) -> Rc<Filer> {
        use ::settings::Settings as _;
        if let Some(filer) = &self.flaky_filer {
            return filer.clone();
        }
        let retries = TaskChecksSettings::get_global(cx).flaky_land_retries;
        let repo = Rc::new(ProjectRegistryRepo::new(
            self.source.clone(),
            self.now.clone(),
        ));
        let filer = Rc::new(Filer::new(repo, retries, self.now.clone()));
        self.flaky_filer = Some(filer.clone());
        filer
    }

    /// Files the written `outcome` of `record`, classified against `registry` in `project`: its
    /// pending rows are written now, and the work runs on its own, so the run goes on at once.
    pub(crate) fn file_flaky(
        &mut self,
        project: &str,
        state: &Arc<StateWriter>,
        registry: &Registry,
        record: &EvidenceRecord,
        outcome: &FlakyOutcome,
        cx: &mut Context<Self>,
    ) {
        let filer = self.flaky_filer(cx);
        let workflow = self.workflow_of_record(record, cx);
        let rows = filer.owe(&Filing {
            project,
            state,
            registry,
            record,
            outcome,
            workflow,
        });
        self.work_flaky(project, state, rows, cx);
    }

    /// The name of the workflow of `record`'s project run, where the engine knows it; `None` for
    /// a task's record.
    pub(crate) fn workflow_of_record(&self, record: &EvidenceRecord, cx: &App) -> Option<String> {
        let run = record.project_run.as_deref()?;
        self.runs.workflow_of(run, cx)
    }

    /// Does the work of `rows`, which the filer's [`Filer::owe`] gave (or [`Filer::owe_in`] wrote
    /// and [`Filer::enter_rows`] marked), on its own.
    pub(crate) fn work_flaky(
        &mut self,
        project: &str,
        state: &Arc<StateWriter>,
        rows: Vec<(String, PendingRow)>,
        cx: &mut Context<Self>,
    ) {
        if rows.is_empty() {
            return;
        }
        let filer = self.flaky_filer(cx);
        let queue = FlakyQueueRegistry::get(cx);
        let project = project.to_string();
        let state = state.clone();
        cx.spawn(async move |_, cx| {
            filer.work_owed(&project, &state, rows, &*queue, cx).await;
        })
        .detach();
    }

    /// Retries the pending filings of `project` on their own.
    pub(crate) fn retry_flaky(
        &mut self,
        project: &str,
        state: &Arc<StateWriter>,
        cx: &mut Context<Self>,
    ) {
        if !TaskChecksSettings::flaky(cx) {
            return;
        }
        let filer = self.flaky_filer(cx);
        let queue = FlakyQueueRegistry::get(cx);
        let project = project.to_string();
        let state = state.clone();
        cx.spawn(async move |_, cx| {
            filer.retry_pending(&project, &state, &*queue, cx).await;
        })
        .detach();
    }

    /// At engine start for `project` (its state writer taken): prunes the proofs master holds,
    /// retries the pending filings and runs the closer ([`crate::flaky_close`]), and from the
    /// first project on does both again whenever the fix queue changes.
    pub(crate) fn start_flaky(
        &mut self,
        project: &str,
        state: &Arc<StateWriter>,
        cx: &mut Context<Self>,
    ) {
        if !TaskChecksSettings::flaky(cx) {
            return;
        }
        if !self.flaky_watching {
            self.flaky_watching = true;
            let engine = cx.entity().downgrade();
            FlakyQueueRegistry::get(cx).changed(Box::new(move |cx| {
                engine
                    .update(cx, |engine, cx| {
                        engine.retry_flaky_everywhere(cx);
                        engine.close_flaky_everywhere(cx);
                    })
                    .ok();
            }));
        }
        self.close_flaky(project, state, cx);
        let filer = self.flaky_filer(cx);
        let queue = FlakyQueueRegistry::get(cx);
        let project = project.to_string();
        let state = state.clone();
        cx.spawn(async move |_, cx| {
            filer.start(&project, &state, &*queue, cx).await;
        })
        .detach();
    }

    /// Retries the pending filings of every open project this process writes.
    fn retry_flaky_everywhere(&mut self, cx: &mut Context<Self>) {
        for repo in self.source.projects(cx) {
            let Some(state) = repo.state().and_then(StateHandle::writer).cloned() else {
                continue;
            };
            self.retry_flaky(&repo.location().id, &state, cx);
        }
    }
}
