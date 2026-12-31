//! The closer of the flaky test registry: a fix queue item of a flaky test whose fix landed
//! (`Done`) is closed, and the test's registry entry removed, only after the test passed alone a
//! number of times at the head of the task's base branch, where the fix landed.
//!
//! On engine start and whenever the fix queue changes, the closer asks the registry's queue for
//! its `Done` items and takes each one whose signature matches an entry of master's registry, one
//! at a time. For each it runs the test alone `close_repeats` times (the check's flaky policy) as
//! base-kind runs of its check with `Params { items: [key], repeat_index, tree: Base, at }`, where
//! `at` is the head of the task's base branch, on the task of the test's latest sighting this
//! engine holds evidence of (a project run's sighting names no task and is skipped; with only
//! those the item gets [`NO_EVIDENCE`]). With `task_checks.flaky_project_close` on, an item whose
//! latest sighting is a project run's is watched instead (`checks.flaky.watch/<signature>`): the
//! project runs of its check after the watch began (and, for a slice, the slices of its fan that
//! hold the test) that pass the test count, each record once, on every pass and whenever a
//! project run's check finishes; at `close_repeats` of them the closing record names them and the
//! item closes as below. A watch row whose item is no longer `Done` with the attempts it began
//! with, or whose entry is gone, is dropped. The engine runs each one clean, in the second tree a
//! lane lends or else in a temporary tree, which it removes when the run ends, however it ends.
//! A repeat counts only from the record the engine just wrote (never from its output): a pass of the same check,
//! on the base tree at `at`, with those params.
//!
//! Every repeat passed: the closing record (`checks.flaky.closing/<signature>`: the repeat record
//! ids, the item and its attempts when the repeats started) is written; the item is read again
//! and the closer goes on only while it is still `Done` with those attempts (a sighting while the
//! repeats ran reopens it, and then the closer drops the closing record and stops, so a failed fix
//! is never hidden); the entry's removal lands through the registry writer, whose proof seam puts
//! the `remove` proof naming the repeat records; the item is read again the same way (reopened
//! now, it stays open); then the item closes, "flaky test passed 10 repeat runs", and the closing
//! record goes. A repeat that failed reopens the item with an attempt counted ("repeat run 4 of
//! 10 failed"), and the entry stays.
//!
//! Each step is idempotent and resumable from the closing record: a pass that finds one for a
//! `Done` item with the same attempts lands the removal (an entry already gone is unchanged) and
//! closes the item, without running the repeats again, so a failed landing or close, or a crash
//! between two writes, is finished by the next pass. A removal sent as a pull request keeps the
//! closing record, naming it, until master holds it. Two engines closing one item: the second
//! finds the entry gone (and no closing record of its own) and does nothing, or finds the item no
//! longer `Done` at its re-read and stops.
//!
//! A task that is gone, or no longer has the check, leaves the item `Done` with the note
//! [`CANNOT_VERIFY`], written on the item in the queue; a person removes the entry. An engine that
//! holds no evidence of a sighting of the test leaves the item `Done` with the note [`NO_EVIDENCE`]
//! and does not mark, reopen or close it; a person removes the entry. A task whose run is live is
//! busy: its closing is tried again when that run ends. A repeat with no verdict, or a call that
//! failed, stops the closing of that item; the next pass tries again.
//!
//! One closer serves the engine of the writer process, and one pass runs per project at a time: a
//! pass asked for while one runs makes that one go over the items once more.
//!
//! Nothing runs unless `task_checks.flaky_registry` is on.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;

use bongos_checks_model::decl::FlakyPolicy;
use bongos_checks_model::evidence::{EvidenceRecord, Params, StartedBy, TreeKind};
use bongos_checks_model::flaky::{self, Entry, RerunResult, TestVerdict};
use bongos_project_repo::{StateHandle, StateWriter};
use gpui::{App, AsyncApp, Context, Task, WeakEntity};

use crate::engine::{ChecksEngine, Refusal, RunChecksRequest, base_text, tip_trees_of};
use crate::evidence_store::{scan_records, task_prefix};
use crate::flaky_file::Filer;
use crate::flaky_seams::{FlakyItemState, FlakyQueue, FlakyQueueRegistry, ItemRef};
use crate::flaky_state::{
    ClosingRow, ClosingSource, SliceOf, WatchRow, delete_closing, delete_watch, get_closing,
    get_watch, put_closing, put_watch, scan_watch, scan_watch_in,
};
use crate::flaky_writer::{Applied, RegistryChange};
use crate::subject::run_of_subject;
use crate::task_git::TaskGit;
use crate::trees::TaskTreesRegistry;

