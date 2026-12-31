//! The authority system of a project: who owns its shared state and how a change reaches its
//! main branch. The `local` system keeps everything in the project's own store and landing
//! queue; other systems (registered in [`AuthoritySystems`]) keep shared state on a remote and
//! write it with compare-and-swap through [`SharedState`] and [`swap_with_retry`].

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_project_repo_model::DefinitionTree;
use bongos_project_repo_model::authority::{
    AuthorityRecord, EngineId, LOCAL, LockRecord, Provenance, RecordKey, RecordKind, RetryPolicy,
    UnixSeconds,
};
use bongos_project_repo_model::checks::LiveSource;
use gpui::Task;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::authority_settings::AuthoritySettings;
use crate::create::ProjectRepo;

/// The `kv` namespace that holds the authority's own state; only the engine writes it, through
/// [`crate::StateTx::authority_kv`].
pub const AUTHORITY_NAMESPACE: &str = "authority";

/// What `project: backup status` says for a project whose authority keeps the state as refs on
/// its remote, so the snapshot timer and push do not run.
pub const REMOTE_REFS_BACKUP_OFF: &str = "the state is the remote refs; nothing to back up";

/// The prefix of the keys in the [`AUTHORITY_NAMESPACE`] under which a project whose shared
/// state is written in its own transaction keeps a record of that state.
pub const LOCAL_RECORD_PREFIX: &str = "records/";

/// The key in the [`AUTHORITY_NAMESPACE`] of `state.db` that holds the record `key` of a project
/// whose shared state is written in its own transaction: [`LOCAL_RECORD_PREFIX`] and the
/// record's ref name.
pub fn local_record_key(key: &RecordKey) -> String {
    format!("{LOCAL_RECORD_PREFIX}{}", key.ref_name())
}

/// The cache namespace whose freshness the run-state views word ([`ProjectRepo::source_note`]).
pub const RUN_STATE_NAMESPACE: &str = "queues";

/// The key in the [`AUTHORITY_NAMESPACE`] under which the engine host publishes where the run
/// state comes from and whether the remote answers, for the windows that hold no writer.
pub const SOURCE_FACTS_KEY: &str = "source-facts";

/// Where the run state comes from and how the connection to the remote is, as the engine host
/// publishes them. Present only under a remote authority.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SourceFacts {
    /// `remote` or `cache`.
    from: String,
    /// When the remote was read, or the cache last fetched.
    at: Option<UnixSeconds>,
    /// Whether the connection to the remote is down.
    down: bool,
    /// When the last fetch succeeded while the connection is down.
    last_good: Option<UnixSeconds>,
}

impl SourceFacts {
    fn of(provenance: &Provenance, unreachable: Option<Option<UnixSeconds>>) -> Option<Self> {
        let (from, at) = match provenance {
            Provenance::Live => return None,
            Provenance::Remote { at } => ("remote", Some(*at)),
            Provenance::Cache { at } => ("cache", *at),
        };
        Some(Self {
            from: from.to_string(),
            at,
            down: unreachable.is_some(),
            last_good: unreachable.flatten(),
        })
    }

    fn provenance(&self) -> Provenance {
        match (self.from.as_str(), self.at) {
            ("remote", Some(at)) => Provenance::Remote { at },
            _ => Provenance::Cache { at: self.at },
        }
    }

    fn unreachable(&self) -> Option<Option<UnixSeconds>> {
        self.down.then_some(self.last_good)
    }
}

/// Runs when a project's opened authority system is let go, so what ran for it can stop.
pub trait AuthorityDropped: Send + Sync + 'static {
    fn authority_dropped(&self, project_id: &str);
}

/// The hooks run when an authority system is dropped.
pub struct AuthorityDroppedHooks {
    hooks: Mutex<Vec<Arc<dyn AuthorityDropped>>>,
}

static GLOBAL_AUTHORITY_DROPPED: AuthorityDroppedHooks = AuthorityDroppedHooks {
    hooks: Mutex::new(Vec::new()),
};

impl AuthorityDroppedHooks {
    pub fn global() -> &'static Self {
        &GLOBAL_AUTHORITY_DROPPED
    }

    pub fn register(&self, hook: Arc<dyn AuthorityDropped>) {
        self.hooks.lock().push(hook);
    }

    fn run(&self, project_id: &str) {
        let hooks = self.hooks.lock().clone();
        for hook in hooks {
            hook.authority_dropped(project_id);
        }
    }
}

/// Where values of `namespace` shown at `at` come from when the caller just read them fresh
/// from the shared state. Under a remote authority a fresh read is the remote's, whatever the
/// cache holds; otherwise the system says. No opened system is live.
pub fn fresh_read_provenance(
    system: Option<&dyn AuthoritySystem>,
    namespace: &str,
    at: UnixSeconds,
) -> Provenance {
    match system {
        None => Provenance::Live,
        Some(system) => match system.shared() {
            SharedWrites::Remote(_) => Provenance::Remote { at },
            SharedWrites::InTransaction => system.provenance(namespace),
        },
    }
}

