//! Reads and parses over a generated tree of 550 tasks (the full 5,000-task tree is the perf
//! test's; see its note): each file is read once and each task file parsed
//! once, however many rules look at it.

use bongos_project_repo::CheckSettings;
use bongos_project_repo_model::checks::SizeLimits;
use bongos_project_repo_model::task_parses;

use crate::test_trees::{SMALL, large_checkout, task_files};
use crate::{MachineFacts, check, load_checkout};

fn limits() -> SizeLimits {
    SizeLimits {
        text_file_limit_bytes: 1 << 20,
        image_limit_bytes: 1 << 20,
    }
}

#[test]
fn every_file_of_a_large_tree_is_read_once() {
    let (_dir, root) = large_checkout(SMALL);
    let (files, problems) = load_checkout(&root, &limits()).expect("load");
    assert!(problems.is_empty(), "{problems:?}");
    // Task files, project.toml, the lane table and the workflow's two files.
    assert_eq!(files.len(), task_files(SMALL) + 4);
    assert_eq!(files.reads(), 0);
    let report = check(&files, &MachineFacts::none(), &CheckSettings::shipped());
    let _ = report;
    for path in files.paths() {
        assert_eq!(files.reads_of(path), 1, "{path}");
    }
    assert_eq!(files.reads(), files.len());
}

#[test]
fn each_task_file_of_a_large_tree_is_parsed_once() {
    let (_dir, root) = large_checkout(SMALL);
    let (files, _) = load_checkout(&root, &limits()).expect("load");
    let before = task_parses();
    let report = check(&files, &MachineFacts::none(), &CheckSettings::shipped());
    assert!(
        report.problems.is_empty(),
        "{:?}",
        &report.problems[..report.problems.len().min(3)]
    );
    assert_eq!(task_parses() - before, task_files(SMALL));
}
