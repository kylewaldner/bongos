//! The git writes of `github: set up`: a branch of a code repository that holds the generated
//! files, and the same files committed straight onto the project repository's default branch.
//!
//! Each write runs in a fresh temporary clone with the `git` program. The token of a repository
//! is read from this process's environment and set in the environment of the git command alone;
//! git asks for it through the credential helper `headless --git-credential <NAME>` (see
//! `bongos_hosted::checkouts`), so it is in no argument, file, URL or log line.
//!
//! The project repository is written to directly, not through a definitions landing: a landing
//! carries only `definitions/`, and the protected-path rules refuse a hosted workflow file from
//! every author kind, so the one person who confirmed the set up commits the file themselves.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use bongos_forge::RepoRef;
use bongos_git::{EnvPolicy, GitCommand};
use bongos_hosted::checkouts::credential_helper;
use bongos_hosted::requirements::repo_ref_of_url;
use bongos_hosted::set_up::{Proposal, Writes};
use bongos_hosted_model::generate::GeneratedFile;
use bongos_hosted_model::tokens::TokenRef;
use bongos_redact::{Redactor, SecretValue};

/// Where repositories live when none is injected.
pub const GITHUB_BASE: &str = "https://github.com";

const AUTHOR_NAME: &str = "bongos";
const AUTHOR_EMAIL: &str = "bongos@users.noreply.github.com";

/// The attempts at a push that another writer beat.
const ATTEMPTS: usize = 2;

/// The git writes of set up.
pub struct GitWrites {
    /// The URL (or folder) the repositories are under: a repository `o/r` is
    /// `<remote_base>/o/r.git`.
    pub remote_base: String,
    /// The project repository, where `land` writes.
    pub project: Option<RepoRef>,
    /// The token of each repository, by name.
    pub tokens: Vec<(RepoRef, TokenRef)>,
    /// The program that answers git's credential requests.
    pub headless: PathBuf,
    /// Extra environment for every git command (tests isolate git's configuration with it).
    pub envs: Vec<(OsString, OsString)>,
}

impl GitWrites {
    /// The writes of a confirmed proposal, over GitHub, with this executable as the helper.
    pub fn for_proposal(proposal: &Proposal) -> Self {
        let mut tokens = Vec::new();
        for repository in &proposal.plan.repositories {
            if let Some(repo) = repo_ref_of_url(&repository.url) {
                tokens.push((repo, repository.token_ref()));
            }
        }
        if let (Some(project), Some(token)) = (&proposal.project, &proposal.plan.tokens.project) {
            tokens.retain(|(repo, _)| repo != project);
            tokens.push((project.clone(), TokenRef::new(token.as_str())));
        }
        Self {
            remote_base: GITHUB_BASE.to_string(),
            project: proposal.project.clone(),
            tokens,
            headless: std::env::current_exe().unwrap_or_default(),
            envs: Vec::new(),
        }
    }

    fn url(&self, repo: &RepoRef) -> String {
        format!("{}/{repo}.git", self.remote_base.trim_end_matches('/'))
    }

    fn token_of(&self, repo: &RepoRef) -> Option<(String, OsString)> {
        self.token_of_with(repo, &|name| std::env::var_os(name))
    }

    /// The variable and value of `repo`'s token, as `lookup` gives it; an unset or empty value
    /// is no token.
    pub(crate) fn token_of_with(
        &self,
        repo: &RepoRef,
        lookup: &dyn Fn(&str) -> Option<OsString>,
    ) -> Option<(String, OsString)> {
        let (_, token) = self.tokens.iter().find(|(known, _)| known == repo)?;
        let value = token.read_os(lookup)?;
        Some((token.env_var().as_str().to_string(), value))
    }