/// The note of an item whose test cannot be run any more.
pub const CANNOT_VERIFY: &str =
    "cannot verify: the check of this test is gone; a person removes the entry";

/// The note of an item whose test this engine holds no evidence of a sighting of.
pub const NO_EVIDENCE: &str =
    "no sighting evidence held by this engine; a person removes the entry";

/// Why an item closes after `repeats` passing repeat runs.
pub fn passed(repeats: usize) -> String {
    format!("flaky test passed {repeats} repeat runs")
}

/// Why an item closes after `repeats` passing project runs.
pub fn passed_in_project_runs(repeats: usize) -> String {
    format!("flaky test passed {repeats} repeat runs in project runs")
}

/// The note of an item whose test is watched through `repeats` passing project runs of `check`.
pub fn waiting_for_project_runs(repeats: u32, check: &str, key: &str) -> String {
    format!("waiting for {repeats} passing project runs of {check} ({key})")
}

/// Why an item reopens when repeat run `run` of `repeats` failed.
pub fn repeat_failed(run: u32, repeats: u32) -> String {
    format!("repeat run {run} of {repeats} failed")
}

/// Where and how often a test runs before its item closes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    /// The head of the task's base branch, as a base-kind run's `at` names it.
    pub at: String,
    /// The check's `close_repeats`.
    pub repeats: u32,
}

/// Why a repeat run, or finding its target, did not happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RepeatError {
    /// A run of the task is live.
    Busy,
    /// The task is gone or has no such check.
    Gone,
    /// Anything else; the next pass tries again.
    Failed(String),
}

/// The repeat runs of a test, through the engine.
pub(crate) trait Repeats: 'static {
    /// The target of the repeats of `check` of `task_id`.
    fn target(&self, task_id: &str, check: &str, cx: &mut App)
    -> Task<Result<Target, RepeatError>>;
    /// Runs `check` of `task_id` once, clean, with `params`; the record it wrote, or `None`.
    fn run(
        &self,
        task_id: &str,
        check: &str,
        params: Params,
        cx: &mut App,
    ) -> Task<Result<Option<EvidenceRecord>, RepeatError>>;
    /// The `close_repeats` of `check` of `project`'s master, or the policy's default.
    fn close_repeats(&self, project: &str, check: &str, cx: &mut App) -> u32;
}

/// How the closing of one item ended in a pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Closing {
    /// The entry is removed and the item closed.
    Closed,
    /// A repeat failed: the item reopened with an attempt counted, and the entry stays.
    Reopened(String),
    /// A re-read found the item no longer `Done` with the attempts of the repeats (reopened by a
    /// sighting, or closed by another engine): nothing more was done.
    Changed,
    /// The test cannot be run any more: the item stays `Done` with [`CANNOT_VERIFY`].
    CannotVerify,
    /// This engine holds no evidence of a sighting of the test, so it has no task to run the
    /// repeats on: the item stays `Done` with [`NO_EVIDENCE`], not marked, reopened or closed.
    NoEvidence,
    /// A run of the task is live: tried again when it ends.
    Busy,
    /// The removal waits for the pull request it was sent as.
    Waiting,
    /// The test is watched through project runs: this many passed so far.
    Watching(usize),
    /// A call failed or a repeat had no verdict; the next pass tries again.
    Failed(String),
}

/// Closes the fix items of flaky tests after repeat runs (see the module docs).
pub(crate) struct Closer {
    filer: Rc<Filer>,
    repeats: Rc<dyn Repeats>,
    /// The projects a pass runs for now.
    running: RefCell<BTreeSet<String>>,
    /// The projects whose running pass goes over the items once more.
    again: RefCell<BTreeSet<String>>,
    /// The projects whose closing waits for the run of a task to end, by task id.
    busy: RefCell<BTreeMap<String, BTreeSet<String>>>,
    /// The note of each item left `Done` that a person must look at, by item id.
    notes: RefCell<BTreeMap<String, String>>,
}

impl Closer {
    /// A closer landing through `filer`'s writers (so one writer per project serves filing and
    /// closing) and running the repeats through `repeats`.
    pub(crate) fn new(filer: Rc<Filer>, repeats: Rc<dyn Repeats>) -> Self {
        Self {
            filer,
            repeats,
            running: RefCell::default(),
            again: RefCell::default(),
            busy: RefCell::default(),
            notes: RefCell::default(),
        }
    }

    /// The note left on `item`, if any.
    #[cfg(test)]
    pub(crate) fn note(&self, item: &str) -> Option<String> {
        self.notes.borrow().get(item).cloned()
    }

