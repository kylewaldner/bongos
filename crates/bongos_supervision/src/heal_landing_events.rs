//! The landing events of a heal's change, decided once each and recorded on the heal's row
//! (see [`crate::heal_landing`]), and the restart that resumes from that row and the change's
//! state.

use bongos_project_repo::{LandingEvent, LandingRefusal};
use bongos_supervision_model::heal::{ActiveHeal, HealLanding, active_key};

use crate::compatibility_mark::COMPATIBILITY_MARK_CHECK;
use crate::heal_coordinator::{Coordinator, State};
use crate::heal_landing::{ChangeNow, HealEnd};
use crate::heal_rows::{
    HealChangeKind, HealChangeRow, HealReviewRow, SHIP, change_key, review_key,
};
use crate::heal_store::{HEAL_NAMESPACE, HealOp};

impl Coordinator {
    /// A landing event of a heal's change. `None` when no heal in progress owns the change and
    /// no heal ended "run cancelled" left it landing.
    pub fn on_landing_event(
        &self,
        change_id: &str,
        event: &LandingEvent,
    ) -> Result<Option<HealEnd>, String> {
        let (heal_id, end) = {
            let _guard = self.lock();
            let Some(heal) = self.heal_by_change(change_id)? else {
                return self.cancelled_landing_event(change_id, event);
            };
            let end = self.decide_landing(&heal, change_id, event)?;
            (heal.heal_id, end)
        };
        Ok(self.after(&heal_id, end)?)
    }

    fn decide_landing(
        &self,
        heal: &ActiveHeal,
        change_id: &str,
        event: &LandingEvent,
    ) -> Result<HealEnd, String> {
        let mut landing = heal.landing.clone().unwrap_or_default();
        let seen = format!("{event:?}");
        let acts = matches!(
            event,
            LandingEvent::Landed { .. }
                | LandingEvent::Refused { .. }
                | LandingEvent::Waiting { .. }
                | LandingEvent::Conflict { .. }
                | LandingEvent::Ended { .. }
        );
        // A review of the rebased change is going: only a final event is decided meanwhile.
        let waiting_on_review = landing.reviewing
            && matches!(
                event,
                LandingEvent::Waiting { .. } | LandingEvent::Refused { .. }
            );
        if !acts || waiting_on_review || landing.last_event.as_deref() == Some(seen.as_str()) {
            return Ok(HealEnd::Unchanged);
        }
        landing.last_event = Some(seen);
        let mut active = heal.clone();
        let record = |active: &mut ActiveHeal, landing: &mut HealLanding, decision: String| {
            landing.decisions.push(decision);
            active.landing = Some(landing.clone());
            self.store.commit(&[HealOp::put_heal(
                active_key(&active.workflow),
                active.to_json(),
            )])
        };
        match event {
            LandingEvent::Landed { commit } => {
                record(&mut active, &mut landing, format!("landed {commit}"))?;
                // Counted before anything reruns, so the rerun's failure meets the streak.
                self.fix_landed_locked(&active.heal_id)?;
                self.rerun_landed(&active, change_id, commit)
            }
            LandingEvent::Refused { reasons }
                if landing.mark_safe == Some(true)
                    && !landing.mark_dropped
                    && reasons.iter().any(|reason| {
                        matches!(
                            LandingRefusal::relayed(reason.clone()),
                            LandingRefusal::Check { check, .. } if check == COMPATIBILITY_MARK_CHECK
                        )
                    }) =>
            {
                landing.mark_dropped = true;
                landing.mark_safe = None;
                landing.land_requested = false;
                landing.last_event = None;
                record(
                    &mut active,
                    &mut landing,
                    "refused by compatibility-mark: landing requested again without the mark"
                        .to_string(),
                )?;
                Ok(self.land_recorded(
                    &active,
                    change_id,
                    "landing was not requested again",
                    true,
                )?)
            }
            LandingEvent::Refused { reasons } => {
                record(&mut active, &mut landing, "refused: escalated".to_string())?;
                let why = format!("escalated: landing refused: {}", reasons.join("; "));
                Ok(self.leave_proposal(&active, why, Some(change_id), true)?)
            }
            LandingEvent::Waiting { reason, .. }
                if landing.review_rounds < landing.review_limit =>
            {
                landing.review_rounds += 1;
                landing.reviewing = true;
                let decision =
                    format!("waiting ({reason}): review round {}", landing.review_rounds);
                record(&mut active, &mut landing, decision)?;
                self.review_recorded(&active, change_id)
            }
            LandingEvent::Waiting { reason, .. } => {
                record(
                    &mut active,
                    &mut landing,
                    format!("waiting ({reason}): proposal"),
                )?;
                let why =
                    format!("proposal: waiting for a person ({reason}); review rounds used up");
                Ok(self.leave_proposal(&active, why, Some(change_id), true)?)
            }
            LandingEvent::Conflict { files } => {
                record(&mut active, &mut landing, "conflict: escalated".to_string())?;
                let why = format!("escalated: the change conflicts in {}", files.join(", "));
                Ok(self.leave_proposal(&active, why, Some(change_id), true)?)
            }
            LandingEvent::Ended { reason } => {
                // Landing ended the change: its row says proposal (no hook of the healer approves
                // it again), the working copy is abandoned and the person is told.
                landing.decisions.push(format!("ended: {reason}"));
                active.landing = Some(landing);
                self.store.commit(&[
                    self.change_row(&active, change_id, HealChangeKind::Proposal),
                    HealOp::put_heal(active_key(&active.workflow), active.to_json()),
                ])?;
                if let Err(error) = self.seams.copies.abandon(self.project(), &active.heal_id) {
                    log::error!(
                        "supervision: abandoning the working copy of {}: {error}",
                        active.heal_id
                    );
                }
                let why = format!("escalated: landing ended: {reason}");
                self.end_row(&active, &why, Some(change_id), None)?;
                self.tell_person(
                    &active,
                    "landing ended its change",
                    format!("{why}; change {change_id}; the working copy was abandoned"),
                );
                Ok(HealEnd::Escalated {
                    why,
                    change_id: Some(change_id.to_string()),
                })
            }
            LandingEvent::Queued { .. } | LandingEvent::Checking => Ok(HealEnd::Unchanged),
        }
    }

