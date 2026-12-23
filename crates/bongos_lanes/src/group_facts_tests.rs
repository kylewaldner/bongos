//! The behind cache of group branches: refreshed once per repository every interval on the
//! executor's clock, read by the picks only, kept through a failed fetch or count.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bongos_lanes_model::TaskId;
use bongos_work_model::groups::ProjectGroupDefaults;
use gpui::TestAppContext;

use crate::group_jobs::tests::{
    BRANCH, PROJECT, TestGroups, decl, group_graph, local, pick_now, register, started_workflows,
};
use crate::group_jobs::{GroupDecl, GroupJobs, UPDATE_WORKFLOW};
use crate::pick_extension::PickExtension as _;

use super::DEFAULT_REFRESH_INTERVAL_SECONDS;

const INTERVAL: Duration = Duration::from_secs(DEFAULT_REFRESH_INTERVAL_SECONDS);

/// A branch group `id` on branch `branch` of repository `repository`.
fn group(id: &str, branch: &str, repository: Option<&str>) -> GroupDecl {
    let mut decl = decl(Vec::new());
    decl.id = TaskId::new(id);
    decl.branch.name = branch.to_string();
    decl.branch.repository = repository.map(str::to_string);
    decl
}

fn with_repository(groups: &TestGroups, name: Option<&str>, path: &str) {
    groups
        .repositories
        .lock()
        .unwrap()
        .insert(name.map(str::to_string), PathBuf::from(path));
}

fn set_count(groups: &TestGroups, path: &str, branch: &str, count: u32) {
    groups
        .behind_counts
        .lock()
        .unwrap()
        .insert((PathBuf::from(path), branch.to_string()), count);
}

fn fetches(groups: &TestGroups) -> Vec<PathBuf> {
    groups.fetches.lock().unwrap().clone()
}

async fn refresh(jobs: &GroupJobs, cx: &mut TestAppContext) -> bool {
    let task = cx.update(|cx| jobs.refresh(PROJECT, cx));
    let changed = task.await;
    cx.run_until_parked();
    changed
}

// The first refresh with a branch group fetches at once; the next fetches nothing until the
// interval passed on the executor's clock, and then once for the repository, however many groups
// it holds.
#[gpui::test]
async fn a_repository_is_fetched_once_per_interval_for_all_of_its_groups(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    groups.set_groups(
        PROJECT,
        vec![group("g1", "one", None), group("g2", "two", None)],
    );
    with_repository(&groups, None, "/repo");
    set_count(&groups, "/repo", "one", 4);
    let jobs = GroupJobs::new(groups.clone());

    assert!(
        refresh(&jobs, cx).await,
        "the first counts change the cache"
    );
    assert_eq!(fetches(&groups), [PathBuf::from("/repo")]);
    assert_eq!(groups.counted.lock().unwrap().len(), 2);
    let path = PathBuf::from("/repo");
    assert_eq!(
        jobs.behind_fact(&path, "one").map(|fact| fact.count),
        Some(4)
    );
    assert_eq!(
        jobs.behind_fact(&path, "two").map(|fact| fact.count),
        Some(0)
    );

    assert!(!refresh(&jobs, cx).await);
    cx.executor()
        .advance_clock(INTERVAL - Duration::from_secs(1));
    assert!(!refresh(&jobs, cx).await);
    assert_eq!(fetches(&groups).len(), 1, "nothing before the interval");

    cx.executor().advance_clock(Duration::from_secs(1));
    set_count(&groups, "/repo", "one", 5);
    assert!(refresh(&jobs, cx).await);
    assert_eq!(fetches(&groups).len(), 2, "one fetch for both groups");
    assert_eq!(groups.counted.lock().unwrap().len(), 4);
    assert_eq!(
        jobs.behind_fact(&path, "one").map(|fact| fact.count),
        Some(5)
    );
}

// Two repositories are each fetched once, and the interval is kept per repository.
#[gpui::test]
async fn each_repository_is_fetched_once_on_its_own_interval(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    groups.set_groups(PROJECT, vec![group("g1", "one", Some("a"))]);
    with_repository(&groups, Some("a"), "/a");
    with_repository(&groups, Some("b"), "/b");
    let jobs = GroupJobs::new(groups.clone());

    refresh(&jobs, cx).await;
    assert_eq!(fetches(&groups), [PathBuf::from("/a")]);

    cx.executor().advance_clock(INTERVAL / 2);
    groups.set_groups(
        PROJECT,
        vec![
            group("g1", "one", Some("a")),
            group("g2", "two", Some("b")),
            group("g3", "three", Some("b")),
        ],
    );
    refresh(&jobs, cx).await;
    assert_eq!(
        fetches(&groups),
        [PathBuf::from("/a"), PathBuf::from("/b")],
        "a new repository is due at once; the other waits for its own interval"
    );

    cx.executor().advance_clock(INTERVAL / 2);
    refresh(&jobs, cx).await;
    assert_eq!(
        fetches(&groups),
        [
            PathBuf::from("/a"),
            PathBuf::from("/b"),
            PathBuf::from("/a")
        ]
    );
}

