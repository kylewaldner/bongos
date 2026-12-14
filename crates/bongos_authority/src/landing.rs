//! The landing of a change on the remote main of the `github` authority (`landing = "lock"`).
//!
//! [`LockLanding`] gives the project's landing what it needs from the remote
//! ([`RemoteLanding`]); the landing itself (rebase, checks, state, local main) is the project's:
//!
//! - the shared `landing` lock, taken through the connection like every remote write. While
//!   another engine holds it (expired or not: only a break removes another engine's lock) the
//!   landing waits, looking again at each [`LandingTimer::poll`], until [`LandingTimer::deadline`]
//!   of the queue limit, and then answers who holds it. One engine is one holder, so the landings
//!   of this process also wait for each other here;
//! - a fetch of the remote main (into [`LANDING_MAIN_REF`]) and of the shared state refs, whose
//!   task refs say which tasks are started on the remote ([`RemoteTasks`]);
//! - a push of the remote main under a lease on the commit fetched; a remote main that moved
//!   meanwhile is a lost lease (`StateError::Contention`), and the landing runs again from the
//!   fetch within the authority's retry policy. Before each push, still under the lock, the
//!   project's landing gate (if one is set, [`gate_landings`]) may refuse it: the handoff to the
//!   local authority makes its last check of the lanes there.
//!
//! [`AdoptOnRefresh`] adopts the remote main after each successful refresh of the cache, so what
//! other engines landed becomes this engine's main and verified commit, and hands each adoption
//! that decided to the [`FlipDetector`], which stops the connection on a forged flip.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bongos_project_repo::{
    Adoption, AfterRefresh, FetchedMain, LiveSource, MAIN_BRANCH, PushFailure, RefreshReport,
    RemoteLanding, RemoteLock, RemoteLockGuard, RemoteMain, RetryWaiter, SharedLocks as _,
    StateError, WeakProjectRepo,
};
use bongos_project_repo_model::authority::{EngineId, RecordKey, RetryPolicy};
use futures::FutureExt as _;
use futures::future::{BoxFuture, Either, Shared};
use gpui::{BackgroundExecutor, Task};

use crate::cache::ExecutorTimer;
use crate::connection::ConnectionControl;
use crate::flip::FlipDetector;
use crate::locks::RemoteLocks;
use crate::store::RemoteStore;

/// The name of the shared lock a landing holds.
pub const LANDING_LOCK: &str = "landing";
/// What the lock record says the lock is held for.
const LANDING_PURPOSE: &str = "landing a change on the remote main";
/// Where the remote main is fetched to in the project's repository.
pub const LANDING_MAIN_REF: &str = "refs/bongos-landing/main";
/// How often a landing looks at a lock another engine holds.
pub const LOCK_POLL: Duration = Duration::from_secs(2);

/// The waits of a landing for the shared lock. Injected so tests never sleep.
pub trait LandingTimer: Send + Sync + 'static {
    /// Resolves once a landing has waited `limit` for the lock.
    fn deadline(&self, limit: Duration) -> Task<()>;
    /// Resolves when a lock another engine holds is to be looked at again.
    fn poll(&self) -> Task<()>;
}

impl LandingTimer for ExecutorTimer {
    fn deadline(&self, limit: Duration) -> Task<()> {
        self.0.timer(limit)
    }

    fn poll(&self) -> Task<()> {
        self.0.timer(LOCK_POLL)
    }
}

/// A check a landing of a project makes under the shared `landing` lock, right before it pushes
/// the remote main to the commit it is given; an error refuses that push, and the landing fails
/// with it. See [`gate_landings`].
pub(crate) type LandingGate =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<(), StateError>> + Send + Sync>;

/// The gate of each project's landings by the project's repository, with the number of the
/// [`GateGuard`] that set it.
static GATES: parking_lot::Mutex<Option<HashMap<PathBuf, (u64, LandingGate)>>> =
    parking_lot::Mutex::new(None);
static NEXT_GATE: AtomicU64 = AtomicU64::new(0);

