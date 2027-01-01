//! The writer participant of the pools: when this process becomes a project's writer it
//! opens the project's broker (the project store on the writer, the machine store, the pools of
//! the verified commit's `pools/pools.toml`, guard scripts from a pinned copy of it) and serves it
//! to the checks; in a handover it drains the broker, and on a take-back it undrains and starts it
//! again, asking what the drain gave up under new tickets. A start after a handover that finished
//! (the broker drained and was never undrained: the host wrote meanwhile) opens a fresh broker
//! over the store as the host left it. Each new verified commit declares its pools again, so a
//! pool that lands is known to the broker before a lane job of that commit asks for it. With
//! hooks installed, the work directories of lanes that no longer exist are swept when the writer
//! starts and whenever a verified commit changes the lane table. With queues installed, each
//! verified commit's `queues/queues.toml` sets the project's queues (whether or not the broker
//! opens), a new verified commit clears every item's refused start, and then the project's idle
//! lanes look for work and, with `queues.links` on, the items' links are reconciled with the task
//! graph; after every write of the `queues` namespace (a push, a claim, a settled
//! job) the claimed items' tasks are read again and the idle lanes look for work, and a lane that
//! leaves `Waiting` clears the refused starts of the queues its kind pulls.

use std::rc::{Rc, Weak};
use std::sync::Arc;

use anyhow::{Context as _, Result};
use bongos_engine_host::{WriterParticipant, WriterParticipants};
use std::collections::{BTreeMap, BTreeSet};

use bongos_engine_host::{EngineHostProcess, HostEvent, WriterHosts};
use bongos_lanes::{
    ExecutorWaiter, JobEngine, LANES_FILE, LANES_FOLDER, LANES_NAMESPACE, LaneTables,
    LanesSettings, RemoteAuthority,
};
use bongos_lanes_model::{LaneId, LaneState, PickGraph};
use bongos_pools_model::{PoolScope, QUEUES_NAMESPACE, parse_pools};
use bongos_project_repo::{CommitId, ProjectRepo, RepoEvent, StateEvent, StateWriter, TreeRef};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROJECT_FILE};
use bongos_work_engine::project_repos::OpenProjectRepos;
use bongos_workflow::{RunStatus, WorkflowEngine, WorkflowEvent};
use futures::future::LocalBoxFuture;
use futures::{FutureExt as _, Stream, StreamExt as _};
use gpui::{App, AsyncApp, BackgroundExecutor, Global, Task};
use settings::Settings as _;

use crate::broker::{BrokerParts, BrokerTiming, MachineStores, PoolBroker};
use crate::checks::PoolsForChecks;
use crate::goals::TaskGoals;
use crate::guards::SystemGuardReaders;
use crate::hooks::{Hooks, PoolsProfileSource, PoolsProfiles};
use crate::queue_links::{
    LinkTasks, LinksReconciled, reconcile_local, reconcile_remote, trusted_graph,
};
use crate::queues::{
    QueueBook, QueueClaims, QueueEvent, QueueEvents, QueuePulls, RECONCILE_KEY, RemoteQueues,
    RepairRule, clear_refused, clear_refused_of_queues, pulled_queues, system_clock,
    take_exhausted_notices, take_owed_needs_you,
};
use crate::trigger_scheduler::{TriggerBook, Zone};
use crate::triggers::{
    AppTriggerHost, InFlightStarts, TriggerClock, TriggerEvents, TriggerHost, TriggerLimits,
    TriggerQueues, Triggers, TriggersParts, system_trigger_clock,
};
use crate::{
    DEFAULT_LOCK_EXPIRY_SECONDS, DeclDefaults, POOLS_FILE, PoolConfig, PoolsSettings, ProjectPools,
    ProjectRef, ProjectStore, QUEUES_FILE, QueuesSettings, RemotePoolStore, RemoteQueueStore,
    RemoteTriggerMarks, SecondsClock, StoreContext, TRIGGERS_FILE, TriggersSettings,
};

/// The projects whose start waits for their repository to be listed as open.
#[derive(Default)]
struct RetriedStarts(BTreeSet<String>);

impl Global for RetriedStarts {}

/// Opens, drains and restarts the broker of each project this process holds the writer of.
pub struct PoolsParticipant {
    checks: Rc<PoolsForChecks>,
    goals: Option<TaskGoals>,
    hooks: Option<Hooks>,
    queues: Option<(QueueBook, QueueClaims)>,
    pulls: Option<Arc<QueuePulls>>,
    events: QueueEvents,
    notices: Notices,
    wake: Wake,
    /// The run records the claims are reconciled with; none takes the app's workflow engine.
    engine: Option<Rc<dyn JobEngine>>,
    triggers: Option<TriggerWiring>,
}

/// What the triggers of each project start with.
#[derive(Clone)]
struct TriggerWiring {
    book: TriggerBook,
    events: TriggerEvents,
    clock: TriggerClock,
    zone: Zone,
    /// The app around the triggers; none is the app's own ([`AppTriggerHost`]).
    host: Option<Rc<dyn TriggerHost>>,
}

/// Asks the idle lanes of a project to look for work now.
pub type Wake = Rc<dyn Fn(&str, &mut App)>;

/// Tells a person of something in a project (`project`, the text).
pub type Notices = Rc<dyn Fn(&str, &str, &mut App)>;

/// Tells the windows attached to `project`'s writer of `text` with a `HostEvent::Notice`, and,
/// in the engine host with no window attached, sends one desktop notification through
/// `bongos_notify` as a lane gate event (see [`desktop_notice`]).
pub fn host_notice(project: &str, text: &str, cx: &mut App) {
    let event = HostEvent::Notice {
        text: text.to_string(),
    };
    let mut attached = false;
    if let Some(hosts) = cx.try_global::<WriterHosts>() {
        for host in hosts.hosts() {
            if host.repo().location().id != project {
                continue;
            }
            if let Some(server) = host.server() {
                server.broadcast(&event);
                attached |= server.connection_count() > 0;
            }
        }
    }
    let sent = EngineHostProcess::is_running(cx) && !attached && desktop_notice(project, text, cx);
    if !sent {
        log::info!("queues: {project}: {text}");
    }
}

/// Sends `text` as a desktop notification through `bongos_notify`, as a lane gate event: only
/// while lanes are on and neither the master switch nor `notifications.lane_gates` is off.
/// Returns whether it was handed on.
pub(crate) fn desktop_notice(project: &str, text: &str, cx: &mut App) -> bool {
    LanesSettings::try_get(cx).is_some_and(|settings| settings.enabled)
        && bongos_lanes::notify::lane_notice(
            &format!("queues:{project}:{text}"),
            "bongos queues",
            text,
            cx,
        )
}

