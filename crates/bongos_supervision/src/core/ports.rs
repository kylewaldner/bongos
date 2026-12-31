//! The two capability ports of supervision: what heal and roll ask of a project
//! ([`ProjectPort`]) and of the workflow engine and the lanes ([`EnginePort`]). They return the
//! typed errors [`HealError`] and [`RollError`]. Each method mirrors a seam the coordinators
//! use today, which moves onto the port in a later change; the shared fakes are
//! `test_support::FakeProject` and `test_support::FakeEngine`.
//!
//! Time is not a port: a coordinator holds an `Arc<dyn Clock>` of `bongos_core::time::Clock`
//! (re-exported by `test_support`), and values stay `Timestamp` arguments.
//!
//! The values the methods carry live here too, so heal and roll both reach them through `core`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bongos_hosted_model::healing::{Filed, StopFacts, StopFired};
use bongos_lanes::DispatcherRecord;
use bongos_project_repo_model::ChangeMeta;
use bongos_supervision_model::FileSet;
use bongos_supervision_model::bounds::EffectiveHeal;
use bongos_supervision_model::brief::BriefInput;
use bongos_supervision_model::heal::ActiveHeal;
use bongos_supervision_model::heal_run::TestsReport;
use bongos_supervision_model::protected::ProtectedSection;
use bongos_supervision_model::roll::{RerunRow, StopRow};
use bongos_supervision_model::router::AlertRow;
use bongos_supervision_model::snapshot::Timestamp;
use bongos_unattended_model::ledger::JobRow;
use bongos_unattended_model::routing::RoutingTable;
use bongos_work_model::Author;
use bongos_workflow::StartRequest;
use bongos_workflow_model::{PassLimit, RunState, StopOptions, UnattendedChoice};
use gpui::App;

use crate::core::heal_error::HealError;
use crate::core::rerun::{RerunCommit, RetryRefusal};
use crate::core::roll_error::RollError;
use crate::core::run_facts::RunFacts;

/// A project's bound on the heals of a stop, shared by the passes of its coordinator.
pub(crate) type SharedHealBudget =
    Arc<Mutex<Box<dyn bongos_hosted_model::healing::HealBudget + Send>>>;

/// One commit of master, in landing order (`seq` from 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Landing {
    pub seq: u64,
    pub commit: String,
    /// Empty for a commit that is not a landing.
    pub change_id: String,
    pub subject: String,
}

/// What the classification reads of one landing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LandingDetails {
    /// The commit message, whose trailers carry the author and the mark.
    pub message: String,
    /// The changed files, relative to the definitions folder.
    pub files: Vec<String>,
    /// The changed files, the compatibility declaration and every workflow definition, before
    /// and after the change.
    pub before: FileSet,
    pub after: FileSet,
    pub landed_at: Timestamp,
}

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
    /// The digest of the change's files now (`heal_rows::change_digest`).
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

/// One working copy of the healer, as the project's changes list it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HealerCopy {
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

/// A heal run's working copy committed by its check: the commit, and the definitions on master
/// and in the commit (paths relative to `definitions/`).
#[derive(Debug, Clone, Default)]
pub(crate) struct CheckTrees {
    pub commit: String,
    pub master: FileSet,
    pub change: FileSet,
}

/// What the check of a heal run reads of the project.
#[derive(Debug, Clone)]
pub(crate) struct CheckContext {
    /// The protected section (built in, with the project's additions).
    pub section: ProtectedSection,
    /// The folder (under `workflows/`) of the healed workflow, when it is known.
    pub healed: Option<String>,
    /// The routing table's path relative to `definitions/`, when it is inside it.
    pub routing_table: Option<String>,
    /// The shared-state globs of the compatibility declaration.
    pub shared: Vec<String>,
}

/// What a run's claimed queue item says about the run, for the repair rules of the heal guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RepairClaim {
    /// The run claims no queue item.
    NoClaim,
    /// The run claims an item that is not a repair.
    Plain,
    /// The run claims a repair item.
    Repair,
    /// The run's claim cannot be read; treated as a repair (fail closed).
    Unreadable,
}

impl RepairClaim {
    /// Whether the repair rules apply to a run with this claim.
    pub fn is_guarded(self) -> bool {
        matches!(self, Self::Repair | Self::Unreadable)
    }
}

/// The failure a heal is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HealFailure {
    /// The failure as the triage node reads it.
    pub text: String,
    /// The failed node is a program node.
    pub program_node: bool,
    /// The folder of the healed definition when it comes from the shipped or the user-level
    /// layer: the heal copies it into the working copy's `workflows/` first, so the fix edits a
    /// project override (the shipped and user-level files are never edited).
    pub override_from: Option<PathBuf>,
}

