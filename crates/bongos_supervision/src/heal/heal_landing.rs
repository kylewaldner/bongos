//! What the coordinator does when a heal run ends past triage, and with the landing events of
//! the heal's change.
//!
//! - `landable` (a review said ship, in a session none of the fix tries used): the coordinator,
//!   never the healer, writes `heal/review/<change id>` from the replayed run state and the
//!   `heal/changes/<change id>` row, records the landing on the heal's row, and only then asks
//!   landing to land the change as a healer change, with the mark the fix gave. Approval comes
//!   only from the `healer-review` hook.
//! - `proposal` and `escalated`: the heal ends; a working copy with changes is left as a
//!   proposal (`kind = proposal`, landing requested, waiting for a person) and the failed run
//!   stays failed. A fix denied a permission ends "escalated: permission denied" with the denial
//!   quoted as the runner recorded it, and is never retried with a wider permission.
//! - Landing events are decided once each and recorded on the heal's row: `Landed` reruns the
//!   failed node (see [`crate::heal::heal_rerun`]); `Refused` by `compatibility-mark` is requested once more without the
//!   mark, any other `Refused` escalates and leaves a proposal; `Waiting` gets a new review while
//!   review rounds remain, else stays a proposal; `Conflict` escalates and keeps the working copy
//!   as a proposal; `Ended` escalates, marks the change a proposal and abandons the working copy.
//!   A proposal's landing is requested so it waits for a person. After a restart,
//!   [`Coordinator::resume_landings`] reads the change's state and takes a recorded step a crash
//!   cut short.

use bongos_project_repo_model::{ChangeMeta, CompatibilityMark};
use bongos_supervision_model::heal::{ActiveHeal, HealLanding, HealLogRow, active_key, log_key};
use bongos_supervision_model::heal_run::{
    HealEnding, HealRunReading, RAISED_REVIEW_NODE, REVIEW_NODE, read,
};
use bongos_supervision_model::router_delivery::format_time;
use bongos_supervision_model::snapshot::Timestamp;
use bongos_work_model::Author;
use bongos_workflow_model::{PassLimit, RunState};

use crate::core::heal_error::HealError;
use crate::core::heal_store::{HEAL_NAMESPACE, HealOp};
use crate::heal::heal_coordinator::{Coordinator, State};
use crate::heal::heal_rows::{
    HealChangeKind, HealChangeRow, HealReviewRow, SHIP, change_key, review_key,
};
use crate::heal::heal_triage::class_label;
use crate::router::router_seams::{INBOX_KIND, InboxAlert};

/// A heal run as the engine recorded it.
#[derive(Debug, Clone)]
pub(crate) struct HealRunRecord {
    pub state: RunState,
    /// The pass limits the run was started with (recorded in its `run.toml`).
    pub pass_limits: Vec<PassLimit>,
}

/// A heal's change in its working copy, committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HealChange {
    pub change_id: String,
    /// The changed paths, relative to `definitions/`.
    pub files: Vec<String>,
    /// [`crate::heal::heal_rows::change_digest`] of the change's files now.
    pub digest: String,
}

/// Where a change stands in landing, for a restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ChangeNow {
    Open,
    Requested,
    Landed { commit: String },
    Abandoned,
}

/// What the coordinator asks of the engine and landing at the end of a heal run.
pub(crate) trait HealLandingSeam: Send + Sync {
    /// The replayed state of the heal run `heal_run`.
    fn run(&self, project: &str, heal_run: &str) -> Result<HealRunRecord, HealError>;
    /// The change of heal `heal_id`'s working copy.
    fn change(&self, project: &str, heal_id: &str) -> Result<HealChange, HealError>;
    /// Requests landing of `change_id` (`ProjectRepo::land` with mode `Land`).
    fn land(&self, project: &str, change_id: &str, meta: ChangeMeta) -> Result<(), HealError>;
    /// The change's state now; `None` when it is unknown.
    fn change_now(&self, project: &str, change_id: &str) -> Option<ChangeNow>;
    /// Whether the landing of the `Requested` change `change_id` has stopped: no landing of it
    /// runs in this process or will at once (`!ProjectRepo::landing_in_process`). The repository
    /// leaves the change `Requested` when its landing is refused, in conflict or ends with no
    /// verdict, as it does one an earlier process was landing, so its state alone cannot tell
    /// a stopped landing from a queued one. `false` when unknown: the change is taken as still
    /// landing.
    fn landing_stopped(&self, project: &str, change_id: &str) -> bool;
    /// Starts a heal run that reviews the rebased change `change_id` of `heal`.
    fn review_again(
        &self,
        project: &str,
        heal: &ActiveHeal,
        change_id: &str,
    ) -> Result<(), HealError>;
    /// Whether a heal run of heal `heal_id` is going.
    fn heal_run_alive(&self, project: &str, heal_id: &str) -> bool;
    /// The heal run of heal `heal_id` that is going, if any (the one a wall-time end cancels).
    fn heal_run_of(&self, project: &str, heal_id: &str) -> Option<String>;
}

