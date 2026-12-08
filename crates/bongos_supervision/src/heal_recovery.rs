//! Cancelled runs and crash recovery.
//!
//! - The healed run cancelled (a lane's `lanes: adopt` of its task, or a person's
//!   `workflow: cancel`): a cancelled run cannot be retried, so its heal ends "run cancelled
//!   (adopt or person)". The heal run is cancelled if it still runs, the workflow's queue is
//!   released, the wall-time timer stops (the heal's row goes), the alerts it muted are shown again
//!   and its notes are filed. Its change, by where the heal was: an `Open` change is abandoned
//!   and its `changes/<change id>` row deleted; a `Requested` change keeps landing, and when it
//!   lands its commit goes on the heal's log row and in its notes entry ("landed after the run was
//!   cancelled: <commit>"); a landed fix stays landed. Nothing is rerun, so the engine's rerun and
//!   the lanes' job commit are never touched for a run that is not failed.
//! - A row `cancelled/<heal id>` records what is left to do for a cancelled heal: an abandon the
//!   writer may not have finished, or a landing to watch. It goes once that is done.
//! - At `started`: every heal in progress is reloaded and continues, or is finished from its log
//!   row or its heal run's state; an unfinished abandon of a cancelled heal is finished; the
//!   healer's open working copies whose heal is not active are abandoned only when clean with no
//!   commits beyond their base, any other is kept and listed as "kept: working copy of a crashed
//!   heal". Nothing with unsaved work is removed.

use bongos_project_repo::{LANDING_ABANDONED, LandingEvent};
use bongos_supervision_model::heal::{
    ActiveHeal, HealLogRow, KEPT_PREFIX, KeptCopy, LOG_PREFIX, kept_key, queue_key,
};
use bongos_supervision_model::notes::{Notes, Stored};
use bongos_workflow::{RunStatus, WorkflowEvent};
use serde::{Deserialize, Serialize};

use crate::heal_coordinator::{Coordinator, State};
use crate::heal_landing::{ChangeNow, HealEnd};
use crate::heal_rows::{HealChangeRow, change_key};
use crate::heal_store::{HEAL_NAMESPACE, HealOp, json_of};

/// The outcome of a heal whose healed run was cancelled.
pub const RUN_CANCELLED: &str = "run cancelled (adopt or person)";
/// Why a healer working copy found at a restart is kept.
pub const CRASHED_COPY: &str = "kept: working copy of a crashed heal";
/// The line a cancelled heal's notes entry gets when its change lands after.
pub const LANDED_AFTER_CANCEL: &str = "landed after the run was cancelled";
/// The prefix of the rows of cancelled heals with something left to do.
pub const CANCELLED_PREFIX: &str = "cancelled/";
/// What the heal run is told when it is cancelled with the healed run.
const CANCEL_REASON: &str = "the healed run was cancelled";
/// The start of the error of an abandon (`HealWorkingCopies::abandon`,
/// `HealRecovery::abandon_change`) of a working copy or change that is gone already.
pub const NO_WORKING_COPY: &str = "no such working copy";

/// Whether `error` says the working copy or change was gone already.
pub fn copy_gone(error: &str) -> bool {
    error.starts_with(NO_WORKING_COPY)
}

/// The key of the row of a cancelled heal: `cancelled/<heal id>`.
pub fn cancelled_key(heal_id: &str) -> String {
    format!("{CANCELLED_PREFIX}{heal_id}")
}

/// What is left to do for a cancelled heal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CancelStage {
    /// Its working copy is to be abandoned (the change was `Open`).
    Abandon,
    /// Its change keeps landing; the commit goes on the log row when it lands.
    Landing,
}

/// Row `cancelled/<heal id>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelledHeal {
    pub heal: ActiveHeal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_id: Option<String>,
    pub stage: CancelStage,
    /// The key of the heal's log row.
    pub log: String,
}

impl CancelledHeal {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn from_json(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|error| error.to_string())
    }
}

/// What happened to the change of a heal ended "run cancelled".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelEnd {
    /// The working copy was abandoned (with its change, when it had one).
    Abandoned { change_id: Option<String> },
    /// The abandon failed; a restart finishes it.
    AbandonPending { change_id: Option<String> },
    /// The change keeps landing.
    StillLanding { change_id: String },
    /// The fix had landed and stays landed.
    Landed { commit: Option<String> },
    /// The change had been abandoned already.
    Nothing,
}

