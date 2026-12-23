//! The text and the decisions of `project: hand over authority` and `project: break lock`.
//!
//! Everything is built from [`Handoffs`] and [`LockSource`], so a fake stands in for an opened
//! system in tests: [`prepare`] plans a handoff (a dry run writes nothing), [`execute`] runs it
//! only once confirmed, [`refusal_text`] names the lanes a refusal is about, [`offered`] filters
//! the locks a person may break, and [`break_confirmed`] breaks one only once confirmed.

use anyhow::Result;
use bongos_project_repo::{SharedLocks, StateError};
use bongos_project_repo_model::authority::{GITHUB, LOCAL, LockRecord};
use bongos_work_model::PersonAtKeyboard;
use bongos_work_model::commands::Context as WorkContext;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use parking_lot::Mutex;

use crate::handoff::{
    HandoffConfig, HandoffOutcome, HandoffPlan, HandoffRefused, HandoffRequest, HandoffStep,
    LocalHandoffOutcome, LocalHandoffPlan, hand_over_to_github, hand_over_to_local,
};
use crate::locks::{LockView, RemoteLocks};

/// Which way a handoff goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    ToGithub,
    ToLocal,
}

impl Direction {
    /// The handoff offered while `system` is the authority; `None` for a system with no handoff.
    pub fn from_system(system: &str) -> Option<Self> {
        match system {
            LOCAL => Some(Direction::ToGithub),
            GITHUB => Some(Direction::ToLocal),
            _ => None,
        }
    }

    /// The system the authority moves to.
    pub fn target_system(self) -> &'static str {
        match self {
            Direction::ToGithub => GITHUB,
            Direction::ToLocal => LOCAL,
        }
    }

    /// The direction as one word: `to-github` or `to-local`.
    pub fn as_word(self) -> &'static str {
        match self {
            Direction::ToGithub => "to-github",
            Direction::ToLocal => "to-local",
        }
    }

    /// Reads [`Self::as_word`]'s form, or the name of the target system.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "to-github" | GITHUB => Some(Direction::ToGithub),
            "to-local" | LOCAL => Some(Direction::ToLocal),
            _ => None,
        }
    }
}

/// What a handoff will do or did, whichever way it goes.
#[derive(Clone, Debug, PartialEq)]
pub struct HandoffReport {
    pub direction: Direction,
    /// The handoff number now, and after the handoff.
    pub current: u64,
    pub target: u64,
    pub remote: String,
    pub steps: Vec<HandoffStep>,
    /// The records written (to github) or imported (to local).
    pub records: usize,
    /// The task claims ceded (to github) or adopted (to local).
    pub claims: usize,
    /// What is not carried over, each with its reason.
    pub not_moved: Vec<String>,
    /// A landed handoff commit the run resumes.
    pub resume: Option<String>,
    /// The main commit that landed the handoff; `None` for a plan.
    pub landed: Option<String>,
}

impl From<HandoffPlan> for HandoffReport {
    fn from(plan: HandoffPlan) -> Self {
        HandoffReport {
            direction: Direction::ToGithub,
            current: plan.current,
            target: plan.target,
            remote: plan.remote,
            steps: plan.steps,
            records: plan.records.len(),
            claims: plan.ceded.len(),
            not_moved: plan.not_exported,
            resume: plan.resume,
            landed: None,
        }
    }
}

impl From<LocalHandoffPlan> for HandoffReport {
    fn from(plan: LocalHandoffPlan) -> Self {
        HandoffReport {
            direction: Direction::ToLocal,
            current: plan.current,
            target: plan.target,
            remote: plan.remote,
            steps: plan.steps,
            records: plan.records.len(),
            claims: plan.claims.len(),
            not_moved: plan.not_imported,
            resume: plan.resume,
            landed: None,
        }
    }
}

/// What the commands need from a project's handoffs.
pub trait Handoffs: Send + Sync {
    /// The authority system now.
    fn system(&self) -> String;
    /// Plans (a dry run: nothing written, no lock, no hold) or does the handoff.
    fn hand_over(&self, dry_run: bool) -> BoxFuture<'static, Result<HandoffReport>>;
}

/// The handoffs of an opened project, run through [`hand_over_to_github`] and
/// [`hand_over_to_local`].
pub struct RealHandoffs {
    config: HandoffConfig,
    system: String,
    now: DateTime<Utc>,
    /// The person who pressed the key; a real run lands the change as them, once.
    person: Mutex<Option<PersonAtKeyboard>>,
    /// The person a verified hand-over proof proves and the proof's line, when the person signed
    /// it elsewhere: a real run lands as them, with the line, once ([`Self::with_proof`]).
    proof: Mutex<Option<(WorkContext, String)>>,
}

impl RealHandoffs {
    pub fn new(
        config: HandoffConfig,
        system: String,
        now: DateTime<Utc>,
        person: Option<PersonAtKeyboard>,
    ) -> Self {
        RealHandoffs {
            config,
            system,
            now,
            person: Mutex::new(person),
            proof: Mutex::new(None),
        }
    }

