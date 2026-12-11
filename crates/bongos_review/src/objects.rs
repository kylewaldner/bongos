//! The git object store of a review: where a pull request's commits and blobs are read from.
//!
//! The store is the project's own clone of the repository when there is one, or else a blobless
//! bare mirror at `<mirror_dir>/<owner>/<repo>.git`, cloned once on first use. A pull request is
//! fetched only into hidden refs, `refs/bongos/review/<number>/{head,base,trunk,prev-head}`, with
//! `--refmap=` and `--no-write-fetch-head`, so no branch, index, working tree, configured
//! refspec or `FETCH_HEAD` of the user's clone is touched.
//!
//! Every ref name is checked as a [`RefName`] and every object id as hex before a process is
//! started; arguments are passed one by one (no shell) after a `--`. Work on one store is
//! serialized by a lock per store path. A `*.lock` file left by a killed git is reported with its
//! path and never deleted.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use bongos_review_model::{DiffListError, PrFile, PrKey, RefName, RefNameError, parse_diff_list};
use futures::io::BufReader;
use futures::{AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use util::command::{Child, Stdio, new_command};

/// Where pull requests are fetched from unless a test says otherwise.
pub const GITHUB_BASE: &str = "https://github.com";

/// The most bytes of a header line `git cat-file --batch` may send.
const HEADER_MAX: usize = 4096;

/// Why the object store could not do what it was asked.
#[derive(Debug, thiserror::Error)]
pub enum ObjectsError {
    #[error("the ref name `{name}` is not valid: {reason}")]
    InvalidRef { name: String, reason: RefNameError },
    #[error("`{0}` is not a valid object id")]
    InvalidOid(String),
    #[error("`{0}` is not a valid owner or repository name")]
    InvalidRepo(String),
    #[error("the mirror path would leave the mirror directory")]
    MirrorEscapes,
    #[error("could not run git ({program}): {kind}")]
    Spawn {
        program: String,
        kind: std::io::ErrorKind,
    },
    #[error("could not talk to git: {0}")]
    Io(String),
    #[error("could not clone {remote}: {message}")]
    Clone { remote: String, message: String },
    #[error("could not fetch from {remote}: {message}")]
    Fetch { remote: String, message: String },
    #[error("git is blocked by a lock file left behind: {}", path.display())]
    LockFile { path: PathBuf },
    #[error("the head of the pull request moved: expected {expected}, found {actual}")]
    HeadMoved { expected: String, actual: String },
    #[error("`git {command}` failed: {message}")]
    Git { command: String, message: String },
    #[error("the pull request and its base have no common ancestor")]
    NoMergeBase,
    #[error("the diff of the pull request could not be read: {0}")]
    Diff(#[from] DiffListError),
    #[error("a blob read was interrupted and the reader cannot be used again")]
    ReaderBroken,
}

/// The store a pull request is read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Store {
    path: PathBuf,
    mirror: bool,
}

impl Store {
    /// The directory git runs in: a work tree or a bare repository.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether this is a mirror made by review mode (rather than the user's clone).
    pub fn is_mirror(&self) -> bool {
        self.mirror
    }
}

/// The hidden refs kept for a pull request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewRef {
    Head,
    Base,
    Trunk,
    PrevHead,
}

/// The full name of one hidden ref of pull request `number`.
pub fn review_ref(number: u64, kind: ReviewRef) -> String {
    let leaf = match kind {
        ReviewRef::Head => "head",
        ReviewRef::Base => "base",
        ReviewRef::Trunk => "trunk",
        ReviewRef::PrevHead => "prev-head",
    };
    format!("refs/bongos/review/{number}/{leaf}")
}

/// What to fetch for a pull request.
#[derive(Clone, Copy, Debug)]
pub struct FetchRequest<'a> {
    /// The pull request's own base branch.
    pub base: &'a str,
    /// The default branch, for a stacked pull request (the diff against trunk); `None` otherwise.
    pub trunk: Option<&'a str>,
    /// The `headRefOid` GitHub reported; the fetched head must be this commit.
    pub expected_head: &'a str,
}

/// The commits the hidden refs point at after a fetch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fetched {
    pub head: String,
    pub base: String,
    pub trunk: Option<String>,
}

