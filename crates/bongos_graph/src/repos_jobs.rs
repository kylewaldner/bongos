//! The repositories a lane job works in besides its primary one, for the lanes' job start
//! ([`bongos_lanes::JobRepositories`]): those its task lists after the first.

use bongos_graph_model::repos::task_repositories;
use bongos_lanes_model::{JobRecord, RunSubject};
use bongos_work_model::store::WorkTree;

/// The repositories of `job`'s task after the primary (the first), in the order the task lists
/// them; none for a job on no task, a task not in `tree`, and a task in one repository.
pub fn job_repositories(job: &JobRecord, tree: &WorkTree) -> Vec<String> {
    let RunSubject::Task(task) = &job.subject else {
        return Vec::new();
    };
    let Some(file) = tree.task_by_id(&task.0).and_then(|task| task.file.as_ref()) else {
        return Vec::new();
    };
    task_repositories(file).into_iter().skip(1).collect()
}