    /// The projects whose closing waited for the run of `task_id`, which ended; forgotten here.
    pub(crate) fn run_ended(&self, task_id: &str) -> BTreeSet<String> {
        self.busy.borrow_mut().remove(task_id).unwrap_or_default()
    }

    /// Goes over the `Done` items of `project`'s registry queue; how each one's closing ended.
    /// A pass asked for while one runs for the project returns at once, and the running one goes
    /// over the items again.
    pub(crate) async fn pass(
        &self,
        project: &str,
        state: &Arc<StateWriter>,
        queue: &dyn FlakyQueue,
        cx: &mut AsyncApp,
    ) -> Vec<(String, Closing)> {
        if !self.running.borrow_mut().insert(project.to_string()) {
            self.again.borrow_mut().insert(project.to_string());
            return Vec::new();
        }
        let mut ended = Vec::new();
        loop {
            self.again.borrow_mut().remove(project);
            ended.extend(self.pass_once(project, state, queue, cx).await);
            if !self.again.borrow_mut().remove(project) {
                break;
            }
        }
        self.running.borrow_mut().remove(project);
        ended
    }

    async fn pass_once(
        &self,
        project: &str,
        state: &Arc<StateWriter>,
        queue: &dyn FlakyQueue,
        cx: &mut AsyncApp,
    ) -> Vec<(String, Closing)> {
        let master = match self.filer.master(project, cx).await {
            Ok(Some(master)) => master,
            Ok(None) => return Vec::new(),
            Err(error) => {
                log::warn!("checks: closing flaky items: {error}");
                return Vec::new();
            }
        };
        let items = match queue.done_items(&master.queue).await {
            Ok(items) => items,
            Err(error) => {
                log::warn!("checks: closing flaky items: {error}");
                return Vec::new();
            }
        };
        let mut ended = Vec::new();
        // The signatures of the `Done` items with an entry: only their watch rows stay.
        let mut watched = BTreeSet::new();
        for (item, signature) in items {
            if item.state != FlakyItemState::Done {
                continue;
            }
            let entry = master
                .tests
                .iter()
                .find(|entry| flaky::signature(&entry.check, &entry.key) == signature);
            if entry.is_some() {
                watched.insert(signature.clone());
            }
            let closing = match state.read(|read| get_closing(read, &signature)) {
                Ok(closing) => closing,
                Err(error) => {
                    ended.push((item.id.clone(), Closing::Failed(format!("{error:#}"))));
                    continue;
                }
            };
            let closing = match closing {
                Some(row)
                    if row.attempts == item.attempts
                        && row.item.as_deref().is_none_or(|id| id == item.id) =>
                {
                    Some(row)
                }
                Some(_) => {
                    // From repeats of an earlier round of the item: they speak for nothing now.
                    self.drop_closing(state, &signature);
                    None
                }
                None => None,
            };
            let closed = match (entry, closing) {
                // Not an entry's item, or one another engine already took out of the registry.
                (None, None) => continue,
                // A crash or a failed close after the landing: only the close is left.
                (None, Some(row)) => {
                    self.close_item(state, &signature, &master.queue, &item, &row, queue)
                        .await
                }
                // A crash or a failed landing after the closing record: the repeats passed.
                (Some(entry), Some(row)) => {
                    self.finish(
                        project,
                        state,
                        &signature,
                        &master.queue,
                        &item,
                        entry,
                        row,
                        queue,
                        cx,
                    )
                    .await
                }
                (Some(entry), None) => {
                    self.repeat(
                        project,
                        state,
                        &signature,
                        &master.queue,
                        &item,
                        entry,
                        queue,
                        cx,
                    )
                    .await
                }
            };
            match &closed {
                Closing::CannotVerify => {
                    self.write_note(&master.queue, &item.id, CANNOT_VERIFY, queue)
                        .await;
                }
                Closing::NoEvidence => {
                    self.write_note(&master.queue, &item.id, NO_EVIDENCE, queue)
                        .await;
                }
                Closing::Failed(error) => {
                    log::info!("checks: closing {} is retried later: {error}", item.id);
                }
                _ => {}
            }
            ended.push((item.id.clone(), closed));
        }
        if cx.update(|cx| flaky_project_close_on(cx)) {
            drop_unwatched(state, &watched);
        }
        ended
    }

    /// Writes `note` on item `id` once: a note already written is not written again, and one
    /// that failed to write is written by the next pass.
    async fn write_note(&self, queue_name: &str, id: &str, note: &str, queue: &dyn FlakyQueue) {
        if self.notes.borrow().get(id).is_some_and(|held| held == note) {
            return;
        }
        match queue.note(queue_name, id, note).await {
            Ok(_) => {
                self.notes
                    .borrow_mut()
                    .insert(id.to_string(), note.to_string());
                log::warn!("checks: {id}: {note}");
            }
            // Not remembered: the next pass writes it again.
            Err(error) => log::info!(
                "checks: writing the note of {} is retried later: {error}",
                id
            ),
        }
    }

