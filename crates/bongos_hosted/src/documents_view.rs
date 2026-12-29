//! The project documents a hosted job's runs read: the task and group documents folders of the
//! project repository at its current `main` commit, fetched with the project token.
//!
//! - [`ProjectDocuments::main_commit`] fetches `main` shallow (`--depth 1`) and without blobs
//!   (`--filter=blob:none`) into a bare git directory of its own, `<state dir>/documents-source`,
//!   outside every code clone and worktree; [`ProjectDocuments::read_folder`] then reads only the
//!   blobs of the folder asked for, so nothing but the two documents folders is downloaded.
//! - A commit with no documents folder reads as an empty folder, not an error.
//! - The token is given to git as in [`crate::checkouts`]: through the credential helper and the
//!   environment of each git command alone, never a file, URL or argument. A failure's message
//!   has the token's value redacted, and names the token's secret only. With the job's scrub
//!   ([`ProjectDocuments::scrubbed`]) the message is also scrubbed of its secrets and private
//!   repository names, so the project URL in git's error never reaches the workflow host.
//! - A transfer slower than [`LOW_SPEED_LIMIT`] bytes a second for [`LOW_SPEED_TIME`] seconds is
//!   given up, so a stalled fetch fails the run start instead of hanging it.
//! - The view the engine builds from these reads lives in the run's state directory; nothing here
//!   is ever placed inside a code worktree ([`refuse_inside`]).

use std::{
    ffi::OsString,
    fmt, fs,
    path::{Path, PathBuf},
    process::Output,
};

use bongos_confine::safe_git::SafeGit;
use bongos_project_repo_model::documents::TaskFolder;
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, DOCUMENTS_DIR};
use bongos_redact::{Redactor, SecretValue};
use bongos_workflow_model::FailureReason;

use crate::checkouts::{REPOSITORIES_DIR, classify_git_failure, credential_helper};
use crate::scrub::Scrub;

/// The folder of the state directory that holds the fetched project repository.
pub const DOCUMENTS_SOURCE_DIR: &str = "documents-source";

/// The branch the documents are read at.
const MAIN: &str = "main";
const MAIN_REF: &str = "refs/heads/main";

/// The transfer speed, in bytes a second, below which a fetch counts as stalled
/// (`http.lowSpeedLimit`).
pub const LOW_SPEED_LIMIT: &str = "1000";
/// How long, in seconds, a fetch may stay stalled before git gives it up (`http.lowSpeedTime`).
pub const LOW_SPEED_TIME: &str = "60";

/// A fetch or read of the project documents that failed. Its text never holds the token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentsFetchError {
    secret: String,
    reason: FailureReason,
    detail: String,
}

impl DocumentsFetchError {
    /// The failure reason a run records for it.
    pub fn failure_reason(&self) -> FailureReason {
        self.reason
    }

    /// What git or the file system said, redacted.
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

impl fmt::Display for DocumentsFetchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "the project documents could not be fetched (token secret {}): {}",
            self.secret, self.detail
        )
    }
}

impl std::error::Error for DocumentsFetchError {}

/// Refuses `path` when it is inside (or is) one of `trees`, the code worktrees and clones.
pub fn refuse_inside(path: &Path, trees: &[PathBuf]) -> Result<(), String> {
    let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let path_canonical = canonical(path);
    for tree in trees {
        if path.starts_with(tree) || path_canonical.starts_with(canonical(tree)) {
            return Err(format!(
                "{} would be inside the code worktree {}",
                path.display(),
                tree.display()
            ));
        }
    }
    Ok(())
}

/// The project repository's documents, read through a fetch of its `main` into the job's state
/// directory.
pub struct ProjectDocuments {
    git_dir: PathBuf,
    url: String,
    token_variable: String,
    token: Option<OsString>,
    helper: String,
    envs: Vec<(OsString, OsString)>,
    scrub: Option<Scrub>,
}

impl fmt::Debug for ProjectDocuments {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProjectDocuments")
            .field("git_dir", &self.git_dir)
            .field("token_variable", &self.token_variable)
            .finish_non_exhaustive()
    }
}