/// One working copy of the healer, as the project's changes list it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealerCopy {
    pub change_id: String,
    /// The working copy's name.
    pub name: String,
    /// The run the copy's author names.
    pub run: Option<String>,
    /// The worktree has no unsaved edits.
    pub clean: bool,
    /// Commits on the copy's branch beyond the commit it was made from.
    pub commits_beyond_base: u32,
}

/// The project's healer working copies at a restart.
pub trait HealRecovery: Send + Sync {
    /// The open changes authored by the healer (`ProjectRepo::changes` with author kind healer and
    /// state `Open`), with whether each worktree is clean and how many commits it has beyond its
    /// base.
    fn open_healer_copies(&self, project: &str) -> Result<Vec<HealerCopy>, String>;
    /// The open healer change `change_id` as it is now (read again, not from a listing); `None`
    /// when it is no longer open.
    fn healer_copy(&self, project: &str, change_id: &str) -> Result<Option<HealerCopy>, String>;
    /// Abandons the change `change_id` (`ProjectRepo::abandon`), which removes its working copy.
    /// A change that is gone already fails with an error that starts with [`NO_WORKING_COPY`].
    fn abandon_change(&self, project: &str, change_id: &str) -> Result<(), String>;
}

/// What a restart did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recovered {
    /// Heals in progress that go on (their heal run, landing or rerun is going).
    pub continued: Vec<String>,
    /// Heals that had ended while no writer was live, finished now.
    pub finished: Vec<String>,
    /// Working copies abandoned: of cancelled heals, and clean ones of crashed heals.
    pub abandoned: Vec<String>,
    /// Working copies of crashed heals kept and listed.
    pub kept: Vec<KeptCopy>,
}

/// The commit a heal's landing recorded as landed, from its decisions.
fn landed_commit(heal: &ActiveHeal) -> Option<String> {
    if let Some(rerun) = &heal.rerun {
        return Some(rerun.landed.clone());
    }
    heal.landing
        .as_ref()?
        .decisions
        .iter()
        .rev()
        .find_map(|decision| {
            decision
                .strip_prefix("landed ")
                .map(|commit| commit.trim().to_string())
        })
}

/// Adds `line` to the entry of `heal_id` in `notes`; when the entry was compacted away, under a
/// heading of its own.
fn add_to_entry(mut notes: Notes, heal_id: &str, line: String) -> Notes {
    let entry = notes
        .entries
        .iter_mut()
        .rev()
        .find_map(|stored| match stored {
            Stored::Entry(entry) if entry.heal_id == heal_id => Some(entry),
            _ => None,
        });
    match entry {
        Some(entry) => entry.extra.push(line),
        None => notes
            .entries
            .push(Stored::Foreign(vec![format!("### heal {heal_id}"), line])),
    }
    notes
}

impl Coordinator {
    /// The coordinator lists and abandons the healer's working copies at a restart through
    /// `recovery`.
    pub fn with_recovery(mut self, recovery: std::sync::Arc<dyn HealRecovery>) -> Self {
        self.recovery = Some(recovery);
        self
    }

    /// A lifecycle event: a run that changed to `Cancelled` ends its heal.
    pub fn on_workflow_event(
        &self,
        event: &WorkflowEvent,
    ) -> Result<Option<(String, CancelEnd)>, String> {
        match event {
            WorkflowEvent::Changed {
                run,
                state: RunStatus::Cancelled,
                ..
            } => self.run_cancelled(run),
            WorkflowEvent::Changed { .. } => Ok(None),
        }
    }

