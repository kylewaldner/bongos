//! A runner over the `git` binary. Every call runs with `GIT_TERMINAL_PROMPT=0`, so a missing
//! credential fails instead of waiting for input, and without the inherited variables that point
//! git at another repository (`GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE` and the like).

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// The message of [`GitError::GitMissing`].
const GIT_MISSING: &str =
    "git is not installed (needed for project repositories); install git and try again";

pub const DEFAULT_IDENTITY_NAME: &str = "bongos";
pub const DEFAULT_IDENTITY_EMAIL: &str = "bongos@localhost";

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("git is not installed (needed for project repositories); install git and try again")]
    GitMissing,
    #[error("running git {args}: {message}")]
    Spawn { args: String, message: String },
    #[error("git {args} failed: {stderr}")]
    Failed { args: String, stderr: String },
    /// Git refused to remove a worktree that is locked; prints as `Failed` does.
    #[error("git {args} failed: {stderr}")]
    WorktreeLocked { args: String, stderr: String },
    /// The repository git would use in the directory was written by a sandboxed job.
    #[error("{message}")]
    Refused { message: String },
}

impl GitError {
    /// The text a person sees when git is missing.
    pub fn missing_message() -> &'static str {
        GIT_MISSING
    }
}

/// Who a commit made by bongos is by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub name: String,
    pub email: String,
}

impl Default for Identity {
    fn default() -> Self {
        Self {
            name: DEFAULT_IDENTITY_NAME.to_string(),
            email: DEFAULT_IDENTITY_EMAIL.to_string(),
        }
    }
}

/// A commit id.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CommitId(pub String);

/// A tree id.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TreeId(pub String);

/// The tree to read: a commit's, or a tree object directly.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TreeRef {
    Commit(CommitId),
    Tree(TreeId),
}

impl TreeRef {
    /// The object name git resolves to the tree.
    pub fn treeish(&self) -> &str {
        match self {
            TreeRef::Commit(CommitId(id)) | TreeRef::Tree(TreeId(id)) => id,
        }
    }
}

/// One file of a tree, as `git ls-tree -r` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry {
    pub mode: String,
    /// `blob`, or `commit` for a submodule.
    pub kind: String,
    pub object: String,
    /// Relative to the tree's root, `/`-separated.
    pub path: String,
}

/// One commit of a first-parent listing, as `git rev-list --parents --timestamp` prints it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedCommit {
    pub id: String,
    /// The committer time, in seconds since the epoch.
    pub committed_at: i64,
    /// Every parent, the first one first.
    pub parents: Vec<String>,
}

/// The environment variables that make git work on another repository, index, object store,
/// configuration, history or attributes than the one in the directory it runs in, or read
/// pathspecs differently. They are removed from the inherited environment of every command.
const REDIRECTING_VARIABLES: [&str; 19] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_INDEX_FILE",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_ATTR_SOURCE",
    "GIT_SHALLOW_FILE",
    "GIT_GRAFT_FILE",
    "GIT_REPLACE_REF_BASE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
];

/// A located git binary.
#[derive(Clone, Debug)]
pub struct Git {
    binary: PathBuf,
    isolated: bool,
    job_roots: JobRootsSource,
}

/// The job roots registry a [`Git`] consults: the process's, or one given by a test.
#[derive(Clone, Default)]
struct JobRootsSource(Option<std::sync::Arc<util::job_roots::JobRoots>>);

impl std::fmt::Debug for JobRootsSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let source = if self.0.is_some() { "given" } else { "process" };
        formatter.write_str(source)
    }
}

impl JobRootsSource {
    fn contains(&self, path: &Path) -> bool {
        match &self.0 {
            Some(roots) => roots.contains(path),
            None => util::job_roots::contains(path),
        }
    }
}

impl Git {
    /// Finds git on the `PATH` of this process.
    pub fn locate() -> Result<Self, GitError> {
        which::which("git")
            .map(Self::at)
            .map_err(|_| GitError::GitMissing)
    }

