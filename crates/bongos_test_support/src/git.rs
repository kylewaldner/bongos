//! Real git repositories in temporary directories, isolated from the machine's git setup.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

const AUTHOR_NAME: &str = "Test Author";
const AUTHOR_EMAIL: &str = "author@example.com";
const COMMITTER_NAME: &str = "Test Committer";
const COMMITTER_EMAIL: &str = "committer@example.com";
const DATE: &str = "2020-01-01T00:00:00+0000";

/// Variables a surrounding git invocation (a hook, a worktree) leaves in the environment.
const INHERITED: [&str; 9] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_NAMESPACE",
];

/// An empty git configuration and a fixed identity, with no repository. Every git command it
/// runs ignores user, system and inherited git configuration, and commits have a fixed author,
/// committer and date, so the same content gives the same commit id.
pub struct Isolation {
    // Keeps the directory holding the empty configuration alive.
    _root: TempDir,
    config: PathBuf,
}

impl Isolation {
    pub fn new() -> Self {
        let root = tempfile::tempdir().expect("temporary directory");
        let config = root.path().join("empty.gitconfig");
        fs::write(&config, "").expect("write empty git configuration");
        Self {
            _root: root,
            config,
        }
    }

    /// The environment that isolates git from the machine: an empty configuration for the global
    /// and system scopes, and a fixed author, committer and date.
    pub fn env(&self) -> [(&'static str, OsString); 9] {
        [
            ("GIT_CONFIG_GLOBAL", self.config.clone().into()),
            ("GIT_CONFIG_SYSTEM", self.config.clone().into()),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
            ("GIT_AUTHOR_NAME", AUTHOR_NAME.into()),
            ("GIT_AUTHOR_EMAIL", AUTHOR_EMAIL.into()),
            ("GIT_AUTHOR_DATE", DATE.into()),
            ("GIT_COMMITTER_NAME", COMMITTER_NAME.into()),
            ("GIT_COMMITTER_EMAIL", COMMITTER_EMAIL.into()),
            ("GIT_COMMITTER_DATE", DATE.into()),
        ]
    }

    /// Removes the repository and configuration variables `command` would inherit (including
    /// every numbered `GIT_CONFIG_KEY_<n>` and `GIT_CONFIG_VALUE_<n>`), then sets [`Self::env`].
    pub fn isolate(&self, command: &mut Command) {
        for name in INHERITED {
            command.env_remove(name);
        }
        for (name, _) in std::env::vars_os() {
            let Some(name) = name.to_str() else { continue };
            if name.starts_with("GIT_CONFIG_KEY_") || name.starts_with("GIT_CONFIG_VALUE_") {
                command.env_remove(name);
            }
        }
        command.envs(self.env());
    }

    /// An isolated `git` command with `dir` as its working directory and no arguments. The
    /// caller may set more variables on it; they win over the isolation.
    // The caller decides how to run it.
    #[allow(clippy::disallowed_methods)]
    pub fn command_in(&self, dir: &Path) -> Command {
        let mut command = Command::new("git");
        self.isolate(&mut command);
        command.current_dir(dir);
        command
    }

    /// Runs `git args` in `dir` and returns its output, whatever its status.
    // Blocking is fine here: fixtures are made before, or between, the steps of a test.
    #[allow(clippy::disallowed_methods)]
    pub fn output_in(&self, dir: &Path, args: &[&str]) -> Output {
        self.command_in(dir).args(args).output().expect("git runs")
    }

    /// Runs `git args` in `dir` and returns its stdout, trimmed. Panics with git's stderr if git
    /// fails.
    pub fn git_in(&self, dir: &Path, args: &[&str]) -> String {
        let output = self.output_in(dir, args);
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }
}

impl Default for Isolation {
    fn default() -> Self {
        Self::new()
    }
}

/// A git repository in its own temporary directory, removed on drop, whose git commands are
/// isolated by an [`Isolation`].
pub struct TempRepo {
    root: TempDir,
    path: PathBuf,
    isolation: Isolation,
}

impl TempRepo {
    /// A new repository on branch `main`, with no commits.
    pub fn new() -> Self {
        let repo = Self::empty("work");
        repo.git(&["init", "-q", "-b", "main"]);
        repo
    }

    fn empty(name: &str) -> Self {
        let root = tempfile::tempdir().expect("temporary directory");
        let path = root.path().join(name);
        fs::create_dir_all(&path).expect("create repository directory");
        // The empty configuration file lives in the isolation's own directory, never in the
        // work tree.
        Self {
            root,
            path,
            isolation: Isolation::new(),
        }
    }

