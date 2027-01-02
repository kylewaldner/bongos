//! Branch sync against real git: a bare repository in a unique temporary directory is `origin`,
//! a clone of it is the checkout a start or a job end syncs, and a third repository moves the
//! remote's branches as another engine would.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use bongos_workflow_model::{FailureClass, FailureReason};
use gpui::{TestAppContext, UpdateGlobal as _};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::*;
use crate::settings::DEFAULT_BRANCH_TEMPLATE;

/// Runs git in `dir` with no user or system configuration, and returns its trimmed output.
fn git(dir: &Path, args: &[&str]) -> String {
    bongos_test_support::git::Isolation::new().git_in(dir, args)
}

struct Fixture {
    _temp: TempDir,
    base: PathBuf,
    /// The bare repository the checkout calls `origin`.
    remote: PathBuf,
    /// Makes commits and moves the remote's branches.
    seed: PathBuf,
    /// The repository's checkout the sync runs on.
    checkout: PathBuf,
    /// The first commit of `main`.
    first: String,
}

impl Fixture {
    /// A remote whose `main` holds one commit, and a clone of it.
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        let remote = base.join("remote.git");
        let seed = base.join("seed");
        let checkout = base.join("checkout");
        git(&base, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
        std::fs::create_dir_all(&seed).unwrap();
        git(&seed, &["init", "-q", "-b", "main"]);
        git(&seed, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let url = format!("file://{}", remote.display());
        git(&seed, &["remote", "add", "origin", &url]);
        git(&seed, &["push", "-q", "origin", "main"]);
        git(&base, &["clone", "-q", &url, "checkout"]);
        let first = git(&seed, &["rev-parse", "main"]);
        Self {
            _temp: temp,
            base,
            remote,
            seed,
            checkout,
            first,
        }
    }

    fn target(&self) -> SyncTarget {
        SyncTarget::new("app", &self.checkout)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
    }

    /// A new commit on `parent`, made in the seed without moving any branch.
    fn commit_on(&self, parent: &str, message: &str) -> String {
        let tree = git(&self.seed, &["rev-parse", &format!("{parent}^{{tree}}")]);
        git(
            &self.seed,
            &["commit-tree", &tree, "-p", parent, "-m", message],
        )
    }

    /// Sets the remote's `branch` to `sha`, as another engine's push would.
    fn set_remote(&self, branch: &str, sha: &str) {
        git(
            &self.seed,
            &[
                "push",
                "-q",
                "origin",
                &format!("+{sha}:refs/heads/{branch}"),
            ],
        );
    }

    /// Sets the checkout's local `branch` to `sha`, a commit of the seed.
    fn set_local(&self, branch: &str, sha: &str) {
        git(&self.seed, &["update-ref", "refs/heads/carry", sha]);
        let seed = self.seed.to_string_lossy().into_owned();
        git(
            &self.checkout,
            &[
                "fetch",
                "-q",
                &seed,
                &format!("+refs/heads/carry:refs/heads/{branch}"),
            ],
        );
    }

    fn remote_tip(&self, branch: &str) -> Option<String> {
        tip(&self.remote, &format!("refs/heads/{branch}"))
    }

    fn local_tip(&self, branch: &str) -> Option<String> {
        tip(&self.checkout, &format!("refs/heads/{branch}"))
    }

    /// Installs a `pre-receive` hook in the remote that runs `body` after it adds a line to the
    /// returned file, one per push the remote receives.
    #[cfg(unix)]
    fn hook(&self, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let attempts = self.base.join("attempts");
        let hook = self.remote.join("hooks").join("pre-receive");
        let script = format!("#!/bin/sh\necho x >> '{}'\n{body}\n", attempts.display());
        std::fs::write(&hook, script).unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        attempts
    }
}

fn tip(dir: &Path, reference: &str) -> Option<String> {
    let output = bongos_test_support::git::Isolation::new()
        .output_in(dir, &["rev-parse", "--verify", "--quiet", reference]);
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn lines(path: &Path) -> usize {
    std::fs::read_to_string(path)
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

#[test]
fn a_fresh_task_is_cut_from_the_fetched_default_branch() {
    let fixture = Fixture::new();
    // The remote's main moved on after the checkout was cloned.
    let second = fixture.commit_on(&fixture.first, "second");
    fixture.set_remote("main", &second);

    let cut = smol::block_on(prepare_start(
        &fixture.target(),
        "t1",
        "main",
        None,
        BaseSource::Any,
    ))
    .unwrap();

    assert_eq!(
        cut,
        Cut::Fresh {
            sha: Some(second.clone())
        }
    );
    assert_eq!(
        tip(&fixture.checkout, "refs/remotes/origin/main"),
        Some(second)
    );
    assert_eq!(fixture.local_tip("t1"), None, "nothing is cut yet");
}

#[test]
fn with_no_remote_branch_the_task_is_cut_from_the_default_branch_as_before() {
    let fixture = Fixture::new();
    // First use: neither the remote nor the checkout has the task's branch.
    let cut = smol::block_on(prepare_start(
        &fixture.target(),
        "t1",
        "main",
        None,
        BaseSource::Any,
    ))
    .unwrap();
    assert_eq!(
        cut,
        Cut::Fresh {
            sha: Some(fixture.first.clone())
        }
    );
    assert_eq!(fixture.remote_tip("t1"), None);
}

#[test]
fn a_stacked_task_is_cut_from_its_fetched_parent() {
    let fixture = Fixture::new();
    let parent = fixture.commit_on(&fixture.first, "parent work");
    fixture.set_remote("p1", &parent);

    let cut = smol::block_on(prepare_start(
        &fixture.target(),
        "t1",
        "main",
        Some("p1"),
        BaseSource::Any,
    ))
    .unwrap();

    assert_eq!(
        cut,
        Cut::Fresh {
            sha: Some(parent.clone())
        }
    );
    assert_eq!(
        tip(&fixture.checkout, "refs/remotes/origin/p1"),
        Some(parent)
    );
}

#[test]
fn a_task_worked_ahead_of_its_parent_fetches_the_parents_pushed_branch() {
    let fixture = Fixture::new();
    let parent = fixture.commit_on(&fixture.first, "parent work");
    fixture.set_remote("p1", &parent);
    assert_eq!(fixture.local_tip("p1"), None, "the checkout has no p1 yet");

    // A leaf worked ahead of its parent is started with the parent's branch as its base.
    let cut = smol::block_on(prepare_start(
        &fixture.target(),
        "t1",
        "main",
        Some("p1"),
        BaseSource::Any,
    ))
    .unwrap();

    assert_eq!(
        cut,
        Cut::Fresh {
            sha: Some(parent.clone())
        }
    );
    assert_eq!(
        tip(&fixture.checkout, "refs/remotes/origin/p1"),
        Some(parent)
    );
}

#[test]
fn a_pushed_branch_is_continued() {
    let fixture = Fixture::new();
    let pushed = fixture.commit_on(&fixture.first, "work of another engine");
    fixture.set_remote("t1", &pushed);

    let cut = smol::block_on(prepare_start(
        &fixture.target(),
        "t1",
        "main",
        None,
        BaseSource::Any,
    ))
    .unwrap();

    assert_eq!(cut, Cut::Remote { sha: pushed });
    assert_eq!(fixture.local_tip("t1"), None, "the start makes the branch");
}

#[test]
fn a_stale_local_branch_is_fast_forwarded() {
    let fixture = Fixture::new();
    let older = fixture.commit_on(&fixture.first, "older");
    let newer = fixture.commit_on(&older, "newer");
    fixture.set_local("t1", &older);
    fixture.set_remote("t1", &newer);

    let cut = smol::block_on(prepare_start(
        &fixture.target(),
        "t1",
        "main",
        None,
        BaseSource::Any,
    ))
    .unwrap();

    assert_eq!(cut, Cut::Local);
    assert_eq!(fixture.local_tip("t1"), Some(newer.clone()));
    assert_eq!(fixture.remote_tip("t1"), Some(newer));
}

#[test]
fn a_stale_local_branch_checked_out_in_a_worktree_refuses_the_start_and_is_not_moved() {
    let fixture = Fixture::new();
    let older = fixture.commit_on(&fixture.first, "older");
    let newer = fixture.commit_on(&older, "newer");
    fixture.set_local("t1", &older);
    fixture.set_remote("t1", &newer);
    let tree = fixture.base.join("t1-tree");
    let tree_text = tree.to_string_lossy().into_owned();
    git(
        &fixture.checkout,
        &["worktree", "add", "-q", &tree_text, "t1"],
    );

    let error = smol::block_on(prepare_start(
        &fixture.target(),
        "t1",
        "main",
        None,
        BaseSource::Any,
    ))
    .unwrap_err();

    assert_eq!(error.reason, FailureReason::WorktreeUnavailable);
    assert!(error.message.contains(&tree_text), "{error}");
    assert_eq!(
        fixture.local_tip("t1"),
        Some(older.clone()),
        "nothing moved"
    );
    assert_eq!(git(&tree, &["rev-parse", "HEAD"]), older);
    assert_eq!(fixture.remote_tip("t1"), Some(newer));
}

#[test]
fn a_local_branch_ahead_of_the_remote_is_kept() {
    let fixture = Fixture::new();
    let older = fixture.commit_on(&fixture.first, "older");
    let newer = fixture.commit_on(&older, "newer");
    fixture.set_local("t1", &newer);
    fixture.set_remote("t1", &older);

    let cut = smol::block_on(prepare_start(
        &fixture.target(),
        "t1",
        "main",
        None,
        BaseSource::Any,
    ))
    .unwrap();

    assert_eq!(cut, Cut::Local);
    assert_eq!(fixture.local_tip("t1"), Some(newer));
    assert_eq!(fixture.remote_tip("t1"), Some(older));
}

#[test]
fn diverged_branches_refuse_the_start_and_both_tips_survive() {
    let fixture = Fixture::new();
    let mine = fixture.commit_on(&fixture.first, "mine");
    let theirs = fixture.commit_on(&fixture.first, "theirs");
    fixture.set_local("t1", &mine);
    fixture.set_remote("t1", &theirs);

    let error = smol::block_on(prepare_start(
        &fixture.target(),
        "t1",
        "main",
        None,
        BaseSource::Any,
    ))
    .unwrap_err();

    assert_eq!(error.reason, FailureReason::PushRejected);
    assert_eq!(error.reason.class(), FailureClass::Task);
    assert!(error.message.contains(&mine), "{error}");
    assert!(error.message.contains(&theirs), "{error}");
    assert_eq!(fixture.local_tip("t1"), Some(mine));
    assert_eq!(fixture.remote_tip("t1"), Some(theirs));
}

#[test]
fn a_failed_fetch_refuses_the_start_as_an_environment_wait() {
    let fixture = Fixture::new();
    let missing = format!("file://{}", fixture.base.join("missing.git").display());
    git(
        &fixture.checkout,
        &["remote", "set-url", "origin", &missing],
    );

    let error = smol::block_on(prepare_start(
        &fixture.target(),
        "t1",
        "main",
        None,
        BaseSource::Any,
    ))
    .unwrap_err();

    assert_eq!(error.reason, FailureReason::RepositoryUnavailable);
    assert_eq!(error.reason.class(), FailureClass::Environment);
    assert_eq!(fixture.local_tip("t1"), None, "nothing is cut");
}

/// [`prepare_start`] of the leaf `t1` of the group whose branch is `group`.
fn start_group_leaf(fixture: &Fixture, group: &str) -> Result<Cut, SyncError> {
    smol::block_on(prepare_start(
        &fixture.target(),
        "t1",
        "main",
        Some(group),
        BaseSource::RemoteOnly,
    ))
}

#[test]
fn a_group_leaf_cuts_from_the_remote_group_branch_despite_a_stale_local_one() {
    let fixture = Fixture::new();
    let stale = fixture.commit_on(&fixture.first, "stale group work");
    let landed = fixture.commit_on(&fixture.first, "group work on the remote");
    fixture.set_local("g1", &stale);
    fixture.set_remote("g1", &landed);

    let cut = start_group_leaf(&fixture, "g1").unwrap();

    assert_eq!(
        cut,
        Cut::Fresh {
            sha: Some(landed.clone())
        }
    );
    assert_eq!(
        tip(&fixture.checkout, "refs/remotes/origin/g1"),
        Some(landed)
    );
    assert_eq!(
        fixture.local_tip("g1"),
        Some(stale),
        "the local copy is left alone"
    );
}

#[test]
fn a_group_leaf_in_a_clone_without_the_group_branch_cuts_from_the_remote_head() {
    let fixture = Fixture::new();
    let landed = fixture.commit_on(&fixture.first, "group work on the remote");
    fixture.set_remote("g1", &landed);
    assert_eq!(fixture.local_tip("g1"), None);

    let cut = start_group_leaf(&fixture, "g1").unwrap();

    assert_eq!(cut, Cut::Fresh { sha: Some(landed) });
    assert_eq!(fixture.local_tip("g1"), None);
}

#[test]
fn a_group_leaf_whose_group_branch_is_only_local_is_refused_as_missing() {
    let fixture = Fixture::new();
    let local_only = fixture.commit_on(&fixture.first, "never pushed");
    fixture.set_local("g1", &local_only);

    let error = start_group_leaf(&fixture, "g1").unwrap_err();

    assert_eq!(error.reason, FailureReason::GroupBranchMissing);
    assert_eq!(error.reason.label(), "group branch missing");
    assert!(error.message.contains("no group branch g1"), "{error}");
    assert_eq!(fixture.local_tip("t1"), None, "nothing is cut");
    assert_eq!(fixture.remote_tip("g1"), None, "nothing is pushed");
}

#[test]
fn a_group_leaf_with_an_unreachable_remote_is_refused_without_a_local_fallback() {
    let fixture = Fixture::new();
    fixture.set_local("g1", &fixture.first);
    let missing = format!("file://{}", fixture.base.join("missing.git").display());
    git(
        &fixture.checkout,
        &["remote", "set-url", "origin", &missing],
    );

    let error = start_group_leaf(&fixture, "g1").unwrap_err();

    assert_eq!(error.reason, FailureReason::RemoteUnreachable);
    assert_eq!(error.reason.class(), FailureClass::Environment);
    assert_eq!(fixture.local_tip("t1"), None, "nothing is cut");
}

#[test]
fn job_end_pushes_without_force() {
    let fixture = Fixture::new();
    let older = fixture.commit_on(&fixture.first, "older");
    let newer = fixture.commit_on(&older, "newer");
    fixture.set_remote("t1", &older);
    fixture.set_local("t1", &newer);

    let pushed = smol::block_on(push(&fixture.target(), "t1")).unwrap();

    assert_eq!(pushed, Pushed::Pushed);
    assert_eq!(fixture.remote_tip("t1"), Some(newer));
}

#[test]
fn a_moved_remote_tip_is_push_rejected_and_never_forced() {
    let fixture = Fixture::new();
    let mine = fixture.commit_on(&fixture.first, "mine");
    let theirs = fixture.commit_on(&fixture.first, "theirs");
    fixture.set_local("t1", &mine);
    fixture.set_remote("t1", &theirs);

    let error = smol::block_on(push(&fixture.target(), "t1")).unwrap_err();

    assert_eq!(error.reason, FailureReason::PushRejected);
    assert_eq!(error.reason.class(), FailureClass::Task);
    assert_eq!(fixture.remote_tip("t1"), Some(theirs), "nothing is forced");
    assert_eq!(fixture.local_tip("t1"), Some(mine), "the branch stays");
}

#[test]
fn a_task_with_no_local_branch_pushes_nothing() {
    let fixture = Fixture::new();
    let pushed = smol::block_on(push(&fixture.target(), "t1")).unwrap();
    assert_eq!(pushed, Pushed::NoBranch);
    assert_eq!(fixture.remote_tip("t1"), None);
}

#[cfg(unix)]
#[test]
fn a_failed_push_is_retried_once() {
    let fixture = Fixture::new();
    let work = fixture.commit_on(&fixture.first, "work");
    fixture.set_local("t1", &work);
    // The remote refuses the first push it receives and takes the second.
    let attempts = fixture.hook(&format!(
        "[ \"$(wc -l < '{}')\" -ge 2 ]",
        fixture.base.join("attempts").display()
    ));

    let pushed = smol::block_on(push(&fixture.target(), "t1")).unwrap();

    assert_eq!(pushed, Pushed::Pushed);
    assert_eq!(lines(&attempts), 2);
    assert_eq!(fixture.remote_tip("t1"), Some(work));
}

#[cfg(unix)]
#[test]
fn a_push_that_fails_twice_is_reported_with_the_reason_git_gives() {
    let fixture = Fixture::new();
    let work = fixture.commit_on(&fixture.first, "work");
    fixture.set_local("t1", &work);
    let attempts = fixture.hook("echo 'API rate limit exceeded' >&2\nexit 1");

    let error = smol::block_on(push(&fixture.target(), "t1")).unwrap_err();

    assert_eq!(error.reason, FailureReason::HostingRateLimit);
    assert_eq!(error.reason.class(), FailureClass::Environment);
    assert_eq!(lines(&attempts), 2, "tried once more, then reported");
    assert_eq!(fixture.remote_tip("t1"), None);
    assert_eq!(fixture.local_tip("t1"), Some(work));
}

/// The fixture's target with the variable `BONGOS_SYNC_PROBE` and the token `BONGOS_TEST_TOKEN`.
fn probed_target(fixture: &Fixture) -> SyncTarget {
    let mut target = fixture.target().env("BONGOS_SYNC_PROBE", "probe");
    target.token = Some((
        "BONGOS_TEST_TOKEN".to_string(),
        OsString::from("tok-secret-1"),
    ));
    target
}

#[cfg(unix)]
#[test]
fn ensuring_a_group_branch_runs_git_with_the_targets_variables_and_token() {
    let fixture = Fixture::new();
    let seen = fixture.base.join("seen");
    fixture.hook(&format!(
        "echo \"$BONGOS_SYNC_PROBE $BONGOS_TEST_TOKEN\" >> '{}'",
        seen.display()
    ));

    smol::block_on(ensure_group_branch(&probed_target(&fixture), "g1", "main")).unwrap();

    assert_eq!(
        std::fs::read_to_string(&seen).unwrap(),
        "probe tok-secret-1\n",
        "the push that made the branch had the target's variable and token"
    );
    assert_eq!(fixture.remote_tip("g1"), Some(fixture.first));
}

#[cfg(unix)]
#[test]
fn a_refused_group_branch_push_never_shows_the_token() {
    let fixture = Fixture::new();
    fixture.hook("echo \"denied for $BONGOS_TEST_TOKEN\" >&2\nexit 1");

    let error =
        smol::block_on(ensure_group_branch(&probed_target(&fixture), "g1", "main")).unwrap_err();

    assert!(!error.message.contains("tok-secret-1"), "{}", error.message);
    assert!(error.message.contains("<redacted>"), "{}", error.message);
    assert_eq!(fixture.remote_tip("g1"), None);
}

#[test]
fn a_job_that_dies_after_the_push_leaves_the_work_pushed() {
    let fixture = Fixture::new();
    let work = fixture.commit_on(&fixture.first, "work");
    fixture.set_local("t1", &work);
    // The push is awaited on its own: the release that follows it in the lanes never runs here,
    // as when the process dies between the two, and the work is on the remote already.
    let pushed = smol::block_on(push(&fixture.target(), "t1")).unwrap();
    assert_eq!(pushed, Pushed::Pushed);
    assert_eq!(fixture.remote_tip("t1"), Some(work));
}

#[cfg(unix)]
#[test]
fn the_setup_command_runs_in_the_worktree() {
    let fixture = Fixture::new();
    let ran = smol::block_on(run_setup_command(
        "printf ran > setup-ran",
        &fixture.checkout,
    ));
    assert_eq!(ran, Ok(()));
    assert_eq!(
        std::fs::read_to_string(fixture.checkout.join("setup-ran")).unwrap(),
        "ran"
    );
    let failed = smol::block_on(run_setup_command("exit 3", &fixture.checkout)).unwrap_err();
    assert!(failed.contains("exit 3"), "{failed}");
}

#[cfg(unix)]
#[test]
fn the_setup_command_runs_once_in_a_primary_checkout_too() {
    let fixture = Fixture::new();
    let command = "echo x >> ../setup-ran";
    let first = smol::block_on(run_setup_once(command, &fixture.checkout));
    let second = smol::block_on(run_setup_once(command, &fixture.checkout));
    assert_eq!(first, Ok(true));
    assert_eq!(second, Ok(false), "the marker keeps it from running again");
    assert_eq!(lines(&fixture.base.join("setup-ran")), 1);
    assert!(
        fixture
            .checkout
            .join(".git")
            .join(SETUP_DONE_FILE)
            .is_file()
    );
}

impl Fixture {
    /// A lane's run worktree of the task branch `t1` at `tip`: the run branch `run1` cut from it
    /// and checked out in a linked worktree of the checkout.
    fn run_tree(&self, tip: &str) -> PathBuf {
        self.set_local("t1", tip);
        let tree = self.base.join("lane-tree");
        let tree_text = tree.to_string_lossy().into_owned();
        git(
            &self.checkout,
            &["worktree", "add", "-q", "-b", "run1", &tree_text, "t1"],
        );
        tree
    }

    fn remote_snapshot(&self) -> Option<String> {
        tip(&self.remote, &wip_ref("t1"))
    }

    /// Sets the remote's snapshot of `t1` to `sha`, as an earlier job's push would.
    fn set_remote_snapshot(&self, sha: &str) {
        git(
            &self.seed,
            &["push", "-q", "origin", &format!("+{sha}:{}", wip_ref("t1"))],
        );
    }
}

fn run_work(tree: &Path) -> RunWork {
    RunWork {
        worktree: tree.to_path_buf(),
        run_branch: "run1".to_string(),
    }
}

/// Every file under `dir` with its bytes, by path, `.git` files and directories included.
fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                found.push((path.clone(), std::fs::read(&path).unwrap()));
            }
        }
    }
    found.sort();
    found
}