impl PoolsParticipant {
    pub fn new(checks: Rc<PoolsForChecks>) -> PoolsParticipant {
        PoolsParticipant {
            checks,
            goals: None,
            hooks: None,
            queues: None,
            pulls: None,
            events: QueueEvents::default(),
            notices: Rc::new(host_notice),
            wake: Rc::new(bongos_lanes::pick_now_in),
            engine: None,
            triggers: None,
        }
    }

    /// Keeps the triggers of each project in `book` once its broker opened, with their
    /// scheduler running while this process writes the project, and tells `events` of their
    /// firings.
    pub fn with_triggers(mut self, book: TriggerBook, events: TriggerEvents) -> PoolsParticipant {
        self.triggers = Some(TriggerWiring {
            book,
            events,
            clock: system_trigger_clock(),
            zone: Zone::Local,
            host: None,
        });
        self
    }

    /// Reads `clock` in `zone`, and asks `host`, in the triggers instead of the system's and the
    /// app's.
    #[cfg(test)]
    pub(crate) fn with_trigger_world(
        mut self,
        clock: TriggerClock,
        zone: Zone,
        host: Rc<dyn TriggerHost>,
    ) -> Self {
        if let Some(wiring) = &mut self.triggers {
            wiring.clock = clock;
            wiring.zone = zone;
            wiring.host = Some(host);
        }
        self
    }

    /// Reconciles the claims with the run records of `engine` instead of the app's workflow
    /// engine, and tells a person through `notices`.
    #[cfg(test)]
    pub(crate) fn with_engine(mut self, engine: Rc<dyn JobEngine>, notices: Notices) -> Self {
        self.engine = Some(engine);
        self.notices = notices;
        self
    }

    /// Reconciles the claims of each start with `pulls` before the first pick, and tells
    /// `events` of every exhausted item.
    pub fn with_queue_pulls(
        mut self,
        pulls: Arc<QueuePulls>,
        events: QueueEvents,
    ) -> PoolsParticipant {
        self.pulls = Some(pulls);
        self.events = events;
        self
    }

    /// Keeps `book` set to the queues of each verified commit, and `claims` to the claimed items
    /// of the store, from each start on.
    pub fn with_queues(mut self, book: QueueBook, claims: QueueClaims) -> PoolsParticipant {
        self.queues = Some((book, claims));
        self
    }

    /// Sweeps the hooks' work directories of lanes that are gone, at each start and each change of
    /// the lane table.
    pub fn with_hooks(mut self, hooks: Hooks) -> PoolsParticipant {
        self.hooks = Some(hooks);
        self
    }

    /// Starts `goals` watching the Work store when this process becomes a writer.
    pub fn with_goals(mut self, goals: TaskGoals) -> PoolsParticipant {
        self.goals = Some(goals);
        self
    }
}

/// Whether a start keeps `broker`: it was never drained, or a take-back undrained it. A broker
/// still draining at a start drained for a handover that finished; its in-memory waits and leases
/// date from before the host wrote, so the start opens a fresh one.
pub fn keeps_broker_on_start(broker: &PoolBroker) -> bool {
    !broker.is_draining()
}

/// The project and machine pools declared by `pools/pools.toml` text `text` of project
/// `project`, each with the size and guard figure `profile` gives it over the declared ones.
pub fn pool_configs(
    text: &str,
    defaults: DeclDefaults,
    project: &str,
    profile: Option<&dyn PoolsProfileSource>,
) -> (Vec<PoolConfig>, Vec<PoolConfig>) {
    let decls = parse_pools(text)
        .map(|parsed| parsed.decls)
        .unwrap_or_default();
    let size = |pool: &str| profile.and_then(|profile| profile.pool_size(project, pool));
    let of_scope = |scope: PoolScope| -> Vec<PoolConfig> {
        PoolConfig::of_scope(&decls, scope, size, defaults)
            .into_iter()
            .map(|config| {
                let figure = profile.and_then(|profile| profile.guard(project, &config.name));
                config.with_guard_figure(figure)
            })
            .collect()
    };
    (of_scope(PoolScope::Project), of_scope(PoolScope::Machine))
}