    /// Runs the repeats of `entry`'s test for `item`, then lands and closes when every one passed.
    #[allow(clippy::too_many_arguments)]
    async fn repeat(
        &self,
        project: &str,
        state: &Arc<StateWriter>,
        signature: &str,
        queue_name: &str,
        item: &ItemRef,
        entry: &Entry,
        queue: &dyn FlakyQueue,
        cx: &mut AsyncApp,
    ) -> Closing {
        let project_runs = cx.update(|cx| flaky_project_close_on(cx));
        let task = match latest_sighting(state, entry, project_runs) {
            Some(Sighting::Task(task)) => task,
            Some(Sighting::ProjectRun { check, slice }) => {
                return self
                    .watch(
                        project, state, signature, queue_name, item, entry, check, slice, queue, cx,
                    )
                    .await;
            }
            None => return Closing::NoEvidence,
        };
        let target = cx
            .update(|cx| self.repeats.target(&task, &entry.check, cx))
            .await;
        let target = match target {
            Ok(target) => target,
            Err(error) => return self.not_run(project, &task, error),
        };
        self.notes.borrow_mut().remove(&item.id);
        let repeats = target.repeats.max(1);
        let mut record_ids = Vec::new();
        for run in 1..=repeats {
            let params = Params {
                items: vec![entry.key.clone()],
                repeat_index: Some(run),
                tree: Some(TreeKind::Base),
                at: Some(target.at.clone()),
                flaky_rerun: false,
            };
            let ran = cx
                .update(|cx| self.repeats.run(&task, &entry.check, params.clone(), cx))
                .await;
            let record = match ran {
                Ok(Some(record)) => record,
                Ok(None) => {
                    return Closing::Failed(format!(
                        "repeat run {run} of {repeats} wrote no record"
                    ));
                }
                Err(error) => return self.not_run(project, &task, error),
            };
            let counts = record.check == entry.check
                && record.tree == TreeKind::Base
                && record.variant.params.as_ref() == Some(&params)
                && record.base.as_deref() == Some(target.at.as_str());
            let result = if counts {
                RerunResult::of(&record, &entry.key)
            } else {
                RerunResult::Inconclusive
            };
            match result {
                RerunResult::Pass => record_ids.push(record.id),
                RerunResult::Fail => {
                    let why = repeat_failed(run, repeats);
                    return match queue.reopen_counted(queue_name, &item.id, &why).await {
                        Ok(_) => Closing::Reopened(why),
                        Err(error) => Closing::Failed(format!("reopening {}: {error}", item.id)),
                    };
                }
                RerunResult::Inconclusive => {
                    return Closing::Failed(format!(
                        "repeat run {run} of {repeats} had no verdict for {}",
                        entry.key
                    ));
                }
            }
        }
        let row = ClosingRow {
            record_ids,
            attempts: item.attempts,
            item: Some(item.id.clone()),
            sent: None,
            source: ClosingSource::Tasks,
        };
        if let Err(error) = state.transact(|tx| put_closing(tx, signature, &row)) {
            return Closing::Failed(format!("writing the closing record: {error:#}"));
        }
        self.finish(
            project, state, signature, queue_name, item, entry, row, queue, cx,
        )
        .await
    }

