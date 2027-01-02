//! The give-back of a hosted job: what a job leaves when it ends, whatever ended it.
//!
//! One function, [`give_back`], with three callers that all run it the same way: `github job` at
//! its start (for a claim its engine id holds from another run or attempt of the slot: the
//! predecessor died, and the slot's concurrency group proves it is not running), `github job` at
//! its end, and `bongos-headless github finish`, the last step of the lane workflow, which runs
//! whatever happened before it. In order:
//!
//! 1. Push: every task the lane's worktrees hold (and the task of the claim) is given back by git
//!    alone: one last work-in-progress snapshot, then the plain push of the task branch. A push
//!    that fails ends the give-back there, with the claim left held: a claim is never released
//!    with unpushed work. When a claim is held, the final evidence record of the lane's run of
//!    its task is then written ([`GiveBackSeams::push_evidence`], forced, only with self-healing
//!    on, never at [`Caller::Start`]); a write that fails is reported in the notes and the release goes on.
//!    Once every push succeeded, each pushed task's changed-file record `hosted/changed-<task>` is
//!    written ([`GiveBackSeams::record_changed`], only with `queues.fix_scope` on); a record that
//!    cannot be written is reported in the notes and the release goes on. A failed push writes
//!    none.
//! 2. Release: when the engine's lane still holds a claim, it is released in one
//!    compare-and-swap, with the class of how the job ended ([`Release`]): the note the release
//!    writes comes from `note::after` over the note the record holds; a halted or deferred job
//!    keeps the task halted; a succeeded task clears the note. With self-healing on, the stop of
//!    a halted or deferred job is first filed in the fix queue, and the halted claim is then held
//!    by the filed item ([`Release::HeldByFix`]); a stop that cannot be filed is reported and the
//!    task is kept halted as with self-healing off. A lane that halted and released its claim
//!    kept halted before the give-back read it has its stop filed the same way, and the filed
//!    item then holds the released record ([`GiveBackSeams::hold`]); so does one whose lane
//!    released it after the give-back read it, before its own release (which then finds the
//!    claim gone).
//!    A give-back for a cancel (class `Cancelled`) then deletes the cancel record it honored,
//!    `hosted/cancel-<run id>`; one that cannot is reported, and the record is left for the
//!    next give-back or the dispatcher's pass.
//! 3. Pause: a usage limit writes `hosted/pause` with the reset time, so the dispatcher starts no
//!    lane job before it. A usage limit is never counted as a try. One that names no reset time
//!    writes a default pause of `timing.no_reset_pause_minutes`, doubled for each earlier such
//!    end of the task in a row and never above `timing.max_pause_minutes`, and is counted in the
//!    note's `usage_ends` by the claim's one release (the lane's own, with the class
//!    [`mark_end`] set, or this one); `timing.max_attempts` of them keep the task halted.
//! 4. Refresh, which publishes the engine's inbox items and mirrors its ledger rows.
//! 5. Dispatch of the dispatcher workflow, so its next pass does not wait for the timer.
//!
//! Steps 4 and 5 run only when step 2 or 3 wrote something, so a give-back that finds nothing to
//! give back (a clean job, or a second run of the same give-back) writes and starts nothing.
//! Every write is idempotent: a second run finds no claim and the same pause, and changes
//! nothing. The retries of each external call are the seams' own (the push is tried once more,
//! the release retries a lost swap within the authority's retry policy); a failure that remains
//! leaves the claim for the dispatcher's health pass or the slot's next job.

use bongos_hosted_model::healing::{Filed, StopFacts, StopFired};
use bongos_hosted_model::note::{EndClass, HostedRun, RunEnd, UsageReset};

use crate::dispatch::{AGENT_LOGGED_OUT_REASON, DEFAULT_PAUSE_MARKER, PauseRecord};

/// Who runs the give-back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caller {
    /// `github job` at its start: only a claim of another run or attempt is given back.
    Start,
    /// `github job` at its end.
    End,
    /// `github finish`, the workflow's last step.
    Finish,
}