/// The paths of the tree of `commit`, in the checkout.
fn tree_paths(fixture: &Fixture, commit: &str) -> Vec<String> {
    git(&fixture.checkout, &["ls-tree", "-r", "--name-only", commit])
        .lines()
        .map(str::to_string)
        .collect()
}

/// A task tip whose tree has a committed `a.txt` and a `.gitignore` of `*.log`.
fn task_tip_with_files(fixture: &Fixture) -> String {
    std::fs::write(fixture.seed.join("a.txt"), "committed\n").unwrap();
    std::fs::write(fixture.seed.join(".gitignore"), "*.log\n").unwrap();
    git(&fixture.seed, &["add", "a.txt", ".gitignore"]);
    git(&fixture.seed, &["commit", "-q", "-m", "files"]);
    let tip = git(&fixture.seed, &["rev-parse", "HEAD"]);
    fixture.set_remote("t1", &tip);
    tip
}

/// Leaves uncommitted work in `tree`: `a.txt` changed, `b.txt` staged, `c.txt` untracked and
/// `ignored.log` ignored.
fn leave_work(tree: &Path) {
    std::fs::write(tree.join("a.txt"), "changed\n").unwrap();
    std::fs::write(tree.join("b.txt"), "staged\n").unwrap();
    git(tree, &["add", "b.txt"]);
    std::fs::write(tree.join("c.txt"), "untracked\n").unwrap();
    std::fs::write(tree.join("ignored.log"), "ignored\n").unwrap();
}

