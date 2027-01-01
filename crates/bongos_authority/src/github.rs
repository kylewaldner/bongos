//! The `github` authority system: the project's shared state is the refs under `refs/bongos/` on
//! the one git remote its `[authority]` table names, and this machine keeps a cache of them.
//!
//! [`GithubAuthority`] composes the pieces of this crate: shared writes go to the
//! [`RemoteStore`], locks to [`RemoteLocks`], and every remote write (a swap, a ledger append, a
//! lock taken, renewed, released or broken) goes through the [`ConnectionControl`], which fails
//! it fast while the remote is unreachable or the authority was handed over and keeps the write
//! budget. Refreshes, the automatic ones included, go through the controller too, so a failed
//! fetch holds new work and a good one releases it. Provenance comes from the [`Cache`].
//!
//! Under this system the remote refs are the state: the backup snapshot timer and push do not run
//! ([`BackupMode::Off`] with [`BACKUP_OFF_SENTENCE`]), and a restore is a full import of every
//! record from the refs ([`AuthoritySystem::restore_from_remote`]).

use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow};
use bongos_project_repo::{
    AUTHORITY_NAMESPACE, ActivitySource, AuthorityFactory, AuthorityOpen, AuthoritySettings,
    AuthoritySystem, AuthoritySystems, BackupMode, EngineEnvironment, Fresh, HandoffBundle,
    HandoffSide, LandingRoute, LedgerAppend, LedgerRead, Missing, ProjectHooks,
    REMOTE_REFS_BACKUP_OFF, RecordWrite, RefreshReport, RemoteRestore, RetryWaiter, SharedLocks,
    SharedState, SharedWrites, StateError, StateExporter, StateWriter, Swapped,
};
use bongos_project_repo_model::authority::{
    AuthorityRecord, EngineId, LandingPath, LockRecord, Provenance, RecordKey, RecordKind,
    UnixSeconds,
};
use gpui::{BackgroundExecutor, Task};
use parking_lot::Mutex;

use crate::cache::{Cache, CacheConfig, ExecutorTimer, RefreshTimer, unix_seconds};
use crate::connection::{BudgetWaiter, Connection, ConnectionConfig, ConnectionControl};
use crate::flip::{FlipConfig, FlipDetector};
use crate::landing::{AdoptOnRefresh, LandingConfig, LandingTimer, LockLanding};
use crate::locks::RemoteLocks;
use crate::pull_request::{GhPullRequests, PullRequestLanding, PullRequests};
use crate::store::{DEFAULT_NETWORK_TIMEOUT, RemoteConfig, RemoteStore};
use bongos_core::time::{Clock, SystemClock};

/// The name of the system in `[authority] system`.
pub const GITHUB: &str = "github";

/// What `project: backup status` says under this system: the remote refs are the state, so
/// nothing is snapshotted or pushed as a backup.
pub const BACKUP_OFF_SENTENCE: &str = REMOTE_REFS_BACKUP_OFF;

/// How long a lock this engine takes lasts without a renewal, until a setting provides it.
pub const DEFAULT_LOCK_EXPIRY_SECONDS: u64 = 300;

/// The environment variable of a job's own GitHub credential, whose pushes and pull requests
/// start no workflow runs.
const WORKFLOW_TOKEN: &str = "GITHUB_TOKEN";

/// Environment variables that hold a credential able to start workflow runs.
const RUN_STARTING_TOKENS: &[&str] = &["GH_TOKEN", "BONGOS_GITHUB_TOKEN"];

/// The settings-page sentence of the system, saying where the project's shared state lives.
pub fn sentence(remote: Option<&str>) -> String {
    let remote = match remote {
        Some(remote) if !remote.trim().is_empty() => format!("`{remote}`"),
        _ => "(none is named yet)".to_string(),
    };
    format!(
        "Authority: github. Definitions, run state and claims live on the remote {remote}; \
         this machine keeps a cache and can be off without stopping work."
    )
}

/// A retry waiter on an executor's timer, with jitter from the clock's nanoseconds.
pub struct ExecutorRetryWaiter(pub BackgroundExecutor);

impl RetryWaiter for ExecutorRetryWaiter {
    fn jitter(&self) -> f64 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.subsec_nanos())
            .unwrap_or(0);
        f64::from(nanos) / 1_000_000_000.0
    }

    fn wait(&self, delay: Duration) -> Task<()> {
        self.0.timer(delay)
    }
}

