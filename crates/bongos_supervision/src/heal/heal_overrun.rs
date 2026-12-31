//! Overrun lines in the heal coordinator: the record of every line, the stop of an overrunning
//! try, the restart of a try on a landed fix, the dismissal of a run, and what `overrun: status`
//! reads.
//!
//! - Every overrun line is a heal log row (action `overrun: line ...`), and so is every stop,
//!   refused stop and dismissal. None of them counts a heal.
//! - A stop needs healing on for the run, `heal.overrun_cancel` on and a hard test (a wait or a
//!   silence): a passed deadline alone stops nothing. The first stop of a task (of a run with no
//!   task) since its last progress uses none of the node's retries; a second stop on the same
//!   cause before progress is not made and the line goes to the person; and at most one stop is
//!   made per `watch.interval_seconds`. The row `overrun/<task or run id>` is written before the
//!   try is stopped, so a restart never gives a second uncounted stop, and a stop that was
//!   carried out (its log row exists) is never repeated.
//! - After an overrun heal's fix landed on a run that is still live, the try is stopped and rerun
//!   on the fix only when the run's pin lacks the fix, the line's test still fires and the lane
//!   may take the commit; otherwise the heal ends "landed" and the fix reaches the lane at its
//!   next job.
//!
//! - The restart stop is exempt from the one-per-interval and same-cause rules, because a landed
//!   fix changes the situation.
//!
//! Only the writer's coordinator exists, so only it stops.

use std::collections::BTreeMap;

use bongos_supervision_model::estimate::dismissed_key;
use bongos_supervision_model::heal::{
    ActiveHeal, HealLogRow, HealRerun, OVERRUN_PREFIX, OverrunStop, active_key, log_key,
    overrun_key,
};
use bongos_supervision_model::overrun::{self, OverrunLine, StopFacts, StopPlan, plan_stop};
use bongos_supervision_model::roll::{LaneCommit, lane_key};
use bongos_supervision_model::router::AlertRow;
use bongos_supervision_model::snapshot::Timestamp;
use bongos_supervision_model::watchers::Target;
use bongos_workflow_model::{FailureClass, FailureReason, NodeKey, StopOptions};
use serde::{Deserialize, Serialize};

use crate::heal::heal_coordinator::{Coordinator, Input, Outcome, State};
use crate::heal::heal_error::HealError;
use crate::heal::heal_landing::HealEnd;
use crate::heal::heal_rerun::RerunCommit;
use crate::heal::heal_seams::RunFacts;
use crate::heal::heal_store::{HEAL_NAMESPACE, HealOp, json_of, json_value};
use crate::router::router_seams::InboxAlert;
use crate::router::router_store::SUPERVISION_NAMESPACE;

const ALERT_PREFIX: &str = "supervision/alert/";

/// The action of a log row that records a stop carried out.
const STOPPED: &str = "overrun: stopped";
/// The action of a log row that records a refused stop.
const STOP_REFUSED: &str = "overrun: stop refused";

/// The row `supervision/overrun/dismissed/<run id>`: who dismissed the run as legitimately long.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dismissal {
    pub by: String,
    pub at: Timestamp,
}

/// What `overrun: status` reads from the rows.
#[derive(Debug, Clone, PartialEq)]
pub struct OverrunStatus {
    /// `heal.overrun_cancel` for the project (its app or project layer).
    pub cancel_on: bool,
    /// The overrun lines and stops in the heal log, newest first.
    pub records: Vec<HealLogRow>,
    /// The stop rows, by task or run id.
    pub stops: BTreeMap<String, OverrunStop>,
}