impl WriterParticipant for PoolsParticipant {
    fn started(&self, project: &str, cx: &mut App) {
        if let Some(goals) = &self.goals {
            goals.watch(cx);
        }
        if let Some(broker) = self.checks.broker(project) {
            if keeps_broker_on_start(&broker) {
                broker.started();
                if let Some(wiring) = &self.triggers {
                    wiring.book.resume(project, cx);
                }
                return;
            }
            log::info!("pools: {project} is written here again after a handover; fresh broker");
            // Closed now, not when its last clone drops: whatever its drain gave up answers
            // `Closed` and is asked again of the fresh broker once it opens, and it never writes
            // the stores the fresh one opens over.
            if let Some(drained) = self.checks.remove(project) {
                drained.close();
            }
        }
        let Some(repo) = OpenProjectRepos::listed(cx)
            .into_iter()
            .map(|loaded| loaded.repo().clone())
            .find(|repo| repo.location().id == project)
        else {
            // A window announces itself as the writer in the same update that lists the
            // repository as open, a moment after: the start is repeated once the update ends.
            if cx
                .default_global::<RetriedStarts>()
                .0
                .insert(project.to_string())
            {
                let project = project.to_string();
                cx.defer(move |cx| WriterParticipants::started(&project, cx));
            } else {
                cx.default_global::<RetriedStarts>().0.remove(project);
                log::info!("pools: no open repository for project {project}; no broker");
            }
            return;
        };
        cx.default_global::<RetriedStarts>().0.remove(project);
        // Under a remote authority the project pools' holds, its queues and its triggers' marks
        // live there, so every engine of the project counts against the same sizes, takes from
        // the same queues and fires a due time once. A shared authority that cannot be opened
        // starts no broker, queues or triggers: they never run on local marks no other engine
        // sees.
        let remote = match bongos_lanes::remote_authority(&repo, cx) {
            Ok(remote) => remote,
            Err(error) => {
                log::error!("pools: no broker for project {project}: {error:#}");
                return;
            }
        };
        let settings = PoolsSettings::get_global(cx).clone();
        // The machine's sizes and guard figures for the project's pools.
        let profile = PoolsProfiles::get(cx);
        let checks = self.checks.clone();
        let hooks = self.hooks.clone();
        let foreground = cx.foreground_executor().clone();
        let background = cx.background_executor().clone();
        let async_cx = cx.to_async();
        // Subscribed before the broker opens, so a commit that lands meanwhile is not missed.
        let events = repo.repo_events();
        let project = project.to_string();
        let writer = repo.state().and_then(|state| state.writer()).cloned();
        if let (Some((book, claims)), Some(writer)) = (&self.queues, &writer) {
            // Until the verified commit's queues are read in, the project declares none, so no
            // pick takes an item before the claims are reconciled with those queues (their
            // `max_attempts` and `on_exhausted`); a book an earlier start left is not trusted.
            book.forget(&project);
            let queues = QueueWatch {
                project: project.clone(),
                writer: Arc::downgrade(writer),
                book: book.clone(),
                claims: claims.clone(),
                wake: self.wake.clone(),
                pulls: self.pulls.clone(),
                engine: self.engine.clone().or_else(|| {
                    cx.try_global::<WorkflowEngine>()
                        .cloned()
                        .map(|engine| Rc::new(engine) as Rc<dyn JobEngine>)
                }),
                events: self.events.clone(),
                notices: self.notices.clone(),
                booked: Rc::default(),
            };
            // The claims are reconciled once the first verified commit's queues are in the book
            // ([`QueueWatch::commit`]), before any pick can take an item of them.
            watch_queues(queues.clone(), cx);
            watch_cancelled_claims(queues.clone(), cx);
            keep_queue_book(repo.clone(), queues, cx);
        }
        let remote_queues = remote
            .clone()
            .map(|remote| Arc::new(remote_queue_store(remote, &background)));
        if let Some(store) = &remote_queues {
            crate::remote_queues::follow_item_scrub(store, cx);
        }
        if let Some(remotes) = cx.try_global::<crate::queues::RemoteQueues>().cloned() {
            remotes.set(&project, remote_queues.clone());
        }
        // The hosted settings of the verified commit, which the triggers' stop gate reads when
        // this process never loaded them otherwise (a window or host that ran no `github`
        // verb), so a failed trigger run is filed under the project's own `[self_healing]`.
        let commit_hosted: CommitHosted = Rc::default();
        let triggers = self.triggers_of(
            &project,
            writer.as_ref(),
            remote.clone(),
            remote_queues,
            commit_hosted.clone(),
            cx,
        );
        let start_cx = cx.to_async();
        cx.foreground_executor()
            .spawn(async move {
                let read = read_commit(repo.clone(), background.clone());
                let changed = sweep_on_change(project.clone(), hooks, async_cx);
                let opened = open_broker(
                    repo.clone(),
                    settings.clone(),
                    profile.clone(),
                    remote,
                    foreground,
                    background,
                );
                match opened.await {
                    Ok(broker) => {
                        // The firings' starts are kept in the broker, which a drain awaits.
                        let triggers = triggers.map(|(book, make)| (book, make(broker.starts())));
                        let on_commit: OnCommit = match &triggers {
                            Some((_, triggers)) => {
                                let triggers = triggers.clone();
                                let changed = changed.clone();
                                Rc::new(move |texts: &CommitTexts| {
                                    changed(texts);
                                    let hosted = hosted_settings_of(texts.hosted.as_deref());
                                    triggers.set_hosted_trigger_runner(hosted_trigger_runner_of(
                                        texts.lanes.as_deref(),
                                        hosted
                                            .as_ref()
                                            .and_then(|hosted| hosted.trigger_kind.as_deref()),
                                    ));
                                    *commit_hosted.borrow_mut() = hosted;
                                    triggers.set_text(&texts.triggers);
                                    // A newly declared condition stores its value now, without
                                    // firing.
                                    triggers.evaluate_conditions();
                                })
                            }
                            None => changed.clone(),
                        };
                        redeclare_on_new_commits(
                            &broker,
                            events,
                            settings,
                            profile,
                            read.clone(),
                            on_commit.clone(),
                        );
                        checks.insert(broker);
                        if let Ok(Some(verified)) = repo.verified_commit()
                            && let Ok(texts) = read(verified.0).await
                        {
                            on_commit(&texts);
                        }
                        // The scheduler's first sweep sees the verified commit's triggers.
                        if let Some((book, triggers)) = triggers {
                            start_cx.update(|cx| book.start(triggers, cx));
                        }
                    }
                    Err(error) => log::error!("pools: opening the pools of {project}: {error:#}"),
                }
            })
            .detach();
    }

    fn drain(&self, project: &str, cx: &mut App) -> Task<()> {
        // The trigger and timer tasks first, so no claim, preflight or start begins; then the
        // starts in flight are awaited and the firings' markers settled.
        let firings = self.triggers.as_ref().and_then(|wiring| {
            wiring.book.stop(project);
            let triggers = wiring.book.get(project)?;
            triggers.drain_firings(handover_timeout(cx), cx)
        });
        let broker = match self.checks.broker(project) {
            Some(broker) => broker.drain(),
            None => Task::ready(()),
        };
        match firings {
            None => broker,
            Some(firings) => cx.foreground_executor().spawn(async move {
                futures::future::join(firings, broker).await;
            }),
        }
    }

    fn undrain(&self, project: &str, cx: &mut App) -> Result<()> {
        if let Some(broker) = self.checks.broker(project) {
            broker.undrain();
        }
        if let Some(wiring) = &self.triggers {
            wiring.book.take_back(project, cx);
        }
        Ok(())
    }
}

/// How long a drain waits for a trigger's start in flight: `lanes.host.handover_timeout_seconds`.
fn handover_timeout(cx: &App) -> std::time::Duration {
    LanesSettings::try_get(cx).map_or(HANDOVER_TIMEOUT_DEFAULT, |settings| {
        settings.host.handover_timeout
    })
}

/// The default of `lanes.host.handover_timeout_seconds`, where the setting is not registered.
const HANDOVER_TIMEOUT_DEFAULT: std::time::Duration = std::time::Duration::from_secs(1800);

/// Makes a project's triggers over the broker's starts in flight.
type MakeTriggers = Box<dyn FnOnce(InFlightStarts) -> Triggers>;

