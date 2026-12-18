//! Branch sync against real git: a bare repository in a unique temporary directory is `origin`,
//! a clone of it is the checkout a start or a job end syncs, and a third repository moves the
//! remote's branches as another engine would.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use bongos_workflow_model::{FailureClass, FailureReason};
use gpui::{TestAppContext, UpdateGlobal as _};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::*;
use crate::settings::DEFAULT_BRANCH_TEMPLATE;

/// Runs git in `dir` with no user or system configuration, and returns its trimmed output.
// Blocking is fine here: the fixtures are made before, or between, the steps of a test.
#[allow(clippy::disallowed_methods)]
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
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

#[allow(clippy::disallowed_methods)]
fn tip(dir: &Path, reference: &str) -> Option<String> {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["rev-parse", "--verify", "--quiet", reference])
        .output()
        .expect("git runs");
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

    let cut = smol::block_on(prepare_start(&fixture.target(), "t1", "main", None)).unwrap();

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
    let cut = smol::block_on(prepare_start(&fixture.target(), "t1", "main", None)).unwrap();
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

    let cut = smol::block_on(prepare_start(&fixture.target(), "t1", "main", Some("p1"))).unwrap();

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

    let cut = smol::block_on(prepare_start(&fixture.target(), "t1", "main", None)).unwrap();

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

    let cut = smol::block_on(prepare_start(&fixture.target(), "t1", "main", None)).unwrap();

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

    let error = smol::block_on(prepare_start(&fixture.target(), "t1", "main", None)).unwrap_err();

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

    let cut = smol::block_on(prepare_start(&fixture.target(), "t1", "main", None)).unwrap();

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

    let error = smol::block_on(prepare_start(&fixture.target(), "t1", "main", None)).unwrap_err();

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

    let error = smol::block_on(prepare_start(&fixture.target(), "t1", "main", None)).unwrap_err();

    assert_eq!(error.reason, FailureReason::RepositoryUnavailable);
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
    let declared = repository(Some("https://github.com/o/app"), None);
    cx.update(|cx| {
        assert!(!enabled(cx), "off by default");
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