    /// The same handoffs, whose person is `ctx` ([`WorkContext::proven`]), proven by the
    /// verified hand-over proof `line` they signed elsewhere: the definitions change lands with
    /// that line, so this process needs no approval signer. It is used before a person given to
    /// [`Self::new`].
    pub fn with_proof(self, ctx: WorkContext, line: String) -> Self {
        *self.proof.lock() = Some((ctx, line));
        self
    }
}

impl Handoffs for RealHandoffs {
    fn system(&self) -> String {
        self.system.clone()
    }

    fn hand_over(&self, dry_run: bool) -> BoxFuture<'static, Result<HandoffReport>> {
        let config = self.config.clone();
        let direction = Direction::from_system(&self.system);
        // A dry run leaves the person for the confirmed run that follows it.
        let (ctx, proof_line) = if dry_run {
            (
                Ok(WorkContext::new("bongos", bongos_work_model::now())),
                None,
            )
        } else if let Some((ctx, line)) = self.proof.lock().take() {
            (Ok(ctx), Some(line))
        } else {
            match self.person.lock().take() {
                Some(person) => (Ok(WorkContext::at_keyboard(person)), None),
                None => (
                    Err(anyhow::anyhow!("no person at the keyboard to hand over as")),
                    None,
                ),
            }
        };
        let now = self.now;
        Box::pin(async move {
            let request = HandoffRequest {
                ctx: ctx?,
                now,
                dry_run,
                proof_line,
            };
            match direction {
                Some(Direction::ToGithub) => {
                    Ok(match hand_over_to_github(config, request).await? {
                        HandoffOutcome::Planned(plan) => plan.into(),
                        HandoffOutcome::HandedOver { plan, landed } => HandoffReport {
                            landed: Some(landed),
                            ..plan.into()
                        },
                    })
                }
                Some(Direction::ToLocal) => Ok(match hand_over_to_local(config, request).await? {
                    LocalHandoffOutcome::Planned(plan) => plan.into(),
                    LocalHandoffOutcome::HandedOver { plan, landed } => HandoffReport {
                        landed: Some(landed),
                        ..plan.into()
                    },
                }),
                None => Err(anyhow::anyhow!("this authority system has no handoff")),
            }
        })
    }
}

/// One line for a step of a handoff.
pub fn step_text(step: &HandoffStep) -> String {
    match step {
        HandoffStep::RefuseWhileWorkRuns => "check that no lane runs a job".to_string(),
        HandoffStep::HoldNewWork => "hold new work".to_string(),
        HandoffStep::TakeLock => "take the handoff lock".to_string(),
        HandoffStep::Export {
            records,
            ledger_entries,
        } => format!("write {records} records and {ledger_entries} ledger entries"),
        HandoffStep::LandDefinitions => "land the change of the project's authority".to_string(),
        HandoffStep::PushMain => "push main to the remote".to_string(),
        HandoffStep::RecordHandoff => "record the handoff".to_string(),
        HandoffStep::Fetch => "fetch the remote state".to_string(),
        HandoffStep::Import { records, claims } => {
            format!("import {records} records and adopt {claims} claims")
        }
        HandoffStep::Close => "close the remote state".to_string(),
        HandoffStep::Reopen => "reopen this machine under the new authority".to_string(),
        HandoffStep::Release => "release the lock and the hold".to_string(),
    }
}

/// The plan, in words.
pub fn plan_text(report: &HandoffReport) -> String {
    let mut text = format!(
        "Hand over authority from {} to {} (handoff {} to {}), remote {}\n",
        match report.direction {
            Direction::ToGithub => LOCAL,
            Direction::ToLocal => GITHUB,
        },
        report.direction.target_system(),
        report.current,
        report.target,
        report.remote,
    );
    if let Some(commit) = &report.resume {
        text.push_str(&format!(
            "Resumes the handoff already landed as {}\n",
            short(commit)
        ));
    }
    for (index, step) in report.steps.iter().enumerate() {
        text.push_str(&format!("  {}. {}\n", index + 1, step_text(step)));
    }
    if report.claims > 0 {
        let verb = match report.direction {
            Direction::ToGithub => "ceded",
            Direction::ToLocal => "adopted",
        };
        text.push_str(&format!("Task claims {verb}: {}\n", report.claims));
    }
    for item in &report.not_moved {
        text.push_str(&format!("Not carried over: {item}\n"));
    }
    text
}

/// The progress list of a finished handoff, ending with the new authority.
pub fn progress_text(report: &HandoffReport) -> String {
    let mut text = String::new();
    for step in &report.steps {
        text.push_str(&format!("done: {}\n", step_text(step)));
    }
    text.push_str(&format!(
        "Authority is now {} (handoff {})",
        report.direction.target_system(),
        report.target
    ));
    text
}

/// What a refused or failed handoff says; a refusal names the lanes and where they run.
pub fn refusal_text(error: &anyhow::Error) -> String {
    match error.downcast_ref::<HandoffRefused>() {
        Some(HandoffRefused::WorkRunning { activity }) => {
            let mut text = "Not handed over: lanes are in the middle of a job. Let them finish \
                            or stop them first:"
                .to_string();
            for lane in activity {
                text.push_str(&format!("\n  {lane}"));
            }
            text
        }
        Some(refused) => format!("Not handed over: {refused}"),
        None => format!("Hand over authority: {error:#}"),
    }
}