/// What heal and roll ask of a project: one per project handle, called from any thread.
#[allow(dead_code, reason = "the seams move onto the port in later changes")]
pub trait ProjectPort: Send + Sync {
    // Repository lookups (the roll's master).

    /// The verified commit; `None` before there is one.
    fn master(&self, project: &str) -> Option<String>;
    /// Every commit landed on master, oldest first.
    fn landings(&self, project: &str) -> Result<Vec<Landing>, RollError>;
    /// What the classification reads of `landing`.
    fn details(&self, project: &str, landing: &Landing) -> Result<LandingDetails, RollError>;

    // Working copies.

    /// A working copy called `name` of `project`, authored by `author`; its path.
    fn create_copy(&self, project: &str, name: &str, author: &Author)
    -> Result<PathBuf, HealError>;
    /// Abandons the working copy `name`: its changes are dropped. A copy that is gone already
    /// fails with [`HealError::NoWorkingCopy`].
    fn abandon_copy(&self, project: &str, name: &str) -> Result<(), HealError>;
    /// Writes `file` into the files of the heal run made for the copy `name`; never part of the
    /// working copy's changes.
    fn put_run_file(
        &self,
        project: &str,
        name: &str,
        file: &str,
        text: &str,
    ) -> Result<(), HealError>;

    // Recovery at a restart.

    /// The open changes authored by the healer, with whether each worktree is clean and how
    /// many commits it has beyond its base.
    fn open_healer_copies(&self, project: &str) -> Result<Vec<HealerCopy>, HealError>;
    /// The open healer change `change_id` as it is now; `None` when it is no longer open.
    fn healer_copy(&self, project: &str, change_id: &str) -> Result<Option<HealerCopy>, HealError>;
    /// The working copy of the healer change `change_id` as it is now, whatever the change's
    /// state; `None` once the working copy is gone.
    fn change_copy(&self, project: &str, change_id: &str) -> Result<Option<HealerCopy>, HealError>;
    /// Abandons the change `change_id`, which removes its working copy. A change that is gone
    /// already fails with [`HealError::NoWorkingCopy`].
    fn abandon_change(&self, project: &str, change_id: &str) -> Result<(), HealError>;

    // Landing.

    /// The replayed state of the heal run `heal_run`.
    fn heal_run(&self, project: &str, heal_run: &str) -> Result<HealRunRecord, HealError>;
    /// The change of heal `heal_id`'s working copy.
    fn heal_change(&self, project: &str, heal_id: &str) -> Result<HealChange, HealError>;
    /// Requests landing of `change_id` with `meta`.
    fn land(&self, project: &str, change_id: &str, meta: ChangeMeta) -> Result<(), HealError>;
    /// The change's state now; `None` when it is unknown.
    fn change_now(&self, project: &str, change_id: &str) -> Option<ChangeNow>;
    /// Whether the landing of the `Requested` change `change_id` has stopped; `false` when
    /// unknown.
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
    /// The heal run of heal `heal_id` that is going, if any.
    fn heal_run_of(&self, project: &str, heal_id: &str) -> Option<String>;

    // Definitions.

    /// The effective `[heal]` bounds of `workflow` (definition, project and app layers settled).
    fn effective_heal(&self, project: &str, workflow: &str) -> EffectiveHeal;
    /// Flips `[heal] enabled` of `workflow`; the new value.
    fn toggle_heal(&self, project: &str, workflow: &str) -> Result<bool, HealError>;
    /// The failure of the run `heal` was admitted for.
    fn failure(&self, project: &str, heal: &ActiveHeal) -> HealFailure;
    /// Whether the project runs unattended, and who decided it.
    fn unattended(&self, project: &str) -> UnattendedChoice;
    /// The app's `unattended.max_fix_rounds`, when it is known.
    fn max_fix_rounds(&self, project: &str) -> Option<u32>;

    // Notes.

    /// The text of the file `path` (relative to `definitions/`) on master; `None` when master
    /// has none.
    fn master_notes(&self, project: &str, path: &str) -> Result<Option<String>, HealError>;
    /// Appends `text` to the failure detail of `run`.
    fn attach_to_failure(&self, project: &str, run: &str, text: &str) -> Result<(), HealError>;

    // The hand-off.

    /// Gathers the project's state, writes the hand-off on behalf of the `hand_off` host command
    /// and returns its path; [`HealError::NoHandOffWriter`] where nothing writes hand-offs.
    fn write_hand_off(&self, project: &str) -> Result<PathBuf, HealError>;

