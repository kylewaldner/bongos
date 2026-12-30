//! `github: set up`: the window half. The set up itself is the session of
//! `bongos_hosted_setup::session` (confirm, apply, requirements, verify policy), the same one the
//! headless apply runs; this module is its window front end.
//!
//! The action reads what set up needs and the listing on a background thread, then runs the
//! session on a blocking thread (its forge calls and its waits block for minutes) and keeps one
//! task on the window that answers the session's asks: a [`WindowAsk::Confirm`] opens the
//! confirmation (nothing is written before the yes), a [`WindowAsk::Report`] opens a read-only
//! buffer. A closed window drops the asks: a pending confirmation is a no, and later reports are
//! dropped. Every line shown goes through the plan's scrub, with the call's own token as a secret.
//!
//! After the writes, the session verifies only when no step failed and no requirement is missing,
//! the offline rules pass and no pull request that carries the files is open; it then dispatches
//! `bongos-verify.yml` with a nonce of its own and waits for the `hosted/verify` record of that
//! nonce, ignoring a record of another one (another window's verify, or an earlier one); see
//! `bongos_hosted::verify_job`.

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};

use bongos_forge::CallOptions;
use bongos_hosted::dispatch::VERIFY_RECORD;
use bongos_hosted::job::JobClock;
use bongos_hosted::retry::Clock;
use bongos_hosted::scrub::{Scrub, for_plan};
use bongos_hosted::set_up::{Proposal, Refusal, Report, SetUpInput, propose};
pub use bongos_hosted::verify_wait::{VerifyTimes, files_not_landed_line};
use bongos_hosted_model::setup::SetupListing;
use bongos_hosted_setup::session::{
    Finished, ProposeError, ReportPart, SetUpFrontEnd, verify_lines,
};
pub use bongos_hosted_setup::set_up::verify_times;
use bongos_lanes::github_host::PlanSettings;
use bongos_project_repo::ProjectRepo;
use bongos_project_repo_model::authority::RecordKey;
use smol::channel;

/// The title of the verify buffer.
pub const VERIFY_TITLE: &str = "GitHub verify";

/// The title of the report buffer.
pub const SET_UP_TITLE: &str = "GitHub set up";

/// What the confirmation says besides the list.
pub const CONFIRM_QUESTION: &str = "Set up GitHub-hosted lanes? These files are written:";

pub use crate::git_writes::GitWrites;

/// What set up reads, from the project repository, with the plan under `settings`
/// (`github_lanes.job_budget`, `github_lanes.warm_setup` and `github_lanes.cache_limits`): the
/// headless read. Blocks; use it off the main thread.
pub fn read_input(repo: &ProjectRepo, settings: PlanSettings) -> Result<SetUpInput, String> {
    smol::block_on(bongos_hosted_setup::plan::read_input(repo, settings))
}

/// The body of the `hosted/verify` record of `repo`, read fresh through the project's authority.
/// Blocks; use it off the main thread.
pub fn read_verify_record(repo: &ProjectRepo) -> Result<Option<String>, String> {
    let records = smol::block_on(bongos_hosted_setup::switch::read_verify_records(repo))?;
    Ok(records
        .get(&RecordKey::Hosted(VERIFY_RECORD.to_string()))
        .map(|stored| stored.body.clone()))
}