/// Where a handoff stands before anything is asked.
#[derive(Clone, Debug, PartialEq)]
pub enum Prepared {
    /// Refused or failed: the text says why.
    Stopped(String),
    /// A dry run: the plan and the words that nothing was written.
    DryRun(String),
    /// Ask to confirm the plan.
    Confirm { plan: String, direction: Direction },
}

/// Plans the handoff. It never writes: the plan reads only, and a dry run goes no further.
pub async fn prepare(handoffs: &dyn Handoffs, dry_run: bool) -> Prepared {
    if Direction::from_system(&handoffs.system()).is_none() {
        return Prepared::Stopped(format!(
            "Hand over authority: the authority `{}` has no handoff",
            handoffs.system()
        ));
    }
    match handoffs.hand_over(true).await {
        Err(error) => Prepared::Stopped(refusal_text(&error)),
        Ok(report) if dry_run => Prepared::DryRun(format!(
            "Dry run: nothing was written\n{}",
            plan_text(&report)
        )),
        Ok(report) => Prepared::Confirm {
            plan: plan_text(&report),
            direction: report.direction,
        },
    }
}

/// How a confirmed handoff ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Executed {
    /// Not confirmed: nothing ran.
    Declined,
    /// Refused or failed (a failed push of main is resumed by running the command again).
    Stopped(String),
    Done(String),
}

/// Runs the handoff only when `confirmed`.
pub async fn execute(handoffs: &dyn Handoffs, confirmed: bool) -> Executed {
    if !confirmed {
        return Executed::Declined;
    }
    match handoffs.hand_over(false).await {
        Ok(report) => Executed::Done(progress_text(&report)),
        Err(error) => Executed::Stopped(format!(
            "{}\nRun the command again to resume what was done.",
            refusal_text(&error)
        )),
    }
}

/// What the commands need from the locks of a remote.
pub trait LockSource: Send + Sync {
    fn views(&self) -> BoxFuture<'static, Result<Vec<LockView>, StateError>>;
    fn break_lock(
        &self,
        name: &str,
        seen: &LockRecord,
    ) -> BoxFuture<'static, Result<(), StateError>>;
}

impl LockSource for RemoteLocks {
    fn views(&self) -> BoxFuture<'static, Result<Vec<LockView>, StateError>> {
        Box::pin(RemoteLocks::views(self))
    }

    fn break_lock(
        &self,
        name: &str,
        seen: &LockRecord,
    ) -> BoxFuture<'static, Result<(), StateError>> {
        Box::pin(SharedLocks::break_lock(self, name, seen))
    }
}

/// The locks a person may break: the expired ones, or with `all` every one.
pub fn offered(views: Vec<LockView>, all: bool) -> Vec<LockView> {
    views
        .into_iter()
        .filter(|view| all || view.expired)
        .collect()
}

/// A lock as a row: name, holder, purpose, age and expiry.
pub fn lock_label(view: &LockView) -> String {
    let expiry = if view.expired {
        "expired".to_string()
    } else {
        format!(
            "expires in {}",
            duration(view.record.expiry_seconds.saturating_sub(view.age_seconds))
        )
    };
    format!(
        "{}: held by {} for {}, {} old, {}",
        view.name,
        view.record.holder,
        view.record.purpose,
        duration(view.age_seconds),
        expiry
    )
}

fn duration(seconds: u64) -> String {
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m", seconds / 60),
        3600..=86_399 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86_400),
    }
}

fn short(commit: &str) -> &str {
    commit.get(..7).unwrap_or(commit)
}

/// What the person is told when no lock is offered.
pub fn no_locks_text(all: bool, held: usize) -> String {
    match (all, held) {
        (_, 0) => "No locks are held".to_string(),
        (false, held) => {
            format!("No lock has expired ({held} held); use a prefix argument to offer every lock")
        }
        (true, _) => "No locks are held".to_string(),
    }
}

/// How breaking a lock ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Broke {
    /// Not confirmed: nothing was touched.
    Declined,
    Broken(String),
    /// The holder renewed, or the lock was taken again or released, since the person saw it.
    Contention(String),
    Failed(String),
}

/// Breaks `view`'s lock, as it was seen, only when `confirmed`.
pub async fn break_confirmed(locks: &dyn LockSource, view: &LockView, confirmed: bool) -> Broke {
    if !confirmed {
        return Broke::Declined;
    }
    match locks.break_lock(&view.name, &view.record).await {
        Ok(()) => Broke::Broken(format!(
            "Broke the lock {} held by {}",
            view.name, view.record.holder
        )),
        Err(StateError::Contention { .. }) => Broke::Contention(format!(
            "The lock {} changed since you saw it (renewed, taken again or released); nothing \
             was broken. Run the command again",
            view.name
        )),
        Err(error) => Broke::Failed(format!("Break lock {}: {error}", view.name)),
    }
}
