//! The review store: what review mode knows about each pull request a review task looks at.
//!
//! [`ReviewStore`] keeps one [`PrSession`] per task and pull request. A session serves the last
//! good copy of the pull request ([`PrData`]) and refreshes it. A refresh fetches, in this order,
//! the pull request with its checks, its review threads and its stack from GitHub, then its commits
//! into the hidden refs and its file list from git. Only a refresh in which every fetch succeeded
//! changes the copy, so a failure keeps the last good one and names the fetch that failed. Refreshes
//! are single-flight: a refresh asked for while one runs joins it. A refetch after a write never
//! joins a refresh that started before the write ended; it runs after it, and its result is the one
//! kept.
//!
//! Each good copy is written to `<cache dir>/<task id>/<owner>-<repo>-<number>/`, one file per part,
//! each written atomically. `fetched_at` is removed before the parts are written and written last,
//! so a set without it is an interrupted write and is not loaded; the next refresh fetches it again.
//!
//! When the head of a pull request moved since the copy, the session emits
//! [`PrSessionEvent::HeadMoved`] with both commits and the files that changed between them. When a
//! review task is done or cancelled, its sessions end and the hidden refs of their pull requests
//! are deleted.
//!
//! Each time the copy changes, the store writes the review's snapshots for chat sessions
//! (`pr.md` and `threads.md`, see [`crate::snapshots`]) into the task's directory, when it follows
//! a work store that knows the task. A failed write is logged and leaves the previous snapshots.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use bongos_review_model::snapshot::{artifact_dir, render_pr, render_threads};
use bongos_review_model::{
    Clock, GhError, GitHub, PrFile, PrKey, PullRequest, RefName, StackEntry, SystemClock, Thread,
};
use bongos_work::{WorkStore, WorkStoreEvent, WriteError};
use bongos_work_model::Status;
use futures::FutureExt as _;
use futures::future::Shared;
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, EventEmitter, Global, Subscription, Task,
    WeakEntity,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use settings::Settings as _;

use crate::gh::{gh_client, track};
use crate::objects::{DiffBase, FetchRequest, ObjectStore, mirror_dir_for};
use crate::snapshots::{
    ALREADY_DESCRIBED, SNAPSHOT_AUTHOR, SnapshotWriter, atomic_writer, describe_snapshots,
    needs_descriptions, write_snapshot_files,
};

/// What a refresh says about a pull request that was never fetched while GitHub is unreachable.
pub const NOTHING_FETCHED_YET: &str = "nothing fetched yet";

const PR_FILE: &str = "pr.json";
const THREADS_FILE: &str = "threads.json";
const STACK_FILE: &str = "stack.json";
const FILES_FILE: &str = "files.json";
const FETCHED_AT_FILE: &str = "fetched_at";

/// The fetch cache directory, `<data dir>/review/cache`.
pub fn default_cache_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("review").join("cache")
}

/// One good copy of a pull request: everything one refresh fetched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrData {
    pub pr: PullRequest,
    pub threads: Vec<Thread>,
    pub stack: Vec<StackEntry>,
    /// The changed files, against the pull request's own base.
    pub files: Vec<PrFile>,
    pub fetched_at: SystemTime,
}

/// One fetch of a refresh.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fetch {
    PullRequest,
    Threads,
    Stack,
    Commits,
    Files,
}

impl std::fmt::Display for Fetch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Fetch::PullRequest => "the pull request",
            Fetch::Threads => "the review threads",
            Fetch::Stack => "the stack",
            Fetch::Commits => "the commits",
            Fetch::Files => "the changed files",
        })
    }
}

/// Why a refresh did not give a new copy.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RefreshError {
    #[error("could not fetch {fetch}: {message}")]
    Fetch { fetch: Fetch, message: String },
    #[error("the review of this pull request has ended")]
    Ended,
}

/// What the last refresh that gave no new copy says, until a refresh succeeds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefreshProblem {
    /// GitHub could not be reached.
    Offline,
    /// A fetch failed.
    Failed(RefreshError),
}

/// What a refresh gave.
#[derive(Clone, Debug)]
pub enum Refreshed {
    /// Every fetch succeeded.
    Fresh(Arc<PrData>),
    /// GitHub could not be reached; the last good copy, if there is one.
    Offline { cached: Option<Arc<PrData>> },
    /// A fetch failed; the last good copy, if there is one.
    Failed {
        cached: Option<Arc<PrData>>,
        error: RefreshError,
    },
}

impl Refreshed {
    /// The copy to show: the new one, or else the last good one.
    pub fn data(&self) -> Option<&Arc<PrData>> {
        match self {
            Refreshed::Fresh(data) => Some(data),
            Refreshed::Offline { cached } | Refreshed::Failed { cached, .. } => cached.as_ref(),
        }
    }