/// What the list of changed files is taken against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffBase {
    /// The pull request's own base branch: a stacked pull request shows only its own files.
    Own,
    /// The default branch: a stacked pull request shows its parents' files too.
    Trunk,
}

/// One lock per store path.
#[derive(Default)]
struct Locks(Mutex<HashMap<PathBuf, Arc<smol::lock::Mutex<()>>>>);

impl Locks {
    fn get(&self, path: &Path) -> Arc<smol::lock::Mutex<()>> {
        let mut locks = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        locks.entry(path.to_path_buf()).or_default().clone()
    }
}

#[derive(Default)]
struct Shared {
    locks: Locks,
    clones: AtomicUsize,
    blob_reads: AtomicUsize,
}

/// Runs git on the stores of review mode.
#[derive(Clone)]
pub struct ObjectStore {
    git: PathBuf,
    mirror_dir: PathBuf,
    clone_base: String,
    env: Vec<(OsString, OsString)>,
    shared: Arc<Shared>,
    #[cfg(test)]
    before_fetch: Option<Arc<dyn Fn(usize) + Send + Sync>>,
}

/// The default mirror directory, `<data dir>/review/mirrors`.
pub fn default_mirror_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("review").join("mirrors")
}

/// The folder of the git mirrors: `setting` (`review.mirror_dir`, with a leading `~` expanded to
/// `home`) when set, else the default under `data_dir`.
pub fn mirror_dir_for(setting: Option<&str>, home: &Path, data_dir: &Path) -> PathBuf {
    let Some(setting) = setting.map(str::trim).filter(|dir| !dir.is_empty()) else {
        return default_mirror_dir(data_dir);
    };
    if setting == "~" {
        return home.to_path_buf();
    }
    match setting.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(setting),
    }
}

struct GitOutput {
    stdout: Vec<u8>,
    stderr: String,
    success: bool,
    code: Option<i32>,
}

impl ObjectStore {
    /// A store that runs `git` (a program name or path) and keeps mirrors under `mirror_dir`.
    pub fn new(git: impl Into<PathBuf>, mirror_dir: impl Into<PathBuf>) -> Self {
        Self {
            git: git.into(),
            mirror_dir: mirror_dir.into(),
            clone_base: GITHUB_BASE.to_string(),
            env: Vec::new(),
            shared: Arc::default(),
            #[cfg(test)]
            before_fetch: None,
        }
    }

    /// Replaces `https://github.com`: remotes are `<base>/<owner>/<repo>.git`.
    pub fn with_clone_base(mut self, base: impl Into<String>) -> Self {
        self.clone_base = base.into().trim_end_matches('/').to_string();
        self
    }

    /// Sets an environment variable of every git process.
    pub fn with_env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// How many blobs readers of this store have been asked for.
    pub fn blob_read_count(&self) -> usize {
        self.shared.blob_reads.load(Ordering::SeqCst)
    }

    /// How many mirrors this store has cloned.
    pub fn clone_count(&self) -> usize {
        self.shared.clones.load(Ordering::SeqCst)
    }

    fn remote_url(&self, pr: &PrKey) -> Result<String, ObjectsError> {
        check_repo_part(pr.owner())?;
        check_repo_part(pr.repo())?;
        Ok(format!(
            "{}/{}/{}.git",
            self.clone_base,
            pr.owner(),
            pr.repo()
        ))
    }

    fn mirror_path(&self, pr: &PrKey) -> Result<PathBuf, ObjectsError> {
        check_repo_part(pr.owner())?;
        check_repo_part(pr.repo())?;
        let path = self
            .mirror_dir
            .join(pr.owner())
            .join(format!("{}.git", pr.repo()));
        let relative = path
            .strip_prefix(&self.mirror_dir)
            .map_err(|_| ObjectsError::MirrorEscapes)?;
        if relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        {
            return Err(ObjectsError::MirrorEscapes);
        }
        Ok(path)
    }