    /// Closes `item` through the project runs of `check` that pass `entry`'s test after its
    /// latest sighting, which was a project run's: the first pass writes the watch row (counting
    /// nothing before it), every pass adds the passes not counted yet, a watched run that fails
    /// the test restarts the count after it, and at `close_repeats` passes the closing record is
    /// written and the item closes as after repeat runs.
    #[allow(clippy::too_many_arguments)]
    async fn watch(
        &self,
        project: &str,
        state: &Arc<StateWriter>,
        signature: &str,
        queue_name: &str,
        item: &ItemRef,
        entry: &Entry,
        check: String,
        slice: Option<SliceOf>,
        queue: &dyn FlakyQueue,
        cx: &mut AsyncApp,
    ) -> Closing {
        let repeats = cx
            .update(|cx| self.repeats.close_repeats(project, &entry.check, cx))
            .max(1);
        let records = match state.read(|read| scan_records(read, "")) {
            Ok(records) => records,
            Err(error) => return Closing::Failed(format!("reading the records: {error:#}")),
        };
        let held = match state.read(|read| get_watch(read, signature)) {
            Ok(held) => held,
            Err(error) => return Closing::Failed(format!("reading the watch row: {error:#}")),
        };
        let mut row = match held {
            Some(row) if row.item == item.id && row.attempts == item.attempts => row,
            // None yet, or one of an earlier round of the item: it starts now, after the newest
            // record, so nothing before counts.
            _ => {
                let row = WatchRow {
                    item: item.id.clone(),
                    attempts: item.attempts,
                    check,
                    slice,
                    since: records
                        .iter()
                        .map(|record| record.id.clone())
                        .max()
                        .unwrap_or_default(),
                    passes: Vec::new(),
                };
                if let Err(error) = state.transact(|tx| put_watch(tx, signature, &row)) {
                    return Closing::Failed(format!("writing the watch row: {error:#}"));
                }
                row
            }
        };
        let note = waiting_for_project_runs(repeats, &row.check, &entry.key);
        self.write_note(queue_name, &item.id, &note, queue).await;
        // A watched run that failed the key restarts the count after it: the passes before it
        // say nothing about the fix.
        let failed = records
            .iter()
            .filter(|record| {
                flaky::watch_result(&row, record, &entry.key) == Some(RerunResult::Fail)
            })
            .map(|record| record.id.clone())
            .max();
        let reset = failed.is_some();
        if let Some(failed) = failed {
            row.passes.retain(|id| id.as_str() > failed.as_str());
            row.since = failed;
        }
        let mut passes: Vec<&EvidenceRecord> = records
            .iter()
            .filter(|record| {
                !row.passes.contains(&record.id) && flaky::watch_pass(&row, record, &entry.key)
            })
            .collect();
        passes.sort_by(|a, b| a.id.cmp(&b.id));
        if reset || !passes.is_empty() {
            row.passes
                .extend(passes.into_iter().map(|record| record.id.clone()));
            if let Err(error) = state.transact(|tx| put_watch(tx, signature, &row)) {
                return Closing::Failed(format!("writing the watch row: {error:#}"));
            }
        }
        if row.passes.len() < repeats as usize {
            return Closing::Watching(row.passes.len());
        }
        let closing = ClosingRow {
            record_ids: row.passes[..repeats as usize].to_vec(),
            attempts: item.attempts,
            item: Some(item.id.clone()),
            sent: None,
            source: ClosingSource::ProjectRuns,
        };
        let written = state.transact(|tx| {
            put_closing(tx, signature, &closing)?;
            delete_watch(tx, signature)
        });
        if let Err(error) = written {
            return Closing::Failed(format!("writing the closing record: {error:#}"));
        }
        self.notes.borrow_mut().remove(&item.id);
        self.finish(
            project, state, signature, queue_name, item, entry, closing, queue, cx,
        )
        .await
    }

    /// What a repeat that did not run means: a busy task waits for its run to end.
    fn not_run(&self, project: &str, task: &str, error: RepeatError) -> Closing {
        match error {
            RepeatError::Busy => {
                self.busy
                    .borrow_mut()
                    .entry(task.to_string())
                    .or_default()
                    .insert(project.to_string());
                Closing::Busy
            }
            RepeatError::Gone => Closing::CannotVerify,
            RepeatError::Failed(error) => Closing::Failed(error),
        }
    }

    /// From the closing record `row`: re-reads the item, lands the entry's removal, then closes.
    #[allow(clippy::too_many_arguments)]
    async fn finish(
        &self,
        project: &str,
        state: &Arc<StateWriter>,
        signature: &str,
        queue_name: &str,
        item: &ItemRef,
        entry: &Entry,
        mut row: ClosingRow,
        queue: &dyn FlakyQueue,
        cx: &mut AsyncApp,
    ) -> Closing {
        if let Some(sent) = row.sent.clone() {
            match self.filer.waits_for_request(project, &sent, cx) {
                Ok(true) => return Closing::Waiting,
                Ok(false) => {}
                Err(error) => return Closing::Failed(error.to_string()),
            }
            // The request landed or was abandoned: master tells which.
            row.sent = None;
            if let Err(error) = state.transact(|tx| put_closing(tx, signature, &row)) {
                return Closing::Failed(format!("writing the closing record: {error:#}"));
            }
        }
        if let Some(changed) = self
            .reread(state, signature, queue_name, item, &row, queue)
            .await
        {
            return changed;
        }
        let change = RegistryChange::Remove {
            check: entry.check.clone(),
            key: entry.key.clone(),
        };
        match self
            .filer
            .apply(project, state, change, row.record_ids.clone(), cx)
            .await
        {
            Ok(Applied::Landed { .. } | Applied::Unchanged) => {}
            Ok(Applied::Sent { change_id, .. }) => {
                row.sent = Some(change_id);
                if let Err(error) = state.transact(|tx| put_closing(tx, signature, &row)) {
                    log::warn!(
                        "checks: writing the closing record of {}: {error:#}",
                        item.id
                    );
                }
                return Closing::Waiting;
            }
            Err(error) => return Closing::Failed(format!("removing the entry: {error}")),
        }
        self.close_item(state, signature, queue_name, item, &row, queue)
            .await
    }