/// Landing is not wired: every call fails, so a heal that reaches it escalates.
#[cfg(test)]
pub(crate) struct NoLanding;

#[cfg(test)]
impl HealLandingSeam for NoLanding {
    fn run(&self, _: &str, heal_run: &str) -> Result<HealRunRecord, HealError> {
        Err(HealError::RunStateUnreadable {
            run: heal_run.to_string(),
        })
    }

    fn change(&self, _: &str, heal_id: &str) -> Result<HealChange, HealError> {
        Err(HealError::ChangeUnreadable {
            heal: heal_id.to_string(),
        })
    }

    fn land(&self, _: &str, change_id: &str, _: ChangeMeta) -> Result<(), HealError> {
        Err(HealError::LandingUnavailable {
            change: change_id.to_string(),
        })
    }

    fn change_now(&self, _: &str, _: &str) -> Option<ChangeNow> {
        None
    }

    fn landing_stopped(&self, _: &str, _: &str) -> bool {
        false
    }

    fn review_again(&self, _: &str, _: &ActiveHeal, change_id: &str) -> Result<(), HealError> {
        Err(HealError::ReviewAgainUnavailable {
            change: change_id.to_string(),
        })
    }

    fn heal_run_alive(&self, _: &str, _: &str) -> bool {
        false
    }

    fn heal_run_of(&self, _: &str, _: &str) -> Option<String> {
        None
    }
}

/// How a heal went past triage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HealEnd {
    /// The heal run has not ended.
    Running,
    /// Landing of the fix was requested; the heal waits for its events.
    Requested {
        change_id: String,
    },
    /// Landing was requested once more, without the compatibility mark.
    RequestedWithoutMark {
        change_id: String,
    },
    /// A heal run reviews the rebased change.
    Reviewing {
        change_id: String,
    },
    /// The event changed nothing (already decided, or not one the heal acts on).
    Unchanged,
    /// The fix landed and the heal ended with no rerun (`rerun` is off).
    Landed {
        commit: String,
    },
    /// The fix landed and the failed node reruns on `commit`; the heal verifies the rerun.
    Rerunning {
        commit: String,
    },
    /// The fix landed but the run's lane may not take it yet: the heal ended, and the rollout
    /// that applies `commit` reruns the node.
    AwaitingRollout {
        commit: String,
    },
    /// The rerun succeeded: the heal ended healed.
    Healed {
        commit: String,
    },
    /// The heal ran past its wall time: its run was cancelled and its working copy kept.
    TimedOut {
        working_copy: String,
    },
    /// The heal ended with a change left for a person (`None` when nothing was changed).
    Proposal {
        why: String,
        change_id: Option<String>,
    },
    Escalated {
        why: String,
        change_id: Option<String>,
    },
    Refused {
        why: String,
    },
}

impl HealEnd {
    pub(crate) fn ended(&self) -> bool {
        matches!(
            self,
            Self::Landed { .. }
                | Self::AwaitingRollout { .. }
                | Self::Healed { .. }
                | Self::TimedOut { .. }
                | Self::Proposal { .. }
                | Self::Escalated { .. }
                | Self::Refused { .. }
        )
    }
}

/// RFC 3339 in UTC, to the second.
fn rfc3339(at: Timestamp) -> String {
    format!(
        "{}:{:02}Z",
        format_time(at).replacen(' ', "T", 1),
        at.div_euclid(1000).rem_euclid(60)
    )
}

