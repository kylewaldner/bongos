//! The forward merge of a worked-ahead child: brings its parent's newer tip into the child's
//! branch, so the child keeps building on what the parent now holds.
//!
//! Everything here takes plain arguments (a repository checkout, the child's branch, the
//! parent's branch and tip, a run worktree) and runs git through [`SafeGit`], whose binary,
//! environment and configuration the caller's `git` gives; its git directory is replaced by the
//! repository's own.
//!
//! Apart from [`rebase_onto_default`], which a person chooses, it only ever merges: never a rebase, a reset, a forced push or an `update-ref` that is not a
//! compare-and-swap on the child's old tip.
//!
//! - [`need`] says whether the child lacks the parent's tip.
//! - [`merge_idle`] merges with no checkout: a child branch checked out clean in some worktree is
//!   merged in that tree ([`merge_in_tree`]), one checked out dirty is [`ForwardOutcome::Deferred`]
//!   with nothing written. Otherwise the merge is made with `git merge-tree --write-tree` and
//!   `git commit-tree`, and the branch is moved to it last, only while it still points at the
//!   commit the merge was made on. A child that moved meanwhile fails that swap and the whole
//!   merge is made again from its new tip, a bounded number of times. A conflict writes no commit.
//! - [`merge_in_tree`] merges in the child's own worktree with `git merge --no-ff`, unless a
//!   leftover `index.lock` or an uncommitted file the merge would also change delays it
//!   ([`ForwardOutcome::Delayed`]). A conflict stays in the tree for the child's run to resolve.
//!
//! Each has a blocking form, for a hook that runs outside an executor.
//!
//! When the parent changed under the child and a person chooses to drop the parent, the child's
//! own work is moved onto the default branch ([`rebase_onto_default`]): the one choice that moves
//! the child's branch to a commit that does not hold its old tip. The old tip is kept first under
//! [`KEPT_PREFIX`], and the branch moves only by compare-and-swap.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Output;

use bongos_confine::safe_git::{SafeGit, linked_git_dir_from_record};

use crate::worktrees_engine::common_git_dir;

/// How many times [`merge_idle`] makes the merge again when the child's branch moved while it was
/// being made.
pub const FORWARD_MERGE_TRIES: usize = 3;

/// One forward merge: the parent's tip `parent_tip` (of the branch `parent_branch`) into the
/// child's branch `child_branch`, in the repository of the checkout `repository` (its main
/// checkout or any of its worktrees).
#[derive(Clone, Copy, Debug)]
pub struct ForwardRequest<'a> {
    pub repository: &'a Path,
    pub child_branch: &'a str,
    pub parent_branch: &'a str,
    pub parent_tip: &'a str,
}

impl ForwardRequest<'_> {
    /// `merge <parent branch> into <child branch> (work ahead)`.
    pub fn commit_message(&self) -> String {
        format!(
            "merge {} into {} (work ahead)",
            self.parent_branch, self.child_branch
        )
    }
}

/// What a forward merge did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForwardOutcome {
    /// The parent's tip was merged: `commits` of the parent's commits are new in the child, and
    /// `files` are the paths the merge changed in it.
    Merged { commits: usize, files: Vec<String> },
    /// The merge conflicted on `paths`. With no checkout nothing was written; in a tree the
    /// conflict stays there.
    Conflicted { paths: Vec<String> },
    /// The child's tree cannot be merged in now: `files` are its uncommitted files the merge
    /// would also change, or the leftover `index.lock` of its git directory. Nothing was written.
    Delayed { files: Vec<String> },
    /// The child's branch is checked out in a tree with uncommitted changes. Nothing was written.
    Deferred,
    /// The child already holds the parent's tip. Nothing was written.
    UpToDate,
}

/// A forward merge's outcome and the parent commit the child now holds, which becomes its
/// `base_sha`: the parent's tip when the outcome is [`ForwardOutcome::Merged`] or
/// [`ForwardOutcome::UpToDate`], else `None` (the base is unchanged).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardMerge {
    pub outcome: ForwardOutcome,
    pub base_sha: Option<String>,
}

