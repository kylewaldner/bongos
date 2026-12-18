//! The `github` host verbs over a real project repository in a temporary directory: the profiles
//! and the workflow hashes read at a commit, and the preflight and prepare refusals.

use std::rc::Rc;
use std::sync::Arc;

use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_project_repo::{
    Git, Identity, Location, MAIN_BRANCH, ProjectRepo, StateApplyHooks, StateHandle, StateStore,
};
use futures::executor::block_on;
use gpui::{Task, TestAppContext};
use tempfile::TempDir;

use crate::github_host::{
    RunnerPreflight, preflight, prepare, profiles_at, project_workflow_hashes, set_runner_preflight,
};

const GITHUB_AUTHORITY: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n[authority]\nsystem = \"github\"\nhandoff = 1\n";
const LOCAL_AUTHORITY: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n";

/// A project repository inside `root` whose `definitions/` holds `files`, committed on `main`
/// once, with its state store open for writing.
fn project(root: &TempDir, files: &[(&str, &str)]) -> ProjectRepo {
    let folder = root.path().join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let location = Location {
        id: "project-1".to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    };
    let definitions = location.repository.join("definitions");
    for (path, text) in files {
        let path = definitions.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    std::fs::create_dir_all(&location.files).unwrap();
    let git = Git::locate().expect("git is installed").isolated();
    block_on(async {
        git.init_repo(&location.repository, MAIN_BRANCH)
            .await
            .unwrap();
        git.commit_all(&location.repository, "create", &Identity::default())
            .await
            .unwrap();
    });
    let writer =
        Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap());
    ProjectRepo::new(location, git).with_state(StateHandle::Writer(writer))
}

fn main_commit(repo: &ProjectRepo) -> String {
    block_on(
        repo.git()
            .run(&repo.location().repository, &["rev-parse", MAIN_BRANCH]),
    )
    .unwrap()
    .trim()
    .to_string()
}

#[test]
fn the_profiles_at_a_commit_leave_out_one_that_does_not_parse() {
    let root = TempDir::new().unwrap();
    let repo = project(
        &root,
        &[
            ("project.toml", GITHUB_AUTHORITY),
            (
                "profiles/desk/profile.toml",
                "schema = 1\nname = \"Desk\"\n",
            ),
            (
                "profiles/hosted/profile.toml",
                "schema = 1\nname = \"Hosted\"\n",
            ),
            (
                "profiles/broken/profile.toml",
                "schema = 1\nname = \"B\"\nspeed = 3\n",
            ),
            ("profiles/empty/notes.md", "no profile here\n"),
        ],
    );
    let commit = main_commit(&repo);

    let profiles = block_on(profiles_at(&repo, &commit)).unwrap();

    let mut names: Vec<String> = profiles
        .iter()
        .map(|profile| profile.name.clone())
        .collect();
    names.sort();
    assert_eq!(names, ["Desk", "Hosted"]);
}

#[test]
fn a_project_with_no_profiles_has_none() {
    let root = TempDir::new().unwrap();
    let repo = project(&root, &[("project.toml", GITHUB_AUTHORITY)]);
    let commit = main_commit(&repo);
    assert!(block_on(profiles_at(&repo, &commit)).unwrap().is_empty());
}

#[test]
fn each_project_workflow_hashes_as_a_run_copied_from_its_folder_records() {
    let root = TempDir::new().unwrap();
    let repo = project(
        &root,
        &[
            ("project.toml", GITHUB_AUTHORITY),
            ("workflows/build/workflow.toml", "name = \"build-it\"\n"),
            ("workflows/build/prompts/work.md", "Build it.\n"),
            ("workflows/check/workflow.toml", "name = \"check\"\n"),
            ("workflows/nameless/workflow.toml", "schema = 1\n"),
            ("workflows/no-definition/notes.md", "nothing\n"),
            ("workflows/loose.toml", "name = \"loose\"\n"),
        ],
    );
    let commit = main_commit(&repo);
    let folder = |name: &str| {
        repo.location()
            .repository
            .join("definitions/workflows")
            .join(name)
    };

    let hashes = block_on(project_workflow_hashes(&repo, &commit));

    let names: Vec<&str> = hashes.keys().map(String::as_str).collect();
    assert_eq!(names, ["build-it", "check"], "by the name, not the folder");
    assert_eq!(
        hashes["build-it"],
        bongos_workflow::definitions::definition_hash(&folder("build"))
    );
    assert_eq!(
        hashes["check"],
        bongos_workflow::definitions::definition_hash(&folder("check"))
    );
    assert_ne!(hashes["build-it"], hashes["check"]);
}

#[test]
fn a_commit_with_no_workflows_has_no_hashes() {
    let root = TempDir::new().unwrap();
    let repo = project(&root, &[("project.toml", GITHUB_AUTHORITY)]);
    let commit = main_commit(&repo);
    assert!(block_on(project_workflow_hashes(&repo, &commit)).is_empty());
    assert!(block_on(project_workflow_hashes(&repo, "not-a-commit")).is_empty());
}

#[gpui::test]
async fn preflight_and_prepare_refuse_under_local_authority(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let repo = project(&root, &[("project.toml", LOCAL_AUTHORITY)]);

    let refused = cx.update(|cx| preflight(repo.clone(), cx)).await;
    assert_eq!(refused.unwrap_err().to_string(), AUTHORITY_REFUSAL);
    let refused = cx.update(|cx| prepare(repo.clone(), cx)).await;
    assert_eq!(refused.unwrap_err().to_string(), AUTHORITY_REFUSAL);
}

#[gpui::test]
async fn preflight_runs_the_runner_preflight_that_was_set(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let repo = project(&root, &[("project.toml", GITHUB_AUTHORITY)]);

    // None set: nothing to run.
    let answer = cx.update(|cx| preflight(repo.clone(), cx)).await.unwrap();
    assert_eq!(answer["message"], "no runner preflight");

    // One that passes, for this project.
    let seen = Rc::new(std::cell::RefCell::new(Vec::new()));
    let passes: RunnerPreflight = {
        let seen = seen.clone();
        Rc::new(move |project, _| {
            seen.borrow_mut().push(project.to_string());
            Task::ready(Ok(()))
        })
    };
    cx.update(|cx| set_runner_preflight(passes, cx));
    let answer = cx.update(|cx| preflight(repo.clone(), cx)).await.unwrap();
    assert_eq!(answer["message"], "the runner preflight passed");
    assert_eq!(*seen.borrow(), ["project-1"]);

    // One that fails: its problems are the error.
    let fails: RunnerPreflight =
        Rc::new(|_, _| Task::ready(Err("gh is not installed".to_string())));
    cx.update(|cx| set_runner_preflight(fails, cx));
    let refused = cx.update(|cx| preflight(repo.clone(), cx)).await;
    assert_eq!(refused.unwrap_err().to_string(), "gh is not installed");
}