fn review_limit(limits: &[PassLimit]) -> u32 {
    limits
        .iter()
        .filter(|limit| {
            (limit.from == REVIEW_NODE || limit.from == RAISED_REVIEW_NODE) && limit.to == "fix"
        })
        .map(|limit| limit.max)
        .min()
        .unwrap_or(0)
}

impl Coordinator {
    pub(crate) fn heal_by_id(&self, heal_id: &str) -> Result<Option<ActiveHeal>, HealError> {
        Ok(State::load(self.store.as_ref())?
            .active
            .into_values()
            .find(|heal| heal.heal_id == heal_id))
    }

    pub(crate) fn heal_by_change(&self, change_id: &str) -> Result<Option<ActiveHeal>, HealError> {
        Ok(State::load(self.store.as_ref())?
            .active
            .into_values()
            .find(|heal| {
                heal.landing
                    .as_ref()
                    .is_some_and(|landing| landing.change_id == change_id)
            }))
    }

    pub(crate) fn change_row(
        &self,
        heal: &ActiveHeal,
        change_id: &str,
        kind: HealChangeKind,
    ) -> HealOp {
        HealOp::Put {
            namespace: HEAL_NAMESPACE,
            key: change_key(change_id),
            value: HealChangeRow {
                heal_id: heal.heal_id.clone(),
                kind,
                workflow: heal.workflow.clone(),
                notes_path: self.notes_file(&heal.workflow),
            }
            .to_value(),
        }
    }

    /// The landing request of the heal's change: author healer naming the failed run, the
    /// subject "Heal <workflow>: <cause>", a body naming the failure key and the failed run, and
    /// the fix's mark (none when the fix said not safe, or once it was dropped).
    pub(crate) fn meta(heal: &ActiveHeal, landing: &HealLanding) -> ChangeMeta {
        let mut author = Author::healer("healer");
        author.run = Some(heal.run.clone());
        let cause = heal.cause.as_deref().unwrap_or("a failed run");
        let mut meta = ChangeMeta::new(format!("Heal {}: {cause}", heal.workflow), author);
        meta.body = format!(
            "Failure key: {}\nFailed run: {}\nHeal: {}",
            heal.key, heal.run, heal.heal_id
        );
        if !landing.summary.is_empty() {
            meta.body.push_str(&format!("\n\n{}", landing.summary));
        }
        meta.compatibility = (landing.mark_safe == Some(true)).then(|| CompatibilityMark {
            safe: true,
            reason: landing.mark_reason.clone(),
        });
        meta
    }

    /// The heal run `heal_run` of heal `heal_id` ended (or stopped) past triage. `None` when
    /// `heal_id` is not a heal in progress.
    pub fn heal_run_ended(
        &self,
        heal_id: &str,
        heal_run: &str,
    ) -> Result<Option<HealEnd>, HealError> {
        let end = {
            let _guard = self.lock();
            let Some(heal) = self.heal_by_id(heal_id)? else {
                return Ok(None);
            };
            match self.seams.landing.run(self.project(), heal_run) {
                Err(error) => {
                    let why = format!("escalated: {error}");
                    self.finish(&heal, heal_run, None, why, None, None, true)?
                }
                Ok(record) => {
                    let mut reading = read(&record.state);
                    reading.ending = reading.ending.for_recurrence(heal.recurring);
                    match heal.landing.clone() {
                        Some(landing) if landing.reviewing => {
                            self.reviewed_again(&heal, heal_run, landing, &reading)?
                        }
                        _ => self.first_end(&heal, heal_run, &record, &reading)?,
                    }
                }
            }
        };
        self.after(heal_id, end)
    }

    /// Ends the heal in the coordinator's books once `end` ended it. (A landed fix was counted
    /// when its event was decided.)
    pub(crate) fn after(&self, heal_id: &str, end: HealEnd) -> Result<Option<HealEnd>, HealError> {
        if end.ended() {
            self.heal_ended(heal_id)?;
        }
        Ok(Some(end))
    }