impl ForwardMerge {
    fn new(outcome: ForwardOutcome, parent_tip: &str) -> Self {
        let base_sha = matches!(
            outcome,
            ForwardOutcome::Merged { .. } | ForwardOutcome::UpToDate
        )
        .then(|| parent_tip.to_string());
        Self { outcome, base_sha }
    }
}

/// A git command that failed or could not run. No ref was moved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardError {
    pub args: String,
    pub message: String,
}

impl fmt::Display for ForwardError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "git {} failed: {}", self.args, self.message)
    }
}

impl std::error::Error for ForwardError {}

/// A merge commit made in the object store only, or the conflict that kept it from being made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeCommit {
    Commit(String),
    Conflict(Vec<String>),
}

/// A merge commit of `theirs` into `ours` (first parent `ours`), with the message `message`,
/// written to the object store of `git`'s repository only: no ref, index or tree changes. A
/// conflict writes no commit and names the conflicted files.
pub async fn merge_commit(
    git: &SafeGit,
    ours: &str,
    theirs: &str,
    message: &str,
) -> Result<MergeCommit, ForwardError> {
    let args = [
        "merge-tree",
        "--write-tree",
        "--name-only",
        "--no-messages",
        ours,
        theirs,
    ];
    let output = output(git, &args).await?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut lines = stdout.lines();
    let merged_tree = lines.next().unwrap_or_default().trim().to_string();
    match output.status.code() {
        Some(0) if !merged_tree.is_empty() => {}
        Some(1) => {
            let mut files: Vec<String> = lines
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect();
            files.dedup();
            return Ok(MergeCommit::Conflict(files));
        }
        _ => return Err(failed(&args, &output)),
    }
    let commit = run(
        git,
        &[
            "commit-tree",
            &merged_tree,
            "-p",
            ours,
            "-p",
            theirs,
            "-m",
            message,
        ],
    )
    .await?;
    Ok(MergeCommit::Commit(commit))
}

/// Whether the child's branch lacks the parent's tip, so a forward merge is needed.
pub async fn need(git: &SafeGit, request: &ForwardRequest<'_>) -> Result<bool, ForwardError> {
    let repo = Repo::new(git, request.repository)?;
    let child = commit_of(&repo.git, &head_ref(request.child_branch)).await?;
    Ok(!is_ancestor(&repo.git, request.parent_tip, &child).await?)
}

/// Merges the parent's tip into the child's branch without a checkout of its own; see the module
/// documentation.
pub async fn merge_idle(
    git: &SafeGit,
    request: &ForwardRequest<'_>,
) -> Result<ForwardMerge, ForwardError> {
    merge_idle_with(git, request, &mut |_| {}).await
}