/// Makes every landing of the project whose repository is `repository` in this process pass
/// `gate` under the shared lock before each push, until the guard answered is dropped. A later
/// gate of the project replaces an earlier one.
pub(crate) fn gate_landings(repository: &Path, gate: LandingGate) -> GateGuard {
    let number = NEXT_GATE.fetch_add(1, Ordering::SeqCst);
    GATES
        .lock()
        .get_or_insert_with(HashMap::new)
        .insert(repository.to_path_buf(), (number, gate));
    GateGuard {
        repository: repository.to_path_buf(),
        number,
    }
}

fn gate_of(repository: &Path) -> Option<LandingGate> {
    GATES
        .lock()
        .as_ref()?
        .get(repository)
        .map(|(_, gate)| gate.clone())
}

/// Removes the gate it set when dropped (unless a later gate replaced it).
pub(crate) struct GateGuard {
    repository: PathBuf,
    number: u64,
}

impl Drop for GateGuard {
    fn drop(&mut self) {
        let mut gates = GATES.lock();
        if let Some(gates) = gates.as_mut()
            && gates
                .get(&self.repository)
                .is_some_and(|(number, _)| *number == self.number)
        {
            gates.remove(&self.repository);
        }
    }
}

/// What a [`LockLanding`] works with: the authority's store, locks and connection.
pub struct LandingConfig {
    pub store: RemoteStore,
    pub locks: RemoteLocks,
    pub connection: ConnectionControl,
    pub engine: EngineId,
    pub executor: BackgroundExecutor,
    pub timer: Arc<dyn LandingTimer>,
    pub retry_waiter: Arc<dyn RetryWaiter>,
    pub retry: RetryPolicy,
    /// How long one fetch or push may take.
    pub network_timeout: Duration,
}

/// The landing of the `github` authority under its shared lock. Cloning shares it.
#[derive(Clone)]
pub struct LockLanding {
    inner: Arc<Inner>,
}

struct Inner {
    config: LandingConfig,
    /// Held by the landing of this process that holds the shared lock: the remote lock is this
    /// engine's, so two landings of one engine would both hold it.
    here: Arc<futures::lock::Mutex<()>>,
    #[cfg(test)]
    hooks: parking_lot::Mutex<TestHooks>,
}

/// What a test does to the pushes of a landing.
#[cfg(test)]
#[derive(Default)]
struct TestHooks {
    /// Runs before each push.
    before_push: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The answers of the next pushes, made instead of pushing.
    failures: Vec<StateError>,
    /// The answers of the next pushes that reach the remote, made instead of their success.
    lost_answers: Vec<StateError>,
    /// The answers of the next releases of the lock, made instead of releasing.
    release_failures: Vec<StateError>,
    /// Told each time a release of the lock has ended, released or not.
    released: Option<futures::channel::mpsc::UnboundedSender<()>>,
}

impl LockLanding {
    pub fn new(config: LandingConfig) -> Self {
        LockLanding {
            inner: Arc::new(Inner {
                config,
                here: Arc::new(futures::lock::Mutex::new(())),
                #[cfg(test)]
                hooks: parking_lot::Mutex::new(TestHooks::default()),
            }),
        }
    }

    /// The executor the landing works on.
    pub(crate) fn executor(&self) -> &BackgroundExecutor {
        &self.inner.config.executor
    }

    /// Pushes `commit` as the branch `branch` of the remote, through the connection (so it is
    /// refused at once while the remote is unreachable and takes a slot of the write budget). The
    /// branch is moved only while it still is `expected`, what the caller last pushed it as
    /// (`None`: while the remote has no such branch), so a branch anyone else moved or made is a
    /// lost lease.
    pub(crate) async fn push_branch(
        &self,
        branch: &str,
        commit: &str,
        expected: Option<&str>,
    ) -> Result<(), StateError> {
        let inner = self.inner.clone();
        let connection = inner.config.connection.clone();
        let (branch, commit) = (branch.to_string(), commit.to_string());
        let expected = expected.map(str::to_string);
        connection
            .write(|| async move {
                inner
                    .git()
                    .push_branch_cas(
                        inner.directory(),
                        inner.remote(),
                        &branch,
                        &commit,
                        expected.as_deref(),
                        inner.timeout(),
                    )
                    .await
                    .map_err(remote_error)
            })
            .await
    }