    /// Finds git in the directories of `path`, a `PATH`-style list. Lets a caller look up git
    /// without reading or changing the environment of the process.
    pub fn locate_in(path: &OsStr) -> Result<Self, GitError> {
        which::which_in("git", Some(path), ".")
            .map(Self::at)
            .map_err(|_| GitError::GitMissing)
    }

    /// A runner for the binary at `binary`.
    pub fn at(binary: PathBuf) -> Self {
        Self {
            binary,
            isolated: false,
            job_roots: JobRootsSource::default(),
        }
    }

    /// The git binary this runs.
    pub fn binary(&self) -> &Path {
        &self.binary
    }

    /// Whether this ignores the user's and the system's git configuration.
    pub fn is_isolated(&self) -> bool {
        self.isolated
    }

    /// Ignores the user's and the system's git configuration, for tests.
    pub fn isolated(mut self) -> Self {
        self.isolated = true;
        self
    }

    /// Decides what lies inside a job root with `roots` instead of the process's registry, for
    /// tests.
    #[cfg(test)]
    pub(crate) fn with_job_roots(
        mut self,
        roots: std::sync::Arc<util::job_roots::JobRoots>,
    ) -> Self {
        self.job_roots = JobRootsSource(Some(roots));
        self
    }

    /// Runs git with `args` in `directory` and returns its trimmed output.
    pub async fn run(&self, directory: &Path, args: &[&str]) -> Result<String, GitError> {
        self.run_os(directory, args.iter().map(OsString::from).collect())
            .await
    }