    /// When the copy shown was fetched, for a refresh that did not give a new one.
    pub fn as_of(&self) -> Option<SystemTime> {
        match self {
            Refreshed::Fresh(_) => None,
            Refreshed::Offline { cached } | Refreshed::Failed { cached, .. } => {
                cached.as_ref().map(|data| data.fetched_at)
            }
        }
    }

    /// What went wrong, for a refresh that did not give a new copy.
    pub fn message(&self) -> Option<String> {
        match self {
            Refreshed::Fresh(_) => None,
            Refreshed::Offline { cached: None } => {
                Some(format!("GitHub is unreachable; {NOTHING_FETCHED_YET}"))
            }
            Refreshed::Offline { cached: Some(_) } => {
                Some("GitHub is unreachable; showing the cached copy".to_string())
            }
            Refreshed::Failed { error, .. } => Some(error.to_string()),
        }
    }
}

/// The head of a pull request moved between two copies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadMoved {
    pub old: String,
    pub new: String,
    /// The files that differ between the old and the new head, sorted.
    pub changed_files: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrSessionEvent {
    /// The copy changed: a refresh succeeded or the cache was loaded.
    Updated,
    HeadMoved(HeadMoved),
    /// A refresh read GitHub and its copy was kept; sent after [`PrSessionEvent::Updated`]. A
    /// copy from the cache, a test or a write's in-place update does not send it.
    Fetched,
    /// A refresh did not give a new copy; [`PrSession::problem`] says why.
    RefreshFailed,
}

/// A refresh that callers can await together.
pub type RefreshTask = Shared<Task<Refreshed>>;

#[derive(Clone)]
struct Run {
    number: u64,
    task: RefreshTask,
}

/// What a refresh needs, taken when it starts fetching.
struct RunInputs {
    key: PrKey,
    repository: Option<PathBuf>,
    objects: ObjectStore,
    client: Arc<dyn GitHub>,
    clock: Arc<dyn Clock>,
    cache_dir: PathBuf,
    previous: Option<Arc<PrData>>,
    diff_base: DiffBase,
}

struct Fetched {
    data: PrData,
    head_moved: Option<HeadMoved>,
}

enum Failure {
    Offline,
    Error(RefreshError),
}

/// One pull request of one review task.
pub struct PrSession {
    task_id: String,
    key: PrKey,
    repository: Option<PathBuf>,
    objects: ObjectStore,
    clock: Arc<dyn Clock>,
    cache_dir: PathBuf,
    data: Option<Arc<PrData>>,
    cache_loaded: Shared<Task<()>>,
    /// The refresh fetching now.
    running: Option<Run>,
    /// A refetch after a write, waiting for `running` to end before it fetches.
    queued: Option<Run>,
    next_run: u64,
    /// The number of the run the copy comes from; a run with a lower number never replaces it.
    applied_run: u64,
    ended: bool,
    /// What the last refresh that gave no new copy says; cleared by a refresh that succeeds.
    problem: Option<RefreshProblem>,
    /// What the file list is taken against.
    diff_base: DiffBase,
}

impl EventEmitter<PrSessionEvent> for PrSession {}

impl PrSession {
    fn new(
        task_id: String,
        key: PrKey,
        repository: Option<PathBuf>,
        objects: ObjectStore,
        clock: Arc<dyn Clock>,
        cache_dir: PathBuf,
        cx: &mut Context<Self>,
    ) -> Self {
        let cache_loaded = cx
            .spawn({
                let cache_dir = cache_dir.clone();
                async move |this, cx| {
                    let cached = cx
                        .background_executor()
                        .spawn(async move { read_cache(&cache_dir) })
                        .await;
                    if let Some(cached) = cached {
                        this.update(cx, |this, cx| this.apply_cache(cached, cx))
                            .ok();
                    }
                }
            })
            .shared();
        Self {
            task_id,
            key,
            repository,
            objects,
            clock,
            cache_dir,
            data: None,
            cache_loaded,
            running: None,
            queued: None,
            next_run: 0,
            applied_run: 0,
            ended: false,
            problem: None,
            diff_base: DiffBase::Own,
        }
    }

    pub fn task_id(&self) -> &str {
        &self.task_id
    }

    pub fn key(&self) -> &PrKey {
        &self.key
    }

    /// The object store the session reads commits and blobs with.
    pub fn objects(&self) -> &ObjectStore {
        &self.objects
    }

    /// Replaces the copy, for tests of the views.
    #[cfg(test)]
    pub(crate) fn set_data_for_test(&mut self, data: PrData, cx: &mut Context<Self>) {
        self.data = Some(Arc::new(data));
        cx.emit(PrSessionEvent::Updated);
        cx.notify();
    }