/// [`merge_idle`], calling `before_swap` with the attempt (from 1) between making the merge commit
/// and the compare-and-swap that moves the branch to it.
pub(crate) async fn merge_idle_with(
    git: &SafeGit,
    request: &ForwardRequest<'_>,
    before_swap: &mut dyn FnMut(usize),
) -> Result<ForwardMerge, ForwardError> {
    let repo = Repo::new(git, request.repository)?;
    let child_ref = head_ref(request.child_branch);
    let message = request.commit_message();
    let mut tries = 0;
    loop {
        tries += 1;
        if let Some(tree) = checked_out(&repo.git, request.child_branch).await? {
            let tree_git = repo.tree_git(&tree)?;
            if is_dirty(&tree_git).await? {
                return Ok(ForwardMerge::new(
                    ForwardOutcome::Deferred,
                    request.parent_tip,
                ));
            }
            return merge_in(&repo, &tree, request).await;
        }
        let old = commit_of(&repo.git, &child_ref).await?;
        if is_ancestor(&repo.git, request.parent_tip, &old).await? {
            return Ok(ForwardMerge::new(
                ForwardOutcome::UpToDate,
                request.parent_tip,
            ));
        }
        let new = match merge_commit(&repo.git, &old, request.parent_tip, &message).await? {
            MergeCommit::Commit(new) => new,
            MergeCommit::Conflict(paths) => {
                return Ok(ForwardMerge::new(
                    ForwardOutcome::Conflicted { paths },
                    request.parent_tip,
                ));
            }
        };
        let outcome = merged(&repo.git, &old, &new, request.parent_tip).await?;
        before_swap(tries);
        // A checkout made meanwhile is merged in its tree instead: its branch never moves under it.
        if checked_out(&repo.git, request.child_branch)
            .await?
            .is_some()
        {
            if tries < FORWARD_MERGE_TRIES {
                continue;
            }
            return Err(ForwardError {
                args: "worktree list --porcelain".to_string(),
                message: format!("{} keeps being checked out", request.child_branch),
            });
        }
        let swapped = run(
            &repo.git,
            &["update-ref", "-m", &message, &child_ref, &new, &old],
        )
        .await;
        match swapped {
            Ok(_) => return Ok(ForwardMerge::new(outcome, request.parent_tip)),
            // The child moved since it was read: made again from its new tip.
            Err(_) if tries < FORWARD_MERGE_TRIES => continue,
            Err(error) => return Err(error),
        }
    }
}

/// Merges the parent's tip into the child's branch in `worktree`, the child's tree, which must
/// have the child's branch checked out; see the module documentation.
pub async fn merge_in_tree(
    git: &SafeGit,
    request: &ForwardRequest<'_>,
    worktree: &Path,
) -> Result<ForwardMerge, ForwardError> {
    let repo = Repo::new(git, request.repository)?;
    merge_in(&repo, worktree, request).await
}

/// The files the child's branch changed on its own: its tree against `merged_tip`, the last parent
/// commit it holds (a forward merge makes that the diff base), so what the parent brought in is
/// not listed. The child must hold `merged_tip`; this is what its diff and pull request show.
pub async fn own_files(
    git: &SafeGit,
    repository: &Path,
    child_branch: &str,
    merged_tip: &str,
) -> Result<Vec<String>, ForwardError> {
    let repo = Repo::new(git, repository)?;
    let child = commit_of(&repo.git, &head_ref(child_branch)).await?;
    if !is_ancestor(&repo.git, merged_tip, &child).await? {
        return Err(ForwardError {
            args: format!("merge-base --is-ancestor {merged_tip} {child_branch}"),
            message: "the child does not hold the parent commit".to_string(),
        });
    }
    names(
        &repo.git,
        &[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            merged_tip,
            &child,
        ],
    )
    .await
}

/// [`own_files`], blocking.
pub fn own_files_blocking(
    git: &SafeGit,
    repository: &Path,
    child_branch: &str,
    merged_tip: &str,
) -> Result<Vec<String>, ForwardError> {
    futures::executor::block_on(own_files(git, repository, child_branch, merged_tip))
}

/// [`need`], blocking.
pub fn need_blocking(git: &SafeGit, request: &ForwardRequest<'_>) -> Result<bool, ForwardError> {
    futures::executor::block_on(need(git, request))
}

/// [`merge_idle`], blocking.
pub fn merge_idle_blocking(
    git: &SafeGit,
    request: &ForwardRequest<'_>,
) -> Result<ForwardMerge, ForwardError> {
    futures::executor::block_on(merge_idle(git, request))
}

/// [`merge_in_tree`], blocking, for a hook.
pub fn merge_in_tree_blocking(
    git: &SafeGit,
    request: &ForwardRequest<'_>,
    worktree: &Path,
) -> Result<ForwardMerge, ForwardError> {
    futures::executor::block_on(merge_in_tree(git, request, worktree))
}