    /// The commit the branch `branch` of the remote holds now (`None`: no such branch). A read:
    /// it takes no slot of the write budget.
    pub(crate) async fn branch_value(&self, branch: &str) -> Result<Option<String>, StateError> {
        let inner = &self.inner;
        let reference = format!("refs/heads/{branch}");
        let listed = inner
            .git()
            .list_remote_refs(
                inner.directory(),
                inner.remote(),
                &[reference.as_str()],
                inner.timeout(),
            )
            .await
            .map_err(remote_error)?;
        Ok(listed
            .into_iter()
            .find_map(|(name, commit)| (name == reference).then_some(commit)))
    }

    /// Runs `hook` before each push from now on.
    #[cfg(test)]
    pub(crate) fn before_push(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        self.inner.hooks.lock().before_push = Some(hook);
    }

    /// Answers `error` to the next push instead of pushing.
    #[cfg(test)]
    pub(crate) fn fail_next_push(&self, error: StateError) {
        self.inner.hooks.lock().failures.push(error);
    }

    /// Answers `error` to the next push that reaches the remote, as when its answer is lost.
    #[cfg(test)]
    pub(crate) fn lose_next_push_answer(&self, error: StateError) {
        self.inner.hooks.lock().lost_answers.push(error);
    }

    /// Answers `error` to the next release of the lock instead of releasing it.
    #[cfg(test)]
    pub(crate) fn fail_next_release(&self, error: StateError) {
        self.inner.hooks.lock().release_failures.push(error);
    }

    /// The releases still to be failed by [`LockLanding::fail_next_release`].
    #[cfg(test)]
    pub(crate) fn release_failures_left(&self) -> usize {
        self.inner.hooks.lock().release_failures.len()
    }

    /// Tells the receiver each time a release of the lock has ended from now on.
    #[cfg(test)]
    pub(crate) fn releases(&self) -> futures::channel::mpsc::UnboundedReceiver<()> {
        let (sender, receiver) = futures::channel::mpsc::unbounded();
        self.inner.hooks.lock().released = Some(sender);
        receiver
    }
}

impl Inner {
    fn timeout(&self) -> Task<()> {
        self.config.executor.timer(self.config.network_timeout)
    }

    fn git(&self) -> &bongos_project_repo::Git {
        &self.config.store.inner.config.git
    }

    fn directory(&self) -> &std::path::Path {
        &self.config.store.inner.config.directory
    }

    fn remote(&self) -> &str {
        &self.config.store.inner.config.remote
    }

    /// Takes the shared lock, waiting until `deadline` while another engine (or another landing
    /// of this process) holds it.
    async fn lock(self: Arc<Self>, limit: Duration) -> Result<RemoteLock, StateError> {
        let mut deadline = self.config.timer.deadline(limit);
        let here = std::pin::pin!(self.here.clone().lock_owned());
        let here = match futures::future::select(here, &mut deadline).await {
            Either::Left((here, _)) => here,
            Either::Right(_) => return Ok(RemoteLock::HeldBy(self.config.engine.clone())),
        };
        loop {
            // Looked at without a write first, so waiting spends none of the write budget.
            let holder = self
                .config
                .locks
                .views()
                .await?
                .into_iter()
                .find(|view| view.name == LANDING_LOCK)
                .map(|view| view.record.holder)
                .filter(|holder| *holder != self.config.engine);
            let holder = match holder {
                Some(holder) => holder,
                None => {
                    let locks = self.config.locks.clone();
                    let taken = self
                        .config
                        .connection
                        .write(|| locks.take(LANDING_LOCK, LANDING_PURPOSE))
                        .await?;
                    if taken.holder == self.config.engine {
                        return Ok(RemoteLock::Taken(self.guard(here)));
                    }
                    taken.holder
                }
            };
            let poll = self.config.timer.poll();
            if let Either::Left(_) = futures::future::select(&mut deadline, poll).await {
                return Ok(RemoteLock::HeldBy(holder));
            }
        }
    }

