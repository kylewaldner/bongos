//! The behind cache of group branches: refreshed once per repository every interval on the
//! executor's clock, read by the picks only, kept through a failed fetch or count.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bongos_lanes_model::{BehindFact, TaskId};
use bongos_work_model::groups::ProjectGroupDefaults;
use bongos_workflow::RunStatus;
use gpui::TestAppContext;

use crate::group_jobs::tests::{
    BRANCH, GROUP, PROJECT, TestGroups, decl, group_graph, local, pick_now, register,
    started_workflows,
};
use crate::group_jobs::{GroupDecl, GroupJobs, UPDATE_WORKFLOW};
use crate::pick_extension::PickExtension as _;

use super::{BehindCache, DEFAULT_REFRESH_INTERVAL_SECONDS, GIT_TIMEOUT};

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

/// A refresh, and whether it or the behind counts it started (which the next refresh reports)
/// changed the cache.
async fn refresh(jobs: &GroupJobs, cx: &mut TestAppContext) -> bool {
    let task = cx.update(|cx| jobs.refresh(PROJECT, cx));
    let changed = task.await;
    cx.run_until_parked();
    let behind = jobs.take_behind_changed(PROJECT);
    changed || behind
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

// Once an update job ends, the count from before it is forgotten: with the next fetch not
// answering, no second threshold update is offered on the old count, and the repository was due
// at once rather than after an interval.
#[gpui::test]
async fn an_ended_update_forgets_the_count_from_before_it(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    let mut only = decl(Vec::new());
    only.branch.design_workflow = None;
    only.project = ProjectGroupDefaults {
        update_when_behind: Some(3),
        ..ProjectGroupDefaults::default()
    };
    groups.set_groups(PROJECT, vec![only]);
    with_repository(&groups, None, "/repo");
    set_count(&groups, "/repo", BRANCH, 3);
    let harness = local(&groups, PROJECT, group_graph(&[]), 1);
    let jobs = register(&groups, cx);
    let path = PathBuf::from("/repo");

    let started =
        crate::dispatcher_tests::start(&harness, crate::dispatcher_tests::start_request(), cx)
            .await;
    cx.run_until_parked();
    pick_now(&started, cx);
    assert_eq!(started_workflows(&harness), [UPDATE_WORKFLOW]);
    assert_eq!(fetches(&groups).len(), 1);

    groups.hang_fetch.store(true, Ordering::SeqCst);
    harness.set_run(GROUP, RunStatus::Succeeded, cx);
    pick_now(&started, cx);
    assert_eq!(
        started_workflows(&harness),
        [UPDATE_WORKFLOW],
        "no second update"
    );
    assert_eq!(jobs.behind_fact(&path, BRANCH), None);
    assert_eq!(
        fetches(&groups).len(),
        2,
        "the repository is due at once after the update"
    );
    assert_eq!(
        groups.counted.lock().unwrap().len(),
        1,
        "the hung fetch counted nothing"
    );

    // The hung fetch fails after the guard; still no update on the old count.
    cx.executor().advance_clock(GIT_TIMEOUT);
    cx.run_until_parked();
    pick_now(&started, cx);
    assert_eq!(started_workflows(&harness), [UPDATE_WORKFLOW]);
    assert_eq!(jobs.behind_fact(&path, BRANCH), None);
}

// A refresh that started before a branch's fact was cleared records nothing for it; one that
// started after records again. At most one refresh of a repository is in flight.
#[test]
fn a_refresh_from_before_a_clear_records_nothing() {
    let mut cache = BehindCache::default();
    let path = PathBuf::from("/repo");
    let now = std::time::Instant::now();
    let fact = |count| BehindFact {
        count,
        at: bongos_work_model::now(),
    };

    let early = cache.take_due(&path, now, INTERVAL).unwrap();
    assert_eq!(
        cache.take_due(&path, now + INTERVAL, INTERVAL),
        None,
        "one in flight"
    );
    assert!(cache.record(&path, "one", early, fact(5)));
    cache.clear(&path, "one");
    assert_eq!(cache.fact(&path, "one"), None);
    assert!(
        !cache.record(&path, "one", early, fact(5)),
        "from before the clear"
    );
    assert_eq!(cache.fact(&path, "one"), None);
    cache.finish(&path);

    let late = cache
        .take_due(&path, now, INTERVAL)
        .expect("due at once after a clear");
    assert!(cache.record(&path, "one", late, fact(0)));
    assert_eq!(cache.fact(&path, "one").map(|fact| fact.count), Some(0));
}

// A fetch that never answers does not hold the records' refresh back, no second fetch of the
// repository starts while it is in flight, and after the guard it fails, keeping the last fact.
#[gpui::test]
async fn a_hung_fetch_holds_nothing_back_and_fails_after_the_guard(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    groups.set_groups(PROJECT, vec![group("g1", "one", None)]);
    with_repository(&groups, None, "/repo");
    *groups.interval.lock().unwrap() = Some(10);
    set_count(&groups, "/repo", "one", 7);
    let jobs = GroupJobs::new(groups.clone());
    let path = PathBuf::from("/repo");

    refresh(&jobs, cx).await;
    let first = jobs.behind_fact(&path, "one").unwrap();

    groups.hang_fetch.store(true, Ordering::SeqCst);
    cx.executor().advance_clock(Duration::from_secs(10));
    refresh(&jobs, cx).await;
    assert_eq!(fetches(&groups).len(), 2);

    // The records still refresh: a new group is read while the fetch hangs.
    groups.set_groups(
        PROJECT,
        vec![group("g1", "one", None), group("g2", "two", None)],
    );
    cx.executor().advance_clock(Duration::from_secs(10));
    assert!(refresh(&jobs, cx).await, "the new group is a change");
    assert_eq!(
        fetches(&groups).len(),
        2,
        "no second fetch while one is in flight"
    );

    cx.executor()
        .advance_clock(GIT_TIMEOUT - Duration::from_secs(10));
    cx.run_until_parked();
    assert_eq!(jobs.behind_fact(&path, "one"), Some(first.clone()));
    assert_eq!(groups.counted.lock().unwrap().len(), 1);

    groups.hang_fetch.store(false, Ordering::SeqCst);
    set_count(&groups, "/repo", "one", 8);
    assert!(refresh(&jobs, cx).await);
    assert_eq!(
        fetches(&groups).len(),
        3,
        "due again once the hung fetch failed"
    );
    assert_eq!(
        jobs.behind_fact(&path, "one").map(|fact| fact.count),
        Some(8)
    );
}

// A non-default interval is kept, an interval of 0 counts as 1 second, and the fact of a group
// no longer declared is dropped.
#[gpui::test]
async fn the_interval_setting_is_kept_and_a_dropped_group_is_forgotten(cx: &mut TestAppContext) {
    let groups = Arc::new(TestGroups::default());
    groups.set_groups(
        PROJECT,
        vec![group("g1", "one", None), group("g2", "two", None)],
    );
    with_repository(&groups, None, "/repo");
    *groups.interval.lock().unwrap() = Some(30);
    let jobs = GroupJobs::new(groups.clone());
    let path = PathBuf::from("/repo");

    refresh(&jobs, cx).await;
    assert_eq!(fetches(&groups).len(), 1);
    cx.executor().advance_clock(Duration::from_secs(29));
    refresh(&jobs, cx).await;
    assert_eq!(fetches(&groups).len(), 1, "nothing before 30 seconds");
    cx.executor().advance_clock(Duration::from_secs(1));
    refresh(&jobs, cx).await;
    assert_eq!(fetches(&groups).len(), 2);
    assert!(jobs.behind_fact(&path, "two").is_some());

    *groups.interval.lock().unwrap() = Some(0);
    refresh(&jobs, cx).await;
    assert_eq!(
        fetches(&groups).len(),
        2,
        "0 counts as 1 second, not every refresh"
    );
    cx.executor().advance_clock(Duration::from_secs(1));
    refresh(&jobs, cx).await;
    assert_eq!(fetches(&groups).len(), 3);

    groups.set_groups(PROJECT, vec![group("g1", "one", None)]);
    refresh(&jobs, cx).await;
    refresh(&jobs, cx).await;
    assert_eq!(
        jobs.behind_fact(&path, "two"),
        None,
        "g2 is no longer declared"
    );
    assert!(jobs.behind_fact(&path, "one").is_some());
}