    /// The store of `pr`: `repository`, the project's code repository whose remote names the
    /// pull request's repository, or else the mirror, which is cloned if this is its first use.
    /// A second caller that arrives while the clone runs waits for it and uses it.
    pub async fn resolve_store(
        &self,
        pr: &PrKey,
        repository: Option<PathBuf>,
    ) -> Result<Store, ObjectsError> {
        if let Some(path) = repository {
            // One lock key per directory, however the path is spelled.
            let path = smol::fs::canonicalize(&path).await.unwrap_or(path);
            return Ok(Store {
                path,
                mirror: false,
            });
        }
        let path = self.mirror_path(pr)?;
        let url = self.remote_url(pr)?;
        let lock = self.shared.locks.get(&path);
        let _guard = lock.lock().await;
        if smol::fs::metadata(path.join("HEAD")).await.is_err() {
            self.clone_mirror(&url, &path).await?;
        }
        Ok(Store { path, mirror: true })
    }

    /// The store of `pr` if it exists already: `repository`, or else the mirror when it has been
    /// cloned. Never clones.
    pub async fn existing_store(
        &self,
        pr: &PrKey,
        repository: Option<PathBuf>,
    ) -> Result<Option<Store>, ObjectsError> {
        if repository.is_some() {
            return self.resolve_store(pr, repository).await.map(Some);
        }
        let path = self.mirror_path(pr)?;
        if smol::fs::metadata(path.join("HEAD")).await.is_err() {
            return Ok(None);
        }
        Ok(Some(Store { path, mirror: true }))
    }