impl Caller {
    pub fn word(self) -> &'static str {
        match self {
            Caller::Start => "start",
            Caller::End => "end",
            Caller::Finish => "finish",
        }
    }

    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "start" => Some(Caller::Start),
            "end" => Some(Caller::End),
            "finish" => Some(Caller::Finish),
            _ => None,
        }
    }
}

/// How the job that gives back ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobOutcome {
    /// Its lane came to rest at a job boundary; a claim still held is released with no note.
    AtRest,
    /// Its lane halted: the task stays halted.
    Halted,
    /// Its job was deferred: the task stays halted.
    Deferred,
    /// It ended before its task was done.
    Ended(EndClass),
}

/// The words of an end class on the command line and in a host command.
pub fn class_word(class: EndClass) -> &'static str {
    match class {
        EndClass::JobTimeLimit => "job-time-limit",
        EndClass::Cancelled => "cancelled",
        EndClass::RunnerLost => "runner-lost",
        EndClass::UsageLimit => "usage-limit",
        EndClass::FanWaited => "fan-waited",
        EndClass::GivenBack => "given-back",
        EndClass::AgentLoggedOut => "agent-logged-out",
    }
}

/// The end class a word names.
pub fn parse_class(word: &str) -> Option<EndClass> {
    [
        EndClass::JobTimeLimit,
        EndClass::Cancelled,
        EndClass::RunnerLost,
        EndClass::UsageLimit,
        EndClass::FanWaited,
        EndClass::GivenBack,
        EndClass::AgentLoggedOut,
    ]
    .into_iter()
    .find(|class| class_word(*class) == word)
}

/// What one give-back is asked to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GiveBackRequest {
    pub caller: Caller,
    /// How this job ended; not read at [`Caller::Start`], where the earlier run's class comes
    /// from the provider.
    pub outcome: JobOutcome,
    /// When a usage limit resets, in unix seconds.
    pub pause_until: Option<u64>,
    /// The time of the give-back, in unix seconds: when a pause it writes was set.
    pub now: u64,
    /// `timing.no_reset_pause_minutes`: the pause of a usage limit with no reset time, doubled
    /// for each earlier such end of the same task.
    pub no_reset_pause_minutes: u32,
    /// `timing.max_pause_minutes`: the longest such a pause grows to.
    pub max_pause_minutes: u32,
}

/// The claim the engine's lane holds on the remote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub task: String,
    /// The hosted run that took it, if the claim names one.
    pub run: Option<HostedRun>,
    /// Whether that run is this job's run (and attempt).
    pub this_run: bool,
    /// Whether the task is done by this engine's own state: its release clears the note.
    pub succeeded: bool,
    /// The usage-limit ends with no reset time in a row the claim's note records; 0 when none.
    pub usage_ends: u32,
}

/// How a claim is released.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Release {
    /// With the note `note::after` gives for this end.
    Note(RunEnd),
    /// Kept halted, for a person.
    KeepHalted,
    /// Kept halted and held by the fix-queue item `item` (`queue#seq`) the stop was filed as:
    /// the record's note names the item and ends the stop as a queued fix.
    HeldByFix { item: String },
    /// With no note (any note the record held is cleared).
    Plain,
}