/// Whether `ancestor` is an ancestor of `descendant` (or the same commit) in the repository of the
/// checkout `repository`: a parent's new tip that does not descend from the tip the child merged
/// means the parent's branch was rewritten.
pub async fn descends(
    git: &SafeGit,
    repository: &Path,
    ancestor: &str,
    descendant: &str,
) -> Result<bool, ForwardError> {
    let repo = Repo::new(git, repository)?;
    is_ancestor(&repo.git, ancestor, descendant).await
}

/// [`descends`], blocking.
pub fn descends_blocking(
    git: &SafeGit,
    repository: &Path,
    ancestor: &str,
    descendant: &str,
) -> Result<bool, ForwardError> {
    futures::executor::block_on(descends(git, repository, ancestor, descendant))
}

/// The refs that keep a child's old tip before [`rebase_onto_default`] moves its branch:
/// `refs/bongos/kept/<child>/<n>`, `n` counting from 1.
pub const KEPT_PREFIX: &str = "refs/bongos/kept";

/// A move of a child's own work onto the default branch, in the repository of the checkout
/// `repository`: the commits of `child_branch` after `merged_tip` (the last parent commit it
/// merged), made again on `default_branch` (a branch or any revision).
#[derive(Clone, Copy, Debug)]
pub struct RebaseRequest<'a> {
    pub repository: &'a Path,
    /// The child task: names its kept refs.
    pub child: &'a str,
    pub child_branch: &'a str,
    pub merged_tip: &'a str,
    pub default_branch: &'a str,
}

/// What [`rebase_onto_default`] did. Either way the old tip is kept under `kept`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RebaseOutcome {
    /// The branch moved from `old` to `new`, a commit on the default branch's tip.
    Rebased {
        kept: String,
        old: String,
        new: String,
    },
    /// The child's work conflicts with the default branch on `paths`: the branch did not move.
    Conflicted { kept: String, paths: Vec<String> },
}

/// Moves the child's own work onto the default branch: writes its old tip to the next free
/// `refs/bongos/kept/<child>/<n>` (create only), then computes `git merge-tree --write-tree
/// --merge-base <merged_tip> <default> <child>`. A conflict writes nothing to the branch and names
/// the files. Otherwise the result is committed on the default branch's tip and the branch moved
/// to it by compare-and-swap on the old tip (in its checkout with `reset --keep` when one has it
/// checked out, which must be clean); a failed move leaves the branch where it was. Refused, with
/// nothing written, when the branch's checkout has uncommitted changes.
pub async fn rebase_onto_default(
    git: &SafeGit,
    request: &RebaseRequest<'_>,
) -> Result<RebaseOutcome, ForwardError> {
    rebase_onto_default_with(git, request, &mut || {}).await
}

/// [`rebase_onto_default`], calling `before_swap` between making the commit and moving the branch.
pub(crate) async fn rebase_onto_default_with(
    git: &SafeGit,
    request: &RebaseRequest<'_>,
    before_swap: &mut dyn FnMut(),
) -> Result<RebaseOutcome, ForwardError> {
    let repo = Repo::new(git, request.repository)?;
    let child_ref = head_ref(request.child_branch);
    let old = commit_of(&repo.git, &child_ref).await?;
    let onto = commit_of(&repo.git, request.default_branch).await?;
    let tree = checked_out(&repo.git, request.child_branch).await?;
    if let Some(tree) = &tree
        && is_dirty(&repo.tree_git(tree)?).await?
    {
        return Err(ForwardError {
            args: "status".to_string(),
            message: format!(
                "{} is checked out in {} with uncommitted changes",
                request.child_branch,
                tree.display()
            ),
        });
    }
    let kept = keep(&repo.git, request.child, &old).await?;
    let args = [
        "merge-tree",
        "--write-tree",
        "--name-only",
        "--no-messages",
        "--merge-base",
        request.merged_tip,
        &onto,
        &old,
    ];
    let output = output(&repo.git, &args).await?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut lines = stdout.lines();
    let merged_tree = lines.next().unwrap_or_default().trim().to_string();
    match output.status.code() {
        Some(0) if !merged_tree.is_empty() => {}
        Some(1) => {
            let mut paths: Vec<String> = lines
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect();
            paths.dedup();
            return Ok(RebaseOutcome::Conflicted { kept, paths });
        }
        _ => return Err(failed(&args, &output)),
    }
    let message = format!(
        "move {} onto {} (parent changed)",
        request.child_branch, request.default_branch
    );
    let new = run(
        &repo.git,
        &["commit-tree", &merged_tree, "-p", &onto, "-m", &message],
    )
    .await?;
    before_swap();
    match &tree {
        Some(tree) => {
            let tree_git = repo.tree_git(tree)?.allow_nested_repositories();
            let head = commit_of(&tree_git, "HEAD").await?;
            if head != old {
                return Err(ForwardError {
                    args: "rev-parse HEAD".to_string(),
                    message: format!("{} moved while it was rebased", request.child_branch),
                });
            }
            run(&tree_git, &["reset", "--quiet", "--keep", &new]).await?;
        }
        None => {
            run(
                &repo.git,
                &["update-ref", "-m", &message, &child_ref, &new, &old],
            )
            .await?;
        }
    }
    Ok(RebaseOutcome::Rebased { kept, old, new })
}

