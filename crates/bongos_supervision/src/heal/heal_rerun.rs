//! Rerun, verify and wall time: what the heal coordinator does once a heal's fix landed, and
//! when a heal runs past its `timeout_minutes`.
//!
//! - Rerun: with `rerun` on, the coordinator asks [`HealRoll::commit_for_rerun`] which commit the
//!   run's lane may take now (a hand-started run takes master). When that commit includes the
//!   fix, the failed node is rerun on it with the definition read fresh
//!   ([`HealRerunEngine::retry_fresh_at`]). For a lane job the lane's new commit is recorded in
//!   one writer transaction twice: the roll row `lane/<lane id>` and the lanes' own record of the
//!   job ([`HealOp::SetJobCommit`]). A refused rerun (the new graph drops a completed node) ends
//!   the heal with the reason and a `workflow: restart` offer for the person. With `rerun` off
//!   the heal ends "landed" and nothing reruns.
//! - `AwaitingRollout`: when the lane may not take the fix yet, the heal ends and leaves the roll
//!   row `rerun/<run id>` for the rollout that applies the fix.
//! - Verify: the rerun's success ends the heal "healed" and resets the job's same-key streak; its
//!   failure ends the heal and is decided as a new trigger (see the coordinator).
//! - Wall time: a heal past `timeout_minutes` (counted from its start until its fix lands; the
//!   rerun is the job's own time) has its run cancelled, its working copy kept and listed (row
//!   `kept/<heal id>`), and goes to the person; ending it shows every alert it muted again.
//!
//! Every end releases the workflow's queue, and with the heal's row gone its wall-time timer
//! stops: [`Coordinator::next_deadline`] is the timer, read from the rows.

use bongos_supervision_model::heal::{
    ActiveHeal, HealRerun, KeptCopy, STREAK_PREFIX, active_key, kept_key, streak_key,
};
use bongos_supervision_model::roll::{LaneCommit, RerunRow, lane_key, rerun_key};
use bongos_supervision_model::snapshot::Timestamp;

use crate::heal::heal_coordinator::{Coordinator, State};
use crate::heal::heal_error::HealError;
use crate::heal::heal_landing::HealEnd;
use crate::heal::heal_store::HealOp;

/// The commit a lane may take now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RerunCommit {
    /// The lane may take this commit.
    Use(String),
    /// The lane may not take a newer commit yet; why.
    Wait(String),
}

/// The roll coordinator's answer for a rerun (see `roll_coordinator`).
pub trait HealRoll: Send + Sync {
    /// The commit the job of `lane` may be rerun on now; `None` for a hand-started run, which
    /// takes master.
    fn commit_for_rerun(&self, project: &str, lane: Option<&str>) -> RerunCommit;
    /// Whether `commit` includes the commit `landed` (it is `landed` or comes after it).
    fn includes(&self, project: &str, commit: &str, landed: &str) -> bool;
}

/// Why the engine refused a rerun.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryRefusal {
    pub reason: String,
    /// The refusal is the new graph dropping a completed node: a restart is offered.
    pub restart: bool,
}

/// The engine's rerun of a failed node.
pub trait HealRerunEngine: Send + Sync {
    /// Reruns the failed node of `run` whose failure has the same-failure key `failure_key`,
    /// with the definition read fresh at `commit` (which the attempt records). The engine
    /// refuses a run that is not Failed.
    fn retry_fresh_at(
        &self,
        project: &str,
        run: &str,
        failure_key: &str,
        commit: &str,
    ) -> Result<(), RetryRefusal>;
}

/// No engine: every rerun is refused, so a heal that reaches it goes to the person.
pub struct NoRerunEngine;

impl HealRerunEngine for NoRerunEngine {
    fn retry_fresh_at(&self, _: &str, run: &str, _: &str, _: &str) -> Result<(), RetryRefusal> {
        Err(RetryRefusal {
            reason: format!("rerunning {run} is not available"),
            restart: false,
        })
    }
}