/// What the give-back asks of the engine, the remote and the provider. Every method blocks.
pub trait GiveBackSeams {
    /// The tasks the lane's worktrees hold by this engine's own state (no remote read).
    fn local_tasks(&mut self) -> Vec<String>;
    /// The claim the engine's lane holds on the remote (a fresh read).
    fn held(&mut self) -> Result<Option<Held>, String>;
    /// The leaf the engine's lane works ahead of its parent on the remote (its lane ref names the
    /// leaf as worked ahead, and the leaf's work-ahead record names the lane), a fresh read. Its
    /// `task` is the leaf. By default none.
    fn held_ahead(&mut self) -> Result<Option<Held>, String> {
        Ok(None)
    }
    /// Releases the work-ahead record the lane holds on `leaf`, with the lane's ref, in one
    /// swap; whether a record was written. By default nothing is written.
    fn release_ahead(&mut self, _leaf: &str) -> Result<bool, String> {
        Ok(false)
    }
    /// Pushes `task`'s work: a last snapshot of its worktree, then its task branch.
    fn push(&mut self, task: &str) -> Result<(), String>;
    /// Writes the final evidence record of the lane's live or just-ended run of `task`
    /// ([`crate::evidence`]), forced (no interval): only while self-healing is on, and only when
    /// there is such a run and its record changed. Whether a record was written. A failure is
    /// reported by the give-back and never holds the release back.
    fn push_evidence(&mut self, task: &str) -> Result<bool, String>;
    /// Writes `hosted/changed-<task>`, the names `task`'s branch changed since its merge base
    /// with the default branch, after its push succeeded: only with `queues.fix_scope` on.
    /// Whether a record was written. A failure is reported by the give-back and never holds the
    /// release back. By default nothing is written.
    fn record_changed(&mut self, _task: &str) -> Result<bool, String> {
        Ok(false)
    }
    /// The class of a run's end as the provider reports it; `None` when it cannot be read.
    fn run_class(&mut self, run: &HostedRun) -> Option<EndClass>;
    /// Sets the class of `task`'s release (the `ClaimNotes` seam), so any release of the claim,
    /// the dispatcher's own included, writes its note.
    fn set_class(&mut self, task: &str, release: Release);
    /// Releases the claim on `task` in one compare-and-swap; whether a record was written.
    fn release(&mut self, task: &str, release: Release) -> Result<bool, String>;
    /// The `usage_ends` of the note the lane's own release of its claim wrote for a usage limit
    /// with no reset time (the class [`mark_end`] set), that end included: the claim was gone
    /// before the give-back read it. `None` when the lane made no such release. By default none.
    fn released_usage_ends(&mut self) -> Option<u32> {
        None
    }
    /// Deletes `hosted/cancel-<run id>` of the hosted run this job belongs to, in one swap at the
    /// version read; whether a record was deleted (none to delete, or a job with no run identity,
    /// is `false`).
    fn delete_cancel(&mut self) -> Result<bool, String>;
    /// Writes `pause` as `hosted/pause` unless one until then or later is there, keeping the
    /// `since` of a pause it extends; whether it wrote.
    fn write_pause(&mut self, pause: PauseRecord) -> Result<bool, String>;
    /// Refreshes the engine's shared state: its inbox items and ledger rows.
    fn refresh(&mut self) -> Result<(), String>;
    /// Dispatches the dispatcher workflow.
    fn dispatch_dispatcher(&mut self) -> Result<(), String>;
    /// What the lane's last run of `task` says of its stop; `None` when the run is unknown, did
    /// not stop, or ended in a way that heals by itself (callers check `is_automatic` first).
    /// By default nothing is known.
    fn stop_facts(&mut self, _task: &str) -> Option<StopFacts> {
        None
    }
    /// Fires the project's halt and alert triggers for the stop `facts`, whether or not
    /// self-healing is on; what they pushed. Never called for an automatic end. By default no
    /// trigger is known.
    fn fire_stop_triggers(&mut self, _facts: &StopFacts) -> Result<Vec<StopFired>, String> {
        Ok(Vec::new())
    }
    /// Whether stops are filed in the fix queue (`[self_healing] enabled` with a sink to file
    /// through). By default they are not, and no stop is ever filed.
    fn files_stops(&self) -> bool {
        false
    }
    /// Files `facts` in the fix queue; a stop filed before with the same signature answers the
    /// same item. Only called when [`GiveBackSeams::files_stops`] is true.
    fn file_stop(&mut self, _facts: &StopFacts) -> Result<Filed, String> {
        Err("no stop sink".to_string())
    }
    /// Whether `task`'s record is one nobody owns, kept halted and held by no item: the lane
    /// halted and released its claim itself before the give-back read it (a fresh read). By
    /// default it is not.
    fn halted_unheld(&mut self, _task: &str) -> Result<bool, String> {
        Ok(false)
    }
    /// Holds `task`, already released kept halted, by the fix item `item`, in one swap; whether
    /// the record was written. Only called after [`GiveBackSeams::halted_unheld`] said yes.
    fn hold(&mut self, _task: &str, _item: &str) -> Result<bool, String> {
        Ok(false)
    }
}

