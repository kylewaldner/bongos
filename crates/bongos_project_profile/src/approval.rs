//! The approval hook of project profiles: a person's change to a profile is approved by landing
//! it; nothing else approves one. No automatic scope (a lane's, a graph edit's, a healer's) may
//! approve a change under `profiles/`.

use bongos_project_repo::{ApprovalHook, ApprovalInput};
use bongos_project_repo_model::AuthorKind;
use bongos_project_repo_model::ChangeSummary;
use bongos_project_repo_model::checks::ApprovalOpinion;

use crate::definition_files::PROFILES_FOLDER;

/// The name of the hook.
pub const HOOK_NAME: &str = "project-profile";

/// Why a change waits for a person.
pub const NEEDS_PERSON: &str = "changes a project profile";

/// `NeedsPerson` for a change under `profiles/` whose author is not a person at the keyboard
/// (an agent, a workflow, the healer, nobody named, or a claimed person), else no opinion.
pub fn opinion(summary: &ChangeSummary, author: AuthorKind) -> ApprovalOpinion {
    let touches_profiles = summary.files.iter().any(|(path, _)| {
        path.strip_prefix(PROFILES_FOLDER)
            .is_some_and(|rest| rest.starts_with('/'))
    });
    if touches_profiles && author != AuthorKind::Person {
        ApprovalOpinion::NeedsPerson(NEEDS_PERSON.to_string())
    } else {
        ApprovalOpinion::NoOpinion
    }
}

pub struct ProfileApprovalHook;

impl ApprovalHook for ProfileApprovalHook {
    fn name(&self) -> &str {
        HOOK_NAME
    }

    fn judge(&self, input: &ApprovalInput) -> ApprovalOpinion {
        opinion(input.summary, input.meta.author.kind())
    }
}
