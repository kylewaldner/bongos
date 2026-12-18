//! `github: set up`: the window half. It loads what set up reads, asks the person to confirm the
//! list of files (nothing is written before the yes), then applies on a background thread and
//! opens the report in a read-only buffer. The choices are in `bongos_hosted::set_up`.

use bongos_forge::{GhForge, RepoRef};
use bongos_hosted::set_up::{
    Proposal, Refusal, Report, SetUpInput, Writes, apply, propose,
};
use bongos_hosted_model::generate::{GenerateOptions, GeneratedFile};
use bongos_lanes::github_host::{actions_call, in_transaction, load};
use bongos_project_repo::ProjectRepo;

/// The title of the report buffer.
pub const SET_UP_TITLE: &str = "GitHub set up";

/// What the confirmation says besides the list.
pub const CONFIRM_QUESTION: &str = "Set up GitHub-hosted lanes? These files are written:";

/// The git writes of set up, which no existing helper of the app can make for files outside
/// `definitions/` (a branch pushed to a code repository, a landing of `.github/workflows` files).
/// Each says so, so the report names the step and the person can add the files by hand.
pub struct GitWrites;

const NO_GIT_WRITES: &str =
    "this app cannot push these files yet; add them to the repository by hand";

impl Writes for GitWrites {
    fn push_branch(
        &self,
        _repo: &RepoRef,
        _base: &str,
        _branch: &str,
        _files: &[GeneratedFile],
        _message: &str,
    ) -> Result<(), String> {
        Err(NO_GIT_WRITES.to_string())
    }

    fn land(&self, _files: &[GeneratedFile], _message: &str) -> Result<(), String> {
        Err(NO_GIT_WRITES.to_string())
    }
}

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
    let loaded = smol::block_on(load(repo, true)).map_err(|error| format!("{error:#}"))?;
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
    apply(proposal, &actions_call(), &GhForge::new(), &GitWrites)
}