impl PoolsParticipant {
    /// What `project`'s triggers are made with once its broker opens, with the book they go in;
    /// `None` when no triggers are installed, this process holds no writer or no run engine is
    /// here.
    fn triggers_of(
        &self,
        project: &str,
        writer: Option<&Arc<StateWriter>>,
        remote: Option<RemoteAuthority>,
        remote_queues: Option<Arc<RemoteQueueStore>>,
        commit_hosted: CommitHosted,
        cx: &App,
    ) -> Option<(TriggerBook, MakeTriggers)> {
        let wiring = self.triggers.clone()?;
        let writer = Arc::downgrade(writer?);
        let Some(engine) = self.engine.clone().or_else(|| {
            cx.try_global::<WorkflowEngine>()
                .cloned()
                .map(|engine| Rc::new(engine) as Rc<dyn JobEngine>)
        }) else {
            log::info!("triggers: no run engine here; the triggers of {project} do not fire");
            return None;
        };
        let host = wiring.host.clone().unwrap_or_else(|| {
            Rc::new(AppTriggerHost {
                project: project.to_string(),
            })
        });
        let limits = TriggersSettings::try_get(cx)
            .map(TriggerLimits::from_settings)
            .unwrap_or_default();
        let profile = self
            .hooks
            .as_ref()
            .and_then(Hooks::profile)
            .or_else(|| PoolsProfiles::get(cx));
        let project = project.to_string();
        let foreground = cx.foreground_executor().clone();
        let background = cx.background_executor().clone();
        let background_for_marks = background.clone();
        let book = wiring.book.clone();
        let conditions = crate::trigger_conditions::ConditionDecls::of(cx);
        let queues = self.queues.as_ref().map(|(queue_book, _)| {
            let pulls = self.pulls.clone();
            let repair_pulls = self.pulls.clone();
            TriggerQueues {
                book: queue_book.clone(),
                limits: Rc::new(move || {
                    pulls
                        .as_ref()
                        .map(|pulls| pulls.limits())
                        .unwrap_or_default()
                }),
                repair: Rc::new(move || {
                    repair_pulls.as_ref().and_then(|pulls| pulls.repair_rule())
                }),
                now: crate::queues::system_clock(),
            }
        });
        let make: MakeTriggers = Box::new(move |starts| {
            // A failed trigger run is filed as a stop under the project's hosted settings as last
            // read here, as the app's other stops are; where no `github` verb read them, under
            // those of the verified commit the triggers were read from.
            let stop_gate = crate::trigger_stops::app_stop_gate(
                project.clone(),
                Rc::new(move |project, cx| {
                    bongos_lanes::github_host::last_hosted_settings(project, cx)
                        .or_else(|| commit_hosted.borrow().clone())
                }),
            );
            let triggers = Triggers::new(TriggersParts {
                project,
                writer,
                engine,
                host,
                profile,
                clock: wiring.clock,
                zone: wiring.zone,
                limits,
                starts,
                events: wiring.events,
                foreground,
                background,
            });
            if let Some(queues) = queues {
                triggers.set_queues(queues);
            }
            if let Some(store) = remote_queues {
                triggers.set_remote_queues(store);
            }
            if let Some(remote) = remote {
                triggers.set_remote_marks(Arc::new(RemoteTriggerMarks::new(
                    remote.engine,
                    remote.state,
                    system_seconds(),
                    remote.retry,
                    Arc::new(ExecutorWaiter::new(background_for_marks)),
                )));
            }
            triggers.set_conditions(conditions);
            triggers.set_stop_gate(stop_gate);
            // Under a hosted job only the dispatcher pass sweeps the timers.
            triggers.set_hosted_role(crate::HostedRole::from_value(
                std::env::var(crate::HOSTED_ROLE_VARIABLE).ok().as_deref(),
            ));
            triggers.set_hosted_run(std::env::var(bongos_hosted_model::note::RUN_ID_ENV).ok());
            triggers
        });
        Some((book, make))
    }
}

/// The project's title as its `project.toml` gives it.
fn title(definitions: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(definitions.join(PROJECT_FILE)).ok()?;
    let table: toml::Table = text.parse().ok()?;
    table.get("title")?.as_str().map(str::to_string)
}

/// The broker of `repo`'s pools: its project pools in the project's state store, or on the remote
/// authority when `remote` is given; its machine pools in the machine store either way.
async fn open_broker(
    repo: ProjectRepo,
    settings: PoolsSettings,
    profile: Option<Rc<dyn PoolsProfileSource>>,
    remote: Option<RemoteAuthority>,
    foreground: gpui::ForegroundExecutor,
    background: gpui::BackgroundExecutor,
) -> Result<Rc<PoolBroker>> {
    let writer = repo
        .state()
        .and_then(|state| state.writer())
        .cloned()
        .context("this process does not hold the project's writer")?;
    let context = StoreContext::this_process().context("this process's start time is unknown")?;
    let verified = repo.verified_commit()?;
    let pin = match &verified {
        Some(commit) => Some(repo.materialize(&commit.0).await?),
        None => None,
    };
    let definitions = pin.as_ref().map(|pin| pin.path().join(DEFINITIONS_DIR));
    let text = definitions
        .as_ref()
        .and_then(|dir| std::fs::read_to_string(dir.join(POOLS_FILE)).ok())
        .unwrap_or_default();
    let location = repo.location().clone();
    let project = ProjectRef {
        id: location.id.clone(),
        name: definitions
            .as_deref()
            .and_then(title)
            .unwrap_or_else(|| location.id.clone()),
    };
    let store_context = context.clone();
    let (project_store, pruned) = background
        .spawn(async move { ProjectStore::open(writer, store_context) })
        .await?;
    for (pool, hold) in &pruned.holds {
        log::info!(
            "pools: released {pool}: holder {} exited",
            hold.holder.label.0
        );
    }
    let machine = MachineStores::from_settings(&settings, context, &location.id)?;
    let (project_configs, machine_configs) = pool_configs(
        &text,
        DeclDefaults::from_settings(&settings),
        &location.id,
        profile.as_deref(),
    );
    let project_store = Arc::new(project_store);
    let project_pools = match remote {
        None => ProjectPools::Local(project_store.clone()),
        Some(remote) => ProjectPools::Remote(Arc::new(remote_pool_store(
            remote,
            project_store.context().clone(),
            &background,
        ))),
    };
    let broker = Rc::new(PoolBroker::with_project_pools(
        BrokerParts {
            project,
            project_store,
            machine: Some(machine),
            readers: Arc::new(SystemGuardReaders),
            definitions,
            disk_root: location.folder.clone(),
            timing: BrokerTiming::from_settings(&settings),
            foreground,
            background,
            keep: pin.map(|pin| Box::new(pin) as Box<dyn std::any::Any>),
        },
        project_pools,
    ));
    broker.declare(project_configs, machine_configs).await?;
    Ok(broker)
}

/// The project pools of this engine's dispatcher on `remote`, transacting as `context` (this
/// process and its clock). Another engine's holds show as stale after
/// [`DEFAULT_LOCK_EXPIRY_SECONDS`] without a change to its ledger ref; no setting changes that yet.
pub(crate) fn remote_pool_store(
    remote: RemoteAuthority,
    context: StoreContext,
    background: &gpui::BackgroundExecutor,
) -> RemotePoolStore {
    RemotePoolStore::new(
        remote.engine,
        remote.state,
        context,
        remote.retry,
        Arc::new(ExecutorWaiter::new(background.clone())),
        DEFAULT_LOCK_EXPIRY_SECONDS,
    )
}