/// What a give-back did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GaveBack {
    /// The tasks whose work was pushed.
    pub pushed: Vec<String>,
    /// Whether the run's final evidence record was written.
    pub evidence_written: bool,
    /// The tasks whose changed-file record was written.
    pub changed: Vec<String>,
    /// The task whose claim was released, and how.
    pub released: Option<(String, Release)>,
    /// The leaf whose work-ahead record was released.
    pub released_ahead: Option<String>,
    /// The pause written, until when.
    pub paused: Option<u64>,
    /// Whether the cancel record this give-back honored was deleted.
    pub cancel_deleted: bool,
    pub refreshed: bool,
    pub dispatched: bool,
    /// What went wrong after the claim was given back (refresh, dispatch, a pause with no reset
    /// time): reported, not a failure.
    pub notes: Vec<String>,
}

impl GaveBack {
    /// One line for the job's detail file; no task text.
    pub fn text(&self) -> String {
        let mut parts = vec![format!("pushed {} task(s)", self.pushed.len())];
        if self.evidence_written {
            parts.push("wrote the evidence".to_string());
        }
        if !self.changed.is_empty() {
            parts.push(format!(
                "wrote {} changed-file record(s)",
                self.changed.len()
            ));
        }
        parts.push(match &self.released {
            Some((_, Release::HeldByFix { item })) => {
                format!("released the claim; fix queued: {item}")
            }
            Some(_) => "released the claim".to_string(),
            None => "no claim to release".to_string(),
        });
        if let Some(until) = self.paused {
            parts.push(format!("paused lane starts until {until}"));
        }
        if self.released_ahead.is_some() {
            parts.push("released the work-ahead record".to_string());
        }
        if self.cancel_deleted {
            parts.push("deleted the cancel record".to_string());
        }
        if self.dispatched {
            parts.push("dispatched the dispatcher".to_string());
        }
        parts.extend(self.notes.iter().cloned());
        parts.join("; ")
    }
}

/// Why a give-back failed: the claim, if any, is left held.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GiveBackError {
    /// A task's work could not be pushed; nothing was released.
    Push { task: String, error: String },
    /// The remote could not be read or written; the claim stays.
    Remote(String),
}

impl std::fmt::Display for GiveBackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GiveBackError::Push { error, .. } => {
                write!(
                    f,
                    "a task's work could not be pushed; the claim stays: {error}"
                )
            }
            GiveBackError::Remote(error) => {
                write!(
                    f,
                    "the remote could not be reached; the claim stays: {error}"
                )
            }
        }
    }
}

/// How a claim this job's caller gives back is released. A halted or deferred job with
/// self-healing on files its stop first (a failure to file is pushed on `notes`).
fn release_of(
    request: &GiveBackRequest,
    held: &Held,
    seams: &mut dyn GiveBackSeams,
    notes: &mut Vec<String>,
) -> Release {
    if held.succeeded {
        return Release::Plain;
    }
    let end = |class: EndClass| {
        Release::Note(RunEnd {
            class,
            // A fan that waited for a hosted job, a workflow give-back or a logged-out agent gives
            // back uncounted, as a usage limit does.
            usage_limit: matches!(
                class,
                EndClass::UsageLimit
                    | EndClass::FanWaited
                    | EndClass::GivenBack
                    | EndClass::AgentLoggedOut
            ),
            cancel_recorded: class == EndClass::Cancelled,
            // Whether the usage limit named its reset time: a start cannot know, so the dead
            // run's end neither counts nor clears the count.
            reset: if class != EndClass::UsageLimit {
                UsageReset::Named
            } else if request.caller == Caller::Start {
                UsageReset::Unknown
            } else if request.pause_until.is_none() {
                UsageReset::NotNamed
            } else {
                UsageReset::Named
            },
        })
    };
    if request.caller == Caller::Start {
        let class = held
            .run
            .as_ref()
            .and_then(|run| seams.run_class(run))
            .unwrap_or(EndClass::RunnerLost);
        return end(class);
    }
    match request.outcome {
        JobOutcome::AtRest => Release::Plain,
        JobOutcome::Halted | JobOutcome::Deferred => held_by_fix(&held.task, seams, notes),
        JobOutcome::Ended(class) => end(class),
    }
}