/// What opening a [`GithubAuthority`] needs besides the project's [`AuthorityOpen`].
#[derive(Clone)]
pub struct GithubOptions {
    pub executor: BackgroundExecutor,
    pub clock: Arc<dyn Clock>,
    pub lock_clock: Arc<dyn Clock>,
    pub retry_waiter: Arc<dyn RetryWaiter>,
    pub budget_waiter: Arc<dyn BudgetWaiter>,
    /// The exporters the cache imports through; `None` reads the app's registry at each refresh.
    pub exporters: Option<Vec<Arc<dyn StateExporter>>>,
    /// How long one fetch or push of readiness or of a landing may take.
    pub network_timeout: Duration,
    /// The waits of a landing for the shared `landing` lock.
    pub landing_timer: Arc<dyn LandingTimer>,
    /// The forge's pull requests for `landing = "pull-request"`; `None` runs `gh` against the
    /// repository of the authority's remote.
    pub pull_requests: Option<Arc<dyn PullRequests>>,
}

impl GithubOptions {
    /// The wall clocks and the executor's timers.
    pub fn new(executor: BackgroundExecutor) -> Self {
        GithubOptions {
            clock: Arc::new(SystemClock),
            lock_clock: Arc::new(SystemClock),
            retry_waiter: Arc::new(ExecutorRetryWaiter(executor.clone())),
            budget_waiter: Arc::new(ExecutorTimer(executor.clone())),
            landing_timer: Arc::new(ExecutorTimer(executor.clone())),
            pull_requests: None,
            exporters: None,
            network_timeout: DEFAULT_NETWORK_TIMEOUT,
            executor,
        }
    }
}

/// The `github` authority system of one project on this engine.
pub struct GithubAuthority {
    record: AuthorityRecord,
    engine: EngineId,
    project_id: String,
    writer: Arc<StateWriter>,
    sources: Vec<Arc<dyn ActivitySource>>,
    hooks: Arc<ProjectHooks>,
    store: RemoteStore,
    cache: Cache,
    connection: ConnectionControl,
    locks: RemoteLocks,
    landing: LockLanding,
    pull_requests: Arc<dyn PullRequests>,
    adoption: Arc<AdoptOnRefresh>,
    flips: FlipDetector,
    clock: Arc<dyn Clock>,
    executor: BackgroundExecutor,
    network_timeout: Duration,
    refresh_interval: Duration,
    auto_refresh: Mutex<Option<Task<()>>>,
}