    /// Runs `git args` in `dir`; the error names `step`.
    fn git(
        &self,
        dir: &Path,
        step: &str,
        args: &[&str],
        token: &Option<(String, OsString)>,
    ) -> Result<String, String> {
        let output = self.git_output(dir, args, token, step)?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Err(redact(
                &format!("{step}: {}", String::from_utf8_lossy(&output.stderr).trim()),
                token,
            ))
        }
    }

    /// The git command of `args` in `dir`: the token is in its environment alone, never in an
    /// argument.
    pub(crate) fn command(
        &self,
        dir: &Path,
        args: &[&str],
        token: &Option<(String, OsString)>,
        step: &str,
    ) -> Result<GitCommand, String> {
        let mut command = GitCommand::new("git", &EnvPolicy::PLAIN);
        command
            .current_dir(dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "")
            .args(["-c", "core.askPass="])
            .args(["-c", "commit.gpgsign=false"]);
        for (key, value) in &self.envs {
            command.env(key, value);
        }
        if let Some((name, value)) = token {
            let helper = credential_helper(&self.headless, name)
                .map_err(|error| format!("{step}: {error}"))?;
            match value.to_str() {
                Some(text) => command.secret_env(name, SecretValue::new(text)),
                None => command.env(name, value),
            };
            command
                .args(["-c", "credential.helper="])
                .arg("-c")
                .arg(format!("credential.helper={helper}"));
        }
        command.args(args);
        Ok(command)
    }

    fn git_output(
        &self,
        dir: &Path,
        args: &[&str],
        token: &Option<(String, OsString)>,
        step: &str,
    ) -> Result<std::process::Output, String> {
        self.command(dir, args, token, step)?
            .output_blocking()
            .map_err(|error| format!("{step}: running git: {error}"))
    }

    /// Makes `target` of `repo` hold `files` in one commit on top of what it holds (or, when it
    /// does not exist, on top of `base`, or the default branch with no `base`). Nothing is
    /// committed when the files are already there.
    fn publish(
        &self,
        repo: &RepoRef,
        base: Option<&str>,
        target: Option<&str>,
        files: &[GeneratedFile],
        removals: &[String],
        message: &str,
    ) -> Result<(), String> {
        for file in files {
            check_path(&file.path)?;
        }
        for path in removals {
            check_path(path)?;
        }
        let token = self.token_of(repo);
        let scratch = tempfile::tempdir().map_err(|error| format!("making a folder: {error}"))?;
        let work = scratch.path().join("work");
        let url = self.url(repo);
        let mut clone = vec!["clone", "--quiet", "--depth", "1"];
        if let Some(base) = base {
            clone.extend(["--branch", base]);
        }
        clone.extend(["--", url.as_str(), "work"]);
        self.git(scratch.path(), "git clone", &clone, &token)?;
        let target = match target {
            Some(target) => target.to_string(),
            None => self
                .git(
                    &work,
                    "git branch",
                    &["symbolic-ref", "--short", "HEAD"],
                    &token,
                )?
                .trim()
                .to_string(),
        };
        let start = self
            .git(&work, "git rev-parse", &["rev-parse", "HEAD"], &token)?
            .trim()
            .to_string();
        let mut last = String::new();
        for _ in 0..ATTEMPTS {
            match self.attempt(&work, &start, &target, files, removals, message, &token) {
                Ok(()) => return Ok(()),
                Err(error) => last = error,
            }
        }
        Err(last)
    }

    /// One try, from `start` (the commit the clone began at) when the branch is new, so a commit
    /// of an earlier failed try is never mistaken for a pushed one.
    #[allow(clippy::too_many_arguments)]
    fn attempt(
        &self,
        work: &Path,
        start: &str,
        target: &str,
        files: &[GeneratedFile],
        removals: &[String],
        message: &str,
        token: &Option<(String, OsString)>,
    ) -> Result<(), String> {
        let heads = self.git(
            work,
            "git ls-remote",
            &["ls-remote", "--heads", "origin", target],
            token,
        )?;
        if heads.trim().is_empty() {
            self.git(
                work,
                "git checkout",
                &["checkout", "--quiet", "-f", "-B", target, start],
                token,
            )?;
        } else {
            let remote_ref = format!("refs/heads/{target}");
            self.git(
                work,
                "git fetch",
                &["fetch", "--quiet", "--depth", "1", "origin", &remote_ref],
                token,
            )?;
            self.git(
                work,
                "git checkout",
                &["checkout", "--quiet", "-f", "-B", target, "FETCH_HEAD"],
                token,
            )?;
        }
        for file in files {
            let path = work.join(&file.path);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|error| format!("writing {}: {error}", file.path))?;
            }
            std::fs::write(&path, &file.content)
                .map_err(|error| format!("writing {}: {error}", file.path))?;
        }
        if !files.is_empty() {
            let mut add = vec!["add", "--"];
            add.extend(files.iter().map(|file| file.path.as_str()));
            self.git(work, "git add", &add, token)?;
        }
        if !removals.is_empty() {
            let mut remove = vec!["rm", "--quiet", "--ignore-unmatch", "--"];
            remove.extend(removals.iter().map(String::as_str));
            self.git(work, "git rm", &remove, token)?;
        }
        let unchanged = self
            .git_output(work, &["diff", "--cached", "--quiet"], token, "git diff")?
            .status
            .success();
        if unchanged {
            return Ok(());
        }
        let name = format!("user.name={AUTHOR_NAME}");
        let email = format!("user.email={AUTHOR_EMAIL}");
        self.git(
            work,
            "git commit",
            &[
                "-c", &name, "-c", &email, "commit", "--quiet", "-m", message,
            ],
            token,
        )?;
        let refspec = format!("HEAD:refs/heads/{target}");
        self.git(
            work,
            "git push",
            &["push", "--quiet", "origin", &refspec],
            token,
        )?;
        Ok(())
    }
}

/// A relative path with no `..`, so a file stays inside the clone.
fn check_path(path: &str) -> Result<(), String> {
    let plain = !path.is_empty()
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
    if plain {
        Ok(())
    } else {
        Err(format!("{path:?} is not a plain relative path"))
    }
}

pub(crate) fn redact(text: &str, token: &Option<(String, OsString)>) -> String {
    match token.as_ref().and_then(|(_, value)| value.to_str()) {
        Some(value) => Redactor::new([SecretValue::new(value)])
            .with_marker("<redacted>")
            .redact_str(text)
            .into_owned(),
        None => text.to_string(),
    }
}

impl Writes for GitWrites {
    fn push_branch(
        &self,
        repo: &RepoRef,
        base: &str,
        branch: &str,
        files: &[GeneratedFile],
        message: &str,
    ) -> Result<(), String> {
        self.publish(repo, Some(base), Some(branch), files, &[], message)
    }

    fn push_branch_removing(
        &self,
        repo: &RepoRef,
        base: &str,
        branch: &str,
        files: &[GeneratedFile],
        removals: &[String],
        message: &str,
    ) -> Result<(), String> {
        self.publish(repo, Some(base), Some(branch), files, removals, message)
    }

    fn land(&self, files: &[GeneratedFile], message: &str) -> Result<(), String> {
        let project = self
            .project
            .as_ref()
            .ok_or_else(|| "the project repository is not known".to_string())?;
        self.publish(project, None, None, files, &[], message)
    }

    fn land_removing(
        &self,
        files: &[GeneratedFile],
        removals: &[String],
        message: &str,
    ) -> Result<(), String> {
        let project = self
            .project
            .as_ref()
            .ok_or_else(|| "the project repository is not known".to_string())?;
        self.publish(project, None, None, files, removals, message)
    }
}
