//! `github: set up`: the window half. It loads what set up reads, asks the person to confirm the
//! list of files (nothing is written before the yes), then applies on a background thread and
//! opens the report in a read-only buffer. The choices are in `bongos_hosted::set_up`.
//!
//! Once the files are on the host's default branch, the window dispatches `bongos-verify.yml` with
//! a nonce of its own and waits for the `hosted/verify` record of that nonce, ignoring a record of
//! another one (another window's verify, or an earlier one); see `bongos_hosted::verify_job`.

use std::time::{Duration, Instant};

use bongos_forge::{Forge as _, GhForge};
use bongos_hosted::dispatch::VERIFY_RECORD;
use bongos_hosted::job::JobClock;
use bongos_hosted::set_up::{Proposal, Refusal, Report, SetUpInput, apply, propose};
use bongos_hosted::verify_job::{
    VerifyWait, files_on_host, start_verify, wait_for_verify, wait_lines,
};
use bongos_hosted_model::generate::GenerateOptions;
use bongos_lanes::github_host::{PlanBuildError, actions_call, in_transaction, load};
use bongos_project_repo::ProjectRepo;
use bongos_project_repo_model::authority::RecordKey;

/// The title of the verify buffer.
pub const VERIFY_TITLE: &str = "GitHub verify";

/// How often the window reads the verify record.
pub const VERIFY_POLL: Duration = Duration::from_secs(10);

/// How long the window waits for the verify record: the job's own limit and time in the queue.
pub const VERIFY_LIMIT: Duration = Duration::from_secs(25 * 60);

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

/// The report buffer's text.
pub fn report_text(report: &Report) -> String {
    let mut text = report.lines().join("\n");
    text.push('\n');
    text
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

/// After set up: when every host file is on the host's default branch as generated, dispatches
/// the verify workflow with a new nonce and waits for its record. Blocks for up to
/// [`VERIFY_LIMIT`]; use it on a blocking thread. `None` when there is nothing to verify yet.
pub fn verify_after_set_up(proposal: &Proposal, repo: &ProjectRepo) -> Option<String> {
    let forge = GhForge::new();
    let call = actions_call();
    let git_ref = match forge.repo_view(&call, &proposal.host) {
        Ok(info) => info.default_branch,
        Err(error) => {
            return Some(format!(
                "verify: FAILED, reading the default branch of {}: {error}\n",
                proposal.host
            ));
        }
    };
    match files_on_host(&forge, &call, &proposal.host, &git_ref, &proposal.files) {
        Ok(true) => {}
        Ok(false) => return None,
        Err(error) => {
            return Some(format!(
                "verify: FAILED, reading the files on {}: {error}\n",
                proposal.host
            ));
        }
    }
    let nonce = new_nonce();
    if let Err(error) = start_verify(&forge, &call, &proposal.host, &git_ref, &nonce) {
        return Some(format!(
            "verify: FAILED, dispatching bongos-verify.yml on {}: {error}\n",
            proposal.host
        ));
    }
    let key = RecordKey::Hosted(VERIFY_RECORD.to_string());
    let mut read = || {
        let fresh = smol::block_on(repo.read_fresh(std::slice::from_ref(&key)))
            .map_err(|error| format!("{error:#}"))?;
        Ok(fresh.get(&key).map(|record| record.body.clone()))
    };
    let clock = RealClock {
        start: Instant::now(),
    };
    let wait = wait_for_verify(&mut read, &nonce, &clock, VERIFY_POLL, VERIFY_LIMIT);
    let mut lines = vec![format!(
        "bongos-verify.yml dispatched on {} ({git_ref}) with nonce {nonce}",
        proposal.host
    )];
    lines.extend(wait_lines(&wait));
    if let VerifyWait::Done(record) = &wait {
        lines.push(format!("files verified: {}", record.hashes.len()));
    }
    let mut text = lines.join("\n");
    text.push('\n');
    Some(text)
}