    fn first_end(
        &self,
        heal: &ActiveHeal,
        heal_run: &str,
        record: &HealRunRecord,
        reading: &HealRunReading,
    ) -> Result<HealEnd, HealError> {
        match &reading.ending {
            HealEnding::Running => Ok(HealEnd::Running),
            HealEnding::Refused { why } => self.finish(
                heal,
                heal_run,
                Some(reading),
                why.clone(),
                None,
                None,
                false,
            ),
            HealEnding::Proposal { why } => {
                self.finish(heal, heal_run, Some(reading), why.clone(), None, None, true)
            }
            HealEnding::Escalated { why } => {
                self.finish(heal, heal_run, Some(reading), why.clone(), None, None, true)
            }
            HealEnding::Landable => {
                let landing = HealLanding {
                    change_id: String::new(),
                    heal_run: heal_run.to_string(),
                    fix_sessions: reading.fix_sessions.clone(),
                    mark_safe: reading.fix.as_ref().map(|fix| fix.safe),
                    mark_reason: reading
                        .fix
                        .as_ref()
                        .map(|fix| fix.reason.clone())
                        .unwrap_or_default(),
                    review_rounds: reading.review_rounds,
                    review_limit: review_limit(&record.pass_limits),
                    fix_rounds: reading.fix_rounds,
                    untested: reading.check.as_ref().is_some_and(|check| check.untested),
                    summary: reading
                        .fix
                        .as_ref()
                        .map(|fix| fix.summary.clone())
                        .unwrap_or_default(),
                    ..HealLanding::default()
                };
                self.request_landing(heal, heal_run, landing, reading)
            }
        }
    }

    /// The review of a landable run: the rows, then the landing request.
    fn request_landing(
        &self,
        heal: &ActiveHeal,
        heal_run: &str,
        mut landing: HealLanding,
        reading: &HealRunReading,
    ) -> Result<HealEnd, HealError> {
        let independent = reading.review.as_ref().and_then(|review| {
            let session = review.session.clone()?;
            let shared =
                landing.fix_sessions.contains(&session) || reading.fix_sessions.contains(&session);
            (review.verdict == SHIP && !shared).then_some(session)
        });
        let Some(reviewer_session) = independent else {
            let why = "escalated: no review in a session of its own said ship".to_string();
            return self.finish(
                heal,
                heal_run,
                Some(reading),
                why,
                None,
                Some(landing),
                true,
            );
        };
        let change = match self.seams.landing.change(self.project(), &heal.heal_id) {
            Ok(change) => change,
            Err(error) => {
                let why = format!("escalated: {error}");
                return self.finish(
                    heal,
                    heal_run,
                    Some(reading),
                    why,
                    None,
                    Some(landing),
                    true,
                );
            }
        };
        for session in &reading.fix_sessions {
            if !landing.fix_sessions.contains(session) {
                landing.fix_sessions.push(session.clone());
            }
        }
        landing.change_id = change.change_id.clone();
        landing.heal_run = heal_run.to_string();
        landing.reviewing = false;
        landing.land_requested = false;
        landing.last_event = None;
        landing.decisions.push(format!(
            "review round {}: ship; landing requested",
            landing.review_rounds
        ));
        let review = HealReviewRow {
            heal_id: heal.heal_id.clone(),
            verdict: SHIP.to_string(),
            round: landing.review_rounds,
            reviewer_session,
            fix_sessions: landing.fix_sessions.clone(),
            reviewed_digest: change.digest.clone(),
            at: Some(rfc3339((self.clock)())),
        };
        let mut active = heal.clone();
        active.landing = Some(landing.clone());
        // The rows come first: a crash before `land` leaves a row a restart resumes from.
        self.store.commit(&[
            HealOp::Put {
                namespace: HEAL_NAMESPACE,
                key: review_key(&change.change_id),
                value: review.to_value(),
            },
            self.change_row(heal, &change.change_id, HealChangeKind::Fix),
            HealOp::put_heal(active_key(&heal.workflow), active.to_json()),
        ])?;
        self.land_recorded(
            &active,
            &change.change_id,
            "landing was not requested",
            false,
        )
    }

