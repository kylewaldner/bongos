//! Group branches against real git: a bare repository in a unique temporary directory is the
//! remote `origin`, a clone of it is the checkout [`ensure`] runs in, and a seed repository moves
//! the remote's branches as another engine would.

use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

use super::*;

const GROUP: &str = "group/feature";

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

struct Fixture {
    _temp: TempDir,
    base: PathBuf,
    remote: PathBuf,
    seed: PathBuf,
    checkout: PathBuf,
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

    fn repo(&self) -> GroupRepo {
        let git = Git::locate().expect("git is installed").isolated();
        GroupRepo::new(git, &self.checkout, "origin")
    }

    /// A new commit on `parent`, made in the seed without moving any branch.
    fn commit_on(&self, parent: &str, message: &str) -> String {
        commit_on(&self.seed, parent, message)
    }

    /// Sets the remote's `branch` to `sha`, as another engine's push would.
    fn set_remote(&self, branch: &str, sha: &str) {
        set_remote(&self.seed, branch, sha);
    }

    fn remote_tip(&self, branch: &str) -> Option<String> {
        tip(&self.remote, &format!("refs/heads/{branch}"))
    }

    /// Makes every push the remote receives fail.
    #[cfg(unix)]
    fn refuse_pushes(&self) {
        use std::os::unix::fs::PermissionsExt as _;
        let hook = self.remote.join("hooks").join("pre-receive");
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn commit_on(seed: &Path, parent: &str, message: &str) -> String {
    let tree = git(seed, &["rev-parse", &format!("{parent}^{{tree}}")]);
    git(seed, &["commit-tree", &tree, "-p", parent, "-m", message])
}

fn set_remote(seed: &Path, branch: &str, sha: &str) {
    git(
        seed,
        &[
            "push",
            "-q",
            "origin",
            &format!("+{sha}:refs/heads/{branch}"),
        ],
    );
}

fn ensure_now(repo: &GroupRepo, name: &str) -> Result<String, GroupBranchError> {
    smol::block_on(ensure(repo, name, "main"))
}

#[test]
fn branch_exists_asks_the_remote_by_ls_remote() {
    let fixture = Fixture::new();
    let repo = fixture.repo();
    assert!(smol::block_on(repo.branch_exists("main")).unwrap());
    assert!(!smol::block_on(repo.branch_exists(GROUP)).unwrap());
    // A branch another engine pushed after the clone is seen without a fetch.
    fixture.set_remote(GROUP, &fixture.first);
    assert!(smol::block_on(repo.branch_exists(GROUP)).unwrap());
    // A prefix of a branch name is not the branch.
    assert!(!smol::block_on(repo.branch_exists("group")).unwrap());
    assert!(matches!(
        smol::block_on(repo.branch_exists("bad..name")),
        Err(GroupBranchError::InvalidName { .. })
    ));
}

#[test]
fn a_missing_group_branch_is_made_at_the_fetched_default_head() {
    let fixture = Fixture::new();
    // The remote's main moved on after the checkout was cloned.
    let second = fixture.commit_on(&fixture.first, "second");
    fixture.set_remote("main", &second);

    let oid = ensure_now(&fixture.repo(), GROUP).unwrap();

    assert_eq!(oid, second);
    assert_eq!(fixture.remote_tip(GROUP), Some(second.clone()));
    assert_eq!(
        tip(&fixture.checkout, &format!("refs/remotes/origin/{GROUP}")),
        Some(second)
    );
    assert_eq!(
        tip(&fixture.checkout, &format!("refs/heads/{GROUP}")),
        None,
        "no local branch is made"
    );
}

#[test]
fn a_second_ensure_adopts_the_branch_the_first_made() {
    let fixture = Fixture::new();
    let repo = fixture.repo();
    let made = ensure_now(&repo, GROUP).unwrap();
    // The default branch moves on; the group branch stays where it was made.
    let later = fixture.commit_on(&fixture.first, "later");
    fixture.set_remote("main", &later);

    let again = ensure_now(&repo, GROUP).unwrap();

    assert_eq!(again, made);
    assert_eq!(fixture.remote_tip(GROUP), Some(made));
}

#[test]
fn a_lost_race_adopts_the_branch_that_won() {
    let fixture = Fixture::new();
    let theirs = fixture.commit_on(&fixture.first, "the other creator's start");
    let seed = fixture.seed.clone();
    let racer = theirs.clone();
    // The other creator pushes the group branch after this one fetched and before it pushes.
    let repo = fixture
        .repo()
        .before_push(move || set_remote(&seed, GROUP, &racer));

    let oid = ensure_now(&repo, GROUP).unwrap();

    assert_eq!(oid, theirs, "the branch that won is used");
    assert_eq!(
        fixture.remote_tip(GROUP),
        Some(theirs.clone()),
        "one branch, not moved"
    );
    assert_eq!(ensure_now(&fixture.repo(), GROUP).unwrap(), theirs);
}

#[cfg(unix)]
#[test]
fn an_existing_remote_group_branch_is_adopted_without_a_push() {
    let fixture = Fixture::new();
    let existing = fixture.commit_on(&fixture.first, "group work");
    fixture.set_remote(GROUP, &existing);
    // Any push would fail now: adopting must not push.
    fixture.refuse_pushes();

    let oid = ensure_now(&fixture.repo(), GROUP).unwrap();

    assert_eq!(oid, existing);
    assert_eq!(fixture.remote_tip(GROUP), Some(existing.clone()));
    assert_eq!(
        tip(&fixture.checkout, &format!("refs/remotes/origin/{GROUP}")),
        Some(existing)
    );
}

#[test]
fn an_unreachable_remote_creates_nothing() {
    let fixture = Fixture::new();
    let missing = format!("file://{}", fixture.base.join("missing.git").display());
    git(
        &fixture.checkout,
        &["remote", "set-url", "origin", &missing],
    );

    let error = ensure_now(&fixture.repo(), GROUP).unwrap_err();

    assert!(
        matches!(error, GroupBranchError::RemoteUnreachable(_)),
        "{error:?}"
    );
    assert_eq!(fixture.remote_tip(GROUP), None);
}

#[test]
fn a_remote_gone_before_the_push_is_unreachable_and_creates_nothing() {
    let fixture = Fixture::new();
    let remote = fixture.remote.clone();
    let moved = fixture.base.join("moved.git");
    let moved_to = moved.clone();
    let repo = fixture
        .repo()
        .before_push(move || std::fs::rename(&remote, &moved_to).unwrap());

    let error = ensure_now(&repo, GROUP).unwrap_err();

    assert!(
        matches!(error, GroupBranchError::RemoteUnreachable(_)),
        "{error:?}"
    );
    assert_eq!(tip(&moved, &format!("refs/heads/{GROUP}")), None);
}

#[test]
fn bad_group_branch_names_are_refused_before_git_runs() {
    let fixture = Fixture::new();
    // An unreachable remote shows that nothing ran: each call would fail otherwise.
    let missing = format!("file://{}", fixture.base.join("missing.git").display());
    git(
        &fixture.checkout,
        &["remote", "set-url", "origin", &missing],
    );
    let repo = fixture.repo();
    for name in [
        "",
        "-x",
        ".x",
        "a:b",
        "a..b",
        "a b",
        "a\u{1}b",
        "a@{1}",
        "a.lock",
        "a/",
        "a.",
        "a//b",
        "a~1",
        "a^",
        "a?",
        "a*",
        "a[b",
        "a\\b",
        "refs/heads/x",
        "HEAD",
    ] {
        let error = ensure_now(&repo, name).unwrap_err();
        assert_eq!(
            error,
            GroupBranchError::InvalidName {
                what: "group branch",
                name: name.to_string()
            },
            "{name:?}"
        );
    }
    let error = smol::block_on(ensure(&repo, GROUP, "-main")).unwrap_err();
    assert!(
        matches!(
            error,
            GroupBranchError::InvalidName {
                what: "default branch",
                ..
            }
        ),
        "{error:?}"
    );
}

#[test]
fn a_remote_without_the_default_branch_creates_nothing() {
    let fixture = Fixture::new();
    let error = smol::block_on(ensure(&fixture.repo(), GROUP, "trunk")).unwrap_err();
    assert!(
        matches!(error, GroupBranchError::DefaultBranchMissing(_)),
        "{error:?}"
    );
    assert_eq!(fixture.remote_tip(GROUP), None);
}