/// The queues of this engine on `remote`. Another engine's items show as stale after
/// [`DEFAULT_LOCK_EXPIRY_SECONDS`], as its pool holds do. On a hosted engine each item it takes
/// records the hosted run of this process's environment.
pub(crate) fn remote_queue_store(
    remote: RemoteAuthority,
    background: &gpui::BackgroundExecutor,
) -> RemoteQueueStore {
    let hosted = remote.engine.is_hosted();
    let store = RemoteQueueStore::new(
        remote.engine,
        remote.state,
        system_seconds(),
        remote.retry,
        Arc::new(ExecutorWaiter::new(background.clone())),
        DEFAULT_LOCK_EXPIRY_SECONDS,
    );
    if hosted {
        store.set_hosted_run(bongos_hosted_model::note::HostedRun::from_env());
    }
    store
}

/// The wall clock in Unix seconds.
fn system_seconds() -> SecondsClock {
    Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs())
    })
}

/// The texts of a commit's definitions that this feature reads.
#[derive(Debug, Clone, PartialEq)]
pub struct CommitTexts {
    /// `pools/pools.toml`; empty when the commit has none.
    pub pools: String,
    /// `lanes/lanes.toml`; `None` when the commit has none.
    pub lanes: Option<String>,
    /// `queues/queues.toml`; empty when the commit has none.
    pub queues: String,
    /// `triggers/triggers.toml`; empty when the commit has none.
    pub triggers: String,
    /// `github/github.toml`; `None` when the commit has none.
    pub hosted: Option<String>,
    /// The commit's pinned `definitions/` folder, which its guard scripts run in; `None` when it
    /// was not kept.
    pub definitions: Option<CommitPin>,
}

/// A pinned copy of a commit's `definitions/` folder, in place as long as a clone lives.
#[derive(Clone)]
pub struct CommitPin {
    pub path: std::path::PathBuf,
    pub keep: Arc<dyn std::any::Any + Send + Sync>,
}

impl std::fmt::Debug for CommitPin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommitPin")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl PartialEq for CommitPin {
    fn eq(&self, other: &CommitPin) -> bool {
        self.path == other.path
    }
}

/// The hosted settings of the last commit the triggers were read from; `None` when it has no
/// `github/github.toml` or the file does not parse.
type CommitHosted = Rc<std::cell::RefCell<Option<bongos_hosted_model::HostedSettings>>>;

/// The hosted settings of a commit's `github/github.toml` text; `None` for no file or one that
/// does not parse.
pub(crate) fn hosted_settings_of(
    text: Option<&str>,
) -> Option<bongos_hosted_model::HostedSettings> {
    bongos_hosted_model::HostedSettings::parse(text?).ok()
}

/// The runner label of the lane kind `trigger_kind` in the lane table `lanes` (the implicit table
/// when absent); `None` when no kind is named, the table does not parse, or the kind is local.
pub(crate) fn hosted_trigger_runner_of(
    lanes: Option<&str>,
    trigger_kind: Option<&str>,
) -> Option<String> {
    let kind = trigger_kind?;
    let table = match lanes {
        Some(text) => {
            bongos_lanes_model::parse_accepting(text, &crate::references::LANE_TABLE_KEYS).ok()?
        }
        None => bongos_lanes_model::LaneTable::implicit(),
    };
    let declared = table.kinds.iter().find(|declared| declared.name == kind)?;
    declared.runner.as_ref().map(|label| label.value.clone())
}

#[cfg(test)]
mod hosted_trigger_runner_tests {
    use super::hosted_trigger_runner_of;

    const TABLE: &str = "schema = 1\n\n[[kind]]\nname = \"gh\"\ncount = 1\nrunner = \"hosted-1\"\n\n[[kind]]\nname = \"local\"\ncount = 1\n";

    #[test]
    fn a_hosted_kind_names_its_runner_and_others_none() {
        assert_eq!(
            hosted_trigger_runner_of(Some(TABLE), Some("gh")),
            Some("hosted-1".to_string())
        );
        assert_eq!(hosted_trigger_runner_of(Some(TABLE), Some("local")), None);
        assert_eq!(hosted_trigger_runner_of(Some(TABLE), Some("nope")), None);
        assert_eq!(hosted_trigger_runner_of(Some(TABLE), None), None);
        assert_eq!(hosted_trigger_runner_of(None, Some("gh")), None);
    }
}

/// Reads [`CommitTexts`] of a commit.
pub type ReadCommit = Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<CommitTexts, String>>>;

/// Tells what a commit changed in the definitions: called with each commit's texts.
pub type OnCommit = Rc<dyn Fn(&CommitTexts)>;

/// Reads the texts of a commit of `repo` from a pinned copy, the files off the main thread; the
/// copy stays while the texts' [`CommitPin`] lives.
pub(crate) fn read_commit(repo: ProjectRepo, background: BackgroundExecutor) -> ReadCommit {
    Rc::new(move |commit| {
        let repo = repo.clone();
        let background = background.clone();
        async move {
            let pin = repo
                .materialize(&commit)
                .await
                .map_err(|error| format!("{error:#}"))?;
            let definitions = pin.path().join(DEFINITIONS_DIR);
            let pinned = CommitPin {
                path: definitions.clone(),
                keep: Arc::new(pin),
            };
            let texts = background
                .spawn(async move {
                    CommitTexts {
                        pools: std::fs::read_to_string(definitions.join(POOLS_FILE))
                            .unwrap_or_default(),
                        lanes: std::fs::read_to_string(
                            definitions.join(LANES_FOLDER).join(LANES_FILE),
                        )
                        .ok(),
                        queues: std::fs::read_to_string(definitions.join(QUEUES_FILE))
                            .unwrap_or_default(),
                        triggers: std::fs::read_to_string(definitions.join(TRIGGERS_FILE))
                            .unwrap_or_default(),
                        hosted: std::fs::read_to_string(
                            definitions.join(crate::references::HOSTED_FILE),
                        )
                        .ok(),
                        definitions: Some(pinned),
                    }
                })
                .await;
            Ok(texts)
        }
        .boxed_local()
    })
}

/// Sweeps `hooks`' work directories when a commit's lane table differs from the last one seen
/// (the first one always counts).
fn sweep_on_change(project: String, hooks: Option<Hooks>, cx: AsyncApp) -> OnCommit {
    let seen: Rc<std::cell::RefCell<Option<Option<String>>>> = Rc::default();
    Rc::new(move |texts| {
        let Some(hooks) = &hooks else {
            return;
        };
        if seen.borrow().as_ref() == Some(&texts.lanes) {
            return;
        }
        *seen.borrow_mut() = Some(texts.lanes.clone());
        let sweeping = cx.update(|cx| hooks.sweep(&project, texts.lanes.as_deref(), cx));
        sweeping.detach();
    })
}