/// [`rebase_onto_default`], blocking.
pub fn rebase_onto_default_blocking(
    git: &SafeGit,
    request: &RebaseRequest<'_>,
) -> Result<RebaseOutcome, ForwardError> {
    futures::executor::block_on(rebase_onto_default(git, request))
}

/// Writes `commit` to the next free `refs/bongos/kept/<child>/<n>`, create only; its name.
async fn keep(git: &SafeGit, child: &str, commit: &str) -> Result<String, ForwardError> {
    let prefix = format!("{KEPT_PREFIX}/{child}/");
    let listing = run(git, &["for-each-ref", "--format=%(refname)", &prefix]).await?;
    let next = listing
        .lines()
        .filter_map(|name| name.strip_prefix(&prefix)?.parse::<u32>().ok())
        .max()
        .unwrap_or(0)
        + 1;
    let kept = format!("{prefix}{next}");
    // An empty old value: the ref must not exist yet.
    run(
        git,
        &[
            "update-ref",
            "-m",
            "kept before a rebase onto the default branch",
            &kept,
            commit,
            "",
        ],
    )
    .await?;
    Ok(kept)
}

/// The default branch of the repository of the checkout `repository`: what `origin/HEAD` names,
/// else the branch its main checkout is on.
pub async fn default_branch(git: &SafeGit, repository: &Path) -> Result<String, ForwardError> {
    let repo = Repo::new(git, repository)?;
    if let Ok(remote) = run(
        &repo.git,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
    )
    .await
        && !remote.is_empty()
    {
        return Ok(remote);
    }
    run(&repo.git, &["symbolic-ref", "--quiet", "--short", "HEAD"]).await
}

/// [`default_branch`], blocking.
pub fn default_branch_blocking(git: &SafeGit, repository: &Path) -> Result<String, ForwardError> {
    futures::executor::block_on(default_branch(git, repository))
}

/// The git directory of the tree `worktree` of the repository checkout `repository`, resolved as
/// [`merge_in_tree`] does: trusted only where git records it.
pub fn tree_git_dir(repository: &Path, worktree: &Path) -> Result<PathBuf, ForwardError> {
    Repo::new(&SafeGit::without_work_tree(PathBuf::new()), repository)?.tree_dir(worktree)
}

/// The repository's common git directory, and git on it with no work tree.
struct Repo {
    common: PathBuf,
    git: SafeGit,
}

impl Repo {
    fn new(git: &SafeGit, repository: &Path) -> Result<Self, ForwardError> {
        let refused = |message: String| ForwardError {
            args: "rev-parse --git-common-dir".to_string(),
            message,
        };
        let common = common_git_dir(repository).map_err(|error| refused(format!("{error:#}")))?;
        let common = common
            .canonicalize()
            .map_err(|error| refused(format!("{}: {error}", common.display())))?;
        let git = git.for_git_dir(&common, None);
        Ok(Self { common, git })
    }

