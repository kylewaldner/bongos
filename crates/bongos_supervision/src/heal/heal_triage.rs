//! What the coordinator does when the triage node of a heal ends: the triage block is checked
//! strictly, the engine's failure class (never triage's `layer`) decides what happens next, and
//! one row of the heal log records the heal, refused ones included.
//!
//! - A block that fails the schema, or one that states no cause, refuses the heal: the run goes
//!   to the person.
//! - A failure of the definition class (or a heal a person's yes allowed to edit) goes on to fix:
//!   the heal run continues and triage's cause is kept on the heal's row for the change's
//!   subject. The heal's log row is written when the heal ends ([`crate::heal::heal_landing`]).
//! - Any other class cancels the heal run (`task class: <action>`), abandons its working copy and
//!   acts on triage's action: `retry`, `revise`, or a notice to the person. The healer edits
//!   nothing, so a merge conflict never changes a definition whatever triage concluded. A run
//!   parked on a prerequisite is never retried or revised: the person is told.

use bongos_supervision_model::heal::{ActiveHeal, HealLanding, HealLogRow, active_key, log_key};
use bongos_supervision_model::triage::{Triage, TriageAction, parse_triage};
use bongos_workflow_model::FailureClass;

use crate::core::heal_store::HealOp;
use crate::heal::heal_coordinator::Coordinator;
use crate::heal::heal_seams::RunFacts;
use crate::router::router_seams::{INBOX_KIND, InboxAlert};

/// What the coordinator did after a heal's triage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TriageOutcome {
    /// The triage block was invalid or stated no cause; the run went to the person.
    Refused { reason: String },
    /// A definition heal: the heal run goes on to fix.
    Fixing,
    /// The failed node was retried.
    Retried,
    /// The person's last answer was revised.
    Revised,
    /// The run went to the person.
    Person { reason: String },
}

/// What the heal log row of a heal says.
struct Decision {
    /// What is told to the engine once the heal run is cancelled.
    todo: Todo,
    outcome: TriageOutcome,
    action: String,
    cause: String,
    cancel_reason: String,
    notice: Option<String>,
}

enum Todo {
    Nothing,
    Retry,
    Revise(String),
}

pub(crate) fn class_label(heal: &ActiveHeal) -> String {
    match (&heal.edit_by, heal.class) {
        (Some(person), _) => format!("definition (by {person})"),
        (None, Some(class)) => class.label().to_string(),
        (None, None) => String::new(),
    }
}

impl Coordinator {
    /// The triage node of heal `heal_id` ended with `final_text`; `heal_run` is the heal's own run.
    /// `None` when `heal_id` is not the heal in progress. A definition heal goes on to fix (its
    /// cause is kept on its row); any other heal ends here: its row is written, its run cancelled
    /// and its working copy abandoned, and the workflow's next item is released.
    pub fn triage_done(
        &self,
        heal_id: &str,
        heal_run: &str,
        final_text: &str,
    ) -> Result<Option<TriageOutcome>, String> {
        let outcome = {
            let _guard = self.lock();
            let state = crate::heal::heal_coordinator::State::load(self.store.as_ref())?;
            let Some(heal) = state
                .active
                .values()
                .find(|heal| heal.heal_id == heal_id)
                .cloned()
            else {
                return Ok(None);
            };
            let project = self.project();
            let facts = self
                .seams
                .engine_port
                .run_facts(project, &heal.run)
                .unwrap_or_default();
            let decision = self.decide_triage(&heal, &facts, final_text);
            if decision.outcome == TriageOutcome::Fixing {
                let mut heal = heal;
                heal.cause = Some(decision.cause);
                self.store
                    .commit(&[HealOp::put_heal(active_key(&heal.workflow), heal.to_json())])?;
                return Ok(Some(TriageOutcome::Fixing));
            }
            self.cancel_and_abandon(&heal, heal_run, &decision.cancel_reason);
            // The heal run is kept on the row so the notes of the end can read what it did.
            let mut ended = heal.clone();
            ended.landing = Some(HealLanding {
                heal_run: heal_run.to_string(),
                ..HealLanding::default()
            });
            self.store.commit(&[HealOp::put_heal(
                active_key(&heal.workflow),
                ended.to_json(),
            )])?;
            let now = (self.clock)();
            let mut row = HealLogRow {
                at: now,
                run: heal.run.clone(),
                workflow: heal.workflow.clone(),
                key: heal.key.clone(),
                action: decision.action.clone(),
                class: class_label(&heal),
                cause: decision.cause.clone(),
                cost_usd: self.seams.engine_port.cost_usd(project, heal_run),
                heal_id: Some(heal.heal_id.clone()),
                ..HealLogRow::default()
            };
            let key = log_key(self.next_log_number());
            // The row is written before the engine is told anything, so no action goes unlogged.
            self.store
                .commit(&[HealOp::put_heal(key.clone(), row.to_json())])?;
            let decision = self.act(&heal, decision);
            if row.action != decision.action {
                row.action = decision.action.clone();
                if let Err(error) = self.store.commit(&[HealOp::put_heal(key, row.to_json())]) {
                    log::error!("supervision: correcting the heal row: {error}");
                }
            }
            if let Some(body) = &decision.notice {
                self.notify(vec![InboxAlert {
                    kind: INBOX_KIND,
                    target: format!("run:{}", heal.run),
                    summary: format!("{} is not healed: {body}", heal.workflow),
                    body: format!("{} ({}): {body}", heal.workflow, heal.key),
                    at: now,
                }]);
            }
            decision.outcome
        };
        self.heal_ended(heal_id)?;
        Ok(Some(outcome))
    }