#[test]
fn a_snapshot_leaves_the_worktree_its_index_and_head_byte_identical() {
    let fixture = Fixture::new();
    let tip = task_tip_with_files(&fixture);
    let tree = fixture.run_tree(&tip);
    leave_work(&tree);
    let tree_git_dir = fixture
        .checkout
        .join(".git")
        .join("worktrees")
        .join("lane-tree");
    let before = (
        files(&tree),
        files(&tree_git_dir),
        git(&tree, &["--no-optional-locks", "status", "--porcelain"]),
        git(&fixture.checkout, &["for-each-ref"]),
    );

    let commit = smol::block_on(snapshot(&fixture.target(), &tree, "run1")).unwrap();

    let after = (
        files(&tree),
        files(&tree_git_dir),
        git(&tree, &["--no-optional-locks", "status", "--porcelain"]),
        git(&fixture.checkout, &["for-each-ref"]),
    );
    assert_eq!(
        before, after,
        "nothing in the worktree, its index, HEAD or refs moved"
    );
    assert_eq!(git(&tree, &["rev-parse", "HEAD"]), tip);
    assert_eq!(
        git(&fixture.checkout, &["rev-parse", &format!("{commit}^")]),
        tip
    );
}

#[test]
fn a_snapshot_holds_uncommitted_and_untracked_files_and_not_ignored_ones() {
    let fixture = Fixture::new();
    let tip = task_tip_with_files(&fixture);
    let tree = fixture.run_tree(&tip);
    leave_work(&tree);

    let commit = smol::block_on(snapshot(&fixture.target(), &tree, "run1")).unwrap();

    assert_eq!(
        tree_paths(&fixture, &commit),
        [".gitignore", "a.txt", "b.txt", "c.txt"]
    );
    let show = |path: &str| git(&fixture.checkout, &["show", &format!("{commit}:{path}")]);
    assert_eq!(show("a.txt"), "changed");
    assert_eq!(show("b.txt"), "staged");
    assert_eq!(show("c.txt"), "untracked");
}