/// What the person is offered when a rerun is refused for a dropped node.
pub const RESTART_OFFER: &str = "restart the run instead (workflow: restart)";

impl Coordinator {
    fn rerun_on(&self, workflow: &str) -> bool {
        self.seams
            .bounds
            .effective(self.project(), workflow)
            .rerun
            .value
    }

    fn timeout_minutes(&self, workflow: &str) -> u32 {
        self.seams
            .bounds
            .effective(self.project(), workflow)
            .timeout_minutes
            .value
    }

    /// The fix of `heal` (change `change_id`) landed as `landed`: the failed node reruns, the
    /// heal waits for the rollout, or (with `rerun` off) the heal ends "landed". Called with the
    /// pass lock held, after the landing was recorded on the heal's row.
    pub(crate) fn rerun_landed(
        &self,
        heal: &ActiveHeal,
        change_id: &str,
        landed: &str,
    ) -> Result<HealEnd, HealError> {
        let project = self.project();
        if !self.rerun_on(&heal.workflow) {
            self.end_row(heal, "landed", Some(change_id), Some(landed.to_string()))?;
            return Ok(HealEnd::Landed {
                commit: landed.to_string(),
            });
        }
        let facts = self.seams.runs.facts(project, &heal.run);
        let failed = facts
            .as_ref()
            .is_some_and(|facts| facts.status == Some(bongos_workflow::RunStatus::Failed));
        if heal.overrun_line.is_some()
            && !failed
            && let Some(facts) = &facts
        {
            // A live run has no failed node to rerun: the restart rule decides.
            return self.overrun_landed(heal, change_id, landed, facts);
        }
        // An overrun heal whose run failed meanwhile reruns the node its failure names.
        let failure_key = match (&heal.overrun_line, &facts) {
            (Some(_), Some(facts)) => facts.failure_key.clone().unwrap_or(heal.key.clone()),
            _ => heal.key.clone(),
        };
        let lane = facts.and_then(|facts| facts.lane);
        let commit = match self.seams.roll.commit_for_rerun(project, lane.as_deref()) {
            RerunCommit::Use(commit) if self.seams.roll.includes(project, &commit, landed) => {
                commit
            }
            RerunCommit::Use(commit) => {
                let why = format!("its lane may take only {commit} for now");
                return self.awaiting_rollout(heal, change_id, landed, &why);
            }
            RerunCommit::Wait(why) => {
                return self.awaiting_rollout(heal, change_id, landed, &why);
            }
        };
        if let Err(refusal) =
            self.seams
                .rerun
                .retry_fresh_at(project, &heal.run, &failure_key, &commit)
        {
            let why = format!("escalated: the rerun was refused: {}", refusal.reason);
            let row = self.end_row(heal, &why, Some(change_id), Some(landed.to_string()))?;
            let offer = if refusal.restart {
                format!("; {RESTART_OFFER}")
            } else {
                String::new()
            };
            self.tell_person_row(heal, "the rerun was refused", &row, &offer);
            return Ok(HealEnd::Escalated {
                why,
                change_id: Some(change_id.to_string()),
            });
        }
        let now = (self.clock)();
        let mut active = heal.clone();
        let mut landing = active.landing.clone().unwrap_or_default();
        landing.decisions.push(format!("rerun on {commit}"));
        active.landing = Some(landing.clone());
        active.rerun = Some(HealRerun {
            landed: landed.to_string(),
            commit: commit.clone(),
            lane: lane.clone(),
            at: now,
        });
        let mut ops = vec![HealOp::put_heal(
            active_key(&active.workflow),
            active.to_json(),
        )];
        if let Some(lane) = &lane {
            // One transaction: the roll row and the lanes' record never disagree.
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
            let Some(lane) = lane else {
                return Err(error);
            };
            // The lane's record refused the commit (its job is another run): neither lane row
            // is written; the rerun goes on and is verified.
            log::error!(
                "supervision: recording {commit} for lane {lane} of {}: {error}",
                heal.run
            );
            landing
                .decisions
                .push(format!("lane {lane} records no new commit: {error}"));
            active.landing = Some(landing);
            self.store.commit(&[HealOp::put_heal(
                active_key(&active.workflow),
                active.to_json(),
            )])?;
            self.tell_person(
                heal,
                "the lane's commit was not recorded",
                format!(
                    "the rerun runs on {commit}, but lane {lane} records no new commit: {error}"
                ),
            );
        }
        Ok(HealEnd::Rerunning { commit })
    }