    /// The work tree (the repository itself, for a bare one).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// See [`Isolation::env`].
    pub fn env(&self) -> [(&'static str, OsString); 9] {
        self.isolation.env()
    }

    /// See [`Isolation::isolate`].
    pub fn isolate(&self, command: &mut Command) {
        self.isolation.isolate(command);
    }

    /// Runs `git args` in the repository and returns its stdout, trimmed. Panics with git's
    /// stderr if git fails.
    pub fn git(&self, args: &[&str]) -> String {
        self.isolation.git_in(&self.path, args)
    }

    /// Like [`Isolation::git_in`], in any directory.
    pub fn git_in(&self, dir: &Path, args: &[&str]) -> String {
        self.isolation.git_in(dir, args)
    }

    /// Like [`Isolation::output_in`], in any directory.
    pub fn output_in(&self, dir: &Path, args: &[&str]) -> Output {
        self.isolation.output_in(dir, args)
    }

    /// Like [`Isolation::command_in`], in any directory.
    pub fn command_in(&self, dir: &Path) -> Command {
        self.isolation.command_in(dir)
    }

    /// Writes `text` to `rel` under the work tree, creating parent directories.
    pub fn write(&self, rel: &str, text: &str) {
        let file = self.path.join(rel);
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent).expect("create parent directories");
        }
        fs::write(file, text).expect("write file");
    }

    /// Stages everything, commits it with `message` and returns the commit id.
    pub fn commit_all(&self, message: &str) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Creates the branch `name` at HEAD, without switching to it.
    pub fn branch(&self, name: &str) {
        self.git(&["branch", name]);
    }

    /// A bare clone of this repository, in its own temporary directory.
    pub fn bare_clone(&self) -> TempRepo {
        let clone = Self::empty("bare.git");
        let source = self.path.to_string_lossy().into_owned();
        let target = clone.path.to_string_lossy().into_owned();
        clone.git(&["clone", "-q", "--bare", &source, &target]);
        clone
    }

    /// Adds a worktree on a new branch `name`, in a directory beside the repository that this
    /// repository owns, and returns its path.
    pub fn worktree(&self, name: &str) -> PathBuf {
        let path = self.root.path().join("worktrees").join(name);
        let target = path.to_string_lossy().into_owned();
        self.git(&["worktree", "add", "-q", "-b", name, &target]);
        path
    }
}

impl Default for TempRepo {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn committed() -> (TempRepo, String) {
        let repo = TempRepo::new();
        repo.write("a/b.txt", "hello\n");
        let sha = repo.commit_all("first");
        (repo, sha)
    }

    #[test]
    fn commits_have_the_fixed_author_and_a_stable_id() {
        let (repo, sha) = committed();
        assert_eq!(
            repo.git(&["log", "-1", "--format=%an,%ae,%cn,%ce"]),
            "Test Author,author@example.com,Test Committer,committer@example.com"
        );
        let (_other, other_sha) = committed();
        assert_eq!(sha, other_sha);
    }