/// The text the confirmation shows: the listing of what set up writes, each line through
/// `scrub`.
pub fn confirmation_detail(listing: &SetupListing, scrub: &Scrub) -> String {
    listing
        .lines()
        .iter()
        .map(|line| scrub.text(line))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The report buffer's text, each line through `scrub`.
pub fn report_text(report: &Report, scrub: &Scrub) -> String {
    text_of(report.lines(), scrub)
}

/// The verify buffer's text: the verify's lines (or the line that says it was not started), then
/// the lines of the requirements that are missing or not known, each through `scrub`.
pub fn verify_text(finished: &Finished, scrub: &Scrub) -> String {
    let mut lines = verify_lines(&finished.verify);
    lines.extend(finished.requirement_lines.iter().cloned());
    text_of(lines, scrub)
}

fn text_of(lines: Vec<String>, scrub: &Scrub) -> String {
    let lines: Vec<String> = lines.iter().map(|line| scrub.text(line)).collect();
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

/// The scrub of the lines printed for `proposal`: its plan, its project repository and this
/// process's environment.
pub fn scrub_for(proposal: &Proposal) -> Scrub {
    for_plan(&proposal.plan, proposal.project.as_ref(), |name| {
        std::env::var(name).ok()
    })
}

/// The scrub of what set up shows about `input`: the plan's (the usual token variables when the
/// plan cannot be built), with the token of `input.call` as one more secret.
pub fn scrub_for_input(input: &SetUpInput) -> Scrub {
    let env = |name: &str| std::env::var(name).ok();
    with_call_token(
        bongos_hosted_setup::plan::input_scrub(input, &env),
        &input.call,
    )
}

/// `scrub` with the token of `call`, when it has one, as one more secret.
pub fn with_call_token(scrub: Scrub, call: &CallOptions) -> Scrub {
    match &call.token {
        Some(token) => scrub.with_secret(token),
        None => scrub,
    }
}

/// The text of a refusal.
pub fn refusal_text(refusal: &Refusal) -> String {
    format!("{refusal}\n")
}

/// The text shown when there is nothing to propose: the refusal, or the read that failed (which
/// never reads as an unknown repository).
pub fn propose_error_text(error: &ProposeError) -> String {
    format!("{error}\n")
}

/// Proposes for `repo` under `settings`: the proposal, or the text to show instead.
pub fn proposal_for(repo: &ProjectRepo, settings: PlanSettings) -> Result<Proposal, String> {
    let input = read_input(repo, settings)?;
    propose(&input).map_err(|refusal| refusal_text(&refusal))
}

/// What the session asks of the window.
pub enum WindowAsk {
    /// Show the listing and send whether the person said yes.
    Confirm(SetupListing, channel::Sender<bool>),
    /// Open a read-only buffer: title and text, already scrubbed.
    Report(String, String),
}

/// The window's front end of the set up session: every question and report goes to the task on
/// the window as a [`WindowAsk`]. Once that task is gone (the window closed), a confirmation is a
/// no and a report is dropped.
pub struct WindowFrontEnd {
    asks: channel::Sender<WindowAsk>,
    scrub: Scrub,
}

impl WindowFrontEnd {
    /// A front end sending its asks on `asks`, its lines through `scrub`.
    pub fn new(asks: channel::Sender<WindowAsk>, scrub: Scrub) -> Self {
        Self { asks, scrub }
    }
}

impl SetUpFrontEnd for WindowFrontEnd {
    fn confirm(&self, listing: &SetupListing) -> Pin<Box<dyn Future<Output = bool> + Send + '_>> {
        // One answer at most; a dropped sender (the window closed) is a no.
        let (answer, answered) = channel::bounded(1);
        let asked = self
            .asks
            .try_send(WindowAsk::Confirm(listing.clone(), answer))
            .is_ok();
        Box::pin(async move { asked && answered.recv().await.unwrap_or(false) })
    }

    fn progress(&self, _line: &str) {}

    fn report(&self, part: ReportPart<'_>) {
        let ask = match part {
            ReportPart::Applied(report) => {
                WindowAsk::Report(SET_UP_TITLE.to_string(), report_text(report, &self.scrub))
            }
            ReportPart::Finished(finished) => {
                WindowAsk::Report(VERIFY_TITLE.to_string(), verify_text(finished, &self.scrub))
            }
        };
        self.asks.try_send(ask).ok();
    }
}

/// The clock of the waits after set up, over the clock of the seam.
pub struct WaitClock<'a> {
    clock: &'a dyn Clock,
    start: Instant,
}

impl<'a> WaitClock<'a> {
    /// A wait clock that reads zero now.
    pub fn new(clock: &'a dyn Clock) -> Self {
        Self {
            start: clock.monotonic(),
            clock,
        }
    }
}

impl JobClock for WaitClock<'_> {
    fn now(&self) -> Duration {
        self.clock.monotonic().saturating_duration_since(self.start)
    }

    fn sleep(&self, duration: Duration) {
        self.clock.sleep(duration)
    }
}

/// What a set up did, for a test that waits on it: each step of the window's task and the end of
/// the session. Unset, nothing is noted.
#[derive(Clone, Default)]
pub struct SetUpEvents(pub Option<channel::Sender<String>>);

impl gpui::Global for SetUpEvents {}

impl SetUpEvents {
    /// The installed events, else none.
    pub fn current(cx: &gpui::App) -> Self {
        cx.try_global::<Self>().cloned().unwrap_or_default()
    }

    pub fn note(&self, event: &str) {
        if let Some(events) = &self.0 {
            events.try_send(event.to_string()).ok();
        }
    }
}
