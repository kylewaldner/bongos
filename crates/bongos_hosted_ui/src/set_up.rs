//! `github: set up`: the window half. It loads what set up reads, asks the person to confirm the
//! list of files (nothing is written before the yes), then applies on a background thread and
//! opens the report in a read-only buffer. The choices are in `bongos_hosted::set_up`.
//!
//! The window then waits, for a bounded time, for the files to be on the host's default branch (a
//! pull request merged, a queued landing done); once they are, it dispatches `bongos-verify.yml`
//! with a nonce of its own and waits for the `hosted/verify` record of that nonce, ignoring a record of
//! another one (another window's verify, or an earlier one); see `bongos_hosted::verify_job`.

use bongos_forge::{CallOptions, Forge, GhForge};
use bongos_hosted::dispatch::VERIFY_RECORD;
use bongos_hosted::scrub::{Scrub, for_plan};
use bongos_hosted::set_up::{Proposal, Refusal, Report, SetUpInput, apply, propose};
use bongos_hosted::setup_listing::listing;
use bongos_hosted::verify_wait::{RealClock, WaitOptions, after_set_up, new_nonce};
pub use bongos_hosted::verify_wait::{VerifyTimes, files_not_landed_line};
use bongos_hosted_model::generate::GenerateOptions;
use bongos_lanes::github_host::{PlanBuildError, actions_call, in_transaction, load};
use bongos_project_repo::{GithubLanesSettings, ProjectRepo};
use bongos_project_repo_model::authority::RecordKey;
use gpui::App;
use settings::Settings as _;

/// The title of the verify buffer.
pub const VERIFY_TITLE: &str = "GitHub verify";

/// The title of the report buffer.
pub const SET_UP_TITLE: &str = "GitHub set up";

/// What the confirmation says besides the list.
pub const CONFIRM_QUESTION: &str = "Set up GitHub-hosted lanes? These files are written:";

pub use crate::git_writes::GitWrites;

/// What set up reads, from the project repository, with the plan under `budget`
/// (`github_lanes.job_budget`) and `cache_limits` (`github_lanes.cache_limits`). Blocks; use it off
/// the main thread.
pub fn read_input(
    repo: &ProjectRepo,
    budget: bool,
    cache_limits: bool,
) -> Result<SetUpInput, String> {
    if smol::block_on(in_transaction(repo)) {
        return Ok(SetUpInput {
            local_authority: true,
            plan: Err(Vec::new()),
            options: GenerateOptions::default(),
            call: actions_call(),
            project_repository: None,
        });
    }
    let loaded = match smol::block_on(load(repo, true, budget, cache_limits)) {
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

/// The text the confirmation shows: the listing of what set up writes, read from the default
/// branch of each repository. Blocks; use it off the main thread.
pub fn confirmation_detail(proposal: &Proposal) -> String {
    confirmation_detail_with(proposal, &GhForge::new(), &actions_call())
}

/// [`confirmation_detail`] over `forge`.
pub fn confirmation_detail_with(
    proposal: &Proposal,
    forge: &dyn Forge,
    call: &CallOptions,
) -> String {
    listing(proposal, forge, call).lines().join("\n")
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

/// Proposes for `repo` under `budget` (`github_lanes.job_budget`): the proposal, or the text to
/// show instead.
pub fn proposal_for(
    repo: &ProjectRepo,
    budget: bool,
    cache_limits: bool,
) -> Result<Proposal, String> {
    let input = read_input(repo, budget, cache_limits)?;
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

/// The times of the waits after set up, from the `github_lanes.setup` settings.
pub fn verify_times(cx: &App) -> VerifyTimes {
    GithubLanesSettings::try_get(cx).map_or_else(VerifyTimes::default, |settings| {
        let setup = &settings.setup;
        VerifyTimes::from_seconds(
            setup.files_wait_seconds,
            setup.verify_wait_seconds,
            setup.poll_seconds,
        )
    })
}

/// After set up: waits for every host file to be on the host's default branch as generated
/// (a pull request to merge, a landing in the queue), then dispatches the verify workflow with a
/// new nonce and waits for its record, each for up to the time `times` gives (see
/// [`bongos_hosted::verify_wait`]). Blocks; use it on a blocking thread.
pub fn verify_after_set_up(proposal: &Proposal, repo: &ProjectRepo, times: &VerifyTimes) -> String {
    let key = RecordKey::Hosted(VERIFY_RECORD.to_string());
    let mut read = || {
        let fresh = smol::block_on(repo.read_fresh(std::slice::from_ref(&key)))
            .map_err(|error| format!("{error:#}"))?;
        Ok(fresh.get(&key).map(|record| record.body.clone()))
    };
    after_set_up(
        &GhForge::new(),
        &actions_call(),
        &proposal.host,
        &proposal.files,
        &mut read,
        &RealClock::new(),
        &WaitOptions {
            times,
            nonce: &new_nonce(),
            no_wait: false,
        },
    )
}
