use std::path::{Path, PathBuf};

use super::{Git, GitError, Identity};

impl Git {
    /// The files with unmerged entries in the checkout at `directory`.
    pub async fn conflicted_files(&self, directory: &Path) -> Result<Vec<String>, GitError> {
        Ok(self
            .run(directory, &["diff", "--name-only", "--diff-filter=U"])
            .await?
            .lines()
            .map(str::to_string)
            .collect())
    }

    /// Whether a rebase is stopped in the checkout at `directory`.
    pub async fn rebase_in_progress(&self, directory: &Path) -> bool {
        for name in ["rebase-merge", "rebase-apply"] {
            if let Ok(path) = self
                .run(directory, &["rev-parse", "--git-path", name])
                .await
            {
                let path = PathBuf::from(path);
                let path = if path.is_absolute() {
                    path
                } else {
                    directory.join(path)
                };
                if path.exists() {
                    return true;
                }
            }
        }
        false
    }

    /// Rebases the branch checked out at `directory` onto `onto`. A conflict leaves the rebase
    /// stopped, with markers in the files, for repair.
    pub async fn rebase(
        &self,
        directory: &Path,
        onto: &str,
        identity: &Identity,
    ) -> Result<RebaseOutcome, GitError> {
        self.rebase_args(directory, identity, &["rebase", "-q", onto])
            .await
    }

    /// Moves the commits after `upstream` up to `HEAD` onto `onto`, dropping those up to and
    /// including `upstream`.
    pub async fn rebase_onto(
        &self,
        directory: &Path,
        onto: &str,
        upstream: &str,
        identity: &Identity,
    ) -> Result<RebaseOutcome, GitError> {
        self.rebase_args(
            directory,
            identity,
            &["rebase", "-q", "--onto", onto, upstream],
        )
        .await
    }

    /// Continues a stopped rebase once its files are resolved and staged.
    pub async fn rebase_continue(
        &self,
        directory: &Path,
        identity: &Identity,
    ) -> Result<RebaseOutcome, GitError> {
        self.run(directory, &["add", "-A"]).await?;
        self.rebase_args(directory, identity, &["rebase", "--continue"])
            .await
    }

    async fn rebase_args(
        &self,
        directory: &Path,
        identity: &Identity,
        args: &[&str],
    ) -> Result<RebaseOutcome, GitError> {
        match self.run_as(directory, identity, args).await {
            Ok(_) => Ok(RebaseOutcome::Done),
            Err(error) => {
                let files = self.conflicted_files(directory).await.unwrap_or_default();
                if files.is_empty() {
                    Err(error)
                } else {
                    Ok(RebaseOutcome::Conflict { files })
                }
            }
        }
    }

    /// `git reset --keep commit`: moves the branch checked out at `directory` to `commit`,
    /// refusing when that would lose an uncommitted change.
    pub async fn reset_keep(&self, directory: &Path, commit: &str) -> Result<(), GitError> {
        self.run(directory, &["reset", "-q", "--keep", commit])
            .await?;
        Ok(())
    }

    /// `git merge --ff-only commit`: moves the branch checked out at `directory` forward to
    /// `commit`, refusing when it is not a fast-forward or a file in the way would be lost.
    pub async fn merge_ff_only(&self, directory: &Path, commit: &str) -> Result<(), GitError> {
        self.run(directory, &["merge", "-q", "--ff-only", commit])
            .await?;
        Ok(())
    }
}

/// How a rebase ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RebaseOutcome {
    Done,
    /// Stopped on a textual conflict in `files`, left in place with markers.
    Conflict {
        files: Vec<String>,
    },
}

/// The hex SHA-256 of `diff` (a `git diff` without color) with each hunk header cut to `@@` and
/// each `index` line left out: the line numbers and blob ids are all a rebase changes in it.
/// A content line starts with a space, `+`, `-` or `\`, and a binary literal line with a length
/// letter, so neither is mistaken for one of those.
pub(super) fn rebase_stable_digest(diff: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};

    let mut hasher = Sha256::new();
    for line in diff.split_inclusive(|byte| *byte == b'\n') {
        if line.starts_with(b"index ") {
            continue;
        }
        if line.starts_with(b"@@") {
            hasher.update(b"@@\n");
        } else {
            hasher.update(line);
        }
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