    /// Re-reads the item and closes it when it is still `Done` with the attempts of `row`.
    async fn close_item(
        &self,
        state: &Arc<StateWriter>,
        signature: &str,
        queue_name: &str,
        item: &ItemRef,
        row: &ClosingRow,
        queue: &dyn FlakyQueue,
    ) -> Closing {
        if let Some(changed) = self
            .reread(state, signature, queue_name, item, row, queue)
            .await
        {
            return changed;
        }
        let why = match row.source {
            ClosingSource::Tasks => passed(row.record_ids.len()),
            ClosingSource::ProjectRuns => passed_in_project_runs(row.record_ids.len()),
        };
        if let Err(error) = queue.close(queue_name, &item.id, &why).await {
            return Closing::Failed(format!("closing {}: {error}", item.id));
        }
        self.drop_closing(state, signature);
        Closing::Closed
    }

    /// `None` while the item is still `Done` with the attempts the repeats started with; else
    /// drops the closing record and says so. A failed read is a failure, never a go-ahead.
    async fn reread(
        &self,
        state: &Arc<StateWriter>,
        signature: &str,
        queue_name: &str,
        item: &ItemRef,
        row: &ClosingRow,
        queue: &dyn FlakyQueue,
    ) -> Option<Closing> {
        match queue.item(queue_name, &item.id).await {
            Ok(now) if now.state == FlakyItemState::Done && now.attempts == row.attempts => None,
            Ok(_) => {
                self.drop_closing(state, signature);
                Some(Closing::Changed)
            }
            Err(error) => Some(Closing::Failed(format!("reading {}: {error}", item.id))),
        }
    }

    /// Drops the closing record of `signature`, and its watch row: the item they close changed.
    fn drop_closing(&self, state: &Arc<StateWriter>, signature: &str) {
        let dropped = state.transact(|tx| {
            delete_closing(tx, signature)?;
            delete_watch(tx, signature)
        });
        if let Err(error) = dropped {
            log::warn!("checks: deleting the closing record {signature}: {error:#}");
        }
    }
}

/// Deletes the watch rows of every signature not in `watched`: their items closed, reopened or
/// left the queue, or their entries were removed.
fn drop_unwatched(state: &Arc<StateWriter>, watched: &BTreeSet<String>) {
    let dropped = state.transact(|tx| {
        for (signature, _) in scan_watch_in(tx)? {
            if !watched.contains(&signature) {
                delete_watch(tx, &signature)?;
            }
        }
        Ok(())
    });
    if let Err(error) = dropped {
        log::warn!("checks: deleting finished watch rows: {error:#}");
    }
}

/// Where the latest sighting of a test was seen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sighting {
    /// A task's record, by task id.
    Task(String),
    /// A project run's record: its check and, for a run of one slice of a fan, the slice.
    ProjectRun {
        check: String,
        slice: Option<SliceOf>,
    },
}

/// The latest sighting of `entry`'s test this state holds evidence of: the newest record whose
/// flaky outcome names the test as a flake. A project run's record counts only when
/// `project_runs` (the setting `flaky_project_close`) is on; otherwise it is skipped, its subject
/// having no task or base branch to run the repeats on. `None` when there is none.
pub fn latest_sighting(state: &StateWriter, entry: &Entry, project_runs: bool) -> Option<Sighting> {
    let records = match state.read(|read| scan_records(read, "")) {
        Ok(records) => records,
        Err(error) => {
            log::warn!("checks: reading the sightings of {}: {error:#}", entry.key);
            return None;
        }
    };
    let record = records
        .into_iter()
        .filter(|record| {
            (project_runs || record.project_run.is_none())
                && record.flaky.as_ref().is_some_and(|outcome| {
                    outcome.tests.iter().any(|test| {
                        test.check == entry.check
                            && test.key == entry.key
                            && matches!(
                                test.verdict,
                                TestVerdict::Known { .. }
                                    | TestVerdict::KnownNotRerun
                                    | TestVerdict::FirstTime { .. }
                                    | TestVerdict::NotAccepted { .. }
                            )
                    })
                })
        })
        .max_by(|a, b| a.id.cmp(&b.id))?;
    if record.project_run.is_none() {
        return Some(Sighting::Task(record.task_id));
    }
    let slice = match &record.started_by {
        StartedBy::Run { node_key, .. } => {
            let (fan, sliced) = flaky::bare_node_key(node_key);
            sliced.then(|| SliceOf {
                fan,
                key: entry.key.clone(),
            })
        }
        _ => None,
    };
    Some(Sighting::ProjectRun {
        check: record.check,
        slice,
    })
}