    // Briefs.

    /// What the brief of `heal` is made of.
    fn brief_input(&self, project: &str, heal: &ActiveHeal) -> BriefInput;

    // Routing tables.

    /// The routing table; `None` when the project has none.
    fn routing_table(&self, project: &str) -> Option<RoutingTable>;
    /// Whether `runner` can enforce workflow policy.
    fn runner_enforces_policy(&self, project: &str, runner: &str) -> bool;

    // The fix queue filer.

    /// The fix queue's name while self-healing is on for `project`; `None` while it is off.
    fn fix_queue(&self, project: &str) -> Option<String>;
    /// The bound on the heals of a stop kept with its fix-queue item, so every engine counts the
    /// same heals (`[self_healing]` of the project's hosted settings): the budget heals of
    /// `project` begin through; `None` while self-healing is off or its queue is not ready, and
    /// the coordinator then bounds heals by its own count only.
    fn heal_budget(&self, project: &str) -> Option<SharedHealBudget>;
    /// The budget the claims of `project`'s heals end through and are swept with: there whenever
    /// its queues can be reached, self-healing on or off, so a claim begun before self-healing
    /// was turned off still ends.
    fn heal_claims(&self, project: &str) -> Option<SharedHealBudget>;
    /// Files `stop`; a stop filed before with the same signature answers the same item. Blocks
    /// until filed.
    fn file_stop(&self, project: &str, stop: &StopFacts) -> Result<Filed, HealError>;
    /// Fires the project's halt and alert triggers for `stop`; what they pushed.
    fn fire_triggers(&self, project: &str, stop: &StopFacts) -> Result<Vec<StopFired>, HealError>;

    // The flaky queue.

    /// The queue flaky sightings of `project` are filed in, the path an authority token would
    /// ride on; `None` while there is none.
    fn flaky_queue(&self, project: &str) -> Option<String>;

    // The alert router's hand-offs.

    /// Whether healing is on for the run `run_id` of `project`: the effective `[heal] enabled` of
    /// the run's workflow. A run whose workflow cannot be resolved is off, and so is every run
    /// while no healer is installed.
    fn healing_on(&self, project: &str, run_id: &str) -> bool;
    /// Takes an alert the router handed to the healer (healing is on for the run). While no healer
    /// is installed it is only logged.
    fn alert_healer(&self, project: &str, row: &AlertRow);
    /// Takes an alert about the environment: it waits for the environment and wakes nobody. Never
    /// the healer. May be called from a background thread.
    fn alert_environment(&self, project: &str, row: &AlertRow);

    // What the roll tells the healer and a person.

    /// Raises an alert for the healer about `run`: the canary's definition failure, keyed `key`,
    /// with `text`.
    fn roll_alert(&self, project: &str, run: &str, key: &str, text: &str);
    /// A stop-first change asks a person to stop every lane; called once per change.
    fn roll_ask(&self, project: &str, row: &StopRow);
    /// The rollout handled the rerun row `row` of a heal: `note` is
    /// "rerun after rollout: <outcome>".
    fn roll_rerun_note(&self, project: &str, row: &RerunRow, note: &str);
    /// The rollout of the agreed ask `row` waits: its `note` says why. Called once per wait.
    fn roll_waiting(&self, project: &str, row: &StopRow);
}

/// What heal and roll ask of the workflow engine and the lanes, called from any thread unless a
/// method takes the app.
#[allow(dead_code, reason = "the seams move onto the port in later changes")]
pub trait EnginePort: Send + Sync {
    // Runs.

    /// Starts `request` in `project` (the engine, on its own thread); the id of the run.
    fn start(&self, project: &str, request: StartRequest) -> Result<String, HealError>;
    /// Starts the heal run of `heal`: its request and working copy are made here, the run starts
    /// on the main thread, and a start the engine refuses ends the heal. An error is a refusal
    /// to start: the coordinator logs it and does not count the heal as started.
    fn start_heal(&self, project: &str, heal: &ActiveHeal) -> Result<(), HealError>;
    /// Starts `request` on the main thread; the id of the run.
    fn start_on_main(&self, request: StartRequest, cx: &mut App) -> Result<String, HealError>;
    /// Cancels the run `run` with `reason`. Cancelling a run that has ended is not an error.
    fn cancel(&self, project: &str, run: &str, reason: &str) -> Result<(), HealError>;
    /// Retries the failed node of `run` at `key` (`fresh_session` starts it without the session
    /// of the failed try).
    fn retry(
        &self,
        project: &str,
        run: &str,
        key: &str,
        fresh_session: bool,
    ) -> Result<(), HealError>;
    /// Revises the person's last answer of `run` at `key` with `comment`.
    fn revise(&self, project: &str, run: &str, key: &str, comment: &str) -> Result<(), HealError>;
    /// What the ledger records the run `run` cost, in US dollars.
    fn cost_usd(&self, project: &str, run: &str) -> f64;
    /// Sets the heal count of `job` in the ledger.
    fn set_heals(&self, project: &str, job: &str, heals: u32) -> Result<(), HealError>;
    /// The ledger's job rows, every lane's.
    fn job_history(&self, project: &str) -> Result<Vec<JobRow>, HealError>;

