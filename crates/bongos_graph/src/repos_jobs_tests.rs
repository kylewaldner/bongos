//! The repositories a lane job works in besides its primary one, as the lanes ask them through
//! the registered source.

use bongos_lanes::JobRepositories;
use bongos_lanes_model::{JobRecord, RunSubject, TaskId};
use bongos_work_model::fixtures;
use bongos_work_model::store::WorkTree;
use gpui::TestAppContext;

use crate::repos_jobs::job_repositories;

/// A tree whose leaf `leaf` names `repository` and `repositories`, and the leaf's id.
fn tree(repository: Option<&str>, repositories: &[&str]) -> (WorkTree, String) {
    let mut task = fixtures::pr_ship("leaf");
    let file = fixtures::file_mut(&mut task);
    file.repository = repository.map(str::to_string);
    file.repositories = repositories.iter().map(|name| name.to_string()).collect();
    let tree = fixtures::tree(vec![task]);
    let id = fixtures::id_of(&tree, "leaf");
    (tree, id)
}

fn job(subject: RunSubject) -> JobRecord {
    JobRecord {
        run_id: "01928c4e-7b3a-7c2d-9e4f-0123456789ab".to_string(),
        subject,
        workflow: "build".to_string(),
        started: "2026-03-01T10:00:00Z".to_string(),
        definition_commit: None,
        extension: None,
    }
}

#[gpui::test]
fn a_job_on_a_task_in_two_repositories_gets_the_second_from_the_registered_source(
    cx: &mut TestAppContext,
) {
    let (tree, id) = tree(Some("app"), &["app", "docs"]);
    let on_task = job(RunSubject::Task(TaskId::new(&id)));
    assert!(
        cx.update(|cx| JobRepositories::extra(&on_task, &tree, "app", cx))
            .is_empty(),
        "nothing registered yet"
    );
    cx.update(|cx| JobRepositories::register(job_repositories, cx));
    assert_eq!(
        cx.update(|cx| JobRepositories::extra(&on_task, &tree, "app", cx)),
        ["docs"]
    );
}

#[test]
fn a_task_in_one_repository_or_no_task_registers_no_extra_repository() {
    for (repository, repositories) in [
        (Some("app"), &[][..]),
        (None, &["app"][..]),
        (Some("app"), &["app"][..]),
        (None, &[][..]),
    ] {
        let (tree, id) = tree(repository, repositories);
        assert!(
            job_repositories(&job(RunSubject::Task(TaskId::new(&id))), &tree).is_empty(),
            "{repository:?} {repositories:?}"
        );
    }
    let (tree, _) = tree(Some("app"), &["app", "docs"]);
    assert!(job_repositories(&job(RunSubject::Other("project".to_string())), &tree).is_empty());
    assert!(job_repositories(&job(RunSubject::Task(TaskId::new("gone"))), &tree).is_empty());
}

#[test]
fn every_repository_after_the_first_is_named_in_the_tasks_order() {
    let (tree, id) = tree(None, &["app", "wiki", "docs"]);
    assert_eq!(
        job_repositories(&job(RunSubject::Task(TaskId::new(&id))), &tree),
        ["wiki", "docs"]
    );
}