/// The repeats of the engine: base-kind runs of a task's check, started as a person's run.
struct EngineRepeats(WeakEntity<ChecksEngine>);

impl Repeats for EngineRepeats {
    fn target(
        &self,
        task_id: &str,
        check: &str,
        cx: &mut App,
    ) -> Task<Result<Target, RepeatError>> {
        let Some(engine) = self.0.upgrade() else {
            return Task::ready(Err(RepeatError::Failed(
                "the checks engine stopped".to_string(),
            )));
        };
        let engine = engine.read(cx);
        let Some(task) = engine.task(task_id, cx) else {
            return Task::ready(Err(RepeatError::Gone));
        };
        let Some(row) = task
            .set
            .judged()
            .iter()
            .find(|row| row.decl.name == check)
            .cloned()
        else {
            return Task::ready(Err(RepeatError::Gone));
        };
        if engine.is_running(task_id) {
            return Task::ready(Err(RepeatError::Busy));
        }
        let Some(branch) = task.base_branch.clone() else {
            return Task::ready(Err(RepeatError::Failed(format!(
                "{} has no base branch",
                task.name
            ))));
        };
        if branch.is_empty() || branch.starts_with('-') || branch.contains('\0') {
            return Task::ready(Err(RepeatError::Failed(format!(
                "the base branch {branch:?} is not valid"
            ))));
        }
        let Some(tree) = engine.task_tree(&task, cx) else {
            return Task::ready(Err(RepeatError::Failed(format!(
                "{} has no working tree",
                task.name
            ))));
        };
        let trees = TaskTreesRegistry::get(cx);
        let tips = match tip_trees_of(&task, &tree.path, trees.as_ref(), &row.decl) {
            Ok(tips) => tips,
            Err(reason) => return Task::ready(Err(RepeatError::Failed(reason.text()))),
        };
        let repeats = FlakyPolicy::resolve(row.decl.flaky.as_ref()).close_repeats;
        // `rev-parse` reads only refs and objects, so a nested repository is fine.
        let git = TaskGit::of_task(&task).allowing_nested_repositories();
        cx.spawn(async move |_| {
            let target = format!("{branch}^{{commit}}");
            let mut commits = Vec::with_capacity(tips.len());
            for tip in &tips {
                let commit = git
                    .run(
                        &tip.path,
                        &[
                            "rev-parse",
                            "--verify",
                            "--quiet",
                            "--end-of-options",
                            &target,
                        ],
                    )
                    .await
                    .map_err(|error| {
                        RepeatError::Failed(format!("reading the head of {branch}: {error}"))
                    })?;
                commits.push(commit);
            }
            Ok(Target {
                at: base_text(&tips, &commits),
                repeats,
            })
        })
    }

    fn run(
        &self,
        task_id: &str,
        check: &str,
        params: Params,
        cx: &mut App,
    ) -> Task<Result<Option<EvidenceRecord>, RepeatError>> {
        let Some(engine) = self.0.upgrade() else {
            return Task::ready(Err(RepeatError::Failed(
                "the checks engine stopped".to_string(),
            )));
        };
        let request = RunChecksRequest {
            task_id: task_id.to_string(),
            checks: Some(vec![check.to_string()]),
            clean: true,
            started_by: StartedBy::Person,
            node: None,
            params: Some(params),
        };
        let started = engine.update(cx, |engine, cx| engine.start(request, cx));
        let report = match started {
            Ok(report) => report,
            Err(Refusal::Running { .. }) => return Task::ready(Err(RepeatError::Busy)),
            Err(Refusal::NoChecks { .. } | Refusal::UnknownCheck { .. }) => {
                return Task::ready(Err(RepeatError::Gone));
            }
            Err(refusal) => return Task::ready(Err(RepeatError::Failed(refusal.to_string()))),
        };
        let writer = engine
            .read(cx)
            .task(task_id, cx)
            .and_then(|task| task.writer());
        let task_id = task_id.to_string();
        cx.spawn(async move |_| {
            let report = report.await;
            let Some(id) = report
                .results()
                .first()
                .and_then(|result| result.record_id.clone())
            else {
                return Ok(None);
            };
            let writer = writer.ok_or_else(|| {
                RepeatError::Failed("the task's project has no state store".to_string())
            })?;
            let records = writer
                .read(|read| scan_records(read, &task_prefix(&task_id)))
                .map_err(|error| RepeatError::Failed(format!("{error:#}")))?;
            Ok(records.into_iter().find(|record| record.id == id))
        })
    }

