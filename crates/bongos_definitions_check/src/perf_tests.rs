//! The wall-clock budget of the check over a large tree. The only place this crate reads the
//! clock.

use std::time::{Duration, Instant};

use bongos_project_repo_model::checks::SizeLimits;
use bongos_project_repo_model::task_parses;

use crate::test_trees::{FULL, large_checkout, settings, task_files};
use crate::{MachineFacts, check, load_checkout};

const BUDGET: Duration = Duration::from_secs(5);

/// Loads and checks the 5,000-task tree within `BUDGET`. The budget is for the unoptimized test
/// profile on a quiet machine, where the run measured about 4 s. Run it with the `perf` nextest
/// profile: `BONGOS_NEXTEST_PROFILE=perf` and `--run-ignored only`.
#[test]
#[ignore = "wall-clock budget; run with --ignored or the perf profile"]
fn loading_and_checking_5000_tasks_stays_within_the_budget() {
    let (_dir, root) = large_checkout(FULL);
    let limits = SizeLimits {
        text_file_limit_bytes: 1 << 20,
        image_limit_bytes: 1 << 20,
    };
    let parses_before = task_parses();
    let started = Instant::now();
    let (files, problems) = load_checkout(&root, &limits).expect("load");
    let report = check(&files, &MachineFacts::none(), &settings());
    let elapsed = started.elapsed();
    assert!(elapsed < BUDGET, "took {elapsed:?}, budget {BUDGET:?}");
    assert!(problems.is_empty(), "{problems:?}");
    assert!(
        report.problems.is_empty(),
        "{:?}",
        &report.problems[..report.problems.len().min(3)]
    );
    for path in files.paths() {
        assert_eq!(files.reads_of(path), 1, "{path}");
    }
    assert_eq!(task_parses() - parses_before, task_files(FULL));
}