/// What keeps one project's queues: its writer, the book and claims mirror, and how its idle
/// lanes are woken.
#[derive(Clone)]
pub(crate) struct QueueWatch {
    pub(crate) project: String,
    /// Not kept alive by the watch: once the writer is gone the watch ends.
    pub(crate) writer: std::sync::Weak<StateWriter>,
    pub(crate) book: QueueBook,
    pub(crate) claims: QueueClaims,
    pub(crate) wake: Wake,
    /// Reconciles the claims; none reconciles nothing.
    pub(crate) pulls: Option<Arc<QueuePulls>>,
    /// The run records the claims are reconciled with.
    pub(crate) engine: Option<Rc<dyn JobEngine>>,
    pub(crate) events: QueueEvents,
    pub(crate) notices: Notices,
    /// Whether a verified commit's queues were taken into the book since the writer started
    /// (and so the claims reconciled); shared by the clones.
    pub(crate) booked: Rc<std::cell::Cell<bool>>,
}

impl QueueWatch {
    /// Reconciles the claims of the project with its run records
    /// ([`QueuePulls::reconcile_claims`]), then sends the exhaustion notices owed.
    pub(crate) fn reconcile(&self, cx: &mut App) {
        let Some(writer) = self.writer.upgrade() else {
            return;
        };
        match (&self.pulls, &self.engine) {
            (Some(pulls), Some(engine)) => {
                match pulls.reconcile_claims(&self.project, &writer, engine.as_ref(), cx) {
                    Ok(reconciled) => log::info!(
                        "queues: the claims of {} reconciled: {reconciled:?}",
                        self.project
                    ),
                    Err(error) => log::error!(
                        "queues: reconciling the claims of {}: {error:#}",
                        self.project
                    ),
                }
            }
            _ => log::debug!(
                "queues: no run engine here; the claims of {} are not reconciled",
                self.project
            ),
        }
        self.send_notices(&writer, cx);
    }

    /// Sends each exhaustion notice owed: a [`QueueEvent::Exhausted`] and a notice to a person.
    pub(crate) fn send_notices(&self, writer: &StateWriter, cx: &mut App) {
        let notices = match take_exhausted_notices(writer) {
            Ok(notices) => notices,
            Err(error) => {
                log::error!(
                    "queues: taking the exhaustion notices of {}: {error:#}",
                    self.project
                );
                return;
            }
        };
        for notice in notices {
            self.events.emit(QueueEvent::Exhausted {
                project: self.project.clone(),
                queue: notice.queue.clone(),
                item: notice.item,
            });
            (self.notices)(&self.project, &notice.text(), cx);
        }
        // Each needs-you item owed is delivered once, then cleared; the swaps that failed on the
        // remote are settled again first, so the remote decides them.
        if let Some(pulls) = &self.pulls {
            pulls.resettle_unsettled(&self.project, writer, cx);
        }
        match take_owed_needs_you(writer) {
            Ok(owed) => {
                for (_, text) in owed {
                    (self.notices)(&self.project, &text, cx);
                }
            }
            Err(error) => log::error!(
                "queues: taking the needs-you items of {}: {error:#}",
                self.project
            ),
        }
    }

    /// Whether an import left the store's claims to reconcile.
    fn reconcile_asked(&self, writer: &StateWriter) -> bool {
        writer
            .read(|read| read.kv(QUEUES_NAMESPACE).get(RECONCILE_KEY))
            .is_ok_and(|marker| marker.is_some())
    }

    /// Takes in the queues of a verified commit's `queues/queues.toml` text: sets them in the
    /// book, reconciles the claims the first time since the writer started (before any pick
    /// could take an item of those queues), reads the claims again, clears every refused start
    /// when the commit is a new one (not the commit a writer start found), then wakes the idle
    /// lanes.
    pub(crate) fn commit(
        &self,
        queues: &str,
        hosted: Option<&str>,
        new_commit: bool,
        cx: &mut App,
    ) {
        self.book.set_text(&self.project, queues);
        self.follow_repair(hosted, cx);
        if !self.booked.replace(true) {
            self.reconcile(cx);
        }
        let Some(writer) = self.writer.upgrade() else {
            return;
        };
        refresh_claims(&self.project, &writer, &self.book, &self.claims);
        if new_commit {
            match clear_refused(&writer, None) {
                Ok(0) => {}
                Ok(cleared) => log::info!(
                    "queues: a new verified commit of {} clears {cleared} refused starts",
                    self.project
                ),
                Err(error) => log::error!(
                    "queues: clearing the refused starts of {}: {error:#}",
                    self.project
                ),
            }
        }
        drop(writer);
        (self.wake)(&self.project, cx);
    }

    /// Sets the repair rule of the commit's `[self_healing]` settings (none while self-healing is
    /// off, or the settings are missing or do not parse) on both the pulls and the project's
    /// remote queues, the same rule for each: a remote exhaustion below the repair depth files its
    /// repair there as the local one does. The book already holds the commit's queues, so the rule
    /// de-duplicates on the field the fix queue declares.
    pub(crate) fn follow_repair(&self, hosted: Option<&str>, cx: &App) {
        let rule = hosted
            .and_then(|text| bongos_hosted_model::HostedSettings::parse(text).ok())
            .and_then(|settings| RepairRule::from_settings(&settings.self_healing))
            .map(|rule| {
                let decl = self.book.queue(&self.project, &rule.queue);
                rule.declared_by(decl.as_ref())
            });
        self.claims
            .set_following_repair(&self.project, rule.is_some());
        if let Some(pulls) = &self.pulls {
            pulls.set_repair(rule.clone());
        }
        if let Some(remote) = cx
            .try_global::<RemoteQueues>()
            .and_then(|remotes| remotes.get(&self.project))
        {
            remote.set_repair(rule, &self.project);
        }
    }