    async fn clone_mirror(&self, url: &str, path: &Path) -> Result<(), ObjectsError> {
        let parent = path.parent().ok_or(ObjectsError::MirrorEscapes)?;
        smol::fs::create_dir_all(parent)
            .await
            .map_err(|error| ObjectsError::Io(error.to_string()))?;
        let partial = parent.join(format!(
            ".{}.partial",
            path.file_name().unwrap_or_default().to_string_lossy()
        ));
        // A leftover of an earlier clone that was killed; it is ours and never complete.
        smol::fs::remove_dir_all(&partial).await.ok();
        let output = self
            .run(
                None,
                [
                    OsStr::new("clone"),
                    OsStr::new("--bare"),
                    OsStr::new("--filter=blob:none"),
                    OsStr::new("--"),
                    OsStr::new(url),
                    partial.as_os_str(),
                ],
                None,
            )
            .await?;
        if !output.success {
            smol::fs::remove_dir_all(&partial).await.ok();
            return Err(match lock_path(&output.stderr) {
                Some(path) => ObjectsError::LockFile { path },
                None => ObjectsError::Clone {
                    remote: url.to_string(),
                    message: first_line(&output.stderr),
                },
            });
        }
        smol::fs::rename(&partial, path)
            .await
            .map_err(|error| ObjectsError::Io(error.to_string()))?;
        self.shared.clones.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// Fetches the head of `pr`, its base and (for a stacked pull request) trunk into the hidden
    /// refs. The fetched head must be `request.expected_head`; if it is not, the fetch is
    /// repeated once, and then [`ObjectsError::HeadMoved`] is returned. The head is fetched into
    /// `head-incoming` and moved to `head` only once it is verified; the previous head is then
    /// kept as `prev-head` (if it differs) so a force-push does not lose its blobs. A failed or
    /// unverified fetch changes neither `head` nor `prev-head`.
    pub async fn fetch_pr(
        &self,
        store: &Store,
        pr: &PrKey,
        request: FetchRequest<'_>,
    ) -> Result<Fetched, ObjectsError> {
        let base = check_ref(request.base)?;
        let trunk = request.trunk.map(check_ref).transpose()?;
        let expected = check_oid(request.expected_head)?;
        let url = self.remote_url(pr)?;
        let number = pr.number();
        let head_ref = review_ref(number, ReviewRef::Head);
        let base_ref = review_ref(number, ReviewRef::Base);
        let trunk_ref = review_ref(number, ReviewRef::Trunk);

        let incoming_ref = format!("refs/bongos/review/{number}/head-incoming");
        let mut refspecs = vec![
            format!("+refs/pull/{number}/head:{incoming_ref}"),
            format!("+refs/heads/{}:{base_ref}", base.as_str()),
        ];
        if let Some(trunk) = &trunk {
            refspecs.push(format!("+refs/heads/{}:{trunk_ref}", trunk.as_str()));
        }

        let lock = self.shared.locks.get(&store.path);
        let _guard = lock.lock().await;

        let previous = self.resolve_ref(store, &head_ref).await?;

        let mut actual = String::new();
        for attempt in 0..2usize {
            #[cfg(test)]
            if let Some(hook) = &self.before_fetch {
                hook(attempt);
            }
            let _ = attempt;
            if let Err(error) = self.fetch(store, &url, &refspecs).await {
                self.delete_ref_quietly(store, &incoming_ref).await;
                return Err(error);
            }
            actual = self
                .resolve_ref(store, &incoming_ref)
                .await?
                .unwrap_or_default();
            if actual == expected {
                // The head is verified: keep the old one as prev-head only now, and only if it
                // is a different commit.
                if let Some(previous) = previous.as_ref().filter(|previous| **previous != actual) {
                    let prev_ref = review_ref(number, ReviewRef::PrevHead);
                    self.git(store, ["update-ref", "--", &prev_ref, previous])
                        .await?;
                }
                self.git(store, ["update-ref", "--", &head_ref, &actual])
                    .await?;
                self.delete_ref_quietly(store, &incoming_ref).await;
                let base_oid = self
                    .resolve_ref(store, &base_ref)
                    .await?
                    .unwrap_or_default();
                let trunk_oid = match trunk {
                    Some(_) => self.resolve_ref(store, &trunk_ref).await?,
                    None => None,
                };
                return Ok(Fetched {
                    head: actual,
                    base: base_oid,
                    trunk: trunk_oid,
                });
            }
        }
        self.delete_ref_quietly(store, &incoming_ref).await;
        Err(ObjectsError::HeadMoved { expected, actual })
    }

    async fn delete_ref_quietly(&self, store: &Store, reference: &str) {
        self.git(store, ["update-ref", "-d", "--", reference])
            .await
            .ok();
    }

    async fn fetch(
        &self,
        store: &Store,
        url: &str,
        refspecs: &[String],
    ) -> Result<(), ObjectsError> {
        let mut args: Vec<&OsStr> = [
            "fetch",
            "--atomic",
            "--refmap=",
            "--no-write-fetch-head",
            "--no-tags",
        ]
        .iter()
        .map(OsStr::new)
        .collect();
        args.extend(["--no-prune", "--no-recurse-submodules"].map(OsStr::new));
        if store.mirror {
            args.push(OsStr::new("--filter=blob:none"));
        }
        args.push(OsStr::new("--"));
        args.push(OsStr::new(url));
        args.extend(refspecs.iter().map(OsStr::new));
        let output = self.run(Some(&store.path), args, None).await?;
        if output.success {
            return Ok(());
        }
        Err(match lock_path(&output.stderr) {
            Some(path) => ObjectsError::LockFile { path },
            None => ObjectsError::Fetch {
                remote: url.to_string(),
                message: first_line(&output.stderr),
            },
        })
    }

    /// The commit checked out in the working tree `dir` (`HEAD`), or `None` when `dir` is not a
    /// git working tree or has no commit.
    pub async fn worktree_head(&self, dir: &Path) -> Result<Option<String>, ObjectsError> {
        let output = self
            .run(
                Some(dir),
                ["rev-parse", "--verify", "--quiet", "HEAD"],
                None,
            )
            .await?;
        if !output.success {
            return Ok(None);
        }
        Ok(Some(
            String::from_utf8_lossy(&output.stdout).trim().to_string(),
        ))
    }

    /// The merge base of the pull request's base and head, the commit its left side is read at.
    pub async fn merge_base_oid(
        &self,
        store: &Store,
        pr: &PrKey,
    ) -> Result<Option<String>, ObjectsError> {
        let head_ref = review_ref(pr.number(), ReviewRef::Head);
        let base_ref = review_ref(pr.number(), ReviewRef::Base);
        let output = self
            .run(
                Some(&store.path),
                ["merge-base", &base_ref, &head_ref],
                None,
            )
            .await?;
        if !output.success {
            return Ok(None);
        }
        Ok(Some(check_oid(
            String::from_utf8_lossy(&output.stdout).trim(),
        )?))
    }

    /// The commit `reference` (a full ref name made here) points at, or `None` if it does not
    /// exist.
    async fn resolve_ref(
        &self,
        store: &Store,
        reference: &str,
    ) -> Result<Option<String>, ObjectsError> {
        let target = format!("{reference}^{{commit}}");
        let output = self
            .run(
                Some(&store.path),
                [
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "--end-of-options",
                    &target,
                ],
                None,
            )
            .await?;
        if output.success {
            return Ok(Some(
                String::from_utf8_lossy(&output.stdout).trim().to_string(),
            ));
        }
        if output.code == Some(1) && output.stderr.trim().is_empty() {
            return Ok(None);
        }
        Err(git_failure("rev-parse", &output))
    }

    /// The name of the repository's default branch: what `origin/HEAD` names in a clone, else what
    /// `HEAD` names (a mirror is cloned bare, so its `HEAD` is the default branch).
    pub async fn default_branch(&self, store: &Store) -> Result<String, ObjectsError> {
        let lock = self.shared.locks.get(&store.path);
        let _guard = lock.lock().await;
        for (reference, prefix) in [("refs/remotes/origin/HEAD", "origin/"), ("HEAD", "")] {
            let output = self
                .run(
                    Some(&store.path),
                    ["symbolic-ref", "--quiet", "--short", reference],
                    None,
                )
                .await?;
            if !output.success {
                continue;
            }
            let text = String::from_utf8_lossy(&output.stdout);
            let name = text.trim().strip_prefix(prefix).unwrap_or(text.trim());
            if !name.is_empty() {
                return Ok(check_ref(name)?.as_str().to_string());
            }
        }
        Err(ObjectsError::Git {
            command: "symbolic-ref".to_string(),
            message: "the default branch is not known".to_string(),
        })
    }

    /// Runs git in the store and returns standard output; a failure is an error.
    async fn git<I, S>(&self, store: &Store, args: I) -> Result<Vec<u8>, ObjectsError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let args: Vec<OsString> = args
            .into_iter()
            .map(|arg| arg.as_ref().to_owned())
            .collect();
        let name = args
            .first()
            .map(|arg| arg.to_string_lossy().into_owned())
            .unwrap_or_default();
        let output = self.run(Some(&store.path), &args, None).await?;
        if output.success {
            Ok(output.stdout)
        } else {
            Err(git_failure(&name, &output))
        }
    }

