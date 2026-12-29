//! The set up session: confirm, apply, report, requirements and verify, with every question and
//! every line going through a [`SetUpFrontEnd`]. The headless apply is one front end
//! ([`HeadlessFrontEnd`]: it confirms at once and collects the lines it prints).
//!
//! The order is fixed: nothing is read or written before `confirm` says yes; the applied report is
//! handed to the front end right after the writes and before any read of the requirements or any
//! verify call; the finished part (verify lines, requirement lines, exit class) comes last, once.

use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

use bongos_forge::{Forge, PrState};
use bongos_hosted::requirements_api::ApiLimits;
use bongos_hosted::retry::Clock;
use bongos_hosted::set_up::propose as propose_proposal;
use bongos_hosted::set_up::{Proposal, Refusal, Report, SetUpInput, Writes, apply};
use bongos_hosted_model::setup::{ExitClass, SetupListing};

use crate::plan::{failing_requirements, set_up_reads};
use crate::set_up::{
    PolicyInput, SetUpVerify, VerifyStep, finish, skipped_line, verify_after_apply,
};

/// What a set up proposes: the files it would write and the listing a person confirms, from one
/// read of the repositories.
pub struct Proposed {
    pub proposal: Proposal,
    pub listing: SetupListing,
}

/// Why there is nothing to propose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProposeError {
    /// Set up refuses the input.
    Refused(Refusal),
    /// A repository could not be read, so the listing is not known.
    Read(String),
}

impl std::fmt::Display for ProposeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProposeError::Refused(refusal) => write!(f, "{refusal}"),
            ProposeError::Read(reason) => {
                write!(f, "the repositories could not be read: {reason}")
            }
        }
    }
}

/// The proposal and the listing of a set up, the same reads the plan makes. Writes nothing. A
/// failed read of a repository is [`ProposeError::Read`] carrying the reason.
pub fn propose(input: &SetUpInput, forge: &dyn Forge) -> Result<Proposed, ProposeError> {
    let proposal = propose_proposal(input).map_err(ProposeError::Refused)?;
    let (listing, _digests) = set_up_reads(&proposal, input, forge).map_err(ProposeError::Read)?;
    Ok(Proposed { proposal, listing })
}

/// What the session ended with after the writes.
pub struct Finished {
    pub report: Report,
    pub verify: VerifyStep,
    /// The lines of the failing requirements, without those the report or the pull request line
    /// already say.
    pub requirement_lines: Vec<String>,
    pub class: ExitClass,
}

/// How a session ended.
pub enum SetUpEnding {
    /// The front end did not confirm; nothing was read or written.
    Declined,
    Finished(Finished),
}

/// A part of the output, in the order it is delivered.
pub enum ReportPart<'a> {
    /// Right after the writes, before any requirement read or verify call.
    Applied(&'a Report),
    /// After the verify, once.
    Finished(&'a Finished),
}

/// Whatever shows a session to a person (or to a log).
pub trait SetUpFrontEnd: Sync {
    /// Whether to apply `listing`.
    fn confirm(&self, listing: &SetupListing) -> Pin<Box<dyn Future<Output = bool> + Send + '_>>;
    /// A progress line; a front end may drop it.
    fn progress(&self, line: &str);
    fn report(&self, part: ReportPart<'_>);
}

/// What a session needs. `input` is read for the call options of the writes and the verify, for
/// the requirements read after the writes (`failing_requirements`) and for the offline rules of the
/// verify (`input.offline()`).
pub struct SetUpSession<'a> {
    pub input: &'a SetUpInput,
    pub forge: &'a dyn Forge,
    pub writes: &'a dyn Writes,
    pub limits: ApiLimits,
    /// The clock of the requirements read.
    pub clock: &'a dyn Clock,
    /// `None` asks for no verify.
    pub verify: Option<SetUpVerify<'a>>,
}

/// The line of the pull request a report holds.
pub fn pull_request_line(report: &Report) -> Option<String> {
    report
        .pull_request
        .as_ref()
        .map(|pr| format!("pull request #{}: {}", pr.number, pr.url))
}

/// The lines a verify step prints.
pub fn verify_lines(step: &VerifyStep) -> Vec<String> {
    match step {
        VerifyStep::Ran(outcome) => outcome.lines.clone(),
        VerifyStep::Skipped => vec![skipped_line()],
        VerifyStep::NotAsked => Vec::new(),
    }
}

impl SetUpSession<'_> {
    pub async fn run(mut self, proposed: &Proposed, front: &dyn SetUpFrontEnd) -> SetUpEnding {
        if !front.confirm(&proposed.listing).await {
            return SetUpEnding::Declined;
        }
        let input = self.input;
        front.progress("applying");
        let report = apply(&proposed.proposal, &input.call, self.forge, self.writes);
        front.report(ReportPart::Applied(&report));

        let open_pr = report
            .pull_request
            .as_ref()
            .is_some_and(|pr| pr.state == PrState::Open);
        let failing = failing_requirements(
            &proposed.proposal,
            input,
            self.forge,
            self.limits,
            self.clock,
        );
        let offline = input.offline();
        let verify = verify_after_apply(
            self.forge,
            &input.call,
            &proposed.proposal,
            &PolicyInput {
                report: &report,
                open_pr,
                requirements: &failing,
                offline: &offline,
            },
            self.verify.as_mut(),
        );
        // The dedup of the requirement lines is against what the front end printed before: the
        // report lines and the pull request line. The headless mode line never equals a
        // requirement line ("requirement missing: ..." or "requirement not known: ..."), so it
        // takes no part.
        let mut printed = report.lines();
        printed.extend(pull_request_line(&report));
        let (mut added, class) = finish(&report, failing, open_pr, &verify, &printed);
        // `finish` adds the verify's lines first, then the requirement lines.
        let requirement_lines = added.split_off(verify_lines(&verify).len());
        let finished = Finished {
            report,
            verify,
            requirement_lines,
            class,
        };
        front.report(ReportPart::Finished(&finished));
        SetUpEnding::Finished(finished)
    }
}

/// The front end of the headless apply: confirms at once, drops progress, and collects the lines
/// the apply prints, in order.
#[derive(Default)]
pub struct HeadlessFrontEnd {
    lines: Mutex<Vec<String>>,
}

impl HeadlessFrontEnd {
    pub fn new() -> Self {
        Self::default()
    }

    /// The lines collected so far.
    pub fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }

    pub fn into_lines(self) -> Vec<String> {
        self.lines.into_inner().unwrap()
    }
}

impl SetUpFrontEnd for HeadlessFrontEnd {
    fn confirm(&self, _listing: &SetupListing) -> Pin<Box<dyn Future<Output = bool> + Send + '_>> {
        Box::pin(std::future::ready(true))
    }

    fn progress(&self, _line: &str) {}

    fn report(&self, part: ReportPart<'_>) {
        let mut lines = self.lines.lock().unwrap();
        match part {
            ReportPart::Applied(report) => {
                lines.extend(report.lines());
                lines.extend(pull_request_line(report));
            }
            ReportPart::Finished(finished) => {
                lines.extend(verify_lines(&finished.verify));
                lines.extend(finished.requirement_lines.iter().cloned());
            }
        }
    }
}