    /// The guard of the lock this engine took. The release does not go through the connection:
    /// a landing whose push failed (and so marked the remote unreachable) still lets the lock go
    /// as soon as the remote answers.
    fn guard(self: &Arc<Self>, here: futures::lock::OwnedMutexGuard<()>) -> RemoteLockGuard {
        let inner = self.clone();
        RemoteLockGuard::new(move || {
            let executor = inner.config.executor.clone();
            executor.spawn(async move {
                inner.release().await;
                drop(here);
            })
        })
    }

    /// Lets the shared lock go, trying again with the authority's retry policy while the remote
    /// does not answer or the lease is lost. Expiry never frees a lock (only a break removes
    /// another engine's lock), so a lock still held at the end of the tries is an error: this
    /// engine's next landing takes it again and lets it go, and until then the other engines
    /// wait for it.
    async fn release(&self) {
        let policy = self.config.retry;
        let waiter = &self.config.retry_waiter;
        let mut retries = 0u32;
        loop {
            let error = match self.release_once().await {
                // Released, or no longer there.
                Ok(()) => break,
                Err(error) => error,
            };
            if !matches!(
                error,
                StateError::RemoteUnreachable(_) | StateError::Contention { .. }
            ) {
                // Held by another engine now (broken and taken again), or refused for good.
                log::error!("the landing lock could not be released: {error}");
                break;
            }
            if policy.exhausted(retries) {
                log::error!(
                    "the landing lock stays held by this bongos ({}): releasing it failed {} \
                     times, last with: {error}; the next landing here lets it go",
                    self.config.engine,
                    retries.saturating_add(1)
                );
                break;
            }
            waiter.wait(policy.delay(retries, waiter.jitter())).await;
            retries += 1;
        }
        #[cfg(test)]
        {
            let released = self.hooks.lock().released.clone();
            if let Some(released) = released {
                released.unbounded_send(()).ok();
            }
        }
    }

    async fn release_once(&self) -> Result<(), StateError> {
        #[cfg(test)]
        {
            let failure = {
                let mut hooks = self.hooks.lock();
                (!hooks.release_failures.is_empty()).then(|| hooks.release_failures.remove(0))
            };
            if let Some(failure) = failure {
                return Err(failure);
            }
        }
        self.config.locks.release(LANDING_LOCK).await
    }

    async fn fetch(&self) -> Result<FetchedMain, StateError> {
        let store = &self.config.store.inner;
        let refs = store.fetch().await?;
        let main_ref = format!("refs/heads/{MAIN_BRANCH}");
        let listed = self
            .git()
            .list_remote_refs(
                self.directory(),
                self.remote(),
                &[main_ref.as_str()],
                self.timeout(),
            )
            .await
            .map_err(remote_error)?;
        let main = if listed.iter().any(|(name, _)| *name == main_ref) {
            self.git()
                .fetch_refspecs(
                    self.directory(),
                    self.remote(),
                    &[format!("+{main_ref}:{LANDING_MAIN_REF}")],
                    self.timeout(),
                )
                .await
                .map_err(|error| StateError::RemoteUnreachable(error.to_string()))?;
            Some(
                self.git()
                    .rev_parse(self.directory(), LANDING_MAIN_REF)
                    .await
                    .map_err(|error| StateError::RemoteUnreachable(error.to_string()))?,
            )
        } else {
            None
        };
        let tasks: Vec<(String, String)> = refs
            .iter()
            .filter_map(|(name, commit)| match RecordKey::parse_ref(name)? {
                RecordKey::Task(id) => Some((id, commit.clone())),
                _ => None,
            })
            .collect();
        let commits: Vec<String> = tasks.iter().map(|(_, commit)| commit.clone()).collect();
        let records = store.load(&commits).await?;
        let handoff = store.config.handoff;
        let started = tasks
            .into_iter()
            .zip(records)
            .filter(|(_, record)| {
                record
                    .as_ref()
                    .is_some_and(|record| record.handoff == handoff)
            })
            .map(|((id, _), _)| id)
            .collect();
        Ok(FetchedMain {
            main,
            live: Arc::new(RemoteTasks(started)),
        })
    }

