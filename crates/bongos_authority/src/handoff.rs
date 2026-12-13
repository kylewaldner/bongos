//! The handoff of a project's authority from this machine (`local`) to `github`.
//!
//! A person hands a project over from a window. [`plan`] says what will happen and changes
//! nothing; [`hand_over_to_github`] does it, in this order:
//!
//! 1. refuses while the project is not under the `local` authority, or while any lane runs a
//!    job ([`ActivityProbe`]); the refusal names each lane and where it runs;
//! 2. holds new work in every activity source ([`hold_new_work`]), counted with the holds of the
//!    connection controllers, and takes the `handoff` lock on the remote. A leftover `handoff`
//!    lock of this engine is taken again; another engine's is refused naming it and its age;
//! 3. writes every record of the local state at handoff N+1 (queue items, inbox notes, pool
//!    state, the ledger, the meta record) in one atomic push. A record not on the remote is
//!    leased absent, one found there (a leftover of an earlier attempt at N+1, or a record of an
//!    older handoff) is leased at what it holds and replaced, and a leftover N+1 record the
//!    local state no longer has is deleted under its lease, so a rerun replaces what a failed
//!    attempt wrote. Claims are ceded: no task or lane claim is exported, so no lane owner is
//!    carried over and every task is free to claim under the new authority;
//! 4. lands the definitions change `[authority] system = "github", handoff = N+1, remote = ...`
//!    through the local landing path, as the person, from a working copy whose own commit
//!    carries `Bongos-Handoff: N+1` (the `protected-changes` check reads the trailer from the
//!    working copy's commits, not from the landed commit, whose message is stripped of
//!    trailers); pushes main to the remote; records the handoff ref `state/v1/handoff/<N+1>`
//!    pointing at the landed commit; then reopens this machine as a participant of the new
//!    authority;
//! 5. releases the lock and the hold on every path, an error included.
//!
//! A remote that cannot be reached during the export ends the handoff with the local authority
//! in force: nothing was written, and the hold and the lock are released. A crash between the
//! export and the landing leaves the local authority in force too, with the N+1 records on the
//! remote, which no engine reads (the definitions still name N); the next attempt takes its own
//! leftover lock again and replaces them. Two handoffs at once: the `handoff` lock lets one
//! through, and one that runs after it finds the handoff ref of N+1 on the remote (or a remote
//! main that moved past its own) and is refused.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_project_repo::{
    ActivitySource, AuthoritySettings, AuthoritySystems, Git, Identity, LandMode, LandRequest,
    LandingResult, LandingRoute, MAIN_BRANCH, ProjectRepo, PushFailure, RefSwap, RetryWaiter,
    StateError, StateWriter,
};
use bongos_project_repo_model::ChangeMeta;
use bongos_project_repo_model::authority::{
    AuthorityRecord, EngineId, GITHUB, HANDOFF_TRAILER, LOCAL, LandingPath, RecordKey,
    RetryPolicy,
};
use bongos_work_model::commands::Context as WorkContext;
use chrono::{DateTime, Utc};
use gpui::BackgroundExecutor;

use crate::cache::{KindRoute, RecordRoute};
use crate::connection::hold_new_work;
use crate::flip::record_handoff_ref;
use crate::github::{DEFAULT_LOCK_EXPIRY_SECONDS, ExecutorRetryWaiter};
use crate::locks::{LockClock, RemoteLocks, SystemClock};
use crate::store::{DEFAULT_NETWORK_TIMEOUT, RemoteConfig, RemoteRefs, RemoteStore};

/// The name of the lock a handoff holds on the remote.
pub const HANDOFF_LOCK: &str = "handoff";

/// The subject of the definitions change a handoff lands.
pub const HANDOFF_SUBJECT: &str = "hand the authority over to github";

/// What runs in the project now: one line per lane (or run) with a job, naming it and where it
/// runs. Injected so tests use fakes; [`RepoActivity`] asks the project's activity sources.
pub trait ActivityProbe: Send + Sync + 'static {
    fn running(&self) -> Vec<String>;
}

/// The activity of a project, as its activity sources report it ([`ProjectRepo::activity`]).
pub struct RepoActivity(pub ProjectRepo);