    /// Starts the review of the rebased change `change_id`, decided and recorded on `active`'s
    /// row before (`reviewing`).
    fn review_recorded(&self, active: &ActiveHeal, change_id: &str) -> Result<HealEnd, String> {
        if let Err(error) = self
            .seams
            .landing
            .review_again(self.project(), active, change_id)
        {
            let why = format!("escalated: the change could not be reviewed again: {error}");
            return Ok(self.leave_proposal(active, why, Some(change_id), false)?);
        }
        Ok(HealEnd::Reviewing {
            change_id: change_id.to_string(),
        })
    }

    /// What a restart does for `heal`, whose change is still open or requested: the step decided
    /// and recorded on its row but not taken before the restart is taken now, once.
    fn resume_open(
        &self,
        heal: &ActiveHeal,
        landing: &HealLanding,
        now: &ChangeNow,
    ) -> Result<Option<HealEnd>, String> {
        let change_id = landing.change_id.as_str();
        let record = |decision: &str| -> Result<ActiveHeal, String> {
            let mut landing = landing.clone();
            landing.decisions.push(format!("restart: {decision}"));
            let mut active = heal.clone();
            active.landing = Some(landing);
            self.store.commit(&[HealOp::put_heal(
                active_key(&active.workflow),
                active.to_json(),
            )])?;
            Ok(active)
        };
        if landing.reviewing {
            // Reviewing was recorded; the review run may not have started before the restart.
            if self
                .seams
                .landing
                .heal_run_alive(self.project(), &heal.heal_id)
            {
                return Ok(None);
            }
            let active = record("the review of the rebased change started again")?;
            return self.review_recorded(&active, change_id).map(Some);
        }
        if landing.land_requested {
            return Ok(None);
        }
        if landing.mark_dropped {
            // The request without the mark was recorded; landing may not have been asked.
            let active = record("landing requested again without the mark")?;
            return self
                .land_recorded(&active, change_id, "landing was not requested again", true)
                .map(Some)
                .map_err(String::from);
        }
        if *now != ChangeNow::Open || !self.shipped_fix(change_id)? {
            return Ok(None);
        }
        // The review and change rows were committed; landing was not asked before the restart.
        let active = record("landing requested")?;
        self.land_recorded(&active, change_id, "landing was not requested", false)
            .map(Some)
            .map_err(String::from)
    }

    /// The change `change_id` has a review row that said ship and a row that says fix.
    fn shipped_fix(&self, change_id: &str) -> Result<bool, String> {
        let row = |key: String| -> Result<Option<toml::Value>, String> {
            Ok(self
                .store
                .scan(HEAL_NAMESPACE, &key)?
                .into_iter()
                .find(|(found, _)| *found == key)
                .map(|(_, value)| value))
        };
        let review: Option<HealReviewRow> =
            row(review_key(change_id))?.and_then(|value| value.try_into().ok());
        let change: Option<HealChangeRow> =
            row(change_key(change_id))?.and_then(|value| value.try_into().ok());
        Ok(review.is_some_and(|review| review.verdict == SHIP)
            && change.is_some_and(|change| change.kind == HealChangeKind::Fix))
    }

    /// After a restart: every heal waiting on its change's landing reads the change's state. A
    /// change that landed or was abandoned meanwhile is decided as its event would have been; for
    /// one still open or requested, a step recorded but not taken before the restart is taken
    /// (landing requested, again without the mark, or the review of the rebased change started).
    pub fn resume_landings(&self) -> Result<Vec<(String, HealEnd)>, String> {
        let heals: Vec<ActiveHeal> = {
            let _guard = self.lock();
            State::load(self.store.as_ref())?
                .active
                .into_values()
                .collect()
        };
        let mut ends = Vec::new();
        for heal in heals {
            let Some(landing) = heal.landing.as_ref().filter(|l| !l.change_id.is_empty()) else {
                continue;
            };
            let event = match self
                .seams
                .landing
                .change_now(self.project(), &landing.change_id)
            {
                Some(ChangeNow::Landed { commit }) => LandingEvent::Landed { commit },
                Some(ChangeNow::Abandoned) => LandingEvent::Ended {
                    reason: "the change was abandoned".into(),
                },
                Some(now) => {
                    let end = {
                        let _guard = self.lock();
                        // Read again under the lock: an event may have decided it meanwhile.
                        let Some(heal) = self.heal_by_id(&heal.heal_id)? else {
                            continue;
                        };
                        let Some(landing) = heal.landing.clone() else {
                            continue;
                        };
                        self.resume_open(&heal, &landing, &now)?
                    };
                    if let Some(end) = end
                        && let Some(end) = self.after(&heal.heal_id, end)?
                    {
                        ends.push((heal.heal_id.clone(), end));
                    }
                    continue;
                }
                None => continue,
            };
            if let Some(end) = self.on_landing_event(&landing.change_id, &event)? {
                ends.push((heal.heal_id.clone(), end));
            }
        }
        Ok(ends)
    }
}