    /// The run `run_id` was cancelled. Its queued triggers go; the heal of it in progress, if
    /// any, ends "run cancelled (adopt or person)". The heal's id and what became of its change.
    pub fn run_cancelled(&self, run_id: &str) -> Result<Option<(String, CancelEnd)>, String> {
        if !(self.seams.enabled)() {
            return Ok(None);
        }
        let _guard = self.lock();
        let now = (self.clock)();
        let project = self.project();
        let state = State::load(self.store.as_ref())?;
        // A cancelled run cannot be retried: no trigger of it waits for a heal.
        let mut ops: Vec<HealOp> = state
            .queue
            .iter()
            .flat_map(|(workflow, items)| {
                items
                    .iter()
                    .filter(|(_, item)| item.run == run_id)
                    .map(|(n, _)| HealOp::delete_heal(queue_key(workflow, *n)))
            })
            .collect();
        let Some(heal) = state
            .active
            .values()
            .find(|heal| heal.run == run_id)
            .cloned()
        else {
            if !ops.is_empty() {
                self.store.commit(&ops)?;
            }
            return Ok(None);
        };
        let landing = heal.landing.clone().unwrap_or_default();
        let heal_run = self
            .seams
            .landing
            .heal_run_of(project, &heal.heal_id)
            .or_else(|| {
                (!landing.heal_run.is_empty()
                    && self.seams.landing.heal_run_alive(project, &heal.heal_id))
                .then(|| landing.heal_run.clone())
            });
        if let Some(heal_run) = &heal_run
            && let Err(error) = self.seams.engine.cancel(project, heal_run, CANCEL_REASON)
        {
            log::error!(
                "supervision: cancelling heal run {heal_run} of {}: {error}",
                heal.heal_id
            );
        }

        let change_id = Some(landing.change_id.clone()).filter(|id| !id.is_empty());
        let mut commit = landed_commit(&heal);
        let stage = if commit.is_some() {
            None
        } else {
            match &change_id {
                None => Some(CancelStage::Abandon),
                Some(id) => match self.seams.landing.change_now(project, id) {
                    Some(ChangeNow::Landed { commit: landed }) => {
                        commit = Some(landed);
                        None
                    }
                    Some(ChangeNow::Abandoned) => None,
                    Some(ChangeNow::Requested) => Some(CancelStage::Landing),
                    Some(ChangeNow::Open) => Some(CancelStage::Abandon),
                    None if landing.land_requested => Some(CancelStage::Landing),
                    None => Some(CancelStage::Abandon),
                },
            }
        };
        let already_abandoned = stage.is_none() && commit.is_none();

        let (op, row) = self.end_row_op(&heal, RUN_CANCELLED, change_id.as_deref(), commit.clone());
        let log = match &op {
            HealOp::Put { key, .. } => key.clone(),
            _ => String::new(),
        };
        let notes_lines = self.file_notes(&heal, &row);
        let mut end = self.end_ops(&state, &heal, now, notes_lines)?;
        end.push(op);
        end.append(&mut ops);
        let marker = stage.map(|stage| CancelledHeal {
            heal: heal.clone(),
            change_id: change_id.clone(),
            stage,
            log,
        });
        if let Some(marker) = &marker {
            end.push(HealOp::put_heal(
                cancelled_key(&heal.heal_id),
                marker.to_json(),
            ));
        }
        // One transaction: the heal ends, and what is left of it is recorded for a restart.
        self.store.commit(&end)?;

        let result = match marker {
            Some(marker) if marker.stage == CancelStage::Abandon => {
                match self.finish_abandon(&marker) {
                    Ok(()) => CancelEnd::Abandoned { change_id },
                    Err(error) => {
                        log::error!(
                            "supervision: abandoning the working copy of the cancelled {}: {error}",
                            heal.heal_id
                        );
                        CancelEnd::AbandonPending { change_id }
                    }
                }
            }
            Some(_) => CancelEnd::StillLanding {
                change_id: change_id.unwrap_or_default(),
            },
            None if already_abandoned => CancelEnd::Nothing,
            None => CancelEnd::Landed { commit },
        };

        let state = State::load(self.store.as_ref())?;
        if !state.paused && !state.active.contains_key(&heal.workflow) {
            self.release_next(&state, &heal.workflow, now, Vec::new())?;
        }
        Ok(Some((heal.heal_id, result)))
    }

    /// Abandons the working copy of the cancelled heal `marker`, then deletes its change row and
    /// the marker. Called with the pass lock held.
    fn finish_abandon(&self, marker: &CancelledHeal) -> Result<(), String> {
        match self
            .seams
            .copies
            .abandon(self.project(), &marker.heal.heal_id)
        {
            // Gone already: the writer abandoned it and died before the rows below.
            Err(error) if !copy_gone(&error) => return Err(error),
            _ => {}
        }
        let mut ops = vec![HealOp::delete_heal(cancelled_key(&marker.heal.heal_id))];
        if let Some(change_id) = &marker.change_id {
            ops.push(HealOp::delete_heal(change_key(change_id)));
        }
        self.store.commit(&ops)
    }