impl ProjectDocuments {
    /// The documents of the project repository at `url`, fetched under `state_dir` with the token
    /// in this process's environment variable `token_variable`, its credential helper the
    /// headless binary `headless`. `code_trees` are the job's code worktrees; the fetch is refused
    /// inside any of them and inside the code clones of `state_dir`.
    pub fn new(
        state_dir: &Path,
        url: &str,
        token_variable: &str,
        headless: &Path,
        code_trees: &[PathBuf],
    ) -> Result<Self, DocumentsFetchError> {
        let token = std::env::var_os(token_variable);
        Self::with_token(state_dir, url, token_variable, token, headless, code_trees)
    }

    /// [`Self::new`] with the token's value `token` given.
    pub fn with_token(
        state_dir: &Path,
        url: &str,
        token_variable: &str,
        token: Option<OsString>,
        headless: &Path,
        code_trees: &[PathBuf],
    ) -> Result<Self, DocumentsFetchError> {
        let token = token.filter(|token| !token.is_empty());
        let refused = |detail: String| DocumentsFetchError {
            secret: token_variable.to_string(),
            reason: FailureReason::RepositoryUnavailable,
            detail,
        };
        let git_dir = state_dir.join(DOCUMENTS_SOURCE_DIR);
        let mut trees = code_trees.to_vec();
        trees.push(state_dir.join(REPOSITORIES_DIR));
        refuse_inside(&git_dir, &trees).map_err(refused)?;
        let helper = credential_helper(headless, token_variable)
            .map_err(|error| refused(error.to_string()))?;
        Ok(Self {
            git_dir,
            url: url.to_string(),
            token_variable: token_variable.to_string(),
            token,
            helper,
            envs: Vec::new(),
            scrub: None,
        })
    }