    /// Ends `heal` as `AwaitingRollout`: its row `rerun/<run id>` is left, in the same
    /// transaction as its log row, for the rollout that applies `landed`.
    fn awaiting_rollout(
        &self,
        heal: &ActiveHeal,
        change_id: &str,
        landed: &str,
        why: &str,
    ) -> Result<HealEnd, HealError> {
        let outcome = format!("awaiting rollout: {why}");
        let (op, _) = self.end_row_op(heal, &outcome, Some(change_id), Some(landed.to_string()));
        let row = RerunRow {
            run: heal.run.clone(),
            key: heal.key.clone(),
            heal_id: heal.heal_id.clone(),
            commit: landed.to_string(),
        };
        self.store
            .commit(&[HealOp::put_roll(rerun_key(&heal.run), row.to_json()), op])?;
        Ok(HealEnd::AwaitingRollout {
            commit: landed.to_string(),
        })
    }

    /// The run `run_id` succeeded. When it is the rerun of a heal's landed fix, the heal ends
    /// "healed" and its job's same-key streak is reset. `None` when no heal verifies the run.
    pub fn run_succeeded(&self, run_id: &str) -> Result<Option<HealEnd>, String> {
        if !(self.seams.enabled)() {
            return Ok(None);
        }
        let _guard = self.lock();
        let state = State::load(self.store.as_ref())?;
        let Some(heal) = state
            .active
            .values()
            .find(|heal| heal.run == run_id && heal.rerun.is_some())
            .cloned()
        else {
            return Ok(None);
        };
        let rerun = heal.rerun.clone().unwrap_or_default();
        let change_id = heal
            .landing
            .as_ref()
            .map(|landing| landing.change_id.clone())
            .filter(|id| !id.is_empty());
        let (op, _) = self.end_row_op(
            &heal,
            "healed",
            change_id.as_deref(),
            Some(rerun.commit.clone()),
        );
        let mut ops = vec![op];
        let streak = streak_key(&heal.job);
        if self
            .store
            .scan(crate::heal::heal_store::HEAL_NAMESPACE, STREAK_PREFIX)?
            .iter()
            .any(|(key, _)| *key == streak)
        {
            ops.push(HealOp::delete_heal(streak));
        }
        self.store.commit(&ops)?;
        self.heal_ended_locked(&heal.heal_id)?;
        Ok(Some(HealEnd::Healed {
            commit: rerun.commit,
        }))
    }

    /// The engine refused the rerun of `run_id` after it was recorded (the rerun is asked of the
    /// engine on another thread): the heal verifying it ends escalated, as a refusal at once
    /// would have, with the restart offer when `restart`. `None` when no heal verifies the run.
    pub fn rerun_refused(
        &self,
        run_id: &str,
        reason: &str,
        restart: bool,
    ) -> Result<Option<HealEnd>, String> {
        let _guard = self.lock();
        let state = State::load(self.store.as_ref())?;
        let Some(heal) = state
            .active
            .values()
            .find(|heal| heal.run == run_id && heal.rerun.is_some())
            .cloned()
        else {
            return Ok(None);
        };
        let landed = heal.rerun.as_ref().map(|rerun| rerun.landed.clone());
        let change_id = heal
            .landing
            .as_ref()
            .map(|landing| landing.change_id.clone())
            .filter(|id| !id.is_empty());
        let why = format!("escalated: the rerun was refused: {reason}");
        let row = self.end_row(&heal, &why, change_id.as_deref(), landed)?;
        let offer = if restart {
            format!("; {RESTART_OFFER}")
        } else {
            String::new()
        };
        self.tell_person_row(&heal, "the rerun was refused", &row, &offer);
        self.heal_ended_locked(&heal.heal_id)?;
        Ok(Some(HealEnd::Escalated { why, change_id }))
    }