    /// Deletes `refs/bongos/review/<n>/prev-head`, once the new head's blobs are no longer needed
    /// from it.
    pub async fn delete_prev_head(&self, store: &Store, pr: &PrKey) -> Result<(), ObjectsError> {
        let lock = self.shared.locks.get(&store.path);
        let _guard = lock.lock().await;
        let reference = review_ref(pr.number(), ReviewRef::PrevHead);
        self.git(store, ["update-ref", "-d", "--", &reference])
            .await?;
        Ok(())
    }

    /// Deletes every `refs/bongos/review/<n>/*` ref of the pull request.
    pub async fn delete_review_refs(&self, store: &Store, pr: &PrKey) -> Result<(), ObjectsError> {
        let lock = self.shared.locks.get(&store.path);
        let _guard = lock.lock().await;
        let prefix = format!("refs/bongos/review/{}/", pr.number());
        let listed = self
            .git(store, ["for-each-ref", "--format=%(refname)", &prefix])
            .await?;
        for line in String::from_utf8_lossy(&listed).lines() {
            if line.starts_with(&prefix) {
                self.git(store, ["update-ref", "-d", "--", line]).await?;
            }
        }
        Ok(())
    }

    /// The files `pr` changes, against its own base or against trunk. The base's merge base with
    /// the head is the left side, so changes that landed on the base afterwards are not shown.
    pub async fn pr_files(
        &self,
        store: &Store,
        pr: &PrKey,
        base: DiffBase,
    ) -> Result<Vec<PrFile>, ObjectsError> {
        let head_ref = review_ref(pr.number(), ReviewRef::Head);
        let base_ref = review_ref(
            pr.number(),
            match base {
                DiffBase::Own => ReviewRef::Base,
                DiffBase::Trunk => ReviewRef::Trunk,
            },
        );
        let lock = self.shared.locks.get(&store.path);
        let _guard = lock.lock().await;
        let output = self
            .run(
                Some(&store.path),
                ["merge-base", &base_ref, &head_ref],
                None,
            )
            .await?;
        if !output.success {
            if output.code == Some(1) && output.stderr.trim().is_empty() {
                return Err(ObjectsError::NoMergeBase);
            }
            return Err(git_failure("merge-base", &output));
        }
        let merge_base = check_oid(String::from_utf8_lossy(&output.stdout).trim())?;
        let listing = self
            .git(
                store,
                [
                    "-c",
                    "diff.external=",
                    "diff",
                    "-z",
                    "--raw",
                    "--numstat",
                    "--no-abbrev",
                    "--ignore-submodules=none",
                    "-M",
                    "-l5000",
                    "--no-ext-diff",
                    "--no-textconv",
                    "-O/dev/null",
                    "--no-color",
                    &merge_base,
                    &head_ref,
                    "--",
                ],
            )
            .await?;
        Ok(parse_diff_list(&listing)?)
    }