    /// The project's clone of the pull request's repository, or `None` for the mirror.
    pub fn repository(&self) -> Option<&PathBuf> {
        self.repository.as_ref()
    }

    /// The last good copy, from a refresh or the cache.
    pub fn data(&self) -> Option<Arc<PrData>> {
        self.data.clone()
    }

    /// Completes once the cache was read (whether or not there was one).
    pub fn cache_loaded(&self) -> Shared<Task<()>> {
        self.cache_loaded.clone()
    }

    pub fn is_refreshing(&self) -> bool {
        self.running.is_some() || self.queued.is_some()
    }

    fn apply_cache(&mut self, cached: PrData, cx: &mut Context<Self>) {
        if self.applied_run == 0 && self.data.is_none() {
            self.data = Some(Arc::new(cached));
            cx.emit(PrSessionEvent::Updated);
            cx.notify();
        }
    }

    /// Replaces the copy, as a refresh would.
    #[cfg(test)]
    pub(crate) fn set_data(&mut self, data: PrData, cx: &mut Context<Self>) {
        self.data = Some(Arc::new(data));
        cx.emit(PrSessionEvent::Updated);
        cx.notify();
    }

    /// Replaces the copy and sends the events of a refresh that read GitHub.
    #[cfg(test)]
    pub(crate) fn set_fetched_for_test(&mut self, data: PrData, cx: &mut Context<Self>) {
        self.data = Some(Arc::new(data));
        cx.emit(PrSessionEvent::Updated);
        cx.emit(PrSessionEvent::Fetched);
        cx.notify();
    }

    /// Replaces the copy and sends the events of a refresh that found the head moved.
    #[cfg(test)]
    pub(crate) fn set_head_moved_for_test(
        &mut self,
        data: PrData,
        moved: HeadMoved,
        cx: &mut Context<Self>,
    ) {
        self.data = Some(Arc::new(data));
        cx.emit(PrSessionEvent::HeadMoved(moved));
        cx.emit(PrSessionEvent::Updated);
        cx.emit(PrSessionEvent::Fetched);
        cx.notify();
    }

    /// Records a refresh that gave no new copy, for tests of the views.
    #[cfg(test)]
    pub(crate) fn set_problem_for_test(&mut self, problem: RefreshProblem, cx: &mut Context<Self>) {
        self.problem = Some(problem);
        cx.emit(PrSessionEvent::RefreshFailed);
        cx.notify();
    }

    /// Puts `thread` in place of the thread with its id in the copy, as a write changed it.
    /// Gives whether the copy had that thread; the next refresh replaces the copy anyway.
    pub fn replace_thread(&mut self, thread: Thread, cx: &mut Context<Self>) -> bool {
        let Some(data) = &self.data else {
            return false;
        };
        let Some(index) = data.threads.iter().position(|old| old.id == thread.id) else {
            return false;
        };
        let mut data = PrData::clone(data);
        data.threads[index] = thread;
        self.data = Some(Arc::new(data));
        cx.emit(PrSessionEvent::Updated);
        cx.notify();
        true
    }

    /// Adds `thread`, as a write started it, to the copy. Gives whether it was added: not when
    /// there is no copy or it already has a thread with that id. The next refresh replaces the
    /// copy anyway.
    pub fn add_thread(&mut self, thread: Thread, cx: &mut Context<Self>) -> bool {
        let Some(data) = &self.data else {
            return false;
        };
        if data.threads.iter().any(|old| old.id == thread.id) {
            return false;
        }
        let mut data = PrData::clone(data);
        data.threads.push(thread);
        self.data = Some(Arc::new(data));
        cx.emit(PrSessionEvent::Updated);
        cx.notify();
        true
    }

    /// What the last refresh that gave no new copy says, until a refresh succeeds.
    pub fn problem(&self) -> Option<&RefreshProblem> {
        self.problem.as_ref()
    }

    /// What the file list is taken against.
    pub fn diff_base(&self) -> DiffBase {
        self.diff_base
    }

    /// Takes the file list against `base` and fetches it again. Does nothing (and gives `None`)
    /// when the list is against `base` already.
    pub fn set_diff_base(&mut self, base: DiffBase, cx: &mut Context<Self>) -> Option<RefreshTask> {
        if self.diff_base == base {
            return None;
        }
        self.diff_base = base;
        // A refresh that is fetching may list the files against the old base, so this one runs
        // after it.
        Some(self.refetch_after_write(cx))
    }