/// The release of a halted or deferred job's claim: held by the item its stop is filed as, or
/// kept halted when self-healing is off, the stop is not known (or heals by itself) or the
/// filing failed.
fn held_by_fix(task: &str, seams: &mut dyn GiveBackSeams, notes: &mut Vec<String>) -> Release {
    let Some(facts) = seams.stop_facts(task) else {
        return Release::KeepHalted;
    };
    // The project's own triggers fire for this stop once, on or off.
    match seams.fire_stop_triggers(&facts) {
        Ok(fired) => notes.extend(fired.iter().map(|fired| {
            format!(
                "trigger {} {} {}",
                fired.trigger,
                if fired.folded {
                    "folded into"
                } else {
                    "pushed"
                },
                fired.item
            )
        })),
        Err(error) => notes.push(format!("a halt trigger did not fire: {error}")),
    }
    if !seams.files_stops() {
        return Release::KeepHalted;
    }
    match seams.file_stop(&facts) {
        Ok(filed) => Release::HeldByFix { item: filed.item },
        Err(error) => {
            notes.push(format!(
                "the stop was not filed in the fix queue; the task is kept halted: {error}"
            ));
            Release::KeepHalted
        }
    }
}

/// The hold of a halted or deferred job's task the lane already released kept halted: the first
/// of `tasks` whose record is kept halted with no holder has its stop filed and is held by the
/// filed item. A remote error is reported in the notes; the claim is gone either way.
fn hold_released(seams: &mut dyn GiveBackSeams, tasks: &[String], done: &mut GaveBack) {
    for task in tasks {
        match seams.halted_unheld(task) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(error) => {
                done.notes
                    .push(format!("the halted task {task} could not be read: {error}"));
                continue;
            }
        }
        if let Release::HeldByFix { item } = held_by_fix(task, seams, &mut done.notes) {
            hold_filed(seams, task, item, done);
        }
        return;
    }
}

/// Holds `task`, released kept halted by its lane, by `item`, the item its stop was filed as. A
/// record that is not kept halted with no holder (owned again, or held already) is left alone;
/// a remote error is reported in the notes.
fn hold_filed(seams: &mut dyn GiveBackSeams, task: &str, item: String, done: &mut GaveBack) {
    match seams.hold(task, &item) {
        Ok(true) => done.released = Some((task.to_string(), Release::HeldByFix { item })),
        Ok(false) => {}
        Err(error) => done.notes.push(format!(
            "the halted task {task} was not held by {item}: {error}"
        )),
    }
}

/// The class a job's end sets before it cancels its live run at the deadline: the claim's
/// release, whoever makes it (the dispatcher's own, once the cancelled job ended), writes the
/// note of `class`. For a usage limit, `pause_until` is its reset time: one that names none is
/// counted in the note's `usage_ends` by that release, the lane's own as it comes to rest
/// included, and only by it (a release finds the claim gone once it was made). Answers the task
/// it was set for.
pub fn mark_end(
    seams: &mut dyn GiveBackSeams,
    class: EndClass,
    pause_until: Option<u64>,
) -> Result<Option<String>, String> {
    let request = GiveBackRequest {
        caller: Caller::End,
        outcome: JobOutcome::Ended(class),
        pause_until,
        // No pause is written here, so the time is never read.
        now: 0,
        no_reset_pause_minutes: 0,
        max_pause_minutes: 0,
    };
    let Some(held) = seams.held()? else {
        return Ok(None);
    };
    let release = release_of(&request, &held, seams, &mut Vec::new());
    seams.set_class(&held.task, release);
    Ok(Some(held.task))
}

