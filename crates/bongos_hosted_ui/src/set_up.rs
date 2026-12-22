//! `github: set up`: the window half. It loads what set up reads, asks the person to confirm the
//! list of files (nothing is written before the yes), then applies on a background thread and
//! opens the report in a read-only buffer. The choices are in `bongos_hosted::set_up`.
//!
//! The window then waits, for a bounded time, for the files to be on the host's default branch (a
//! pull request merged, a queued landing done); once they are, it dispatches `bongos-verify.yml`
//! with a nonce of its own and waits for the `hosted/verify` record of that nonce, ignoring a record of
//! another one (another window's verify, or an earlier one); see `bongos_hosted::verify_job`.

use std::time::{Duration, Instant};

use bongos_forge::{CallOptions, Forge, GhForge, RepoRef};
use bongos_hosted::dispatch::VERIFY_RECORD;
use bongos_hosted::job::JobClock;
use bongos_hosted::scrub::{Scrub, for_plan};
use bongos_hosted::set_up::{Proposal, Refusal, Report, SetUpInput, apply, propose};
use bongos_hosted::verify_job::{
    FilesWait, VerifyWait, files_on_host, start_verify, wait_for_files, wait_for_verify, wait_lines,
};
use bongos_hosted_model::generate::{GenerateOptions, GeneratedFile};
use bongos_lanes::github_host::{PlanBuildError, actions_call, in_transaction, load};
use bongos_project_repo::ProjectRepo;
use bongos_project_repo_model::authority::RecordKey;

/// The title of the verify buffer.
pub const VERIFY_TITLE: &str = "GitHub verify";

/// How often the window reads the verify record.
pub const VERIFY_POLL: Duration = Duration::from_secs(10);

/// How long the window waits for the verify record: the job's own limit and time in the queue.
pub const VERIFY_LIMIT: Duration = Duration::from_secs(25 * 60);

/// How often the window reads whether the files set up wrote are on the host's default branch.
pub const FILES_POLL: Duration = Duration::from_secs(30);

/// How long the window waits for them: time to review and merge a pull request, or for a queued
/// landing.
pub const FILES_LIMIT: Duration = Duration::from_secs(60 * 60);

/// The title of the report buffer.
pub const SET_UP_TITLE: &str = "GitHub set up";

/// What the confirmation says besides the list.
pub const CONFIRM_QUESTION: &str = "Set up GitHub-hosted lanes? These files are written:";

pub use crate::git_writes::GitWrites;

/// What set up reads, from the project repository. Blocks; use it off the main thread.
pub fn read_input(repo: &ProjectRepo) -> Result<SetUpInput, String> {
    if smol::block_on(in_transaction(repo)) {
        return Ok(SetUpInput {
            local_authority: true,
            plan: Err(Vec::new()),
            options: GenerateOptions::default(),
            call: actions_call(),
            project_repository: None,
        });
    }
    let loaded = match smol::block_on(load(repo, true)) {
        Ok(loaded) => loaded,
        // An unbuildable plan is the refusal that names its reasons, not a failed read.
        Err(error) => match error.downcast_ref::<PlanBuildError>() {
            Some(PlanBuildError(errors)) => {
                return Ok(SetUpInput {
                    local_authority: false,
                    plan: Err(errors.clone()),
                    options: GenerateOptions::default(),
                    call: actions_call(),
                    project_repository: None,
                });
            }
            None => return Err(format!("{error:#}")),
        },
    };
    let commit = smol::block_on(repo.shown_commit())
        .map_err(|error| format!("reading the definitions commit: {error:#}"))?
        .0;
    Ok(SetUpInput {
        local_authority: false,
        project_repository: loaded.options.project_repository.clone(),
        plan: Ok(loaded.plan),
        options: GenerateOptions {
            definitions_commit: commit,
        },
        call: actions_call(),
    })
}

/// The text the confirmation shows.
pub fn confirmation_detail(proposal: &Proposal) -> String {
    proposal.lines().join("\n")
}