impl GithubAuthority {
    /// Opens the system for the project of `open`: its store on the named remote (from the
    /// project's own repository), its cache in the project's state store, and the connection,
    /// which holds new work in the project's activity sources until a refresh succeeds and is
    /// told the handoff number of the definitions. Nothing is fetched yet.
    ///
    /// The project hooks handle of `open.repo` is captured once here: the connection and the
    /// cache read that same handle from then on, so a later [`ProjectRepo::use_hooks`] on the
    /// repository is not seen by this system, while entries registered into the captured handle
    /// are.
    pub fn open(open: AuthorityOpen, options: GithubOptions) -> Result<GithubAuthority> {
        let AuthorityOpen {
            repo,
            engine,
            record,
            settings,
            retry,
        } = open;
        let writer = repo
            .state()
            .and_then(|state| state.writer())
            .cloned()
            .ok_or_else(|| {
                anyhow!("this project is open in another bongos process; work there or close it")
            })?;
        let project_id = repo.location().id.clone();
        let hooks = repo.hooks();
        let store = RemoteStore::new(
            RemoteConfig {
                git: repo.git().clone(),
                directory: repo.location().repository.clone(),
                remote: record.remote.clone().unwrap_or_default(),
                engine: engine.clone(),
                handoff: record.handoff,
                retry,
            },
            options.retry_waiter.clone(),
            options.executor.clone(),
        )
        .with_clock(options.clock.clone());
        let mut cache_config = CacheConfig::new(
            project_id.clone(),
            store.clone(),
            writer.clone(),
            &settings,
            hooks.clone(),
            options.executor.clone(),
        )
        .with_clock(options.clock.clone());
        if let Some(exporters) = options.exporters.clone() {
            cache_config = cache_config.with_exporters(exporters);
        }
        let refresh_interval = cache_config.refresh_interval;
        let sources = repo.activity_sources();
        let connection = ConnectionControl::open(ConnectionConfig {
            project_id: project_id.clone(),
            handoff: record.handoff,
            writer: writer.clone(),
            sources: sources.clone(),
            hooks: hooks.clone(),
            clock: options.clock.clone(),
            waiter: options.budget_waiter.clone(),
            max_writes_per_minute: settings.max_writes_per_minute,
        })?;
        if let Some(definitions) = definitions_handoff(&writer) {
            connection.observe_handoff(definitions);
        }
        let locks = RemoteLocks::new(
            &store,
            writer.clone(),
            options.lock_clock.clone(),
            DEFAULT_LOCK_EXPIRY_SECONDS,
        );
        let landing = LockLanding::new(LandingConfig {
            store: store.clone(),
            locks: locks.clone(),
            connection: connection.clone(),
            engine: engine.clone(),
            executor: options.executor.clone(),
            timer: options.landing_timer.clone(),
            retry_waiter: options.retry_waiter.clone(),
            retry,
            network_timeout: options.network_timeout,
        });
        let pull_requests = options.pull_requests.clone().unwrap_or_else(|| {
            Arc::new(GhPullRequests::new(
                repo.location().repository.clone(),
                record.remote.clone().unwrap_or_default(),
            ))
        });
        let flips = FlipDetector::new(FlipConfig {
            project_id: project_id.clone(),
            repo: repo.downgrade(),
            store: store.clone(),
            connection: connection.clone(),
            executor: options.executor.clone(),
            network_timeout: options.network_timeout,
        });
        // The remote main is adopted after each successful refresh of this project's cache, and
        // each adoption is checked for a forged flip.
        let adoption = Arc::new(AdoptOnRefresh::new(
            repo.downgrade(),
            landing.clone(),
            options.executor.clone(),
            flips.clone(),
        ));
        let cache = Cache::open(cache_config.with_added_hook(adoption.clone()))?;
        Ok(GithubAuthority {
            record,
            engine,
            project_id,
            writer,
            sources,
            hooks,
            store,
            cache,
            connection,
            locks,
            landing,
            pull_requests,
            adoption,
            flips,
            clock: options.clock,
            executor: options.executor,
            network_timeout: options.network_timeout,
            refresh_interval,
            auto_refresh: Mutex::new(None),
        })
    }

    /// The connection to the remote, as the status line shows it.
    pub fn connection(&self) -> &ConnectionControl {
        &self.connection
    }

    /// The cache of the remote state.
    pub fn cache(&self) -> &Cache {
        &self.cache
    }

    /// The landing on the remote main under the shared lock.
    pub fn lock_landing(&self) -> &LockLanding {
        &self.landing
    }

    /// The detection of forged flips of the project's authority on the remote main, and their
    /// confirmation.
    pub fn flips(&self) -> &FlipDetector {
        &self.flips
    }

    /// Resolves once every adoption of the remote main the refreshes started has ended.
    pub async fn adoption_settled(&self) {
        self.adoption.settled().await;
    }

    /// Refreshes through the connection every `refresh_interval_seconds`, waiting through
    /// `timer` before each; replaces an earlier automatic refresh. It stops when the system is
    /// dropped.
    pub fn start_auto_refresh(&self, timer: Arc<dyn RefreshTimer>) {
        let connection = self.connection.clone();
        let cache = self.cache.clone();
        let writer = self.writer.clone();
        let interval = self.refresh_interval;
        let project = self.project_id.clone();
        let task = self.executor.spawn(async move {
            loop {
                timer.wait(interval).await;
                if let Err(error) = connection
                    .refresh(&cache, || definitions_handoff(&writer))
                    .await
                {
                    log::warn!("refreshing the cache of project {project} failed: {error:#}");
                }
            }
        });
        *self.auto_refresh.lock() = Some(task);
    }

    /// The remote store, for the authority view's engine list.
    pub fn store(&self) -> &RemoteStore {
        &self.store
    }

    /// The shared locks of the remote, for listing and breaking them.
    pub fn remote_locks(&self) -> &RemoteLocks {
        &self.locks
    }

    /// The name of the remote the project's state lives on, if one is named.
    pub fn remote_name(&self) -> Option<&str> {
        self.remote()
    }

    fn remote(&self) -> Option<&str> {
        self.record
            .remote
            .as_deref()
            .filter(|remote| !remote.trim().is_empty())
    }