/// A system that owns a project's shared state.
pub trait AuthoritySystem: Send + Sync + 'static {
    /// The engine (this machine's bongos) the system was opened for.
    fn engine_id(&self) -> &EngineId;

    /// The `[authority]` table the system was opened from.
    fn record(&self) -> &AuthorityRecord;

    /// One sentence saying where the project's shared state lives, for people.
    fn sentence(&self) -> String;

    /// How shared state is written.
    fn shared(&self) -> SharedWrites;

    /// How a finished change reaches main.
    fn landing(&self) -> LandingRoute;

    /// The locks shared between engines, `None` when the system needs none.
    fn locks(&self) -> Option<Arc<dyn SharedLocks>>;

    /// Where a value of `namespace` shown now comes from.
    fn provenance(&self, namespace: &str) -> Provenance;

    /// `Some` while the connection to the remote is down, holding when the last fetch succeeded
    /// (`None` inside when none did yet); `None` while it answers, and always for a system with
    /// no remote.
    fn remote_unreachable(&self) -> Option<Option<UnixSeconds>> {
        None
    }

    /// The last failure of a refresh from the remote and when it happened (unix seconds); `None`
    /// once a refresh succeeded, before any ran, and always for a system with no remote.
    fn last_refresh_error(&self) -> Option<(UnixSeconds, String)> {
        None
    }

    /// Whether approvals are given on this engine (rather than on the remote).
    fn approvals_here(&self) -> bool;

    /// What this engine lacks to use the system, each thing on its own; empty when it lacks
    /// nothing. It may ask the remote, so it answers later.
    fn readiness(&self, env: &EngineEnvironment) -> Task<Vec<Missing>>;

    /// Brings the local view of the shared state up to date.
    fn refresh(&self) -> Task<Result<RefreshReport>>;

    /// Resolves once the work the refreshes so far started after they answered has ended (for a
    /// remote, the adoption of its main, which writes wait for after the first good fetch). A
    /// write made right after a host's first refresh waits for it, or it is refused.
    fn settled(&self) -> Task<()> {
        Task::ready(())
    }

    /// The side of the system that exports and imports state when the authority is handed over.
    fn handoff(&self) -> Arc<dyn HandoffSide>;

    /// Whether the project's state snapshots are taken and pushed as backups. The project asks
    /// before its backup timer snapshots or pushes.
    fn backup(&self) -> BackupMode {
        BackupMode::Snapshots
    }

    /// A restore of the whole state from where the system keeps it, `None` when the system
    /// restores from snapshots like the local one.
    fn restore_from_remote(&self) -> Option<Task<Result<RemoteRestore>>> {
        None
    }

    /// Takes the settings as they are now, for a system opened under earlier ones. What cannot
    /// change on an opened system keeps its value from the open.
    fn settings_changed(&self, _settings: &AuthoritySettings) {}

    /// The system as [`std::any::Any`], for a caller that needs what only this system offers
    /// (such as the authority view); `None` for a system that offers nothing more.
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        None
    }
}

/// Whether a project's state is backed up by snapshots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackupMode {
    /// Snapshots are taken and pushed to the state branch.
    Snapshots,
    /// Nothing is backed up; `sentence` says why, as `project: backup status` shows it.
    Off { sentence: String },
}

/// What a restore from a remote authority did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteRestore {
    /// Work is running; nothing was restored.
    Refused { activity: Vec<String> },
    /// Every record of the remote was imported; the report names them all.
    Imported(RefreshReport),
}

/// What an engine has to offer a system: the programs it can run and the environment variables
/// that are set (names only, never values).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EngineEnvironment {
    pub programs: Vec<String>,
    pub variables: Vec<String>,
    /// The label of this participant among the runners of the project's profile (its `[runner]
    /// labels`), `None` when it has none.
    pub runner_label: Option<String>,
}

/// Something an engine lacks to use a system, and how to get it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    /// What is missing, in words.
    pub what: String,
    /// How to provide it, in words.
    pub fix: String,
}

/// What a refresh did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RefreshReport {
    /// The records whose value changed.
    pub changed: Vec<RecordKey>,
    /// When the remote was read, `None` when nothing was read.
    pub at: Option<UnixSeconds>,
}

/// The state moved from one authority to the next in a handoff.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HandoffBundle {
    /// The handoff number the bundle was exported for.
    pub handoff: u64,
    /// Each record and its body.
    pub records: Vec<(RecordKey, String)>,
}

/// Exports the state of the outgoing authority and imports it into the incoming one.
pub trait HandoffSide: Send + Sync + 'static {
    fn export(&self) -> Task<Result<HandoffBundle>>;
    fn import(&self, bundle: HandoffBundle) -> Task<Result<()>>;
}

/// How shared state is written.
#[derive(Clone)]
pub enum SharedWrites {
    /// In the project's own state transaction (the local system).
    InTransaction,
    /// With compare-and-swap on a remote.
    Remote(Arc<dyn SharedState>),
}

impl fmt::Debug for SharedWrites {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SharedWrites::InTransaction => f.write_str("InTransaction"),
            SharedWrites::Remote(_) => f.write_str("Remote"),
        }
    }
}

/// One record as read, with the version a write must name to replace it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Versioned {
    pub version: String,
    pub body: String,
}

/// The records of one fresh read; a key that is absent has no record.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fresh {
    pub records: HashMap<RecordKey, Versioned>,
}

impl Fresh {
    pub fn get(&self, key: &RecordKey) -> Option<&Versioned> {
        self.records.get(key)
    }

    /// The version of `key`, `None` when it is absent: what a write expects.
    pub fn version(&self, key: &RecordKey) -> Option<String> {
        self.get(key).map(|record| record.version.clone())
    }
}