/// The report buffer's text, each line through `scrub`.
pub fn report_text(report: &Report, scrub: &Scrub) -> String {
    let lines: Vec<String> = report.lines().iter().map(|line| scrub.text(line)).collect();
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

/// The text of a refusal.
pub fn refusal_text(refusal: &Refusal) -> String {
    format!("{refusal}\n")
}

/// Proposes for `repo`: the proposal, or the text to show instead.
pub fn proposal_for(repo: &ProjectRepo) -> Result<Proposal, String> {
    let input = read_input(repo)?;
    propose(&input).map_err(|refusal| refusal_text(&refusal))
}

/// Applies a confirmed proposal for real. Blocks.
pub fn apply_confirmed(proposal: &Proposal) -> Report {
    apply(
        proposal,
        &actions_call(),
        &GhForge::new(),
        &GitWrites::for_proposal(proposal),
    )
}

/// A nonce no other window shares: the time and this process.
pub fn new_nonce() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!("{nanos:x}-{:x}", std::process::id())
}

struct RealClock {
    start: Instant,
}

impl JobClock for RealClock {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// How long each wait of the window lasts and how often it reads.
#[derive(Clone, Copy, Debug)]
pub struct VerifyTimes {
    pub files_poll: Duration,
    pub files_limit: Duration,
    pub verify_poll: Duration,
    pub verify_limit: Duration,
}

/// The times of a real window.
pub const VERIFY_TIMES: VerifyTimes = VerifyTimes {
    files_poll: FILES_POLL,
    files_limit: FILES_LIMIT,
    verify_poll: VERIFY_POLL,
    verify_limit: VERIFY_LIMIT,
};

/// The line shown when the files did not land on the host within [`FILES_LIMIT`].
pub fn files_not_landed_line(host: &RepoRef) -> String {
    format!(
        "verify: NOT STARTED, the workflow files are not on the default branch of {host} yet; \
         run github: set up again once the pull request is merged (or the landing is done)"
    )
}

/// After set up: waits for every host file to be on the host's default branch as generated
/// (a pull request to merge, a landing in the queue), then dispatches the verify workflow with a
/// new nonce and waits for its record. Blocks for up to [`FILES_LIMIT`] and [`VERIFY_LIMIT`];
/// use it on a blocking thread.
pub fn verify_after_set_up(proposal: &Proposal, repo: &ProjectRepo) -> String {
    let key = RecordKey::Hosted(VERIFY_RECORD.to_string());
    let mut read = || {
        let fresh = smol::block_on(repo.read_fresh(std::slice::from_ref(&key)))
            .map_err(|error| format!("{error:#}"))?;
        Ok(fresh.get(&key).map(|record| record.body.clone()))
    };
    let clock = RealClock {
        start: Instant::now(),
    };
    verify_after_set_up_with(
        &GhForge::new(),
        &actions_call(),
        &proposal.host,
        &proposal.files,
        &mut read,
        &clock,
        &new_nonce(),
        &VERIFY_TIMES,
    )
}

/// [`verify_after_set_up`] over `forge`, with `read_record` reading `hosted/verify` and `clock`
/// timing both waits. The text of the verify buffer.
#[allow(clippy::too_many_arguments)]
pub fn verify_after_set_up_with(
    forge: &dyn Forge,
    call: &CallOptions,
    host: &RepoRef,
    files: &[GeneratedFile],
    read_record: &mut dyn FnMut() -> Result<Option<String>, String>,
    clock: &dyn JobClock,
    nonce: &str,
    times: &VerifyTimes,
) -> String {
    let lines = (|| {
        let git_ref = match forge.repo_view(call, host) {
            Ok(info) => info.default_branch,
            Err(error) => {
                return vec![format!(
                    "verify: FAILED, reading the default branch of {host}: {error}"
                )];
            }
        };
        let mut on_host = || files_on_host(forge, call, host, &git_ref, files);
        match wait_for_files(&mut on_host, clock, times.files_poll, times.files_limit) {
            FilesWait::OnHost => {}
            FilesWait::TimedOut => return vec![files_not_landed_line(host)],
            FilesWait::Failed(error) => {
                return vec![format!(
                    "verify: FAILED, reading the files on {host}: {error}"
                )];
            }
        }
        if let Err(error) = start_verify(forge, call, host, &git_ref, nonce) {
            return vec![format!(
                "verify: FAILED, dispatching bongos-verify.yml on {host}: {error}"
            )];
        }
        let wait = wait_for_verify(
            read_record,
            nonce,
            clock,
            times.verify_poll,
            times.verify_limit,
        );
        let mut lines = vec![format!(
            "bongos-verify.yml dispatched on {host} ({git_ref}) with nonce {nonce}"
        )];
        lines.extend(wait_lines(&wait));
        if let VerifyWait::Done(record) = &wait {
            lines.push(format!("files verified: {}", record.hashes.len()));
        }
        lines
    })();
    let mut text = lines.join("\n");
    text.push('\n');
    text
}
