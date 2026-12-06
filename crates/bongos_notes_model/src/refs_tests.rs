use std::fs;

use crate::{Resolution, resolve};

#[test]
fn resolve_prefers_the_task_then_the_project_then_reports_broken() {
    let temp = tempfile::tempdir().expect("tempdir");
    let task = temp.path().join("task");
    let project = temp.path().join("project");
    for dir in [&task, &project] {
        fs::create_dir_all(dir.join("notes")).expect("create dir");
    }
    fs::write(task.join("notes/spec.md"), "t").expect("write");
    fs::write(project.join("notes/spec.md"), "p").expect("write");
    fs::write(project.join("notes/only.md"), "p").expect("write");
    assert_eq!(
        resolve("notes/spec.md", &task, &project),
        Resolution::Task(task.join("notes/spec.md"))
    );
    assert_eq!(
        resolve("notes/only.md", &task, &project),
        Resolution::Project(project.join("notes/only.md"))
    );
    assert_eq!(
        resolve("notes/none.md", &task, &project),
        Resolution::Broken
    );
    assert_eq!(
        resolve("../project/notes/only.md", &task, &project),
        Resolution::Broken
    );
    let absolute = project.join("notes/only.md");
    assert_eq!(
        resolve(absolute.to_str().expect("utf8"), &task, &project),
        Resolution::Absolute(absolute)
    );
}