    async fn push(&self, commit: String, expected: Option<String>) -> Result<(), StateError> {
        #[cfg(test)]
        {
            let (hook, failure) = {
                let mut hooks = self.hooks.lock();
                let failure = (!hooks.failures.is_empty()).then(|| hooks.failures.remove(0));
                (hooks.before_push.clone(), failure)
            };
            if let Some(hook) = hook {
                hook();
            }
            if let Some(failure) = failure {
                return Err(failure);
            }
        }
        let pushed = self
            .git()
            .push_branch_cas(
                self.directory(),
                self.remote(),
                MAIN_BRANCH,
                &commit,
                expected.as_deref(),
                self.timeout(),
            )
            .await;
        match pushed {
            Ok(()) => {
                #[cfg(test)]
                {
                    let lost = {
                        let mut hooks = self.hooks.lock();
                        (!hooks.lost_answers.is_empty()).then(|| hooks.lost_answers.remove(0))
                    };
                    if let Some(lost) = lost {
                        return Err(lost);
                    }
                }
                Ok(())
            }
            Err(PushFailure::Other(text)) => {
                // A failure git did not name as a lost lease still is one when the main no
                // longer holds what the push expected.
                let main_ref = format!("refs/heads/{MAIN_BRANCH}");
                let now = self
                    .git()
                    .list_remote_refs(
                        self.directory(),
                        self.remote(),
                        &[main_ref.as_str()],
                        self.timeout(),
                    )
                    .await
                    .map_err(|_| StateError::RemoteUnreachable(text.clone()))?
                    .into_iter()
                    .find(|(name, _)| *name == main_ref)
                    .map(|(_, oid)| oid);
                if now == expected {
                    Err(StateError::Denied(text))
                } else {
                    Err(StateError::Contention { attempts: 1 })
                }
            }
            Err(failure) => Err(remote_error(failure)),
        }
    }
}

fn remote_error(failure: PushFailure) -> StateError {
    match failure {
        PushFailure::Stale => StateError::Contention { attempts: 1 },
        PushFailure::Unreachable => StateError::RemoteUnreachable(failure.to_string()),
        PushFailure::Denied => StateError::Denied(failure.to_string()),
        PushFailure::Other(text) => StateError::RemoteUnreachable(text),
    }
}

impl RemoteLanding for LockLanding {
    fn lock(&self, _main: &RemoteMain, limit: Duration) -> Task<Result<RemoteLock, StateError>> {
        let inner = self.inner.clone();
        self.inner.config.executor.spawn(inner.lock(limit))
    }

    fn fetch(&self, _main: &RemoteMain) -> Task<Result<FetchedMain, StateError>> {
        let inner = self.inner.clone();
        self.inner
            .config
            .executor
            .spawn(async move { inner.fetch().await })
    }

    /// Through the connection: it fails at once while the remote is unreachable, takes a slot
    /// of the write budget, and a push that finds the remote unreachable marks it so.
    fn push(
        &self,
        _main: &RemoteMain,
        commit: &str,
        expected: Option<&str>,
    ) -> Task<Result<(), StateError>> {
        let inner = self.inner.clone();
        let commit = commit.to_string();
        let expected = expected.map(str::to_string);
        self.inner.config.executor.spawn(async move {
            // Under the lock, before the push: a gate set meanwhile (while the landing waited
            // for the lock) is passed too.
            if let Some(gate) = gate_of(inner.directory()) {
                gate(commit.clone()).await?;
            }
            let connection = inner.config.connection.clone();
            connection.write(|| inner.push(commit, expected)).await
        })
    }

    fn retry(&self) -> RetryPolicy {
        self.inner.config.retry
    }

    fn pause(&self, retries: u32) -> Task<()> {
        let waiter = &self.inner.config.retry_waiter;
        waiter.wait(self.inner.config.retry.delay(retries, waiter.jitter()))
    }
}