    /// Refreshes the copy when it is older than `max_age` by the session's clock, or when there
    /// is none; joins the refresh that is already running. Gives `None` when the copy is fresh
    /// enough and nothing runs.
    pub fn refresh_if_older_than(
        &mut self,
        max_age: Duration,
        cx: &mut Context<Self>,
    ) -> Option<RefreshTask> {
        if let Some(run) = self.running.as_ref().or(self.queued.as_ref()) {
            return Some(run.task.clone());
        }
        let age = self.data.as_ref().map(|data| {
            self.clock
                .now()
                .duration_since(data.fetched_at)
                .unwrap_or_default()
        });
        match age {
            Some(age) if age <= max_age => None,
            _ => Some(self.start_run(cx)),
        }
    }

    /// Refreshes the copy, or joins the refresh that is already running.
    pub fn refresh(&mut self, cx: &mut Context<Self>) -> RefreshTask {
        if let Some(run) = self.running.as_ref().or(self.queued.as_ref()) {
            return run.task.clone();
        }
        self.start_run(cx)
    }

    /// Refreshes after a write ended. A refresh that is already fetching may have read GitHub
    /// before the write, so this one runs after it, and its copy is the one kept.
    pub fn refetch_after_write(&mut self, cx: &mut Context<Self>) -> RefreshTask {
        if let Some(queued) = &self.queued {
            return queued.task.clone();
        }
        self.start_run(cx)
    }

    fn start_run(&mut self, cx: &mut Context<Self>) -> RefreshTask {
        if self.ended {
            return Task::ready(Refreshed::Failed {
                cached: self.data.clone(),
                error: RefreshError::Ended,
            })
            .shared();
        }
        self.next_run += 1;
        let number = self.next_run;
        let previous = self.running.as_ref().map(|run| run.task.clone());
        let cache_loaded = self.cache_loaded.clone();
        let task = cx
            .spawn(async move |this, cx| {
                cache_loaded.await;
                if let Some(previous) = previous {
                    previous.await;
                }
                let ended = |cached| Refreshed::Failed {
                    cached,
                    error: RefreshError::Ended,
                };
                let Ok(Some(inputs)) = this.update(cx, |this, cx| this.begin_run(number, cx))
                else {
                    return ended(
                        this.read_with(cx, |this, _| this.data.clone())
                            .ok()
                            .flatten(),
                    );
                };
                let result = fetch_all(&inputs, cx).await;
                let still_open = this.read_with(cx, |this, _| !this.ended).unwrap_or(false);
                if let (Ok(fetched), true) = (&result, still_open) {
                    let cache_dir = inputs.cache_dir.clone();
                    let data = fetched.data.clone();
                    let written = cx
                        .background_executor()
                        .spawn(async move { write_cache(&cache_dir, &data) })
                        .await;
                    if let Err(error) = written {
                        log::warn!(
                            "could not write the review cache of {}: {error}",
                            inputs.key
                        );
                    }
                }
                this.update(cx, |this, cx| this.finish_run(number, result, cx))
                    .unwrap_or_else(|_| ended(None))
            })
            .shared();
        let run = Run {
            number,
            task: task.clone(),
        };
        if self.running.is_some() {
            self.queued = Some(run);
        } else {
            self.running = Some(run);
        }
        task
    }

    fn begin_run(&mut self, number: u64, cx: &mut Context<Self>) -> Option<RunInputs> {
        if self.queued.as_ref().is_some_and(|run| run.number == number) {
            self.running = self.queued.take();
        }
        if self.ended {
            self.running = None;
            return None;
        }
        Some(RunInputs {
            key: self.key.clone(),
            repository: self.repository.clone(),
            objects: self.objects.clone(),
            client: gh_client(cx),
            clock: self.clock.clone(),
            cache_dir: self.cache_dir.clone(),
            previous: self.data.clone(),
            diff_base: self.diff_base,
        })
    }

    fn finish_run(
        &mut self,
        number: u64,
        result: Result<Fetched, Failure>,
        cx: &mut Context<Self>,
    ) -> Refreshed {
        if self
            .running
            .as_ref()
            .is_some_and(|run| run.number == number)
        {
            self.running = None;
        }
        match result {
            Ok(fetched) => {
                let data = Arc::new(fetched.data);
                self.problem = None;
                if number > self.applied_run && !self.ended {
                    self.applied_run = number;
                    self.data = Some(data.clone());
                    if let Some(moved) = fetched.head_moved {
                        cx.emit(PrSessionEvent::HeadMoved(moved));
                    }
                    cx.emit(PrSessionEvent::Updated);
                    cx.emit(PrSessionEvent::Fetched);
                    cx.notify();
                }
                Refreshed::Fresh(data)
            }
            Err(Failure::Offline) => {
                self.problem = Some(RefreshProblem::Offline);
                cx.emit(PrSessionEvent::RefreshFailed);
                cx.notify();
                Refreshed::Offline {
                    cached: self.data.clone(),
                }
            }
            Err(Failure::Error(error)) => {
                self.problem = Some(RefreshProblem::Failed(error.clone()));
                cx.emit(PrSessionEvent::RefreshFailed);
                cx.notify();
                Refreshed::Failed {
                    cached: self.data.clone(),
                    error,
                }
            }
        }
    }