/// How many times the cancel record's delete is tried when the swap loses to another writer (the
/// lane's own progress write pushes to the same remote).
pub const DELETE_CANCEL_ATTEMPTS: u32 = 4;

/// Deletes the cancel record, trying again when the swap lost to another writer. Each try is one
/// swap that reads the record's version afresh (a record already gone is `Ok(false)`), so the
/// next try runs after the losing writer's push, with no fixed wait.
fn delete_cancel_retrying(seams: &mut dyn GiveBackSeams) -> Result<bool, String> {
    let mut tries = 1;
    loop {
        match seams.delete_cancel() {
            Err(error) if error.contains("state contention") && tries < DELETE_CANCEL_ATTEMPTS => {
                tries += 1;
            }
            other => return other,
        }
    }
}

/// Why a usage limit or a logged-out agent (`logged_out`) paused the lanes: the run and task of
/// the claim the job held, as far as they are known.
fn pause_reason(held: Option<&Held>, logged_out: bool) -> String {
    let mut reason = if logged_out {
        AGENT_LOGGED_OUT_REASON.to_string()
    } else {
        "usage limit reached".to_string()
    };
    if let Some(held) = held {
        if let Some(run) = &held.run {
            reason.push_str(&format!(" by run {}", run.run_id));
        }
        reason.push_str(&format!(" of task {}", held.task));
    }
    reason
}

