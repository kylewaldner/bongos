//! The git-backed reads of [`crate::FakeForge::over_git`]: files, folders and the default branch
//! come from bare repositories at `<base>/<owner>/<name>.git`, read with the real `git`.

use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
};

use crate::{FileContent, ForgeError, RepoInfo, RepoRef};

/// Where the bare repository of `repo` lives under `base`.
pub(crate) fn bare_path(base: &Path, repo: &RepoRef) -> PathBuf {
    base.join(format!("{}.git", repo.as_str()))
}

/// Runs git in `bare` with no global or system configuration, so the answer never depends on the
/// machine's git setup.
#[allow(
    clippy::disallowed_methods,
    reason = "GhForge runs on background threads and needs a killable child with a hard timeout"
)]
fn git(bare: &Path, args: &[&str]) -> Result<Output, ForgeError> {
    Command::new("git")
        .current_dir(bare)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .map_err(|error| ForgeError::Other(format!("git did not run: {error}")))
}

/// The bare repository of `repo`, or `NotFound` when there is none.
fn existing_bare(base: &Path, repo: &RepoRef) -> Result<PathBuf, ForgeError> {
    let bare = bare_path(base, repo);
    if bare.is_dir() {
        Ok(bare)
    } else {
        Err(ForgeError::NotFound)
    }
}

fn failure(output: &Output) -> ForgeError {
    ForgeError::Other(String::from_utf8_lossy(&output.stderr).trim().to_string())
}

/// The branch `HEAD` of the bare repository names.
fn default_branch(bare: &Path) -> Result<String, ForgeError> {
    let output = git(bare, &["symbolic-ref", "--short", "HEAD"])?;
    if !output.status.success() {
        return Err(failure(&output));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// The text of `path` at `git_ref`; a repository that is missing or has no such file is
/// `NotFound`.
pub(crate) fn file_view(
    base: &Path,
    repo: &RepoRef,
    path: &str,
    git_ref: &str,
) -> Result<FileContent, ForgeError> {
    let bare = existing_bare(base, repo)?;
    let output = git(&bare, &["show", &format!("{git_ref}:{path}")])?;
    if !output.status.success() {
        return Err(ForgeError::NotFound);
    }
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    Ok(FileContent {
        sha: crate::fake::fake_sha(&text),
        text,
    })
}

/// Whether `path` exists at the default branch of `repo`.
pub(crate) fn has_file_on_default_branch(
    base: &Path,
    repo: &RepoRef,
    path: &str,
) -> Result<bool, ForgeError> {
    let bare = existing_bare(base, repo)?;
    let branch = default_branch(&bare)?;
    Ok(git(&bare, &["show", &format!("{branch}:{path}")])?
        .status
        .success())
}

/// The paths directly in the folder `path` at the default branch (the root is `""`), in git's
/// order; `None` when nothing lies under the folder.
pub(crate) fn list_dir(
    base: &Path,
    repo: &RepoRef,
    path: &str,
) -> Result<Option<Vec<String>>, ForgeError> {
    let bare = existing_bare(base, repo)?;
    let branch = default_branch(&bare)?;
    let folder = path.trim_matches('/');
    let prefix = format!("{folder}/");
    let mut args = vec!["ls-tree", "-z", "--name-only", branch.as_str()];
    if !folder.is_empty() {
        args.push(prefix.as_str());
    }
    let output = git(&bare, &args)?;
    if !output.status.success() {
        return Err(failure(&output));
    }
    let entries: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter(|entry| !entry.is_empty())
        .map(str::to_string)
        .collect();
    Ok((folder.is_empty() || !entries.is_empty()).then_some(entries))
}

/// The default branch of the bare repository, with the settings of a private repository that
/// allows squash and rebase merges.
pub(crate) fn repo_view(base: &Path, repo: &RepoRef) -> Result<RepoInfo, ForgeError> {
    let bare = existing_bare(base, repo)?;
    Ok(RepoInfo {
        default_branch: default_branch(&bare)?,
        visibility: "private".into(),
        private: true,
        allow_merge_commit: false,
        allow_squash_merge: true,
        allow_rebase_merge: true,
    })
}