    async fn check_readiness(
        record: AuthorityRecord,
        engine: EngineId,
        store: RemoteStore,
        env: EngineEnvironment,
        executor: BackgroundExecutor,
        timeout: Duration,
    ) -> Vec<Missing> {
        let mut missing = Vec::new();
        if record.landing == LandingPath::PullRequest
            && env.variables.iter().any(|name| name == WORKFLOW_TOKEN)
            && !env
                .variables
                .iter()
                .any(|name| RUN_STARTING_TOKENS.contains(&name.as_str()))
        {
            missing.push(Missing {
                what: "the only credential is GITHUB_TOKEN, whose pull requests start no workflow \
                       runs, so required checks never run"
                    .to_string(),
                fix: format!(
                    "give the job a personal-access or App token in {}",
                    RUN_STARTING_TOKENS.join(" or ")
                ),
            });
        }
        let Some(remote) = record
            .remote
            .as_deref()
            .filter(|remote| !remote.trim().is_empty())
        else {
            missing.push(Missing {
                what: "no remote is named in the project's [authority] table".to_string(),
                fix: "hand the authority over again naming the remote that holds the state"
                    .to_string(),
            });
            return missing;
        };
        let inner = store.inner.clone();
        let remote_refs = match inner.fetch().await {
            Ok(refs) => refs,
            Err(error) => {
                missing.push(Missing {
                    what: format!("the remote `{remote}` cannot be reached: {error}"),
                    fix: "check the network and the remote's address, then try again".to_string(),
                });
                return missing;
            }
        };
        match inner.meta(&remote_refs).await {
            Ok(_) => {}
            Err(StateError::SchemaTooNew { found, known }) => missing.push(Missing {
                what: format!(
                    "the project's state was written by a newer bongos (schema {found}; this bongos \
                     knows schema {known}) on remote `{remote}`"
                ),
                fix: "install a newer release".to_string(),
            }),
            Err(StateError::NoRemoteState) => missing.push(Missing {
                what: format!(
                    "the remote `{remote}` holds no state at handoff {}",
                    record.handoff
                ),
                fix: "hand the authority over to github from a window first".to_string(),
            }),
            Err(StateError::HandedOver { ours, theirs }) => missing.push(Missing {
                what: format!(
                    "the remote `{remote}` holds the state of handoff {theirs}, and these \
                     definitions name handoff {ours}"
                ),
                fix: "update the checkout to the remote main".to_string(),
            }),
            Err(error) => missing.push(Missing {
                what: format!("the remote state on `{remote}` cannot be read: {error}"),
                fix: "check the remote's refs/bongos/state".to_string(),
            }),
        }
        let probe = format!("refs/bongos/probe/{engine}");
        if let Err(failure) = inner
            .config
            .git
            .probe_write(
                &inner.config.directory,
                remote,
                &probe,
                executor.timer(timeout),
            )
            .await
        {
            missing.push(Missing {
                what: format!("no credential can write refs/bongos on remote `{remote}`"),
                fix: format!(
                    "give this engine a credential that may push to refs/bongos/ ({failure})"
                ),
            });
        }
        missing
    }
}

/// The handoff number the definitions in `writer` name; `None` when they cannot tell.
fn definitions_handoff(writer: &StateWriter) -> Option<u64> {
    let definitions = writer.definitions();
    let project = definitions.project.as_ref()?;
    match project.extra.get(AUTHORITY_NAMESPACE) {
        None => Some(0),
        Some(toml::Value::Table(table)) => AuthorityRecord::from_table(table)
            .ok()
            .map(|record| record.handoff),
        Some(_) => None,
    }
}

/// The work running in `project`, as `sources` report it ("source: line").
fn activity(sources: &[Arc<dyn ActivitySource>], project: &str) -> Vec<String> {
    sources
        .iter()
        .flat_map(|source| {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                (source.name().to_string(), source.activity(project))
            })) {
                Ok((name, lines)) => lines
                    .into_iter()
                    .map(|line| format!("{name}: {line}"))
                    .collect::<Vec<_>>(),
                Err(_) => vec!["an activity source panicked; assuming work runs".to_string()],
            }
        })
        .collect()
}

impl AuthoritySystem for GithubAuthority {
    fn engine_id(&self) -> &EngineId {
        &self.engine
    }

    fn record(&self) -> &AuthorityRecord {
        &self.record
    }

    fn sentence(&self) -> String {
        sentence(self.remote())
    }