    fn end(&mut self) {
        self.ended = true;
    }
}

/// Runs one call on GitHub, keeping the CLI status up to date.
async fn github<T: Send + 'static>(
    fetch: Fetch,
    call: futures::future::BoxFuture<'static, Result<T, GhError>>,
    cx: &mut AsyncApp,
) -> Result<T, Failure> {
    let task = cx.update(|cx| track(call, cx));
    task.await.map_err(|error| match error {
        GhError::Offline => Failure::Offline,
        error => Failure::Error(RefreshError::Fetch {
            fetch,
            message: error.to_string(),
        }),
    })
}

fn failed(fetch: Fetch, error: impl std::fmt::Display) -> Failure {
    Failure::Error(RefreshError::Fetch {
        fetch,
        message: error.to_string(),
    })
}

async fn fetch_all(inputs: &RunInputs, cx: &mut AsyncApp) -> Result<Fetched, Failure> {
    let key = inputs.key.clone();
    let pr = github(Fetch::PullRequest, inputs.client.fetch_pr(key.clone()), cx).await?;
    let threads = github(Fetch::Threads, inputs.client.fetch_threads(key.clone()), cx).await?;
    let stack = github(
        Fetch::Stack,
        inputs
            .client
            .fetch_stack(key.clone(), pr.base_ref.clone(), pr.head_ref.clone()),
        cx,
    )
    .await?;

    let objects = inputs.objects.clone();
    let repository = inputs.repository.clone();
    let previous = inputs.previous.clone();
    let base = pr.base_ref.clone();
    let head = pr.head_oid.clone();
    let diff_base = inputs.diff_base;
    let (files, head_moved) = cx
        .background_executor()
        .spawn(async move {
            fetch_git(
                &objects, &key, repository, &base, &head, previous, diff_base,
            )
            .await
        })
        .await?;
    Ok(Fetched {
        data: PrData {
            pr,
            threads,
            stack,
            files,
            fetched_at: inputs.clock.now(),
        },
        head_moved,
    })
}

/// Fetches the commits of the pull request into the hidden refs and lists its files against the
/// base GitHub reports now, so a retargeted pull request is diffed against its new base.
async fn fetch_git(
    objects: &ObjectStore,
    key: &PrKey,
    repository: Option<PathBuf>,
    base: &RefName,
    head: &str,
    previous: Option<Arc<PrData>>,
    diff_base: DiffBase,
) -> Result<(Vec<PrFile>, Option<HeadMoved>), Failure> {
    let store = objects
        .resolve_store(key, repository)
        .await
        .map_err(|error| failed(Fetch::Commits, error))?;
    // The trunk is only fetched while the diff is against it.
    let trunk = match diff_base {
        DiffBase::Own => None,
        DiffBase::Trunk => Some(
            objects
                .default_branch(&store)
                .await
                .map_err(|error| failed(Fetch::Commits, error))?,
        ),
    };
    let fetched = objects
        .fetch_pr(
            &store,
            key,
            FetchRequest {
                base: base.as_str(),
                trunk: trunk.as_deref(),
                expected_head: head,
            },
        )
        .await
        .map_err(|error| failed(Fetch::Commits, error))?;
    let files = objects
        .pr_files(&store, key, diff_base)
        .await
        .map_err(|error| failed(Fetch::Files, error))?;
    let head_moved = match previous {
        Some(previous) if previous.pr.head_oid != fetched.head => {
            let old = previous.pr.head_oid.clone();
            // The old head is kept as `prev-head`, so it is there even after a force-push; when
            // it is gone all the same, the files whose blobs changed between the lists stand in.
            let changed_files = match objects.changed_paths(&store, &old, &fetched.head).await {
                Ok(paths) => paths,
                Err(error) => {
                    log::info!("comparing the old head of {key} by its file lists: {error}");
                    changed_between_lists(&previous.files, &files)
                }
            };
            Some(HeadMoved {
                old,
                new: fetched.head.clone(),
                changed_files,
            })
        }
        _ => None,
    };
    Ok((files, head_moved))
}

/// The paths whose blob pair differs between two file lists, sorted.
fn changed_between_lists(old: &[PrFile], new: &[PrFile]) -> Vec<String> {
    let pairs = |files: &[PrFile]| -> BTreeMap<String, (String, String)> {
        files
            .iter()
            .map(|file| {
                (
                    file.path.clone(),
                    (file.old_oid.clone(), file.new_oid.clone()),
                )
            })
            .collect()
    };
    let old = pairs(old);
    let new = pairs(new);
    let paths: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    paths
        .into_iter()
        .filter(|path| old.get(*path) != new.get(*path))
        .cloned()
        .collect()
}