    /// Sets an environment variable for every git command (tests isolate git's configuration).
    pub fn env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.envs.push((key.into(), value.into()));
        self
    }

    /// Scrubs every failure's message with `scrub` (the job's secrets and private repository
    /// names) after the token is redacted.
    pub fn scrubbed(mut self, scrub: Scrub) -> Self {
        self.scrub = Some(scrub);
        self
    }

    /// The bare git directory the project repository is fetched into.
    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    pub(crate) fn redact(&self, text: &str) -> String {
        let text = match self.token.as_ref().and_then(|token| token.to_str()) {
            Some(token) if !token.is_empty() => Redactor::new([SecretValue::new(token)])
                .with_marker("<redacted>")
                .redact_str(text)
                .into_owned(),
            _ => text.to_string(),
        };
        match &self.scrub {
            Some(scrub) => scrub.text(&text),
            None => text,
        }
    }

    fn error(&self, reason: FailureReason, detail: &str) -> DocumentsFetchError {
        DocumentsFetchError {
            secret: self.token_variable.clone(),
            reason,
            detail: self.redact(detail),
        }
    }

    fn git(&self) -> SafeGit {
        let mut git = SafeGit::without_work_tree(&self.git_dir);
        for (key, value) in &self.envs {
            git = git.env(key, value);
        }
        git = git
            .env("GIT_ASKPASS", "")
            .config("core.askPass", "")
            .config("credential.helper", "")
            .config("credential.helper", &self.helper)
            .config("http.lowSpeedLimit", LOW_SPEED_LIMIT)
            .config("http.lowSpeedTime", LOW_SPEED_TIME);
        match &self.token {
            Some(token) => git.token_variable(&self.token_variable, token),
            None => git,
        }
    }

    pub(crate) async fn run(&self, args: &[&str]) -> Result<Output, DocumentsFetchError> {
        let failed = |detail: String| {
            let detail = self.redact(&detail);
            self.error(classify_git_failure(&detail), &detail)
        };
        let mut command = self
            .git()
            .command(args)
            .await
            .map_err(|error| failed(format!("{error:#}")))?;
        command
            .stdin(util::command::Stdio::null())
            .stdout(util::command::Stdio::piped())
            .stderr(util::command::Stdio::piped());
        let output = command
            .output()
            .await
            .map_err(|error| failed(format!("cannot run git: {error}")))?;
        if output.status.success() {
            return Ok(output);
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let subcommand = args.first().copied().unwrap_or_default();
        Err(failed(if stderr.is_empty() {
            format!("git {subcommand} failed with {}", output.status)
        } else {
            format!("git {subcommand} failed: {stderr}")
        }))
    }

    /// Makes the bare git directory when it is not there, as a partial clone of `url`.
    pub(crate) async fn ensure_git_dir(&self) -> Result<(), DocumentsFetchError> {
        if fs::symlink_metadata(self.git_dir.join("HEAD")).is_err() {
            if let Some(parent) = self.git_dir.parent() {
                fs::create_dir_all(parent).map_err(|error| {
                    self.error(
                        FailureReason::RepositoryUnavailable,
                        &format!("creating {}: {error}", parent.display()),
                    )
                })?;
            }
            self.run(&["init", "--bare", "--quiet"]).await?;
        }
        for (key, value) in [
            ("remote.origin.url", self.url.as_str()),
            ("remote.origin.promisor", "true"),
            ("remote.origin.partialclonefilter", "blob:none"),
            ("extensions.partialClone", "origin"),
        ] {
            self.run(&["config", key, value]).await?;
        }
        Ok(())
    }

    /// Fetches `main` (one commit, no blobs) and returns its commit.
    pub async fn fetch_main(&self) -> Result<String, DocumentsFetchError> {
        self.ensure_git_dir().await?;
        let refspec = format!("+{MAIN_REF}:{MAIN_REF}");
        self.run(&[
            "fetch",
            "--quiet",
            "--no-tags",
            "--depth",
            "1",
            "--filter=blob:none",
            "origin",
            &refspec,
        ])
        .await?;
        let output = self
            .run(&[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{MAIN}^{{commit}}"),
            ])
            .await?;
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// The files of `<folder>/documents/` at `commit` (fetched by [`Self::fetch_main`]), by their
    /// path relative to the folder; empty when the commit has no such folder. Only these blobs are
    /// downloaded.
    pub async fn read_folder(
        &self,
        commit: &str,
        folder: &TaskFolder,
    ) -> Result<Vec<(String, Vec<u8>)>, DocumentsFetchError> {
        self.read_tree(
            commit,
            &format!("{DEFINITIONS_DIR}/{folder}/{DOCUMENTS_DIR}/"),
        )
        .await
    }

    /// The file `path` (from the repository root) at `commit` (fetched by [`Self::fetch_main`]),
    /// or `None` when the commit has no such file (a link or a directory is none).
    pub async fn read_file(
        &self,
        commit: &str,
        path: &str,
    ) -> Result<Option<Vec<u8>>, DocumentsFetchError> {
        let listed = self
            .run(&["ls-tree", "-z", "--full-tree", commit, "--", path])
            .await?;
        let text = String::from_utf8_lossy(&listed.stdout).into_owned();
        for entry in text.split('\0').filter(|entry| !entry.is_empty()) {
            let Some((meta, listed_path)) = entry.split_once('\t') else {
                continue;
            };
            let mut parts = meta.split_whitespace();
            let (Some(mode), Some(kind), Some(object)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if listed_path == path && kind == "blob" && mode != "120000" {
                return Ok(Some(self.run(&["cat-file", "blob", object]).await?.stdout));
            }
        }
        Ok(None)
    }

    /// The files under `prefix` (a directory path from the repository root; a trailing `/` is
    /// optional) at `commit` (fetched by [`Self::fetch_main`]), by their path relative to the
    /// prefix, in git's path order; empty when the commit has nothing there. Only these blobs are
    /// downloaded. Links and non-blobs are skipped.
    pub async fn read_tree(
        &self,
        commit: &str,
        prefix: &str,
    ) -> Result<Vec<(String, Vec<u8>)>, DocumentsFetchError> {
        let prefix = if prefix.ends_with('/') {
            prefix.to_string()
        } else {
            format!("{prefix}/")
        };
        let prefix = prefix.as_str();
        let listed = self
            .run(&["ls-tree", "-r", "-z", "--full-tree", commit, "--", prefix])
            .await?;
        let text = String::from_utf8_lossy(&listed.stdout).into_owned();
        let mut files = Vec::new();
        for entry in text.split('\0').filter(|entry| !entry.is_empty()) {
            let Some((meta, path)) = entry.split_once('\t') else {
                continue;
            };
            let mut parts = meta.split_whitespace();
            let (Some(mode), Some(kind), Some(object)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let Some(rel) = path.strip_prefix(prefix) else {
                continue;
            };
            // A link is never followed or copied into the view.
            if kind != "blob" || mode == "120000" {
                continue;
            }
            let content = self.run(&["cat-file", "blob", object]).await?.stdout;
            files.push((rel.to_string(), content));
        }
        Ok(files)
    }
}