    fn shared(&self) -> SharedWrites {
        SharedWrites::Remote(Arc::new(ConnectedState {
            store: self.store.clone(),
            connection: self.connection.clone(),
            executor: self.executor.clone(),
        }))
    }

    /// `landing = "lock"` lands on the remote main under the shared lock; `landing =
    /// "pull-request"` sends the change as a pull request (see [`PullRequestLanding`]).
    fn landing(&self) -> LandingRoute {
        match self.record.landing {
            LandingPath::Lock => LandingRoute::Remote(Arc::new(self.landing.clone())),
            LandingPath::PullRequest => LandingRoute::Remote(Arc::new(PullRequestLanding::new(
                self.landing.clone(),
                self.pull_requests.clone(),
            ))),
        }
    }

    fn locks(&self) -> Option<Arc<dyn SharedLocks>> {
        Some(Arc::new(ConnectedLocks {
            locks: self.locks.clone(),
            connection: self.connection.clone(),
            executor: self.executor.clone(),
        }))
    }

    fn provenance(&self, namespace: &str) -> Provenance {
        self.cache
            .provenance(namespace, unix_seconds(self.clock.as_ref()))
    }

    fn last_refresh_error(&self) -> Option<(UnixSeconds, String)> {
        self.cache.last_refresh_error()
    }

    fn remote_unreachable(&self) -> Option<Option<UnixSeconds>> {
        match self.connection.state() {
            Connection::Unreachable { last_good, .. } => Some(last_good),
            Connection::Reachable | Connection::Stopped { .. } => None,
        }
    }

    fn approvals_here(&self) -> bool {
        false
    }

    /// What the system needs: the remote is named and reachable, its state is readable by this
    /// schema at this handoff, and a credential can write `refs/bongos/` (a dry-run push of a
    /// probe ref); a pull-request landing also needs a credential other than a job's
    /// `GITHUB_TOKEN`. Each missing thing is one entry; what cannot be checked without the one
    /// before it (nothing past an unnamed or unreachable remote) is not listed.
    fn readiness(&self, env: &EngineEnvironment) -> Task<Vec<Missing>> {
        self.executor.spawn(Self::check_readiness(
            self.record.clone(),
            self.engine.clone(),
            self.store.clone(),
            env.clone(),
            self.executor.clone(),
            self.network_timeout,
        ))
    }

    fn refresh(&self) -> Task<Result<RefreshReport>> {
        let connection = self.connection.clone();
        let cache = self.cache.clone();
        let writer = self.writer.clone();
        self.executor.spawn(async move {
            connection
                .refresh(&cache, || definitions_handoff(&writer))
                .await
                .map(|refreshed| refreshed.report())
        })
    }

    /// Waits for the adoptions of the remote main the refreshes started: until the first one
    /// decided, writes are refused as unreachable.
    fn settled(&self) -> Task<()> {
        let adoption = self.adoption.clone();
        self.executor.spawn(async move { adoption.settled().await })
    }

    fn handoff(&self) -> Arc<dyn HandoffSide> {
        Arc::new(GithubHandoff {
            store: self.store.clone(),
            executor: self.executor.clone(),
        })
    }

    fn backup(&self) -> BackupMode {
        BackupMode::Off {
            sentence: BACKUP_OFF_SENTENCE.to_string(),
        }
    }

    /// Holds new work (on top of the connection's own hold), refuses while work runs, then
    /// imports every record of the remote into the cache whole, and waits for the adoption of
    /// the remote main that import started, so writes can go on once it answers.
    fn restore_from_remote(&self) -> Option<Task<Result<RemoteRestore>>> {
        let connection = self.connection.clone();
        let adoption = self.adoption.clone();
        let cache = self.cache.clone();
        let writer = self.writer.clone();
        let sources = crate::connection::sources_with_hooks(&self.sources, &self.hooks);
        let project = self.project_id.clone();
        Some(self.executor.spawn(async move {
            let _hold = connection.hold_for_restore();
            let running = activity(&sources, &project);
            if !running.is_empty() {
                return Ok(RemoteRestore::Refused { activity: running });
            }
            let refreshed = connection
                .refresh_whole(&cache, || definitions_handoff(&writer))
                .await?;
            adoption.settled().await;
            Ok(RemoteRestore::Imported(refreshed.report()))
        }))
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    /// The write budget follows the settings; the rest keeps its value from the open.
    fn settings_changed(&self, settings: &AuthoritySettings) {
        self.connection
            .set_max_writes_per_minute(settings.max_writes_per_minute);
    }
}

/// The shared state of the remote, written through the connection.
struct ConnectedState {
    store: RemoteStore,
    connection: ConnectionControl,
    executor: BackgroundExecutor,
}

impl SharedState for ConnectedState {
    fn read_fresh(&self, keys: &[RecordKey]) -> Task<Result<Fresh>> {
        self.store.read_fresh(keys)
    }

