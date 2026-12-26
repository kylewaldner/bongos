//! The wall-clock budget of the check over a large tree. The only place this crate reads the
//! clock.

use std::time::{Duration, Instant};

use bongos_project_repo::CheckSettings;
use bongos_project_repo_model::checks::SizeLimits;

use crate::test_trees::{FULL, large_checkout};
use crate::{MachineFacts, check, load_checkout};

const BUDGET: Duration = Duration::from_secs(5);

#[test]
#[ignore = "wall-clock budget; run with --ignored or the perf profile"]
fn loading_and_checking_5000_tasks_stays_within_the_budget() {
    let (_dir, root) = large_checkout(FULL);
    let limits = SizeLimits {
        text_file_limit_bytes: 1 << 20,
        image_limit_bytes: 1 << 20,
    };
    let started = Instant::now();
    let (files, _) = load_checkout(&root, &limits).expect("load");
    let report = check(&files, &MachineFacts::none(), &CheckSettings::shipped());
    let elapsed = started.elapsed();
    let _ = report;
    assert!(elapsed < BUDGET, "took {elapsed:?}, budget {BUDGET:?}");
}
