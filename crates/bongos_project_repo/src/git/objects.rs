use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::rebase::rebase_stable_digest;
use super::{Git, GitError, Identity, TreeEntry};

impl Git {
    /// Every file of the tree `treeish` names, recursively, in one `git ls-tree -r`.
    pub async fn ls_tree_r(
        &self,
        directory: &Path,
        treeish: &str,
    ) -> Result<Vec<TreeEntry>, GitError> {
        let args = ["ls-tree", "-r", "-z", "--full-tree", treeish]
            .into_iter()
            .map(OsString::from)
            .collect();
        let output = self.run_bytes(directory, args, None).await?;
        let mut entries = Vec::new();
        for record in output.split(|byte| *byte == 0) {
            if record.is_empty() {
                continue;
            }
            let record = String::from_utf8_lossy(record);
            let Some((meta, path)) = record.split_once('\t') else {
                continue;
            };
            let mut parts = meta.split(' ');
            let (Some(mode), Some(kind), Some(object)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            entries.push(TreeEntry {
                mode: mode.to_string(),
                kind: kind.to_string(),
                object: object.to_string(),
                path: path.to_string(),
            });
        }
        Ok(entries)
    }

    /// The contents of each object in `objects` (object ids, or `<commit>:<path>`), in order,
    /// from one `git cat-file --batch`. A missing object is `None`.
    pub async fn cat_file_batch(
        &self,
        directory: &Path,
        objects: &[String],
    ) -> Result<Vec<Option<Vec<u8>>>, GitError> {
        if objects.is_empty() {
            return Ok(Vec::new());
        }
        let mut input = Vec::new();
        for object in objects {
            input.extend_from_slice(object.as_bytes());
            input.push(b'\n');
        }
        let args = vec![OsString::from("cat-file"), OsString::from("--batch")];
        let output = self.run_bytes(directory, args, Some(input)).await?;
        let malformed = |what: &str| GitError::Failed {
            args: "cat-file --batch".to_string(),
            stderr: format!("unexpected output: {what}"),
        };
        let mut contents = Vec::with_capacity(objects.len());
        let mut rest = output.as_slice();
        for _ in objects {
            let newline = rest
                .iter()
                .position(|byte| *byte == b'\n')
                .ok_or_else(|| malformed("a header without a newline"))?;
            let header = String::from_utf8_lossy(&rest[..newline]).to_string();
            rest = &rest[newline + 1..];
            if header.ends_with(" missing") || header.ends_with(" ambiguous") {
                contents.push(None);
                continue;
            }
            let size: usize = header
                .rsplit(' ')
                .next()
                .and_then(|size| size.parse().ok())
                .ok_or_else(|| malformed(&header))?;
            if rest.len() < size + 1 {
                return Err(malformed("a short object"));
            }
            contents.push(Some(rest[..size].to_vec()));
            rest = &rest[size + 1..];
        }
        Ok(contents)
    }

    /// Writes each of `files` (paths of files on disk) as a blob and returns their ids, in order.
    pub async fn hash_objects(
        &self,
        directory: &Path,
        files: &[PathBuf],
    ) -> Result<Vec<String>, GitError> {
        if files.is_empty() {
            return Ok(Vec::new());
        }
        let mut input = Vec::new();
        for file in files {
            input.extend_from_slice(file.as_os_str().as_encoded_bytes());
            input.push(b'\n');
        }
        let args = ["hash-object", "-w", "--no-filters", "--stdin-paths"]
            .into_iter()
            .map(OsString::from)
            .collect();
        let output = self.run_bytes(directory, args, Some(input)).await?;
        Ok(String::from_utf8_lossy(&output)
            .lines()
            .map(str::to_string)
            .collect())
    }

    /// Makes a commit of `tree` with `parents` and `message` without touching any ref.
    pub async fn commit_tree(
        &self,
        directory: &Path,
        tree: &str,
        parents: &[&str],
        message: &str,
        identity: &Identity,
    ) -> Result<String, GitError> {
        let mut args = vec!["commit-tree", tree];
        for parent in parents {
            args.push("-p");
            args.push(parent);
        }
        args.push("-m");
        args.push(message);
        self.run_as(directory, identity, &args).await
    }

    /// The binary diff from `from` to `to`.
    pub async fn diff_binary(
        &self,
        directory: &Path,
        from: &str,
        to: &str,
    ) -> Result<Vec<u8>, GitError> {
        let args = ["diff", "--binary", from, to]
            .into_iter()
            .map(OsString::from)
            .collect();
        self.run_bytes(directory, args, None).await
    }

    /// The text of the diff from `from` to `to`, as `git diff` shows it (no color, no external
    /// diff or text conversion).
    pub async fn diff_text(
        &self,
        directory: &Path,
        from: &str,
        to: &str,
    ) -> Result<String, GitError> {
        let args = [
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            from,
            to,
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        let output = self.run_bytes(directory, args, None).await?;
        Ok(String::from_utf8_lossy(&output).into_owned())
    }

    /// The paths that differ between `from` and `to`, sorted.
    pub async fn diff_names(
        &self,
        directory: &Path,
        from: &str,
        to: &str,
    ) -> Result<Vec<String>, GitError> {
        let output = self
            .run(
                directory,
                &["diff", "--name-only", "--no-renames", from, to],
            )
            .await?;
        Ok(output.lines().map(str::to_string).collect())
    }

    /// The best common ancestor of `a` and `b`.
    pub async fn merge_base(&self, directory: &Path, a: &str, b: &str) -> Result<String, GitError> {
        self.run(directory, &["merge-base", a, b]).await
    }

    /// The id of the diff from `from` to `to` (binary contents included, renames off, no external
    /// diff or text conversion), or `"empty"` when they hold the same files: its stable
    /// `git patch-id`, then the SHA-256 of the diff without its hunk headers and `index` lines.
    /// `git patch-id` ignores whitespace inside a line; the digest does not, so `rm -rf /tmp/x`
    /// and `rm -rf / tmp/x` get different ids. Both stay the same when the two commits are
    /// rebased together onto another base without touching the lines around the changed ones.
    pub async fn patch_id(
        &self,
        directory: &Path,
        from: &str,
        to: &str,
    ) -> Result<String, GitError> {
        let args = [
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--full-index",
            "--binary",
            from,
            to,
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        let diff = self.run_bytes(directory, args, None).await?;
        if diff.is_empty() {
            return Ok("empty".to_string());
        }
        let args = ["patch-id", "--stable"]
            .into_iter()
            .map(OsString::from)
            .collect();
        let digest = rebase_stable_digest(&diff);
        let output = self.run_bytes(directory, args, Some(diff)).await?;
        let text = String::from_utf8_lossy(&output);
        let patch_id = text.split_whitespace().next().unwrap_or("empty");
        Ok(format!("{patch_id}-{digest}"))
    }

    /// The tree of `git revert` of `commit` applied to `onto`, by a merge that touches no
    /// checkout; `None` when it conflicts.
    pub async fn revert_tree(
        &self,
        directory: &Path,
        commit: &str,
        onto: &str,
    ) -> Result<Option<String>, GitError> {
        let base = format!("--merge-base={commit}");
        let parent = format!("{commit}^");
        match self
            .run(
                directory,
                &["merge-tree", "--write-tree", &base, onto, &parent],
            )
            .await
        {
            Ok(output) => Ok(output.lines().next().map(str::to_string)),
            Err(GitError::Failed { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Applies `patch` to the files and index of the checkout at `directory`.
    pub async fn apply_index(&self, directory: &Path, patch: Vec<u8>) -> Result<(), GitError> {
        if patch.is_empty() {
            return Ok(());
        }
        let args = ["apply", "--index"]
            .into_iter()
            .map(OsString::from)
            .collect();
        self.run_bytes(directory, args, Some(patch)).await?;
        Ok(())
    }
}