    /// The paths that differ between the commits `old` and `new`, sorted. Renames are not
    /// followed, so a renamed file gives both its paths and no blob has to be read.
    pub async fn changed_paths(
        &self,
        store: &Store,
        old: &str,
        new: &str,
    ) -> Result<Vec<String>, ObjectsError> {
        let old = check_oid(old)?;
        let new = check_oid(new)?;
        let lock = self.shared.locks.get(&store.path);
        let _guard = lock.lock().await;
        let listing = self
            .git(
                store,
                [
                    "-c",
                    "diff.external=",
                    "diff",
                    "-z",
                    "--name-only",
                    "--no-renames",
                    "--ignore-submodules=none",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-color",
                    &old,
                    &new,
                    "--",
                ],
            )
            .await?;
        let mut paths: Vec<String> = listing
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
            .map(|path| String::from_utf8_lossy(path).into_owned())
            .collect();
        paths.sort();
        paths.dedup();
        Ok(paths)
    }

    /// The paths among `paths` (as they are at the head of `pr`) that carry the
    /// `linguist-generated` attribute.
    pub async fn generated_paths(
        &self,
        store: &Store,
        pr: &PrKey,
        paths: &[String],
    ) -> Result<HashSet<String>, ObjectsError> {
        if paths.is_empty() {
            return Ok(HashSet::new());
        }
        let source = format!("--source={}", review_ref(pr.number(), ReviewRef::Head));
        let mut input = Vec::new();
        for path in paths {
            input.extend_from_slice(path.as_bytes());
            input.push(0);
        }
        let output = self
            .run(
                Some(&store.path),
                [
                    OsStr::new("check-attr"),
                    OsStr::new(&source),
                    OsStr::new("--stdin"),
                    OsStr::new("-z"),
                    OsStr::new("linguist-generated"),
                ],
                Some(input),
            )
            .await?;
        if !output.success {
            return Err(git_failure("check-attr", &output));
        }
        let mut generated = HashSet::new();
        let fields: Vec<&[u8]> = output.stdout.split(|byte| *byte == 0).collect();
        for record in fields.chunks_exact(3) {
            if let [path, _attribute, value] = record
                && matches!(*value, b"set" | b"true")
            {
                generated.insert(String::from_utf8_lossy(path).into_owned());
            }
        }
        Ok(generated)
    }