    /// The git directory of the tree `tree`: the common directory for the main checkout, else the
    /// linked worktree's, trusted only where git records it.
    fn tree_dir(&self, tree: &Path) -> Result<PathBuf, ForwardError> {
        let gitlink = tree.join(".git");
        let main_checkout = std::fs::symlink_metadata(&gitlink)
            .is_ok_and(|metadata| metadata.file_type().is_dir())
            && gitlink.canonicalize().ok().as_ref() == Some(&self.common);
        if main_checkout {
            return Ok(self.common.clone());
        }
        linked_git_dir_from_record(tree, &self.common).map_err(|error| ForwardError {
            args: "rev-parse --git-dir".to_string(),
            message: format!("{error:#}"),
        })
    }

    /// Git in the tree `tree`, as a tree a job may have written (no hook or driver it names).
    fn tree_git(&self, tree: &Path) -> Result<SafeGit, ForwardError> {
        let git_dir = self.tree_dir(tree)?;
        Ok(self
            .git
            .for_git_dir(git_dir, Some(tree.to_path_buf()))
            .untrusted_tree())
    }
}

/// [`merge_in_tree`] for a repository already read.
async fn merge_in(
    repo: &Repo,
    worktree: &Path,
    request: &ForwardRequest<'_>,
) -> Result<ForwardMerge, ForwardError> {
    let tip = request.parent_tip;
    let git_dir = repo.tree_dir(worktree)?;
    let lock = git_dir.join("index.lock");
    if std::fs::symlink_metadata(&lock).is_ok() {
        let files = vec![lock.to_string_lossy().into_owned()];
        return Ok(ForwardMerge::new(ForwardOutcome::Delayed { files }, tip));
    }
    let tree_git = repo.tree_git(worktree)?;
    // Every command but the merge itself never starts git inside a gitlink.
    let reading = tree_git.clone().allow_nested_repositories();
    let current = run(&reading, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .await
        .unwrap_or_default();
    if current != request.child_branch {
        return Err(ForwardError {
            args: "symbolic-ref HEAD".to_string(),
            message: format!(
                "{} is on {}, not the child branch {}",
                worktree.display(),
                if current.is_empty() {
                    "a detached HEAD"
                } else {
                    &current
                },
                request.child_branch
            ),
        });
    }
    let old = commit_of(&reading, "HEAD").await?;
    if is_ancestor(&reading, tip, &old).await? {
        return Ok(ForwardMerge::new(ForwardOutcome::UpToDate, tip));
    }
    let incoming = names(
        &reading,
        &[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            &format!("{old}...{tip}"),
        ],
    )
    .await?;
    let dirty = changed_paths(&reading).await?;
    let overlap: Vec<String> = dirty
        .into_iter()
        .filter(|path| incoming.contains(path))
        .collect();
    if !overlap.is_empty() {
        return Ok(ForwardMerge::new(
            ForwardOutcome::Delayed { files: overlap },
            tip,
        ));
    }
    let message = request.commit_message();
    let args = [
        "merge",
        "--no-ff",
        "--no-edit",
        "-m",
        &message,
        "--end-of-options",
        tip,
    ];
    let attempt = output(&tree_git, &args).await?;
    if !attempt.status.success() {
        let paths = names(&reading, &["diff", "--name-only", "-z", "--diff-filter=U"])
            .await
            .unwrap_or_default();
        if paths.is_empty() {
            return Err(failed(&args, &attempt));
        }
        return Ok(ForwardMerge::new(ForwardOutcome::Conflicted { paths }, tip));
    }
    let new = commit_of(&reading, "HEAD").await?;
    let outcome = merged(&reading, &old, &new, tip).await?;
    Ok(ForwardMerge::new(outcome, tip))
}

/// The [`ForwardOutcome::Merged`] of the merge commit `new` of `tip` into `old`.
async fn merged(
    git: &SafeGit,
    old: &str,
    new: &str,
    tip: &str,
) -> Result<ForwardOutcome, ForwardError> {
    let range = format!("{old}..{tip}");
    let commits = run(git, &["rev-list", "--count", &range]).await?;
    let commits = commits.parse().map_err(|_| ForwardError {
        args: format!("rev-list --count {range}"),
        message: format!("not a count: {commits}"),
    })?;
    let files = names(
        git,
        &["diff", "--name-only", "-z", "--no-renames", old, new],
    )
    .await?;
    Ok(ForwardOutcome::Merged { commits, files })
}

/// The worktree `branch` is checked out in, if any.
async fn checked_out(git: &SafeGit, branch: &str) -> Result<Option<PathBuf>, ForwardError> {
    let listing = run(git, &["worktree", "list", "--porcelain"]).await?;
    let wanted = format!("branch {}", head_ref(branch));
    let mut tree = None;
    for line in listing.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            tree = Some(PathBuf::from(path));
        } else if line == wanted {
            return Ok(tree);
        }
    }
    Ok(None)
}