    #[test]
    fn a_hostile_home_is_ignored() {
        let (repo, _) = committed();
        let home = tempfile::tempdir().unwrap();
        let hooks = home.path().join("hooks");
        fs::create_dir_all(&hooks).unwrap();
        fs::write(hooks.join("pre-commit"), "#!/bin/sh\nexit 1\n").unwrap();
        let config = format!(
            "[user]\n\tname = Hostile\n\temail = hostile@example.com\n[core]\n\thooksPath = {}\n[alias]\n\tlog = status\n",
            hooks.display()
        );
        fs::write(home.path().join(".gitconfig"), &config).unwrap();
        fs::create_dir_all(home.path().join(".config/git")).unwrap();
        fs::write(home.path().join(".config/git/config"), &config).unwrap();

        repo.write("c.txt", "more\n");
        let mut command = Command::new("git");
        repo.isolate(&mut command);
        command
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path().join(".config"))
            .current_dir(repo.path())
            .args(["add", "-A"]);
        run(&mut command);
        let mut command = Command::new("git");
        repo.isolate(&mut command);
        command
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path().join(".config"))
            .current_dir(repo.path())
            .args(["commit", "-q", "-m", "second"]);
        run(&mut command);
        assert_eq!(
            repo.git(&["log", "-1", "--format=%an,%ae"]),
            "Test Author,author@example.com"
        );
    }

    #[allow(clippy::disallowed_methods)]
    fn run(command: &mut Command) {
        let output = command.output().expect("git runs");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn an_inherited_git_dir_is_ignored() {
        let (repo, sha) = committed();
        let elsewhere = TempRepo::new();
        let mut command = Command::new("git");
        // Simulates a parent git process's environment on this child only.
        command.env("GIT_DIR", elsewhere.path().join(".git"));
        command.env("GIT_WORK_TREE", elsewhere.path());
        repo.isolate(&mut command);
        command.current_dir(repo.path()).args(["rev-parse", "HEAD"]);
        #[allow(clippy::disallowed_methods)]
        let output = command.output().expect("git runs");
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), sha);
    }

    #[test]
    fn a_bare_clone_has_the_history_and_its_own_directory() {
        let (repo, sha) = committed();
        let bare = repo.bare_clone();
        assert_ne!(bare.path(), repo.path());
        assert!(!bare.path().starts_with(repo.path()));
        assert_eq!(bare.git(&["rev-parse", "--is-bare-repository"]), "true");
        assert_eq!(bare.git(&["rev-parse", "main"]), sha);
    }

    #[test]
    fn a_worktree_is_checked_out_beside_the_repository() {
        let (repo, sha) = committed();
        repo.branch("topic");
        let tree = repo.worktree("feature");
        assert!(tree.join("a/b.txt").is_file());
        assert!(!tree.starts_with(repo.path()));
        assert_eq!(repo.git(&["rev-parse", "feature"]), sha);
        assert_eq!(repo.git(&["rev-parse", "topic"]), sha);
    }

    fn init_with(isolation: &Isolation, dir: &Path) {
        isolation.git_in(dir, &["init", "-q", "-b", "main"]);
    }

    #[test]
    fn git_in_a_directory_the_fixture_does_not_own_uses_the_fixed_identity() {
        let isolation = Isolation::new();
        let dir = tempfile::tempdir().unwrap();
        init_with(&isolation, dir.path());
        fs::write(dir.path().join("f.txt"), "x\n").unwrap();
        isolation.git_in(dir.path(), &["add", "-A"]);
        isolation.git_in(dir.path(), &["commit", "-q", "-m", "one"]);
        let expected = "Test Author,author@example.com,Test Committer,committer@example.com";
        assert_eq!(
            isolation.git_in(dir.path(), &["log", "-1", "--format=%an,%ae,%cn,%ce"]),
            expected
        );
        // The same through a fixture that does not own the directory.
        let repo = TempRepo::new();
        fs::write(dir.path().join("g.txt"), "y\n").unwrap();
        repo.git_in(dir.path(), &["add", "-A"]);
        repo.git_in(dir.path(), &["commit", "-q", "-m", "two"]);
        assert_eq!(
            repo.git_in(dir.path(), &["log", "-1", "--format=%an,%ae,%cn,%ce"]),
            expected
        );
        assert!(repo.output_in(dir.path(), &["status"]).status.success());
    }

    #[test]
    fn a_command_from_command_in_keeps_what_the_caller_sets_afterwards() {
        let repo = TempRepo::new();
        let mut command = repo.command_in(repo.path());
        command
            .env("GIT_AUTHOR_NAME", "Later")
            .args(["var", "GIT_AUTHOR_IDENT"]);
        #[allow(clippy::disallowed_methods)]
        let output = command.output().expect("git runs");
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).starts_with("Later <author@example.com>"));
    }

    #[test]
    fn isolate_strips_the_full_floor_in_a_hostile_child() {
        const TEST: &str = "git::tests::isolate_strips_the_full_floor_in_a_hostile_child";
        if bongos_git::testing::in_hostile_child() {
            let work = PathBuf::from(
                std::env::var_os(bongos_git::testing::WORK_VARIABLE).expect("work directory"),
            );
            let marker = fs::read_to_string(work.join("marker.txt")).unwrap();
            assert_eq!(marker, "work\n");
            let isolation = Isolation::new();
            assert_eq!(
                isolation.git_in(&work, &["rev-parse", "--is-bare-repository"]),
                "false"
            );
            assert_eq!(
                isolation.git_in(&work, &["log", "-1", "--format=%s"]),
                "work commit"
            );
            // The numbered configuration entry does not leak.
            let configured = isolation.output_in(&work, &["config", "--get-all", "core.bare"]);
            assert_eq!(String::from_utf8_lossy(&configured.stdout).trim(), "false");
            let mut command = isolation.command_in(&work);
            command.args(["log", "-1", "--format=%s"]);
            #[allow(clippy::disallowed_methods)]
            let output = command.output().expect("git runs");
            assert_eq!(
                String::from_utf8_lossy(&output.stdout).trim(),
                "work commit"
            );
            let mut plain = Command::new("git");
            isolation.isolate(&mut plain);
            plain
                .current_dir(&work)
                .args(["rev-parse", "--is-bare-repository"]);
            #[allow(clippy::disallowed_methods)]
            let output = plain.output().expect("git runs");
            assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "false");
            return;
        }
        let decoy = TempRepo::new();
        decoy.write("marker.txt", "decoy\n");
        decoy.commit_all("decoy commit");
        let work = TempRepo::new();
        work.write("marker.txt", "work\n");
        work.commit_all("work commit");
        let output = bongos_git::testing::hostile_child(TEST, decoy.path(), work.path());
        assert!(
            bongos_git::testing::passed(&output),
            "the child run failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