    /// With `queues.links` on, reconciles the links of the project's queues with the pick graph
    /// of the verified commit `commit` ([`QueueWatch::reconcile_links_with`]); with it off nothing
    /// is read or written. The tree is read from `repo` at `commit` itself (its definitions joined
    /// with the current state), never from the Work view's last read, which may lag the commit or
    /// hold a half-edited `task.toml`. A tree that cannot be read, or that [`trusted_graph`]
    /// refuses, writes nothing; the next verified commit tries again.
    pub(crate) fn reconcile_links(
        &self,
        repo: &ProjectRepo,
        commit: &str,
        cx: &mut App,
    ) -> Task<()> {
        if !QueuesSettings::try_get(cx).is_some_and(|settings| settings.links) {
            return Task::ready(());
        }
        let loading = repo.work_tree_at(TreeRef::Commit(CommitId(commit.to_string())), cx);
        let remote = cx
            .try_global::<RemoteQueues>()
            .and_then(|remotes| remotes.get(&self.project));
        let watch = self.clone();
        let commit = commit.to_string();
        cx.spawn(async move |cx| {
            let graph = match loading.await {
                Ok(tree) => cx.update(|cx| {
                    trusted_graph(&tree, &watch.project, &bongos_lanes::live_facts(&tree, cx))
                }),
                Err(error) => Err(format!("{error:#}")),
            };
            let graph = match graph {
                Ok(graph) => Some(Arc::new(graph)),
                Err(reason) => {
                    log::warn!(
                        "queues: the task graph of {} at {commit} is not trusted, so no link is \
                         reconciled: {reason}",
                        watch.project
                    );
                    return;
                }
            };
            let reconciling =
                cx.update(|cx| watch.reconcile_links_with(graph, remote, system_clock()(), cx));
            reconciling.await;
        })
    }

    /// Reconciles the links of the project's declared queues with `graph`
    /// ([`reconcile_links`](crate::queue_links::reconcile_links)), on `remote` when given (one
    /// swap per queue) or else in the local store (one transaction per queue), the notes stamped
    /// `at`, and tells a person of each link dropped as a cycle. With no graph nothing is
    /// written: a link to a missing task already counts as satisfied, and the next verified
    /// commit tries again.
    pub(crate) fn reconcile_links_with(
        &self,
        graph: Option<Arc<PickGraph>>,
        remote: Option<Arc<RemoteQueueStore>>,
        at: String,
        cx: &mut App,
    ) -> Task<()> {
        let Some(graph) = graph else {
            log::warn!(
                "queues: no task graph of {} to reconcile the links with",
                self.project
            );
            return Task::ready(());
        };
        let Some(writer) = self.writer.upgrade() else {
            return Task::ready(());
        };
        let tasks = LinkTasks::with_slugs(Some(graph), []);
        let queues: Vec<String> = self
            .book
            .queues(&self.project)
            .iter()
            .map(|decl| decl.name.clone())
            .collect();
        match remote {
            None => {
                let reconciled = reconcile_local(&writer, &queues, &tasks, &at);
                drop(writer);
                self.links_reconciled(reconciled, cx);
                Task::ready(())
            }
            Some(remote) => {
                drop(writer);
                let watch = self.clone();
                let async_cx = cx.to_async();
                cx.foreground_executor().spawn(async move {
                    let reconciled = reconcile_remote(&remote, &queues, &tasks, &at).await;
                    async_cx.update(|cx| watch.links_reconciled(reconciled, cx));
                })
            }
        }
    }

    fn links_reconciled(&self, reconciled: LinksReconciled, cx: &mut App) {
        for failed in &reconciled.failed {
            log::warn!(
                "queues: reconciling the links of {}: {failed}",
                self.project
            );
        }
        if !reconciled.changed.is_empty() {
            log::info!(
                "queues: the links of {} items of {} reconciled with the task graph",
                reconciled.changed.len(),
                self.project
            );
        }
        for notice in &reconciled.notices {
            (self.notices)(&self.project, notice, cx);
        }
    }
}

/// Settles the item a lane claimed when a person cancels its run while no lane holds the run
/// ([`QueueWatch::run_cancelled`]), from every cancel the run engine tells from now on, while the
/// writer lives.
pub(crate) fn watch_cancelled_claims(queues: QueueWatch, cx: &mut App) {
    let Some(engine) = queues.engine.clone() else {
        return;
    };
    engine.observe(
        Box::new(move |event, cx| {
            let WorkflowEvent::Changed { run, state, .. } = event;
            if *state == RunStatus::Cancelled {
                queues.run_cancelled(run, cx);
            }
        }),
        cx,
    );
}

impl QueueWatch {
    /// What run `run` being cancelled means for a queue item: when a lane claimed the item and no
    /// lane holds the run (a lane that does settles the item with its job's end), the claim is
    /// settled now, so the item reopens (or counts its attempt) without waiting for the next
    /// writer start's reconcile.
    pub(crate) fn run_cancelled(&self, run: &str, cx: &mut App) {
        let (Some(pulls), Some(engine), Some(writer)) =
            (&self.pulls, &self.engine, self.writer.upgrade())
        else {
            return;
        };
        if engine
            .run_project(run)
            .is_some_and(|project| project != self.project)
        {
            return;
        }
        match writer.read(bongos_lanes::read_state) {
            Ok(state) => {
                let held = state
                    .lanes
                    .values()
                    .any(|lane| lane.job.as_ref().is_some_and(|job| job.run_id == run));
                if held {
                    return;
                }
            }
            Err(error) => {
                log::error!(
                    "queues: reading the lanes of {} for the cancel of run {run}: {error:#}",
                    self.project
                );
                return;
            }
        }
        match pulls.settle_cancelled_unheld(&self.project, &writer, run, engine.run_failure(run)) {
            Ok(Some(item)) => {
                log::info!(
                    "queues: run {run} was cancelled and no lane held it; item {} of {} is {:?}",
                    item.seq,
                    item.queue,
                    item.state
                );
                self.send_notices(&writer, cx);
                drop(writer);
                (self.wake)(&self.project, cx);
            }
            Ok(None) => {}
            Err(error) => log::error!(
                "queues: settling the item of the cancelled run {run} of {}: {error:#}",
                self.project
            ),
        }
    }
}

/// Sets the book of `queues`'s project to its verified commit's queues at once, and to every new
/// verified commit's, on their own: not after the broker opened.
fn keep_queue_book(repo: ProjectRepo, queues: QueueWatch, cx: &mut App) {
    let events = repo.repo_events();
    let read = read_commit(repo.clone(), cx.background_executor().clone());
    let cx = cx.to_async();
    cx.foreground_executor()
        .clone()
        .spawn(async move {
            let mut events = events;
            let read_first = match repo.verified_commit() {
                Ok(Some(verified)) => match read(verified.0).await {
                    Ok(texts) => {
                        cx.update(|cx| {
                            queues.commit(&texts.queues, texts.hosted.as_deref(), false, cx)
                        });
                        true
                    }
                    Err(error) => {
                        log::warn!("queues: reading the queues of {}: {error}", queues.project);
                        false
                    }
                },
                _ => false,
            };
            if !read_first {
                // No queue is declared until a verified commit's are read, and the lanes that wait
                // for the book (the holds of `QueuePulls`) pick without them.
                queues.book.set(&queues.project, Vec::new());
                cx.update(|cx| (queues.wake)(&queues.project, cx));
            }
            // The links' reconcile of the newest commit runs on its own, so a slow remote never
            // holds up the next commit's queues; a newer commit drops the one still running.
            let mut _reconciling: Option<Task<()>> = None;
            while let Some(event) = events.next().await {
                let RepoEvent::VerifiedCommitChanged { commit } = event else {
                    continue;
                };
                if queues.writer.strong_count() == 0 {
                    return;
                }
                match read(commit.clone()).await {
                    Ok(texts) => {
                        // Then the items' links follow the new commit's task graph.
                        _reconciling = Some(cx.update(|cx| {
                            queues.commit(&texts.queues, texts.hosted.as_deref(), true, cx);
                            queues.reconcile_links(&repo, &commit, cx)
                        }));
                    }
                    Err(error) => {
                        log::warn!("queues: reading the queues of commit {commit}: {error}")
                    }
                }
            }
        })
        .detach();
}

