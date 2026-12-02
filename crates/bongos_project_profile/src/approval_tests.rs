use std::path::Path;

use bongos_project_repo::{ApprovalHook, ApprovalInput};
use bongos_project_repo_model::checks::{ApprovalOpinion, LiveFacts};
use bongos_project_repo_model::{
    Author, AuthorKind, ChangeMeta, ChangeSummary, DefinitionTree, FileChange, PersonAtKeyboard,
};
use bongos_work_model::commands::Context;

use crate::approval::{HOOK_NAME, NEEDS_PERSON, ProfileApprovalHook, opinion};

fn person() -> Author {
    Context::at_keyboard(PersonAtKeyboard::for_test()).author
}

fn summary(paths: &[&str]) -> ChangeSummary {
    ChangeSummary::default().with_files(
        paths
            .iter()
            .map(|path| (path.to_string(), FileChange::Modified))
            .collect(),
    )
}

/// What the hook says about a change of `paths` written by `author`.
fn judged(author: Author, paths: &[&str]) -> ApprovalOpinion {
    let summary = summary(paths);
    let meta = ChangeMeta::new("change", author);
    let live = LiveFacts::default();
    let tree = DefinitionTree::default();
    let input = ApprovalInput {
        change_id: "c1",
        project_id: "p1",
        summary: &summary,
        meta: &meta,
        live: &live,
        master: &tree,
        change: &tree,
        master_root: Path::new("/master"),
        change_root: Path::new("/change"),
        stamp_paths: &[],
    };
    ProfileApprovalHook.judge(&input)
}

const PROFILE_FILE: &str = "profiles/desk/profile.toml";

#[test]
fn an_agents_change_under_profiles_waits_for_a_person() {
    assert_eq!(
        judged(Author::agent("builder"), &[PROFILE_FILE]),
        ApprovalOpinion::NeedsPerson(NEEDS_PERSON.to_string())
    );
    assert_eq!(NEEDS_PERSON, "changes a project profile");
}

#[test]
fn a_workflows_change_under_profiles_waits_for_a_person() {
    assert_eq!(
        judged(
            Author::workflow("nightly"),
            &["tasks/a/task.toml", "profiles/desk/scripts/install.sh"]
        ),
        ApprovalOpinion::NeedsPerson(NEEDS_PERSON.to_string())
    );
}

#[test]
fn the_healer_and_an_unnamed_author_wait_too() {
    for author in [Author::healer("h"), Author::unattributed("tool")] {
        assert_eq!(
            judged(author, &[PROFILE_FILE]),
            ApprovalOpinion::NeedsPerson(NEEDS_PERSON.to_string())
        );
    }
    assert_eq!(
        opinion(&summary(&[PROFILE_FILE]), AuthorKind::PersonClaimed),
        ApprovalOpinion::NeedsPerson(NEEDS_PERSON.to_string())
    );
}

#[test]
fn a_persons_change_under_profiles_has_no_opinion() {
    assert_eq!(
        judged(person(), &[PROFILE_FILE]),
        ApprovalOpinion::NoOpinion
    );
}

#[test]
fn a_change_elsewhere_has_no_opinion() {
    assert_eq!(
        judged(
            Author::agent("builder"),
            &["tasks/a/task.toml", "profiles-x/y"]
        ),
        ApprovalOpinion::NoOpinion
    );
    assert_eq!(ProfileApprovalHook.name(), HOOK_NAME);
}
