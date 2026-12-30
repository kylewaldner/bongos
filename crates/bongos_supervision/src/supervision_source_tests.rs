//! The definitions a [`StoreSupervision`] shows are read with git off the main thread and kept:
//! its readers run no git, find nothing before the read, and look the files up after it. Over a
//! real project repository in its own `TempDir`.

use std::sync::Arc;

use bongos_project_repo::{
    CreateRequest, Git, LayoutTemplates, ProjectRepo, RepositoryLocations, StateApplyHooks,
    StateHandle, StateStore,
};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use futures::executor::block_on;
use gpui::TestAppContext;
use tempfile::TempDir;

use crate::supervision_source::{
    DefinitionsRead, StoreSupervision, SupervisionSource as _, compatibility_missing,
};

/// A project made by the repository, its creation commit recorded as verified; with the text of
/// its `project.toml` on disk.
fn verified_project() -> (ProjectRepo, String, TempDir) {
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let mut locations =
        RepositoryLocations::load(root.join("state").join("project-repositories.toml")).unwrap();
    let created = block_on(ProjectRepo::create_with(
        CreateRequest {
            title: "Definitions".to_string(),
            folder: root.join("definitions-read"),
            layout: LayoutTemplates::default(),
            repositories: Vec::new(),
            remote: None,
        },
        &mut locations,
        || Git::locate().map(Git::isolated),
    ))
    .unwrap();
    let location = created.location().clone();
    drop(created);
    let writer =
        Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap());
    let git = Git::locate().expect("git is installed").isolated();
    let commit = block_on(git.run(&location.repository, &["rev-parse", "HEAD"])).unwrap();
    writer
        .transact(|tx| {
            tx.set_verified_commit(
                &commit,
                Arc::new(crate::roll_coordinator_tests::definitions()),
            )
        })
        .unwrap();
    let project_toml = std::fs::read_to_string(
        location
            .repository
            .join(DEFINITIONS_DIR)
            .join("project.toml"),
    )
    .unwrap();
    let repo = ProjectRepo::new(location, git).with_state(StateHandle::Writer(writer));
    (repo, project_toml, temp)
}

#[gpui::test]
async fn definitions_are_read_in_the_background_then_looked_up(cx: &mut TestAppContext) {
    let (repo, project_toml, _temp) = verified_project();
    let source = StoreSupervision::new(repo);

    // Before a read the readers run no git and find nothing; the compatibility row waits.
    assert!(!source.definitions_read());
    assert_eq!(source.definition_text("project.toml"), None);
    assert!(!compatibility_missing(&source));

    let reading = cx.update(|cx| source.read_definitions(cx));
    // Starting the read returns at once: git runs on the background executor.
    assert_eq!(source.definition_text("project.toml"), None);
    reading.await;

    assert!(source.definitions_read());
    assert_eq!(source.definition_text("project.toml"), Some(project_toml));
    assert_eq!(cx.update(|cx| cx.default_global::<DefinitionsRead>().0), 1);

    // Read once per commit: asking again reads nothing.
    cx.update(|cx| source.read_definitions(cx)).await;
    cx.update(|cx| source.request_definitions(cx));
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| cx.default_global::<DefinitionsRead>().0), 1);
}