/// The cache directory of one pull request of one task.
fn session_cache_dir(cache_root: &Path, task_id: &str, key: &PrKey) -> PathBuf {
    cache_root
        .join(task_id)
        .join(key.owner())
        .join(key.repo())
        .join(key.number().to_string())
}

fn read_json<T: DeserializeOwned>(dir: &Path, name: &str) -> Option<T> {
    let bytes = std::fs::read(dir.join(name)).ok()?;
    match serde_json::from_slice(&bytes) {
        Ok(value) => Some(value),
        Err(error) => {
            log::warn!(
                "ignoring the review cache file {}: {error}",
                dir.join(name).display()
            );
            None
        }
    }
}

/// The cached copy in `dir`, or `None` when there is none or its set of files is incomplete.
fn read_cache(dir: &Path) -> Option<PrData> {
    let millis: u64 = std::fs::read_to_string(dir.join(FETCHED_AT_FILE))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let fetched_at = SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(millis))?;
    Some(PrData {
        pr: read_json(dir, PR_FILE)?,
        threads: read_json(dir, THREADS_FILE)?,
        stack: read_json(dir, STACK_FILE)?,
        files: read_json(dir, FILES_FILE)?,
        fetched_at,
    })
}

fn write_cache(dir: &Path, data: &PrData) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    match std::fs::remove_file(dir.join(FETCHED_AT_FILE)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    write_json(dir, PR_FILE, &data.pr)?;
    write_json(dir, THREADS_FILE, &data.threads)?;
    write_json(dir, STACK_FILE, &data.stack)?;
    write_json(dir, FILES_FILE, &data.files)?;
    let millis = data
        .fetched_at
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|since| since.as_millis())
        .unwrap_or_default();
    write_atomic(dir, FETCHED_AT_FILE, format!("{millis}\n").as_bytes())
}

fn write_json<T: Serialize>(dir: &Path, name: &str, value: &T) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    write_atomic(dir, name, &bytes)
}

/// Writes `name` in `dir` through a temporary file and a rename, so a reader sees the old file or
/// the new one, never a part.
fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let unique = NEXT.fetch_add(1, Ordering::Relaxed);
    let temporary = dir.join(format!(".{name}.{}.{unique}.tmp", std::process::id()));
    let mut file = std::fs::File::create(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temporary, dir.join(name))
}