    fn cancelled_rows(&self) -> Result<Vec<CancelledHeal>, String> {
        Ok(self
            .store
            .scan(HEAL_NAMESPACE, CANCELLED_PREFIX)?
            .iter()
            .filter_map(|(_, value)| CancelledHeal::from_json(json_of(value)?).ok())
            .collect())
    }

    /// A landing event of the change of a heal that ended "run cancelled" while the change was
    /// landing. Called with the pass lock held. `None` when no such heal left the change.
    pub(crate) fn cancelled_landing_event(
        &self,
        change_id: &str,
        event: &LandingEvent,
    ) -> Result<Option<HealEnd>, String> {
        let Some(marker) = self.cancelled_rows()?.into_iter().find(|marker| {
            marker.stage == CancelStage::Landing && marker.change_id.as_deref() == Some(change_id)
        }) else {
            return Ok(None);
        };
        let done = HealOp::delete_heal(cancelled_key(&marker.heal.heal_id));
        match event {
            LandingEvent::Landed { commit } => {
                let mut ops = vec![done];
                let row = self
                    .store
                    .scan(HEAL_NAMESPACE, &marker.log)?
                    .into_iter()
                    .find(|(key, _)| *key == marker.log)
                    .and_then(|(_, value)| HealLogRow::from_json(json_of(&value)?).ok());
                if let Some(mut row) = row {
                    row.commit = Some(commit.clone());
                    row.outcome = format!("{}; {LANDED_AFTER_CANCEL}: {commit}", row.outcome);
                    ops.push(HealOp::put_heal(marker.log.clone(), row.to_json()));
                }
                self.store.commit(&ops)?;
                self.file_landed_after_cancel(&marker.heal, commit);
                Ok(Some(HealEnd::Landed {
                    commit: commit.clone(),
                }))
            }
            LandingEvent::Ended { reason } if reason == LANDING_ABANDONED => {
                // The change and its working copy are gone: so go its rows.
                self.store
                    .commit(&[done, HealOp::delete_heal(change_key(change_id))])?;
                Ok(Some(HealEnd::Unchanged))
            }
            LandingEvent::Ended { .. }
            | LandingEvent::Refused { .. }
            | LandingEvent::Conflict { .. } => {
                // The landing stopped without landing (refused, a conflict, it failed or the
                // change cannot land), so the change no longer holds the landing lock. A heal
                // ended "run cancelled" leaves no change behind: it is abandoned as an open one
                // is, and a restart finishes the abandon if this one fails.
                let marker = CancelledHeal {
                    stage: CancelStage::Abandon,
                    ..marker
                };
                self.store.commit(&[HealOp::put_heal(
                    cancelled_key(&marker.heal.heal_id),
                    marker.to_json(),
                )])?;
                if let Err(error) = self.finish_abandon(&marker) {
                    log::error!(
                        "supervision: abandoning the working copy of the cancelled {}: {error}",
                        marker.heal.heal_id
                    );
                }
                Ok(Some(HealEnd::Unchanged))
            }
            // Queued, checking or waiting (for approval, say): it keeps landing.
            _ => Ok(Some(HealEnd::Unchanged)),
        }
    }

    /// Adds "landed after the run was cancelled: <commit>" to the heal's notes entry, filed as a
    /// notes change. Never fails the caller: an error is logged.
    fn file_landed_after_cancel(&self, heal: &ActiveHeal, commit: &str) {
        let Some(learning) = self.learning.clone() else {
            return;
        };
        let line = format!("- {LANDED_AFTER_CANCEL}: {commit}");
        let name = format!("{}-notes-landed", heal.heal_id);
        let heal_id = heal.heal_id.clone();
        if let Err(error) = self.land_notes_with(&learning, heal, &name, move |notes| {
            add_to_entry(notes, &heal_id, line)
        }) {
            log::error!(
                "supervision: filing the landing of the cancelled {}: {error}",
                heal.heal_id
            );
        }
    }