#[test]
fn a_snapshot_is_one_forced_push_that_replaces_the_last() {
    let fixture = Fixture::new();
    let tip = task_tip_with_files(&fixture);
    let tree = fixture.run_tree(&tip);
    let target = fixture.target();
    std::fs::write(tree.join("c.txt"), "one\n").unwrap();
    let first = smol::block_on(snapshot_and_push(
        &target,
        "t1",
        &tree,
        "run1",
        &SnapshotGuard::default(),
    ))
    .unwrap();
    assert_eq!(fixture.remote_snapshot(), Some(first.clone()));

    std::fs::write(tree.join("c.txt"), "two\n").unwrap();
    let second = smol::block_on(snapshot_and_push(
        &target,
        "t1",
        &tree,
        "run1",
        &SnapshotGuard::default(),
    ))
    .unwrap();

    assert_ne!(first, second);
    // Both stand on the run branch's tip, so the second is no descendant of the first: only a
    // forced push replaces it.
    assert_eq!(
        git(&fixture.checkout, &["rev-parse", &format!("{second}^")]),
        tip
    );
    assert_eq!(fixture.remote_snapshot(), Some(second.clone()));
    assert_eq!(
        git(&fixture.remote, &["show", &format!("{second}:c.txt")]),
        "two",
        "the pushed commit is complete"
    );
}