    // Stopping tries.

    /// Stops the try of `node_key` (as `work#1` reads) of `run_id` as `Stalled`.
    fn stop_stalled(&self, project: &str, run_id: &str, node_key: &str) -> Result<(), HealError>;
    /// Stops the try of `node_key` of `run_id` as `Overrun`, with `stop`. An error is a refusal:
    /// nothing was stopped.
    fn stop_overrun(
        &self,
        project: &str,
        run_id: &str,
        node_key: &str,
        stop: StopOptions,
    ) -> Result<(), HealError>;
    /// Whether the overrun line `key` of `run_id` still fires on the watch snapshot.
    fn overrun_fires(&self, project: &str, run_id: &str, key: &str) -> bool;

    // Run facts.

    /// What is known of the run `run_id`; `None` when it is unknown.
    fn run_facts(&self, project: &str, run_id: &str) -> Option<RunFacts>;

    // Reruns.

    /// Reruns the failed node of `run` whose failure has the key `failure_key`, with the
    /// definition read fresh at `commit`.
    fn retry_fresh_at(
        &self,
        project: &str,
        run: &str,
        failure_key: &str,
        commit: &str,
    ) -> Result<(), RetryRefusal>;
    /// The commit the job of `lane` may be rerun on now; `None` for a hand-started run.
    fn commit_for_rerun(&self, project: &str, lane: Option<&str>) -> RerunCommit;
    /// Whether `commit` includes the commit `landed`.
    fn includes(&self, project: &str, commit: &str, landed: &str) -> bool;

    // The `heal-check` built-in, in the heal run `run`'s working copy (the project is the run's).

    /// The working copy of heal run `run` when the engine gave the check's try none.
    fn check_copy(&self, run: &str) -> Option<PathBuf>;
    /// What the check of `run` reads of the project.
    fn check_context(&self, run: &str, copy: &Path) -> Result<CheckContext, HealError>;
    /// Commits the working copy `copy` of `run`.
    fn commit_check(&self, run: &str, copy: &Path) -> Result<CheckTrees, HealError>;
    /// The problems `workflow: validate` finds in `workflows/<dir>` of the working copy, with
    /// the working copy as the project layer.
    fn validate_copy(&self, copy: &Path, dir: &str) -> Vec<String>;
    /// Runs the cases of `workflows/<dir>` of `copy` in test mode on `commit`, skipping live
    /// ones.
    fn check_tests(&self, run: &str, copy: &Path, commit: &str, dir: &str) -> TestsReport;

    // Repair claims.

    /// What the claimed queue item of the run `run_id` says about it, read on the main thread
    /// by the host that owns the queues.
    fn repair_claim(&self, run_id: &str, cx: &App) -> RepairClaim;

    // Hand-started runs and verification.

    /// The live runs of `project` no lane started.
    fn live_hand_started(&self, project: &str) -> Vec<String>;
    /// Whether the success-end checks ran for `run` (its log has a `Verifying` event).
    fn verification_ran(&self, project: &str, run: &str) -> bool;

    // The lanes facts the roll reads.

    /// How many lanes the project has; an error when the lanes' records cannot be read.
    fn lane_count(&self, project: &str) -> Result<usize, RollError>;
    /// The commit the dispatcher reads the lane table at; `None` with no dispatcher record.
    fn table_commit(&self, project: &str) -> Option<String>;
    /// Whether `lane` holds a job.
    fn has_job(&self, project: &str, lane: &str) -> bool;
    /// The dispatcher record; `None` when no dispatcher was ever started.
    fn dispatcher(&self, project: &str) -> Result<Option<DispatcherRecord>, RollError>;
    /// Whether every lane is stopped, halted or paused.
    fn lanes_at_rest(&self, project: &str) -> Result<bool, RollError>;
}