/// Whether the tree has uncommitted changes, untracked files included.
async fn is_dirty(tree_git: &SafeGit) -> Result<bool, ForwardError> {
    let reading = tree_git.clone().allow_nested_repositories();
    Ok(!changed_paths(&reading).await?.is_empty())
}

/// The tree's files with uncommitted changes, untracked files included (each one, not its
/// directory).
async fn changed_paths(tree_git: &SafeGit) -> Result<Vec<String>, ForwardError> {
    let args = [
        "status",
        "--porcelain=v1",
        "-z",
        "--no-renames",
        "--untracked-files=all",
    ];
    let output = output(tree_git, &args).await?;
    if !output.status.success() {
        return Err(failed(&args, &output));
    }
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|entry| entry.get(3..).filter(|path| !path.is_empty()))
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect())
}

/// The NUL-separated names `args` print.
async fn names(git: &SafeGit, args: &[&str]) -> Result<Vec<String>, ForwardError> {
    let output = output(git, args).await?;
    if !output.status.success() {
        return Err(failed(args, &output));
    }
    let mut names: Vec<String> = output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect();
    names.dedup();
    Ok(names)
}

/// The commit `reference` names.
async fn commit_of(git: &SafeGit, reference: &str) -> Result<String, ForwardError> {
    run(
        git,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{reference}^{{commit}}"),
        ],
    )
    .await
}

/// Whether `ancestor` is an ancestor of `of` (or the same commit).
async fn is_ancestor(git: &SafeGit, ancestor: &str, of: &str) -> Result<bool, ForwardError> {
    let args = ["merge-base", "--is-ancestor", ancestor, of];
    let output = output(git, &args).await?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(failed(&args, &output)),
    }
}

fn head_ref(branch: &str) -> String {
    format!("refs/heads/{branch}")
}

/// Runs `args` and returns what git did, whatever its exit status.
async fn output(git: &SafeGit, args: &[&str]) -> Result<Output, ForwardError> {
    let error = |message: String| ForwardError {
        args: args.join(" "),
        message,
    };
    let mut command = git
        .command(args)
        .await
        .map_err(|refusal| error(format!("{refusal:#}")))?;
    command
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .stdin(util::command::Stdio::null())
        .stdout(util::command::Stdio::piped())
        .stderr(util::command::Stdio::piped());
    command
        .output()
        .await
        .map_err(|failure| error(failure.to_string()))
}

/// Runs `args`, which must succeed; its trimmed standard output.
async fn run(git: &SafeGit, args: &[&str]) -> Result<String, ForwardError> {
    let output = output(git, args).await?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        Err(failed(args, &output))
    }
}

fn failed(args: &[&str], output: &Output) -> ForwardError {
    ForwardError {
        args: args.join(" "),
        message: String::from_utf8_lossy(&output.stderr).trim().to_string(),
    }
}

#[cfg(test)]
#[path = "forward_merge_tests.rs"]
mod tests;
