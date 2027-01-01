//! The listing of what a setup writes, shared by the window's confirmation, the regenerate window
//! and the setup command: one [`PlannedWrite`] per file, read from the default branch of its
//! repository through the same comparison [`apply`](crate::set_up::apply) makes. A file that cannot
//! be read is listed as a failed read, never as unchanged.

use bongos_forge::{CallOptions, Forge, RepoRef};
use bongos_hosted_model::generate::{FileTarget, WORKFLOWS_DIR};
use bongos_hosted_model::setup::{FileChange, PlannedWrite, SetupListing, Target};

use crate::set_up::{
    Current, FileChange as RegenerateChange, Proposal, RegeneratePlan, current, declared_branch,
    default_branch,
};

fn target_of(target: FileTarget) -> Target {
    match target {
        FileTarget::WorkflowHost => Target::WorkflowHost,
        FileTarget::ProjectRepository => Target::ProjectRepository,
    }
}

/// What setting up `proposal` does with each of its files, read on the default branch of the
/// repository each belongs in. Reads only; writes nothing.
pub fn listing(proposal: &Proposal, forge: &dyn Forge, call: &CallOptions) -> SetupListing {
    let project = proposal.project.as_ref().unwrap_or(&proposal.host);
    let declared = declared_branch(&proposal.plan);
    let branch_of = |target: FileTarget| -> (&RepoRef, Result<String, String>) {
        let (repo, declared) = match target {
            FileTarget::WorkflowHost => (&proposal.host, declared),
            FileTarget::ProjectRepository => (project, None),
        };
        let branch = default_branch(forge, call, repo, declared)
            .map_err(|error| format!("reading the default branch of {repo}: {error}"));
        (repo, branch)
    };
    let host = branch_of(FileTarget::WorkflowHost);
    let wake = branch_of(FileTarget::ProjectRepository);
    let writes = proposal
        .files
        .iter()
        .map(|file| {
            let (repo, branch) = match file.target {
                FileTarget::WorkflowHost => &host,
                FileTarget::ProjectRepository => &wake,
            };
            let change = match branch {
                Err(error) => FileChange::ReadFailed(error.clone()),
                Ok(branch) => match current(forge, call, repo, file, branch) {
                    Ok(Current::Same) => FileChange::Unchanged,
                    Ok(Current::Missing) => FileChange::New,
                    Ok(Current::Differs) => FileChange::Changed,
                    Ok(Current::EditedByHand) => FileChange::EditedByHand,
                    Err(error) => FileChange::ReadFailed(error.to_string()),
                },
            };
            PlannedWrite {
                target: target_of(file.target),
                path: file.path.clone(),
                change,
            }
        })
        .collect();
    SetupListing { writes }
}

/// The bongos workflow files `repo` holds now (their full paths in the repository), read with the
/// token of `call`. A repository with no workflows folder holds none; a repository that cannot be
/// read, or any other failure, is an error and never an empty list.
pub fn existing_workflows(
    forge: &dyn Forge,
    call: &CallOptions,
    repo: &RepoRef,
) -> Result<Vec<String>, String> {
    forge
        .list_dir(call, repo, WORKFLOWS_DIR)
        .map(Option::unwrap_or_default)
        .map_err(|error| format!("listing {WORKFLOWS_DIR} of {repo}: {error}"))
}

/// The listing of a regeneration plan, so the regenerate window and the setup show one wording.
pub fn regenerate_listing(plan: &RegeneratePlan) -> SetupListing {
    let writes = plan
        .files
        .iter()
        .map(|file| PlannedWrite {
            target: target_of(file.target),
            path: file.path.clone(),
            change: match file.change {
                RegenerateChange::Unchanged => FileChange::Unchanged,
                RegenerateChange::Create => FileChange::New,
                RegenerateChange::Replace => FileChange::Changed,
                RegenerateChange::KeepEdited => FileChange::EditedByHand,
                RegenerateChange::OfferDelete => FileChange::Kept,
            },
        })
        .collect();
    SetupListing { writes }
}