impl ActivityProbe for RepoActivity {
    fn running(&self) -> Vec<String> {
        self.0.activity()
    }
}

/// The local state a handoff exports: each record and its body, and the entries of this
/// engine's ledger, oldest first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalState {
    pub records: Vec<(RecordKey, String)>,
    pub ledger: Vec<String>,
}

/// Reads the local state a handoff exports. Injected so tests use fakes; [`ExporterState`]
/// reads it through the project's state exporters.
pub trait LocalStateSource: Send + Sync + 'static {
    fn read(&self) -> Result<LocalState>;
}

/// The local state as the project's state exporters write it, mapped back to records through a
/// [`RecordRoute`] (the [`KindRoute`] by default, the route the cache imports records by): an
/// exporter of a namespace the route has gives a record for each file the route would import.
pub struct ExporterState {
    pub repo: ProjectRepo,
    pub route: Arc<dyn RecordRoute>,
}

impl ExporterState {
    pub fn new(repo: ProjectRepo) -> Self {
        ExporterState {
            repo,
            route: Arc::new(KindRoute),
        }
    }
}

impl LocalStateSource for ExporterState {
    fn read(&self) -> Result<LocalState> {
        let namespaces = self.route.namespaces();
        let state = self
            .repo
            .state()
            .ok_or_else(|| anyhow!("the project has no state store"))?;
        let mut records = Vec::new();
        for exporter in self.repo.exporters() {
            let namespace = exporter.namespace().to_string();
            if !namespaces.contains(&namespace) {
                continue;
            }
            let files = state
                .read(|read| exporter.export(read))
                .with_context(|| format!("reading the local {namespace}"))?;
            for (path, body) in files {
                match record_of(self.route.as_ref(), &namespace, path.as_unix_str()) {
                    Some(key) => records.push((key, body)),
                    None => log::warn!(
                        "the local {namespace} file {} is not a record of the shared state",
                        path.as_unix_str()
                    ),
                }
            }
        }
        Ok(LocalState {
            records,
            ledger: Vec::new(),
        })
    }
}

/// The record `route` imports from the file `path` of `namespace`: the inverse of the route.
fn record_of(route: &dyn RecordRoute, namespace: &str, path: &str) -> Option<RecordKey> {
    let name = path
        .strip_prefix(&format!("{namespace}/"))?
        .strip_suffix(".toml")?;
    let candidates = match namespace {
        "lanes" => {
            let (engine, lane) = name.split_once('/')?;
            vec![RecordKey::Lane {
                engine: EngineId::new(engine).ok()?,
                lane: lane.to_string(),
            }]
        }
        _ => vec![
            RecordKey::Queue(name.to_string()),
            RecordKey::Pool(name.to_string()),
            RecordKey::Trigger(name.to_string()),
            RecordKey::Inbox(name.to_string()),
        ],
    };
    candidates.into_iter().find(|key| {
        key.clone().validated().is_ok()
            && route
                .route(key)
                .is_some_and(|(routed, file)| routed == namespace && file.as_unix_str() == path)
    })
}

/// One step of a handoff, in the order they run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffStep {
    /// Refuse while a lane runs a job.
    RefuseWhileWorkRuns,
    /// Hold new work in every activity source.
    HoldNewWork,
    /// Take the `handoff` lock on the remote.
    TakeLock,
    /// Write every record at the target handoff in one atomic push.
    Export { records: usize, ledger_entries: usize },
    /// Land the definitions change naming the github authority at the target handoff.
    LandDefinitions,
    /// Push main to the remote.
    PushMain,
    /// Record the handoff ref of the target handoff at the landed commit.
    RecordHandoff,
    /// Reopen this machine as a participant of the github authority.
    Reopen,
    /// Release the lock and the hold.
    Release,
}

/// What a handoff will do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffPlan {
    /// The steps, in order.
    pub steps: Vec<HandoffStep>,
    /// The handoff number the definitions name now.
    pub current: u64,
    /// The handoff number after the handoff: `current + 1`.
    pub target: u64,
    /// The remote the authority is handed to.
    pub remote: String,
    /// This engine.
    pub engine: EngineId,
    /// The records exported, in the order they are written.
    pub records: Vec<(RecordKey, String)>,
    /// The entries of this engine's ledger exported, oldest first.
    pub ledger: Vec<String>,
    /// The claims left behind: each task and lane claim of the local state, which is ceded.
    pub ceded: Vec<RecordKey>,
    /// The `[authority]` table the definitions change lands.
    pub authority: AuthorityRecord,
}