    /// Requests landing of the heal's change `change_id` as its row records it (the landing
    /// decided and committed before), then records that landing accepted the request. A refused
    /// request leaves the change as a proposal. `without_mark`: the request after the mark was
    /// dropped.
    pub(crate) fn land_recorded(
        &self,
        active: &ActiveHeal,
        change_id: &str,
        failed: &str,
        without_mark: bool,
    ) -> Result<HealEnd, HealError> {
        let mut landing = active.landing.clone().unwrap_or_default();
        let meta = Self::meta(active, &landing);
        if let Err(error) = self.seams.landing.land(self.project(), change_id, meta) {
            let why = format!("escalated: {failed}: {error}");
            return self.leave_proposal(active, why, Some(change_id), false);
        }
        landing.land_requested = true;
        let mut requested = active.clone();
        requested.landing = Some(landing);
        self.store.commit(&[HealOp::put_heal(
            active_key(&active.workflow),
            requested.to_json(),
        )])?;
        let change_id = change_id.to_string();
        Ok(if without_mark {
            HealEnd::RequestedWithoutMark { change_id }
        } else {
            HealEnd::Requested { change_id }
        })
    }

    /// A heal run that reviewed the rebased change ended.
    fn reviewed_again(
        &self,
        heal: &ActiveHeal,
        heal_run: &str,
        landing: HealLanding,
        reading: &HealRunReading,
    ) -> Result<HealEnd, HealError> {
        match &reading.ending {
            HealEnding::Running => Ok(HealEnd::Running),
            HealEnding::Landable => self.request_landing(heal, heal_run, landing, reading),
            HealEnding::Proposal { why }
            | HealEnding::Escalated { why }
            | HealEnding::Refused { why } => {
                self.leave_proposal(heal, why.clone(), Some(&landing.change_id), false)
            }
        }
    }

    /// Ends `heal` with `why`. With `propose`, a working copy with changes is left as a
    /// proposal; one with none is abandoned. `landing` is what is known of the landing.
    #[allow(clippy::too_many_arguments)]
    fn finish(
        &self,
        heal: &ActiveHeal,
        heal_run: &str,
        reading: Option<&HealRunReading>,
        why: String,
        commit: Option<String>,
        landing: Option<HealLanding>,
        propose: bool,
    ) -> Result<HealEnd, HealError> {
        let project = self.project();
        let mut change_id = None;
        if propose
            && let Ok(change) = self.seams.landing.change(project, &heal.heal_id)
            && !change.files.is_empty()
        {
            change_id = Some(change.change_id);
        }
        let mut active = heal.clone();
        let mut landing = landing.unwrap_or_else(|| HealLanding {
            heal_run: heal_run.to_string(),
            ..HealLanding::default()
        });
        if let Some(reading) = reading {
            landing.fix_rounds = reading.fix_rounds;
            landing.review_rounds = reading.review_rounds;
            landing.untested = reading.check.as_ref().is_some_and(|check| check.untested);
            if let Some(fix) = &reading.fix {
                landing.summary = fix.summary.clone();
                landing.mark_safe = Some(fix.safe);
                landing.mark_reason = fix.reason.clone();
            }
        }
        if let Some(id) = &change_id {
            landing.change_id = id.clone();
            active.landing = Some(landing);
            return self.leave_proposal(&active, why, Some(id), true);
        }
        active.landing = Some(landing);
        if let Err(error) = self.seams.copies.abandon(project, &heal.heal_id) {
            log::error!(
                "supervision: abandoning the working copy of {}: {error}",
                heal.heal_id
            );
        }
        self.end_row(&active, &why, None, commit)?;
        Ok(if why.starts_with("refused") {
            HealEnd::Refused { why }
        } else if why.starts_with("proposal") {
            HealEnd::Proposal {
                why,
                change_id: None,
            }
        } else {
            HealEnd::Escalated {
                why,
                change_id: None,
            }
        })
    }