#[cfg(unix)]
#[test]
fn a_failed_snapshot_push_is_dropped_and_the_next_pushes_a_newer_one() {
    let fixture = Fixture::new();
    let tip = task_tip_with_files(&fixture);
    let tree = fixture.run_tree(&tip);
    std::fs::write(tree.join("c.txt"), "older\n").unwrap();
    // The remote refuses the first push it receives and takes the next.
    let attempts = fixture.hook(&format!(
        "[ \"$(wc -l < '{}')\" -ge 2 ]",
        fixture.base.join("attempts").display()
    ));
    let mut results = Vec::new();
    let ticks = futures::stream::iter([(), ()]);

    smol::block_on(snapshot_every(
        ticks,
        &SnapshotGate::default(),
        &fixture.target(),
        "t1",
        &run_work(&tree),
        SnapshotGuard::default,
        |pushed| {
            results.push(pushed.clone());
            // More work lands before the next tick.
            std::fs::write(tree.join("c.txt"), "newer\n").unwrap();
        },
    ));

    assert_eq!(lines(&attempts), 2);
    assert_eq!(results.len(), 2);
    assert!(results[0].is_err(), "{:?}", results[0]);
    let newer = results[1].clone().unwrap();
    assert_eq!(fixture.remote_snapshot(), Some(newer.clone()));
    assert_eq!(
        git(&fixture.remote, &["show", &format!("{newer}:c.txt")]),
        "newer"
    );
}

#[test]
fn no_timed_snapshot_is_taken_once_the_job_end_closed_the_gate() {
    let fixture = Fixture::new();
    let tip = task_tip_with_files(&fixture);
    let tree = fixture.run_tree(&tip);
    let gate = SnapshotGate::default();
    smol::block_on(gate.close());
    let mut reports = 0;

    smol::block_on(snapshot_every(
        futures::stream::iter([()]),
        &gate,
        &fixture.target(),
        "t1",
        &run_work(&tree),
        SnapshotGuard::default,
        |_| reports += 1,
    ));

    assert_eq!(reports, 0);
    assert_eq!(fixture.remote_snapshot(), None);
}

#[test]
fn a_run_starts_at_a_snapshot_that_descends_from_the_task_branch() {
    let fixture = Fixture::new();
    let work = fixture.commit_on(&fixture.first, "work");
    fixture.set_remote("t1", &work);
    fixture.set_local("t1", &work);
    let snapshot = fixture.commit_on(&work, "work in progress");
    fixture.set_remote_snapshot(&snapshot);

    let start = smol::block_on(run_start(&fixture.target(), "t1", "t1")).unwrap();

    assert_eq!(
        start,
        Some(RunStart {
            task_tip: work,
            start: snapshot,
        })
    );
}

#[test]
fn a_snapshot_that_does_not_descend_from_the_task_branch_is_ignored() {
    let fixture = Fixture::new();
    let work = fixture.commit_on(&fixture.first, "work");
    fixture.set_remote("t1", &work);
    let stale = fixture.commit_on(&fixture.first, "an older run's work");
    fixture.set_remote_snapshot(&stale);

    let start = smol::block_on(run_start(&fixture.target(), "t1", "t1")).unwrap();

    assert_eq!(
        start,
        Some(RunStart {
            task_tip: work.clone(),
            start: work.clone(),
        })
    );
    assert_eq!(
        fixture.local_tip("t1"),
        Some(work),
        "a branch only on the remote is made here"
    );
}

#[test]
fn a_snapshot_that_cannot_be_fetched_does_not_fail_the_start() {
    let fixture = Fixture::new();
    let work = fixture.commit_on(&fixture.first, "work");
    fixture.set_local("t1", &work);
    // The remote lists a snapshot ref whose commit it no longer holds, so the fetch fails.
    let snapshot = fixture.commit_on(&work, "work in progress");
    fixture.set_remote_snapshot(&snapshot);
    let object = fixture
        .remote
        .join("objects")
        .join(&snapshot[..2])
        .join(&snapshot[2..]);
    std::fs::remove_file(&object).expect("the pushed commit is a loose object");

    let start = smol::block_on(run_start(&fixture.target(), "t1", "t1")).unwrap();

    assert_eq!(
        start,
        Some(RunStart {
            task_tip: work.clone(),
            start: work,
        }),
        "the run starts at the task branch's tip"
    );
}

#[test]
fn with_no_snapshot_a_run_starts_at_the_task_branch_tip() {
    let fixture = Fixture::new();
    let work = fixture.commit_on(&fixture.first, "work");
    fixture.set_local("t1", &work);

    let start = smol::block_on(run_start(&fixture.target(), "t1", "t1")).unwrap();

    assert_eq!(
        start,
        Some(RunStart {
            task_tip: work.clone(),
            start: work,
        })
    );
    assert_eq!(fixture.remote_snapshot(), None);
}

#[test]
fn a_refused_push_at_the_job_end_leaves_the_work_in_the_last_snapshot() {
    let fixture = Fixture::new();
    let tip = task_tip_with_files(&fixture);
    let tree = fixture.run_tree(&tip);
    leave_work(&tree);
    // Another engine moved the task branch meanwhile.
    let theirs = fixture.commit_on(&fixture.first, "theirs");
    fixture.set_remote("t1", &theirs);
    let ending = GiveBack {
        task_id: "t1".to_string(),
        branch: "t1".to_string(),
        work: Some(run_work(&tree)),
        succeeded: true,
        guard: SnapshotGuard::default(),
    };

    let error = smol::block_on(give_back(&fixture.target(), &ending)).unwrap_err();

    assert_eq!(error.reason, FailureReason::PushRejected);
    assert_eq!(fixture.remote_tip("t1"), Some(theirs), "nothing is forced");
    let snapshot = fixture.remote_snapshot().expect("the snapshot is kept");
    assert_eq!(
        git(&fixture.remote, &["show", &format!("{snapshot}:a.txt")]),
        "changed"
    );
    assert_eq!(
        git(&fixture.remote, &["show", &format!("{snapshot}:c.txt")]),
        "untracked"
    );
}

#[test]
fn a_strict_give_back_fails_on_a_failed_last_snapshot_and_pushes_nothing() {
    let fixture = Fixture::new();
    let tip = task_tip_with_files(&fixture);
    let tree = fixture.run_tree(&tip);
    leave_work(&tree);
    let ahead = fixture.commit_on(&tip, "ahead");
    fixture.set_local("t1", &ahead);
    // The run branch is gone, so no snapshot of the work can be taken.
    let ending = GiveBack {
        task_id: "t1".to_string(),
        branch: "t1".to_string(),
        work: Some(RunWork {
            worktree: tree,
            run_branch: "no-such-run-branch".to_string(),
        }),
        succeeded: false,
        guard: SnapshotGuard::default(),
    };

    let error = smol::block_on(give_back_strict(&fixture.target(), &ending)).unwrap_err();

    assert_eq!(error.reason, FailureReason::WorktreeUnavailable);
    assert_eq!(fixture.remote_snapshot(), None);
    assert_eq!(
        fixture.remote_tip("t1"),
        Some(tip),
        "nothing is pushed after it"
    );

    // The lenient give-back drops the snapshot and pushes the branch.
    let pushed = smol::block_on(give_back(&fixture.target(), &ending))
        .unwrap()
        .pushed;
    assert_eq!(pushed, Pushed::Pushed);
    assert_eq!(fixture.remote_tip("t1"), Some(ahead));
}