/// Why a handoff was refused before it changed anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffRefused {
    /// The project is not under the `local` authority.
    NotLocal { system: String },
    /// No remote was named.
    NoRemote,
    /// Lanes run jobs: one line for each, naming it and where it runs.
    WorkRunning { activity: Vec<String> },
    /// Another engine holds the `handoff` lock.
    LockHeld { holder: EngineId, age_seconds: u64 },
    /// The remote already records a handoff to `target`, or holds a newer state.
    AlreadyHandedOver { target: u64 },
    /// The remote main is not this machine's main.
    MainDiverged { local: String, remote: String },
}

impl fmt::Display for HandoffRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HandoffRefused::NotLocal { system } => write!(
                f,
                "this project's authority is `{system}`; only a project under the local \
                 authority can be handed over to github"
            ),
            HandoffRefused::NoRemote => write!(f, "name the remote to hand the authority to"),
            HandoffRefused::WorkRunning { activity } => write!(
                f,
                "lanes are in the middle of a job; let them finish or stop them first: {}",
                activity.join("; ")
            ),
            HandoffRefused::LockHeld {
                holder,
                age_seconds,
            } => write!(
                f,
                "engine {holder} is handing this project over (its handoff lock is \
                 {age_seconds} s old)"
            ),
            HandoffRefused::AlreadyHandedOver { target } => write!(
                f,
                "the remote already holds the handoff to {target}; update this checkout"
            ),
            HandoffRefused::MainDiverged { local, remote } => write!(
                f,
                "the remote main ({remote}) is not this machine's main ({local}); bring them \
                 together first"
            ),
        }
    }
}

impl std::error::Error for HandoffRefused {}

/// What a handoff works with.
#[derive(Clone)]
pub struct HandoffConfig {
    pub repo: ProjectRepo,
    /// This engine.
    pub engine: EngineId,
    /// The remote the authority is handed to (a remote name or URL).
    pub remote: String,
    pub executor: BackgroundExecutor,
    pub retry: RetryPolicy,
    pub retry_waiter: Arc<dyn RetryWaiter>,
    pub lock_clock: Arc<dyn LockClock>,
    /// How long the `handoff` lock lasts without a renewal.
    pub lock_expiry_seconds: u64,
    /// How long one push or fetch of the definitions or the handoff ref may take.
    pub network_timeout: Duration,
    /// What runs in the project.
    pub activity: Arc<dyn ActivityProbe>,
    /// The local state exported.
    pub source: Arc<dyn LocalStateSource>,
    /// The sources whose new work is held during the handoff.
    pub hold_sources: Vec<Arc<dyn ActivitySource>>,
    /// Opens the project's authority again once the definitions name github.
    pub reopen: Arc<dyn Fn(&ProjectRepo) -> Result<()> + Send + Sync>,
    #[cfg(test)]
    pub(crate) faults: HandoffFaults,
}

/// Failures a test injects into a handoff.
#[cfg(test)]
#[derive(Clone, Default)]
pub(crate) struct HandoffFaults {
    /// The export's push fails so, without reaching the remote.
    pub(crate) export: Option<PushFailure>,
    /// The process dies right after the export: nothing more runs and nothing is released.
    pub(crate) crash_after_export: bool,
}