    /// Leaves the change `change_id` of `heal` as a proposal for a person: its row says
    /// `proposal` (so no hook of the healer approves it), landing is requested when `request`
    /// (it then waits for a person), and the heal ends with `why`. The failed run stays failed.
    pub(crate) fn leave_proposal(
        &self,
        heal: &ActiveHeal,
        why: String,
        change_id: Option<&str>,
        request: bool,
    ) -> Result<HealEnd, HealError> {
        let Some(change_id) = change_id else {
            self.end_row(heal, &why, None, None)?;
            return Ok(HealEnd::Escalated {
                why,
                change_id: None,
            });
        };
        let mut active = heal.clone();
        let mut landing = active.landing.clone().unwrap_or_default();
        landing.change_id = change_id.to_string();
        landing.decisions.push(format!("left as a proposal: {why}"));
        active.landing = Some(landing.clone());
        self.store.commit(&[
            self.change_row(heal, change_id, HealChangeKind::Proposal),
            HealOp::put_heal(active_key(&heal.workflow), active.to_json()),
        ])?;
        let mut requested = false;
        if request {
            match self
                .seams
                .landing
                .land(self.project(), change_id, Self::meta(&active, &landing))
            {
                Ok(()) => requested = true,
                Err(error) => log::error!(
                    "supervision: requesting landing of the proposal {change_id}: {error}"
                ),
            }
        }
        self.end_row(&active, &why, Some(change_id), None)?;
        let next = if requested {
            "landing is requested and waits for your approval"
        } else {
            "landing was not requested: request it yourself"
        };
        self.tell_person(
            heal,
            "a proposal waits for you",
            format!("{why}; change {change_id}; {next}"),
        );
        Ok(if why.starts_with("proposal") {
            HealEnd::Proposal {
                why,
                change_id: Some(change_id.to_string()),
            }
        } else {
            HealEnd::Escalated {
                why,
                change_id: Some(change_id.to_string()),
            }
        })
    }

    /// Tells the person in the inbox that the workflow of `heal` is not healed.
    pub(crate) fn tell_person(&self, heal: &ActiveHeal, summary: &str, detail: String) {
        self.notify(vec![InboxAlert {
            kind: INBOX_KIND,
            target: format!("run:{}", heal.run),
            summary: format!("{} is not healed: {summary}", heal.workflow),
            body: format!("{} ({}): {detail}", heal.workflow, heal.key),
            at: (self.clock)(),
        }]);
    }

    /// Tells the person in the inbox that the workflow of `heal` is not healed, with the text
    /// of the heal's log row `row` and `extra` after it.
    pub(crate) fn tell_person_row(
        &self,
        heal: &ActiveHeal,
        summary: &str,
        row: &HealLogRow,
        extra: &str,
    ) {
        self.notify(vec![InboxAlert {
            kind: INBOX_KIND,
            target: format!("run:{}", heal.run),
            summary: format!("{} is not healed: {summary}", heal.workflow),
            body: format!("{}{extra}", row.text()),
            at: (self.clock)(),
        }]);
    }

    /// The heal's row in the log, written.
    pub(crate) fn end_row(
        &self,
        heal: &ActiveHeal,
        outcome: &str,
        change_id: Option<&str>,
        commit: Option<String>,
    ) -> Result<HealLogRow, HealError> {
        let (op, row) = self.end_row_op(heal, outcome, change_id, commit);
        self.store.commit(&[op])?;
        Ok(row)
    }

    /// The heal's row in the log and the write of it, for a caller that commits it with more.
    pub(crate) fn end_row_op(
        &self,
        heal: &ActiveHeal,
        outcome: &str,
        change_id: Option<&str>,
        commit: Option<String>,
    ) -> (HealOp, HealLogRow) {
        let landing = heal.landing.clone().unwrap_or_default();
        let row = HealLogRow {
            at: (self.clock)(),
            run: heal.run.clone(),
            workflow: heal.workflow.clone(),
            key: heal.key.clone(),
            action: "edit".to_string(),
            class: class_label(heal),
            cause: heal.cause.clone().unwrap_or_default(),
            cost_usd: self
                .seams
                .engine
                .cost_usd(self.project(), &landing.heal_run),
            outcome: outcome.to_string(),
            change_id: change_id.map(str::to_string),
            commit,
            untested: landing.untested,
            fix_rounds: landing.fix_rounds,
            review_rounds: landing.review_rounds,
            recurring: heal.recurring,
            heal_id: Some(heal.heal_id.clone()),
        };
        (
            HealOp::put_heal(log_key(self.next_log_number()), row.to_json()),
            row,
        )
    }
}