/// One write of a swap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordWrite {
    pub key: RecordKey,
    /// The version the record must have, `None` meaning it must be absent.
    pub expected: Option<String>,
    /// The new body, `None` to delete the record.
    pub body: Option<String>,
}

/// A swap that won: the new version of each written record (`None` for a deleted one).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Swapped {
    pub versions: Vec<(RecordKey, Option<String>)>,
}

/// Entries added to an engine's ledger in one write, oldest first. Each entry is its own ledger
/// commit, so readers see the same rows whether they came in one append or many.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LedgerAppend {
    pub engine: EngineId,
    pub entries: Vec<String>,
}

/// The ledgers of every engine as one read of the remote found them ([`SharedState::read_ledgers`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LedgerRead {
    /// Each engine with a ledger ref and the entries written since the read's `since`, oldest
    /// first, sorted by engine.
    pub engines: Vec<(EngineId, Vec<String>)>,
    /// When the remote was read, `None` when nothing was read.
    pub at: Option<UnixSeconds>,
    /// The committer time of the newest ledger entry seen, `None` when there was none.
    pub newest_commit: Option<UnixSeconds>,
}

/// What to write after a fresh read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Writes(Vec<RecordWrite>),
    /// Nothing to write; stop without writing.
    GiveUp,
}

/// Why a write of the shared state failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StateError {
    /// Another engine kept winning the swap. A single lost swap answers `attempts: 1`.
    #[error(
        "state contention: another bongos kept changing the shared state, gave up after {attempts} tries"
    )]
    Contention { attempts: u32 },
    /// The authority was handed over since this engine opened it.
    #[error(
        "the authority of this project was handed over (handoff {theirs}, this bongos has {ours}); reopen the project"
    )]
    HandedOver { ours: u64, theirs: u64 },
    #[error(
        "the project's state was written by a newer bongos (schema {found}; this bongos knows schema {known}); install a newer release"
    )]
    SchemaTooNew { found: u32, known: u32 },
    #[error("the remote cannot be reached: {0}")]
    RemoteUnreachable(String),
    #[error(
        "the remote refused access (a read or a write; with no git credential for it, a fetch is denied too): {0}"
    )]
    Denied(String),
    /// The remote holds no shared state (no meta record) for the handoff this engine has.
    #[error("the project has no remote state at this handoff")]
    NoRemoteState,
    /// The shared state was stopped (for a handoff) at `commit`; nothing more is written.
    #[error("the shared state was stopped at commit {commit} and takes no more writes")]
    Stopped { commit: String },
}

/// The shared state of a remote authority.
pub trait SharedState: Send + Sync + 'static {
    /// Reads `keys` from the remote itself, never from a cache.
    fn read_fresh(&self, keys: &[RecordKey]) -> Task<Result<Fresh>>;

    /// Applies all `writes` as one atomic change, or none of them when any record's version is
    /// not the expected one (`StateError::Contention { attempts: 1 }`).
    fn swap(&self, writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>>;

    /// Adds an entry to an engine's ledger.
    fn append(&self, append: LedgerAppend) -> Task<Result<(), StateError>>;

    /// Every engine with a ledger ref (`ledger/<engine id>`), with when it last wrote that ref
    /// (`None` when the time cannot be read), so a claim can be shown with its engine's last
    /// write. Reads only; a state that keeps no ledgers answers none.
    fn ledger_writes(&self) -> Task<Result<Vec<(EngineId, Option<UnixSeconds>)>, StateError>> {
        Task::ready(Ok(Vec::new()))
    }

    /// The entries of every engine's ledger written at or after `since` (committer time), from
    /// one read of the remote. Reads only and keeps nothing; an entry appended while it reads
    /// shows in the next read. A state that keeps no ledgers answers an empty read with `at:
    /// None`.
    fn read_ledgers(&self, _since: UnixSeconds) -> Task<Result<LedgerRead, StateError>> {
        Task::ready(Ok(LedgerRead::default()))
    }

    /// The keys of every record of `kind` the remote held at the last fetch, in ref order. A
    /// record written only on this machine is not listed. A state that keeps no such records
    /// answers none.
    fn list(&self, _kind: RecordKind) -> Task<Result<Vec<RecordKey>>> {
        Task::ready(Ok(Vec::new()))
    }

    /// Like [`SharedState::swap`], but may also delete another engine's lane record: only a
    /// GitHub-hosted engine's (id starting with `hosted-`), and only together with a rewrite of
    /// the task record that lane record names, all in one atomic change. A state that allows no
    /// such writes refuses with `StateError::Denied`.
    fn cede(&self, _writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>> {
        Task::ready(Err(StateError::Denied(
            "this shared state cedes no lanes".to_string(),
        )))
    }

    /// Whether this engine's write budget for the minute is spent, so a write that should be
    /// skipped (never queued) when the budget is spent is not started. A state with no budget
    /// answers `false`.
    fn write_budget_spent(&self) -> bool {
        false
    }
}

/// How a finished change reaches main.
#[derive(Clone)]
pub enum LandingRoute {
    /// Through this engine's landing queue.
    LocalQueue,
    /// Through the remote.
    Remote(Arc<dyn RemoteLanding>),
}

impl fmt::Debug for LandingRoute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LandingRoute::LocalQueue => f.write_str("LocalQueue"),
            LandingRoute::Remote(_) => f.write_str("Remote"),
        }
    }
}