    fn swap(&self, writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>> {
        let store = self.store.clone();
        let connection = self.connection.clone();
        self.executor
            .spawn(async move { connection.write(|| store.swap(writes)).await })
    }

    fn append(&self, append: LedgerAppend) -> Task<Result<(), StateError>> {
        let store = self.store.clone();
        let connection = self.connection.clone();
        self.executor
            .spawn(async move { connection.write_progress(|| store.append(append)).await })
    }

    fn ledger_writes(&self) -> Task<Result<Vec<(EngineId, Option<UnixSeconds>)>, StateError>> {
        self.store.ledger_writes()
    }

    fn read_ledgers(&self, since: UnixSeconds) -> Task<Result<LedgerRead, StateError>> {
        self.store.read_ledgers(since)
    }

    fn list(&self, kind: RecordKind) -> Task<Result<Vec<RecordKey>>> {
        self.store.list(kind)
    }

    fn cede(&self, writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>> {
        let store = self.store.clone();
        let connection = self.connection.clone();
        self.executor
            .spawn(async move { connection.write(|| store.cede(writes)).await })
    }

    fn write_budget_spent(&self) -> bool {
        self.connection.budget_spent()
    }
}

/// The remote locks, each change of a lock written through the connection.
struct ConnectedLocks {
    locks: RemoteLocks,
    connection: ConnectionControl,
    executor: BackgroundExecutor,
}

impl SharedLocks for ConnectedLocks {
    fn take(&self, name: &str, purpose: &str) -> Task<Result<LockRecord, StateError>> {
        let locks = self.locks.clone();
        let connection = self.connection.clone();
        let (name, purpose) = (name.to_string(), purpose.to_string());
        self.executor
            .spawn(async move { connection.write(|| locks.take(&name, &purpose)).await })
    }

    fn renew(&self, name: &str) -> Task<Result<(), StateError>> {
        let locks = self.locks.clone();
        let connection = self.connection.clone();
        let name = name.to_string();
        self.executor
            .spawn(async move { connection.write(|| locks.renew(&name)).await })
    }

    fn release(&self, name: &str) -> Task<Result<(), StateError>> {
        let locks = self.locks.clone();
        let connection = self.connection.clone();
        let name = name.to_string();
        self.executor
            .spawn(async move { connection.write(|| locks.release(&name)).await })
    }

    fn break_lock(&self, name: &str, seen: &LockRecord) -> Task<Result<(), StateError>> {
        let locks = self.locks.clone();
        let connection = self.connection.clone();
        let (name, seen) = (name.to_string(), seen.clone());
        self.executor
            .spawn(async move { connection.write(|| locks.break_lock(&name, &seen)).await })
    }

    fn list(&self) -> Task<Result<Vec<(String, LockRecord)>, StateError>> {
        self.locks.list()
    }

    fn expired(&self) -> Task<Result<Vec<(String, LockRecord)>, StateError>> {
        self.locks.expired()
    }
}

/// The github side of a handoff: exports every record of this handoff. Importing a handoff
/// into the remote is [`crate::handoff::hand_over_to_github`]'s, which writes the records at the
/// next number in one atomic push under the `handoff` lock.
struct GithubHandoff {
    store: RemoteStore,
    executor: BackgroundExecutor,
}

impl HandoffSide for GithubHandoff {
    fn export(&self) -> Task<Result<HandoffBundle>> {
        let store = self.store.clone();
        self.executor.spawn(async move {
            let records = store.fetch_all().await?;
            Ok(HandoffBundle {
                handoff: store.handoff(),
                records: records
                    .into_iter()
                    .map(|(key, record)| (key, record.body))
                    .collect(),
            })
        })
    }

    fn import(&self, bundle: HandoffBundle) -> Task<Result<()>> {
        Task::ready(Err(anyhow!(
            "the github authority takes {} records only through a handoff to it \
             (`handoff::hand_over_to_github`)",
            bundle.records.len()
        )))
    }
}

/// The systems opened in this process, told of each change of the settings while they live.
#[derive(Default)]
pub struct OpenedSystems {
    systems: Mutex<Vec<Weak<dyn AuthoritySystem>>>,
}

impl OpenedSystems {
    pub fn new() -> Self {
        Self::default()
    }

    /// How many systems are still open.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.systems
            .lock()
            .iter()
            .filter(|opened| opened.strong_count() > 0)
            .count()
    }

    /// Tells `system` of the settings from now on, until it is dropped.
    pub fn add(&self, system: &Arc<dyn AuthoritySystem>) {
        let mut systems = self.systems.lock();
        systems.retain(|opened| opened.strong_count() > 0);
        systems.push(Arc::downgrade(system));
    }

    /// Gives every system still open `settings` ([`AuthoritySystem::settings_changed`]).
    pub fn settings_changed(&self, settings: &AuthoritySettings) {
        let open: Vec<Arc<dyn AuthoritySystem>> = {
            let mut systems = self.systems.lock();
            systems.retain(|opened| opened.strong_count() > 0);
            systems.iter().filter_map(Weak::upgrade).collect()
        };
        // Told outside the lock: a system may take its own locks.
        for system in open {
            system.settings_changed(settings);
        }
    }
}

/// What the authority crate wires once, where the engine starts its authority part: the project
/// hooks the `github` system is registered in (and every project reads through) and the systems
/// opened, told of each change of the settings. It is made explicitly by [`crate::init`] and
/// handed to what reads it; no static holds it.
#[derive(Clone)]
pub struct AuthorityContext {
    hooks: Arc<ProjectHooks>,
    opened: Arc<OpenedSystems>,
}

impl AuthorityContext {
    /// A context over `hooks` with no system opened yet.
    pub fn new(hooks: Arc<ProjectHooks>) -> Self {
        Self {
            hooks,
            opened: Arc::new(OpenedSystems::new()),
        }
    }