/// A task id that names exactly one directory under the cache directory.
pub(crate) fn check_task_id(task_id: &str) -> Result<(), StoreError> {
    let mut components = Path::new(task_id).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) if !task_id.contains(['/', '\\']) => Ok(()),
        _ => Err(StoreError::InvalidTaskId(
            task_id.chars().take(80).collect(),
        )),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    #[error("`{0}` is not a valid task id")]
    InvalidTaskId(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewStoreEvent {
    /// The sessions of a task that was done or cancelled ended and the hidden refs of their pull
    /// requests were deleted; `errors` says what could not be deleted.
    TaskEnded {
        task_id: String,
        errors: Vec<String>,
    },
    /// The snapshots of a pull request of a task were written (with their descriptions when they
    /// had none), or `error` says what failed.
    SnapshotsWritten {
        task_id: String,
        key: PrKey,
        error: Option<String>,
    },
}

/// The sessions of every review task.
pub struct ReviewStore {
    objects: ObjectStore,
    cache_root: PathBuf,
    clock: Arc<dyn Clock>,
    sessions: BTreeMap<(String, PrKey), Entity<PrSession>>,
    session_subscriptions: BTreeMap<(String, PrKey), Subscription>,
    /// The last snapshot write of each session; the next one waits for it.
    snapshot_writes: BTreeMap<(String, PrKey), Shared<Task<()>>>,
    snapshot_writer: SnapshotWriter,
    work: Option<WeakEntity<WorkStore>>,
    _work_subscription: Option<Subscription>,
}

impl EventEmitter<ReviewStoreEvent> for ReviewStore {}

pub(crate) struct GlobalReviewStore(pub(crate) Entity<ReviewStore>);

impl Global for GlobalReviewStore {}

impl ReviewStore {
    /// A store that fetches with `objects` and keeps its cache under `cache_root`.
    pub fn new(objects: ObjectStore, cache_root: PathBuf, clock: Arc<dyn Clock>) -> Self {
        Self {
            objects,
            cache_root,
            clock,
            sessions: BTreeMap::new(),
            session_subscriptions: BTreeMap::new(),
            snapshot_writes: BTreeMap::new(),
            snapshot_writer: atomic_writer(),
            work: None,
            _work_subscription: None,
        }
    }

    /// The app's store, made on first use under the data directory, following the global work
    /// store's tasks when there is one.
    pub fn global(cx: &mut App) -> Entity<Self> {
        if let Some(store) = cx.try_global::<GlobalReviewStore>() {
            return store.0.clone();
        }
        let data_dir = paths::data_dir();
        let mirror_dir = mirror_dir_for(
            crate::settings::ReviewSettings::get_global(cx)
                .mirror_dir
                .as_deref(),
            paths::home_dir(),
            data_dir,
        );
        let store = cx.new(|cx| {
            let mut store = Self::new(
                ObjectStore::new("git", mirror_dir),
                default_cache_dir(data_dir),
                Arc::new(SystemClock),
            );
            if let Some(work) = WorkStore::global(cx) {
                store.observe_work_store(&work, cx);
            }
            store
        });
        cx.set_global(GlobalReviewStore(store.clone()));
        store
    }

    /// Makes `store` the app's store.
    pub fn set_global(store: Entity<Self>, cx: &mut App) {
        cx.set_global(GlobalReviewStore(store));
    }

    /// The session of `key` for the task `task_id`, made on first use. `repository` is the
    /// project's clone of the pull request's repository, or `None` for the mirror.
    pub fn session(
        &mut self,
        task_id: &str,
        key: PrKey,
        repository: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Result<Entity<PrSession>, StoreError> {
        check_task_id(task_id)?;
        let entry = (task_id.to_string(), key.clone());
        if let Some(session) = self.sessions.get(&entry) {
            return Ok(session.clone());
        }
        let cache_dir = session_cache_dir(&self.cache_root, task_id, &key);
        let objects = self.objects.clone();
        let clock = self.clock.clone();
        let session = cx.new(|cx| {
            PrSession::new(
                task_id.to_string(),
                key,
                repository,
                objects,
                clock,
                cache_dir,
                cx,
            )
        });
        let subscription = cx.subscribe(&session, |this, session, event, cx| {
            if *event == PrSessionEvent::Updated {
                this.write_snapshots(&session, cx);
            }
        });
        self.session_subscriptions
            .insert(entry.clone(), subscription);
        self.sessions.insert(entry, session.clone());
        Ok(session)
    }

    /// The copy of the pull request `key` of the task `task_id`, when its session exists and has
    /// one. Makes no session.
    pub fn session_data(&self, task_id: &str, key: &PrKey, cx: &App) -> Option<Arc<PrData>> {
        self.sessions
            .get(&(task_id.to_string(), key.clone()))?
            .read(cx)
            .data()
    }

    /// Replaces how snapshot files are written, so a test can make a write fail.
    #[cfg(test)]
    pub(crate) fn set_snapshot_writer(&mut self, writer: SnapshotWriter) {
        self.snapshot_writer = writer;
    }

    /// Writes the snapshots of `session`'s copy into its task's directory, after the previous
    /// write of the session ended, then gives them descriptions when they have none. Does nothing
    /// without a work store that knows the task.
    fn write_snapshots(&mut self, session: &Entity<PrSession>, cx: &mut Context<Self>) {
        let Some(work) = self.work.as_ref().and_then(WeakEntity::upgrade) else {
            return;
        };
        let session = session.read(cx);
        let (task_id, key) = (session.task_id.clone(), session.key.clone());
        let Some(data) = session.data() else {
            return;
        };
        let Some(tree) = work.read(cx).snapshot() else {
            return;
        };
        let Some(task) = tree.task_by_id(&task_id) else {
            log::info!("not writing the review snapshots of {key}: no task {task_id} is loaded");
            return;
        };
        let dir = task.dir.join(artifact_dir(&key));
        let describe = needs_descriptions(task.artifacts.as_ref(), &key);
        let pr_text = render_pr(&data.pr, &data.stack, &data.files);
        let threads_text = render_threads(&key, &data.threads);
        let writer = self.snapshot_writer.clone();
        let entry = (task_id.clone(), key.clone());
        let previous = self.snapshot_writes.get(&entry).cloned();
        let write = cx
            .spawn(async move |this, cx| {
                if let Some(previous) = previous {
                    previous.await;
                }
                let written = cx
                    .background_executor()
                    .spawn(
                        async move { write_snapshot_files(&writer, &dir, &pr_text, &threads_text) },
                    )
                    .await;
                let error = match written {
                    Err(error) => {
                        log::warn!("could not write the review snapshots of {key}: {error}");
                        Some(format!("could not write the snapshots: {error}"))
                    }
                    Ok(()) if describe => {
                        let (id, pr) = (task_id.clone(), key.clone());
                        let described = cx.update(|cx| {
                            work.update(cx, |work, cx| {
                                work.write(
                                    bongos_work_model::commands::Context::new(
                                        SNAPSHOT_AUTHOR,
                                        bongos_work_model::now(),
                                    ),
                                    move |tree, ctx| describe_snapshots(tree, ctx, &id, &pr),
                                    cx,
                                )
                            })
                        });
                        match described.await {
                            Ok(_) => None,
                            Err(WriteError::Refused(reason)) if reason == ALREADY_DESCRIBED => None,
                            Err(error) => {
                                log::warn!(
                                    "could not describe the review snapshots of {key}: {error}"
                                );
                                Some(format!("could not describe the snapshots: {error}"))
                            }
                        }
                    }
                    Ok(()) => None,
                };
                this.update(cx, |_, cx| {
                    cx.emit(ReviewStoreEvent::SnapshotsWritten {
                        task_id,
                        key,
                        error,
                    });
                })
                .ok();
            })
            .shared();
        self.snapshot_writes.insert(entry, write);
    }

    /// Ends the sessions of review tasks that `work` says are done or cancelled, and writes the
    /// snapshots of each session into its task's directory.
    pub fn observe_work_store(&mut self, work: &Entity<WorkStore>, cx: &mut Context<Self>) {
        self.work = Some(work.downgrade());
        self._work_subscription = Some(cx.subscribe(work, |this, work, event, cx| {
            if *event == WorkStoreEvent::Changed {
                this.work_changed(&work, cx);
            }
        }));
    }

    fn work_changed(&mut self, work: &Entity<WorkStore>, cx: &mut Context<Self>) {
        let Some(tree) = work.read(cx).snapshot() else {
            return;
        };
        let task_ids: BTreeSet<String> = self
            .sessions
            .keys()
            .map(|(task_id, _)| task_id.clone())
            .collect();
        for task_id in task_ids {
            let ended = tree
                .task_by_id(&task_id)
                .and_then(|task| task.file.as_ref())
                .is_some_and(|file| file.status != Status::Open);
            if ended {
                self.end_task(&task_id, cx).detach();
            }
        }
    }

    /// Whether a session of any task still reviews `key`. Matches on the key alone: two
    /// spellings of one repository path are one store, so a path comparison could miss a session.
    fn still_reviewed(&self, key: &PrKey) -> bool {
        self.sessions.keys().any(|(_, other)| other == key)
    }

    /// Ends the sessions of `task_id` and deletes every `refs/bongos/review/<n>/` ref of their
    /// pull requests that no other task still reviews, once their refreshes in flight ended.
    pub fn end_task(&mut self, task_id: &str, cx: &mut Context<Self>) -> Task<()> {
        let ending: Vec<((String, PrKey), Entity<PrSession>)> = self
            .sessions
            .iter()
            .filter(|((id, _), _)| id == task_id)
            .map(|(entry, session)| (entry.clone(), session.clone()))
            .collect();
        let mut cleanups = Vec::new();
        let mut in_flight = Vec::new();
        for (entry, session) in ending {
            self.sessions.remove(&entry);
            self.session_subscriptions.remove(&entry);
            self.snapshot_writes.remove(&entry);
            session.update(cx, |session, _| {
                session.end();
                in_flight.extend(
                    [&session.running, &session.queued]
                        .into_iter()
                        .flatten()
                        .map(|run| run.task.clone()),
                );
            });
            let repository = session.read(cx).repository.clone();
            let key = entry.1;
            if !self.still_reviewed(&key) {
                cleanups.push((key, repository));
            }
        }
        let objects = self.objects.clone();
        let task_id = task_id.to_string();
        cx.spawn(async move |this, cx| {
            // A fetch that already started would write the refs again after they were deleted.
            futures::future::join_all(in_flight).await;
            // A session for the same pull request may have started while the fetches ended.
            let Ok(cleanups) = this.update(cx, |this, _cx| {
                cleanups
                    .into_iter()
                    .filter(|(key, _)| !this.still_reviewed(key))
                    .collect::<Vec<_>>()
            }) else {
                return;
            };
            let errors = cx
                .background_executor()
                .spawn(async move {
                    let mut errors = Vec::new();
                    for (key, repository) in cleanups {
                        let deleted = match objects.existing_store(&key, repository).await {
                            Ok(Some(store)) => objects.delete_review_refs(&store, &key).await,
                            Ok(None) => Ok(()),
                            Err(error) => Err(error),
                        };
                        if let Err(error) = deleted {
                            log::warn!("could not delete the review refs of {key}: {error}");
                            errors.push(format!("{key}: {error}"));
                        }
                    }
                    errors
                })
                .await;
            this.update(cx, |_, cx| {
                cx.emit(ReviewStoreEvent::TaskEnded { task_id, errors });
            })
            .ok();
        })
    }
}