#[test]
fn a_successful_job_deletes_its_snapshot_and_a_dead_one_keeps_it() {
    let fixture = Fixture::new();
    let tip = task_tip_with_files(&fixture);
    let tree = fixture.run_tree(&tip);
    leave_work(&tree);
    let target = fixture.target();
    let mut ending = GiveBack {
        task_id: "t1".to_string(),
        branch: "t1".to_string(),
        work: Some(run_work(&tree)),
        succeeded: false,
        guard: SnapshotGuard::default(),
    };

    let pushed = smol::block_on(give_back(&target, &ending)).unwrap().pushed;
    assert_eq!(pushed, Pushed::Pushed);
    let kept = fixture
        .remote_snapshot()
        .expect("a failed job keeps its snapshot");
    assert_eq!(
        git(&fixture.remote, &["show", &format!("{kept}:c.txt")]),
        "untracked"
    );

    ending.succeeded = true;
    let pushed = smol::block_on(give_back(&target, &ending)).unwrap().pushed;
    assert_eq!(pushed, Pushed::Pushed);
    assert_eq!(fixture.remote_snapshot(), None, "a success deletes it");
    assert_eq!(fixture.remote_tip("t1"), Some(tip));
    // Deleting a snapshot that is gone is no error.
    smol::block_on(delete_snapshot(&target, "t1")).unwrap();
}

#[test]
fn give_back_returns_tip_and_snapshot() {
    let fixture = Fixture::new();
    let tip = task_tip_with_files(&fixture);
    let tree = fixture.run_tree(&tip);
    leave_work(&tree);
    let target = fixture.target();
    let ending = GiveBack {
        task_id: "t1".to_string(),
        branch: "t1".to_string(),
        work: Some(run_work(&tree)),
        succeeded: false,
        guard: SnapshotGuard::default(),
    };

    let lenient = smol::block_on(give_back(&target, &ending)).unwrap();
    assert_eq!(lenient.pushed, Pushed::Pushed);
    assert_eq!(lenient.tip, Some(tip.clone()));
    assert_eq!(lenient.tip, fixture.remote_tip("t1"));
    assert!(lenient.snapshot.is_some());
    assert_eq!(lenient.snapshot, fixture.remote_snapshot());

    let strict = smol::block_on(give_back_strict(&target, &ending)).unwrap();
    assert_eq!(strict.pushed, Pushed::Pushed);
    assert_eq!(strict.tip, Some(tip.clone()));
    assert!(strict.snapshot.is_some());
    assert_eq!(strict.snapshot, fixture.remote_snapshot());

    // With no work to snapshot there is no snapshot, and the tip is still the branch's.
    let bare = GiveBack {
        work: None,
        ..ending.clone()
    };
    for given in [
        smol::block_on(give_back(&target, &bare)).unwrap(),
        smol::block_on(give_back_strict(&target, &bare)).unwrap(),
    ] {
        assert_eq!(given.pushed, Pushed::Pushed);
        assert_eq!(given.tip, Some(tip.clone()));
        assert_eq!(given.snapshot, None);
    }

    // With no local branch nothing is pushed and there is no tip.
    let gone = GiveBack {
        branch: "gone".to_string(),
        work: None,
        ..ending
    };
    let given = smol::block_on(give_back(&target, &gone)).unwrap();
    assert_eq!(
        given,
        GivenBack {
            pushed: Pushed::NoBranch,
            tip: None,
            snapshot: None
        }
    );
}

#[test]
fn a_successful_job_with_no_branch_to_push_keeps_its_snapshot() {
    let fixture = Fixture::new();
    let tip = task_tip_with_files(&fixture);
    let tree = fixture.run_tree(&tip);
    leave_work(&tree);
    let ending = GiveBack {
        task_id: "t1".to_string(),
        branch: "gone".to_string(),
        work: Some(run_work(&tree)),
        succeeded: true,
        guard: SnapshotGuard::default(),
    };

    let pushed = smol::block_on(give_back(&fixture.target(), &ending))
        .unwrap()
        .pushed;

    assert_eq!(pushed, Pushed::NoBranch);
    let kept = fixture
        .remote_snapshot()
        .expect("the snapshot holds the only copy of the work");
    assert_eq!(
        git(&fixture.remote, &["show", &format!("{kept}:c.txt")]),
        "untracked"
    );
}

/// The give-back seams of a lane holding the claim on `t1`, whose push is the strict give-back
/// of `ending`; the releases it was asked for are kept.
struct GuardedSeams {
    target: SyncTarget,
    ending: GiveBack,
    released: Vec<String>,
}

