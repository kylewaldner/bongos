//! The dispatcher's branch sync under a remote authority: the timed snapshots of a running job,
//! and the task branch its end gives back.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use bongos_lanes_model::{LaneId, LaneState, TaskId};
use bongos_project_repo::GithubLanesSettings;
use bongos_work_engine::branch_sync::{RunWork, SnapshotGate, SyncTarget, snapshot_every, wip_ref};
use bongos_workflow::RunStatus;
use futures::channel::oneshot;
use gpui::{TestAppContext, UpdateGlobal as _};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::dispatcher::Dispatcher;
use crate::dispatcher_tests::{Harness, SNAPSHOT_INTERVAL, finish, start, start_request};
use crate::job_trees::JobTrees;
use crate::lane_tree_tests::git;
use crate::remote_claims_tests::{FakeRemote, remote_harness, task_claim};
use crate::store::put_lane;

/// A repository `app` whose `origin` is a local bare repository, with the task branch `t1` (not
/// on `origin` yet) and a lane's run worktree on the run branch `run1` cut from it.
struct Repo {
    _temp: TempDir,
    origin: PathBuf,
    checkout: PathBuf,
    tree: PathBuf,
}

impl Repo {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let base = temp.path().canonicalize().unwrap();
        git(&base, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        let origin = base.join("origin.git");
        let checkout = base.join("app");
        std::fs::create_dir_all(&checkout).unwrap();
        git(&checkout, &["init", "-q", "-b", "main"]);
        std::fs::write(checkout.join("a.txt"), "committed\n").unwrap();
        git(&checkout, &["add", "a.txt"]);
        git(&checkout, &["commit", "-q", "-m", "first"]);
        let url = format!("file://{}", origin.display());
        git(&checkout, &["remote", "add", "origin", &url]);
        git(&checkout, &["push", "-q", "origin", "main"]);
        git(&checkout, &["branch", "t1"]);
        let tree = base.join("lane-tree");
        let tree_text = tree.to_string_lossy().into_owned();
        git(
            &checkout,
            &["worktree", "add", "-q", "-b", "run1", &tree_text, "t1"],
        );
        Self {
            _temp: temp,
            origin,
            checkout,
            tree,
        }
    }

    fn target(&self) -> SyncTarget {
        SyncTarget::new("app", &self.checkout)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
    }

    fn trees(&self) -> JobTrees {
        let mut trees = JobTrees::new("app", self.tree.clone());
        trees.set_branch("app".to_string(), "run1".to_string());
        trees
    }

    fn work(&self) -> RunWork {
        RunWork {
            worktree: self.tree.clone(),
            run_branch: "run1".to_string(),
        }
    }

    fn origin_tip(&self, reference: &str) -> Option<String> {
        tip(&self.origin, reference)
    }

    fn snapshot(&self) -> Option<String> {
        self.origin_tip(&wip_ref("a"))
    }

    /// The text of `path` in `commit` on `origin`.
    fn show(&self, commit: &str, path: &str) -> String {
        git(&self.origin, &["show", &format!("{commit}:{path}")])
    }
}