impl HandoffConfig {
    /// A handoff of `repo` by `engine` to `remote`, with the project's activity sources and
    /// state exporters, the wall clock, the executor's timers, and a reopen through the systems
    /// this bongos registered under `settings`.
    pub fn new(
        repo: ProjectRepo,
        engine: EngineId,
        remote: impl Into<String>,
        executor: BackgroundExecutor,
        settings: AuthoritySettings,
    ) -> Self {
        let reopen_engine = engine.clone();
        HandoffConfig {
            activity: Arc::new(RepoActivity(repo.clone())),
            source: Arc::new(ExporterState::new(repo.clone())),
            hold_sources: repo.activity_sources(),
            retry: repo.retry_policy(&settings.retry_default),
            reopen: Arc::new(move |repo: &ProjectRepo| {
                repo.authority_with(reopen_engine.clone(), &settings, AuthoritySystems::global())
                    .map(|_| ())
            }),
            retry_waiter: Arc::new(ExecutorRetryWaiter(executor.clone())),
            lock_clock: Arc::new(SystemClock),
            lock_expiry_seconds: DEFAULT_LOCK_EXPIRY_SECONDS,
            network_timeout: DEFAULT_NETWORK_TIMEOUT,
            repo,
            engine,
            remote: remote.into(),
            executor,
            #[cfg(test)]
            faults: HandoffFaults::default(),
        }
    }
}

/// What a person asks for.
pub struct HandoffRequest {
    /// The person at the keyboard, who lands the definitions change.
    pub ctx: WorkContext,
    pub now: DateTime<Utc>,
    /// Only plan: write nothing, take no lock, hold nothing.
    pub dry_run: bool,
}

/// What a handoff came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffOutcome {
    /// A dry run: the plan, nothing done.
    Planned(HandoffPlan),
    /// The authority is github now, at `plan.target`, from main commit `landed`.
    HandedOver { plan: HandoffPlan, landed: String },
}

/// The claims of `records` (task and lane claims), which a handoff cedes, split from the rest.
/// The engine's own records (meta, handoff, locks, ledgers) are dropped too: the handoff writes
/// those itself.
pub(crate) fn cede_claims(
    records: Vec<(RecordKey, String)>,
) -> (Vec<(RecordKey, String)>, Vec<RecordKey>) {
    let mut kept = Vec::new();
    let mut ceded = Vec::new();
    let mut seen = HashSet::new();
    for (key, body) in records {
        match key {
            RecordKey::Task(_) | RecordKey::Lane { .. } => ceded.push(key),
            RecordKey::Meta
            | RecordKey::Handoff(_)
            | RecordKey::Lock(_)
            | RecordKey::Ledger(_) => {}
            key => {
                let Ok(key) = key.validated() else {
                    continue;
                };
                if seen.insert(key.ref_name()) {
                    kept.push((key, body));
                }
            }
        }
    }
    (kept, ceded)
}

/// The plan of a handoff of `config`'s project, read from the local definitions and state only:
/// it reaches no remote and changes nothing.
pub fn plan(config: &HandoffConfig) -> Result<HandoffPlan> {
    if config.remote.trim().is_empty() {
        return Err(HandoffRefused::NoRemote.into());
    }
    let record = config.repo.authority_record()?;
    if record.system != LOCAL {
        return Err(HandoffRefused::NotLocal {
            system: record.system,
        }
        .into());
    }
    if let Some(opened) = config.repo.opened_authority()
        && !matches!(opened.landing(), LandingRoute::LocalQueue)
    {
        return Err(HandoffRefused::NotLocal {
            system: opened.record().system.clone(),
        }
        .into());
    }
    let target = record
        .handoff
        .checked_add(1)
        .ok_or_else(|| anyhow!("the handoff number cannot grow past {}", record.handoff))?;
    let state = config.source.read()?;
    let (records, ceded) = cede_claims(state.records);
    let authority = AuthorityRecord {
        system: GITHUB.to_string(),
        handoff: target,
        remote: Some(config.remote.clone()),
        landing: LandingPath::Lock,
        extra: record.extra.clone(),
    };
    let steps = vec![
        HandoffStep::RefuseWhileWorkRuns,
        HandoffStep::HoldNewWork,
        HandoffStep::TakeLock,
        HandoffStep::Export {
            records: records.len(),
            ledger_entries: state.ledger.len(),
        },
        HandoffStep::LandDefinitions,
        HandoffStep::PushMain,
        HandoffStep::RecordHandoff,
        HandoffStep::Reopen,
        HandoffStep::Release,
    ];
    Ok(HandoffPlan {
        steps,
        current: record.handoff,
        target,
        remote: config.remote.clone(),
        engine: config.engine.clone(),
        records,
        ledger: state.ledger,
        ceded,
        authority,
    })
}