    /// Starts a `git cat-file --batch` process in the store, to read blobs by object id.
    pub fn blob_reader(&self, store: &Store) -> Result<BlobReader, ObjectsError> {
        let mut command = self.command(Some(&store.path));
        command
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|error| self.spawn_error(error))?;
        let stdin = child.stdin.take().ok_or(ObjectsError::ReaderBroken)?;
        let stdout = child.stdout.take().ok_or(ObjectsError::ReaderBroken)?;
        Ok(BlobReader {
            _child: child,
            stdin: Box::new(stdin),
            stdout: BufReader::new(Box::new(stdout)),
            broken: false,
            shared: self.shared.clone(),
        })
    }

    fn spawn_error(&self, error: std::io::Error) -> ObjectsError {
        ObjectsError::Spawn {
            program: self.git.display().to_string(),
            kind: error.kind(),
        }
    }

    fn command(&self, dir: Option<&Path>) -> util::command::Command {
        let mut command = new_command(&self.git);
        for key in inherited_git_vars(std::env::vars_os().map(|(key, _)| key)) {
            command.env_remove(key);
        }
        command.env("GIT_TERMINAL_PROMPT", "0");
        command.env("GIT_ASKPASS", "true");
        command.env("SSH_ASKPASS", "true");
        command.env("SSH_ASKPASS_REQUIRE", "force");
        for (key, value) in &self.env {
            command.env(key, value);
        }
        command.args(["-c", "gc.auto=0", "-c", "credential.interactive=never"]);
        if let Some(dir) = dir {
            command.arg("-C").arg(dir);
        }
        command
    }

    async fn run<I, S>(
        &self,
        dir: Option<&Path>,
        args: I,
        input: Option<Vec<u8>>,
    ) -> Result<GitOutput, ObjectsError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = self.command(dir);
        command
            .args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|error| self.spawn_error(error))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let write = async move {
            if let (Some(mut pipe), Some(input)) = (stdin, input) {
                // A git that exits early closes the pipe; its status says what went wrong.
                pipe.write_all(&input).await.ok();
                pipe.close().await.ok();
            }
        };
        let ((), stdout, stderr) = futures::join!(write, read_all(stdout), read_all(stderr));
        let status = child
            .status()
            .await
            .map_err(|error| ObjectsError::Io(error.to_string()))?;
        Ok(GitOutput {
            stdout: stdout.map_err(|error| ObjectsError::Io(error.to_string()))?,
            stderr: String::from_utf8_lossy(
                &stderr.map_err(|error| ObjectsError::Io(error.to_string()))?,
            )
            .into_owned(),
            success: status.success(),
            code: status.code(),
        })
    }
}

/// The names among `names` of inherited environment variables that would point git at another
/// repository or change its configuration, and so must not reach a git process.
pub(crate) fn inherited_git_vars(names: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    const FIXED: [&str; 16] = [
        "GIT_NO_LAZY_FETCH",
        "GIT_REPLACE_REF_BASE",
        "GIT_NO_REPLACE_OBJECTS",
        "GIT_GRAFT_FILE",
        "GIT_SHALLOW_FILE",
        "GIT_QUARANTINE_PATH",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_COMMON_DIR",
        "GIT_PREFIX",
    ];
    names
        .into_iter()
        .filter(|name| {
            let name = name.to_string_lossy();
            FIXED.contains(&name.as_ref())
                || name.starts_with("GIT_CONFIG_KEY_")
                || name.starts_with("GIT_CONFIG_VALUE_")
        })
        .collect()
}

async fn read_all(pipe: Option<impl AsyncRead + Unpin>) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut bytes).await?;
    }
    Ok(bytes)
}

fn first_line(stderr: &str) -> String {
    let line = stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("git gave no reason");
    line.to_string()
}

fn git_failure(command: &str, output: &GitOutput) -> ObjectsError {
    match lock_path(&output.stderr) {
        Some(path) => ObjectsError::LockFile { path },
        None => ObjectsError::Git {
            command: command.to_string(),
            message: first_line(&output.stderr),
        },
    }
}

/// The path of a lock file git could not create because it already exists, from git's message
/// ("Unable to create '<path>': File exists.").
fn lock_path(stderr: &str) -> Option<PathBuf> {
    let (_, rest) = stderr.split_once("Unable to create '")?;
    let (path, _) = rest.split_once("': File exists")?;
    Some(PathBuf::from(path))
}

fn check_ref(name: &str) -> Result<RefName, ObjectsError> {
    RefName::new(name).map_err(|reason| ObjectsError::InvalidRef {
        name: name.chars().take(80).collect(),
        reason,
    })
}

/// A full object id: 40 (SHA-1) or 64 (SHA-256) hex digits, returned in lower case.
fn check_oid(text: &str) -> Result<String, ObjectsError> {
    if matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(text.to_ascii_lowercase())
    } else {
        Err(ObjectsError::InvalidOid(text.chars().take(80).collect()))
    }
}