#[allow(clippy::disallowed_methods)]
fn tip(dir: &Path, reference: &str) -> Option<String> {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["rev-parse", "--verify", "--quiet", reference])
        .output()
        .unwrap();
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Turns `github_lanes.enabled` to `enabled`.
fn set_sync(enabled: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        if cx.try_global::<SettingsStore>().is_none() {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            GithubLanesSettings::register(cx);
        }
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.github_lanes.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

/// A remote harness whose job runs in `repo`'s run worktree, its task branch `t1` syncing with
/// `repo`'s `origin`.
fn synced_harness(remote: &Arc<FakeRemote>, repo: &Repo) -> Harness {
    let harness = remote_harness(remote);
    *harness.host.job_trees.borrow_mut() = Some(repo.trees());
    *harness.host.sync_target.borrow_mut() = Some((repo.target(), "t1".to_string()));
    harness
}

/// Waits until `count` task branches were given back.
async fn given_back(harness: &Harness, count: usize) {
    while harness.host.given_back.borrow().len() < count {
        let (sender, receiver) = oneshot::channel();
        harness.host.given_back_waiters.borrow_mut().push(sender);
        receiver.await.ok();
    }
}

/// The timed snapshots of `run` the dispatcher keeps, by their gate.
fn snapshot_gate(dispatcher: &Dispatcher, run: &str) -> Option<SnapshotGate> {
    dispatcher
        .0
        .snapshots
        .borrow()
        .get(run)
        .map(|(_, gate)| gate.clone())
}

/// Whether `gate` is closed: a timed snapshot at a tick after it is never taken.
async fn closed(gate: &SnapshotGate, repo: &Repo) -> bool {
    let mut taken = 0;
    snapshot_every(
        futures::stream::iter([()]),
        gate,
        &repo.target(),
        "a",
        &repo.work(),
        bongos_work_engine::branch_sync::SnapshotGuard::default,
        |_| taken += 1,
    )
    .await;
    taken == 0
}

fn given(lane: u32, pushed: Result<(), String>) -> (LaneId, TaskId, Result<(), String>) {
    (LaneId::new("build", lane), TaskId::new("a"), pushed)
}

#[gpui::test]
async fn a_running_job_pushes_timed_snapshots_and_a_failed_end_keeps_the_last(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    set_sync(true, cx);
    let repo = Repo::new();
    let remote = Arc::new(FakeRemote::default());
    let harness = synced_harness(&remote, &repo);
    let started = start(&harness, start_request(), cx).await;
    let dispatcher = started.dispatcher.as_ref().unwrap();
    let run = harness.run_of("a");
    let gate = snapshot_gate(dispatcher, &run).expect("the job's timed snapshots run");
    std::fs::write(repo.tree.join("c.txt"), "timed\n").unwrap();

    // A tick takes a snapshot; closing the gate waits until it is pushed.
    cx.executor().advance_clock(SNAPSHOT_INTERVAL);
    gate.close().await;
    let timed = repo.snapshot().expect("the timed snapshot is pushed");
    assert_eq!(repo.show(&timed, "c.txt"), "timed");

    std::fs::write(repo.tree.join("c.txt"), "last\n").unwrap();
    harness.set_run("a", RunStatus::Failed, cx);
    given_back(&harness, 1).await;

    assert_eq!(*harness.host.given_back.borrow(), [given(1, Ok(()))]);
    assert!(snapshot_gate(dispatcher, &run).is_none());
    assert_eq!(
        repo.origin_tip("refs/heads/t1"),
        tip(&repo.checkout, "refs/heads/t1"),
        "the task branch is pushed"
    );
    // The timed snapshots stopped at the gate, so the end's snapshot is the last one.
    let last = repo.snapshot().expect("a failed job keeps its snapshot");
    assert_eq!(repo.show(&last, "c.txt"), "last");
}

#[gpui::test]
async fn a_jobs_end_closes_its_snapshot_gate_then_gives_back_and_releases(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    set_sync(true, cx);
    let repo = Repo::new();
    let remote = Arc::new(FakeRemote::default());
    let harness = synced_harness(&remote, &repo);
    let started = start(&harness, start_request(), cx).await;
    let dispatcher = started.dispatcher.as_ref().unwrap();
    let gate = snapshot_gate(dispatcher, &harness.run_of("a")).unwrap();
    std::fs::write(repo.tree.join("c.txt"), "work\n").unwrap();

    harness.update_graph(|tasks| finish(tasks, "a"));
    harness.set_run("a", RunStatus::Succeeded, cx);
    given_back(&harness, 1).await;
    cx.run_until_parked();

    assert_eq!(*harness.host.given_back.borrow(), [given(1, Ok(()))]);
    assert!(dispatcher.0.snapshots.borrow().is_empty());
    assert!(closed(&gate, &repo).await, "the end closed the gate");
    assert_eq!(
        repo.origin_tip("refs/heads/t1"),
        tip(&repo.checkout, "refs/heads/t1")
    );
    assert_eq!(repo.snapshot(), None, "a success deletes the snapshot");
    // The claim is released after the push, the work still marked done: the done owner was not
    // cleared while the push held the release back.
    let released = task_claim(&remote, "a").expect("the done record stays");
    assert_eq!(
        released.owner(),
        None,
        "the claim is released after the push"
    );
    assert_eq!(released.state, Some(bongos_lanes_model::OwnerState::Done));
    assert_eq!(released.finished.len(), 1, "{released:?}");
    // Once released, the done owner may go.
    assert!(!harness.state().owners.contains_key(&TaskId::new("a")));
}

#[gpui::test]
async fn the_job_of_a_paused_lane_still_gives_its_work_back(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    set_sync(true, cx);
    let repo = Repo::new();
    let remote = Arc::new(FakeRemote::default());
    let harness = synced_harness(&remote, &repo);
    let started = start(&harness, start_request(), cx).await;
    let dispatcher = started.dispatcher.as_ref().unwrap();
    std::fs::write(repo.tree.join("c.txt"), "paused work\n").unwrap();
    // The lane was paused while its job ran: the job's end leaves it with no change to make.
    let mut lane = harness.lane("build", 1);
    lane.state = LaneState::Paused;
    harness.writer.transact(|tx| put_lane(tx, &lane)).unwrap();

    harness.set_run("a", RunStatus::Failed, cx);
    given_back(&harness, 1).await;

    assert_eq!(harness.lane("build", 1).state, LaneState::Paused);
    assert_eq!(*harness.host.given_back.borrow(), [given(1, Ok(()))]);
    assert!(dispatcher.0.snapshots.borrow().is_empty());
    assert_eq!(
        repo.origin_tip("refs/heads/t1"),
        tip(&repo.checkout, "refs/heads/t1"),
        "the task branch is pushed"
    );
    let snapshot = repo.snapshot().expect("the work is in the snapshot");
    assert_eq!(repo.show(&snapshot, "c.txt"), "paused work");
}

#[gpui::test]
async fn with_the_setting_off_nothing_is_snapshot_or_pushed(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    set_sync(false, cx);
    let repo = Repo::new();
    let remote = Arc::new(FakeRemote::default());
    let harness = synced_harness(&remote, &repo);
    let started = start(&harness, start_request(), cx).await;
    let dispatcher = started.dispatcher.as_ref().unwrap();
    assert!(dispatcher.0.snapshots.borrow().is_empty(), "no timer");
    std::fs::write(repo.tree.join("c.txt"), "work\n").unwrap();

    cx.executor().advance_clock(SNAPSHOT_INTERVAL);
    harness.update_graph(|tasks| finish(tasks, "a"));
    harness.set_run("a", RunStatus::Succeeded, cx);

    assert!(harness.host.given_back.borrow().is_empty());
    assert_eq!(repo.origin_tip("refs/heads/t1"), None);
    assert_eq!(repo.snapshot(), None);
    // Released as before; the finished task's record stays, marked done and owned by nobody.
    let released = task_claim(&remote, "a").expect("the done record stays");
    assert_eq!(released.owner(), None, "released as before");
    assert_eq!(released.state, Some(bongos_lanes_model::OwnerState::Done));
}

#[gpui::test]
async fn a_job_ending_with_nothing_to_give_back_still_closes_its_snapshot_gate(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    set_sync(true, cx);
    let repo = Repo::new();
    let remote = Arc::new(FakeRemote::default());
    let harness = synced_harness(&remote, &repo);
    let started = start(&harness, start_request(), cx).await;
    let dispatcher = started.dispatcher.as_ref().unwrap();
    let gate = snapshot_gate(dispatcher, &harness.run_of("a")).unwrap();

    // The setting went off while the job ran: its end has no branch to give back.
    set_sync(false, cx);
    harness.update_graph(|tasks| finish(tasks, "a"));
    harness.set_run("a", RunStatus::Succeeded, cx);

    assert!(harness.host.given_back.borrow().is_empty());
    assert!(dispatcher.0.snapshots.borrow().is_empty());
    assert!(closed(&gate, &repo).await, "the end closed the gate");
    cx.executor().advance_clock(SNAPSHOT_INTERVAL);
    assert_eq!(repo.snapshot(), None, "no timed snapshot after the end");
    assert_eq!(repo.origin_tip("refs/heads/t1"), None);
}

/// A remote harness whose job runs in a fresh run worktree the engine made (no lane trees): the
/// run worktree of `repo`.
fn fresh_harness(remote: &Arc<FakeRemote>, repo: &Repo) -> Harness {
    let harness = remote_harness(remote);
    *harness.engine.run_worktree.borrow_mut() = Some(repo.work());
    *harness.host.sync_target.borrow_mut() = Some((repo.target(), "t1".to_string()));
    harness
}

#[gpui::test]
async fn a_job_in_a_fresh_run_worktree_pushes_timed_snapshots_and_gives_its_work_back(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    set_sync(true, cx);
    let repo = Repo::new();
    let remote = Arc::new(FakeRemote::default());
    let harness = fresh_harness(&remote, &repo);
    let started = start(&harness, start_request(), cx).await;
    let dispatcher = started.dispatcher.as_ref().unwrap();
    let run = harness.run_of("a");
    let gate = snapshot_gate(dispatcher, &run).expect("the fresh tree's timed snapshots run");
    let lane = LaneId::new("build", 1);
    assert_eq!(
        cx.update(|cx| crate::job_trees::job_work(&lane, cx)),
        Some(repo.work()),
        "the job's work is its fresh run worktree"
    );
    std::fs::write(repo.tree.join("c.txt"), "timed\n").unwrap();

    cx.executor().advance_clock(SNAPSHOT_INTERVAL);
    gate.close().await;
    let timed = repo.snapshot().expect("the timed snapshot is pushed");
    assert_eq!(repo.show(&timed, "c.txt"), "timed");

    std::fs::write(repo.tree.join("c.txt"), "last\n").unwrap();
    harness.set_run("a", RunStatus::Failed, cx);
    given_back(&harness, 1).await;
    assert_eq!(*harness.host.given_back.borrow(), [given(1, Ok(()))]);
    let last = repo.snapshot().expect("a failed job keeps its snapshot");
    assert_eq!(
        repo.show(&last, "c.txt"),
        "last",
        "the end took a last snapshot"
    );
}

/// A run worktree an earlier, failed job of the lane left in the lane's entry.
fn stale_work() -> bongos_work_engine::branch_sync::RunWork {
    bongos_work_engine::branch_sync::RunWork {
        worktree: std::path::PathBuf::from("stale-worktree-of-an-earlier-job"),
        run_branch: "stale-run".to_string(),
    }
}

#[gpui::test]
async fn a_start_with_no_run_worktree_yet_does_not_use_the_lanes_earlier_work(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    set_sync(true, cx);
    let repo = Repo::new();
    let remote = Arc::new(FakeRemote::default());
    // The engine has no worktree for the run (it still waits on its preflight).
    let harness = remote_harness(&remote);
    *harness.host.sync_target.borrow_mut() = Some((repo.target(), "t1".to_string()));
    let lane = LaneId::new("build", 1);
    cx.update(|cx| crate::job_trees::CurrentRunWork::set(lane.clone(), stale_work(), cx));

    let started = start(&harness, start_request(), cx).await;
    let dispatcher = started.dispatcher.as_ref().unwrap();

    assert_eq!(cx.update(|cx| crate::job_trees::job_work(&lane, cx)), None);
    assert!(dispatcher.0.snapshots.borrow().is_empty(), "no timer");
}

#[gpui::test]
async fn a_start_replaces_the_lanes_earlier_run_worktree_entry(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    set_sync(true, cx);
    let repo = Repo::new();
    let remote = Arc::new(FakeRemote::default());
    let harness = fresh_harness(&remote, &repo);
    let lane = LaneId::new("build", 1);
    cx.update(|cx| crate::job_trees::CurrentRunWork::set(lane.clone(), stale_work(), cx));

    let _started = start(&harness, start_request(), cx).await;

    assert_eq!(
        cx.update(|cx| crate::job_trees::job_work(&lane, cx)),
        Some(repo.work()),
        "the new job's tree, not the failed job's"
    );
}

#[gpui::test]
async fn a_job_in_no_tree_takes_no_snapshot(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    set_sync(true, cx);
    let repo = Repo::new();
    let remote = Arc::new(FakeRemote::default());
    let harness = remote_harness(&remote);
    *harness.host.sync_target.borrow_mut() = Some((repo.target(), "t1".to_string()));
    let started = start(&harness, start_request(), cx).await;
    let dispatcher = started.dispatcher.as_ref().unwrap();
    assert!(
        dispatcher.0.snapshots.borrow().is_empty(),
        "no tree, no timer"
    );
    let lane = LaneId::new("build", 1);
    assert_eq!(cx.update(|cx| crate::job_trees::job_work(&lane, cx)), None);
}

#[gpui::test]
async fn the_push_lands_before_the_release_so_a_job_that_dies_between_leaves_the_claim_held(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    set_sync(true, cx);
    let repo = Repo::new();
    let remote = Arc::new(FakeRemote::default());
    let harness = synced_harness(&remote, &repo);
    let _started = start(&harness, start_request(), cx).await;
    std::fs::write(repo.tree.join("c.txt"), "work\n").unwrap();
    // What the remote shows the moment the push answered, before the dispatcher goes on to the
    // release: all a process that dies there leaves behind.
    let seen: std::rc::Rc<std::cell::RefCell<Vec<(Option<String>, Option<String>)>>> =
        Default::default();
    {
        let seen = seen.clone();
        let remote = remote.clone();
        let origin = repo.origin.clone();
        *harness.host.on_given_back.borrow_mut() = Some(Box::new(move || {
            let owner = task_claim(&remote, "a")
                .and_then(|claim| claim.owner())
                .map(|owner| owner.lane.to_string());
            seen.borrow_mut()
                .push((tip(&origin, "refs/heads/t1"), owner));
        }));
    }

    harness.update_graph(|tasks| finish(tasks, "a"));
    harness.set_run("a", RunStatus::Succeeded, cx);
    given_back(&harness, 1).await;
    cx.run_until_parked();

    let pushed = tip(&repo.checkout, "refs/heads/t1");
    assert!(pushed.is_some());
    assert_eq!(
        *seen.borrow(),
        [(pushed.clone(), Some("build-1".to_string()))],
        "the work is on the remote and the lane still holds the task"
    );
    // The dispatcher that lived on released it after the push.
    assert_eq!(
        task_claim(&remote, "a").and_then(|claim| claim.owner()),
        None
    );
    assert_eq!(repo.origin_tip("refs/heads/t1"), pushed);
}

#[gpui::test]
async fn one_lane_holds_the_task_and_its_snapshot_ref(cx: &mut TestAppContext) {
    use crate::remote_claims::{ClaimOutcome, ClaimRequest, claim};
    cx.executor().allow_parking();
    set_sync(true, cx);
    let repo = Repo::new();
    let remote = Arc::new(FakeRemote::default());
    let harness = synced_harness(&remote, &repo);
    let started = start(&harness, start_request(), cx).await;
    let dispatcher = started.dispatcher.as_ref().unwrap();
    let gate = snapshot_gate(dispatcher, &harness.run_of("a")).unwrap();
    std::fs::write(repo.tree.join("c.txt"), "timed\n").unwrap();
    cx.executor().advance_clock(SNAPSHOT_INTERVAL);
    gate.close().await;
    let snapshot = repo
        .snapshot()
        .expect("the holding lane's snapshot is pushed");

    // A lane of another engine asks for the same task while it is held: it is not given it.
    let other = ClaimRequest {
        engine: bongos_project_repo_model::authority::EngineId::new("desk").unwrap(),
        lane: LaneId::new("build", 1),
        candidates: vec![TaskId::new("a")],
        runs_on: Some("desk".to_string()),
        replaces_previous: false,
        at: Some(0),
        runner: None,
        run: None,
        leaves: Default::default(),
        previous_kept: Default::default(),
        by_person: None,
    };
    let policy = bongos_project_repo_model::authority::RetryPolicy {
        max: 3,
        base_delay: std::time::Duration::from_millis(10),
        max_delay: std::time::Duration::from_millis(40),
    };
    let outcome = claim(
        remote.clone(),
        &other,
        policy,
        &crate::test_support::InstantWaiter::default(),
    )
    .await;
    assert!(
        !matches!(outcome, ClaimOutcome::Claimed { .. }),
        "{outcome:?}"
    );
    let holder = task_claim(&remote, "a").and_then(|claim| claim.owner());
    assert_eq!(
        holder.map(|owner| owner.lane.to_string()),
        Some("build-1".to_string())
    );
    // One job's timer writes the task's snapshot ref, and the ref is that job's work.
    assert_eq!(dispatcher.0.snapshots.borrow().len(), 1);
    assert_eq!(repo.snapshot(), Some(snapshot.clone()));
    assert_eq!(repo.show(&snapshot, "c.txt"), "timed");
}
