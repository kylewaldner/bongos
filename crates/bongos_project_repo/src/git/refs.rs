use std::ffi::OsString;
use std::path::Path;

use super::command::refuse_job_written_repository;
use super::{Git, GitError, ListedCommit};

impl Git {
    /// The commits of `revision` (a commit or a range) following first parents only, newest
    /// first, each with its committer time and all its parents, from one `git rev-list`.
    pub async fn rev_list_first_parent(
        &self,
        directory: &Path,
        revision: &str,
    ) -> Result<Vec<ListedCommit>, GitError> {
        let output = self
            .run(
                directory,
                &[
                    "rev-list",
                    "--first-parent",
                    "--parents",
                    "--timestamp",
                    revision,
                ],
            )
            .await?;
        output
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let mut words = line.split_whitespace();
                let committed_at = words.next().and_then(|time| time.parse().ok());
                let id = words.next();
                match (committed_at, id) {
                    (Some(committed_at), Some(id)) => Ok(ListedCommit {
                        id: id.to_string(),
                        committed_at,
                        parents: words.map(str::to_string).collect(),
                    }),
                    _ => Err(GitError::Failed {
                        args: "rev-list --first-parent --parents --timestamp".to_string(),
                        stderr: format!("unexpected output: {line}"),
                    }),
                }
            })
            .collect()
    }

    /// The commit id `revision` names.
    pub async fn rev_parse(&self, directory: &Path, revision: &str) -> Result<String, GitError> {
        self.run(directory, &["rev-parse", "--verify", revision])
            .await
    }
    /// Adds a worktree at `path` on the new branch `branch`, made from `commit`.
    pub async fn worktree_add(
        &self,
        repository: &Path,
        path: &Path,
        branch: &str,
        commit: &str,
    ) -> Result<(), GitError> {
        let args = vec![
            OsString::from("worktree"),
            OsString::from("add"),
            OsString::from("-q"),
            OsString::from("-b"),
            OsString::from(branch),
            path.as_os_str().to_owned(),
            OsString::from(commit),
        ];
        self.run_os(repository, args).await?;
        Ok(())
    }

    /// Adds a worktree at `path` with the existing branch `branch` checked out.
    pub async fn worktree_checkout(
        &self,
        repository: &Path,
        path: &Path,
        branch: &str,
    ) -> Result<(), GitError> {
        let args = vec![
            OsString::from("worktree"),
            OsString::from("add"),
            OsString::from("-q"),
            path.as_os_str().to_owned(),
            OsString::from(branch),
        ];
        self.run_os(repository, args).await?;
        Ok(())
    }

    /// Adds a worktree at `path` with `commit` checked out and no branch.
    pub async fn worktree_add_detached(
        &self,
        repository: &Path,
        path: &Path,
        commit: &str,
    ) -> Result<(), GitError> {
        let args = vec![
            OsString::from("worktree"),
            OsString::from("add"),
            OsString::from("-q"),
            OsString::from("--detach"),
            path.as_os_str().to_owned(),
            OsString::from(commit),
        ];
        self.run_os(repository, args).await?;
        Ok(())
    }

    /// Removes the worktree at `path`, with whatever is uncommitted in it, and forgets worktrees
    /// whose folder is gone.
    pub async fn worktree_remove(&self, repository: &Path, path: &Path) -> Result<(), GitError> {
        let args = vec![
            OsString::from("worktree"),
            OsString::from("remove"),
            OsString::from("--force"),
            path.as_os_str().to_owned(),
        ];
        let removed = self.run_os(repository, args).await;
        self.run(repository, &["worktree", "prune"]).await?;
        match removed {
            Err(_) if !path.exists() => Ok(()),
            Err(GitError::Failed { args, stderr }) if stderr.contains("locked working tree") => {
                Err(GitError::WorktreeLocked { args, stderr })
            }
            other => other.map(|_| ()),
        }
    }

    /// Forgets the worktrees of `repository` whose folder is gone.
    pub async fn worktree_prune(&self, repository: &Path) -> Result<(), GitError> {
        self.run(repository, &["worktree", "prune"]).await?;
        Ok(())
    }

    /// Each local branch of `repository` with the number of its commits that no
    /// remote-tracking ref of `remote` holds, read from the refs on disk: nothing is fetched,
    /// so a branch counts as pushed only as far as the last fetch or push saw it. With no
    /// remote, each branch's whole count.
    pub async fn unpushed_counts(
        &self,
        repository: &Path,
        remote: Option<&str>,
    ) -> Result<Vec<(String, usize)>, GitError> {
        let references = self
            .run(
                repository,
                &["for-each-ref", "--format=%(refname)", "refs/heads/"],
            )
            .await?;
        let remotes = remote.map(|remote| format!("--remotes={remote}"));
        let mut counts = Vec::new();
        for reference in references.lines().filter(|line| !line.is_empty()) {
            let mut args = vec!["rev-list", "--count", reference];
            if let Some(remotes) = &remotes {
                args.extend(["--not", remotes.as_str()]);
            }
            let output = self.run(repository, &args).await?;
            let count = output.parse().map_err(|_| GitError::Failed {
                args: args.join(" "),
                stderr: format!("printed {output:?}, not a count"),
            })?;
            let branch = reference.strip_prefix("refs/heads/").unwrap_or(reference);
            counts.push((branch.to_string(), count));
        }
        Ok(counts)
    }

    /// Whether the local branch `branch` exists.
    pub async fn branch_exists(&self, repository: &Path, branch: &str) -> bool {
        let reference = format!("refs/heads/{branch}");
        self.run(repository, &["show-ref", "--verify", "--quiet", &reference])
            .await
            .is_ok()
    }

    /// Whether the local branch `branch` exists, telling an absent branch (`show-ref` exits 1)
    /// from a git that failed, which is an error.
    pub async fn has_branch(&self, repository: &Path, branch: &str) -> Result<bool, GitError> {
        let reference = format!("refs/heads/{branch}");
        let args = ["show-ref", "--verify", "--quiet", reference.as_str()];
        let shown = args.join(" ");
        refuse_job_written_repository(repository, &self.job_roots)?;
        let output = self
            .command(repository, None, args.iter().map(OsString::from).collect())
            .output()
            .await
            .map_err(|error| GitError::Spawn {
                args: shown.clone(),
                message: error.to_string(),
            })?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(GitError::Failed {
                args: shown,
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            }),
        }
    }

    /// Deletes the local branch `branch`, merged or not.
    pub async fn branch_delete(&self, repository: &Path, branch: &str) -> Result<(), GitError> {
        self.run(repository, &["branch", "-D", branch]).await?;
        Ok(())
    }

    /// The tree of `commit`.
    pub async fn tree_of(&self, directory: &Path, commit: &str) -> Result<String, GitError> {
        self.rev_parse(directory, &format!("{commit}^{{tree}}"))
            .await
    }

    /// Moves `reference` to `new` only while it is `old`. Fails, changing nothing, otherwise.
    pub async fn update_ref_cas(
        &self,
        directory: &Path,
        reference: &str,
        new: &str,
        old: &str,
    ) -> Result<(), GitError> {
        self.run(directory, &["update-ref", reference, new, old])
            .await?;
        Ok(())
    }

    /// Creates or moves `reference` to `commit`.
    pub async fn update_ref(
        &self,
        directory: &Path,
        reference: &str,
        commit: &str,
    ) -> Result<(), GitError> {
        self.run(directory, &["update-ref", reference, commit])
            .await?;
        Ok(())
    }

    /// Deletes `reference`.
    pub async fn delete_ref(&self, directory: &Path, reference: &str) -> Result<(), GitError> {
        self.run(directory, &["update-ref", "-d", reference])
            .await?;
        Ok(())
    }

    /// Whether `ancestor` is `descendant` or one of its ancestors.
    pub async fn is_ancestor(&self, directory: &Path, ancestor: &str, descendant: &str) -> bool {
        self.run(
            directory,
            &["merge-base", "--is-ancestor", ancestor, descendant],
        )
        .await
        .is_ok()
    }

    /// The commits reachable from `to` and not from `from`, oldest first.
    pub async fn commits_between(
        &self,
        directory: &Path,
        from: &str,
        to: &str,
    ) -> Result<Vec<String>, GitError> {
        let range = format!("{from}..{to}");
        Ok(self
            .run(directory, &["rev-list", "--reverse", &range])
            .await?
            .lines()
            .map(str::to_string)
            .collect())
    }

    /// The full message of `commit`.
    pub async fn message_of(&self, directory: &Path, commit: &str) -> Result<String, GitError> {
        self.run(directory, &["log", "-1", "--format=%B", commit])
            .await
    }

    /// The parents of `commit`, in order.
    pub async fn parents_of(
        &self,
        directory: &Path,
        commit: &str,
    ) -> Result<Vec<String>, GitError> {
        let line = self
            .run(directory, &["rev-list", "--parents", "-n", "1", commit])
            .await?;
        Ok(line
            .split_whitespace()
            .skip(1)
            .map(str::to_string)
            .collect())
    }
}