/// The remote store of the target handoff, on the project's own repository.
pub(crate) fn target_store(config: &HandoffConfig, target: u64) -> RemoteStore {
    RemoteStore::new(
        RemoteConfig {
            git: config.repo.git().clone(),
            directory: config.repo.location().repository.clone(),
            remote: config.remote.clone(),
            engine: config.engine.clone(),
            handoff: target,
            retry: config.retry,
        },
        config.retry_waiter.clone(),
        config.executor.clone(),
    )
}

fn writer(repo: &ProjectRepo) -> Result<Arc<StateWriter>> {
    repo.state()
        .and_then(|state| state.writer())
        .cloned()
        .ok_or_else(|| {
            anyhow!("this project is open in another bongos process; hand it over from there")
        })
}

/// Takes the `handoff` lock of `locks` for this engine (its own leftover one again); another
/// engine's lock is refused, naming it and its age as this engine sees it.
pub(crate) async fn take_handoff_lock(locks: &RemoteLocks, engine: &EngineId) -> Result<()> {
    let record = locks
        .take_unleased(HANDOFF_LOCK, "hand the authority over to github")
        .await?;
    if record.holder == *engine {
        return Ok(());
    }
    let age_seconds = locks
        .view(HANDOFF_LOCK)
        .await
        .ok()
        .flatten()
        .filter(|view| view.record == record)
        .map(|view| view.age_seconds)
        .unwrap_or(0);
    Err(HandoffRefused::LockHeld {
        holder: record.holder,
        age_seconds,
    }
    .into())
}

/// Hands `config`'s project over from the local authority to github (see the module docs). A
/// dry run answers the plan and does nothing else.
pub async fn hand_over_to_github(
    config: HandoffConfig,
    request: HandoffRequest,
) -> Result<HandoffOutcome> {
    let plan = plan(&config)?;
    if request.dry_run {
        return Ok(HandoffOutcome::Planned(plan));
    }
    let project_id = config.repo.location().id.clone();
    // Held before the activity is read, so no job starts between the check and the export.
    let _hold = hold_new_work(&project_id, config.hold_sources.clone());
    let activity = config.activity.running();
    if !activity.is_empty() {
        return Err(HandoffRefused::WorkRunning { activity }.into());
    }
    let store = target_store(&config, plan.target);
    let locks = RemoteLocks::new(
        &store,
        writer(&config.repo)?,
        config.lock_clock.clone(),
        config.lock_expiry_seconds,
    );
    take_handoff_lock(&locks, &config.engine).await?;
    let result = run(&config, &store, &plan, request).await;
    if matches!(result, Err(Interrupted::Crashed)) {
        return Err(anyhow!("the handoff stopped after the export"));
    }
    if let Err(error) = locks.release_unleased(HANDOFF_LOCK).await {
        log::error!("releasing the handoff lock of project {project_id}: {error}");
    }
    match result {
        Ok(landed) => Ok(HandoffOutcome::HandedOver { plan, landed }),
        Err(Interrupted::Failed(error)) => Err(error),
        Err(Interrupted::Crashed) => unreachable!("answered above"),
    }
}

/// How the steps under the lock ended early.
enum Interrupted {
    Failed(anyhow::Error),
    /// A test's crash: nothing more runs, nothing is released.
    Crashed,
}

impl<E: Into<anyhow::Error>> From<E> for Interrupted {
    fn from(error: E) -> Self {
        Interrupted::Failed(error.into())
    }
}

