use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::{Git, GitError, Identity, JobRootsSource};

impl Git {
    /// Runs git with `args` in `directory` and returns its trimmed output.
    pub async fn run(&self, directory: &Path, args: &[&str]) -> Result<String, GitError> {
        self.run_os(directory, args.iter().map(OsString::from).collect())
            .await
    }

    pub(super) async fn run_os(
        &self,
        directory: &Path,
        args: Vec<OsString>,
    ) -> Result<String, GitError> {
        let output = self.run_bytes(directory, args, None).await?;
        Ok(String::from_utf8_lossy(&output).trim().to_string())
    }

    /// Runs git with `args` in `directory` and returns its raw standard output, untrimmed, for
    /// `-z` listings whose paths may start or end with white space.
    pub async fn run_raw(&self, directory: &Path, args: &[&str]) -> Result<Vec<u8>, GitError> {
        self.run_bytes(directory, args.iter().map(OsString::from).collect(), None)
            .await
    }

    /// Runs git with `args` in `directory`, feeding it `stdin`, and returns its raw output.
    pub(super) async fn run_bytes(
        &self,
        directory: &Path,
        args: Vec<OsString>,
        stdin: Option<Vec<u8>>,
    ) -> Result<Vec<u8>, GitError> {
        self.run_bytes_with_index(directory, None, args, stdin)
            .await
    }