    /// Whether a log row records the end of `heal`: it ended but the end was not finished.
    fn ended_in_log(&self, heal: &ActiveHeal) -> Result<bool, String> {
        Ok(self
            .store
            .scan(HEAL_NAMESPACE, LOG_PREFIX)?
            .iter()
            .filter_map(|(_, value)| HealLogRow::from_json(json_of(value)?).ok())
            .any(|row| row.heal_id.as_deref() == Some(heal.heal_id.as_str())))
    }

    /// After a restart: finishes what cancelled heals left, reloads every heal in progress
    /// (continued, or finished from its log row or its heal run's state), and abandons or keeps
    /// the healer's open working copies that no heal in progress owns.
    pub fn started(&self) -> Result<Recovered, String> {
        let mut recovered = Recovered::default();
        if !(self.seams.enabled)() {
            return Ok(recovered);
        }
        let project = self.project().to_string();

        for marker in self.cancelled_rows()? {
            match marker.stage {
                CancelStage::Abandon => {
                    let _guard = self.lock();
                    match self.finish_abandon(&marker) {
                        Ok(()) => recovered.abandoned.push(marker.heal.heal_id.clone()),
                        Err(error) => log::error!(
                            "supervision: abandoning the working copy of the cancelled {}: {error}",
                            marker.heal.heal_id
                        ),
                    }
                }
                CancelStage::Landing => {
                    let Some(change_id) = &marker.change_id else {
                        continue;
                    };
                    let event = match self.seams.landing.change_now(&project, change_id) {
                        Some(ChangeNow::Landed { commit }) => LandingEvent::Landed { commit },
                        Some(ChangeNow::Abandoned) => LandingEvent::Ended {
                            reason: LANDING_ABANDONED.into(),
                        },
                        // Open again: its landing stopped while no writer was live.
                        Some(ChangeNow::Open) => LandingEvent::Ended {
                            reason: "the change is no longer landing".into(),
                        },
                        _ => continue,
                    };
                    self.on_landing_event(change_id, &event)?;
                }
            }
        }

        let heals: Vec<ActiveHeal> = {
            let _guard = self.lock();
            State::load(self.store.as_ref())?
                .active
                .into_values()
                .collect()
        };
        for heal in heals {
            let heal_id = heal.heal_id.clone();
            let landing = heal.landing.clone().unwrap_or_default();
            if self.ended_in_log(&heal)? {
                // Its end was written; the transaction that ends it was not.
                self.heal_ended(&heal_id)?;
                recovered.finished.push(heal_id);
                continue;
            }
            let status = self
                .seams
                .runs
                .facts(&project, &heal.run)
                .and_then(|facts| facts.status);
            if status == Some(RunStatus::Cancelled) {
                // The healed run was cancelled while no writer was live (its `Changed` event was
                // missed): the heal ends as the event would have ended it, never rerun.
                if self.run_cancelled(&heal.run)?.is_some() {
                    recovered.finished.push(heal_id);
                }
                continue;
            }
            if heal.rerun.is_some() {
                recovered.continued.push(heal_id);
                continue;
            }
            if let Some(commit) = landed_commit(&heal) {
                // The landing was recorded; what follows it was not taken. A replay: if the
                // writer died after the engine's `retry_fresh_at` but before the row recorded the
                // rerun, the rerun is asked again. The engine refuses a run that is no longer
                // Failed, so the heal then ends escalated with that refusal instead of rerunning
                // twice (accepted: the window is one call wide and nothing is lost).
                let end = {
                    let _guard = self.lock();
                    let Some(heal) = self.heal_by_id(&heal_id)? else {
                        continue;
                    };
                    // The landing was counted when its event was decided; it is not counted
                    // twice.
                    self.rerun_landed(&heal, &landing.change_id, &commit)?
                };
                let ended = end.ended();
                self.after(&heal_id, end)?;
                if ended {
                    recovered.finished.push(heal_id);
                } else {
                    recovered.continued.push(heal_id);
                }
                continue;
            }
            if !landing.change_id.is_empty()
                || self.seams.landing.heal_run_alive(&project, &heal_id)
            {
                recovered.continued.push(heal_id);
                continue;
            }
            let heal_run = Some(landing.heal_run.clone())
                .filter(|run| !run.is_empty())
                .or_else(|| self.seams.landing.heal_run_of(&project, &heal_id));
            let end = match heal_run {
                Some(heal_run) => self.heal_run_ended(&heal_id, &heal_run)?,
                // No heal run is known: the wall time ends it.
                None => None,
            };
            match end {
                Some(end) if end.ended() => recovered.finished.push(heal_id),
                _ => recovered.continued.push(heal_id),
            }
        }
        for (heal_id, end) in self.resume_landings()? {
            if end.ended() {
                recovered.continued.retain(|id| *id != heal_id);
                recovered.finished.push(heal_id);
            }
        }

        self.recover_copies(&project, &mut recovered)?;
        Ok(recovered)
    }