/// An owner or repository name as a single safe path and URL component.
fn check_repo_part(part: &str) -> Result<(), ObjectsError> {
    let valid = !part.is_empty()
        && !part.starts_with('-')
        && !part.starts_with('.')
        && !part.contains("..")
        && part
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if valid {
        Ok(())
    } else {
        Err(ObjectsError::InvalidRepo(part.chars().take(80).collect()))
    }
}

/// What reading one object gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Blob {
    /// The object is not in the store, and git could not fetch it.
    Missing,
    /// The object is larger than the limit given; it was skipped, not loaded.
    TooLarge {
        size: u64,
    },
    Data(Vec<u8>),
}

/// A `git cat-file --batch` process. Reads are one at a time; a read that is dropped before it
/// finishes breaks the reader. A blob missing from a blobless mirror is fetched by git itself.
pub struct BlobReader {
    _child: Child,
    stdin: Box<dyn AsyncWrite + Unpin + Send>,
    stdout: BufReader<Box<dyn AsyncRead + Unpin + Send>>,
    broken: bool,
    shared: Arc<Shared>,
}

impl BlobReader {
    /// Reads the object `oid`, giving up on its contents (but not on the stream) when it is
    /// larger than `max_bytes`.
    pub async fn read(&mut self, oid: &str, max_bytes: u64) -> Result<Blob, ObjectsError> {
        let oid = check_oid(oid)?;
        self.shared.blob_reads.fetch_add(1, Ordering::SeqCst);
        if self.broken {
            return Err(ObjectsError::ReaderBroken);
        }
        self.broken = true;
        let blob = self.read_inner(&oid, max_bytes).await?;
        self.broken = false;
        Ok(blob)
    }

    async fn read_inner(&mut self, oid: &str, max_bytes: u64) -> Result<Blob, ObjectsError> {
        let io = |error: std::io::Error| ObjectsError::Io(error.to_string());
        self.stdin.write_all(oid.as_bytes()).await.map_err(io)?;
        self.stdin.write_all(b"\n").await.map_err(io)?;
        self.stdin.flush().await.map_err(io)?;

        let mut header = String::new();
        let read = (&mut self.stdout)
            .take(HEADER_MAX as u64)
            .read_line(&mut header)
            .await
            .map_err(io)?;
        if read == 0 {
            return Err(ObjectsError::Io("git cat-file ended unexpectedly".into()));
        }
        let mut words = header.split_whitespace();
        let (_, Some(kind)) = (words.next(), words.next()) else {
            return Err(ObjectsError::Io("unexpected cat-file header".into()));
        };
        if kind == "missing" {
            return Ok(Blob::Missing);
        }
        let is_blob = kind == "blob";
        let size: u64 = words
            .next()
            .and_then(|size| size.parse().ok())
            .ok_or_else(|| ObjectsError::Io("unexpected cat-file header".into()))?;
        // The content is followed by one newline.
        if size > max_bytes || !is_blob {
            let skipped = futures::io::copy(
                (&mut self.stdout).take(size.saturating_add(1)),
                &mut futures::io::sink(),
            )
            .await
            .map_err(io)?;
            if skipped != size.saturating_add(1) {
                return Err(ObjectsError::Io("git cat-file ended unexpectedly".into()));
            }
            return Ok(if is_blob {
                Blob::TooLarge { size }
            } else {
                Blob::Missing
            });
        }
        let mut data = Vec::new();
        (&mut self.stdout)
            .take(size.saturating_add(1))
            .read_to_end(&mut data)
            .await
            .map_err(io)?;
        if data.len() as u64 != size.saturating_add(1) {
            return Err(ObjectsError::Io("git cat-file ended unexpectedly".into()));
        }
        data.pop();
        Ok(Blob::Data(data))
    }
}

#[cfg(test)]
impl ObjectStore {
    /// Calls `hook` with the attempt number (0 or 1) before every fetch of a pull request.
    pub(crate) fn with_before_fetch(
        mut self,
        hook: impl Fn(usize) + Send + Sync + 'static,
    ) -> Self {
        self.before_fetch = Some(Arc::new(hook));
        self
    }
}