impl LandingRoute {
    /// The token that lets a landing write the remote main, only when the route is remote.
    pub fn remote_main(&self) -> Option<RemoteMain> {
        match self {
            LandingRoute::LocalQueue => None,
            LandingRoute::Remote(_) => Some(RemoteMain { _sealed: () }),
        }
    }
}

/// Proof that the authority answered that main lives on the remote. It has no public
/// constructor: the only way to get one is [`LandingRoute::remote_main`].
#[derive(Debug)]
pub struct RemoteMain {
    _sealed: (),
}

/// What a landing on a remote main needs from the authority: the shared `landing` lock, a fresh
/// fetch of the remote main and the task refs, and a push of the main under a lease. The landing
/// itself (rebase, checks, state, local main) is the project's; see `landing.rs`.
pub trait RemoteLanding: Send + Sync + 'static {
    /// Takes the shared `landing` lock for this engine, waiting up to `limit` while another
    /// engine holds it (expired or not: only a break removes another engine's lock).
    fn lock(&self, main: &RemoteMain, limit: Duration) -> Task<Result<RemoteLock, StateError>>;

    /// Fetches the remote main and the task refs into the project's repository.
    fn fetch(&self, main: &RemoteMain) -> Task<Result<FetchedMain, StateError>>;

    /// Moves the remote main to `commit`, only while it still is `expected` (`None`: the remote
    /// has no main). A remote main that moved meanwhile answers `StateError::Contention`.
    fn push(
        &self,
        main: &RemoteMain,
        commit: &str,
        expected: Option<&str>,
    ) -> Task<Result<(), StateError>>;

    /// How often a landing whose lease was lost runs again from the fetch.
    fn retry(&self) -> RetryPolicy;

    /// Resolves once the pause before try `retries + 1` has passed.
    fn pause(&self, retries: u32) -> Task<()>;

    /// Whether this landing sends a change as a pull request ([`Self::push_request_branch`], then
    /// [`Self::send_request`]) instead of pushing the remote main. The change then lands once the
    /// fetched remote main, adopted here, holds its commit.
    fn sends_requests(&self) -> bool {
        false
    }

    /// The commit the remote branch `branch` holds now (`None`: the remote has no such branch).
    fn request_branch_value(
        &self,
        _main: &RemoteMain,
        _branch: &str,
    ) -> Task<Result<Option<String>, StateError>> {
        Task::ready(Err(StateError::Denied(
            "this landing sends no pull requests".to_string(),
        )))
    }

    /// Moves the remote branch `branch` to `commit`, leased on `expected`: what the remote holds
    /// it as (`None`: the remote has no such branch yet). A branch moved by anyone else since is
    /// a lost lease.
    fn push_request_branch(
        &self,
        _main: &RemoteMain,
        _branch: &str,
        _commit: &str,
        _expected: Option<&str>,
    ) -> Task<Result<(), StateError>> {
        Task::ready(Err(StateError::Denied(
            "this landing sends no pull requests".to_string(),
        )))
    }

    /// Opens a pull request for the pushed branch of `request`, or answers the one already open
    /// for that branch.
    fn send_request(
        &self,
        _main: &RemoteMain,
        _request: RequestToSend,
    ) -> Task<Result<SentRequest, StateError>> {
        Task::ready(Err(StateError::Denied(
            "this landing sends no pull requests".to_string(),
        )))
    }

    /// The merge of the pull request `number` when the forge reports it merged, however it was
    /// merged (a squash or rebase merge leaves the sent commit off main). `None` when it is open
    /// or closed unmerged, and from a landing that sends no requests.
    fn request_merged(
        &self,
        _main: &RemoteMain,
        _number: u64,
    ) -> Task<Result<Option<MergedRequest>, StateError>> {
        Task::ready(Ok(None))
    }
}

/// A pull request the forge reports merged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergedRequest {
    /// The commit the merge put on the base branch (the merge commit, the squashed commit or the
    /// last rebased commit), when the forge names it.
    pub commit: Option<String>,
}

/// A change to send as a pull request from its pushed branch `branch`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestToSend {
    pub change_id: String,
    pub branch: String,
    pub title: String,
    pub body: String,
}

/// The pull request a change was sent as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SentRequest {
    pub number: u64,
}

/// What taking the shared `landing` lock came to.
pub enum RemoteLock {
    /// This engine holds it until the guard is released or dropped.
    Taken(RemoteLockGuard),
    /// Another engine held it for the whole wait.
    HeldBy(EngineId),
}

/// The shared `landing` lock while this engine holds it. [`RemoteLockGuard::release`] lets it go;
/// a guard dropped without a release lets it go in the background, so no exit path keeps it.
pub struct RemoteLockGuard {
    release: Option<Box<dyn FnOnce() -> Task<()> + Send>>,
}

impl RemoteLockGuard {
    /// A guard whose `release` lets the lock go; the task it answers tries again and reports its
    /// own failure (the lock then stays held, as expiry never frees it).
    pub fn new(release: impl FnOnce() -> Task<()> + Send + 'static) -> Self {
        RemoteLockGuard {
            release: Some(Box::new(release)),
        }
    }

    /// Lets the lock go and waits until that is done.
    pub async fn release(mut self) {
        if let Some(release) = self.release.take() {
            release().await;
        }
    }
}

impl Drop for RemoteLockGuard {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release().detach();
        }
    }
}

/// The remote main and the task refs as one fetch found them.
pub struct FetchedMain {
    /// The commit of the remote main, `None` when the remote has no main yet.
    pub main: Option<String>,
    /// What the fetched task refs say is started, for the landing checks.
    pub live: Arc<dyn LiveSource>,
}