fn refresh_claims(project: &str, writer: &StateWriter, book: &QueueBook, claims: &QueueClaims) {
    if let Err(error) = writer.read(|read| claims.refresh(project, read, book)) {
        log::error!("queues: reading the claims of {project}: {error:#}");
        claims.mark_unreadable(project);
    }
}

/// The lanes' states, by lane, as the store holds them; empty when they cannot be read.
fn lane_states(writer: &StateWriter) -> BTreeMap<LaneId, LaneState> {
    match writer.read(bongos_lanes::read_state) {
        Ok(state) => state
            .lanes
            .into_iter()
            .map(|(id, lane)| (id, lane.state))
            .collect(),
        Err(error) => {
            log::error!("queues: reading the lanes: {error:#}");
            BTreeMap::new()
        }
    }
}

/// Reads the claims of the project now and after every write of the `queues` namespace, then
/// wakes its idle lanes (a pushed item, a reopened one); and clears the refused starts of the
/// queues a lane pulls when it leaves `Waiting`. Runs while the writer lives.
pub(crate) fn watch_queues(queues: QueueWatch, cx: &mut App) {
    let watch = queues.clone();
    let QueueWatch {
        project,
        writer,
        book,
        claims,
        wake,
        ..
    } = queues;
    let Some(writer) = writer.upgrade() else {
        return;
    };
    refresh_claims(&project, &writer, &book, &claims);
    let mut events = writer.subscribe();
    let mut lanes = lane_states(&writer);
    let weak = Arc::downgrade(&writer);
    drop(writer);
    let cx = cx.to_async();
    cx.foreground_executor()
        .clone()
        .spawn(async move {
            while let Some(event) = events.next().await {
                let StateEvent::Changed { namespaces, .. } = event;
                let Some(writer) = weak.upgrade() else {
                    break;
                };
                if namespaces.iter().any(|namespace| namespace == LANES_NAMESPACE) {
                    let now = lane_states(&writer);
                    let left_waiting: BTreeSet<String> = lanes
                        .iter()
                        .filter(|(lane, before)| {
                            **before == LaneState::Waiting
                                && now.get(lane).is_some_and(|state| *state != LaneState::Waiting)
                        })
                        .map(|(lane, _)| lane.kind.clone())
                        .collect();
                    lanes = now;
                    if !left_waiting.is_empty() {
                        // Only the queues those lanes pull; every queue when the lane table is not
                        // known.
                        let table = cx.update(|cx| LaneTables::get(&project, cx));
                        let clearing = match table {
                            Some(table) => {
                                let queues = left_waiting
                                    .iter()
                                    .flat_map(|kind| pulled_queues(&table, kind))
                                    .collect();
                                clear_refused_of_queues(&writer, &queues)
                            }
                            None => clear_refused(&writer, None),
                        };
                        match clearing {
                            Ok(0) => {}
                            Ok(cleared) => log::info!(
                                "queues: a lane of {project} left waiting; {cleared} refused starts cleared"
                            ),
                            Err(error) => log::error!(
                                "queues: clearing the refused starts of {project}: {error:#}"
                            ),
                        }
                    }
                }
                if namespaces
                    .iter()
                    .any(|namespace| namespace == QUEUES_NAMESPACE)
                {
                    // A restore that brought claimed items back asks for their reconcile; before
                    // the book holds the queues, the first commit's reconcile settles them.
                    let reconcile = watch.booked.get() && watch.reconcile_asked(&writer);
                    cx.update(|cx| {
                        if reconcile {
                            watch.reconcile(cx);
                        } else {
                            watch.send_notices(&writer, cx);
                        }
                    });
                    refresh_claims(&project, &writer, &book, &claims);
                    drop(writer);
                    cx.update(|cx| wake(&project, cx));
                    // An item that became `Done` (its fix job ended) is the closer's to verify.
                    cx.update(crate::flaky_queue::queues_written);
                }
            }
            claims.forget(&project);
        })
        .detach();
}

/// Declares the pools of every new verified commit of `events` with `broker`, while it lives,
/// and runs its guard scripts from that commit's pinned definitions from then on. A pool the
/// new commit no longer declares keeps its live holds and refuses new requests.
pub(crate) fn redeclare_on_new_commits(
    broker: &Rc<PoolBroker>,
    mut events: impl Stream<Item = RepoEvent> + Unpin + 'static,
    settings: PoolsSettings,
    profile: Option<Rc<dyn PoolsProfileSource>>,
    read: ReadCommit,
    changed: OnCommit,
) {
    let weak: Weak<PoolBroker> = Rc::downgrade(broker);
    broker
        .foreground()
        .spawn(async move {
            while let Some(event) = events.next().await {
                let RepoEvent::VerifiedCommitChanged { commit } = event else {
                    continue;
                };
                if weak.upgrade().is_none() {
                    return;
                }
                let texts = match read(commit.clone()).await {
                    Ok(texts) => texts,
                    Err(error) => {
                        log::warn!("pools: reading the pools of commit {commit}: {error}");
                        continue;
                    }
                };
                changed(&texts);
                let Some(broker) = weak.upgrade() else {
                    return;
                };
                // Guard scripts run from the commit whose pools they guard.
                if let Some(pin) = &texts.definitions {
                    broker.set_definitions(Some(pin.path.clone()), Some(pin.keep.clone()));
                }
                let (project, machine) = pool_configs(
                    &texts.pools,
                    DeclDefaults::from_settings(&settings),
                    &broker.project().id,
                    profile.as_deref(),
                );
                let declared = broker.declare(project, machine);
                drop(broker);
                if let Err(error) = declared.await {
                    log::warn!("pools: declaring the pools of commit {commit}: {error:#}");
                }
            }
        })
        .detach();
}