/// The adoption of the remote main after each successful refresh: an [`AfterRefresh`] hook of
/// the project's own cache. Each refresh that succeeded fetches the remote main and adopts it
/// ([`ProjectRepo::adopt_fetched_remote_main`]) on the executor, one adoption after the other and
/// never while a landing of this process holds the shared lock (that landing adopts for itself).
/// A failed refresh runs no hook, so nothing is adopted until the next good one. Each adoption
/// that answered is observed by the [`FlipDetector`], so a forged flip is detected on every good
/// fetch and a failed one decides nothing.
///
/// [`ProjectRepo::adopt_fetched_remote_main`]: bongos_project_repo::ProjectRepo::adopt_fetched_remote_main
pub struct AdoptOnRefresh {
    repo: WeakProjectRepo,
    landing: LockLanding,
    executor: BackgroundExecutor,
    flips: FlipDetector,
    /// The adoption started last; it waits for the one before it.
    last: parking_lot::Mutex<Option<Shared<Task<()>>>>,
}

impl AdoptOnRefresh {
    /// The hook adopting `repo`'s remote main, waiting for `landing`'s landings, and telling
    /// `flips` what each adoption answered. Writes are refused until the first adoption decided,
    /// so none passes between the first good fetch and that adoption's check for a forged flip.
    pub fn new(
        repo: WeakProjectRepo,
        landing: LockLanding,
        executor: BackgroundExecutor,
        flips: FlipDetector,
    ) -> Self {
        flips.await_first_check();
        AdoptOnRefresh {
            repo,
            landing,
            executor,
            flips,
            last: parking_lot::Mutex::new(None),
        }
    }

    /// Resolves once every adoption started so far has ended.
    pub async fn settled(&self) {
        let last = self.last.lock().clone();
        if let Some(last) = last {
            last.await;
        }
    }
}

impl AfterRefresh for AdoptOnRefresh {
    fn name(&self) -> &str {
        "adopt the remote main"
    }

    fn after_refresh(&self, project_id: &str, _report: &RefreshReport) {
        let Some(repo) = self.repo.upgrade() else {
            return;
        };
        let here = self.landing.inner.here.clone();
        let project_id = project_id.to_string();
        let flips = self.flips.clone();
        let mut last = self.last.lock();
        let previous = last.take();
        let task = self.executor.spawn(async move {
            if let Some(previous) = previous {
                previous.await;
            }
            let _here = here.lock_owned().await;
            let adopted = repo.adopt_fetched_remote_main().await;
            match &adopted {
                Ok(Some(adoption)) => flips.observe(adoption),
                Ok(None) => flips.no_remote_main(),
                Err(_) => {}
            }
            // What was sent as a pull request and the adopted main now holds is landed. Only
            // after an adoption that went through: one held, deferred or refused as a rewrite
            // leaves the requests for a later refresh. The commit must also be on the verified
            // commit, which `mark_requests_landed` checks.
            if matches!(
                adopted,
                Ok(Some(Adoption::Adopted { .. } | Adoption::Unchanged))
            ) {
                match repo.mark_requests_landed().await {
                    Ok(marked) if !marked.is_empty() => {
                        log::info!("project {project_id}: landed by pull request: {marked:?}")
                    }
                    Ok(_) => {}
                    Err(error) => {
                        log::warn!("project {project_id}: marking merged requests: {error:#}")
                    }
                }
            }
            match adopted {
                Ok(Some(Adoption::Held { at, commit })) => log::warn!(
                    "project {project_id}: the remote main is adopted up to {at}; {commit} \
                     changes [authority] without a handoff ref and waits for confirmation"
                ),
                Ok(Some(Adoption::Rewritten { main, verified })) => log::warn!(
                    "project {project_id}: main {main} is not a fast-forward of the verified \
                     commit {verified}; the remote main is not adopted"
                ),
                Ok(_) => {}
                Err(error) => {
                    log::warn!("project {project_id}: adopting the remote main: {error:#}")
                }
            }
        });
        *last = Some(task.shared());
    }
}

/// The tasks the remote's task refs (of this handoff) say are started: a task ref is a lane's
/// claim on the task.
pub struct RemoteTasks(pub BTreeSet<String>);

impl LiveSource for RemoteTasks {
    fn name(&self) -> &str {
        "remote task refs"
    }

    fn started(&self, task_id: &str) -> bool {
        self.0.contains(task_id)
    }
}