/// Locks shared between engines.
pub trait SharedLocks: Send + Sync + 'static {
    fn take(&self, name: &str, purpose: &str) -> Task<Result<LockRecord, StateError>>;
    fn renew(&self, name: &str) -> Task<Result<(), StateError>>;
    fn release(&self, name: &str) -> Task<Result<(), StateError>>;
    /// Breaks the lock `name`, only if it is still the one `seen`.
    fn break_lock(&self, name: &str, seen: &LockRecord) -> Task<Result<(), StateError>>;
    fn list(&self) -> Task<Result<Vec<(String, LockRecord)>, StateError>>;
    /// The locks this reader judges expired (from its own first sight of each lock commit), with
    /// the record each holds. By default none: a store that cannot judge expiry breaks nothing.
    fn expired(&self) -> Task<Result<Vec<(String, LockRecord)>, StateError>> {
        Task::ready(Ok(Vec::new()))
    }
}

/// What a factory gets to open a system for a project.
#[derive(Clone)]
pub struct AuthorityOpen {
    pub repo: ProjectRepo,
    pub engine: EngineId,
    pub record: AuthorityRecord,
    pub settings: AuthoritySettings,
    /// The project's retry policy ([`ProjectRepo::retry_policy`] over the settings' default).
    pub retry: RetryPolicy,
}

pub type AuthorityFactory =
    Arc<dyn Fn(AuthorityOpen) -> Result<Arc<dyn AuthoritySystem>> + Send + Sync>;

/// The authority systems this bongos knows, by name. `local` is always known and never
/// registered.
pub struct AuthoritySystems {
    systems: Mutex<Vec<(String, AuthorityFactory)>>,
}

static GLOBAL_SYSTEMS: AuthoritySystems = AuthoritySystems::new();

impl Default for AuthoritySystems {
    fn default() -> Self {
        Self::new()
    }
}

impl AuthoritySystems {
    pub const fn new() -> Self {
        Self {
            systems: Mutex::new(Vec::new()),
        }
    }

    pub fn global() -> &'static Self {
        &GLOBAL_SYSTEMS
    }

    /// Removes the system `name`; projects that name it then refuse to open.
    pub fn unregister(&self, name: &str) {
        self.systems.lock().retain(|(known, _)| known != name);
    }

    /// Adds the system `name`, unless one with its name is registered already.
    pub fn register(&self, name: &str, factory: AuthorityFactory) {
        let mut systems = self.systems.lock();
        if name == LOCAL || systems.iter().any(|(known, _)| known == name) {
            return;
        }
        systems.push((name.to_string(), factory));
    }

    pub fn factory(&self, name: &str) -> Option<AuthorityFactory> {
        self.systems
            .lock()
            .iter()
            .find(|(known, _)| known == name)
            .map(|(_, factory)| factory.clone())
    }

    /// The registered names; `local` is not among them.
    pub fn names(&self) -> Vec<String> {
        self.systems
            .lock()
            .iter()
            .map(|(name, _)| name.clone())
            .collect()
    }
}

/// Runs after each successful refresh of a system.
pub trait AfterRefresh: Send + Sync + 'static {
    fn name(&self) -> &str;
    fn after_refresh(&self, project_id: &str, report: &RefreshReport);
}

pub struct AfterRefreshHooks {
    hooks: Mutex<Vec<Arc<dyn AfterRefresh>>>,
}

static GLOBAL_AFTER_REFRESH: AfterRefreshHooks = AfterRefreshHooks::new();

impl Default for AfterRefreshHooks {
    fn default() -> Self {
        Self::new()
    }
}

impl AfterRefreshHooks {
    pub const fn new() -> Self {
        Self {
            hooks: Mutex::new(Vec::new()),
        }
    }

    pub fn global() -> &'static Self {
        &GLOBAL_AFTER_REFRESH
    }

    pub fn register(&self, hook: Arc<dyn AfterRefresh>) {
        self.hooks.lock().push(hook);
    }

    pub fn all(&self) -> Vec<Arc<dyn AfterRefresh>> {
        self.hooks.lock().clone()
    }
}

/// Waits between tries of [`swap_with_retry`]. Injected so tests never sleep.
pub trait RetryWaiter: Send + Sync {
    /// A number from 0.0 to 1.0 that scales the next delay (full jitter).
    fn jitter(&self) -> f64;
    /// Resolves once `delay` has passed.
    fn wait(&self, delay: Duration) -> Task<()>;
}

/// The result of a [`swap_with_retry`] that did not fail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SwapOutcome {
    Written(Swapped),
    /// `decide` gave up; nothing was written.
    GaveUp,
}