    /// When the earliest wall time of the heals in progress runs out; `None` with none to time.
    /// The application's timer sleeps until it, then runs [`Self::wall_time_pass`].
    pub fn next_deadline(&self) -> Result<Option<Timestamp>, String> {
        let state = State::load(self.store.as_ref())?;
        Ok(state
            .active
            .values()
            .filter(|heal| heal.rerun.is_none())
            .map(|heal| self.deadline(heal))
            .min())
    }

    fn deadline(&self, heal: &ActiveHeal) -> Timestamp {
        heal.started_at + Timestamp::from(self.timeout_minutes(&heal.workflow)) * 60_000
    }

    /// Ends every heal past its wall time: its run is cancelled, its working copy is kept and
    /// listed, the run goes to the person, and the alerts it muted are shown again. The heals
    /// ended, by id.
    pub fn wall_time_pass(&self) -> Result<Vec<(String, HealEnd)>, String> {
        if !(self.seams.enabled)() {
            return Ok(Vec::new());
        }
        let _guard = self.lock();
        let now = (self.clock)();
        let expired: Vec<ActiveHeal> = State::load(self.store.as_ref())?
            .active
            .into_values()
            .filter(|heal| heal.rerun.is_none() && self.deadline(heal) <= now)
            .collect();
        let mut ends = Vec::new();
        for heal in expired {
            let end = self.time_out(&heal, now)?;
            ends.push((heal.heal_id.clone(), end));
        }
        Ok(ends)
    }

    fn time_out(&self, heal: &ActiveHeal, now: Timestamp) -> Result<HealEnd, String> {
        let project = self.project();
        let minutes = self.timeout_minutes(&heal.workflow);
        let heal_run = heal
            .landing
            .as_ref()
            .map(|landing| landing.heal_run.clone())
            .filter(|run| !run.is_empty())
            .or_else(|| self.seams.landing.heal_run_of(project, &heal.heal_id));
        if let Some(heal_run) = &heal_run
            && let Err(error) = self.seams.engine.cancel(
                project,
                heal_run,
                &format!("the heal ran past its wall time of {minutes} minutes"),
            )
        {
            log::error!(
                "supervision: cancelling heal run {heal_run} of {}: {error}",
                heal.heal_id
            );
        }
        let working_copy = heal.heal_id.clone();
        let why = format!("timed out after {minutes} minutes; working copy {working_copy} kept");
        let change_id = heal
            .landing
            .as_ref()
            .map(|landing| landing.change_id.clone())
            .filter(|id| !id.is_empty());
        let (op, row) = self.end_row_op(heal, &why, change_id.as_deref(), None);
        let kept = KeptCopy {
            heal_id: heal.heal_id.clone(),
            working_copy: working_copy.clone(),
            workflow: heal.workflow.clone(),
            run: heal.run.clone(),
            why: format!("the heal ran past its wall time of {minutes} minutes"),
            at: now,
        };
        self.store.commit(&[
            HealOp::put_heal(kept_key(&heal.heal_id), kept.to_json()),
            op,
        ])?;
        self.tell_person_row(
            heal,
            "the heal ran out of time",
            &row,
            &format!("; its working copy {working_copy} is kept for you"),
        );
        self.heal_ended_locked(&heal.heal_id)?;
        Ok(HealEnd::TimedOut { working_copy })
    }
}