impl bongos_hosted::finish::GiveBackSeams for GuardedSeams {
    fn local_tasks(&mut self) -> Vec<String> {
        vec!["t1".to_string()]
    }
    fn held(&mut self) -> Result<Option<bongos_hosted::finish::Held>, String> {
        Ok(Some(bongos_hosted::finish::Held {
            task: "t1".to_string(),
            run: None,
            this_run: true,
            succeeded: false,
            usage_ends: 0,
        }))
    }
    fn push(&mut self, _task: &str) -> Result<(), String> {
        smol::block_on(give_back_strict(&self.target, &self.ending))
            .map(drop)
            .map_err(|error| error.to_string())
    }
    fn push_evidence(&mut self, _task: &str) -> Result<bool, String> {
        Ok(false)
    }
    fn run_class(
        &mut self,
        _run: &bongos_hosted_model::note::HostedRun,
    ) -> Option<bongos_hosted_model::note::EndClass> {
        None
    }
    fn set_class(&mut self, _task: &str, _release: bongos_hosted::finish::Release) {}
    fn release(
        &mut self,
        task: &str,
        _release: bongos_hosted::finish::Release,
    ) -> Result<bool, String> {
        self.released.push(task.to_string());
        Ok(true)
    }
    fn delete_cancel(&mut self) -> Result<bool, String> {
        Ok(false)
    }
    fn write_pause(
        &mut self,
        _pause: bongos_hosted::dispatch::PauseRecord,
    ) -> Result<bool, String> {
        Ok(false)
    }
    fn refresh(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn dispatch_dispatcher(&mut self) -> Result<(), String> {
        Ok(())
    }
}

const WRITTEN_DOCUMENT: &str = "definitions/tasks/t1/documents/plan.md";

#[test]
fn a_give_back_whose_snapshot_holds_a_written_document_fails_with_the_claim_held_and_pushes_nothing()
 {
    use bongos_hosted::finish::{Caller, GiveBackError, GiveBackRequest, JobOutcome};
    let fixture = Fixture::new();
    let tip = task_tip_with_files(&fixture);
    let tree = fixture.run_tree(&tip);
    leave_work(&tree);
    let copied = tree.join(WRITTEN_DOCUMENT);
    std::fs::create_dir_all(copied.parent().unwrap()).unwrap();
    std::fs::write(&copied, "the plan\n").unwrap();
    let ahead = fixture.commit_on(&tip, "ahead");
    fixture.set_local("t1", &ahead);
    let ending = GiveBack {
        task_id: "t1".to_string(),
        branch: "t1".to_string(),
        work: Some(run_work(&tree)),
        succeeded: false,
        guard: SnapshotGuard {
            view_dir: None,
            written: vec![WRITTEN_DOCUMENT.to_string()],
        },
    };
    let mut seams = GuardedSeams {
        target: fixture.target(),
        ending: ending.clone(),
        released: Vec::new(),
    };
    let request = GiveBackRequest {
        caller: Caller::End,
        outcome: JobOutcome::AtRest,
        pause_until: None,
        now: 0,
        no_reset_pause_minutes: 30,
        max_pause_minutes: 360,
    };

    let error = bongos_hosted::finish::give_back(&mut seams, &request).unwrap_err();

    let GiveBackError::Push { task, error } = error else {
        panic!("not a failed push: {error:?}");
    };
    assert_eq!(task, "t1");
    assert!(error.contains(WRITTEN_DOCUMENT), "{error}");
    assert!(seams.released.is_empty(), "the claim stays held");
    assert_eq!(fixture.remote_snapshot(), None, "no snapshot is pushed");
    assert_eq!(
        fixture.remote_tip("t1"),
        Some(tip.clone()),
        "no branch is pushed"
    );

    // The lenient give-back does not drop a refused snapshot either.
    let error = smol::block_on(give_back(&fixture.target(), &ending)).unwrap_err();
    assert_eq!(error.reason, FailureReason::ProtectedPath);
    assert_eq!(fixture.remote_snapshot(), None);
    assert_eq!(fixture.remote_tip("t1"), Some(tip));
}

#[test]
fn a_give_back_whose_snapshot_holds_the_documents_view_is_refused() {
    let fixture = Fixture::new();
    let tip = task_tip_with_files(&fixture);
    let tree = fixture.run_tree(&tip);
    let view = tree.join("state").join("documents");
    std::fs::create_dir_all(view.join("task")).unwrap();
    std::fs::write(view.join("task").join("notes.md"), "notes\n").unwrap();
    let ending = GiveBack {
        task_id: "t1".to_string(),
        branch: "t1".to_string(),
        work: Some(run_work(&tree)),
        succeeded: false,
        guard: SnapshotGuard {
            view_dir: Some(view),
            written: Vec::new(),
        },
    };

    let error = smol::block_on(give_back_strict(&fixture.target(), &ending)).unwrap_err();

    assert_eq!(error.reason, FailureReason::ProtectedPath);
    assert!(error.message.contains("state/documents"), "{error}");
    assert_eq!(fixture.remote_snapshot(), None);
    assert_eq!(fixture.remote_tip("t1"), Some(tip));
}

#[test]
fn the_document_guard_passes_a_snapshot_with_no_guarded_path() {
    let fixture = Fixture::new();
    let tip = task_tip_with_files(&fixture);
    let tree = fixture.run_tree(&tip);
    leave_work(&tree);
    // A same-named file outside `definitions/tasks/` and a view outside the worktree pass.
    std::fs::write(tree.join("plan.md"), "code docs\n").unwrap();
    let ending = GiveBack {
        task_id: "t1".to_string(),
        branch: "t1".to_string(),
        work: Some(run_work(&tree)),
        succeeded: false,
        guard: SnapshotGuard {
            view_dir: Some(fixture.base.join("state").join("documents")),
            written: vec![WRITTEN_DOCUMENT.to_string(), "plan.md".to_string()],
        },
    };

    let pushed = smol::block_on(give_back_strict(&fixture.target(), &ending))
        .unwrap()
        .pushed;

    assert_eq!(pushed, Pushed::Pushed);
    let snapshot = fixture.remote_snapshot().expect("the snapshot is pushed");
    assert_eq!(
        git(&fixture.remote, &["show", &format!("{snapshot}:plan.md")]),
        "code docs"
    );
}

#[test]
fn a_timed_snapshot_holding_a_written_document_is_refused_and_not_pushed() {
    let fixture = Fixture::new();
    let tip = task_tip_with_files(&fixture);
    let tree = fixture.run_tree(&tip);
    let copied = tree.join(WRITTEN_DOCUMENT);
    std::fs::create_dir_all(copied.parent().unwrap()).unwrap();
    std::fs::write(&copied, "the plan\n").unwrap();
    let mut results = Vec::new();

    smol::block_on(snapshot_every(
        futures::stream::iter([()]),
        &SnapshotGate::default(),
        &fixture.target(),
        "t1",
        &run_work(&tree),
        || SnapshotGuard::new(None, [format!("./{WRITTEN_DOCUMENT}")]),
        |pushed| results.push(pushed.clone()),
    ));

    assert_eq!(results.len(), 1);
    let error = results[0].clone().unwrap_err();
    assert_eq!(error.reason, FailureReason::ProtectedPath);
    assert!(error.message.contains(WRITTEN_DOCUMENT), "{error}");
    assert_eq!(fixture.remote_snapshot(), None, "no wip ref is pushed");
}

#[test]
fn snapshot_guard_written_paths_are_compared_as_tree_paths() {
    let guard = SnapshotGuard::new(
        None,
        [
            "./definitions//tasks/t1/documents/./plan.md".to_string(),
            "definitions/tasks/t1/documents/plan.md".to_string(),
        ],
    );
    assert_eq!(guard.written, vec![WRITTEN_DOCUMENT.to_string()]);
    let raw = SnapshotGuard {
        view_dir: None,
        written: vec![format!(".//{WRITTEN_DOCUMENT}")],
    };
    assert!(
        raw.refusal(Path::new("/w"), [WRITTEN_DOCUMENT]).is_some(),
        "a guard built by hand is normalized too"
    );
}

#[test]
fn a_relative_snapshot_view_dir_is_taken_inside_the_worktree() {
    let base = tempfile::tempdir().unwrap();
    let tree = base.path().join("tree");
    std::fs::create_dir_all(tree.join("state/documents")).unwrap();
    std::fs::create_dir_all(tree.join("other")).unwrap();
    let guard = |view: &str| SnapshotGuard {
        view_dir: Some(PathBuf::from(view)),
        written: Vec::new(),
    };
    let refused = |view: &str, path: &str| guard(view).refusal(&tree, [path]).is_some();
    assert!(refused("state/documents", "state/documents/task/notes.md"));
    assert!(refused(
        "./state/documents",
        "state/documents/task/notes.md"
    ));
    assert!(refused("other/../state/documents", "state/documents"));
    assert!(!refused("state/documents", "state/documentsx"));
    // A relative view that leaves the worktree guards no path in it.
    assert!(!refused("../outside", "outside/notes.md"));
    assert!(!refused("../outside", "../outside/notes.md"));
}

fn repository(url: Option<&str>, token: Option<&str>) -> Repository {
    Repository {
        name: "app".to_string(),
        path: "/srv/app".to_string(),
        setup_command: None,
        merge_is_ship: true,
        deployments: true,
        branch_template: DEFAULT_BRANCH_TEMPLATE.to_string(),
        worktree_root: None,
        url: url.map(str::to_string),
        default_branch: None,
        merge_method: None,
        token: token.map(str::to_string),
    }
}

#[test]
fn the_sync_applies_only_under_a_remote_authority_with_the_setting_on_and_a_url() {
    let declared = repository(Some("https://github.com/o/app"), None);
    assert!(applies(true, true, &declared));
    assert!(!applies(false, true, &declared), "local authority");
    assert!(!applies(true, false, &declared), "the setting is off");
    assert!(!applies(true, true, &repository(None, None)), "no url");
    let no_checkout = Repository {
        path: String::new(),
        ..declared
    };
    assert!(!applies(true, true, &no_checkout));
}

#[gpui::test]
fn under_local_authority_or_with_the_setting_off_nothing_is_synced(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        GithubLanesSettings::register(cx);
    });
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.github_lanes.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    let declared = repository(Some("https://github.com/o/app"), None);
    cx.update(|cx| {
        assert!(!enabled(cx), "off when the setting says so");
        assert!(start_target(&declared, None, cx).is_none());
        assert!(task_target("t1", true, cx).is_none());
    });
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.github_lanes.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    cx.update(|cx| {
        assert!(enabled(cx));
        // No project with a remote authority: a local one.
        assert!(start_target(&declared, None, cx).is_none());
        assert!(task_target("t1", false, cx).is_none());
    });
}