/// The give-back (see the module documentation).
pub fn give_back(
    seams: &mut dyn GiveBackSeams,
    request: &GiveBackRequest,
) -> Result<GaveBack, GiveBackError> {
    let mut done = GaveBack::default();
    let held = seams.held();
    // A start gives back only another run's claim: one of its own run is the job's to keep.
    let held =
        held.map(|held| held.filter(|held| request.caller != Caller::Start || !held.this_run));
    // A leaf the lane works ahead of its parent is given back the same way: its branch carries
    // the forward merges of the parent's tip, which must reach `origin` before the record goes.
    let ahead = seams
        .held_ahead()
        .map(|ahead| ahead.filter(|ahead| request.caller != Caller::Start || !ahead.this_run));

    // 1. Push, before anything is released.
    let mut tasks = if request.caller == Caller::Start {
        Vec::new()
    } else {
        seams.local_tasks()
    };
    if let Ok(Some(held)) = &held
        && !tasks.contains(&held.task)
    {
        tasks.push(held.task.clone());
    }
    if let Ok(Some(ahead)) = &ahead
        && !tasks.contains(&ahead.task)
    {
        tasks.push(ahead.task.clone());
    }
    for task in tasks {
        seams.push(&task).map_err(|error| GiveBackError::Push {
            task: task.clone(),
            error,
        })?;
        done.pushed.push(task);
    }
    // The changed-file records, only once every push succeeded (a failed push returned above
    // and writes none): a failure is reported, never a reason to keep the claim.
    for task in done.pushed.clone() {
        match seams.record_changed(&task) {
            Ok(true) => done.changed.push(task),
            Ok(false) => {}
            Err(error) => done
                .notes
                .push(format!("a changed-file record was not written: {error}")),
        }
    }
    // The run's final evidence, after its work is pushed and before its claim goes: a failure
    // is reported, never a reason to keep the claim. A start writes none: the run it gives back
    // is another job's, and the job's own scrub source is not set up yet.
    if request.caller != Caller::Start
        && let Ok(Some(held)) = &held
    {
        match seams.push_evidence(&held.task) {
            Ok(written) => done.evidence_written = written,
            Err(error) => done
                .notes
                .push(format!("the evidence was not written: {error}")),
        }
    }

    // 2. Release.
    let ahead = ahead.map_err(GiveBackError::Remote)?;
    if let Some(ahead) = ahead
        && seams
            .release_ahead(&ahead.task)
            .map_err(GiveBackError::Remote)?
    {
        done.released_ahead = Some(ahead.task);
    }
    let held = held.map_err(GiveBackError::Remote)?;
    let logged_out = request.outcome == JobOutcome::Ended(EndClass::AgentLoggedOut);
    let reason = pause_reason(held.as_ref(), logged_out);
    // The usage-limit ends with no reset time before this one: the held claim's note, read
    // before this end is counted (a release of it counts the end once, whoever makes it).
    let usage_ends_before = held.as_ref().map(|held| held.usage_ends);
    if let Some(held) = held {
        let release = release_of(request, &held, seams, &mut done.notes);
        seams.set_class(&held.task, release.clone());
        if seams
            .release(&held.task, release.clone())
            .map_err(GiveBackError::Remote)?
        {
            done.released = Some((held.task.clone(), release));
        } else if let Release::HeldByFix { item } = release {
            // The lane released its claim kept halted between the read and this release (its
            // own stop releases it): the stop is filed already, so the item holds the record.
            hold_filed(seams, &held.task, item, &mut done);
        }
    } else if request.caller != Caller::Start
        && matches!(request.outcome, JobOutcome::Halted | JobOutcome::Deferred)
    {
        // The lane halted and released its claim kept halted before this read: its stop is
        // filed all the same and the item holds the task, so its settling releases it.
        hold_released(seams, &done.pushed.clone(), &mut done);
    }

    // The cancel record this give-back honors goes with the claim, never before it: a release
    // that failed returned above and leaves the record for the next give-back.
    if request.caller != Caller::Start && request.outcome == JobOutcome::Ended(EndClass::Cancelled)
    {
        match delete_cancel_retrying(seams) {
            Ok(deleted) => done.cancel_deleted = deleted,
            Err(error) => done
                .notes
                .push(format!("the cancel record was not deleted: {error}")),
        }
    }

    // 3. Pause on a usage limit, or on a logged-out agent as on one with no reset time (its end
    // is never counted, so the pause does not grow with it).
    if request.caller != Caller::Start
        && (request.outcome == JobOutcome::Ended(EndClass::UsageLimit) || logged_out)
    {
        match request.pause_until {
            Some(until) => {
                let pause = PauseRecord {
                    until,
                    reason: Some(reason),
                    since: Some(request.now),
                };
                if seams.write_pause(pause).map_err(GiveBackError::Remote)? {
                    done.paused = Some(until);
                }
            }
            None => {
                // No reset time: a default pause, doubled for each earlier such end of the
                // task and never above the longest pause, so the task does not restart at once.
                // A claim the lane released before the read already counts this end in the
                // note its release wrote.
                let usage_ends = usage_ends_before.unwrap_or_else(|| {
                    seams
                        .released_usage_ends()
                        .map_or(0, |ends| ends.saturating_sub(1))
                });
                let minutes = request
                    .no_reset_pause_minutes
                    .checked_shl(usage_ends)
                    .filter(|shifted| shifted >> usage_ends == request.no_reset_pause_minutes)
                    .unwrap_or(u32::MAX)
                    .min(request.max_pause_minutes);
                let until = request.now.saturating_add(u64::from(minutes) * 60);
                let pause = PauseRecord {
                    until,
                    reason: Some(format!(
                        "{reason}; {DEFAULT_PAUSE_MARKER} of {minutes} minutes"
                    )),
                    since: Some(request.now),
                };
                if seams.write_pause(pause).map_err(GiveBackError::Remote)? {
                    done.paused = Some(until);
                }
            }
        }
    }

    // 4 and 5, only after a change.
    if done.released.is_some() || done.paused.is_some() {
        match seams.refresh() {
            Ok(()) => done.refreshed = true,
            Err(error) => done.notes.push(format!("the refresh failed: {error}")),
        }
        match seams.dispatch_dispatcher() {
            Ok(()) => done.dispatched = true,
            Err(error) => done
                .notes
                .push(format!("the dispatcher was not dispatched: {error}")),
        }
    }
    Ok(done)
}