/// `heal.overrun_cancel` with the project layer over the app layer (`app_cancel`).
pub fn effective_overrun_cancel(
    project: &bongos_supervision_model::bounds::ProjectHeal,
    app_cancel: bool,
) -> bool {
    bongos_supervision_model::bounds::effective(
        None,
        "",
        project,
        &bongos_supervision_model::bounds::AppHeal {
            limits: bongos_supervision_model::bounds::HealLimits {
                overrun_cancel: Some(app_cancel),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .overrun_cancel
    .value
}

impl Coordinator {
    fn overrun_cancel(&self, workflow: &str) -> bool {
        self.seams
            .bounds
            .effective(self.project(), workflow)
            .overrun_cancel
            .value
    }

    /// The stop rows, by task or run id.
    fn overrun_stops(&self) -> Result<BTreeMap<String, OverrunStop>, HealError> {
        Ok(self
            .store
            .scan(HEAL_NAMESPACE, OVERRUN_PREFIX)?
            .into_iter()
            .filter_map(|(key, value)| {
                let id = key.strip_prefix(OVERRUN_PREFIX)?.to_string();
                Some((id, OverrunStop::from_json(json_of(&value)?).ok()?))
            })
            .collect())
    }

    /// Whether the stop of `stop` was carried out or refused: a log row records it. `false`
    /// when the writer stopped between writing the row and stopping the try. A crash after the
    /// try was stopped but before its log row also reads `false`, so a re-firing on the same
    /// cause may then make one more counted stop; that is accepted (it needs a crash in that
    /// window and the line still firing).
    fn stop_recorded(&self, stop: &OverrunStop) -> Result<bool, HealError> {
        Ok(self
            .store
            .scan(HEAL_NAMESPACE, bongos_supervision_model::heal::LOG_PREFIX)?
            .iter()
            .filter_map(|(_, value)| HealLogRow::from_json(json_of(value)?).ok())
            .any(|row| {
                row.run == stop.run
                    && row.at == stop.at
                    && (row.action.starts_with(STOPPED) || row.action.starts_with(STOP_REFUSED))
            }))
    }

    /// Writes one log row of the overrun record (it counts no heal).
    fn overrun_record(
        &self,
        run: &str,
        workflow: &str,
        key: &str,
        action: String,
        at: Timestamp,
    ) -> Result<(), HealError> {
        let row = HealLogRow {
            at,
            run: run.to_string(),
            workflow: workflow.to_string(),
            key: key.to_string(),
            action,
            ..HealLogRow::default()
        };
        self.store.commit(&[HealOp::put_heal(
            log_key(self.next_log_number()),
            row.to_json(),
        )])
    }

    /// An overrun line: recorded, and the try stopped when the stop rules allow it. `Some` when
    /// the line goes no further (to the person); `None` when it goes on as a healer trigger.
    pub(crate) fn overrun_alert(
        &self,
        row: &AlertRow,
        input: &Input<'_>,
        facts: &RunFacts,
        state: &State,
        enabled: bool,
        now: Timestamp,
    ) -> Result<Option<Outcome>, HealError> {
        let Some(line) = overrun::read_line(&input.run, &input.key, &row.line.text) else {
            log::error!(
                "supervision: the overrun line {} of {} names no test",
                input.key,
                input.run
            );
            return Ok(Some(Outcome::Ignored));
        };
        self.overrun_record(
            &input.run,
            &facts.workflow,
            &input.key,
            format!("overrun: line ({})", line.test.cause()),
            now,
        )?;
        let id = facts.task.clone().unwrap_or_else(|| input.run.clone());
        let stops = self.overrun_stops()?;
        let last = stops.get(&id);
        let row_done = match last {
            Some(stop) => self.stop_recorded(stop)?,
            None => false,
        };
        let plan = plan_stop(&StopFacts {
            test: &line.test,
            healing_on: state.healing_on(&input.run, facts, enabled),
            cancel_on: self.overrun_cancel(&facts.workflow),
            row: last,
            row_done,
            progress_at: facts.progress_at,
            last_stop_at: stops.values().map(|stop| stop.at).max(),
            interval_ms: (self.overrun.interval_ms)(),
            now,
        });
        match plan {
            StopPlan::Person(why) => {
                let mut ops = Vec::new();
                let mut notices: Vec<InboxAlert> = Vec::new();
                self.refuse(input, facts, &why, now, &mut ops, &mut notices);
                self.store.commit(&ops)?;
                self.notify(notices);
                Ok(Some(Outcome::Person))
            }
            StopPlan::Stop { uncounted } => {
                let node = line.node.clone().unwrap_or_default();
                let stop = OverrunStop {
                    cause: line.test.cause(),
                    run: input.run.clone(),
                    at: now,
                    uncounted_used: true,
                };
                // The row first: a restart then never gives a second uncounted stop.
                self.store
                    .commit(&[HealOp::put_heal(overrun_key(&id), stop.to_json())])?;
                let result = self.overrun.stops.stop_overrun(
                    self.project(),
                    &input.run,
                    &node,
                    StopOptions {
                        uncounted,
                        hold_retry: false,
                    },
                );
                let action = match result {
                    Ok(()) => format!(
                        "{STOPPED} {node} ({}; {})",
                        if uncounted { "uncounted" } else { "counted" },
                        line.test.cause()
                    ),
                    Err(why) => format!("{STOP_REFUSED}: {why}"),
                };
                self.overrun_record(&input.run, &facts.workflow, &input.key, action, now)?;
                Ok(None)
            }
            StopPlan::NotHard | StopPlan::Off | StopPlan::Interval => Ok(None),
        }
    }

    /// The overrun line of `run_id` that is live (its run still running and its test still
    /// fires), as its key and text; the newest when there are several.
    pub(crate) fn live_overrun_line(
        &self,
        run_id: &str,
        facts: &RunFacts,
    ) -> Result<Option<(String, String)>, HealError> {
        let ended = matches!(
            facts.status,
            Some(
                bongos_workflow::RunStatus::Failed
                    | bongos_workflow::RunStatus::Succeeded
                    | bongos_workflow::RunStatus::Cancelled
            )
        );
        if ended {
            return Ok(None);
        }
        let mut newest: Option<(u64, String, String)> = None;
        for (_, value) in self.store.scan(SUPERVISION_NAMESPACE, ALERT_PREFIX)? {
            let Some(row) = json_of(&value).and_then(|json| AlertRow::from_json(json).ok()) else {
                continue;
            };
            let line = &row.line;
            if line.watcher != overrun::WATCHER || line.target != Target::Run(run_id.to_string()) {
                continue;
            }
            // Alert rows never clear: only a line whose test still fires is live.
            if !self.overrun.firing.fires(self.project(), run_id, &line.key) {
                continue;
            }
            if newest.as_ref().is_none_or(|(seq, _, _)| line.seq > *seq) {
                newest = Some((line.seq, line.key.clone(), line.text.clone()));
            }
        }
        Ok(newest.map(|(_, key, text)| (key, text)))
    }

    /// `overrun: dismiss` by `person`: the run raises no further deadline line (the hard tests
    /// stay), and if it succeeds the estimate's history counts it. Writes the row and its log row
    /// in one transaction.
    pub fn dismiss_overrun(&self, run_id: &str, person: &str) -> Result<(), String> {
        if person.trim().is_empty() {
            return Err("only a person dismisses an overrun".into());
        }
        let _guard = self.lock();
        let now = (self.clock)();
        let workflow = self
            .seams
            .runs
            .facts(self.project(), run_id)
            .map(|facts| facts.workflow)
            .unwrap_or_default();
        let dismissal = Dismissal {
            by: person.to_string(),
            at: now,
        };
        let row = HealLogRow {
            at: now,
            run: run_id.to_string(),
            workflow,
            key: overrun::job_key(run_id),
            action: format!("overrun: dismissed by {person}"),
            ..HealLogRow::default()
        };
        Ok(self.store.commit(&[
            HealOp::Put {
                namespace: SUPERVISION_NAMESPACE,
                key: dismissed_key(run_id),
                value: json_value(serde_json::to_string(&dismissal).unwrap_or_default()),
            },
            HealOp::put_heal(log_key(self.next_log_number()), row.to_json()),
        ])?)
    }

    /// What `overrun: status` reads from the rows: whether stops are on, the recent overrun
    /// records and the stop rows.
    pub fn overrun_status(&self, workflow: &str) -> Result<OverrunStatus, String> {
        let mut records: Vec<(u64, HealLogRow)> = self
            .store
            .scan(HEAL_NAMESPACE, bongos_supervision_model::heal::LOG_PREFIX)?
            .iter()
            .filter_map(|(key, value)| {
                let n = key.rsplit('/').next()?.parse::<u64>().ok()?;
                Some((n, HealLogRow::from_json(json_of(value)?).ok()?))
            })
            .filter(|(_, row)| row.is_overrun_record())
            .collect();
        records.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
        Ok(OverrunStatus {
            cancel_on: self.overrun_cancel(workflow),
            records: records.into_iter().map(|(_, row)| row).collect(),
            stops: self.overrun_stops()?,
        })
    }

    /// The fix of the overrun heal `heal` landed as `landed` while its run is live: the restart
    /// rule, else the heal ends "landed". Called with the pass lock held.
    pub(crate) fn overrun_landed(
        &self,
        heal: &ActiveHeal,
        change_id: &str,
        landed: &str,
        facts: &RunFacts,
    ) -> Result<HealEnd, HealError> {
        let project = self.project();
        let landed_only = |why: &str| -> Result<HealEnd, HealError> {
            log::info!(
                "supervision: {} landed {landed} for run {} and restarts nothing: {why}",
                heal.heal_id,
                heal.run
            );
            self.end_row(heal, "landed", Some(change_id), Some(landed.to_string()))?;
            Ok(HealEnd::Landed {
                commit: landed.to_string(),
            })
        };
        let line: Option<OverrunLine> = heal
            .overrun_line
            .as_deref()
            .and_then(|text| overrun::read_line(&heal.run, &heal.key, text));
        let Some(line) = line else {
            return landed_only("its line names no test");
        };
        let Some(node) = line.node.clone().filter(|_| line.test.is_hard()) else {
            return landed_only("a passed deadline alone stops nothing");
        };
        let state = State::load(self.store.as_ref())?;
        let enabled = self
            .seams
            .bounds
            .effective(project, &facts.workflow)
            .enabled
            .value;
        if !state.healing_on(&heal.run, facts, enabled) || !self.overrun_cancel(&facts.workflow) {
            return landed_only("stops are off (healing or heal.overrun_cancel)");
        }
        let Some(pin) = facts.definition_commit.as_deref() else {
            return landed_only("the run's pin is not known");
        };
        if self.seams.roll.includes(project, pin, landed) {
            return landed_only("the run's pin has the fix");
        }
        if !self.overrun.firing.fires(project, &heal.run, &heal.key) {
            return landed_only("the line's test no longer fires");
        }
        let commit = match self
            .seams
            .roll
            .commit_for_rerun(project, facts.lane.as_deref())
        {
            RerunCommit::Use(commit) if self.seams.roll.includes(project, &commit, landed) => {
                commit
            }
            RerunCommit::Use(commit) => {
                return landed_only(&format!("its lane may take only {commit} for now"));
            }
            RerunCommit::Wait(why) => return landed_only(&why),
        };
        let Ok(key) = node.parse::<NodeKey>() else {
            return landed_only(&format!("{node} is not a node key"));
        };
        let now = (self.clock)();
        let id = facts.task.clone().unwrap_or_else(|| heal.run.clone());
        let previous = self.overrun_stops()?.remove(&id);
        let fresh = previous
            .as_ref()
            .is_none_or(|row| facts.progress_at.is_some_and(|at| at > row.at));
        let uncounted = fresh || previous.as_ref().is_some_and(|row| !row.uncounted_used);
        let stop = OverrunStop {
            cause: line.test.cause(),
            run: heal.run.clone(),
            at: now,
            uncounted_used: true,
        };
        // One transaction, before the try is stopped: the stop row, and for a lane job its new
        // commit in the roll row and the lanes' record. A refusal leaves the try running.
        let mut ops = vec![HealOp::put_heal(overrun_key(&id), stop.to_json())];
        if let Some(lane) = &facts.lane {
            ops.push(HealOp::put_roll(
                lane_key(lane),
                LaneCommit {
                    commit: commit.clone(),
                    run: heal.run.clone(),
                    at: now,
                }
                .to_json(),
            ));
            ops.push(HealOp::SetJobCommit {
                lane: lane.clone(),
                run: heal.run.clone(),
                commit: commit.clone(),
            });
        }
        if let Err(error) = self.store.commit(&ops) {
            return landed_only(&format!("the lane's commit was not recorded: {error}"));
        }
        let stopped = self.overrun.stops.stop_overrun(
            project,
            &heal.run,
            &node,
            StopOptions {
                uncounted,
                hold_retry: true,
            },
        );
        if let Err(why) = stopped {
            // The lane's record then names a commit the run never moved to: harmless, because the
            // lane's record only says which commit its next job may start from, and that commit
            // includes the landed fix.
            self.overrun_record(
                &heal.run,
                &heal.workflow,
                &heal.key,
                format!("{STOP_REFUSED}: {why}"),
                now,
            )?;
            return landed_only("the stop was refused");
        }
        self.overrun_record(
            &heal.run,
            &heal.workflow,
            &heal.key,
            format!(
                "{STOPPED} {node} ({}; {}) to rerun it on {commit}",
                if uncounted { "uncounted" } else { "counted" },
                line.test.cause()
            ),
            now,
        )?;
        let failure_key = bongos_workflow_model::same_failure_key(
            FailureReason::Overrun,
            FailureClass::Task,
            Some(&key),
        );
        if let Err(refusal) =
            self.seams
                .rerun
                .retry_fresh_at(project, &heal.run, &failure_key, &commit)
        {
            let why = format!("escalated: the rerun was refused: {}", refusal.reason);
            let row = self.end_row(heal, &why, Some(change_id), Some(landed.to_string()))?;
            self.tell_person_row(heal, "the rerun was refused", &row, "");
            return Ok(HealEnd::Escalated {
                why,
                change_id: Some(change_id.to_string()),
            });
        }
        let mut active = heal.clone();
        let mut landing = active.landing.clone().unwrap_or_default();
        landing.decisions.push(format!("restart on {commit}"));
        active.landing = Some(landing);
        active.rerun = Some(HealRerun {
            landed: landed.to_string(),
            commit: commit.clone(),
            lane: facts.lane.clone(),
            at: now,
        });
        self.store.commit(&[HealOp::put_heal(
            active_key(&active.workflow),
            active.to_json(),
        )])?;
        Ok(HealEnd::Rerunning { commit })
    }
}

/// Whether an overrun heal's triage counts: `None` when it does (a definition layer and a
/// quoted snapshot value); otherwise why not, and whether it is a refusal (nothing quoted) or
/// goes to the person (another layer).
pub(crate) fn overrun_triage(
    heal: &ActiveHeal,
    evidence: &[String],
    layer: &str,
) -> Option<(bool, String)> {
    let text = heal.overrun_line.as_deref()?;
    let values = overrun::read_line(&heal.run, &heal.key, text)
        .map(|line| line.values)
        .unwrap_or_default();
    if !overrun::quotes_values(evidence, &values) {
        return Some((
            true,
            "triage quoted none of the overrun line's snapshot values".to_string(),
        ));
    }
    if bongos_supervision_model::triage::is_definition_layer(layer) {
        return None;
    }
    Some((
        false,
        format!("the overrun's cause is in the {layer} layer; the healer edits nothing"),
    ))
}

/// The brief's overrun section of `heal`, when it is an overrun heal.
pub fn overrun_brief(heal: &ActiveHeal) -> Option<bongos_supervision_model::brief::OverrunBrief> {
    let text = heal.overrun_line.clone()?;
    let values = overrun::read_line(&heal.run, &heal.key, &text)
        .map(|line| line.values)
        .unwrap_or_default();
    Some(bongos_supervision_model::brief::OverrunBrief { text, values })
}