/// Reads `keys` fresh, asks `decide` what to write, and swaps. When the swap is lost to another
/// engine it waits (`policy`'s delay through `waiter`), reads again and decides again from the
/// new read, up to `policy.max` retries; then it answers `StateError::Contention` with the
/// number of tries. A read that meets contention (a ref git could not lock while another writer
/// held it) is tried again the same way. Any other error ends it at once.
pub async fn swap_with_retry(
    state: &dyn SharedState,
    keys: &[RecordKey],
    mut decide: impl FnMut(&Fresh) -> Decision,
    policy: RetryPolicy,
    waiter: &dyn RetryWaiter,
) -> Result<SwapOutcome, StateError> {
    let mut retries = 0u32;
    loop {
        let swapped = match state.read_fresh(keys).await.map_err(state_error) {
            Ok(fresh) => match decide(&fresh) {
                Decision::GiveUp => return Ok(SwapOutcome::GaveUp),
                Decision::Writes(writes) => state.swap(writes).await,
            },
            Err(error @ StateError::Contention { .. }) => Err(error),
            Err(error) => return Err(error),
        };
        match swapped {
            Ok(swapped) => return Ok(SwapOutcome::Written(swapped)),
            Err(StateError::Contention { .. }) => {
                if policy.exhausted(retries) {
                    return Err(StateError::Contention {
                        attempts: retries.saturating_add(1),
                    });
                }
                waiter.wait(policy.delay(retries, waiter.jitter())).await;
                retries += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

fn state_error(error: anyhow::Error) -> StateError {
    match error.downcast::<StateError>() {
        Ok(error) => error,
        Err(error) => StateError::RemoteUnreachable(format!("{error:#}")),
    }
}

/// The system of a project with no remote authority: shared state is written in the project's
/// own transaction and changes land through this engine's queue.
pub struct LocalAuthority {
    engine: EngineId,
    record: AuthorityRecord,
}

impl LocalAuthority {
    pub fn new(engine: EngineId, record: AuthorityRecord) -> Self {
        Self { engine, record }
    }
}

impl AuthoritySystem for LocalAuthority {
    fn engine_id(&self) -> &EngineId {
        &self.engine
    }

    fn record(&self) -> &AuthorityRecord {
        &self.record
    }

    fn sentence(&self) -> String {
        "This project's shared state lives on this machine, and changes land through its own queue."
            .to_string()
    }

    fn shared(&self) -> SharedWrites {
        SharedWrites::InTransaction
    }

    fn landing(&self) -> LandingRoute {
        LandingRoute::LocalQueue
    }

    fn locks(&self) -> Option<Arc<dyn SharedLocks>> {
        None
    }

    fn provenance(&self, _namespace: &str) -> Provenance {
        Provenance::Live
    }

    fn approvals_here(&self) -> bool {
        true
    }

    fn readiness(&self, _env: &EngineEnvironment) -> Task<Vec<Missing>> {
        Task::ready(Vec::new())
    }

    fn refresh(&self) -> Task<Result<RefreshReport>> {
        Task::ready(Ok(RefreshReport::default()))
    }

    fn handoff(&self) -> Arc<dyn HandoffSide> {
        Arc::new(LocalHandoff {
            handoff: self.record.handoff,
        })
    }
}

/// The local system keeps its state in the project's own store, so it exports nothing and
/// refuses records it would have nowhere to put.
struct LocalHandoff {
    handoff: u64,
}

impl HandoffSide for LocalHandoff {
    fn export(&self) -> Task<Result<HandoffBundle>> {
        Task::ready(Ok(HandoffBundle {
            handoff: self.handoff,
            records: Vec::new(),
        }))
    }

    fn import(&self, bundle: HandoffBundle) -> Task<Result<()>> {
        if bundle.records.is_empty() {
            Task::ready(Ok(()))
        } else {
            Task::ready(Err(anyhow!(
                "the local authority keeps its state in the project's own store and cannot import {} remote records",
                bundle.records.len()
            )))
        }
    }
}

/// A handle on a project that does not keep its landing machinery alive: what the project's own
/// authority system may keep (an [`AfterRefresh`] hook of its cache, say) without holding the
/// project open after its last [`ProjectRepo`] is dropped.
#[derive(Clone)]
pub struct WeakProjectRepo {
    location: crate::Location,
    git: crate::Git,
    state: Option<crate::StateHandle>,
    engine: std::sync::Weak<crate::landing_queue::Engine>,
    sink: Arc<parking_lot::RwLock<Option<Arc<dyn crate::StateSink>>>>,
}

impl WeakProjectRepo {
    /// The project, while a [`ProjectRepo`] of it is still alive.
    pub fn upgrade(&self) -> Option<ProjectRepo> {
        Some(ProjectRepo {
            location: self.location.clone(),
            git: self.git.clone(),
            state: self.state.clone(),
            engine: self.engine.upgrade()?,
            sink: self.sink.clone(),
        })
    }
}

impl ProjectRepo {
    /// A handle on the project that does not keep it alive.
    pub fn downgrade(&self) -> WeakProjectRepo {
        WeakProjectRepo {
            location: self.location.clone(),
            git: self.git.clone(),
            state: self.state.clone(),
            engine: Arc::downgrade(&self.engine),
            sink: self.sink.clone(),
        }
    }

    /// The `[authority]` table of the verified definitions; the default (local) when the
    /// project file has none.
    pub fn authority_record(&self) -> Result<AuthorityRecord> {
        let writer = self.writer_or_error()?;
        authority_of(&writer.definitions())
    }
}

/// The `[authority]` table of `definitions`; the default (local) when the project file has none.
pub(crate) fn authority_of(definitions: &DefinitionTree) -> Result<AuthorityRecord> {
    let Some(project) = definitions.project.as_ref() else {
        return Ok(AuthorityRecord::default());
    };
    match project.extra.get(AUTHORITY_NAMESPACE) {
        None => Ok(AuthorityRecord::default()),
        Some(toml::Value::Table(table)) => {
            AuthorityRecord::from_table(table).map_err(|error| anyhow!("{error}"))
        }
        Some(_) => bail!("the authority key `authority` must be a table"),
    }
}

impl ProjectRepo {
    /// The authority system of this project, for the engine `engine`, from the systems this
    /// bongos registered.
    pub fn authority(
        &self,
        engine: EngineId,
        settings: &AuthoritySettings,
    ) -> Result<Arc<dyn AuthoritySystem>> {
        self.authority_with(engine, settings, AuthoritySystems::global())
    }

    /// [`Self::authority`] with `systems`. An unknown system is refused, and so is any system
    /// but `local` while `settings` turn project authority off. The system opened is kept for
    /// the project (see [`Self::opened_authority`]); while the definitions and the engine stay
    /// the same and the system is still allowed, a later call answers that one (given the
    /// current `settings`) instead of opening another. A kept system that is no longer allowed
    /// is let go.
    pub fn authority_with(
        &self,
        engine: EngineId,
        settings: &AuthoritySettings,
        systems: &AuthoritySystems,
    ) -> Result<Arc<dyn AuthoritySystem>> {
        let record = self.authority_record()?;
        let factory = if record.system == LOCAL {
            None
        } else {
            let known = systems.factory(&record.system);
            let factory = known.clone().filter(|_| settings.enabled);
            if factory.is_none() {
                let mut opened = self.engine.authority.lock();
                let let_go = if opened
                    .as_ref()
                    .is_some_and(|opened| opened.record().system == record.system)
                {
                    opened.take()
                } else {
                    None
                };
                drop(opened);
                // Dropped outside the lock: a system may tell its activity sources to release.
                if let_go.is_some() {
                    drop(let_go);
                    AuthorityDroppedHooks::global().run(&self.location.id);
                }
                if known.is_some() {
                    bail!(
                        "project authority is off (`project_authority.enabled`), so this \
                         project's authority system `{}` is not used",
                        record.system
                    );
                }
                bail!(
                    "this project's authority system `{}` is not known to this bongos",
                    record.system
                );
            }
            factory
        };
        if let Some(opened) = self.opened_authority()
            && *opened.record() == record
            && *opened.engine_id() == engine
        {
            opened.settings_changed(settings);
            return Ok(opened);
        }
        let system: Arc<dyn AuthoritySystem> = match factory {
            None => Arc::new(LocalAuthority::new(engine, record)),
            Some(factory) => {
                let retry = self.retry_policy(&settings.retry_default);
                factory(AuthorityOpen {
                    repo: self.clone(),
                    engine,
                    record,
                    settings: settings.clone(),
                    retry,
                })?
            }
        };
        self.use_authority(system.clone());
        Ok(system)
    }

    /// Makes `system` the project's opened authority system.
    pub fn use_authority(&self, system: Arc<dyn AuthoritySystem>) {
        let replaced = self.engine.authority.lock().replace(system);
        // Dropped outside the lock: a system may tell its activity sources to release.
        let replaced_one = replaced.is_some();
        drop(replaced);
        if replaced_one {
            AuthorityDroppedHooks::global().run(&self.location.id);
        }
    }

    /// The authority system last opened for this project, `None` before one was.
    pub fn opened_authority(&self) -> Option<Arc<dyn AuthoritySystem>> {
        self.engine.authority.lock().clone()
    }

    /// The line a run-state view of the project shows about where its values come from, as of
    /// `now` (unix seconds), by the authority system opened for it: `None` under local authority
    /// and before a system is opened, so nothing is added there. The freshness is that of the
    /// cache's `queues` namespace, the one every refresh fetches.
    ///
    /// A project handle that does not hold the writer (a client window) opens no system; it says
    /// what the engine host published ([`Self::publish_source_facts`]).
    pub fn source_note(&self, now: UnixSeconds) -> Option<String> {
        let Some(system) = self.opened_authority() else {
            let facts = self.published_source_facts()?;
            return bongos_project_repo_model::authority::source_note(
                &facts.provenance(),
                facts.unreachable(),
                now,
            );
        };
        bongos_project_repo_model::authority::source_note(
            &system.provenance(RUN_STATE_NAMESPACE),
            system.remote_unreachable(),
            now,
        )
    }

    /// The provenance and connection facts of the opened system as they are now, `None` under
    /// local authority and before a system is opened.
    fn current_source_facts(&self) -> Option<SourceFacts> {
        let system = self.opened_authority()?;
        SourceFacts::of(
            &system.provenance(RUN_STATE_NAMESPACE),
            system.remote_unreachable(),
        )
    }

    /// Writes the facts a client window words its source note from (see [`Self::source_note`]) to
    /// the shared state when they changed since the last publish, and removes them when the
    /// system is local or none is open. The engine host calls this as its cache refreshes and its
    /// connection changes. Answers whether anything was written.
    pub fn publish_source_facts(&self) -> Result<bool> {
        let writer = self.writer_or_error()?;
        let facts = self.current_source_facts();
        let stored = self.read_source_facts_record()?;
        let wanted = facts
            .as_ref()
            .map(toml::Value::try_from)
            .transpose()
            .context("serializing the source facts")?;
        if stored == wanted {
            return Ok(false);
        }
        writer.transact(|tx| {
            let mut kv = tx.authority_kv();
            match wanted {
                Some(value) => kv.put(SOURCE_FACTS_KEY, value),
                None => kv.delete(SOURCE_FACTS_KEY),
            }
        })?;
        Ok(true)
    }

    fn read_source_facts_record(&self) -> Result<Option<toml::Value>> {
        let Some(state) = self.state.as_ref() else {
            return Ok(None);
        };
        state.read(|read| read.kv(AUTHORITY_NAMESPACE).get(SOURCE_FACTS_KEY))
    }

    /// The facts the engine host published, for a handle that holds no writer; `None` for one
    /// that does (it has the system itself) and when nothing was published.
    fn published_source_facts(&self) -> Option<SourceFacts> {
        if self.state.as_ref()?.writer().is_some() {
            return None;
        }
        let value = self.read_source_facts_record().ok()??;
        value.try_into::<SourceFacts>().ok()
    }

    /// Whether the project's state is backed up by snapshots, as its authority system says.
    /// Before a system is opened, only a project whose system would open (one this bongos
    /// registered, while project authority is on in its land options) keeps its state in its
    /// remote's refs, so it says what an opened remote system says ([`REMOTE_REFS_BACKUP_OFF`]).
    /// Any other (under the local system, under a system that would be refused, or whose
    /// definitions cannot be read here) is backed up by snapshots.
    pub fn backup_mode(&self) -> BackupMode {
        self.backup_mode_with(AuthoritySystems::global())
    }

    /// [`Self::backup_mode`] with `systems`.
    pub fn backup_mode_with(&self, systems: &AuthoritySystems) -> BackupMode {
        if let Some(system) = self.opened_authority() {
            return system.backup();
        }
        match self.authority_record() {
            Ok(record)
                if record.system != LOCAL
                    && self.land_options().authority_enabled
                    && systems.factory(&record.system).is_some() =>
            {
                BackupMode::Off {
                    sentence: REMOTE_REFS_BACKUP_OFF.to_string(),
                }
            }
            _ => BackupMode::Snapshots,
        }
    }

    /// Whether the backup timer may snapshot and push.
    pub(crate) fn backups_by_snapshot(&self) -> bool {
        self.backup_mode() == BackupMode::Snapshots
    }

    /// Restores the whole state from the remote of the project's authority system, opening the
    /// system for `engine` first (see [`Self::authority`]) when nothing opened it yet; `None`
    /// when the system restores from snapshots (see [`Self::restore`]).
    pub async fn restore_from_authority(
        &self,
        engine: EngineId,
        settings: &AuthoritySettings,
    ) -> Result<Option<RemoteRestore>> {
        self.restore_from_authority_with(engine, settings, AuthoritySystems::global())
            .await
    }

    /// [`Self::restore_from_authority`] by the system this process already opened, as the host
    /// of the project runs a window's restore; `None` when no system is open or the open one
    /// restores from snapshots.
    pub async fn restore_from_opened_authority(&self) -> Result<Option<RemoteRestore>> {
        let Some(system) = self.opened_authority() else {
            return Ok(None);
        };
        let Some(restore) = system.restore_from_remote() else {
            return Ok(None);
        };
        restore.await.map(Some)
    }

    /// Reads `keys` fresh, for a watcher: under a system that writes the shared state on a
    /// remote ([`SharedWrites::Remote`]) from that remote through [`SharedState::read_fresh`];
    /// under one that writes it in the project's own transaction ([`SharedWrites::InTransaction`])
    /// from `state.db`, where each record is the string at [`local_record_key`] in the
    /// [`AUTHORITY_NAMESPACE`] and its version is the state's generation. The system is the one
    /// opened for the project; before one is, only a project under the local system reads (from
    /// `state.db`), and any other is refused, so a remote record is never read from a cache.
    pub async fn read_fresh(&self, keys: &[RecordKey]) -> Result<Fresh> {
        let shared = match self.opened_authority() {
            Some(system) => system.shared(),
            None => {
                let record = self.authority_record()?;
                if record.system != LOCAL {
                    bail!(
                        "this project's authority system `{}` is not open, so its shared state \
                         cannot be read fresh",
                        record.system
                    );
                }
                SharedWrites::InTransaction
            }
        };
        match shared {
            SharedWrites::Remote(state) => state.read_fresh(keys).await,
            SharedWrites::InTransaction => self.read_local_records(keys),
        }
    }

    /// The records of `keys` as `state.db` holds them (see [`Self::read_fresh`]).
    fn read_local_records(&self, keys: &[RecordKey]) -> Result<Fresh> {
        let Some(state) = self.state.as_ref() else {
            bail!("the state store of {} is not open", self.location.id);
        };
        state.read(|read| {
            let version = read.generation()?.to_string();
            let kv = read.kv(AUTHORITY_NAMESPACE);
            let mut records = HashMap::new();
            for key in keys {
                let Some(value) = kv.get(&local_record_key(key))? else {
                    continue;
                };
                let body = match value {
                    toml::Value::String(body) => body,
                    other => other.to_string(),
                };
                records.insert(
                    key.clone(),
                    Versioned {
                        version: version.clone(),
                        body,
                    },
                );
            }
            Ok(Fresh { records })
        })
    }

    /// [`Self::restore_from_authority`] with `systems`.
    pub async fn restore_from_authority_with(
        &self,
        engine: EngineId,
        settings: &AuthoritySettings,
        systems: &AuthoritySystems,
    ) -> Result<Option<RemoteRestore>> {
        let system = self.authority_with(engine, settings, systems)?;
        let Some(restore) = system.restore_from_remote() else {
            return Ok(None);
        };
        restore.await.map(Some)
    }
}