    /// [`Self::run_bytes`] with `GIT_INDEX_FILE` set to `index`, when given.
    pub(super) async fn run_bytes_with_index(
        &self,
        directory: &Path,
        index: Option<&Path>,
        args: Vec<OsString>,
        stdin: Option<Vec<u8>>,
    ) -> Result<Vec<u8>, GitError> {
        refuse_job_written_repository(directory, &self.job_roots)?;
        let mut command = self.command(directory, index, args);
        command.kill_on_drop(false);
        if let Some(input) = stdin {
            command.stdin(input);
        }
        let output = command.output().await.map_err(|error| GitError::Spawn {
            args: command.shown(),
            message: error.to_string(),
        })?;
        if output.status.success() {
            Ok(output.stdout)
        } else {
            Err(GitError::Failed {
                args: command.shown(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            })
        }
    }

    /// A git command with `args` in `directory`, with `GIT_INDEX_FILE` set to `index` when
    /// given, over the repository environment policy: the variables that point git at another
    /// repository, index or configuration are removed from the inherited environment, so the
    /// command works on `directory` and nothing else, whatever environment the process runs in
    /// (a git hook, for one, sets `GIT_DIR` and `GIT_INDEX_FILE`).
    pub(super) fn command(
        &self,
        directory: &Path,
        index: Option<&Path>,
        args: Vec<OsString>,
    ) -> bongos_git::GitCommand {
        let mut command =
            bongos_git::GitCommand::new(&self.binary, &bongos_git::EnvPolicy::REPOSITORY);
        command.current_dir(directory);
        for (key, value) in &self.config {
            command.arg("-c").arg(format!("{key}={value}"));
        }
        command.args(args);
        if let Some(index) = index {
            command.env("GIT_INDEX_FILE", index);
        }
        if self.isolated {
            command
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1");
        }
        for (key, value) in &self.envs {
            command.env(key, value);
        }
        if let Some((name, value)) = &self.secret {
            command.secret_env(name, value.clone());
        }
        command
    }

    /// Runs git with `args` in `directory` until it ends or `timeout` resolves, whichever is
    /// first; then the child is killed. Nothing is read from stdin.
    pub(super) async fn run_bounded(
        &self,
        directory: &Path,
        args: Vec<OsString>,
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<String, GitError> {
        refuse_job_written_repository(directory, &self.job_roots)?;
        let command = self.command(directory, None, args);
        let timed_out = std::sync::atomic::AtomicBool::new(false);
        let output = command
            .output_until(async {
                timeout.await;
                timed_out.store(true, std::sync::atomic::Ordering::SeqCst);
            })
            .await;
        let output = match output {
            Ok(output) => output,
            Err(_) if timed_out.load(std::sync::atomic::Ordering::SeqCst) => {
                return Err(GitError::Failed {
                    args: command.shown(),
                    stderr: "timed out; the git process was stopped".to_string(),
                });
            }
            Err(error) => {
                return Err(GitError::Spawn {
                    args: command.shown(),
                    message: error.to_string(),
                });
            }
        };
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
        } else {
            Err(GitError::Failed {
                args: command.shown(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            })
        }
    }

    /// Runs git with `args` in `directory` against the index file `index` instead of the
    /// repository's, feeding it `stdin`, and returns its raw output.
    pub async fn run_on_index(
        &self,
        directory: &Path,
        index: &Path,
        args: &[&str],
        stdin: Option<Vec<u8>>,
    ) -> Result<Vec<u8>, GitError> {
        let args = args.iter().map(OsString::from).collect();
        self.run_bytes_with_index(directory, Some(index), args, stdin)
            .await
    }

    /// Runs git with `identity` as author and committer and signing off.
    pub(super) async fn run_as(
        &self,
        directory: &Path,
        identity: &Identity,
        args: &[&str],
    ) -> Result<String, GitError> {
        let mut all = vec![
            "-c".to_string(),
            format!("user.name={}", identity.name),
            "-c".to_string(),
            format!("user.email={}", identity.email),
            "-c".to_string(),
            "commit.gpgsign=false".to_string(),
            "-c".to_string(),
            "core.editor=true".to_string(),
        ];
        all.extend(args.iter().map(|arg| arg.to_string()));
        self.run_os(directory, all.into_iter().map(OsString::from).collect())
            .await
    }
}

/// Refuses to run git in `directory` when the repository git would find there has its git
/// directory, or the common directory its `commondir` names, inside a job root of `job_roots`:
/// a sandboxed job may have written its configuration and hooks. Everything else runs as before.
pub(super) fn refuse_job_written_repository(
    directory: &Path,
    job_roots: &JobRootsSource,
) -> Result<(), GitError> {
    refuse_job_written_repository_with(directory, &|path: &Path| job_roots.contains(path))
}

/// [`refuse_job_written_repository`] with `in_job_root` deciding what lies inside a job root.
pub(crate) fn refuse_job_written_repository_with(
    directory: &Path,
    in_job_root: &dyn Fn(&Path) -> bool,
) -> Result<(), GitError> {
    match discovered_git_dir(directory) {
        Some(git_dir) => bongos_confine::safe_git::check_git_dir_with(&git_dir, in_job_root)
            .map_err(|error| GitError::Refused {
                message: error.to_string(),
            }),
        None => Ok(()),
    }
}

/// The git directory git would discover from `directory` (none of the redirecting variables are
/// set; see [`bongos_git::EnvPolicy::REPOSITORY`]): the nearest ancestor holding a `.git` directory, the
/// target of a `.git` file's `gitdir:` line, or an ancestor that is itself a git directory (a bare
/// repository). A `.git` file that cannot be read stands for itself, so a job root around it still
/// refuses it.
fn discovered_git_dir(directory: &Path) -> Option<PathBuf> {
    let start = std::fs::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf());
    for ancestor in start.ancestors() {
        let dot_git = ancestor.join(".git");
        if let Ok(metadata) = std::fs::metadata(&dot_git) {
            if metadata.is_dir() {
                return Some(dot_git);
            }
            let pointer = std::fs::read_to_string(&dot_git).ok().and_then(|text| {
                let target = text.lines().next()?.strip_prefix("gitdir:")?.trim();
                (!target.is_empty()).then(|| ancestor.join(target))
            });
            return Some(pointer.unwrap_or(dot_git));
        }
        let has = |name: &str| std::fs::symlink_metadata(ancestor.join(name)).is_ok();
        if has("HEAD") && ((has("objects") && has("refs")) || has("commondir")) {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}