    /// The healer's open working copies that no heal in progress or cancelled heal owns and no
    /// row lists already: a clean one with no commits beyond its base is abandoned, any other is
    /// kept and listed.
    fn recover_copies(&self, project: &str, recovered: &mut Recovered) -> Result<(), String> {
        let Some(recovery) = self.recovery.clone() else {
            return Ok(());
        };
        // Listed under the pass lock, with the rows read under it too: no heal starts, ends or
        // files notes meanwhile, so the listing and the rows agree.
        let _guard = self.lock();
        let copies = recovery.open_healer_copies(project)?;
        if copies.is_empty() {
            return Ok(());
        }
        let state = State::load(self.store.as_ref())?;
        let cancelled = self.cancelled_rows()?;
        let listed: Vec<String> = self
            .store
            .scan(HEAL_NAMESPACE, KEPT_PREFIX)?
            .iter()
            .filter_map(|(_, value)| KeptCopy::from_json(json_of(value)?).ok())
            .map(|kept| kept.working_copy)
            .collect();
        let owns = |heal_id: &str, copy: &HealerCopy| {
            copy.name == heal_id || copy.name.starts_with(&format!("{heal_id}-"))
        };
        for copy in copies {
            let active = state.active.values().any(|heal| {
                owns(&heal.heal_id, &copy)
                    || heal
                        .landing
                        .as_ref()
                        .is_some_and(|landing| landing.change_id == copy.change_id)
            });
            let of_cancelled = cancelled.iter().any(|marker| {
                owns(&marker.heal.heal_id, &copy)
                    || marker.change_id.as_deref() == Some(copy.change_id.as_str())
            });
            if active || of_cancelled || listed.contains(&copy.name) {
                continue;
            }
            if copy.clean && copy.commits_beyond_base == 0 {
                // Read again right before the abandon, not from the listing: a copy that gained
                // edits or commits since is kept, one no longer open is left alone.
                let Some(copy) = recovery.healer_copy(project, &copy.change_id)? else {
                    continue;
                };
                if !(copy.clean && copy.commits_beyond_base == 0) {
                    self.keep_crashed(&copy, recovered)?;
                    continue;
                }
                match recovery.abandon_change(project, &copy.change_id) {
                    Ok(()) => recovered.abandoned.push(copy.name),
                    Err(error) => log::error!(
                        "supervision: abandoning the healer's working copy {}: {error}",
                        copy.name
                    ),
                }
                continue;
            }
            self.keep_crashed(&copy, recovered)?;
        }
        Ok(())
    }

    /// Keeps the working copy `copy` of a crashed heal and lists it.
    fn keep_crashed(&self, copy: &HealerCopy, recovered: &mut Recovered) -> Result<(), String> {
        let row: Option<HealChangeRow> = self
            .store
            .scan(HEAL_NAMESPACE, &change_key(&copy.change_id))?
            .into_iter()
            .find(|(key, _)| *key == change_key(&copy.change_id))
            .and_then(|(_, value)| value.try_into().ok());
        let heal_id = copy
            .name
            .split("-notes")
            .next()
            .unwrap_or_default()
            .to_string();
        let kept = KeptCopy {
            heal_id: row
                .as_ref()
                .map(|row| row.heal_id.clone())
                .unwrap_or(heal_id),
            working_copy: copy.name.clone(),
            workflow: row.map(|row| row.workflow).unwrap_or_default(),
            run: copy.run.clone().unwrap_or_default(),
            why: CRASHED_COPY.to_string(),
            at: (self.clock)(),
        };
        self.store
            .commit(&[HealOp::put_heal(kept_key(&copy.name), kept.to_json())])?;
        recovered.kept.push(kept);
        Ok(())
    }
}