    /// The check of the block and the class rule, before anything is told to the engine.
    fn decide_triage(&self, heal: &ActiveHeal, facts: &RunFacts, final_text: &str) -> Decision {
        let refused = |reason: String, cause: String| Decision {
            todo: Todo::Nothing,
            outcome: TriageOutcome::Refused {
                reason: reason.clone(),
            },
            action: format!("refused: {reason}"),
            cause,
            cancel_reason: format!("refused: {reason}"),
            notice: Some(format!("refused: {reason}")),
        };
        let triage = match parse_triage(final_text) {
            Ok(triage) => triage,
            Err(rejection) => {
                return refused(format!("triage block rejected: {rejection}"), String::new());
            }
        };
        if triage.no_cause() {
            return refused("triage stated no cause".to_string(), triage.cause);
        }
        // A heal of a live run's overrun has no engine failure: its cause counts as a definition
        // cause only when triage quotes the line's snapshot values and names a definition layer.
        if heal.edit_by.is_none()
            && heal.overrun_line.is_some()
            && let Some((refusal, why)) =
                crate::heal::heal_overrun::overrun_triage(heal, &triage.evidence, &triage.layer)
        {
            if refusal {
                return refused(why, triage.cause);
            }
            return Decision {
                todo: Todo::Nothing,
                outcome: TriageOutcome::Person {
                    reason: why.clone(),
                },
                action: format!("person ({why})"),
                cause: triage.cause,
                cancel_reason: format!("overrun: {why}"),
                notice: Some(why),
            };
        }
        let edits =
            heal.edit_by.is_some() || matches!(heal.class, None | Some(FailureClass::Definition));
        if edits {
            return Decision {
                todo: Todo::Nothing,
                outcome: TriageOutcome::Fixing,
                action: "edit".to_string(),
                cause: triage.cause,
                cancel_reason: String::new(),
                notice: None,
            };
        }
        self.non_definition(heal, facts, triage)
    }

    /// The decision for a failure that is not of the definition class: what triage's action
    /// asks for, still to be done by [`Self::act`].
    fn non_definition(&self, heal: &ActiveHeal, facts: &RunFacts, triage: Triage) -> Decision {
        let class = heal.class.map_or("task", FailureClass::label);
        let person = |why: String, cause: String| Decision {
            todo: Todo::Nothing,
            outcome: TriageOutcome::Person {
                reason: why.clone(),
            },
            action: format!("person ({why})"),
            cause,
            cancel_reason: format!("{class} class: {}", triage.action.label()),
            notice: Some(why),
        };
        let parked = facts.prerequisite_only
            && matches!(triage.action, TriageAction::Retry | TriageAction::Revise);
        if parked {
            let why = "skipped: waiting on a prerequisite".to_string();
            return Decision {
                action: why.clone(),
                ..person(why, triage.cause.clone())
            };
        }
        match triage.action {
            TriageAction::Retry => Decision {
                todo: Todo::Retry,
                outcome: TriageOutcome::Retried,
                action: "retry".to_string(),
                cause: triage.cause,
                cancel_reason: format!("{class} class: retry"),
                notice: None,
            },
            TriageAction::Revise if triage.revise_comment.is_some() => Decision {
                todo: Todo::Revise(triage.revise_comment.clone().unwrap_or_default()),
                outcome: TriageOutcome::Revised,
                action: "revise".to_string(),
                cause: triage.cause,
                cancel_reason: format!("{class} class: revise"),
                notice: None,
            },
            TriageAction::Revise => person(
                "revise needs a comment and triage gave none".to_string(),
                triage.cause.clone(),
            ),
            TriageAction::Person | TriageAction::Edit => person(
                format!("{class} failure; the healer edits nothing"),
                triage.cause.clone(),
            ),
        }
    }

    fn cancel_and_abandon(&self, heal: &ActiveHeal, heal_run: &str, reason: &str) {
        let project = self.project();
        if let Err(error) = self.seams.engine_port.cancel(project, heal_run, reason) {
            log::error!("supervision: cancelling heal run {heal_run}: {error}");
        }
        if let Err(error) = self.seams.project.abandon_copy(project, &heal.heal_id) {
            log::error!(
                "supervision: abandoning the working copy of {}: {error}",
                heal.heal_id
            );
        }
    }

    /// Does what `decision` says to the failed run; a refusal of the engine sends the run to the
    /// person instead.
    fn act(&self, heal: &ActiveHeal, mut decision: Decision) -> Decision {
        let project = self.project();
        let result = match &decision.todo {
            Todo::Nothing => return decision,
            Todo::Retry => self
                .seams
                .engine_port
                .retry(project, &heal.run, &heal.key, false),
            Todo::Revise(comment) => self
                .seams
                .engine_port
                .revise(project, &heal.run, &heal.key, comment),
        };
        if let Err(error) = result {
            let why = format!("{} failed: {error}", decision.action);
            decision.outcome = TriageOutcome::Person {
                reason: why.clone(),
            };
            decision.action = format!("person ({why})");
            decision.notice = Some(why);
        }
        decision
    }
}
