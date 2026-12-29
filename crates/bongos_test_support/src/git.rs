//! Real git repositories in temporary directories, isolated from the machine's git setup.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

const AUTHOR_NAME: &str = "Test Author";
const AUTHOR_EMAIL: &str = "author@example.com";
const COMMITTER_NAME: &str = "Test Committer";
const COMMITTER_EMAIL: &str = "committer@example.com";
const DATE: &str = "2020-01-01T00:00:00+0000";

/// Variables a surrounding git invocation (a hook, a worktree) leaves in the environment.
const INHERITED: [&str; 5] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
];

/// A git repository in its own temporary directory, removed on drop. Every git command it runs
/// ignores user, system and inherited git configuration, and commits have a fixed author,
/// committer and date, so the same content gives the same commit id.
pub struct TempRepo {
    root: TempDir,
    path: PathBuf,
    config: PathBuf,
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
        // The empty configuration file lives beside the work tree, never inside it.
        let config = root.path().join("empty.gitconfig");
        fs::write(&config, "").expect("write empty git configuration");
        Self { root, path, config }
    }

    /// The work tree (the repository itself, for a bare one).
    pub fn path(&self) -> &Path {
        &self.path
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

    /// Sets [`Self::env`] on `command` and removes the repository variables it inherited.
    pub fn isolate(&self, command: &mut Command) {
        for name in INHERITED {
            command.env_remove(name);
        }
        command.envs(self.env());
    }

    /// Runs `git args` in the repository and returns its stdout, trimmed. Panics with git's
    /// stderr if git fails.
    // Blocking is fine here: fixtures are made before, or between, the steps of a test.
    #[allow(clippy::disallowed_methods)]
    pub fn git(&self, args: &[&str]) -> String {
        let mut command = Command::new("git");
        self.isolate(&mut command);
        let output = command
            .current_dir(&self.path)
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
        command
            .current_dir(repo.path())
            .args(["rev-parse", "HEAD"]);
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
}