// A failed fetch or count keeps the last fact, and the repository is not tried again before the
// next interval.
#[gpui::test]
async fn a_failed_fetch_or_count_keeps_the_last_fact(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    groups.set_groups(PROJECT, vec![group("g1", "one", None)]);
    with_repository(&groups, None, "/repo");
    set_count(&groups, "/repo", "one", 7);
    let jobs = GroupJobs::new(groups.clone());
    let path = PathBuf::from("/repo");

    refresh(&jobs, cx).await;
    let first = jobs.behind_fact(&path, "one").unwrap();
    assert_eq!(first.count, 7);

    groups.fail_fetch.store(true, Ordering::SeqCst);
    set_count(&groups, "/repo", "one", 9);
    cx.executor().advance_clock(INTERVAL);
    assert!(!refresh(&jobs, cx).await);
    assert_eq!(fetches(&groups).len(), 2);
    assert_eq!(
        groups.counted.lock().unwrap().len(),
        1,
        "no count after a failed fetch"
    );
    assert_eq!(jobs.behind_fact(&path, "one"), Some(first.clone()));
    assert!(!refresh(&jobs, cx).await);
    assert_eq!(
        fetches(&groups).len(),
        2,
        "a failing repository waits its interval"
    );

    groups.fail_fetch.store(false, Ordering::SeqCst);
    groups.fail_count.store(true, Ordering::SeqCst);
    cx.executor().advance_clock(INTERVAL);
    assert!(!refresh(&jobs, cx).await);
    assert_eq!(fetches(&groups).len(), 3);
    assert_eq!(jobs.behind_fact(&path, "one"), Some(first));
}

// With no branch group a refresh fetches nothing and counts nothing.
#[gpui::test]
async fn no_branch_group_fetches_nothing(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    with_repository(&groups, None, "/repo");
    let jobs = GroupJobs::new(groups.clone());

    // The first refresh reads the user's defaults, which is a change of its own.
    refresh(&jobs, cx).await;
    cx.executor().advance_clock(INTERVAL);
    assert!(!refresh(&jobs, cx).await);
    assert!(fetches(&groups).is_empty());
    assert!(groups.counted.lock().unwrap().is_empty());
    assert_eq!(jobs.behind_fact(&PathBuf::from("/repo"), BRANCH), None);
}

// A group whose count reaches the threshold is offered its update on a free lane; until then no
// update is offered, and the dispatcher's passes and picks in between fetch nothing.
#[gpui::test]
async fn a_threshold_update_is_offered_once_the_count_reaches_the_threshold(
    cx: &mut TestAppContext,
) {
    let groups = Arc::new(TestGroups::default());
    let mut only = decl(Vec::new());
    only.branch.design_workflow = None;
    only.project = ProjectGroupDefaults {
        update_when_behind: Some(3),
        ..ProjectGroupDefaults::default()
    };
    groups.set_groups(PROJECT, vec![only]);
    with_repository(&groups, None, "/repo");
    set_count(&groups, "/repo", BRANCH, 2);
    let harness = local(&groups, PROJECT, group_graph(&[]), 1);
    register(&groups, cx);

    let started =
        crate::dispatcher_tests::start(&harness, crate::dispatcher_tests::start_request(), cx)
            .await;
    cx.run_until_parked();
    assert!(started_workflows(&harness).is_empty(), "2 is under 3");
    assert_eq!(fetches(&groups).len(), 1);

    set_count(&groups, "/repo", BRANCH, 3);
    pick_now(&started, cx);
    pick_now(&started, cx);
    assert!(
        started_workflows(&harness).is_empty(),
        "the cache still says 2"
    );
    assert_eq!(
        fetches(&groups).len(),
        1,
        "no pass or pick fetches before the interval"
    );

    cx.executor().advance_clock(INTERVAL);
    pick_now(&started, cx);
    assert_eq!(fetches(&groups).len(), 2);
    assert_eq!(started_workflows(&harness), [UPDATE_WORKFLOW]);
}