#[test]
fn the_token_goes_to_the_helper_and_never_shows() {
    let declared = repository(Some("https://github.com/o/app"), Some("APP_TOKEN"));
    let lookup = |name: &str| (name == "APP_TOKEN").then(|| OsString::from("s3cret-value"));
    let target = target_with(&declared, &lookup, Some(Path::new("/opt/bongos/headless")));
    let shown = format!("{target:?}");
    assert!(shown.contains("APP_TOKEN"), "{shown}");
    assert!(!shown.contains("s3cret-value"), "{shown}");
    assert_eq!(
        target.redact("remote said s3cret-value"),
        "remote said <redacted>"
    );
    assert!(
        target.helper.as_deref().is_some_and(
            |helper| helper.contains("--git-credential") && helper.contains("APP_TOKEN")
        )
    );

    let unset = target_with(
        &declared,
        &|_| None,
        Some(Path::new("/opt/bongos/headless")),
    );
    assert!(unset.token.is_none() && unset.helper.is_none());
}

#[test]
fn the_given_back_tree_is_the_snapshots_when_it_descends_from_the_branch_else_the_branchs() {
    let fixture = Fixture::new();
    let target = fixture.target();
    let tree_of = |commit: &str| git(&fixture.seed, &["rev-parse", &format!("{commit}^{{tree}}")]);
    // Neither the branch nor a snapshot on the remote: no tree.
    assert_eq!(
        smol::block_on(given_back_tree(&target, "t1", "t1")),
        Ok(None)
    );

    // The branch alone (its commits fetched, as on a runner that never had them).
    let tip = task_tip_with_files(&fixture);
    assert_eq!(
        smol::block_on(given_back_tree(&target, "t1", "t1")),
        Ok(Some(tree_of(&tip)))
    );

    // A snapshot with work on top of the tip is the work's tree.
    std::fs::write(fixture.seed.join("c.txt"), "work\n").unwrap();
    git(&fixture.seed, &["add", "c.txt"]);
    git(&fixture.seed, &["commit", "-q", "-m", "work"]);
    let snapshot = git(&fixture.seed, &["rev-parse", "HEAD"]);
    fixture.set_remote_snapshot(&snapshot);
    assert_eq!(
        smol::block_on(given_back_tree(&target, "t1", "t1")),
        Ok(Some(tree_of(&snapshot)))
    );

    // A snapshot that does not descend from the branch's tip is not the work: the tip's tree.
    let elsewhere = fixture.commit_on(&fixture.first, "elsewhere");
    fixture.set_remote_snapshot(&elsewhere);
    assert_eq!(
        smol::block_on(given_back_tree(&target, "t1", "t1")),
        Ok(Some(tree_of(&tip)))
    );
}

#[test]
fn a_snapshot_on_top_of_the_tip_is_where_a_branch_made_from_origin_starts() {
    let fixture = Fixture::new();
    let work = fixture.commit_on(&fixture.first, "work");
    fixture.set_remote("t1", &work);
    let target = fixture.target();

    // No snapshot: none.
    assert_eq!(
        smol::block_on(snapshot_from(&target, "t1", &work)).unwrap(),
        None
    );
    // A snapshot that descends from the tip: it.
    let snapshot = fixture.commit_on(&work, "work in progress");
    fixture.set_remote_snapshot(&snapshot);
    assert_eq!(
        smol::block_on(snapshot_from(&target, "t1", &work)).unwrap(),
        Some(snapshot.clone())
    );
    // The tip itself, or a snapshot of other work: none.
    assert_eq!(
        smol::block_on(snapshot_from(&target, "t1", &snapshot)).unwrap(),
        None
    );
    let stale = fixture.commit_on(&fixture.first, "an older run's work");
    fixture.set_remote_snapshot(&stale);
    assert_eq!(
        smol::block_on(snapshot_from(&target, "t1", &work)).unwrap(),
        None
    );
}

#[test]
fn the_setup_marker_directory_is_the_work_repositorys_whatever_git_variables_are_inherited() {
    use crate::hostile_fixture::{assert_child_passes, pair, repository, work_directory};

    if bongos_git::testing::in_hostile_child() {
        let work = work_directory();
        let found = smol::block_on(git_dir(&work)).expect("the git directory");
        assert_eq!(found, work.join(".git"));
        return;
    }
    let (_temp, decoy, work) = pair();
    repository(&decoy);
    repository(&work);
    assert_child_passes(
        "branch_sync::tests::the_setup_marker_directory_is_the_work_repositorys_whatever_git_variables_are_inherited",
        &decoy,
        &work,
    );
}

#[test]
fn a_push_refused_for_the_workflow_permission_is_an_environment_failure() {
    let workflow = " ! [remote rejected] feature -> feature (refusing to allow a Personal Access \
                    Token to create or update workflow `.github/workflows/ci.yml` without \
                    `workflow` scope)";
    let hook = " ! [remote rejected] feature -> feature (pre-receive hook declined)";
    let protected = " ! [remote rejected] feature -> feature (protected branch hook declined)";
    let cases = [
        (workflow, FailureReason::ForgeAccessRefused),
        (hook, FailureReason::PushRejected),
        (protected, FailureReason::PushRejected),
    ];
    for (said, reason) in cases {
        assert_eq!(push_failure_reason(said), reason, "{said}");
    }
    assert_eq!(
        push_failure_reason(workflow).class(),
        FailureClass::Environment
    );
    assert_eq!(push_failure_reason(hook).class(), FailureClass::Task);
}