    async fn run_os(&self, directory: &Path, args: Vec<OsString>) -> Result<String, GitError> {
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
    async fn run_bytes(
        &self,
        directory: &Path,
        args: Vec<OsString>,
        stdin: Option<Vec<u8>>,
    ) -> Result<Vec<u8>, GitError> {
        self.run_bytes_with_index(directory, None, args, stdin)
            .await
    }

    /// [`Self::run_bytes`] with `GIT_INDEX_FILE` set to `index`, when given.
    async fn run_bytes_with_index(
        &self,
        directory: &Path,
        index: Option<&Path>,
        args: Vec<OsString>,
        stdin: Option<Vec<u8>>,
    ) -> Result<Vec<u8>, GitError> {
        use futures::AsyncWriteExt as _;

        let shown = args
            .iter()
            .map(|arg| arg.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        let spawn_error = |error: std::io::Error| GitError::Spawn {
            args: shown.clone(),
            message: error.to_string(),
        };
        refuse_job_written_repository(directory, &self.job_roots)?;
        let mut command = self.command(directory, index, args);
        let output = match stdin {
            None => command.output().await.map_err(spawn_error)?,
            Some(input) => {
                command
                    .stdin(util::command::Stdio::piped())
                    .stdout(util::command::Stdio::piped())
                    .stderr(util::command::Stdio::piped());
                let mut child = command.spawn().map_err(spawn_error)?;
                let mut pipe = child.stdin.take();
                // Written while the output is read, so a large answer never fills its pipe and
                // stalls the writer.
                let feed = async move {
                    if let Some(pipe) = pipe.as_mut() {
                        pipe.write_all(&input).await?;
                        pipe.close().await?;
                    }
                    drop(pipe);
                    Ok::<(), std::io::Error>(())
                };
                let (fed, output) = futures::join!(feed, child.output());
                let output = output.map_err(spawn_error)?;
                if output.status.success() {
                    fed.map_err(spawn_error)?;
                }
                output
            }
        };
        if output.status.success() {
            Ok(output.stdout)
        } else {
            Err(GitError::Failed {
                args: shown,
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            })
        }
    }

    /// A git command with `args` in `directory`, with `GIT_INDEX_FILE` set to `index` when
    /// given. The variables that point git at another repository, index or configuration are
    /// removed from the inherited environment first, so the command works on `directory` and
    /// nothing else, whatever environment the process runs in (a git hook, for one, sets
    /// `GIT_DIR` and `GIT_INDEX_FILE`).
    fn command(
        &self,
        directory: &Path,
        index: Option<&Path>,
        args: Vec<OsString>,
    ) -> util::command::Command {
        let mut command = util::command::new_command(&self.binary);
        for name in REDIRECTING_VARIABLES {
            command.env_remove(name);
        }
        for (name, _) in std::env::vars_os() {
            let numbered = name.to_str().is_some_and(|name| {
                name.starts_with("GIT_CONFIG_KEY_") || name.starts_with("GIT_CONFIG_VALUE_")
            });
            if numbered {
                command.env_remove(name);
            }
        }
        // Replacement refs (`git replace`) would make an object read as another one, so what a
        // commit holds could differ from what its id names.
        command
            .current_dir(directory)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .args(args);
        if let Some(index) = index {
            command.env("GIT_INDEX_FILE", index);
        }
        if self.isolated {
            command
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1");
        }
        command
    }

    /// Runs git with `args` in `directory` until it ends or `timeout` resolves, whichever is
    /// first; then the child is killed. Nothing is read from stdin.
    async fn run_bounded(
        &self,
        directory: &Path,
        args: Vec<OsString>,
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<String, GitError> {
        use futures::FutureExt as _;

        let shown = args
            .iter()
            .map(|arg| arg.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        refuse_job_written_repository(directory, &self.job_roots)?;
        let mut command = self.command(directory, None, args);
        command
            .stdin(util::command::Stdio::null())
            .kill_on_drop(true);
        // Dropping the output future drops the child, which kills it.
        let output = command.output().fuse();
        let timeout = timeout.fuse();
        futures::pin_mut!(output, timeout);
        let output = futures::select_biased! {
            output = output => output.map_err(|error| GitError::Spawn {
                args: shown.clone(),
                message: error.to_string(),
            })?,
            () = timeout => {
                return Err(GitError::Failed {
                    args: shown,
                    stderr: "timed out; the git process was stopped".to_string(),
                });
            }
        };
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
        } else {
            Err(GitError::Failed {
                args: shown,
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            })
        }
    }

    /// Makes `directory` (which must exist) a repository whose first branch is `branch`.
    pub async fn init_repo(&self, directory: &Path, branch: &str) -> Result<(), GitError> {
        self.run(directory, &["init", "-q", "-b", branch]).await?;
        Ok(())
    }

    /// Stages everything in `directory` and commits it, returning the new commit's id.
    pub async fn commit_all(
        &self,
        directory: &Path,
        message: &str,
        identity: &Identity,
    ) -> Result<String, GitError> {
        self.run(directory, &["add", "-A"]).await?;
        let args = [
            "-c".to_string(),
            format!("user.name={}", identity.name),
            "-c".to_string(),
            format!("user.email={}", identity.email),
            "-c".to_string(),
            "commit.gpgsign=false".to_string(),
            "commit".to_string(),
            "-q".to_string(),
            "--allow-empty".to_string(),
            "-m".to_string(),
            message.to_string(),
        ];
        self.run_os(directory, args.into_iter().map(OsString::from).collect())
            .await?;
        self.rev_parse(directory, "HEAD").await
    }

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

    /// The configured remote of `repository` whose `remote.<name>.url` is `url`, read from the
    /// repository's own configuration only; `None` when no remote has that address.
    pub async fn remote_with_url(
        &self,
        repository: &Path,
        url: &str,
    ) -> Result<Option<String>, GitError> {
        let args = ["config", "--local", "--get-regexp", r"^remote\..*\.url$"];
        let listing = match self.run(repository, &args).await {
            Ok(listing) => listing,
            // `git config --get-regexp` exits 1 with nothing on stderr when nothing matches.
            Err(GitError::Failed { stderr, .. }) if stderr.is_empty() => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(listing.lines().find_map(|line| {
            let (key, value) = line.split_once(' ')?;
            let name = key.strip_prefix("remote.")?.strip_suffix(".url")?;
            (value == url).then(|| name.to_string())
        }))
    }

    /// Deletes the local branch `branch`, merged or not.
    pub async fn branch_delete(&self, repository: &Path, branch: &str) -> Result<(), GitError> {
        self.run(repository, &["branch", "-D", branch]).await?;
        Ok(())
    }

    /// Runs git with `identity` as author and committer and signing off.
    async fn run_as(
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

    /// Whether the checkout at `directory` has no uncommitted change, untracked files included.
    pub async fn is_clean(&self, directory: &Path) -> Result<bool, GitError> {
        Ok(self
            .run(
                directory,
                &["status", "--porcelain", "--untracked-files=all"],
            )
            .await?
            .is_empty())
    }

    /// The tree of `commit`.
    pub async fn tree_of(&self, directory: &Path, commit: &str) -> Result<String, GitError> {
        self.rev_parse(directory, &format!("{commit}^{{tree}}"))
            .await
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

    /// Brings the index and files of the checkout at `directory` to its `HEAD` after the branch
    /// moved forward under it, removing the files the new commit no longer has.
    pub async fn update_checkout(&self, directory: &Path) -> Result<(), GitError> {
        self.run(directory, &["read-tree", "--reset", "-u", "HEAD"])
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

    /// Commits what is uncommitted in the checkout at `directory` as `identity`; `None` when
    /// there was nothing to commit.
    pub async fn commit_if_dirty(
        &self,
        directory: &Path,
        message: &str,
        identity: &Identity,
    ) -> Result<Option<String>, GitError> {
        if self.is_clean(directory).await? {
            return Ok(None);
        }
        self.run(directory, &["add", "-A"]).await?;
        self.run_as(directory, identity, &["commit", "-q", "-m", message])
            .await?;
        Ok(Some(self.rev_parse(directory, "HEAD").await?))
    }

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

    /// Pushes `refspec` to `remote` (a URL or a remote name).
    pub async fn push(
        &self,
        directory: &Path,
        remote: &str,
        refspec: &str,
    ) -> Result<(), GitError> {
        self.run(directory, &["push", "-q", remote, refspec])
            .await?;
        Ok(())
    }

    /// Pushes the branch `branch` to the same branch of `remote` (a validated remote name or
    /// URL), never forcing but through `lease` (`<branch>:<expected commit>`), and gives up when
    /// `timeout` resolves. Options end before the remote, and the `ext` transport is refused.
    pub async fn push_branch(
        &self,
        directory: &Path,
        remote: &str,
        branch: &str,
        lease: Option<&str>,
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<(), GitError> {
        let mut args = vec![
            OsString::from("-c"),
            OsString::from("protocol.ext.allow=never"),
            OsString::from("push"),
            OsString::from("-q"),
        ];
        if let Some(lease) = lease {
            args.push(OsString::from(format!("--force-with-lease={lease}")));
        }
        args.push(OsString::from("--"));
        args.push(OsString::from(remote));
        args.push(OsString::from(format!(
            "refs/heads/{branch}:refs/heads/{branch}"
        )));
        self.run_bounded(directory, args, timeout).await?;
        Ok(())
    }

    /// Runs a network git command (`args` after the protocol guard) until it ends or `timeout`
    /// resolves, and returns (succeeded, standard output, standard error) without treating a
    /// failing exit as an error, with a stable (C) locale for parsable messages. A timeout
    /// stops the child and is [`PushFailure::Unreachable`]. Unless the user chose an ssh
    /// command, ssh runs in batch mode, so it fails instead of prompting.
    async fn run_remote_capture(
        &self,
        directory: &Path,
        args: Vec<OsString>,
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<(bool, String, String), PushFailure> {
        use futures::FutureExt as _;

        refuse_job_written_repository(directory, &self.job_roots)
            .map_err(|error| PushFailure::Other(error.to_string()))?;
        let ssh_chosen = std::env::var_os("GIT_SSH_COMMAND").is_some()
            || std::env::var_os("GIT_SSH").is_some()
            || self
                .run(directory, &["config", "--get", "core.sshCommand"])
                .await
                .is_ok_and(|command| !command.is_empty());
        let mut full = vec![
            OsString::from("-c"),
            OsString::from("protocol.ext.allow=never"),
        ];
        full.extend(args);
        let mut command = self.command(directory, None, full);
        command
            .env("LC_ALL", "C")
            .stdin(util::command::Stdio::null())
            .kill_on_drop(true);
        if !ssh_chosen {
            command.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
        }
        // Dropping the output future drops the child, which kills it.
        let output = command.output().fuse();
        let timeout = timeout.fuse();
        futures::pin_mut!(output, timeout);
        let output = futures::select_biased! {
            output = output => output
                .map_err(|error| PushFailure::Other(format!("running git: {error}")))?,
            () = timeout => return Err(PushFailure::Unreachable),
        };
        Ok((
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).to_string(),
            String::from_utf8_lossy(&output.stderr).to_string(),
        ))
    }

    /// Runs a network git command (`args` after the protocol guard), bounded by `timeout`, and
    /// classifies a failure.
    async fn run_remote(
        &self,
        directory: &Path,
        args: Vec<OsString>,
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<String, PushFailure> {
        let (ok, stdout, stderr) = self.run_remote_capture(directory, args, timeout).await?;
        if ok {
            Ok(stdout)
        } else {
            Err(classify_push_failure(ok, &stdout, &stderr))
        }
    }

    /// Updates several refs of `remote` in one atomic push, each through its own lease: either
    /// every swap applies or none does. A swap whose `expected` is stale (or, with `None`, whose
    /// ref exists) fails the whole push as [`PushFailure::Stale`]. The new objects must exist
    /// in the repository at `directory`. Deleting a ref the remote no longer has is stale too.
    /// No swaps is no push. Every reference must lie under `refs/bongos/` and every object id
    /// be a full one; gives up as [`PushFailure::Unreachable`] when `timeout` resolves.
    pub async fn push_cas(
        &self,
        directory: &Path,
        remote: &str,
        swaps: &[RefSwap],
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<(), PushFailure> {
        if swaps.is_empty() {
            return Ok(());
        }
        for swap in swaps {
            validate_swap_reference(&swap.reference)?;
            for oid in [&swap.new, &swap.expected].into_iter().flatten() {
                if !is_full_object_id(oid) {
                    return Err(PushFailure::Other(format!(
                        "not a full object id for {}: {oid:?}",
                        swap.reference
                    )));
                }
            }
        }
        let mut args = vec![
            OsString::from("push"),
            OsString::from("--atomic"),
            OsString::from("--porcelain"),
        ];
        for swap in swaps {
            args.push(OsString::from(format!(
                "--force-with-lease={}:{}",
                swap.reference,
                swap.expected.as_deref().unwrap_or("")
            )));
        }
        args.push(OsString::from("--"));
        args.push(OsString::from(remote));
        for swap in swaps {
            args.push(OsString::from(format!(
                "{}:{}",
                swap.new.as_deref().unwrap_or(""),
                swap.reference
            )));
        }
        let (ok, stdout, stderr) = self.run_remote_capture(directory, args, timeout).await?;
        if ok {
            return Ok(());
        }
        // Git refuses to delete a ref the remote lacks before any lease is checked; when the
        // swap expected that ref to hold an object, its lease did not hold.
        let deleted_missing = swaps.iter().any(|swap| {
            swap.new.is_none()
                && swap.expected.is_some()
                && stderr.contains(&format!(
                    "unable to delete '{}': remote ref does not exist",
                    swap.reference
                ))
        });
        if deleted_missing {
            return Err(PushFailure::Stale);
        }
        Err(classify_push_failure(ok, &stdout, &stderr))
    }

    /// Fetches every `refs/bongos/*` of `remote` into `refs/bongos-remote/*` of the repository
    /// at `directory`, pruning copies the remote no longer has, and returns (reference under
    /// `refs/bongos/`, object id) for every copy now held. Gives up as
    /// [`PushFailure::Unreachable`] when `timeout` resolves.
    pub async fn fetch_bongos_refs(
        &self,
        directory: &Path,
        remote: &str,
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<Vec<(String, String)>, PushFailure> {
        let args = ["fetch", "-q", "--no-tags", "--prune", "--", remote]
            .into_iter()
            .map(OsString::from)
            .chain([OsString::from("+refs/bongos/*:refs/bongos-remote/*")])
            .collect();
        self.run_remote(directory, args, timeout).await?;
        self.mirrored_bongos_refs(directory)
            .await
            .map_err(|error| PushFailure::Other(error.to_string()))
    }

    /// The copies of the remote's `refs/bongos/*` that the last [`Git::fetch_bongos_refs`] left
    /// in `refs/bongos-remote/*` of the repository at `directory`, as (reference under
    /// `refs/bongos/`, object id). Reads only the local repository.
    pub async fn mirrored_bongos_refs(
        &self,
        directory: &Path,
    ) -> Result<Vec<(String, String)>, GitError> {
        let listed = self
            .run(
                directory,
                &[
                    "for-each-ref",
                    "--format=%(objectname) %(refname)",
                    "refs/bongos-remote/",
                ],
            )
            .await?;
        Ok(parse_ref_lines(&listed, "refs/bongos-remote/"))
    }

    /// Lists the refs of `remote` matching `patterns` (such as `refs/bongos/*`) as (reference,
    /// object id); empty when none match. Gives up as [`PushFailure::Unreachable`] when
    /// `timeout` resolves.
    pub async fn list_remote_refs(
        &self,
        directory: &Path,
        remote: &str,
        patterns: &[&str],
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<Vec<(String, String)>, PushFailure> {
        let mut args = vec![OsString::from("ls-remote"), OsString::from("--")];
        args.push(OsString::from(remote));
        args.extend(patterns.iter().map(OsString::from));
        let stdout = self.run_remote(directory, args, timeout).await?;
        Ok(parse_ref_lines(&stdout, ""))
    }

    /// A dry run of a forced push of `HEAD` to `reference` (under `refs/bongos/`) on `remote`;
    /// the remote is not changed. It catches what shows when connecting: an unreachable
    /// remote and an authentication or access refusal. Hooks and the remote's file system do
    /// not run in a dry run, so their denials surface only on a real push. Gives up as
    /// [`PushFailure::Unreachable`] when `timeout` resolves.
    pub async fn probe_write(
        &self,
        directory: &Path,
        remote: &str,
        reference: &str,
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<(), PushFailure> {
        validate_swap_reference(reference)?;
        let args = [
            "push",
            "--dry-run",
            "--porcelain",
            "--",
            remote,
            &format!("+HEAD:{reference}"),
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        self.run_remote(directory, args, timeout).await.map(|_| ())
    }

    /// Fetches `refspecs` from `remote` (a validated remote name or URL) into the repository at
    /// `directory`, and gives up when `timeout` resolves. Options end before the remote, tags
    /// are not fetched, and the `ext` transport is refused.
    pub async fn fetch_refspecs(
        &self,
        directory: &Path,
        remote: &str,
        refspecs: &[String],
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<(), GitError> {
        let mut args = vec![
            OsString::from("-c"),
            OsString::from("protocol.ext.allow=never"),
            OsString::from("fetch"),
            OsString::from("-q"),
            OsString::from("--no-tags"),
            OsString::from("--"),
            OsString::from(remote),
        ];
        args.extend(refspecs.iter().map(OsString::from));
        self.run_bounded(directory, args, timeout).await?;
        Ok(())
    }

    /// Moves the branch `branch` of `remote` (a validated remote name or URL) to `new` through a
    /// lease: only while it still is `expected` (`None`: while the remote has no such branch).
    /// A lease that no longer holds is [`PushFailure::Stale`]; gives up as
    /// [`PushFailure::Unreachable`] when `timeout` resolves. `new` must be a full object id that
    /// exists in the repository at `directory`.
    pub async fn push_branch_cas(
        &self,
        directory: &Path,
        remote: &str,
        branch: &str,
        new: &str,
        expected: Option<&str>,
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<(), PushFailure> {
        let reference = format!("refs/heads/{branch}");
        if !is_valid_branch_name(branch) {
            return Err(PushFailure::Other(format!("not a branch name: {branch:?}")));
        }
        for oid in std::iter::once(new).chain(expected) {
            if !is_full_object_id(oid) {
                return Err(PushFailure::Other(format!(
                    "not a full object id for {reference}: {oid:?}"
                )));
            }
        }
        let args = vec![
            OsString::from("push"),
            OsString::from("--porcelain"),
            OsString::from(format!(
                "--force-with-lease={reference}:{}",
                expected.unwrap_or("")
            )),
            OsString::from("--"),
            OsString::from(remote),
            OsString::from(format!("{new}:{reference}")),
        ];
        self.run_remote(directory, args, timeout).await.map(|_| ())
    }

    /// Clones `remote` (a validated remote name or URL) into `destination`, which must not
    /// exist, checking out `branch`; gives up when `timeout` resolves. Options end before the
    /// remote, and the `ext` transport is refused.
    pub async fn clone_repo(
        &self,
        remote: &str,
        destination: &Path,
        branch: &str,
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<(), GitError> {
        let parent = destination.parent().unwrap_or(destination);
        let args = vec![
            OsString::from("-c"),
            OsString::from("protocol.ext.allow=never"),
            OsString::from("clone"),
            OsString::from("-q"),
            OsString::from("--no-tags"),
            OsString::from("--branch"),
            OsString::from(branch),
            OsString::from("--"),
            OsString::from(remote),
            destination.as_os_str().to_os_string(),
        ];
        self.run_bounded(parent, args, timeout).await?;
        Ok(())
    }
}

/// Refuses to run git in `directory` when the repository git would find there has its git
/// directory, or the common directory its `commondir` names, inside a job root of `job_roots`:
/// a sandboxed job may have written its configuration and hooks. Everything else runs as before.
fn refuse_job_written_repository(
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
/// set; see [`REDIRECTING_VARIABLES`]): the nearest ancestor holding a `.git` directory, the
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
pub(crate) fn rebase_stable_digest(diff: &[u8]) -> String {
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

/// One compare-and-swap of a remote ref, for [`Git::push_cas`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefSwap {
    /// The full ref name on the remote, such as `refs/bongos/state`.
    pub reference: String,
    /// The object id the ref takes; `None` deletes the ref.
    pub new: Option<String>,
    /// The object id the ref must hold now; `None` means the ref must be absent.
    pub expected: Option<String>,
}

/// Why a remote operation failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PushFailure {
    /// A lease no longer holds: the remote ref is not what the caller expected.
    #[error("the remote changed since it was last read")]
    Stale,
    /// The remote could not be reached.
    #[error("the remote could not be reached")]
    Unreachable,
    /// The remote refused the credentials or the permission.
    #[error("the remote denied access")]
    Denied,
    /// Anything else, with git's text.
    #[error("{0}")]
    Other(String),
}

/// Refuses a remote reference outside `refs/bongos/` or one git could read as an option, a
/// refspec or a range.
fn validate_swap_reference(reference: &str) -> Result<(), PushFailure> {
    let valid = reference.starts_with("refs/bongos/")
        && reference.len() > "refs/bongos/".len()
        && !reference.contains(':')
        && !reference.contains("..")
        && !reference.chars().any(char::is_whitespace);
    if valid {
        Ok(())
    } else {
        Err(PushFailure::Other(format!(
            "not a reference under refs/bongos/: {reference:?}"
        )))
    }
}

/// Whether `branch` is a branch name `git check-ref-format --branch` would accept, judged here
/// without running git, and one git could never read as an option, a refspec, a range, a
/// revision expression or a full reference: not empty, no leading `-` or `.`, no `:`, `..`,
/// `//`, `@{`, white space or control byte, none of `~ ^ ? * [ \`, no component that starts with
/// `.` or ends in `.lock`, no trailing `/` or `.`, and neither `HEAD`, `@` nor a name under
/// `refs/`.
pub fn is_valid_branch_name(branch: &str) -> bool {
    const FORBIDDEN: &[char] = &['~', '^', '?', '*', '[', '\\', ':'];
    !branch.is_empty()
        && branch != "HEAD"
        && branch != "@"
        && !branch.starts_with('-')
        && !branch.starts_with('/')
        && !branch.starts_with("refs/")
        && !branch.ends_with('/')
        && !branch.ends_with('.')
        && !branch.contains("..")
        && !branch.contains("//")
        && !branch.contains("@{")
        && !branch
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
        && !branch.contains(FORBIDDEN)
        && branch
            .split('/')
            .all(|component| !component.starts_with('.') && !component.ends_with(".lock"))
}

/// Whether `oid` is a full lowercase object id (SHA-1 or SHA-256), which git never resolves
/// as a name.
fn is_full_object_id(oid: &str) -> bool {
    (oid.len() == 40 || oid.len() == 64)
        && oid
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Splits `<oid><white space><reference>` lines into (reference without `strip`, oid).
fn parse_ref_lines(text: &str, strip: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let (oid, reference) = line.split_once(['\t', ' '])?;
            let reference = reference.trim();
            Some((
                reference
                    .strip_prefix(strip)
                    .unwrap_or(reference)
                    .to_string(),
                oid.to_string(),
            ))
        })
        .collect()
}

/// Classifies a failed git network command from its exit state, standard output (the
/// `--porcelain` lines of a push) and standard error. A lease failure is told by the
/// rejected status text of a porcelain line, or by git's report that it could not lock a ref
/// (`cannot lock ref`, `packed-refs`): another writer moved the ref under the lease, or held
/// its lock (or the packed refs' lock) at that moment, so the write was lost to it and a fresh
/// read and a retry settle it; never by loose words elsewhere. A lock the file system refuses
/// (permission denied) is a denial, which a retry would not clear.
pub fn classify_push_failure(exit_ok: bool, stdout: &str, stderr: &str) -> PushFailure {
    let stale = stdout.lines().chain(stderr.lines()).any(|line| {
        let rejected = line.contains("[rejected]") || line.contains("[remote rejected]");
        let lease_rejection = rejected
            && (line.contains("(stale info)")
                || line.contains("(fetch first)")
                || line.contains("(already exists)"));
        let lower = line.to_lowercase();
        // A lock another writer holds (its lock file exists) or a ref that moved under us is a
        // lost swap; a name clash or an unresolvable reference is permanent.
        let lock_lost = (lower.contains("cannot lock ref") || lower.contains("packed-refs"))
            && (lower.contains("file exists")
                || (lower.contains("is at ") && lower.contains("but expected")))
            && !lower.contains("permission denied");
        lease_rejection || lock_lost
    });
    if stale {
        return PushFailure::Stale;
    }
    let text = format!("{stderr}\n{stdout}").to_lowercase();
    let any = |needles: &[&str]| needles.iter().any(|needle| text.contains(needle));
    if any(&[
        "authentication failed",
        "permission denied",
        "access denied",
        "not authorized",
        "unauthorized",
        "requested url returned error: 403",
        "requested url returned error: 401",
        "protected branch hook declined",
        "insufficient permission",
        "could not read username",
        "could not read password",
        "terminal prompts disabled",
    ]) {
        return PushFailure::Denied;
    }
    if any(&[
        "does not appear to be a git repository",
        "could not resolve host",
        "connection refused",
        "connection timed out",
        "operation timed out",
        "connection reset",
        "network is unreachable",
        "no route to host",
        "could not read from remote repository",
        "ssh: connect to host",
        "unable to access",
        "repository not found",
    ]) {
        return PushFailure::Unreachable;
    }
    let shown = stderr.trim();
    let shown = if shown.is_empty() {
        stdout.trim()
    } else {
        shown
    };
    let _ = exit_ok;
    PushFailure::Other(shown.to_string())
}