    /// The project hooks the systems are registered in.
    pub fn hooks(&self) -> &Arc<ProjectHooks> {
        &self.hooks
    }

    /// The systems opened by the factory this context registers.
    pub fn opened(&self) -> &Arc<OpenedSystems> {
        &self.opened
    }

    /// The factory of the system for this context: each system it opens follows the settings
    /// through [`Self::opened`]. See [`factory`].
    pub fn factory(&self, executor: BackgroundExecutor) -> AuthorityFactory {
        factory(executor, self.opened.clone())
    }

    /// [`sync_registration`] in the authority systems of this context's hooks.
    pub fn sync_registration(
        &self,
        settings: &AuthoritySettings,
        executor: &BackgroundExecutor,
    ) -> bool {
        sync_registration(
            &self.hooks.authority_systems,
            &self.opened,
            settings,
            executor,
        )
    }

    /// Follows a change of the settings: the registration, then every opened system.
    pub fn settings_changed(&self, settings: &AuthoritySettings, executor: &BackgroundExecutor) {
        self.sync_registration(settings, executor);
        self.opened.settings_changed(settings);
    }
}

/// The factory of the system, opening each project on `executor` with the wall clocks and
/// starting its automatic refresh. Each system it opens is added to `opened`, which tells it of
/// the settings.
pub fn factory(executor: BackgroundExecutor, opened: Arc<OpenedSystems>) -> AuthorityFactory {
    Arc::new(
        move |open: AuthorityOpen| -> Result<Arc<dyn AuthoritySystem>> {
            let system = GithubAuthority::open(open, GithubOptions::new(executor.clone()))?;
            system.start_auto_refresh(Arc::new(ExecutorTimer(executor.clone())));
            let system: Arc<dyn AuthoritySystem> = Arc::new(system);
            opened.add(&system);
            Ok(system)
        },
    )
}

/// Registers the system in `systems` while `settings` turn project authority on, and removes it
/// while they do not. Answers whether it is registered. The systems it opens are added to
/// `opened`.
pub fn sync_registration(
    systems: &AuthoritySystems,
    opened: &Arc<OpenedSystems>,
    settings: &AuthoritySettings,
    executor: &BackgroundExecutor,
) -> bool {
    if settings.enabled {
        systems.register(GITHUB, factory(executor.clone(), opened.clone()));
        true
    } else {
        systems.unregister(GITHUB);
        false
    }
}