    fn close_repeats(&self, project: &str, check: &str, cx: &mut App) -> u32 {
        let flaky = self.0.upgrade().and_then(|engine| {
            let repo = engine.read(cx).source.project(project, cx)?;
            let sets = crate::definitions::named_sets(&crate::pin::master_definitions(&repo));
            let names: Vec<String> = sets.names().map(str::to_string).collect();
            names.iter().find_map(|name| {
                bongos_checks_model::effective::run_set(&sets, name)?
                    .rows
                    .into_iter()
                    .find(|row| row.decl.name == check)
                    .map(|row| row.decl.flaky)
            })
        });
        FlakyPolicy::resolve(flaky.flatten().as_ref()).close_repeats
    }
}

/// Whether `task_checks.flaky_registry` is on.
fn flaky_on(cx: &App) -> bool {
    use ::settings::Settings as _;
    crate::settings::TaskChecksSettings::try_get(cx).is_some_and(|settings| settings.flaky_registry)
}

/// Whether `task_checks.flaky_project_close` is on.
fn flaky_project_close_on(cx: &App) -> bool {
    use ::settings::Settings as _;
    crate::settings::TaskChecksSettings::try_get(cx)
        .is_some_and(|settings| settings.flaky_project_close)
}

impl ChecksEngine {
    /// The engine's closer, made at its first use.
    fn flaky_closer(&mut self, cx: &mut Context<Self>) -> Rc<Closer> {
        if let Some(closer) = &self.flaky_closer {
            return closer.clone();
        }
        let filer = self.flaky_filer(cx);
        let repeats = Rc::new(EngineRepeats(cx.entity().downgrade()));
        let closer = Rc::new(Closer::new(filer, repeats));
        self.flaky_closer = Some(closer.clone());
        closer
    }

    /// Runs the closer over the `Done` items of `project` on its own.
    pub(crate) fn close_flaky(
        &mut self,
        project: &str,
        state: &Arc<StateWriter>,
        cx: &mut Context<Self>,
    ) {
        if !flaky_on(cx) {
            return;
        }
        let closer = self.flaky_closer(cx);
        let queue = FlakyQueueRegistry::get(cx);
        let project = project.to_string();
        let state = state.clone();
        cx.spawn(async move |_, cx| {
            closer.pass(&project, &state, &*queue, cx).await;
        })
        .detach();
    }

    /// Runs the closer over every open project this process writes.
    pub(crate) fn close_flaky_everywhere(&mut self, cx: &mut Context<Self>) {
        for repo in self.source.projects(cx) {
            let Some(state) = repo.state().and_then(StateHandle::writer).cloned() else {
                continue;
            };
            self.close_flaky(&repo.location().id, &state, cx);
        }
    }

    /// After a check of the subject `task_id` finished, writing to `writer`: when it is a project
    /// run's and its project's state holds a watch row, the closer counts the run's passes.
    pub(crate) fn flaky_count_project_run(
        &mut self,
        task_id: &str,
        writer: Option<Arc<StateWriter>>,
        cx: &mut Context<Self>,
    ) {
        if run_of_subject(task_id).is_none() || !flaky_on(cx) || !flaky_project_close_on(cx) {
            return;
        }
        let Some(writer) = writer else {
            return;
        };
        if !writer
            .read(scan_watch)
            .is_ok_and(|watches| !watches.is_empty())
        {
            return;
        }
        for repo in self.source.projects(cx) {
            let Some(state) = repo.state().and_then(StateHandle::writer).cloned() else {
                continue;
            };
            if Arc::ptr_eq(&state, &writer) {
                self.close_flaky(&repo.location().id, &state, cx);
                return;
            }
        }
    }

    /// After the run of `task_id` ended: the closings that found it busy are tried again.
    pub(crate) fn flaky_close_after_run(&mut self, task_id: &str, cx: &mut Context<Self>) {
        let Some(closer) = self.flaky_closer.clone() else {
            return;
        };
        for project in closer.run_ended(task_id) {
            let Some(state) = self
                .source
                .project(&project, cx)
                .and_then(|repo| repo.state().and_then(StateHandle::writer).cloned())
            else {
                continue;
            };
            self.close_flaky(&project, &state, cx);
        }
    }
}