/// The steps under the lock: export, land, push main, record the handoff ref, reopen. Answers
/// the landed commit.
async fn run(
    config: &HandoffConfig,
    store: &RemoteStore,
    plan: &HandoffPlan,
    request: HandoffRequest,
) -> Result<String, Interrupted> {
    let git = config.repo.git().clone();
    let repository = config.repo.location().repository.clone();
    let remote_main = remote_main(config).await?;
    let local_main = git.rev_parse(&repository, MAIN_BRANCH).await?;
    if let Some(remote) = &remote_main
        && *remote != local_main
    {
        return Err(HandoffRefused::MainDiverged {
            local: local_main,
            remote: remote.clone(),
        }
        .into());
    }

    export(config, store, plan).await?;
    #[cfg(test)]
    if config.faults.crash_after_export {
        return Err(Interrupted::Crashed);
    }

    let landed = land_definitions(config, plan, request).await?;
    let pushed = git
        .push_branch_cas(
            &repository,
            &config.remote,
            MAIN_BRANCH,
            &landed,
            remote_main.as_deref(),
            config.executor.timer(config.network_timeout),
        )
        .await;
    if let Err(failure) = pushed {
        // A project whose landing pushes master to this remote already did.
        if remote_main_now(config).await?.as_deref() != Some(landed.as_str()) {
            return Err(anyhow!(
                "the handoff landed as main commit {landed} here but pushing it to the remote \
                 failed ({failure}); push main to {} and confirm the handoff",
                config.remote
            )
            .into());
        }
    }
    record_handoff_ref(
        store,
        &config.executor,
        config.network_timeout,
        plan.target,
        &landed,
    )
    .await?;
    if let Err(error) = (config.reopen)(&config.repo) {
        log::error!(
            "the authority of project {} is github now, but reopening it here failed: {error:#}",
            config.repo.location().id
        );
    }
    Ok(landed)
}

async fn remote_main(config: &HandoffConfig) -> Result<Option<String>> {
    remote_main_now(config).await
}

/// The remote main, `None` when the remote has none.
async fn remote_main_now(config: &HandoffConfig) -> Result<Option<String>> {
    let reference = format!("refs/heads/{MAIN_BRANCH}");
    let listed = config
        .repo
        .git()
        .list_remote_refs(
            &config.repo.location().repository,
            &config.remote,
            &[reference.as_str()],
            config.executor.timer(config.network_timeout),
        )
        .await
        .map_err(|failure| StateError::RemoteUnreachable(failure.to_string()))?;
    Ok(listed
        .into_iter()
        .find(|(name, _)| *name == reference)
        .map(|(_, commit)| commit))
}

/// The swaps of the export: every record of `plan` at the target handoff, the ledger chain, the
/// meta record, and the deletion of leftover target records the plan no longer has, each leased
/// at what `remote` holds.
async fn export_swaps(
    store: &RemoteStore,
    plan: &HandoffPlan,
    remote: &RemoteRefs,
) -> Result<Vec<RefSwap>, StateError> {
    let inner = &store.inner;
    let mut swaps = Vec::new();
    let mut written = HashSet::new();
    for (key, body) in &plan.records {
        let reference = key.ref_name();
        let expected = remote.get(&reference).cloned();
        let commit = inner.commit(key, body, &[], expected.as_deref()).await?;
        written.insert(reference.clone());
        swaps.push(RefSwap {
            reference,
            new: Some(commit),
            expected,
        });
    }
    if !plan.ledger.is_empty() {
        let key = RecordKey::Ledger(plan.engine.clone());
        let reference = key.ref_name();
        let expected = remote.get(&reference).cloned();
        let mut tip: Option<String> = None;
        for entry in &plan.ledger {
            let parents: Vec<&str> = tip.as_deref().into_iter().collect();
            tip = Some(inner.commit(&key, entry, &parents, tip.as_deref()).await?);
        }
        written.insert(reference.clone());
        swaps.push(RefSwap {
            reference,
            new: tip,
            expected,
        });
    }
    let meta = RecordKey::Meta.ref_name();
    let expected = remote.get(&meta).cloned();
    let body = format!(
        "handed over from {LOCAL} to {GITHUB} by engine {}",
        plan.engine
    );
    let commit = inner
        .commit(&RecordKey::Meta, &body, &[], expected.as_deref())
        .await?;
    written.insert(meta.clone());
    swaps.push(RefSwap {
        reference: meta,
        new: Some(commit),
        expected,
    });

    // Leftovers of an earlier attempt at the target handoff that the local state no longer has.
    let mut leftovers: BTreeMap<String, String> = BTreeMap::new();
    for (reference, commit) in remote {
        let Some(key) = RecordKey::parse_ref(reference) else {
            continue;
        };
        if matches!(key, RecordKey::Lock(_) | RecordKey::Handoff(_)) || written.contains(reference)
        {
            continue;
        }
        leftovers.insert(reference.clone(), commit.clone());
    }
    let commits: Vec<String> = leftovers.values().cloned().collect();
    let records = inner.load(&commits).await?;
    for ((reference, commit), record) in leftovers.into_iter().zip(records) {
        if record.is_some_and(|record| record.handoff == plan.target) {
            swaps.push(RefSwap {
                reference,
                new: None,
                expected: Some(commit),
            });
        }
    }
    Ok(swaps)
}

