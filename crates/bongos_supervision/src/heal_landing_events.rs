//! The landing events of a heal's change, decided once each and recorded on the heal's row
//! (see [`crate::heal_landing`]), and the restart that resumes from that row and the change's
//! state.

use bongos_project_repo::LandingEvent;
use bongos_supervision_model::heal::{ActiveHeal, HealLanding, active_key};

use crate::compatibility_mark::COMPATIBILITY_MARK_CHECK;
use crate::heal_coordinator::{Coordinator, State};
use crate::heal_landing::{ChangeNow, HealEnd};
use crate::heal_store::HealOp;

impl Coordinator {
    /// A landing event of a heal's change. `None` when no heal in progress owns the change.
    pub fn on_landing_event(
        &self,
        change_id: &str,
        event: &LandingEvent,
    ) -> Result<Option<HealEnd>, String> {
        let (heal_id, end) = {
            let _guard = self.lock();
            let Some(heal) = self.heal_by_change(change_id)? else {
                return Ok(None);
            };
            let end = self.decide_landing(&heal, change_id, event)?;
            (heal.heal_id, end)
        };
        self.after(&heal_id, end)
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
                self.end_row(&active, "landed", Some(change_id), Some(commit.clone()))?;
                Ok(HealEnd::Landed {
                    commit: commit.clone(),
                })
            }
            LandingEvent::Refused { reasons }
                if landing.mark_safe == Some(true)
                    && !landing.mark_dropped
                    && reasons
                        .iter()
                        .any(|reason| reason.contains(COMPATIBILITY_MARK_CHECK)) =>
            {
                landing.mark_dropped = true;
                landing.mark_safe = None;
                landing.last_event = None;
                record(
                    &mut active,
                    &mut landing,
                    "refused by compatibility-mark: landing requested again without the mark"
                        .to_string(),
                )?;
                let meta = Self::meta(&active, &landing);
                if let Err(error) = self.seams.landing.land(self.project(), change_id, meta) {
                    let why = format!("escalated: landing was not requested again: {error}");
                    return self.leave_proposal(&active, why, Some(change_id), false);
                }
                Ok(HealEnd::RequestedWithoutMark {
                    change_id: change_id.to_string(),
                })
            }
            LandingEvent::Refused { reasons } => {
                record(&mut active, &mut landing, "refused: escalated".to_string())?;
                let why = format!("escalated: landing refused: {}", reasons.join("; "));
                self.leave_proposal(&active, why, Some(change_id), false)
            }
            LandingEvent::Waiting { reason, .. }
                if landing.review_rounds < landing.review_limit =>
            {
                landing.review_rounds += 1;
                landing.reviewing = true;
                let decision =
                    format!("waiting ({reason}): review round {}", landing.review_rounds);
                record(&mut active, &mut landing, decision)?;
                if let Err(error) =
                    self.seams
                        .landing
                        .review_again(self.project(), &active, change_id)
                {
                    let why = format!("escalated: the change could not be reviewed again: {error}");
                    return self.leave_proposal(&active, why, Some(change_id), false);
                }
                Ok(HealEnd::Reviewing {
                    change_id: change_id.to_string(),
                })
            }
            LandingEvent::Waiting { reason, .. } => {
                record(
                    &mut active,
                    &mut landing,
                    format!("waiting ({reason}): proposal"),
                )?;
                let why =
                    format!("proposal: waiting for a person ({reason}); review rounds used up");
                self.leave_proposal(&active, why, Some(change_id), false)
            }
            LandingEvent::Conflict { files } => {
                record(&mut active, &mut landing, "conflict: escalated".to_string())?;
                let why = format!("escalated: the change conflicts in {}", files.join(", "));
                self.leave_proposal(&active, why, Some(change_id), false)
            }
            LandingEvent::Ended { reason } => {
                record(&mut active, &mut landing, format!("ended: {reason}"))?;
                let why = format!("escalated: landing ended: {reason}");
                self.end_row(&active, &why, Some(change_id), None)?;
                Ok(HealEnd::Escalated {
                    why,
                    change_id: Some(change_id.to_string()),
                })
            }
            LandingEvent::Queued { .. } | LandingEvent::Checking => Ok(HealEnd::Unchanged),
        }
    }

    /// After a restart: every heal waiting on its change's landing reads the change's state, and
    /// a change that landed or was abandoned meanwhile is decided as its event would have been.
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
                _ => continue,
            };
            if let Some(end) = self.on_landing_event(&landing.change_id, &event)? {
                ends.push((heal.heal_id.clone(), end));
            }
        }
        Ok(ends)
    }
}