/// Writes every record of `plan` at the target handoff in one atomic push. Refused when the
/// remote already records the handoff to the target or holds a newer state.
async fn export(config: &HandoffConfig, store: &RemoteStore, plan: &HandoffPlan) -> Result<()> {
    let inner = &store.inner;
    let remote = inner.fetch().await?;
    if remote.contains_key(&RecordKey::Handoff(plan.target).ref_name()) {
        return Err(HandoffRefused::AlreadyHandedOver {
            target: plan.target,
        }
        .into());
    }
    if let Some(meta) = remote.get(&RecordKey::Meta.ref_name())
        && let Some(Some(record)) = inner.load(std::slice::from_ref(meta)).await?.pop()
        && record.handoff > plan.target
    {
        return Err(HandoffRefused::AlreadyHandedOver {
            target: record.handoff,
        }
        .into());
    }
    let swaps = export_swaps(store, plan, &remote).await?;
    #[cfg(test)]
    if let Some(failure) = config.faults.export.clone() {
        return Err(crate::store::remote_error(failure).into());
    }
    push_swaps(config, store, &swaps).await
}

async fn push_swaps(config: &HandoffConfig, store: &RemoteStore, swaps: &[RefSwap]) -> Result<()> {
    let inner = &store.inner;
    let git: &Git = &inner.config.git;
    git.push_cas(
        &inner.config.directory,
        &inner.config.remote,
        swaps,
        config.executor.timer(config.network_timeout),
    )
    .await
    .map_err(|failure| match failure {
        PushFailure::Stale => anyhow!(
            "another engine changed the remote state during the handoff; nothing was written, \
             try again"
        ),
        failure => crate::store::remote_error(failure).into(),
    })
}

/// The text of `project.toml` with its `[authority]` table replaced by `authority`.
pub(crate) fn with_authority(project: &str, authority: &AuthorityRecord) -> Result<String> {
    let mut root: toml::Table = project
        .parse()
        .context("the project file is not valid TOML")?;
    root.insert(
        "authority".to_string(),
        toml::Value::Table(authority.to_table()),
    );
    toml::to_string(&root).context("writing the project file")
}

/// The commit message of the working copy's own commit, which carries the trailer the
/// `protected-changes` check reads.
pub(crate) fn handoff_message(target: u64) -> String {
    format!("{HANDOFF_SUBJECT}\n\n{HANDOFF_TRAILER}: {target}\n")
}

/// Lands the definitions change of `plan` through the local landing path, as the person of
/// `request`; answers the landed commit.
async fn land_definitions(
    config: &HandoffConfig,
    plan: &HandoffPlan,
    request: HandoffRequest,
) -> Result<String> {
    let repo = &config.repo;
    let author = request.ctx.author.clone();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let name = format!("handoff-{}-{}", plan.target, &suffix[..8]);
    let copy = repo
        .create_working_copy(&name, "work/", &author, request.now)
        .await?;
    let project_file = copy.path.join("definitions").join("project.toml");
    let text = std::fs::read_to_string(&project_file)
        .with_context(|| format!("reading {}", project_file.display()))?;
    std::fs::write(&project_file, with_authority(&text, &plan.authority)?)
        .with_context(|| format!("writing {}", project_file.display()))?;
    repo.git()
        .commit_all(&copy.path, &handoff_message(plan.target), &Identity::default())
        .await?;
    let result = repo
        .land_as_person(
            &copy.change_id,
            LandRequest {
                meta: ChangeMeta::new(HANDOFF_SUBJECT, author),
                mode: LandMode::Land,
            },
            request.ctx,
            request.now,
        )
        .await?;
    match result {
        LandingResult::Landed { commit } => Ok(commit),
        other => bail!("the definitions change of the handoff did not land: {other:?}"),
    }
}
